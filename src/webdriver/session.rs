//! One WebDriver session: a browser (launched, or attached with `debuggerAddress`), its
//! windows as [`Tab`]s, the frame switched into, timeouts and input state. Element ids are
//! pneumatic `ref=` selectors (see `wd.js`), so clicks and typing go through the Tab's actions and
//! their auto-wait.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use base64::Engine as _;
use chromiumoxide::cdp::browser_protocol::browser::{
    Bounds, GetWindowForTargetParams, SetWindowBoundsParams, WindowId, WindowState,
};
use chromiumoxide::cdp::browser_protocol::network::{
    CookieParam, CookieSameSite, DeleteCookiesParams, TimeSinceEpoch,
};
use chromiumoxide::cdp::browser_protocol::page::{
    EventFrameStartedLoading, EventFrameStoppedLoading, GetNavigationHistoryParams,
    NavigateToHistoryEntryParams,
};
use chromiumoxide::cdp::browser_protocol::target::TargetId;
use futures::StreamExt;
use serde_json::{Value, json};
use tokio::task::JoinHandle;

use super::caps::{SessionConfig, Timeouts};
use super::error::{ErrorCode, WdError};
use super::keys::{self, Key};
use super::route::Command;
use crate::events::DialogAnswer;
use crate::mouse::MouseButton;
use crate::{Driver, LaunchOptions, State, Tab};

pub const ELEMENT_KEY: &str = "element-6066-11e4-a52e-4f735466cecf";
pub const SHADOW_KEY: &str = "shadow-6066-11e4-a52e-4f735466cecf";
pub const WD_JS: &str = include_str!("wd.js");

type R = Result<Value, WdError>;

pub struct Session {
    pub id: String,
    driver: Option<Driver>,
    /// whether the browser was launched for this session (else attached: leave it running)
    launched: bool,
    tabs: HashMap<String, Tab>,
    /// whether each window's page is loading
    trackers: HashMap<String, Tracker>,
    /// window handles in the order they were first seen
    order: Vec<String>,
    current: Option<String>,
    /// ids of the iframes switched into, outermost first
    frames: Vec<String>,
    timeouts: Timeouts,
    action_timeout: Duration,
    accept_dialogs: bool,
    pub capabilities: Value,
    pointer: (f64, f64),
    buttons: Vec<MouseButton>,
    key_mods: i64,
    /// set when the last window closed: the server ends the session
    pub ended: bool,
    /// where Selenium's uploads are unpacked (removed with the session)
    upload_dir: PathBuf,
    uploads: u32,
}

fn elem(id: &str) -> Value {
    json!({ ELEMENT_KEY: id })
}

fn sel(id: &str) -> String {
    format!("ref={id}")
}

fn js_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
}

fn str_arg<'a>(body: &'a Value, key: &str) -> Result<&'a str, WdError> {
    body.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| WdError::invalid_argument(format!("`{key}` is missing or not a string")))
}

/// Whether an evaluation failed because the page navigated away under it.
fn navigated_away(e: &WdError) -> bool {
    let m = e.message.to_ascii_lowercase();
    m.contains("context was destroyed")
        || m.contains("cannot find context")
        || m.contains("navigated or closed")
}

fn platform() -> &'static str {
    if cfg!(windows) {
        "windows"
    } else if cfg!(target_os = "macos") {
        "mac"
    } else {
        "linux"
    }
}

impl Session {
    /// Launch (or attach to) the browser and open the first window.
    pub async fn start(id: String, cfg: &SessionConfig) -> Result<Session, WdError> {
        let not_created =
            |e: anyhow::Error| WdError::new(ErrorCode::SessionNotCreated, format!("{e:#}"));
        let mut lo = LaunchOptions {
            channel: cfg.channel,
            executable: cfg.executable.clone(),
            headless: cfg.headless,
            extra_args: cfg.args.clone(),
            ignore_https_errors: cfg.accept_insecure_certs,
            // also the DevTools request timeout, which caps a navigation: give it the page
            // load timeout (commands set their own waits on the tab)
            timeout: cfg.timeouts.page_load.max(Duration::from_secs(30)),
            ..LaunchOptions::default()
        };
        if let Some(ws) = cfg.window_size {
            lo.viewport = ws;
        }
        let (driver, launched) = match &cfg.debugger_address {
            Some(a) => {
                let addr = if a.contains("://") {
                    a.clone()
                } else {
                    format!("http://{a}")
                };
                (
                    Driver::connect(&addr, lo).await.map_err(not_created)?,
                    false,
                )
            }
            None => (Driver::launch(lo).await.map_err(not_created)?, true),
        };
        let pages = driver.open_pages().await.map_err(not_created)?;
        // A launched browser's start-up tab is replaced by one the driver opens (navigation
        // waits on an adopted start-up tab can hang); an attached browser keeps its tabs and
        // the first one becomes the session's window.
        let first = match pages.first() {
            Some(p) if !launched => driver.attach_tab(&p.target_id).await.map_err(not_created)?,
            _ => driver.new_tab().await.map_err(not_created)?,
        };
        if launched {
            for p in &pages {
                let _ = driver.close_page(&p.target_id).await;
            }
        }
        let version = driver
            .browser()
            .version()
            .await
            .map(|v| v.product.rsplit('/').next().unwrap_or("").to_string())
            .unwrap_or_default();
        let name = match driver.channel() {
            Some(c) if c.name().starts_with("msedge") => "msedge",
            Some(c) if c.name().starts_with("chromium") => "chromium",
            Some(_) => "chrome",
            None => match driver.executable() {
                Some(p) if p.to_string_lossy().to_ascii_lowercase().contains("edge") => "msedge",
                _ => "chrome",
            },
        };
        let handle = first.target_id();
        let accept_dialogs = cfg.unhandled_prompt.starts_with("accept");
        let mut s = Session {
            capabilities: json!({
                "browserName": name,
                "browserVersion": version,
                "platformName": platform(),
                "acceptInsecureCerts": cfg.accept_insecure_certs,
                "pageLoadStrategy": cfg.page_load_strategy,
                "proxy": {},
                "setWindowRect": true,
                "strictFileInteractability": false,
                "timeouts": cfg.timeouts.to_json(),
                "unhandledPromptBehavior": cfg.unhandled_prompt,
                cfg.vendor_key: { "debuggerAddress": driver.ws_url() },
                "pneumatic:options": {
                    "actionTimeout": cfg.action_timeout.as_millis() as u64,
                    "driver": concat!("pneumatic ", env!("CARGO_PKG_VERSION")),
                },
            }),
            driver: Some(driver),
            launched,
            tabs: HashMap::new(),
            trackers: HashMap::new(),
            order: vec![handle.clone()],
            current: Some(handle.clone()),
            frames: Vec::new(),
            timeouts: cfg.timeouts,
            action_timeout: cfg.action_timeout,
            accept_dialogs,
            pointer: (0.0, 0.0),
            buttons: Vec::new(),
            key_mods: 0,
            ended: false,
            upload_dir: std::env::temp_dir().join(format!("pneumatic-webdriver-{id}")),
            uploads: 0,
            id,
        };
        s.add_window(first).await;
        Ok(s)
    }

