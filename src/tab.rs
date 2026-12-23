//! One browser tab with Playwright-style actions. Every action waits for its element to be
//! attached, visible, enabled, not animating and not covered (by a Blazor loading overlay, for
//! example) before it acts, and fails with the last reason when the timeout runs out.

use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use chromiumoxide::Page;
use chromiumoxide::cdp::browser_protocol::input::{
    DispatchDragEventParams, DispatchDragEventType, DispatchKeyEventParams, DispatchKeyEventType,
    DispatchMouseEventParams, DispatchMouseEventType, DragData, EventDragIntercepted,
    InsertTextParams, SetInterceptDragsParams,
};
use chromiumoxide::cdp::browser_protocol::page::{CaptureScreenshotFormat, PrintToPdfParams};
use chromiumoxide::cdp::js_protocol::runtime::EvaluateParams;
use chromiumoxide::listeners::EventStream;
use chromiumoxide::page::ScreenshotParams;
use futures::StreamExt;
use serde_json::Value;
use tokio::task::JoinHandle;

use crate::frames::Reach;
use crate::mouse::{ClickOptions, DragOptions, MouseButton, Position, modifier_mask, path};
use crate::observe::{Observations, now};
use crate::sensitive::Scanner;
use crate::trace::{Recorder, StepInput, TraceMode, TraceOptions, mask_typed};

/// The page-side helpers (selector engines, waits, probes) as written. Load [`pneumatic_js`] into
/// a page, not this.
pub const PNEUMATIC_JS: &str = include_str!("js/pneumatic.js");

/// The in-page helpers with their version set to a hash of this build's script. A page can
/// still hold the helpers of another build (a test runner's, when pneumatic-mcp takes over its
/// page): a different version makes [`Tab`] load its own instead of using those.
pub fn pneumatic_js() -> &'static str {
    static JS: std::sync::LazyLock<String> =
        std::sync::LazyLock::new(|| PNEUMATIC_JS.replace("__PNEUMATIC_V__", pneumatic_version()));
    &JS
}

/// FNV-1a of the script, in hex.
pub(crate) fn pneumatic_version() -> &'static str {
    static V: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
        let h = PNEUMATIC_JS
            .bytes()
            .fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
                (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
            });
        format!("{h:016x}")
    });
    &V
}

/// Element state for [`Tab::wait_for`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Attached,
    Visible,
    Hidden,
    Detached,
    Enabled,
    Editable,
}

impl State {
    fn js(self) -> &'static str {
        match self {
            State::Attached => "attached",
            State::Visible => "visible",
            State::Hidden => "hidden",
            State::Detached => "detached",
            State::Enabled => "enabled",
            State::Editable => "editable",
        }
    }
    pub fn parse(s: &str) -> Result<Self> {
        Ok(match s {
            "attached" => State::Attached,
            "visible" => State::Visible,
            "hidden" => State::Hidden,
            "detached" => State::Detached,
            "enabled" => State::Enabled,
            "editable" => State::Editable,
            _ => bail!(
                "unknown state `{s}` (attached, visible, hidden, detached, enabled, editable)"
            ),
        })
    }
}

/// For calls that focus an element: frames from another origin on the way are focused too, so
/// keys typed next reach the element.
const FOCUS: Reach = Reach {
    scroll: false,
    focus: true,
    place: false,
    hit: false,
};

/// Playwright's polling intervals: quick at first, then every 500 ms.
const POLL_MS: [u64; 5] = [0, 20, 100, 100, 500];

pub struct Tab {
    page: Page,
    obs: Arc<Mutex<Observations>>,
    tasks: Vec<JoinHandle<()>>,
    timeout: Duration,
    trace: Mutex<Option<Recorder>>,
    /// set while a public action runs, so nested actions are not traced twice
    in_action: AtomicBool,
    /// checked before every action when set (see [`crate::blazor`])
    blazor: Mutex<Option<crate::blazor::BlazorWait>>,
    /// request interception: mocks and resource blocking (see [`crate::route`])
    router: Arc<crate::route::Router>,
    /// where the mouse is, which buttons are down and any HTML5 drag in progress
    mouse: tokio::sync::Mutex<MouseState>,
    /// dialog answers and logs, windows the page opened (see [`crate::events`])
    events: Arc<crate::events::PageEvents>,
    /// when the last action started (seconds since the Unix epoch): network waits look at
    /// traffic from then on
    action_mark: Mutex<f64>,
    /// how timeouts are diagnosed, and the last diagnosis (see [`crate::diagnose`])
    diagnose: Mutex<crate::diagnose::DiagnoseOptions>,
    last_timeout: Mutex<Option<crate::diagnose::Diagnosis>>,
    browser_pid: Mutex<Option<u32>>,
    /// the public action running now, for [`Tab::activity`]
    busy: Mutex<Option<timeouts::Busy>>,
    /// user agent and language last set with `setUserAgentOverride`: the command sets both at
    /// once, so each setter resends the other (see [`Tab::set_locale`])
    ua_override: Mutex<UaOverride>,
    /// pixel ratio set with [`Tab::set_viewport`] (1 when not emulated): Chromium reads
    /// `Input.dispatchMouseEvent` wheel deltas in device pixels under emulation
    viewport_scale: Mutex<f64>,
    /// network conditions last sent (`emulateNetworkConditions` sets offline, delay and caps
    /// at once, so [`Tab::set_offline`] and [`Tab::set_network`] resend the other's part)
    network: Mutex<crate::emulation::NetworkConditions>,
    /// the fake clock's script for new documents, when installed (see [`crate::clock`])
    pub(crate) clock_script: Mutex<Option<crate::clock::Installed>>,
    /// contexts and sessions for iframes from another origin (see [`crate::frames`])
    pub(crate) frames: crate::frames::Frames,
    /// whether the tab and its browser can still be used (see [`crate::liveness`])
    pub(crate) liveness: Arc<crate::liveness::Liveness>,
    /// live network events, WebSocket routes, video and upload files (see [`addons`])
    pub(crate) addons: addons::Addons,
    /// self-healing policy, healed selectors, drift and learned fingerprints (see
    /// [`crate::selfheal`])
    pub(crate) heal: crate::selfheal::HealState,
}

#[derive(Default, Clone)]
pub(crate) struct UaOverride {
    pub(crate) user_agent: Option<String>,
    pub(crate) accept_language: Option<String>,
}

pub(crate) mod addons;
mod extras;
mod ocr;
mod selfheal;
mod timeouts;
mod upload;
pub use extras::{FrameInfo, files_inside, frame_selector};
pub use timeouts::Activity;
pub use upload::{FilePayload, InputFile};

/// The browser does not tell us where its mouse is, so the tab keeps track (like Playwright).
#[derive(Default)]
struct MouseState {
    x: f64,
    y: f64,
    /// buttons held, as a `buttons` mask (left 1, right 2, middle 4)
    buttons: i64,
    /// a move to (`x`, `y`) has reached the browser, so a click there needs no new one
    placed: bool,
    /// an HTML5 drag the browser handed over (`Input.dragIntercepted`): later moves become
    /// `dragover` and the release becomes `drop`
    drag: Option<DragData>,
    /// listening for a drag to start while the left button is down
    intercept: Option<EventStream<EventDragIntercepted>>,
}

