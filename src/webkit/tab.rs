//! One WebKit tab (a WebDriver window handle) with the same core as [`crate::firefox::FirefoxTab`].
//! Every wait and element check runs the same `pneumatic.js` helpers Chrome and Firefox run;
//! only the transport differs: classic WebDriver's `/execute/async` instead of
//! `script.evaluate`, and `/actions` for the mouse and keyboard.
//!
//! Classic WebDriver has no preload scripts, so the page helpers are installed on first use in
//! each document, and the Blazor circuit hook is put in while a page started by
//! [`WebKitTab::goto`] or [`WebKitTab::reload`] is still loading (see [`WebKitTab::goto`]).

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use base64::Engine;
use serde_json::{Value, json};

use super::client::{Session, error_code};
use crate::blazor::{BlazorState, BlazorWait};
use crate::expect::{Cond, TextMatch, check, poll};
use crate::firefox::keys::combo_actions;
use crate::tab::{State, pneumatic_js, pneumatic_version};

/// Playwright's polling intervals, as [`crate::Tab`] uses them.
const POLL_MS: [u64; 5] = [0, 20, 100, 100, 500];

/// The key W3C WebDriver uses for an element reference.
const ELEMENT_KEY: &str = "element-6066-11e4-a52e-4f735466cecf";

pub struct WebKitTab {
    session: Arc<Session>,
    handle: String,
    timeout: Duration,
    blazor: Mutex<Option<BlazorWait>>,
    hook: bool,
}

fn state_js(s: State) -> &'static str {
    match s {
        State::Attached => "attached",
        State::Visible => "visible",
        State::Hidden => "hidden",
        State::Detached => "detached",
        State::Enabled => "enabled",
        State::Editable => "editable",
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

/// In-page code shared by both ways of running an expression: the result goes back as JSON
/// text (so `undefined` and `NaN` become `null`, as in the other browsers, and an element does
/// not turn into a WebDriver reference), errors as their message.
const EVAL_PRELUDE: &str = r#"const __pn_done = arguments[arguments.length - 1];
const __pn_json = (v) => { if (v === undefined) return 'null'; try { const s = JSON.stringify(v); return s === undefined ? 'null' : s; } catch (e) { return JSON.stringify(String(v)); } };
const __pn_msg = (e) => (e && e.message !== undefined) ? (e.name && e.name !== 'Error' ? e.name + ': ' : '') + String(e.message) : String(e);
const __pn_ok = (v) => __pn_done(['ok', __pn_json(v)]);
const __pn_err = (e) => __pn_done(['err', __pn_msg(e)]);
"#;

/// An `/execute/async` body that evaluates `expression` (promises awaited). Written into the
/// function body itself, so a page's Content-Security-Policy that forbids `eval` does not
/// stop it.
pub(crate) fn eval_body(expression: &str) -> String {
    let e = expression.trim().trim_end_matches(';');
    format!(
        "{EVAL_PRELUDE}try {{ Promise.resolve((async () => (\n{e}\n))()).then(__pn_ok, __pn_err); }} catch (e) {{ __pn_err(e); }}"
    )
}

/// The fallback for code that is not one expression (several statements): indirect `eval` of
/// the source, passed as the first argument, which gives the value of the last statement.
pub(crate) fn program_body() -> String {
    format!(
        "{EVAL_PRELUDE}try {{ Promise.resolve((0, eval)(arguments[0])).then(__pn_ok, __pn_err); }} catch (e) {{ __pn_err(e); }}"
    )
}

/// The value `/execute/async` gave back for [`eval_body`] or [`program_body`].
pub(crate) fn eval_result(v: &Value) -> Result<Value> {
    match (v[0].as_str(), v[1].as_str()) {
        (Some("ok"), Some(json)) => Ok(serde_json::from_str(json)?),
        (Some("err"), Some(msg)) => bail!("page script error: {msg}"),
        _ => bail!("unexpected script result from the driver: {v}"),
    }
}

fn is_syntax_error(e: &anyhow::Error) -> bool {
    let s = e.to_string();
    error_code(e) == Some("javascript error") && (s.contains("SyntaxError") || s.contains("Syntax"))
}

/// What a navigation waits for once the command is sent.
#[derive(Clone, Copy, PartialEq)]
enum Nav {
    Goto,
    Reload,
    History,
}

/// A token unique to one navigation, to tell the old document from the new one.
fn nav_token() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("pn{:x}{:x}", t, N.fetch_add(1, Ordering::Relaxed))
}