    /// Take a window into the session: its dialog answer and its navigation tracker.
    async fn add_window(&mut self, tab: Tab) {
        if self.accept_dialogs {
            tab.set_dialog_handler(Some(DialogAnswer::accept()));
        }
        let h = tab.target_id();
        if let Some(t) = Tracker::start(&tab).await {
            self.trackers.insert(h.clone(), t);
        }
        self.tabs.insert(h, tab);
    }

    /// Wait while the current window's page is loading (a click or a key started a
    /// navigation), like chromedriver does before each command, up to the page load timeout.
    async fn settle(&self) {
        let Some(t) = self.current.as_ref().and_then(|h| self.trackers.get(h)) else {
            return;
        };
        let deadline = Instant::now() + self.timeouts.page_load;
        while t.loading.load(Ordering::Relaxed) && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Close the browser (or detach from it when it was attached).
    pub async fn close(&mut self) {
        self.trackers.clear();
        let tabs: Vec<Tab> = self.tabs.drain().map(|(_, t)| t).collect();
        drop(tabs);
        if let Some(d) = self.driver.take()
            && let Err(e) = d.close().await
        {
            tracing::warn!("closing session {}: {e:#}", self.id);
        }
        if self.uploads > 0 {
            let _ = std::fs::remove_dir_all(&self.upload_dir);
        }
    }

    fn driver(&self) -> Result<&Driver, WdError> {
        self.driver
            .as_ref()
            .ok_or_else(|| WdError::new(ErrorCode::InvalidSessionId, "the session has ended"))
    }

    fn no_window() -> WdError {
        WdError::new(
            ErrorCode::NoSuchWindow,
            "the current window was closed; switch to another window first",
        )
    }

    fn tab(&self) -> Result<&Tab, WdError> {
        self.current
            .as_ref()
            .and_then(|h| self.tabs.get(h))
            .ok_or_else(Self::no_window)
    }

    fn tab_mut(&mut self) -> Result<&mut Tab, WdError> {
        let h = self.current.clone().ok_or_else(Self::no_window)?;
        self.tabs.get_mut(&h).ok_or_else(Self::no_window)
    }

    fn frames_js(&self) -> String {
        serde_json::to_string(&self.frames).unwrap_or_else(|_| "[]".into())
    }

    /// Call a `window.__pneumaticWd` helper in the current window, installing the helpers first
    /// in a new document.
    async fn js(&self, call: &str) -> R {
        js_on(self.tab()?, call).await
    }

    /// Run a Tab action with the session's action timeout as its auto-wait.
    fn with_action_timeout(&mut self) -> Result<&mut Tab, WdError> {
        let t = self.action_timeout;
        let tab = self.tab_mut()?;
        tab.set_timeout(t);
        Ok(tab)
    }

    /// Execute a command.
    pub async fn exec(&mut self, cmd: Command, body: &Value) -> R {
        use Command::*;
        if !matches!(
            cmd,
            GetTimeouts
                | SetTimeouts
                | GetWindowHandle
                | GetWindowHandles
                | SwitchToWindow
                | NewWindow
                | ReleaseActions
        ) {
            self.settle().await;
        }
        match cmd {
            GetTimeouts => Ok(self.timeouts.to_json()),
            SetTimeouts => {
                let mut t = self.timeouts;
                t.update(body)?;
                self.timeouts = t;
                Ok(Value::Null)
            }
            NavigateTo => {
                let url = str_arg(body, "url")?;
                url::Url::parse(url)
                    .map_err(|e| WdError::invalid_argument(format!("bad url `{url}`: {e}")))?;
                let t = self.timeouts.page_load;
                let tab = self.tab_mut()?;
                tab.set_timeout(t);
                tab.goto(url).await?;
                self.frames.clear();
                Ok(Value::Null)
            }
            GetCurrentUrl => Ok(json!(self.tab()?.url().await?)),
            GetTitle => {
                let deadline = Instant::now() + Duration::from_secs(10);
                loop {
                    match self.tab()?.title().await {
                        Ok(t) => return Ok(json!(t)),
                        Err(e) => {
                            let e = WdError::from(e);
                            if !navigated_away(&e) || Instant::now() >= deadline {
                                return Err(e);
                            }
                            tokio::time::sleep(Duration::from_millis(50)).await;
                        }
                    }
                }
            }
            Back => self.history_go(-1).await,
            Forward => self.history_go(1).await,
            Refresh => {
                let t = self.timeouts.page_load;
                let tab = self.tab_mut()?;
                tab.set_timeout(t);
                tab.reload().await?;
                self.frames.clear();
                Ok(Value::Null)
            }
            GetWindowHandle => Ok(json!(self.current.clone().ok_or_else(Self::no_window)?)),
            GetWindowHandles => Ok(json!(self.handles().await?)),
            SwitchToWindow => {
                let h = body
                    .get("handle")
                    .or_else(|| body.get("name"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| WdError::invalid_argument("`handle` is missing"))?
                    .to_string();
                self.switch_window(&h).await?;
                Ok(Value::Null)
            }
            CloseWindow => self.close_window().await,
            NewWindow => {
                let tab = self.driver()?.new_tab().await?;
                let h = tab.target_id();
                self.add_window(tab).await;
                self.order.push(h.clone());
                Ok(json!({"handle": h, "type": "tab"}))
            }
            SwitchToFrame => {
                match body.get("id") {
                    None | Some(Value::Null) => self.frames.clear(),
                    Some(Value::Number(n)) => {
                        let i = n.as_u64().filter(|i| *i <= 65535).ok_or_else(|| {
                            WdError::invalid_argument("frame index must be 0..65535")
                        })?;
                        let id = self
                            .js(&format!("frameAt({}, {i})", self.frames_js()))
                            .await?;
                        self.frames
                            .push(id.as_str().unwrap_or_default().to_string());
                    }
                    Some(Value::Object(o)) if o.get(ELEMENT_KEY).is_some_and(Value::is_string) => {
                        let id = o[ELEMENT_KEY].as_str().unwrap_or_default();
                        self.js(&format!("isFrame({})", js_str(id))).await?;
                        self.frames.push(id.to_string());
                    }
                    Some(_) => {
                        return Err(WdError::invalid_argument(
                            "frame `id` must be null, a number or an element",
                        ));
                    }
                }
                Ok(Value::Null)
            }
            SwitchToParentFrame => {
                self.tab()?;
                self.frames.pop();
                Ok(Value::Null)
            }
            GetWindowRect => {
                let (_, b) = self.window().await?;
                Ok(rect_json(&b))
            }
            SetWindowRect => self.set_window_rect(body).await,
            MaximizeWindow => self.window_state(WindowState::Maximized).await,
            MinimizeWindow => self.window_state(WindowState::Minimized).await,
            FullscreenWindow => self.window_state(WindowState::Fullscreen).await,
            GetActiveElement => {
                let id = self.js(&format!("active({})", self.frames_js())).await?;
                Ok(elem(id.as_str().unwrap_or_default()))
            }
            FindElement => self.find_one(None, body).await,
            FindElements => self.find_many(None, body).await,
            FindElementFromElement(id) => self.find_one(Some(js_str(&id)), body).await,
            FindElementsFromElement(id) => self.find_many(Some(js_str(&id)), body).await,
            FindElementFromShadowRoot(id) => {
                self.find_one(Some(format!("{{shadow: {}}}", js_str(&id))), body)
                    .await
            }
            FindElementsFromShadowRoot(id) => {
                self.find_many(Some(format!("{{shadow: {}}}", js_str(&id))), body)
                    .await
            }
            GetElementShadowRoot(id) => self.js(&format!("shadow({})", js_str(&id))).await,
            IsElementSelected(id) => self.js(&format!("selected({})", js_str(&id))).await,
            IsElementDisplayed(id) => self.js(&format!("displayed({})", js_str(&id))).await,
            IsElementEnabled(id) => self.js(&format!("enabled({})", js_str(&id))).await,
            GetElementAttribute(id, name) => {
                self.js(&format!("attribute({}, {})", js_str(&id), js_str(&name)))
                    .await
            }
            GetElementProperty(id, name) => {
                self.js(&format!("property({}, {})", js_str(&id), js_str(&name)))
                    .await
            }
            GetElementCssValue(id, name) => {
                self.js(&format!("css({}, {})", js_str(&id), js_str(&name)))
                    .await
            }
            GetElementText(id) => self.js(&format!("elementText({})", js_str(&id))).await,
            GetElementTagName(id) => self.js(&format!("tag({})", js_str(&id))).await,
            GetElementRect(id) => self.js(&format!("rect({})", js_str(&id))).await,
            GetComputedRole(id) => self.js(&format!("role({})", js_str(&id))).await,
            GetComputedLabel(id) => self.js(&format!("label({})", js_str(&id))).await,
            ElementClick(id) => {
                if self.js(&format!("optionClick({})", js_str(&id))).await? == Value::Bool(true) {
                    return Ok(Value::Null);
                }
                self.with_action_timeout()?.click(&sel(&id)).await?;
                Ok(Value::Null)
            }
            ElementClear(id) => {
                self.js(&format!("clearable({})", js_str(&id))).await?;
                self.with_action_timeout()?
                    .wait_for(&sel(&id), State::Visible)
                    .await?;
                self.js(&format!("clear({})", js_str(&id))).await?;
                Ok(Value::Null)
            }
            ElementSendKeys(id) => self.send_keys(&id, body).await,
            TakeElementScreenshot(id) => {
                self.js(&format!("need({}) && true", js_str(&id))).await?;
                let png = self
                    .with_action_timeout()?
                    .element_screenshot(&sel(&id))
                    .await?;
                Ok(json!(base64::engine::general_purpose::STANDARD.encode(png)))
            }
            GetPageSource => self.js(&format!("source({})", self.frames_js())).await,
            ExecuteScript => self.execute(body, false).await,
            ExecuteAsyncScript => self.execute(body, true).await,
            GetAllCookies => {
                let cookies = self
                    .tab()?
                    .page()
                    .get_cookies()
                    .await
                    .map_err(anyhow::Error::from)?;
                Ok(Value::Array(cookies.iter().map(cookie_json).collect()))
            }
            GetNamedCookie(name) => {
                let cookies = self
                    .tab()?
                    .page()
                    .get_cookies()
                    .await
                    .map_err(anyhow::Error::from)?;
                cookies
                    .iter()
                    .find(|c| c.name == name)
                    .map(cookie_json)
                    .ok_or_else(|| {
                        WdError::new(ErrorCode::NoSuchCookie, format!("no cookie named `{name}`"))
                    })
            }
            AddCookie => self.add_cookie(body).await,
            DeleteCookie(name) => {
                let tab = self.tab()?;
                for c in tab
                    .page()
                    .get_cookies()
                    .await
                    .map_err(anyhow::Error::from)?
                {
                    if c.name == name {
                        delete_cookie(tab, &c).await?;
                    }
                }
                Ok(Value::Null)
            }
            DeleteAllCookies => {
                let tab = self.tab()?;
                for c in tab
                    .page()
                    .get_cookies()
                    .await
                    .map_err(anyhow::Error::from)?
                {
                    delete_cookie(tab, &c).await?;
                }
                Ok(Value::Null)
            }
            PerformActions => self.perform_actions(body).await,
            ReleaseActions => {
                for b in std::mem::take(&mut self.buttons) {
                    self.tab()?.mouse_up(b).await?;
                }
                self.key_mods = 0;
                Ok(Value::Null)
            }
            DismissAlert | AcceptAlert | GetAlertText | SendAlertText => {
                self.tab()?;
                Err(WdError::new(
                    ErrorCode::NoSuchAlert,
                    "no alert is open: pneumatic-webdriver answers dialogs as they open (dismissed, or accepted with unhandledPromptBehavior=accept); see docs/webdriver.md",
                ))
            }
            TakeScreenshot => {
                let png = self.tab()?.screenshot(false).await?;
                Ok(json!(base64::engine::general_purpose::STANDARD.encode(png)))
            }
            UploadFile => {
                self.uploads += 1;
                let dir = self.upload_dir.join(self.uploads.to_string());
                let p = super::upload::unpack(body, &dir)?;
                Ok(json!(p.to_string_lossy()))
            }
            PrintPage => {
                let pdf = self.tab()?.pdf().await?;
                Ok(json!(base64::engine::general_purpose::STANDARD.encode(pdf)))
            }
            Status | NewSession | DeleteSession => Err(WdError::new(
                ErrorCode::UnknownError,
                "handled by the server, not the session",
            )),
        }
    }

    // ---------- history ----------

    /// Back (-1) or Forward (1) through the page's own history list, then wait until that
    /// entry is current and its document has loaded. Waiting on the entry, not on a load
    /// event, also covers pages restored from the back-forward cache, which fire none.
    async fn history_go(&mut self, delta: i64) -> R {
        let deadline = Instant::now() + self.timeouts.page_load;
        self.frames.clear();
        let tab = self.tab()?;
        let page = tab.page();
        let h = page
            .execute(GetNavigationHistoryParams::default())
            .await
            .map_err(anyhow::Error::from)?
            .result;
        let target = h.current_index + delta;
        let Some(entry) = usize::try_from(target).ok().and_then(|i| h.entries.get(i)) else {
            return Ok(Value::Null); // nothing to go back (or forward) to
        };
        page.execute(NavigateToHistoryEntryParams::new(entry.id))
            .await
            .map_err(anyhow::Error::from)?;
        loop {
            let now = page
                .execute(GetNavigationHistoryParams::default())
                .await
                .map(|r| r.result.current_index)
                .unwrap_or(-1);
            if now == target
                && tab
                    .eval("document.readyState")
                    .await
                    .ok()
                    .as_ref()
                    .and_then(Value::as_str)
                    == Some("complete")
            {
                return Ok(Value::Null);
            }
            if Instant::now() >= deadline {
                return Err(WdError::new(
                    ErrorCode::Timeout,
                    format!(
                        "the page did not load within {} ms after going {}",
                        self.timeouts.page_load.as_millis(),
                        if delta < 0 { "back" } else { "forward" }
                    ),
                ));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    // ---------- windows ----------

    /// Open pages, in the order first seen. Pages that closed are dropped.
    async fn handles(&mut self) -> Result<Vec<String>, WdError> {
        let open: Vec<String> = self
            .driver()?
            .open_pages()
            .await?
            .into_iter()
            .map(|p| p.target_id)
            .collect();
        self.order.retain(|h| open.contains(h));
        for h in open {
            if !self.order.contains(&h) {
                self.order.push(h);
            }
        }
        self.tabs.retain(|h, _| self.order.contains(h));
        self.trackers.retain(|h, _| self.order.contains(h));
        Ok(self.order.clone())
    }

    async fn switch_window(&mut self, h: &str) -> Result<(), WdError> {
        let handles = self.handles().await?;
        if !handles.iter().any(|x| x == h) {
            return Err(WdError::new(
                ErrorCode::NoSuchWindow,
                format!("no window `{h}`"),
            ));
        }
        if !self.tabs.contains_key(h) {
            // `adopt`, not `attach_tab`: re-fetching the targets would orphan the tabs this
            // session already holds; new windows are attached as they open
            let tab = self.driver()?.adopt(h).await?;
            self.add_window(tab).await;
        }
        self.current = Some(h.to_string());
        self.frames.clear();
        if let Ok(t) = self.tab() {
            let _ = t.page().bring_to_front().await;
        }
        Ok(())
    }

    async fn close_window(&mut self) -> R {
        let h = self.current.take().ok_or_else(Self::no_window)?;
        self.frames.clear();
        self.trackers.remove(&h);
        match self.tabs.remove(&h) {
            Some(tab) => tab.close().await?,
            None => self.driver()?.close_page(&h).await?,
        }
        // the page may take a moment to leave the target list
        let deadline = Instant::now() + Duration::from_secs(2);
        let handles = loop {
            let hs = self.handles().await?;
            if !hs.contains(&h) || Instant::now() >= deadline {
                break hs;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        if handles.is_empty() {
            self.ended = true;
        }
        Ok(json!(handles))
    }

    async fn window(&self) -> Result<(WindowId, Bounds), WdError> {
        let tab = self.tab()?;
        let p = GetWindowForTargetParams::builder()
            .target_id(TargetId::new(tab.target_id()))
            .build();
        let r =
            self.driver()?.browser().execute(p).await.map_err(|e| {
                WdError::new(ErrorCode::UnknownError, format!("window bounds: {e}"))
            })?;
        Ok((r.result.window_id, r.result.bounds))
    }

    async fn set_bounds(&self, window: WindowId, b: Bounds) -> Result<(), WdError> {
        self.driver()?
            .browser()
            .execute(SetWindowBoundsParams::new(window, b))
            .await
            .map_err(|e| {
                WdError::new(
                    ErrorCode::UnsupportedOperation,
                    format!("set window bounds: {e}"),
                )
            })?;
        Ok(())
    }

    async fn set_window_rect(&mut self, body: &Value) -> R {
        let num = |k: &str| -> Result<Option<i64>, WdError> {
            match body.get(k) {
                None | Some(Value::Null) => Ok(None),
                Some(v) => v
                    .as_f64()
                    .map(|f| Some(f as i64))
                    .ok_or_else(|| WdError::invalid_argument(format!("`{k}` must be a number"))),
            }
        };
        let (x, y, w, h) = (num("x")?, num("y")?, num("width")?, num("height")?);
        if w.is_some_and(|w| w < 0) || h.is_some_and(|h| h < 0) {
            return Err(WdError::invalid_argument(
                "width and height must be 0 or more",
            ));
        }
        let (id, b) = self.window().await?;
        if b.window_state
            .as_ref()
            .is_some_and(|s| *s != WindowState::Normal)
        {
            let normal = Bounds {
                window_state: Some(WindowState::Normal),
                ..Default::default()
            };
            self.set_bounds(id, normal).await?;
        }
        let want = Bounds {
            left: x,
            top: y,
            width: w,
            height: h,
            window_state: None,
        };
        if x.is_some() || y.is_some() || w.is_some() || h.is_some() {
            self.set_bounds(id, want).await?;
        }
        let (_, b) = self.window().await?;
        Ok(rect_json(&b))
    }

    async fn window_state(&mut self, state: WindowState) -> R {
        let (id, b) = self.window().await?;
        if b.window_state.as_ref() != Some(&state) {
            if b.window_state
                .as_ref()
                .is_some_and(|s| *s != WindowState::Normal)
            {
                let normal = Bounds {
                    window_state: Some(WindowState::Normal),
                    ..Default::default()
                };
                self.set_bounds(id, normal).await?;
            }
            let target = Bounds {
                window_state: Some(state),
                ..Default::default()
            };
            self.set_bounds(id, target).await?;
        }
        let (_, b) = self.window().await?;
        Ok(rect_json(&b))
    }

    // ---------- elements ----------

    async fn find(&self, root: Option<String>, body: &Value) -> Result<Vec<String>, WdError> {
        let using = str_arg(body, "using")?;
        let value = str_arg(body, "value")?;
        let call = format!(
            "find({}, {}, {}, {})",
            self.frames_js(),
            root.as_deref().unwrap_or("null"),
            js_str(using),
            js_str(value)
        );
        let deadline = Instant::now() + self.timeouts.implicit;
        loop {
            let r = self.js(&call).await;
            let now = Instant::now();
            match r {
                Ok(v) => {
                    let ids: Vec<String> = v
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .filter_map(|x| x.as_str().map(String::from))
                                .collect()
                        })
                        .unwrap_or_default();
                    if !ids.is_empty() || now >= deadline {
                        return Ok(ids);
                    }
                }
                // a navigation in the middle of a lookup: try again while there is time
                Err(e) if e.code == ErrorCode::UnknownError && now < deadline => {}
                Err(e) => return Err(e),
            }
            tokio::time::sleep((deadline - now).min(Duration::from_millis(100))).await;
        }
    }

    async fn find_one(&self, root: Option<String>, body: &Value) -> R {
        let ids = self.find(root, body).await?;
        match ids.first() {
            Some(id) => Ok(elem(id)),
            None => Err(WdError::new(
                ErrorCode::NoSuchElement,
                format!(
                    "no element matches {} `{}`",
                    body["using"].as_str().unwrap_or(""),
                    body["value"].as_str().unwrap_or("")
                ),
            )),
        }
    }

    async fn find_many(&self, root: Option<String>, body: &Value) -> R {
        let ids = self.find(root, body).await?;
        Ok(Value::Array(ids.iter().map(|i| elem(i)).collect()))
    }

    async fn send_keys(&mut self, id: &str, body: &Value) -> R {
        let text = match body.get("text").and_then(Value::as_str) {
            Some(t) => t.to_string(),
            None => match body.get("value").and_then(Value::as_array) {
                // JSON Wire: a list of strings
                Some(a) => a.iter().filter_map(Value::as_str).collect(),
                None => {
                    return Err(WdError::invalid_argument(
                        "`text` is missing or not a string",
                    ));
                }
            },
        };
        let info = self.js(&format!("keysTarget({})", js_str(id))).await?;
        if info["file"].as_bool() == Some(true) {
            let files: Vec<PathBuf> = text
                .split('\n')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .collect();
            if files.is_empty() {
                return Err(WdError::invalid_argument(
                    "no file path given for the file input",
                ));
            }
            if info["multiple"].as_bool() != Some(true) && files.len() > 1 {
                return Err(WdError::invalid_argument(
                    "this file input takes one file (it has no `multiple` attribute)",
                ));
            }
            self.with_action_timeout()?
                .set_input_files(&sel(id), &files)
                .await
                .map_err(|e| {
                    let m = format!("{e:#}");
                    if m.contains("can't upload") {
                        WdError::invalid_argument(m)
                    } else {
                        WdError::from(e)
                    }
                })?;
            return Ok(Value::Null);
        }
        let state = if info["editable"].as_bool() == Some(true) {
            State::Editable
        } else {
            State::Visible
        };
        self.with_action_timeout()?
            .wait_for(&sel(id), state)
            .await?;
        self.js(&format!("focusForKeys({})", js_str(id))).await?;
        let tab = self.tab()?;
        let mut mods = 0;
        for c in text.chars() {
            match keys::key_for(c) {
                Key::Null => mods = 0,
                Key::Modifier(m) => mods |= m,
                Key::Named(k) => tab.key_event(k, mods).await?,
                Key::Char(ch) => tab.key_event(&keys::shifted(ch, mods), mods).await?,
            }
        }
        Ok(Value::Null)
    }

    // ---------- scripts ----------

    async fn execute(&self, body: &Value, is_async: bool) -> R {
        let script = str_arg(body, "script")?;
        let args = match body.get("args") {
            None | Some(Value::Null) => Value::Array(vec![]),
            Some(a @ Value::Array(_)) => a.clone(),
            Some(_) => return Err(WdError::invalid_argument("`args` must be a list")),
        };
        let timeout = self.timeouts.script;
        let call = format!(
            "exec({}, function() {{\n{script}\n}}, {}, {}, {is_async}, {})",
            self.frames_js(),
            js_str(script),
            serde_json::to_string(&args).unwrap_or_else(|_| "[]".into()),
            timeout
                .map(|d| d.as_millis().to_string())
                .unwrap_or_else(|| "null".into())
        );
        let run = self.js(&call);
        let r = match timeout {
            // backstop for a script that never yields (the page-side timer can't fire then)
            Some(d) => match tokio::time::timeout(d + Duration::from_secs(2), run).await {
                Ok(r) => r,
                Err(_) => Err(WdError::new(
                    ErrorCode::ScriptTimeout,
                    format!("the script did not finish within {} ms", d.as_millis()),
                )),
            },
            None => run.await,
        };
        match r {
            Err(e) if navigated_away(&e) => Ok(Value::Null),
            r => r,
        }
    }

    // ---------- cookies ----------

    async fn add_cookie(&self, body: &Value) -> R {
        let c = body
            .get("cookie")
            .and_then(Value::as_object)
            .ok_or_else(|| WdError::invalid_argument("`cookie` is missing or not an object"))?;
        let name = c
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| WdError::invalid_argument("cookie `name` is missing or not a string"))?;
        let value = c.get("value").and_then(Value::as_str).ok_or_else(|| {
            WdError::invalid_argument("cookie `value` is missing or not a string")
        })?;
        let tab = self.tab()?;
        let url = tab.url().await?;
        let page = url::Url::parse(&url).ok();
        let Some(page) = page.filter(|u| matches!(u.scheme(), "http" | "https")) else {
            return Err(WdError::new(
                ErrorCode::InvalidCookieDomain,
                format!("cookies can only be set on an http(s) page, not `{url}`"),
            ));
        };
        let mut p = CookieParam::new(name.to_string(), value.to_string());
        p.url = Some(url.clone());
        if let Some(d) = c.get("domain").and_then(Value::as_str) {
            let host = page.host_str().unwrap_or("");
            let bare = d.trim_start_matches('.');
            if !(host == bare || host.ends_with(&format!(".{bare}"))) {
                return Err(WdError::new(
                    ErrorCode::InvalidCookieDomain,
                    format!("cookie domain `{d}` does not match the page's host `{host}`"),
                ));
            }
            p.domain = Some(d.to_string());
            p.url = None;
        }
        if let Some(path) = c.get("path").and_then(Value::as_str) {
            p.path = Some(path.to_string());
        } else if p.url.is_none() {
            p.path = Some("/".into());
        }
        p.secure = c.get("secure").and_then(Value::as_bool);
        p.http_only = c.get("httpOnly").and_then(Value::as_bool);
        if let Some(e) = c.get("expiry") {
            let secs = e.as_f64().filter(|s| *s >= 0.0).ok_or_else(|| {
                WdError::invalid_argument("cookie `expiry` must be seconds since 1970")
            })?;
            p.expires = Some(TimeSinceEpoch::new(secs));
        }
        if let Some(s) = c.get("sameSite").and_then(Value::as_str) {
            p.same_site = Some(match s {
                "Lax" => CookieSameSite::Lax,
                "Strict" => CookieSameSite::Strict,
                "None" => CookieSameSite::None,
                other => {
                    return Err(WdError::invalid_argument(format!(
                        "cookie `sameSite` must be Lax, Strict or None, not `{other}`"
                    )));
                }
            });
        }
        tab.page()
            .execute(chromiumoxide::cdp::browser_protocol::network::SetCookiesParams::new(vec![p]))
            .await
            .map_err(|e| WdError::new(ErrorCode::UnableToSetCookie, e.to_string()))?;
        Ok(Value::Null)
    }

    // ---------- actions ----------

    async fn perform_actions(&mut self, body: &Value) -> R {
        let sources = body
            .get("actions")
            .and_then(Value::as_array)
            .ok_or_else(|| WdError::invalid_argument("`actions` must be a list"))?
            .clone();
        let ticks = sources
            .iter()
            .map(|s| s["actions"].as_array().map(Vec::len).unwrap_or(0))
            .max()
            .unwrap_or(0);
        for i in 0..ticks {
            let mut pause = Duration::ZERO;
            for s in &sources {
                let kind = s["type"].as_str().unwrap_or("");
                let a = &s["actions"][i];
                if a.is_null() {
                    continue;
                }
                let at = a["type"].as_str().unwrap_or("");
                let duration = Duration::from_millis(a["duration"].as_u64().unwrap_or(0));
                match (kind, at) {
                    (_, "pause") => pause = pause.max(duration),
                    ("key", "keyDown") => {
                        let v = a["value"]
                            .as_str()
                            .and_then(|v| v.chars().next())
                            .ok_or_else(|| {
                                WdError::invalid_argument("keyDown needs a one-character `value`")
                            })?;
                        match keys::key_for(v) {
                            Key::Null => self.key_mods = 0,
                            Key::Modifier(m) => self.key_mods |= m,
                            Key::Named(k) => self.tab()?.key_event(k, self.key_mods).await?,
                            Key::Char(c) => {
                                let k = keys::shifted(c, self.key_mods);
                                self.tab()?.key_event(&k, self.key_mods).await?
                            }
                        }
                    }
                    ("key", "keyUp") => {
                        if let Some(Key::Modifier(m)) = a["value"]
                            .as_str()
                            .and_then(|v| v.chars().next())
                            .map(keys::key_for)
                        {
                            self.key_mods &= !m;
                        }
                    }
                    ("pointer", "pointerMove") => {
                        let (x, y) = self.target(a).await?;
                        let steps = (duration.as_millis() / 20).clamp(1, 50) as u32;
                        self.tab()?.mouse_move(x, y, steps).await?;
                        self.pointer = (x, y);
                        pause = pause.max(duration);
                    }
                    ("pointer", "pointerDown") | ("pointer", "pointerUp") => {
                        let b = match a["button"].as_u64().unwrap_or(0) {
                            0 => MouseButton::Left,
                            1 => MouseButton::Middle,
                            2 => MouseButton::Right,
                            other => {
                                return Err(WdError::unsupported(&format!(
                                    "pointer button {other}"
                                )));
                            }
                        };
                        if at == "pointerDown" {
                            self.tab()?.mouse_down(b).await?;
                            self.buttons.push(b);
                        } else {
                            self.tab()?.mouse_up(b).await?;
                            self.buttons.retain(|x| *x != b);
                        }
                    }
                    ("wheel", "scroll") => {
                        let (x, y) = self.target(a).await?;
                        let tab = self.tab()?;
                        tab.mouse_move(x, y, 1).await?;
                        self.pointer = (x, y);
                        let dx = a["deltaX"].as_f64().unwrap_or(0.0);
                        let dy = a["deltaY"].as_f64().unwrap_or(0.0);
                        self.tab()?.mouse_wheel(dx, dy).await?;
                    }
                    (k, t) => {
                        return Err(WdError::invalid_argument(format!(
                            "unknown action `{t}` for a `{k}` input source"
                        )));
                    }
                }
            }
            if !pause.is_zero() {
                tokio::time::sleep(pause).await;
            }
        }
        Ok(Value::Null)
    }

    /// The viewport point of a pointer move or scroll: its `x`/`y` from the viewport, the
    /// pointer, or an element's center.
    async fn target(&self, a: &Value) -> Result<(f64, f64), WdError> {
        let x = a["x"].as_f64().unwrap_or(0.0);
        let y = a["y"].as_f64().unwrap_or(0.0);
        match &a["origin"] {
            Value::Null => Ok((x, y)),
            Value::String(s) if s == "viewport" => Ok((x, y)),
            Value::String(s) if s == "pointer" => Ok((self.pointer.0 + x, self.pointer.1 + y)),
            Value::Object(o) if o.get(ELEMENT_KEY).is_some_and(Value::is_string) => {
                let id = o[ELEMENT_KEY].as_str().unwrap_or_default();
                let c = self.js(&format!("center({})", js_str(id))).await?;
                Ok((
                    c["x"].as_f64().unwrap_or(0.0) + x,
                    c["y"].as_f64().unwrap_or(0.0) + y,
                ))
            }
            other => Err(WdError::invalid_argument(format!(
                "bad action origin {other}"
            ))),
        }
    }

    /// Whether the browser was launched for this session.
    pub fn launched(&self) -> bool {
        self.launched
    }
}

/// Call a `window.__pneumaticWd` helper: `{ok, value}` becomes the value, `{error, message}` the
/// WebDriver error.
pub(crate) async fn js_on(tab: &Tab, call: &str) -> R {
    // a lookup that lands between two documents is tried again; a script is not (it may
    // have done something already)
    let retry = !call.starts_with("exec(");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match js_once(tab, call).await {
            Err(e) if retry && navigated_away(&e) && Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            r => return r,
        }
    }
}

async fn js_once(tab: &Tab, call: &str) -> R {
    let expr = format!(
        "(window.__pneumaticWd ? window.__pneumaticWd.run(() => window.__pneumaticWd.{call}) : '__wd_missing__')"
    );
    let mut v = tab.helpers(&expr).await.map_err(WdError::from)?;
    if v.as_str() == Some("__wd_missing__") {
        tab.eval(WD_JS).await.map_err(WdError::from)?;
        v = tab.helpers(&expr).await.map_err(WdError::from)?;
    }
    if let Some(code) = v.get("error").and_then(Value::as_str) {
        return Err(WdError::new(
            ErrorCode::parse(code),
            v["message"].as_str().unwrap_or("").to_string(),
        ));
    }
    Ok(v.get("value").cloned().unwrap_or(Value::Null))
}

/// Follows a window's main frame: loading from `frameStartedLoading` to `frameStoppedLoading`.
struct Tracker {
    loading: Arc<AtomicBool>,
    task: JoinHandle<()>,
}

impl Tracker {
    async fn start(tab: &Tab) -> Option<Tracker> {
        let main = tab.target_id();
        let mut started = tab
            .page()
            .event_listener::<EventFrameStartedLoading>()
            .await
            .ok()?;
        let mut stopped = tab
            .page()
            .event_listener::<EventFrameStoppedLoading>()
            .await
            .ok()?;
        let loading = Arc::new(AtomicBool::new(false));
        let flag = loading.clone();
        let task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    Some(e) = started.next() => {
                        if e.frame_id.inner() == &main {
                            flag.store(true, Ordering::Relaxed);
                        }
                    }
                    Some(e) = stopped.next() => {
                        if e.frame_id.inner() == &main {
                            flag.store(false, Ordering::Relaxed);
                        }
                    }
                    else => break,
                }
            }
        });
        Some(Tracker { loading, task })
    }
}

impl Drop for Tracker {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn rect_json(b: &Bounds) -> Value {
    json!({
        "x": b.left.unwrap_or(0),
        "y": b.top.unwrap_or(0),
        "width": b.width.unwrap_or(0),
        "height": b.height.unwrap_or(0),
    })
}

fn cookie_json(c: &chromiumoxide::cdp::browser_protocol::network::Cookie) -> Value {
    let mut v = json!({
        "name": c.name,
        "value": c.value,
        "path": c.path,
        "domain": c.domain,
        "secure": c.secure,
        "httpOnly": c.http_only,
    });
    if !c.session && c.expires > 0.0 {
        v["expiry"] = json!(c.expires as u64);
    }
    if let Some(s) = &c.same_site {
        v["sameSite"] = json!(s.as_ref());
    }
    v
}

async fn delete_cookie(
    tab: &Tab,
    c: &chromiumoxide::cdp::browser_protocol::network::Cookie,
) -> Result<(), WdError> {
    let mut p = DeleteCookiesParams::new(c.name.clone());
    p.domain = Some(c.domain.clone());
    p.path = Some(c.path.clone());
    tab.page().execute(p).await.map_err(anyhow::Error::from)?;
    Ok(())
}
