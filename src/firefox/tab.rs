//! One Firefox tab (a BiDi top-level browsing context) with the core of [`crate::Tab`]'s
//! actions. Every wait and element check runs the same `pneumatic.js` helpers Chrome runs; only
//! the transport differs: `script.evaluate` instead of `Runtime.evaluate`, and
//! `input.performActions` instead of `Input.dispatch*Event`.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use base64::Engine;
use serde_json::{Value, json};

use super::bidi::{Bidi, to_json};
use super::keys::combo_actions;
use crate::blazor::{BlazorState, BlazorWait};
use crate::expect::{Cond, TextMatch, check, poll};
use crate::tab::{State, pneumatic_js, pneumatic_version};

/// Playwright's polling intervals, as [`crate::Tab`] uses them.
const POLL_MS: [u64; 5] = [0, 20, 100, 100, 500];

pub struct FirefoxTab {
    bidi: Arc<Bidi>,
    context: String,
    timeout: Duration,
    blazor: Mutex<Option<BlazorWait>>,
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

impl FirefoxTab {
    pub(crate) fn new(bidi: Arc<Bidi>, context: String, timeout: Duration) -> Self {
        Self {
            bidi,
            context,
            timeout,
            blazor: Mutex::new(None),
        }
    }

    /// The BiDi browsing context id.
    pub fn context_id(&self) -> &str {
        &self.context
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

    async fn send(&self, method: &str, params: Value) -> Result<Value> {
        self.bidi.send(method, params).await
    }

    // ---------- navigation ----------

    /// Navigate and wait for the load event.
    pub async fn goto(&self, url: &str) -> Result<()> {
        let p = json!({"context": self.context, "url": url, "wait": "complete"});
        match tokio::time::timeout(self.timeout, self.send("browsingContext.navigate", p)).await {
            Ok(r) => r.map(|_| ()).map_err(|e| {
                let shown = crate::trace::mask_url(crate::sensitive::Scanner::default_ref(), url);
                e.context(format!("navigating to {shown}"))
            }),
            Err(_) => {
                let shown = crate::trace::mask_url(crate::sensitive::Scanner::default_ref(), url);
                bail!(
                    "Timeout {}ms navigating to {shown}",
                    self.timeout.as_millis()
                )
            }
        }
    }

    pub async fn reload(&self) -> Result<()> {
        let p = json!({"context": self.context, "wait": "complete"});
        tokio::time::timeout(self.timeout, self.send("browsingContext.reload", p))
            .await
            .map_err(|_| anyhow!("Timeout {}ms reloading", self.timeout.as_millis()))??;
        Ok(())
    }

    /// One entry back in the tab's history; waits until the document there is complete.
    /// Nothing to go back to: returns at once.
    pub async fn back(&self) -> Result<()> {
        self.history(-1).await
    }

    pub async fn forward(&self) -> Result<()> {
        self.history(1).await
    }

    async fn history(&self, delta: i64) -> Result<()> {
        let before = self.url().await.unwrap_or_default();
        let r = self
            .send(
                "browsingContext.traverseHistory",
                json!({"context": self.context, "delta": delta}),
            )
            .await;
        if let Err(e) = r {
            if e.to_string().contains("no such history entry") {
                return Ok(());
            }
            return Err(e);
        }
        let deadline = Instant::now() + self.timeout;
        loop {
            let now = self.url().await.unwrap_or_default();
            let ready = self.eval("document.readyState").await.ok();
            if now != before && ready.as_ref().and_then(Value::as_str) == Some("complete") {
                return Ok(());
            }
            if Instant::now() >= deadline {
                bail!(
                    "Timeout {}ms going {} in the tab's history",
                    self.timeout.as_millis(),
                    if delta < 0 { "back" } else { "forward" }
                );
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    pub async fn url(&self) -> Result<String> {
        let r = self
            .send(
                "browsingContext.getTree",
                json!({"root": self.context, "maxDepth": 0}),
            )
            .await?;
        Ok(r["contexts"][0]["url"].as_str().unwrap_or("").to_string())
    }

    pub async fn title(&self) -> Result<String> {
        Ok(self
            .eval("document.title")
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
            .send(
                "script.evaluate",
                json!({
                    "expression": expression,
                    "target": {"context": self.context},
                    "awaitPromise": true,
                    "resultOwnership": "none",
                    "userActivation": true,
                }),
            )
            .await?;
        if r["type"] == "exception" {
            let d = &r["exceptionDetails"];
            let msg = d["text"].as_str().unwrap_or("exception");
            bail!("page script error: {msg}");
        }
        Ok(to_json(&r["result"]))
    }

    /// Same as [`FirefoxTab::eval`]; named like Playwright's `page.evaluate`.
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
            self.eval(pneumatic_js()).await?;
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

    /// [`FirefoxTab::wait_for`] with its own timeout.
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
                // a navigation in the middle of a check: just try again
                Err(e) => last = e.to_string(),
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
        self.send(
            "input.performActions",
            json!({"context": self.context, "actions": [{
                "type": "pointer",
                "id": "pneumatic-mouse",
                "parameters": {"pointerType": "mouse"},
                "actions": actions,
            }]}),
        )
        .await?;
        Ok(())
    }

    async fn keys(&self, actions: Vec<Value>) -> Result<()> {
        self.send(
            "input.performActions",
            json!({"context": self.context, "actions": [{
                "type": "key",
                "id": "pneumatic-keyboard",
                "actions": actions,
            }]}),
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
        let mut a = vec![json!({"type": "pointerMove", "x": x, "y": y, "origin": "viewport"})];
        for _ in 0..n {
            a.push(json!({"type": "pointerDown", "button": 0}));
            a.push(json!({"type": "pointerUp", "button": 0}));
        }
        self.pointer(a)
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
            // insertText goes through the editor like typing does (one trusted `input` event);
            // fields it cannot edit (date, number in some states) get their value set instead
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
        self.keys(a).await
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
    /// timeout. The conditions and messages are [`crate::expect`]'s:
    /// `tab.expect("#status", Cond::ContainsText(TextMatch::contains("Saved")), false)`.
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

    /// A PNG of the viewport (`full_page`: the whole document).
    pub async fn screenshot(&self, full_page: bool) -> Result<Vec<u8>> {
        let origin = if full_page { "document" } else { "viewport" };
        let r = self
            .send(
                "browsingContext.captureScreenshot",
                json!({"context": self.context, "origin": origin}),
            )
            .await?;
        let data = r["data"]
            .as_str()
            .ok_or_else(|| anyhow!("no screenshot data"))?;
        Ok(base64::engine::general_purpose::STANDARD.decode(data)?)
    }

    /// Close the tab.
    pub async fn close(self) -> Result<()> {
        self.send("browsingContext.close", json!({"context": self.context}))
            .await?;
        Ok(())
    }
}