/// The script polled while a navigation runs: which document is showing (the old one still
/// carries the token), how far it has loaded, and whether the old one is unloading. In a new
/// document it puts in the Blazor hook as early as it can.
pub(crate) fn nav_poll_body(token: &str, hook: bool) -> String {
    let t = serde_json::to_string(token).unwrap_or_default();
    let hook = if hook { crate::blazor::HOOK_JS } else { "" };
    format!(
        "if (window.__pneumaticNav === {t}) return ['old', document.readyState, location.href, !!window.__pneumaticLeaving];\n{hook}\nreturn ['new', document.readyState, location.href, false];"
    )
}

/// Marks the current document before a navigation.
pub(crate) fn nav_mark_body(token: &str) -> String {
    let t = serde_json::to_string(token).unwrap_or_default();
    format!(
        "window.__pneumaticNav = {t}; window.__pneumaticLeaving = false; addEventListener('beforeunload', () => {{ window.__pneumaticLeaving = true; }}); addEventListener('pagehide', () => {{ window.__pneumaticLeaving = true; }}); return true;"
    )
}

impl WebKitTab {
    pub(crate) fn new(
        session: Arc<Session>,
        handle: String,
        timeout: Duration,
        hook: bool,
    ) -> Self {
        Self {
            session,
            handle,
            timeout,
            blazor: Mutex::new(None),
            hook,
        }
    }

    /// The WebDriver window handle.
    pub fn window_handle(&self) -> &str {
        &self.handle
    }

    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    pub fn set_timeout(&mut self, t: Duration) {
        self.timeout = t;
    }

    /// Wait for Blazor before every action (`None` turns it off). See [`crate::blazor`].
    pub fn set_blazor_wait(&self, w: Option<BlazorWait>) {
        *self.blazor.lock().unwrap() = w;
    }

    async fn on(&self, method: &str, rest: &str, body: Option<Value>) -> Result<Value> {
        self.session.on(&self.handle, method, rest, body).await
    }

    async fn exec_sync(&self, body: &str, args: Value) -> Result<Value> {
        self.on(
            "POST",
            "/execute/sync",
            Some(json!({"script": body, "args": args})),
        )
        .await
    }

    // ---------- navigation ----------

    /// Navigate and wait for the load event. With WebKitGTK and WPE the session uses the
    /// `none` page-load strategy, so this call returns to pneumatic at once and pneumatic
    /// waits for the new document itself: that is how the Blazor hook gets in before the
    /// circuit's socket opens (the socket waits for a `negotiate` round trip after
    /// `blazor.server.js` runs). Safari waits for the load in the driver; there the hook comes
    /// later and the circuit wait can only see sockets opened after it.
    pub async fn goto(&self, url: &str) -> Result<()> {
        let shown = crate::trace::mask_url(crate::sensitive::Scanner::default_ref(), url);
        self.navigate(Nav::Goto, Some(url))
            .await
            .map_err(|e| e.context(format!("navigating to {shown}")))
    }

    pub async fn reload(&self) -> Result<()> {
        self.navigate(Nav::Reload, None)
            .await
            .map_err(|e| e.context("reloading"))
    }

    /// One entry back in the tab's history; waits until the document there is complete.
    /// Nothing to go back to: returns once the page has stayed put for a second.
    pub async fn back(&self) -> Result<()> {
        self.navigate(Nav::History, Some("back")).await
    }

    pub async fn forward(&self) -> Result<()> {
        self.navigate(Nav::History, Some("forward")).await
    }