impl Tab {
    pub(crate) fn new(
        page: Page,
        obs: Arc<Mutex<Observations>>,
        events: Arc<crate::events::PageEvents>,
        tasks: Vec<JoinHandle<()>>,
        timeout: Duration,
        liveness: Arc<crate::liveness::Liveness>,
    ) -> Self {
        Self {
            page,
            obs,
            tasks,
            timeout,
            trace: Mutex::new(None),
            in_action: AtomicBool::new(false),
            blazor: Mutex::new(None),
            router: Arc::new(crate::route::Router::default()),
            mouse: tokio::sync::Mutex::new(MouseState::default()),
            events,
            action_mark: Mutex::new(now()),
            diagnose: Mutex::new(crate::diagnose::DiagnoseOptions::from_env()),
            last_timeout: Mutex::new(None),
            browser_pid: Mutex::new(None),
            busy: Mutex::new(None),
            ua_override: Mutex::new(UaOverride::default()),
            viewport_scale: Mutex::new(1.0),
            network: Mutex::new(crate::emulation::NetworkConditions::none()),
            clock_script: Mutex::new(None),
            frames: crate::frames::Frames::default(),
            liveness,
            addons: addons::Addons::default(),
            heal: crate::selfheal::HealState::default(),
        }
    }

    /// Why this tab can no longer be used (its renderer crashed, it was closed, or the browser
    /// is gone), `None` while it works. Actions fail at once with that reason (see
    /// [`crate::ErrorKind::tab_is_gone`]) instead of waiting out their timeout.
    pub fn gone(&self) -> Option<crate::liveness::Gone> {
        self.liveness.gone()
    }

    /// Not [`Tab::gone`].
    pub fn is_alive(&self) -> bool {
        self.gone().is_none()
    }

    /// Block these resource types (`Image`, `Font`...). Used by the driver at tab creation.
    pub(crate) async fn set_blocked_types(&self, types: Vec<String>) -> Result<()> {
        self.router.set_blocked(types);
        self.router.sync(&self.page).await
    }

    // ---------- network mocking ----------

    /// Add a route (see [`crate::route`]). Newest routes are checked first.
    pub async fn route(&self, route: crate::route::Route) -> Result<()> {
        self.router.add(route);
        self.router.sync(&self.page).await
    }

    /// Remove routes with this pattern (as given to [`crate::route::Route::new`]).
    pub async fn unroute(&self, pattern: &str) -> Result<usize> {
        let n = self.router.remove(Some(pattern));
        self.router.sync(&self.page).await?;
        Ok(n)
    }

    pub async fn unroute_all(&self) -> Result<()> {
        self.router.remove(None);
        self.router.sync(&self.page).await
    }

    /// Stop requests the gate refuses before they are sent: page and frame navigations,
    /// redirects, form posts, scripts' `fetch`/XHR, images and every other subresource (the
    /// DevTools `Fetch` domain pauses each one). Service workers are bypassed while a gate is
    /// set, so their caches can't answer instead. `None` removes the gate. WebSockets are not
    /// paused by the `Fetch` domain; check the page's address after actions as well.
    pub async fn set_request_gate(&self, gate: Option<crate::route::RequestGate>) -> Result<()> {
        let on = gate.is_some();
        self.router.set_gate(gate);
        self.router.sync(&self.page).await?;
        let bypass =
            chromiumoxide::cdp::browser_protocol::network::SetBypassServiceWorkerParams::new(on);
        if let Err(e) = self.page.execute(bypass).await {
            tracing::debug!("service worker bypass: {e}");
        }
        Ok(())
    }

    /// Whether [`Tab::set_request_gate`] is on.
    pub fn has_request_gate(&self) -> bool {
        self.router.has_gate()
    }

    /// Requests the gate stopped since the last call.
    pub fn take_refused_requests(&self) -> Vec<crate::route::Refused> {
        self.router.take_refused()
    }

    /// Requests that a route handled so far (blocked resources are not listed).
    pub fn routed_requests(&self) -> Vec<crate::route::Routed> {
        self.router.routed()
    }

    /// Wait for Blazor before every action (`None` turns it off). See [`crate::blazor`].
    pub fn set_blazor_wait(&self, w: Option<crate::blazor::BlazorWait>) {
        *self.blazor.lock().unwrap() = w;
    }

    /// The underlying chromiumoxide page, for raw CDP calls.
    pub fn page(&self) -> &Page {
        &self.page
    }