    async fn navigate(&self, nav: Nav, arg: Option<&str>) -> Result<()> {
        let start = Instant::now();
        let token = nav_token();
        let before = self.url().await.unwrap_or_default();
        // about:blank and pages mid-unload may refuse scripts; the token is then simply absent
        let _ = self.exec_sync(&nav_mark_body(&token), json!([])).await;
        let sent = match (nav, arg) {
            (Nav::Goto, Some(url)) => self.on("POST", "/url", Some(json!({"url": url}))).await,
            (Nav::Reload, _) => self.on("POST", "/refresh", Some(json!({}))).await,
            (Nav::History, Some(dir)) => self.on("POST", &format!("/{dir}"), Some(json!({}))).await,
            _ => unreachable!("every navigation has its argument"),
        };
        if let Err(e) = sent {
            if error_code(&e) == Some("timeout") {
                bail!("Timeout {}ms", self.timeout.as_millis());
            }
            return Err(e);
        }
        let poll = nav_poll_body(&token, self.hook);
        let mut last;
        let mut i = 0u32;
        loop {
            match self.exec_sync(&poll, json!([])).await {
                Ok(v) => {
                    let which = v[0].as_str().unwrap_or("");
                    let ready = v[1].as_str().unwrap_or("");
                    let href = v[2].as_str().unwrap_or("");
                    let leaving = v[3].as_bool().unwrap_or(false);
                    if which == "new" && ready == "complete" {
                        return Ok(());
                    }
                    if which == "old" {
                        // same document, new address: a fragment or history.pushState step
                        let moved = match (nav, arg) {
                            (Nav::Goto, Some(url)) => href == url && href != before,
                            (Nav::History, _) => href != before,
                            _ => false,
                        };
                        if moved && ready == "complete" {
                            return Ok(());
                        }
                        if nav == Nav::History
                            && !leaving
                            && href == before
                            && start.elapsed() >= Duration::from_secs(1)
                        {
                            // nothing to go back (or forward) to
                            return Ok(());
                        }
                    }
                    last = format!("document {which}, readyState {ready}");
                }
                Err(e) => {
                    if matches!(
                        error_code(&e),
                        Some("invalid session id" | "no such window")
                    ) {
                        return Err(e);
                    }
                    last = e.to_string();
                }
            }
            if start.elapsed() >= self.timeout {
                bail!("Timeout {}ms ({last})", self.timeout.as_millis());
            }
            // fast at first, to put the Blazor hook in before the circuit starts
            let ms = if i < 100 { 5 } else { 50 };
            tokio::time::sleep(Duration::from_millis(ms)).await;
            i += 1;
        }
    }

    pub async fn url(&self) -> Result<String> {
        Ok(self
            .on("GET", "/url", None)
            .await?
            .as_str()
            .unwrap_or("")
            .to_string())
    }

    pub async fn title(&self) -> Result<String> {
        Ok(self
            .on("GET", "/title", None)
            .await?
            .as_str()
            .unwrap_or("")
            .to_string())
    }

    // ---------- JavaScript ----------

    /// Evaluate an expression in the page; promises are awaited and the result comes back as
    /// JSON (like [`crate::Tab::eval`]). Throws become errors with the page's message.
    pub async fn eval(&self, expression: &str) -> Result<Value> {
        let r = self
            .on(
                "POST",
                "/execute/async",
                Some(json!({"script": eval_body(expression), "args": []})),
            )
            .await;
        let v = match r {
            // several statements rather than one expression
            Err(e) if is_syntax_error(&e) => {
                self.on(
                    "POST",
                    "/execute/async",
                    Some(json!({"script": program_body(), "args": [expression]})),
                )
                .await?
            }
            r => r?,
        };
        eval_result(&v)
    }

    /// Same as [`WebKitTab::eval`]; named like Playwright's `page.evaluate`.
    pub async fn evaluate(&self, expression: &str) -> Result<Value> {
        self.eval(expression).await
    }

    /// Run `call` with `L` bound to the `window.__pneumatic` helpers, installing them first in a
    /// new document.
    pub(crate) async fn helpers(&self, call: &str) -> Result<Value> {
        let expr = format!(
            "(window.__pneumatic && window.__pneumatic.v === '{}') ? (async (L) => ({call}))(window.__pneumatic) : '__pneumatic_missing__'",
            pneumatic_version()
        );
        let v = self.eval(&expr).await?;
        if v.as_str() == Some("__pneumatic_missing__") {
            // as a function body: no eval, so a strict Content-Security-Policy does not matter
            self.exec_sync(&format!("{}\nreturn true;", pneumatic_js()), json!([]))
                .await?;
            return self.eval(&expr).await;
        }
        Ok(v)
    }

    /// Poll until `expression` is truthy.
    pub async fn wait_for_function(&self, expression: &str) -> Result<Value> {
        let start = Instant::now();
        let mut i = 0;
        let mut last;
        loop {
            match self.eval(expression).await {
                Ok(v) if truthy(&v) => return Ok(v),
                Ok(_) => last = "never truthy".to_string(),
                Err(e) => last = e.to_string(),
            }
            if start.elapsed() >= self.timeout {
                bail!(
                    "Timeout {}ms waiting for function: {last}",
                    self.timeout.as_millis()
                );
            }
            tokio::time::sleep(Duration::from_millis(POLL_MS[i.min(POLL_MS.len() - 1)])).await;
            i += 1;
        }
    }

    // ---------- waiting ----------

    /// Wait for an element to reach a state. Same selectors as [`crate::Tab::wait_for`].
    pub async fn wait_for(&self, selector: &str, state: State) -> Result<Value> {
        self.wait_until(selector, state_js(state), false, self.timeout)
            .await
    }

    /// [`WebKitTab::wait_for`] with its own timeout.
    pub async fn wait_for_within(
        &self,
        selector: &str,
        state: State,
        timeout: Duration,
    ) -> Result<Value> {
        self.wait_until(selector, state_js(state), false, timeout)
            .await
    }

    async fn wait_until(
        &self,
        selector: &str,
        state: &str,
        scroll: bool,
        timeout: Duration,
    ) -> Result<Value> {
        let sel = serde_json::to_string(selector)?;
        let call = format!("L.check({sel}, {state:?}, {scroll}, null)");
        let start = Instant::now();
        let blazor = self.blazor.lock().unwrap().clone();
        if scroll && let Some(b) = blazor {
            self.wait_for_blazor_until(&b, start + timeout, timeout)
                .await
                .map_err(|e| anyhow!("before acting on `{selector}`: {e}"))?;
        }
        let mut i = 0;
        let mut last;
        loop {
            match self.helpers(&call).await {
                Ok(v) => {
                    if v.get("ok").and_then(Value::as_bool) == Some(true) {
                        return Ok(v);
                    }
                    if v.get("fatal").and_then(Value::as_bool) == Some(true) {
                        bail!("{}", v["reason"].as_str().unwrap_or("bad selector"));
                    }
                    last = v["reason"].as_str().unwrap_or("").to_string();
                }
                Err(e) => {
                    // the session or the tab is gone: waiting longer will not help
                    if matches!(
                        error_code(&e),
                        Some("invalid session id" | "no such window")
                    ) {
                        return Err(e);
                    }
                    // a navigation in the middle of a check: just try again
                    last = e.to_string();
                }
            }
            if start.elapsed() >= timeout {
                bail!(
                    "Timeout {}ms waiting for `{selector}` to be {state}: {last}",
                    timeout.as_millis()
                );
            }
            tokio::time::sleep(Duration::from_millis(POLL_MS[i.min(POLL_MS.len() - 1)])).await;
            i += 1;
        }
    }

    // ---------- actions ----------

    /// Wait until the element can take a click (visible, enabled, still, not covered),
    /// scrolled into view, and return the point to click in the viewport.
    async fn action_point(&self, selector: &str) -> Result<(i64, i64)> {
        let v = self
            .wait_until(selector, "stable-click", true, self.timeout)
            .await?;
        let x = v["x"]
            .as_f64()
            .ok_or_else(|| anyhow!("no point to act on"))?;
        let y = v["y"]
            .as_f64()
            .ok_or_else(|| anyhow!("no point to act on"))?;
        Ok((x.round() as i64, y.round() as i64))
    }

    async fn pointer(&self, actions: Vec<Value>) -> Result<()> {
        self.on(
            "POST",
            "/actions",
            Some(json!({"actions": [{
                "type": "pointer",
                "id": "pneumatic-mouse",
                "parameters": {"pointerType": "mouse"},
                "actions": actions,
            }]})),
        )
        .await?;
        Ok(())
    }