    /// The page's fake clock: set the date and move time on instead of waiting (see
    /// [`crate::clock`]). Nothing changes until [`crate::clock::Clock::install`].
    pub fn clock(&self) -> crate::clock::Clock<'_> {
        crate::clock::Clock::new(self)
    }

    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    pub fn set_timeout(&mut self, t: Duration) {
        self.timeout = t;
    }

    // ---------- navigation ----------

    /// Navigate and wait for the load event.
    pub async fn goto(&self, url: &str) -> Result<()> {
        self.traced("goto", url, "", async move {
            match tokio::time::timeout(self.timeout, self.page.goto(url)).await {
                Ok(r) => {
                    r?;
                    Ok(())
                }
                Err(_) => {
                    let shown =
                        crate::trace::mask_url(crate::sensitive::Scanner::default_ref(), url);
                    let msg = format!(
                        "Timeout {}ms navigating to {shown}",
                        self.timeout.as_millis()
                    );
                    Err(self.timeout_error("goto", url, msg, None).await)
                }
            }
        })
        .await
    }

    pub async fn reload(&self) -> Result<()> {
        self.traced("reload", "", "", async move {
            match tokio::time::timeout(self.timeout, self.page.reload()).await {
                Ok(r) => {
                    r?;
                    Ok(())
                }
                Err(_) => {
                    let msg = format!("Timeout {}ms reloading", self.timeout.as_millis());
                    Err(self.timeout_error("reload", "", msg, None).await)
                }
            }
        })
        .await
    }

    /// Go one entry back in the tab's history and wait until it is shown and its document has
    /// loaded (`readyState == "complete"`). Nothing to go back to: returns at once.
    pub async fn back(&self) -> Result<()> {
        self.traced("back", "", "", self.history_go(-1, "back"))
            .await
    }

    /// Go one entry forward in the tab's history, like [`Tab::back`].
    pub async fn forward(&self) -> Result<()> {
        self.traced("forward", "", "", self.history_go(1, "forward"))
            .await
    }

    /// Move `delta` entries through the history with `Page.navigateToHistoryEntry`. It does
    /// not wait for a load event: a page restored from the back-forward cache fires none, so
    /// waiting for one would sit out the whole timeout. It polls instead until the target
    /// entry is current and its document is complete, bounded by the tab timeout.
    async fn history_go(&self, delta: i64, action: &str) -> Result<()> {
        use chromiumoxide::cdp::browser_protocol::page::{
            GetNavigationHistoryParams, NavigateToHistoryEntryParams,
        };
        let deadline = Instant::now() + self.timeout;
        let h = self
            .page
            .execute(GetNavigationHistoryParams::default())
            .await?
            .result;
        let target = h.current_index + delta;
        let Some(entry) = usize::try_from(target).ok().and_then(|i| h.entries.get(i)) else {
            return Ok(()); // nothing to go back (or forward) to
        };
        self.page
            .execute(NavigateToHistoryEntryParams::new(entry.id))
            .await?;
        loop {
            let current = self
                .page
                .execute(GetNavigationHistoryParams::default())
                .await
                .map(|r| r.result.current_index)
                .ok();
            if current == Some(target) {
                let ready = self.eval("document.readyState").await.ok();
                if ready.as_ref().and_then(Value::as_str) == Some("complete") {
                    return Ok(());
                }
            }
            if Instant::now() >= deadline {
                let msg = format!(
                    "Timeout {}ms going {action} in the tab's history",
                    self.timeout.as_millis()
                );
                return Err(self.timeout_error(action, "", msg, None).await);
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    pub async fn url(&self) -> Result<String> {
        Ok(self.page.url().await?.unwrap_or_default())
    }

    pub async fn title(&self) -> Result<String> {
        Ok(self.page.get_title().await?.unwrap_or_default())
    }

    // ---------- JavaScript ----------

    /// Evaluate an expression in the page; promises are awaited and the result comes back as
    /// JSON. Throws become errors with the page's message.
    pub async fn eval(&self, expression: &str) -> Result<Value> {
        let params = EvaluateParams::builder()
            .expression(expression)
            .await_promise(true)
            .return_by_value(true)
            .user_gesture(true)
            .build()
            .map_err(|e| anyhow!(e))?;
        let r = self
            .liveness
            .guard(async { Ok(self.page.execute(params).await?) })
            .await?
            .result;
        if let Some(ex) = r.exception_details {
            let msg = ex.exception.and_then(|e| e.description).unwrap_or(ex.text);
            return Err(crate::error::Error::new(
                crate::error::ErrorKind::PageScript,
                format!("page script error: {msg}"),
            )
            .into());
        }
        Ok(r.result.value.unwrap_or(Value::Null))
    }

    /// Same as [`Tab::eval`]; named like Playwright's `page.evaluate`.
    pub async fn evaluate(&self, expression: &str) -> Result<Value> {
        self.eval(expression).await
    }

    /// Run `call` with `L` bound to the `window.__pneumatic` helpers, installing the helpers first if this document has
    /// not got them yet (new navigation).
    pub(crate) async fn helpers(&self, call: &str) -> Result<Value> {
        let expr = format!(
            "(window.__pneumatic && window.__pneumatic.v === '{}') ? (async (L) => ({call}))(window.__pneumatic) : '__pneumatic_missing__'",
            pneumatic_version()
        );
        let v = self.eval(&expr).await?;
        if v.as_str() == Some("__pneumatic_missing__") {
            self.eval(pneumatic_js()).await?;
            return self.eval(&expr).await;
        }
        Ok(v)
    }

    /// Poll until `expression` is truthy (Playwright's `wait_for_function`). Handy for Blazor:
    /// `!document.querySelector('.loading-overlay')`.
    pub async fn wait_for_function(&self, expression: &str) -> Result<Value> {
        let _busy = self.begin_busy("wait_for_function", expression);
        let start = Instant::now();
        let mut i = 0;
        let mut last;
        loop {
            match self.eval(expression).await {
                Ok(v) if truthy(&v) => return Ok(v),
                Ok(_) => last = "never truthy".into(),
                Err(e) if crate::liveness::is_final(&e) => return Err(e),
                Err(e) => last = e.to_string(),
            }
            if start.elapsed() >= self.timeout {
                let msg = format!(
                    "Timeout {}ms waiting for function: {last}",
                    self.timeout.as_millis()
                );
                return Err(self.timeout_error("wait_for_function", "", msg, None).await);
            }
            tokio::time::sleep(Duration::from_millis(POLL_MS[i.min(POLL_MS.len() - 1)])).await;
            i += 1;
        }
    }

    // ---------- waiting ----------

    /// Wait for an element to reach a state. Selectors: CSS, `text=Save`, `text="Save"`
    /// (exact), `xpath=//...`, or `ref=e12` from [`Tab::snapshot`].
    pub async fn wait_for(&self, selector: &str, state: State) -> Result<Value> {
        self.traced("wait_for", selector, state.js(), async move {
            self.wait_internal(selector, state.js(), false).await
        })
        .await
    }

    /// [`Tab::wait_for`] with its own timeout instead of the page's.
    pub async fn wait_for_within(
        &self,
        selector: &str,
        state: State,
        timeout: Duration,
    ) -> Result<Value> {
        self.traced("wait_for", selector, state.js(), async move {
            self.wait_until(selector, state.js(), false, None, timeout)
                .await
        })
        .await
    }

    async fn wait_internal(&self, selector: &str, state: &str, scroll: bool) -> Result<Value> {
        self.wait_at(selector, state, scroll, None).await
    }

    /// [`Tab::wait_internal`] with the point to act on moved to `pos` inside the element (the
    /// hit test then checks that point instead of the center).
    async fn wait_at(
        &self,
        selector: &str,
        state: &str,
        scroll: bool,
        pos: Option<Position>,
    ) -> Result<Value> {
        self.wait_until(selector, state, scroll, pos, self.timeout)
            .await
    }

    async fn wait_until(
        &self,
        selector: &str,
        state: &str,
        scroll: bool,
        pos: Option<Position>,
        timeout: Duration,
    ) -> Result<Value> {
        // text read off the screen: no element, so no page-side check (see crate::ocr)
        if let Some(sel) = crate::ocr::OcrSelector::parse(selector) {
            return self
                .ocr_wait(selector, sel?, state, scroll, pos, timeout)
                .await;
        }
        let pos = match pos {
            Some(p) => format!("{{x: {}, y: {}}}", p.x, p.y),
            None => "null".into(),
        };
        let call = |sel: &str| format!("L.check({sel}, {state:?}, {scroll}, {pos})");
        // the point comes back in the top page's viewport, also for an element in a frame from
        // another origin (and a click checks that nothing covers that frame)
        let reach = Reach {
            scroll,
            place: true,
            hit: state == "stable-click",
            ..Reach::default()
        };
        let _busy = self.begin_busy(if scroll { "act" } else { "wait_for" }, selector);
        let start = Instant::now();
        // every action scrolls its target into view; plain waits do not
        let blazor = self.blazor.lock().unwrap().clone();
        if scroll && let Some(b) = blazor {
            self.wait_for_blazor_until(&b, start + timeout, timeout)
                .await
                .map_err(|e| anyhow!("before acting on `{selector}`: {e}"))?;
        }
        let mut i = 0;
        let mut last;
        let mut seen = false;
        let mut heal_note = String::new();
        let mut heal_tried = false;
        loop {
            match self.pneumatic_sel(selector, reach, call).await {
                Ok(v) => {
                    if v.get("ok").and_then(Value::as_bool) == Some(true) {
                        if scroll {
                            self.learn_selector(selector).await;
                            self.note_page().await;
                        }
                        return Ok(v);
                    }
                    if v.get("count").and_then(Value::as_u64).unwrap_or(0) > 0 {
                        seen = true;
                    }
                    if v.get("fatal").and_then(Value::as_bool) == Some(true) {
                        return Err(crate::error::Error::new(
                            crate::error::ErrorKind::Selector,
                            v["reason"].as_str().unwrap_or("bad selector"),
                        )
                        .into());
                    }
                    last = v["reason"].as_str().unwrap_or("").to_string();
                }
                // the renderer crashed, the tab closed or the browser is gone: no use waiting
                Err(e) if crate::liveness::is_final(&e) => return Err(e),
                // a navigation in the middle of a check: just try again
                Err(e) => last = e.to_string(),
            }
            self.note_element(&last, seen);
            // self-healing (off unless set): the selector has found nothing for a while
            if !heal_tried
                && !seen
                && last == "no element matches"
                && self.heal_due(selector, start.elapsed(), timeout)
            {
                heal_tried = true;
                match self
                    .try_self_heal(selector, if scroll { "act" } else { "wait_for" })
                    .await
                {
                    Ok(true) => continue,
                    Ok(false) => {}
                    Err(why) => {
                        *self
                            .heal
                            .last_refusal
                            .lock()
                            .unwrap_or_else(|e| e.into_inner()) =
                            Some(format!("`{selector}`: {why}"));
                        heal_note = format!(" ({why})");
                    }
                }
            }
            if start.elapsed() >= timeout {
                let hint = if last == "no element matches" {
                    format!("{}{heal_note}", self.heal_hint(selector).await)
                } else {
                    String::new()
                };
                let msg = format!(
                    "Timeout {}ms waiting for `{selector}` to be {state}: {last}{hint}",
                    timeout.as_millis()
                );
                let action = if scroll { "act" } else { "wait_for" };
                return Err(self
                    .timeout_error(action, selector, msg, Some((last, seen)))
                    .await);
            }
            tokio::time::sleep(Duration::from_millis(POLL_MS[i.min(POLL_MS.len() - 1)])).await;
            i += 1;
        }
    }

    /// After "no element matches": name the elements the selector most likely meant, so a
    /// renamed button or a reworded label shows up in the failure message. A hint only: the
    /// action still fails.
    async fn heal_hint(&self, selector: &str) -> String {
        let r = tokio::time::timeout(Duration::from_secs(3), self.heal(selector, None, 3)).await;
        let Ok(Ok(v)) = r else {
            return String::new();
        };
        let lines: Vec<String> = v["candidates"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|c| c["score"].as_f64().unwrap_or(0.0) >= 0.4)
            .map(|c| {
                format!(
                    "{} ({:.2})",
                    c["selector"].as_str().unwrap_or("?"),
                    c["score"].as_f64().unwrap_or(0.0)
                )
            })
            .collect();
        if lines.is_empty() {
            String::new()
        } else {
            format!(
                ". Similar elements on the page now (has the selector changed?): {}",
                lines.join(", ")
            )
        }
    }

    // ---------- selectors for tests that keep working ----------

    /// What `selector` acts on: a stable selector for it (test id, role and name, label...),
    /// its fingerprint (role, name, label, text, ids; never a field's value) and whether it is a
    /// secret field. `{"count": 0}` when nothing matches. Turns a snapshot `ref=e12` into
    /// something a test can keep. `for_text_assertion`: the selector will be used to check the
    /// element's own text, so it is not built from that text.
    pub async fn describe(&self, selector: &str, for_text_assertion: bool) -> Result<Value> {
        let sel = serde_json::to_string(selector)?;
        self.helpers(&format!("L.describe({sel}, {for_text_assertion})"))
            .await
    }

    /// Elements a broken selector probably meant, best first: `{count, hints, candidates:
    /// [{selector, score, role, name, why}]}`. `fingerprint` is the one saved when the test was
    /// recorded (see [`Tab::describe`]); without it the selector's own text is used.
    pub async fn heal(
        &self,
        selector: &str,
        fingerprint: Option<&Value>,
        max: usize,
    ) -> Result<Value> {
        let sel = serde_json::to_string(selector)?;
        let fp = fingerprint
            .map(serde_json::to_string)
            .transpose()?
            .unwrap_or_else(|| "null".into());
        self.helpers(&format!("L.heal({sel}, {fp}, {max})")).await
    }

    /// The DevTools target id of this tab (to find it again from another process).
    pub fn target_id(&self) -> String {
        self.page.target_id().inner().clone()
    }

    // ---------- actions ----------

    pub async fn click(&self, selector: &str) -> Result<()> {
        self.click_with(selector, &ClickOptions::default()).await
    }

    /// Click with a button, click count, held modifiers or a point other than the center:
    /// `tab.click_with("#row", &ClickOptions::default().modifiers(["Shift"]))`. Waits like
    /// [`Tab::click`], with the hit test at the point that will be clicked.
    pub async fn click_with(&self, selector: &str, o: &ClickOptions) -> Result<()> {
        let action = match (o.button, o.click_count) {
            (MouseButton::Left, 2) => "dblclick",
            (MouseButton::Right, 1) => "right_click",
            (MouseButton::Left, 1) => "click",
            _ => "click_with",
        };
        let detail = describe_click(o);
        self.traced(action, selector, &detail, async move {
            let mods = modifier_mask(&o.modifiers)?;
            let (x, y) = self.action_point(selector, o.position).await?;
            self.click_at(x, y, o.button, o.click_count.max(1), mods, o.delay)
                .await
        })
        .await
    }

    /// Double-click: the page gets `mousedown`, `mouseup`, `click` twice, then `dblclick`.
    pub async fn dblclick(&self, selector: &str) -> Result<()> {
        self.click_with(selector, &ClickOptions::double()).await
    }

    /// Right-click: the page gets `mousedown`/`mouseup` with button 2 and `contextmenu`.
    pub async fn right_click(&self, selector: &str) -> Result<()> {
        self.click_with(selector, &ClickOptions::right()).await
    }

    /// Move the mouse over an element (its center, or `position` inside it), after the same
    /// waits as a click. Menus that open on hover open.
    pub async fn hover(&self, selector: &str, position: Option<Position>) -> Result<()> {
        self.traced("hover", selector, "", async move {
            let (x, y) = self.action_point(selector, position).await?;
            self.mouse_move(x, y, 1).await
        })
        .await
    }

    /// Drag `source` onto `target` with the left button, like Playwright's `drag_to`: move to
    /// the source, press, move to the target in [`DragOptions::steps`] moves, release. Works for
    /// pointer-driven drags (sliders, sortable lists) and for HTML5 `draggable` elements: when the
    /// page starts an HTML5 drag, the browser hands it over and the driver delivers `dragenter`,
    /// `dragover` and `drop` to the target the way a real drop does.
    pub async fn drag_to(&self, source: &str, target: &str, o: &DragOptions) -> Result<()> {
        self.traced("drag_to", source, target, async move {
            let (sx, sy) = self.action_point(source, o.source_position).await?;
            self.mouse_move(sx, sy, 1).await?;
            self.mouse_down(MouseButton::Left).await?;
            let r = async {
                // the target is checked with the button down, after the source was grabbed
                let (tx, ty) = self.drop_point(target, o.target_position).await?;
                self.mouse_move(tx, ty, o.steps).await
            }
            .await;
            let up = self.mouse_up(MouseButton::Left).await;
            r.and(up)
        })
        .await
    }

    /// Drag an element by an offset in CSS pixels (a slider thumb, a splitter, a column edge):
    /// press on it, move `dx`, `dy` in [`DragOptions::steps`] moves, release.
    pub async fn drag_by(&self, source: &str, dx: f64, dy: f64, o: &DragOptions) -> Result<()> {
        self.traced("drag_by", source, &format!("{dx}, {dy}"), async move {
            let (sx, sy) = self.action_point(source, o.source_position).await?;
            self.mouse_move(sx, sy, 1).await?;
            self.mouse_down(MouseButton::Left).await?;
            let r = self.mouse_move(sx + dx, sy + dy, o.steps).await;
            let up = self.mouse_up(MouseButton::Left).await;
            r.and(up)
        })
        .await
    }

    /// Wait until the element can take a click at `pos` (or its center), scrolled into view,
    /// and return that point in the viewport.
    async fn action_point(&self, selector: &str, pos: Option<Position>) -> Result<(f64, f64)> {
        let v = self.wait_at(selector, "stable-click", true, pos).await?;
        point_of(&v)
    }

    /// Where to drop: the target must be visible and still, but the hit test is skipped,
    /// because a page may draw the dragged item or a placeholder over it while dragging.
    /// The button is already down on the source here, so the page is scrolled only when the
    /// target is out of view: scrolling moves the source away under the pressed pointer, and
    /// Chrome and Edge then never start an HTML5 drag.
    async fn drop_point(&self, selector: &str, pos: Option<Position>) -> Result<(f64, f64)> {
        let v = self.wait_at(selector, "stable", false, pos).await?;
        let (x, y) = point_of(&v)?;
        let view = self.eval("[innerWidth, innerHeight]").await?;
        let (w, h) = (
            view[0].as_f64().unwrap_or(0.0),
            view[1].as_f64().unwrap_or(0.0),
        );
        if x >= 0.0 && y >= 0.0 && x < w && y < h {
            return Ok((x, y));
        }
        let v = self.wait_at(selector, "stable", true, pos).await?;
        point_of(&v)
    }

    // ---------- the mouse itself (Playwright's page.mouse) ----------

    /// Move the mouse to a viewport point in `steps` moves. With the left button down this
    /// may start an HTML5 drag (see [`Tab::drag_to`]).
    pub async fn mouse_move(&self, x: f64, y: f64, steps: u32) -> Result<()> {
        let mut m = self.mouse.lock().await;
        for (px, py) in path((m.x, m.y), (x, y), steps) {
            m.x = px;
            m.y = py;
            if let Some(data) = m.drag.clone() {
                self.drag_event(DispatchDragEventType::DragOver, px, py, data)
                    .await?;
                continue;
            }
            self.mouse_event(DispatchMouseEventType::MouseMoved, &m, None, 0, 0)
                .await?;
            m.placed = true;
            if m.intercept.is_some() {
                self.catch_drag(&mut m).await?;
            }
        }
        Ok(())
    }

    /// Press a button where the mouse is.
    pub async fn mouse_down(&self, button: MouseButton) -> Result<()> {
        let mut m = self.mouse.lock().await;
        if button == MouseButton::Left && m.intercept.is_none() {
            // ask the browser to hand over any HTML5 drag this press starts
            let _ = self.helpers("L.armDrag()").await;
            let stream = self.page.event_listener::<EventDragIntercepted>().await?;
            self.page
                .execute(SetInterceptDragsParams::new(true))
                .await?;
            m.intercept = Some(stream);
        }
        m.buttons |= button.bit();
        self.mouse_event(DispatchMouseEventType::MousePressed, &m, Some(button), 1, 0)
            .await
    }

    /// Release a button where the mouse is. During an HTML5 drag this drops.
    pub async fn mouse_up(&self, button: MouseButton) -> Result<()> {
        let mut m = self.mouse.lock().await;
        m.buttons &= !button.bit();
        if button == MouseButton::Left {
            let ended = self.stop_intercepting(&mut m).await;
            if let Some(data) = m.drag.take() {
                // a native drop sends no mouseup to the page (Playwright does the same)
                let r = self
                    .drag_event(DispatchDragEventType::Drop, m.x, m.y, data)
                    .await;
                return r.and(ended);
            }
            ended?;
        }
        self.mouse_event(
            DispatchMouseEventType::MouseReleased,
            &m,
            Some(button),
            1,
            0,
        )
        .await
    }

    /// Click at a viewport point (`page.mouse.click`).
    pub async fn mouse_click(&self, x: f64, y: f64, o: &ClickOptions) -> Result<()> {
        let mods = modifier_mask(&o.modifiers)?;
        self.click_at(x, y, o.button, o.click_count.max(1), mods, o.delay)
            .await
    }

    /// Turn the wheel at the mouse (`page.mouse.wheel`): positive `dy` scrolls down. Deltas
    /// are CSS pixels, also on an emulated device with a pixel ratio above 1.
    pub async fn mouse_wheel(&self, dx: f64, dy: f64) -> Result<()> {
        let scale = *self.viewport_scale.lock().unwrap();
        let m = self.mouse.lock().await;
        let p = DispatchMouseEventParams::builder()
            .r#type(DispatchMouseEventType::MouseWheel)
            .x(m.x)
            .y(m.y)
            .delta_x(dx * scale)
            .delta_y(dy * scale)
            .build()
            .map_err(|e| anyhow!(e))?;
        self.page.execute(p).await?;
        Ok(())
    }

    async fn click_at(
        &self,
        x: f64,
        y: f64,
        button: MouseButton,
        count: u32,
        mods: i64,
        delay: Duration,
    ) -> Result<()> {
        let mut m = self.mouse.lock().await;
        // Chrome answers a move only at its next frame (17 ms in the headless shell); when the
        // mouse is already there the press goes to the same point, so skip it, as Playwright does
        if !(m.placed && m.x == x && m.y == y && m.drag.is_none()) {
            m.x = x;
            m.y = y;
            self.mouse_event(DispatchMouseEventType::MouseMoved, &m, None, 0, mods)
                .await?;
            m.placed = true;
        }
        // a double click is two press/release pairs counting 1 then 2, as in a real browser
        for n in 1..=i64::from(count) {
            m.buttons |= button.bit();
            self.mouse_event(
                DispatchMouseEventType::MousePressed,
                &m,
                Some(button),
                n,
                mods,
            )
            .await?;
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            m.buttons &= !button.bit();
            self.mouse_event(
                DispatchMouseEventType::MouseReleased,
                &m,
                Some(button),
                n,
                mods,
            )
            .await?;
        }
        Ok(())
    }

    async fn mouse_event(
        &self,
        kind: DispatchMouseEventType,
        m: &MouseState,
        button: Option<MouseButton>,
        click_count: i64,
        modifiers: i64,
    ) -> Result<()> {
        let mut b = DispatchMouseEventParams::builder()
            .r#type(kind)
            .x(m.x)
            .y(m.y)
            .buttons(m.buttons)
            .modifiers(modifiers);
        b = match button {
            Some(btn) => b.button(btn.cdp()).click_count(click_count),
            None => b.button(held_button(m.buttons)),
        };
        self.page
            .execute(b.build().map_err(|e| anyhow!(e))?)
            .await?;
        Ok(())
    }

    async fn drag_event(
        &self,
        kind: DispatchDragEventType,
        x: f64,
        y: f64,
        data: DragData,
    ) -> Result<()> {
        let p = DispatchDragEventParams::builder()
            .r#type(kind)
            .x(x)
            .y(y)
            .data(data)
            .build()
            .map_err(|e| anyhow!(e))?;
        self.page.execute(p).await?;
        Ok(())
    }

    /// After a move with the left button down: if the page started an HTML5 drag, take the
    /// drag the browser intercepted and enter the element under the mouse with it.
    async fn catch_drag(&self, m: &mut MouseState) -> Result<()> {
        let started = matches!(self.helpers("L.dragStarted()").await, Ok(Value::Bool(true)));
        let Some(stream) = m.intercept.as_mut() else {
            return Ok(());
        };
        let wait = if started {
            Duration::from_secs(2)
        } else {
            Duration::ZERO
        };
        let got = if wait.is_zero() {
            futures::FutureExt::now_or_never(stream.next()).flatten()
        } else {
            tokio::time::timeout(wait, stream.next())
                .await
                .ok()
                .flatten()
        };
        if let Some(ev) = got {
            self.stop_intercepting(m).await?;
            let (x, y) = (m.x, m.y);
            self.drag_event(DispatchDragEventType::DragEnter, x, y, ev.data.clone())
                .await?;
            self.drag_event(DispatchDragEventType::DragOver, x, y, ev.data.clone())
                .await?;
            m.drag = Some(ev.data.clone());
        } else if started {
            // dragstart fired but the page cancelled it (preventDefault): no drag to deliver
            self.stop_intercepting(m).await?;
        }
        Ok(())
    }

    async fn stop_intercepting(&self, m: &mut MouseState) -> Result<()> {
        if m.intercept.take().is_some() {
            self.page
                .execute(SetInterceptDragsParams::new(false))
                .await?;
        }
        Ok(())
    }

    /// Typed text as a trace shows it. Whether the field is for a password is asked of the page,
    /// since a selector (`ref=e12`, `#txtCred`) need not say so; when the page cannot answer,
    /// only the length is kept.
    async fn typed_detail(&self, selector: &str, text: &str) -> String {
        if !self.trace.lock().is_ok_and(|t| t.is_some()) {
            return String::new();
        }
        let hidden = || mask_typed(Scanner::default_ref(), "password", text);
        let Ok(sel) = serde_json::to_string(selector) else {
            return hidden();
        };
        let js = format!(
            "(() => {{ const el = L.first({sel}); return !!el && !L.isSecret(el, ''); }})()"
        );
        match self.helpers(&js).await {
            Ok(Value::Bool(true)) => mask_typed(Scanner::default_ref(), selector, text),
            _ => hidden(),
        }
    }

    /// Replace the field's value, like Playwright's `fill`: select what is there, insert the
    /// new text in one input event, then fire `change` (Blazor `@bind` updates on change).
    pub async fn fill(&self, selector: &str, text: &str) -> Result<()> {
        self.traced(
            "fill",
            selector,
            &self.typed_detail(selector, text).await,
            async move {
                self.wait_internal(selector, "editable", true).await?;
                self.pneumatic_sel(selector, FOCUS, |s| format!("L.focusAndClear({s})"))
                    .await?;
                if text.is_empty() {
                    self.press("Backspace").await?;
                } else {
                    self.page.execute(InsertTextParams::new(text)).await?;
                }
                self.pneumatic_sel(selector, Reach::default(), |s| format!("L.fireChange({s})"))
                    .await?;
                Ok(())
            },
        )
        .await
    }

    /// Type one key at a time (keydown/keypress/input/keyup per character), for fields that
    /// react to each keystroke. Does not clear the field first.
    pub async fn type_text(&self, selector: &str, text: &str, delay: Duration) -> Result<()> {
        self.traced(
            "type",
            selector,
            &self.typed_detail(selector, text).await,
            async move {
                self.wait_internal(selector, "editable", true).await?;
                self.pneumatic_sel(selector, FOCUS, |s| format!("L.first({s}).focus()"))
                    .await?;
                for ch in text.chars() {
                    self.key_event(&ch.to_string(), 0).await?;
                    if !delay.is_zero() {
                        tokio::time::sleep(delay).await;
                    }
                }
                Ok(())
            },
        )
        .await
    }

    /// Press a key on whatever has focus: `Enter`, `Tab`, `Escape`, `ArrowDown`, `a`,
    /// `Control+A`, `Shift+Tab`.
    pub async fn press(&self, combo: &str) -> Result<()> {
        self.traced("press", "", combo, async move {
            let parts: Vec<&str> = combo.split('+').collect();
            let (key, mods) = parts.split_last().ok_or_else(|| anyhow!("empty key"))?;
            self.key_event(key, modifier_mask(mods)?).await
        })
        .await
    }

    /// Focus the element first, then press the key.
    pub async fn press_on(&self, selector: &str, combo: &str) -> Result<()> {
        self.traced("press", selector, combo, async move {
            self.wait_internal(selector, "visible", true).await?;
            self.pneumatic_sel(selector, FOCUS, |s| format!("L.first({s}).focus()"))
                .await?;
            self.press(combo).await
        })
        .await
    }

    /// One key press (down and up) with a DevTools modifier mask; used by the WebDriver
    /// server for Send Keys and key actions.
    pub(crate) async fn key_event(&self, key: &str, modifiers: i64) -> Result<()> {
        let def = chromiumoxide::keys::USKEYBOARD_LAYOUT
            .iter()
            .find(|k| k.key == key);
        let mut b = DispatchKeyEventParams::builder()
            .key(key)
            .modifiers(modifiers);
        // Text is produced only for printable keys without Ctrl/Alt/Meta.
        let text: Option<String> = if modifiers & 7 != 0 {
            None
        } else if let Some(d) = def {
            d.text
                .map(String::from)
                .or_else(|| (d.key.chars().count() == 1).then(|| d.key.to_string()))
        } else if key.chars().count() == 1 {
            Some(key.to_string())
        } else {
            None
        };
        if let Some(d) = def {
            b = b
                .code(d.code)
                .windows_virtual_key_code(d.key_code)
                .native_virtual_key_code(d.key_code);
        }
        let down_type = if let Some(t) = &text {
            b = b.text(t.clone()).unmodified_text(t.clone());
            DispatchKeyEventType::KeyDown
        } else {
            DispatchKeyEventType::RawKeyDown
        };
        let down = b
            .clone()
            .r#type(down_type)
            .build()
            .map_err(|e| anyhow!(e))?;
        self.page.execute(down).await?;
        let up = DispatchKeyEventParams::builder()
            .r#type(DispatchKeyEventType::KeyUp)
            .key(key)
            .modifiers(modifiers);
        let up = if let Some(d) = def {
            up.code(d.code)
                .windows_virtual_key_code(d.key_code)
                .native_virtual_key_code(d.key_code)
        } else {
            up
        };
        self.page
            .execute(up.build().map_err(|e| anyhow!(e))?)
            .await?;
        Ok(())
    }

    /// Pick options in a `<select>` by value or visible label.
    pub async fn select_option(&self, selector: &str, values: &[&str]) -> Result<()> {
        self.traced("select_option", selector, &values.join(", "), async move {
            self.wait_internal(selector, "enabled", true).await?;
            let vals = serde_json::to_string(values)?;
            let v = self
                .pneumatic_sel(selector, Reach::default(), |s| {
                    format!("L.selectOption({s}, {vals})")
                })
                .await?;
            if v["ok"].as_bool() != Some(true) {
                bail!(
                    "select_option `{selector}`: {}",
                    v["reason"].as_str().unwrap_or("")
                );
            }
            Ok(())
        })
        .await
    }

    /// Check or uncheck a checkbox/radio (clicks only if it needs to change).
    pub async fn set_checked(&self, selector: &str, checked: bool) -> Result<()> {
        self.traced(
            "set_checked",
            selector,
            if checked { "true" } else { "false" },
            async move {
                self.wait_internal(selector, "enabled", false).await?;
                let now = self
                    .pneumatic_sel(selector, Reach::default(), |s| {
                        format!("L.first({s}).checked")
                    })
                    .await?;
                if now.as_bool() != Some(checked) {
                    self.click(selector).await?;
                }
                Ok(())
            },
        )
        .await
    }

    // ---------- reading ----------

    /// Visible text of the first match (waits for it to be attached).
    pub async fn text(&self, selector: &str) -> Result<String> {
        self.wait_for(selector, State::Attached).await?;
        let v = self
            .pneumatic_sel(selector, Reach::default(), |s| {
                format!("(e => e.innerText ?? e.textContent)(L.first({s}))")
            })
            .await?;
        Ok(v.as_str().unwrap_or("").to_string())
    }

    pub async fn input_value(&self, selector: &str) -> Result<String> {
        self.wait_for(selector, State::Attached).await?;
        let v = self
            .pneumatic_sel(selector, Reach::default(), |s| {
                format!("L.first({s}).value")
            })
            .await?;
        Ok(v.as_str().unwrap_or("").to_string())
    }

    pub async fn attribute(&self, selector: &str, name: &str) -> Result<Option<String>> {
        self.wait_for(selector, State::Attached).await?;
        let n = serde_json::to_string(name)?;
        let v = self
            .pneumatic_sel(selector, Reach::default(), |s| {
                format!("L.first({s}).getAttribute({n})")
            })
            .await?;
        Ok(v.as_str().map(String::from))
    }

    /// No waiting: is it visible right now?
    pub async fn is_visible(&self, selector: &str) -> Result<bool> {
        let v = self
            .pneumatic_sel(selector, Reach::default(), |s| {
                format!("(e => !!e && L.isVisible(e))(L.first({s}))")
            })
            .await?;
        Ok(v.as_bool().unwrap_or(false))
    }

    pub async fn count(&self, selector: &str) -> Result<usize> {
        let v = self
            .pneumatic_sel(selector, Reach::default(), |s| {
                format!("L.queryAll({s}).length")
            })
            .await?;
        Ok(v.as_u64().unwrap_or(0) as usize)
    }

    /// Text of every match, e.g. a table column, to compare with rows from SQL Server.
    pub async fn all_texts(&self, selector: &str) -> Result<Vec<String>> {
        let v = self
            .pneumatic_sel(selector, Reach::default(), |s| {
                format!("L.queryAll({s}).map(e => (e.innerText ?? e.textContent ?? '').trim())")
            })
            .await?;
        Ok(v.as_array()
            .map(|a| {
                a.iter()
                    .map(|x| x.as_str().unwrap_or("").to_string())
                    .collect()
            })
            .unwrap_or_default())
    }

    /// Everything the web-first assertions need about a selector, read in one call without
    /// waiting: `{count, texts, attached, visible, enabled, editable, checked, focused, text,
    /// value, values, attr, classes}` (state fields describe the first visible match).
    pub async fn probe(&self, selector: &str, attr: Option<&str>) -> Result<Value> {
        if let Some(sel) = crate::ocr::OcrSelector::parse(selector) {
            return self.ocr_probe(&sel?).await;
        }
        let a = serde_json::to_string(&attr)?;
        let v = self
            .pneumatic_sel(selector, Reach::default(), |s| format!("L.probe({s}, {a})"))
            .await?;
        if let Some(e) = v.get("error").and_then(Value::as_str) {
            bail!("{e}");
        }
        Ok(v)
    }

    /// What a selector matches right now, without waiting or acting: `{count, items: [{ref,
    /// role, name, visible, enabled}]}`. Each `ref` works as `ref=e12` in other calls.
    pub async fn locate(&self, selector: &str, max: usize) -> Result<Value> {
        let sel = serde_json::to_string(selector)?;
        let v = self.helpers(&format!("L.locate({sel}, {max})")).await?;
        if let Some(e) = v.get("error").and_then(Value::as_str) {
            bail!("{e}");
        }
        Ok(v)
    }

    /// Accessibility-style outline of the page with `[ref=eN]` handles, the same idea as
    /// Playwright MCP's snapshot. Refs work as selectors (`ref=e5`) until the next snapshot.
    pub async fn snapshot(&self) -> Result<String> {
        let v = self.helpers("L.snapshot(1500)").await?;
        Ok(v.as_str().unwrap_or("").to_string())
    }

    // ---------- output ----------

    pub async fn screenshot(&self, full_page: bool) -> Result<Vec<u8>> {
        let p = ScreenshotParams::builder()
            .format(CaptureScreenshotFormat::Png)
            .full_page(full_page)
            .build();
        Ok(self.page.screenshot(p).await?)
    }

    /// Screenshot of the first visible match (scrolled into view first), PNG.
    pub async fn element_screenshot(&self, selector: &str) -> Result<Vec<u8>> {
        self.wait_internal(selector, "visible", false).await?;
        // the box in the top page's viewport (frames add their offset), then page coordinates
        let reach = Reach {
            scroll: true,
            place: true,
            ..Reach::default()
        };
        let r = self
            .pneumatic_sel(selector, reach, |s| {
                format!(
                    "(e => {{ e.scrollIntoView({{block:'center',inline:'center'}}); \
                     const r = e.getBoundingClientRect(), o = L.frameOffset(e); \
                     return {{ok: true, x: r.left + o.x, y: r.top + o.y, \
                     box: {{x: r.left + o.x, y: r.top + o.y, width: r.width, height: r.height}}}}; }})\
                     (L.queryAll({s}).find(L.isVisible) || L.first({s}))"
                )
            })
            .await?;
        let scroll = self.eval("[scrollX, scrollY]").await?;
        let f = |k: &str| {
            r["box"][k]
                .as_f64()
                .ok_or_else(|| anyhow!("no box for `{selector}`"))
        };
        let (w, h) = (f("width")?, f("height")?);
        if w < 1.0 || h < 1.0 {
            bail!("`{selector}` has no size to capture");
        }
        let clip = chromiumoxide::cdp::browser_protocol::page::Viewport {
            x: f("x")? + scroll[0].as_f64().unwrap_or(0.0),
            y: f("y")? + scroll[1].as_f64().unwrap_or(0.0),
            width: w,
            height: h,
            scale: 1.0,
        };
        let p = ScreenshotParams::builder()
            .format(CaptureScreenshotFormat::Png)
            .clip(clip)
            .capture_beyond_viewport(true)
            .build();
        Ok(self.page.screenshot(p).await?)
    }

    /// Print to PDF (headless only), backgrounds on, Letter size.
    pub async fn pdf(&self) -> Result<Vec<u8>> {
        let p = PrintToPdfParams {
            print_background: Some(true),
            ..Default::default()
        };
        Ok(self.page.pdf(p).await?)
    }

    // ---------- tracing ----------

    /// Start recording a trace of every action (see [`crate::trace`]). Replaces a trace in
    /// progress without saving it. `TraceMode::Off` does nothing.
    pub fn start_trace(&self, opts: TraceOptions) -> Result<()> {
        if opts.mode == TraceMode::Off {
            return Ok(());
        }
        let r = Recorder::new(opts, now())?;
        *self.trace.lock().map_err(|_| anyhow!("trace lock"))? = Some(r);
        Ok(())
    }

    /// Attach a fact to the running trace (no-op when not tracing), e.g. the watchdog's
    /// resource usage: `tab.trace_meta("resources", &usage.summary())`.
    pub fn trace_meta(&self, key: &str, value: &str) {
        if let Ok(mut g) = self.trace.lock()
            && let Some(r) = g.as_mut()
        {
            r.set_meta(key, value);
        }
    }

    /// Record a named test step that started at `started` and has just ended (Playwright's
    /// `test.step`) as an entry of the running trace; no-op when not tracing.
    pub async fn trace_step(
        &self,
        title: &str,
        started: std::time::Instant,
        error: Option<String>,
    ) {
        if !self.is_tracing() {
            return;
        }
        let start = now() - started.elapsed().as_secs_f64();
        if let Err(e) = self.record_step("step", title, "", start, error).await {
            tracing::warn!("trace step not recorded: {e}");
        }
    }

    pub fn is_tracing(&self) -> bool {
        self.trace.lock().map(|g| g.is_some()).unwrap_or(false)
    }

    /// Stop and write the trace. Returns the folder (open its `index.html`), or `None` when no
    /// trace was running or `retain-on-failure` dropped a passing test's trace.
    pub fn stop_trace(&self, passed: Option<bool>) -> Result<Option<std::path::PathBuf>> {
        let r = self.trace.lock().map_err(|_| anyhow!("trace lock"))?.take();
        match r {
            Some(r) => r.finish(passed, &self.observations(), now()),
            None => Ok(None),
        }
    }

    async fn traced<T>(
        &self,
        action: &str,
        target: &str,
        detail: &str,
        f: impl Future<Output = Result<T>>,
    ) -> Result<T> {
        // a crash, a closed tab or a lost browser ends the action at once
        let f = self.liveness.guard(f);
        let _busy = self.begin_busy(action, target);
        if !action.starts_with("wait") && !self.in_action.load(Ordering::SeqCst) {
            self.set_action_mark(now());
        }
        if !self.is_tracing() || self.in_action.swap(true, Ordering::SeqCst) {
            return f.await;
        }
        let start = now();
        let guard = ResetOnDrop(&self.in_action);
        let r = f.await;
        drop(guard);
        let error = r.as_ref().err().map(|e| e.to_string());
        if let Err(e) = self.record_step(action, target, detail, start, error).await {
            tracing::warn!("trace step not recorded: {e}");
        }
        r
    }

    async fn record_step(
        &self,
        action: &str,
        target: &str,
        detail: &str,
        start: f64,
        error: Option<String>,
    ) -> Result<()> {
        let (shots, snaps, quality) = match self.trace.lock() {
            Ok(g) => match g.as_ref() {
                Some(r) => (r.opts.screenshots, r.opts.snapshots, r.opts.quality),
                None => return Ok(()),
            },
            Err(_) => return Ok(()),
        };
        let screenshot = if shots {
            let p = ScreenshotParams::builder()
                .format(CaptureScreenshotFormat::Jpeg)
                .quality(quality)
                .build();
            tokio::time::timeout(Duration::from_secs(5), self.page.screenshot(p))
                .await
                .ok()
                .and_then(|r| r.ok())
        } else {
            None
        };
        let snapshot = if snaps {
            match tokio::time::timeout(Duration::from_secs(5), self.helpers("L.snapshot(400)"))
                .await
            {
                Ok(Ok(v)) => v.as_str().map(String::from),
                _ => None,
            }
        } else {
            None
        };
        let url = self.page.url().await.ok().flatten().unwrap_or_default();
        let input = StepInput {
            action: action.into(),
            target: target.into(),
            detail: detail.into(),
            start,
            end: now(),
            error,
            url,
            screenshot,
            snapshot,
        };
        let obs = self.observations();
        if let Ok(mut g) = self.trace.lock()
            && let Some(r) = g.as_mut()
        {
            r.push(input, &obs)?;
        }
        Ok(())
    }

    // ---------- recorded traffic ----------

    pub fn observations(&self) -> Observations {
        self.obs.lock().map(|g| g.clone()).unwrap_or_default()
    }

    /// Change the recorded traffic in place (the sidecar in [`crate::watch`] adds what it
    /// recorded before it took the page over).
    pub fn update_observations<R>(&self, f: impl FnOnce(&mut Observations) -> R) -> Option<R> {
        self.obs.lock().ok().map(|mut g| f(&mut g))
    }

    /// Body of a recorded response (by [`crate::observe::ResponseInfo::request_id`]), as text.
    /// Chrome keeps bodies only while the page that loaded them is open and its buffer has
    /// room, so this returns `None` for older or evicted responses and for binary bodies.
    pub async fn response_body(&self, request_id: &str) -> Result<Option<String>> {
        use base64::Engine;
        use chromiumoxide::cdp::browser_protocol::network::GetResponseBodyParams;
        let r = match self
            .page
            .execute(GetResponseBodyParams::new(request_id.to_string()))
            .await
        {
            Ok(r) => r.result,
            Err(_) => return Ok(None),
        };
        if r.base64_encoded {
            let bytes = base64::engine::general_purpose::STANDARD.decode(r.body)?;
            return Ok(String::from_utf8(bytes).ok());
        }
        Ok(Some(r.body))
    }

    pub fn clear_observations(&self) {
        if let Ok(mut g) = self.obs.lock() {
            g.clear();
        }
    }

    pub async fn close(self) -> Result<()> {
        for t in &self.tasks {
            t.abort();
        }
        let page = self.page.clone();
        drop(self);
        page.close().await?;
        Ok(())
    }
}

impl Drop for Tab {
    fn drop(&mut self) {
        for t in &self.tasks {
            t.abort();
        }
    }
}

/// Clears the in-action flag even if the action's future is dropped half way.
struct ResetOnDrop<'a>(&'a AtomicBool);

impl Drop for ResetOnDrop<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

/// The viewport point in a [`Tab`] check result.
fn point_of(v: &Value) -> Result<(f64, f64)> {
    Ok((
        v["x"]
            .as_f64()
            .ok_or_else(|| anyhow!("no point to act on"))?,
        v["y"]
            .as_f64()
            .ok_or_else(|| anyhow!("no point to act on"))?,
    ))
}

/// The button a move reports: the first one held, or none.
fn held_button(buttons: i64) -> chromiumoxide::cdp::browser_protocol::input::MouseButton {
    use chromiumoxide::cdp::browser_protocol::input::MouseButton as B;
    if buttons & 1 != 0 {
        B::Left
    } else if buttons & 2 != 0 {
        B::Right
    } else if buttons & 4 != 0 {
        B::Middle
    } else {
        B::None
    }
}

/// How a click reads in a trace: `right`, `x2`, `Shift`, `at 5,5`.
fn describe_click(o: &ClickOptions) -> String {
    let mut parts = Vec::new();
    if o.button != MouseButton::Left {
        parts.push(o.button.name().to_string());
    }
    if o.click_count > 1 {
        parts.push(format!("x{}", o.click_count));
    }
    if !o.modifiers.is_empty() {
        parts.push(o.modifiers.join("+"));
    }
    if let Some(p) = o.position {
        parts.push(format!("at {},{}", p.x, p.y));
    }
    parts.join(" ")
}