    async fn keys(&self, actions: Vec<Value>) -> Result<()> {
        self.on(
            "POST",
            "/actions",
            Some(json!({"actions": [{
                "type": "key",
                "id": "pneumatic-keyboard",
                "actions": actions,
            }]})),
        )
        .await?;
        Ok(())
    }

    pub async fn click(&self, selector: &str) -> Result<()> {
        self.clicks(selector, 1).await
    }

    /// Double-click: the page gets two clicks, then `dblclick`.
    pub async fn dblclick(&self, selector: &str) -> Result<()> {
        self.clicks(selector, 2).await
    }

    async fn clicks(&self, selector: &str, n: usize) -> Result<()> {
        let (x, y) = self.action_point(selector).await?;
        self.pointer(click_actions(x, y, n))
            .await
            .map_err(|e| e.context(format!("clicking `{selector}`")))
    }

    /// Move the mouse over the element, after the same waits as a click.
    pub async fn hover(&self, selector: &str) -> Result<()> {
        let (x, y) = self.action_point(selector).await?;
        self.pointer(vec![
            json!({"type": "pointerMove", "x": x, "y": y, "origin": "viewport"}),
        ])
        .await
    }

    /// Replace the field's value, like Playwright's `fill`: select what is there, insert the
    /// new text as one `input` event, then fire `change` (Blazor `@bind` updates on change).
    pub async fn fill(&self, selector: &str, text: &str) -> Result<()> {
        self.wait_until(selector, "editable", true, self.timeout)
            .await?;
        let sel = serde_json::to_string(selector)?;
        self.helpers(&format!("L.focusAndClear({sel})")).await?;
        if text.is_empty() {
            self.press("Backspace").await?;
        } else {
            let t = serde_json::to_string(text)?;
            // the same code FirefoxTab::fill runs
            let ok = self
                .helpers(&format!(
                    "((el, t) => {{
                        let done = false;
                        try {{ done = el.ownerDocument.execCommand('insertText', false, t); }} catch (e) {{}}
                        if (el.isContentEditable) return done;
                        if (el.value === t) return true;
                        const d = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(el), 'value');
                        if (d && d.set) d.set.call(el, t); else el.value = t;
                        el.dispatchEvent(new InputEvent('input', {{bubbles: true, inputType: 'insertText', data: t}}));
                        return el.value === t;
                    }})(L.first({sel}), {t})"
                ))
                .await?;
            if !truthy(&ok) {
                bail!("fill `{selector}`: the field did not take the text");
            }
        }
        self.helpers(&format!("L.fireChange({sel})")).await?;
        Ok(())
    }

    /// Type one key at a time (keydown/keypress/input/keyup per character), for fields that
    /// react to each keystroke. Does not clear the field first.
    pub async fn type_text(&self, selector: &str, text: &str, delay: Duration) -> Result<()> {
        self.wait_until(selector, "editable", true, self.timeout)
            .await?;
        let sel = serde_json::to_string(selector)?;
        self.helpers(&format!("L.first({sel}).focus()")).await?;
        self.keys(type_actions(text, delay)).await
    }

    /// Press a key on whatever has focus: `Enter`, `Tab`, `Escape`, `ArrowDown`, `a`,
    /// `Control+A`, `Shift+Tab`.
    pub async fn press(&self, combo: &str) -> Result<()> {
        self.keys(combo_actions(combo)?).await
    }

    /// Focus the element first, then press the key.
    pub async fn press_on(&self, selector: &str, combo: &str) -> Result<()> {
        self.wait_until(selector, "visible", true, self.timeout)
            .await?;
        let sel = serde_json::to_string(selector)?;
        self.helpers(&format!("L.first({sel}).focus()")).await?;
        self.press(combo).await
    }

    /// Pick options in a `<select>` by value or visible label.
    pub async fn select_option(&self, selector: &str, values: &[&str]) -> Result<()> {
        self.wait_until(selector, "enabled", true, self.timeout)
            .await?;
        let sel = serde_json::to_string(selector)?;
        let vals = serde_json::to_string(values)?;
        let v = self
            .helpers(&format!("L.selectOption({sel}, {vals})"))
            .await?;
        if v["ok"].as_bool() != Some(true) {
            bail!(
                "select_option `{selector}`: {}",
                v["reason"].as_str().unwrap_or("")
            );
        }
        Ok(())
    }

    /// Check or uncheck a checkbox or radio (clicks only if it needs to change).
    pub async fn set_checked(&self, selector: &str, checked: bool) -> Result<()> {
        self.wait_until(selector, "enabled", false, self.timeout)
            .await?;
        let sel = serde_json::to_string(selector)?;
        let now = self.helpers(&format!("L.first({sel}).checked")).await?;
        if now.as_bool() != Some(checked) {
            self.click(selector).await?;
        }
        Ok(())
    }

    // ---------- reading ----------

    /// Visible text of the first match (waits for it to be attached).
    pub async fn text(&self, selector: &str) -> Result<String> {
        self.wait_for(selector, State::Attached).await?;
        let sel = serde_json::to_string(selector)?;
        let v = self
            .helpers(&format!(
                "(e => e.innerText ?? e.textContent)(L.first({sel}))"
            ))
            .await?;
        Ok(v.as_str().unwrap_or("").to_string())
    }

    pub async fn input_value(&self, selector: &str) -> Result<String> {
        self.wait_for(selector, State::Attached).await?;
        let sel = serde_json::to_string(selector)?;
        let v = self.helpers(&format!("L.first({sel}).value")).await?;
        Ok(v.as_str().unwrap_or("").to_string())
    }

    pub async fn attribute(&self, selector: &str, name: &str) -> Result<Option<String>> {
        self.wait_for(selector, State::Attached).await?;
        let sel = serde_json::to_string(selector)?;
        let n = serde_json::to_string(name)?;
        let v = self
            .helpers(&format!("L.first({sel}).getAttribute({n})"))
            .await?;
        Ok(v.as_str().map(String::from))
    }

    /// Everything the assertions need about a selector, read once without waiting (see
    /// [`crate::Tab::probe`]).
    pub async fn probe(&self, selector: &str, attr: Option<&str>) -> Result<Value> {
        let sel = serde_json::to_string(selector)?;
        let a = serde_json::to_string(&attr)?;
        let v = self.helpers(&format!("L.probe({sel}, {a})")).await?;
        if let Some(e) = v.get("error").and_then(Value::as_str) {
            bail!("{e}");
        }
        Ok(v)
    }

    // ---------- web-first assertions ----------

    /// Wait until `cond` holds for `selector` (or does not, with `negate`), up to the tab's
    /// timeout. The conditions and messages are [`crate::expect`]'s.
    pub async fn expect(&self, selector: &str, cond: Cond, negate: bool) -> Result<()> {
        let attr = cond.attr().map(String::from);
        let r = poll(
            self.timeout,
            || {
                let attr = attr.clone();
                async move { self.probe(selector, attr.as_deref()).await }
            },
            |r| match r {
                Ok(p) => check(&cond, p).0 != negate,
                Err(_) => false,
            },
        )
        .await;
        match r {
            Ok(_) => Ok(()),
            Err((last, _)) => {
                let actual = match &last {
                    Ok(p) => check(&cond, p).1,
                    Err(e) => format!("error: {e}"),
                };
                bail!(
                    "expect(`{selector}`){} {} failed after {}ms\n  actual: {actual}",
                    if negate { ".not" } else { "" },
                    cond.name(),
                    self.timeout.as_millis()
                )
            }
        }
    }

    /// Wait until the page address matches.
    pub async fn expect_url(&self, want: &TextMatch) -> Result<()> {
        self.expect_page("URL", want, true).await
    }

    /// Wait until the page title matches.
    pub async fn expect_title(&self, want: &TextMatch) -> Result<()> {
        self.expect_page("title", want, false).await
    }

    async fn expect_page(&self, what: &str, want: &TextMatch, url: bool) -> Result<()> {
        let r = poll(
            self.timeout,
            || async move {
                if url {
                    self.url().await.unwrap_or_default()
                } else {
                    self.title().await.unwrap_or_default()
                }
            },
            |s| want.matches(s),
        )
        .await;
        match r {
            Ok(_) => Ok(()),
            Err((last, _)) => bail!(
                "expect page {what} {} failed after {}ms\n  actual: {last:?}",
                want.describe(),
                self.timeout.as_millis()
            ),
        }
    }

    // ---------- Blazor ----------

    pub async fn blazor_state(&self) -> Result<BlazorState> {
        let v = self.helpers("L.blazorState()").await?;
        Ok(serde_json::from_value(v)?)
    }

    /// Wait until the Blazor app is ready (see [`crate::blazor`]).
    pub async fn wait_for_blazor(&self, o: &BlazorWait) -> Result<BlazorState> {
        let timeout = o.timeout.unwrap_or(self.timeout);
        self.wait_for_blazor_until(o, Instant::now() + timeout, timeout)
            .await
    }

    async fn wait_for_blazor_until(
        &self,
        o: &BlazorWait,
        deadline: Instant,
        timeout: Duration,
    ) -> Result<BlazorState> {
        let mut ready_since: Option<Instant> = None;
        let mut last = String::from("page not checked yet");
        let mut last_state = BlazorState::default();
        loop {
            match self.blazor_state().await {
                Ok(st) => {
                    if st.error_shown {
                        bail!(
                            "Blazor shows its error banner (#blazor-error-ui){}",
                            if st.error_text.is_empty() {
                                String::new()
                            } else {
                                format!(": {}", st.error_text)
                            }
                        );
                    }
                    let mut reason = st.not_ready(o);
                    if reason.is_none()
                        && let Some(expr) = &o.expression
                    {
                        match self.eval(expr).await {
                            Ok(v) if truthy(&v) => {}
                            Ok(_) => reason = Some(format!("`{expr}` is not truthy yet")),
                            Err(e) => reason = Some(format!("`{expr}` failed: {e}")),
                        }
                    }
                    match reason {
                        None => {
                            let since = *ready_since.get_or_insert_with(Instant::now);
                            if since.elapsed() >= o.settle {
                                return Ok(st);
                            }
                        }
                        Some(r) => {
                            ready_since = None;
                            last = r;
                        }
                    }
                    last_state = st;
                }
                Err(e) => {
                    ready_since = None;
                    last = e.to_string();
                }
            }
            if Instant::now() >= deadline {
                bail!(
                    "Blazor not ready after {} ms: {last}. ({})",
                    timeout.as_millis(),
                    last_state.summary()
                );
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    // ---------- the rest ----------

    /// A PNG of the viewport. `full_page` takes a screenshot of the `<html>` element instead,
    /// which WebKit renders whole (classic WebDriver has no full-page screenshot command).
    pub async fn screenshot(&self, full_page: bool) -> Result<Vec<u8>> {
        let v = if full_page {
            let el = self
                .on(
                    "POST",
                    "/element",
                    Some(json!({"using": "css selector", "value": "html"})),
                )
                .await?;
            let id = el[ELEMENT_KEY]
                .as_str()
                .ok_or_else(|| anyhow!("no <html> element to take a screenshot of"))?
                .to_string();
            self.on("GET", &format!("/element/{id}/screenshot"), None)
                .await?
        } else {
            self.on("GET", "/screenshot", None).await?
        };
        let data = v.as_str().ok_or_else(|| anyhow!("no screenshot data"))?;
        Ok(base64::engine::general_purpose::STANDARD.decode(data)?)
    }

    /// Make the page area (`innerWidth` x `innerHeight`) this size, by sizing the window and
    /// then correcting for its frame. Classic WebDriver only sizes windows.
    pub async fn set_viewport(&self, width: u32, height: u32) -> Result<()> {
        self.on(
            "POST",
            "/window/rect",
            Some(json!({"width": width, "height": height})),
        )
        .await?;
        let inner = self.eval("[innerWidth, innerHeight]").await?;
        let (iw, ih) = (
            inner[0].as_i64().unwrap_or(width as i64),
            inner[1].as_i64().unwrap_or(height as i64),
        );
        let (dw, dh) = (width as i64 - iw, height as i64 - ih);
        if dw != 0 || dh != 0 {
            self.on(
                "POST",
                "/window/rect",
                Some(json!({"width": width as i64 + dw, "height": height as i64 + dh})),
            )
            .await?;
        }
        Ok(())
    }

    /// Close the tab.
    pub async fn close(self) -> Result<()> {
        self.on("DELETE", "/window", None).await?;
        self.session.forget_window(&self.handle).await;
        Ok(())
    }
}

/// The pointer actions for `n` clicks at a viewport point.
pub(crate) fn click_actions(x: i64, y: i64, n: usize) -> Vec<Value> {
    let mut a = vec![json!({"type": "pointerMove", "x": x, "y": y, "origin": "viewport"})];
    for _ in 0..n {
        a.push(json!({"type": "pointerDown", "button": 0}));
        a.push(json!({"type": "pointerUp", "button": 0}));
    }
    a
}

/// The key actions for typing `text` one character at a time.
pub(crate) fn type_actions(text: &str, delay: Duration) -> Vec<Value> {
    let mut a = Vec::new();
    for ch in text.chars() {
        let v = match ch {
            '\n' | '\r' => '\u{E007}'.to_string(),
            '\t' => '\u{E004}'.to_string(),
            c => c.to_string(),
        };
        a.push(json!({"type": "keyDown", "value": v}));
        a.push(json!({"type": "keyUp", "value": v}));
        if !delay.is_zero() {
            a.push(json!({"type": "pause", "duration": delay.as_millis() as u64}));
        }
    }
    a
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eval_bodies_wrap_the_expression_and_report_json() {
        let b = eval_body("document.title;  ");
        assert!(b.contains("(async () => (\ndocument.title\n))()"), "{b}");
        assert!(b.starts_with("const __pn_done = arguments[arguments.length - 1];"));
        // a trailing line comment cannot swallow the closing brackets
        assert!(eval_body("1 // one").contains("1 // one\n))"));
        assert!(program_body().contains("(0, eval)(arguments[0])"));

        assert_eq!(
            eval_result(&json!(["ok", "{\"a\":[1,null]}"])).unwrap(),
            json!({"a": [1, null]})
        );
        assert_eq!(eval_result(&json!(["ok", "null"])).unwrap(), Value::Null);
        let e = eval_result(&json!(["err", "ReferenceError: Can't find variable: nope"]))
            .unwrap_err()
            .to_string();
        assert_eq!(
            e,
            "page script error: ReferenceError: Can't find variable: nope"
        );
        assert!(eval_result(&json!({"x": 1})).is_err());
    }

    #[test]
    fn navigation_scripts_tell_old_documents_from_new_ones() {
        let t = "pn1a2b";
        let mark = nav_mark_body(t);
        assert!(mark.starts_with("window.__pneumaticNav = \"pn1a2b\";"));
        assert!(mark.contains("beforeunload"));
        let p = nav_poll_body(t, true);
        assert!(p.starts_with("if (window.__pneumaticNav === \"pn1a2b\") return ['old'"));
        assert!(
            p.contains("__pneumaticBlazor"),
            "the hook is put in new documents"
        );
        assert!(!nav_poll_body(t, false).contains("__pneumaticBlazor"));
        assert_ne!(nav_token(), nav_token());
    }

    #[test]
    fn clicks_and_typing_become_webdriver_actions() {
        let a = click_actions(10, 20, 2);
        assert_eq!(a.len(), 5);
        assert_eq!(
            a[0],
            json!({"type": "pointerMove", "x": 10, "y": 20, "origin": "viewport"})
        );
        assert_eq!(a[4], json!({"type": "pointerUp", "button": 0}));
        let t = type_actions("a\n", Duration::from_millis(5));
        assert_eq!(t.len(), 6);
        assert_eq!(t[3]["value"], "\u{E007}");
        assert_eq!(t[2], json!({"type": "pause", "duration": 5}));
        assert_eq!(type_actions("ab", Duration::ZERO).len(), 4);
    }

    #[test]
    fn syntax_errors_are_told_apart() {
        let e: anyhow::Error = super::super::client::WebDriverError {
            status: 500,
            error: "javascript error".into(),
            message: "SyntaxError: Unexpected token ';'".into(),
        }
        .into();
        assert!(is_syntax_error(&e));
        let e: anyhow::Error = super::super::client::WebDriverError {
            status: 500,
            error: "javascript error".into(),
            message: "TypeError: x is undefined".into(),
        }
        .into();
        assert!(!is_syntax_error(&e));
    }
}
