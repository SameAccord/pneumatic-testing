//! Selectors that reach into iframes from another origin: `#pay >> enter-frame >> #card`.
//!
//! The page script (`src/js/pneumatic.js`) walks into same-origin frames itself, so a chain whose
//! frames are all same-origin costs one call, as before. When it meets a frame from another
//! origin (no `contentDocument`) it throws a marker instead, and [`Tab::pneumatic_sel`] goes on from
//! here, one frame at a time:
//!
//! 1. `L.crossHop` in the current context finds the iframe (scrolling it into view, or
//!    focusing it, when the action needs that) and splits the chain: the part that found the
//!    iframe and the rest.
//! 2. `DOM.describeNode` on that iframe gives the DevTools id of the frame inside it.
//! 3. The frame's own JavaScript context: for a frame in this page's renderer (another origin
//!    on the same site, `data:` and sandboxed frames) its main world as chromiumoxide tracks it,
//!    else an isolated world (`Page.createIsolatedWorld`); for an out-of-process frame (another
//!    site: Chrome's site isolation) a session attached to the frame's own target, whose id is
//!    the frame id, over a second DevTools connection of our own (chromiumoxide sends commands
//!    on a page's session only).
//! 4. The rest of the chain runs there, with the helpers installed in that context. Points it
//!    returns are in the frame's viewport; `L.frameBox` in each parent adds where the frame's
//!    content box sits, from the innermost frame out, and (for clicks) checks that nothing
//!    covers the frame at that point. Mouse and keyboard input is then sent to the top page as
//!    usual: Chrome routes it to the frame under the point, or to the focused frame.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use chromiumoxide::cdp::browser_protocol::dom::DescribeNodeParams;
use chromiumoxide::cdp::browser_protocol::page::{CreateIsolatedWorldParams, FrameId};
use chromiumoxide::cdp::js_protocol::runtime::{
    EvaluateParams, ExecutionContextId, ReleaseObjectGroupParams,
};
use chromiumoxide::types::{CallId, CdpJsonEventMessage, Command, Message};
use futures::StreamExt;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::Tab;

/// What pneumatic.js throws when a chain enters a frame from another origin.
pub(crate) const CROSS_MARKER: &str = "pneumatic:cross-origin-frame";

/// Split a selector chain on top-level `>>` (not inside quotes, brackets or parentheses), like
/// `splitChain` in pneumatic.js.
pub(crate) fn split_chain(sel: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut depth = 0usize;
    let mut it = sel.chars().peekable();
    while let Some(c) = it.next() {
        if let Some(q) = quote {
            cur.push(c);
            if c == '\\' {
                if let Some(n) = it.next() {
                    cur.push(n);
                }
                continue;
            }
            if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '"' | '\'' => {
                quote = Some(c);
                cur.push(c);
                continue;
            }
            '[' | '(' => depth += 1,
            ']' | ')' => depth = depth.saturating_sub(1),
            '>' if depth == 0 && it.peek() == Some(&'>') => {
                it.next();
                parts.push(cur.trim().to_string());
                cur.clear();
                continue;
            }
            _ => {}
        }
        cur.push(c);
    }
    parts.push(cur.trim().to_string());
    parts.retain(|s| !s.is_empty());
    parts
}

/// Does the chain enter a frame anywhere? Only those selectors can need another context.
pub(crate) fn has_enter_frame(selector: &str) -> bool {
    selector.contains("enter-frame") && split_chain(selector).iter().any(|p| p == "enter-frame")
}

/// Did a call stop at a frame from another origin? (An error, or a result whose `reason` or
/// `error` carries the marker: `check` and `probe` report bad selectors that way.)
pub(crate) fn crossed(r: &Result<Value>) -> bool {
    match r {
        Err(e) => e.to_string().contains(CROSS_MARKER),
        Ok(v) => [v.get("reason"), v.get("error"), Some(v)]
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .any(|s| s.contains(CROSS_MARKER)),
    }
}

/// Where a script runs: the page's own session (`session: None`) or one of ours, in a given
/// execution context or the session's default one.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Ctx {
    session: Option<String>,
    context: Option<i64>,
}

impl Ctx {
    fn is_top(&self) -> bool {
        self.session.is_none() && self.context.is_none()
    }
}

/// One step into a frame from another origin: `prefix` finds the iframe in `parent`.
#[derive(Clone, Debug)]
struct Hop {
    parent: Ctx,
    prefix: String,
}

/// What an action needs on the way into the frames.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Reach {
    /// scroll each iframe into view
    pub scroll: bool,
    /// focus each iframe, so keys reach the element inside
    pub focus: bool,
    /// turn the result's `x`, `y` and `box` into top-level viewport coordinates
    pub place: bool,
    /// and check that nothing covers the frames at that point
    pub hit: bool,
}

/// Per-tab state for frames from another origin.
#[derive(Default)]
pub(crate) struct Frames {
    ws_url: Mutex<Option<String>>,
    cdp: tokio::sync::Mutex<Option<Arc<Cdp>>>,
    /// frame id -> our session on that out-of-process frame
    sessions: Mutex<HashMap<String, String>>,
    /// (session, frame id) -> isolated world made for a frame in that session's renderer
    worlds: Mutex<HashMap<(Option<String>, String), i64>>,
    /// selectors that went through a frame from another origin last time: skip the
    /// same-origin attempt for them
    known: Mutex<HashSet<String>>,
}

impl Frames {
    /// The browser's DevTools address, for the second connection (set by the driver).
    pub(crate) fn set_ws_url(&self, url: &str) {
        *self.ws_url.lock().unwrap() = Some(url.to_string());
    }

    async fn cdp(&self) -> Result<Arc<Cdp>> {
        let mut g = self.cdp.lock().await;
        if let Some(c) = g.as_ref().filter(|c| !c.task.is_finished()) {
            return Ok(c.clone());
        }
        let url = self.ws_url.lock().unwrap().clone().ok_or_else(|| {
            anyhow!("this tab does not know the browser's DevTools address, so it can't reach frames running in another process")
        })?;
        let c = Arc::new(Cdp::connect(&url).await?);
        *g = Some(c.clone());
        Ok(c)
    }

    /// Drop cached contexts and sessions (after an error: a frame navigated or went away).
    async fn forget(&self) {
        self.worlds.lock().unwrap().clear();
        let sessions: Vec<String> = self
            .sessions
            .lock()
            .unwrap()
            .drain()
            .map(|(_, s)| s)
            .collect();
        if sessions.is_empty() {
            return;
        }
        if let Some(c) = self.cdp.lock().await.clone() {
            for s in sessions {
                let _ = c
                    .call("Target.detachFromTarget", None, json!({ "sessionId": s }))
                    .await;
            }
        }
    }
}

/// A minimal DevTools client on its own WebSocket: commands for any session, events ignored.
pub(crate) struct Cdp {
    tx: mpsc::UnboundedSender<Call>,
    task: JoinHandle<()>,
}

struct Call {
    method: String,
    session: Option<String>,
    params: Value,
    reply: oneshot::Sender<Result<Value>>,
}

impl Cdp {
    async fn connect(url: &str) -> Result<Self> {
        let mut conn = chromiumoxide::conn::Connection::<CdpJsonEventMessage>::connect(url).await?;
        let (tx, mut rx) = mpsc::unbounded_channel::<Call>();
        let task = tokio::spawn(async move {
            let mut pending: HashMap<CallId, oneshot::Sender<Result<Value>>> = HashMap::new();
            loop {
                tokio::select! {
                    c = rx.recv() => {
                        let Some(c) = c else { break };
                        let session = c.session.map(Into::into);
                        match conn.submit_command(c.method.into(), session, c.params) {
                            Ok(id) => {
                                pending.insert(id, c.reply);
                            }
                            Err(e) => {
                                let _ = c.reply.send(Err(e.into()));
                            }
                        }
                    }
                    m = conn.next() => match m {
                        Some(Ok(Message::Response(r))) => {
                            if let Some(tx) = pending.remove(&r.id) {
                                let _ = tx.send(match r.error {
                                    Some(e) => Err(anyhow!("{}", e.message)),
                                    None => Ok(r.result.unwrap_or(Value::Null)),
                                });
                            }
                        }
                        Some(Ok(Message::Event(_))) => {}
                        Some(Err(chromiumoxide::error::CdpError::InvalidMessage(..))) => {}
                        Some(Err(e)) => {
                            tracing::debug!("frames connection: {e}");
                            break;
                        }
                        None => break,
                    }
                }
            }
            for (_, tx) in pending {
                let _ = tx.send(Err(anyhow!("the DevTools connection for frames closed")));
            }
        });
        Ok(Self { tx, task })
    }

    async fn call(&self, method: &str, session: Option<&str>, params: Value) -> Result<Value> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(Call {
                method: method.to_string(),
                session: session.map(String::from),
                params,
                reply,
            })
            .map_err(|_| anyhow!("the DevTools connection for frames closed"))?;
        match tokio::time::timeout(Duration::from_secs(10), rx).await {
            Ok(Ok(r)) => r,
            Ok(Err(_)) => bail!("the DevTools connection for frames closed"),
            Err(_) => bail!("no answer to {method} in a frame within 10 s"),
        }
    }
}

impl Drop for Cdp {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Tab {
    /// Run a helper call for `selector`: `call` gets the selector as a JavaScript string and
    /// returns the expression (`L.check(<sel>, ...)`). Selectors without `enter-frame`, and
    /// chains whose frames are all same-origin, run in the page in one call as before; a chain
    /// into a frame from another origin runs in that frame's context (see the module docs).
    pub(crate) async fn pneumatic_sel(
        &self,
        selector: &str,
        reach: Reach,
        call: impl Fn(&str) -> String,
    ) -> Result<Value> {
        // a selector self-healing replaced on this tab (see crate::selfheal)
        let healed = self.heal.redirect(selector);
        let selector = healed.as_deref().unwrap_or(selector);
        let sel = serde_json::to_string(selector)?;
        if !has_enter_frame(selector) {
            return self.helpers(&call(&sel)).await;
        }
        let known = self.frames.known.lock().unwrap().contains(selector);
        if !known {
            let first = self.helpers(&call(&sel)).await;
            if !crossed(&first) {
                return first;
            }
        }
        let mut last = Err(anyhow!("the frame kept changing"));
        for _ in 0..3 {
            last = self.helpers_cross(selector, reach, &call).await;
            if let Err(e) = &last {
                tracing::debug!("frame from another origin: {e}");
                self.frames.forget().await;
                return last;
            }
            if !crossed(&last) {
                break;
            }
        }
        last
    }

    async fn helpers_cross(
        &self,
        selector: &str,
        reach: Reach,
        call: &impl Fn(&str) -> String,
    ) -> Result<Value> {
        let (ctx, rest, hops) = self.frame_route(selector, reach).await?;
        {
            let mut known = self.frames.known.lock().unwrap();
            if hops.is_empty() {
                known.remove(selector);
            } else {
                known.insert(selector.to_string());
            }
        }
        let mut v = self
            .helpers_in(&ctx, &call(&serde_json::to_string(&rest)?))
            .await?;
        if reach.place && !hops.is_empty() {
            self.place(&hops, &mut v, reach.hit).await?;
        }
        Ok(v)
    }

    /// Follow the chain through frames from another origin: the context the rest runs in,
    /// that rest, and the frames passed on the way.
    async fn frame_route(&self, selector: &str, reach: Reach) -> Result<(Ctx, String, Vec<Hop>)> {
        let mut ctx = Ctx::default();
        let mut sel = selector.to_string();
        let mut hops = Vec::new();
        while has_enter_frame(&sel) {
            if hops.len() >= 16 {
                bail!("`{selector}` goes through more than 16 frames");
            }
            let s = serde_json::to_string(&sel)?;
            let v = self
                .helpers_in(
                    &ctx,
                    &format!("L.crossHop({s}, {}, {})", reach.scroll, reach.focus),
                )
                .await?;
            if v["cross"].as_bool() != Some(true) {
                break;
            }
            let prefix = v["prefix"].as_str().unwrap_or_default().to_string();
            let rest = v["rest"].as_str().unwrap_or_default().to_string();
            let frame_id = self.hop_frame_id(&ctx).await?;
            let child = self.frame_ctx(&ctx, &frame_id).await?;
            hops.push(Hop {
                parent: ctx,
                prefix,
            });
            ctx = child;
            sel = rest;
        }
        Ok((ctx, sel, hops))
    }

    /// The DevTools frame id of the iframe `L.crossHop` just found in `ctx`.
    async fn hop_frame_id(&self, ctx: &Ctx) -> Result<String> {
        const GROUP: &str = "pneumatic-frames";
        let mut b = EvaluateParams::builder()
            .expression("window.__pneumatic.hopElement()")
            .return_by_value(false)
            .object_group(GROUP);
        if let Some(c) = ctx.context {
            b = b.context_id(ExecutionContextId::new(c));
        }
        let r = self
            .exec(ctx.session.as_deref(), b.build().map_err(|e| anyhow!(e))?)
            .await?;
        let id = r
            .result
            .object_id
            .ok_or_else(|| anyhow!("the iframe went away"))?;
        let node = self
            .exec(
                ctx.session.as_deref(),
                DescribeNodeParams {
                    object_id: Some(id),
                    ..Default::default()
                },
            )
            .await;
        let _ = self
            .exec(ctx.session.as_deref(), ReleaseObjectGroupParams::new(GROUP))
            .await;
        node?
            .node
            .frame_id
            .map(|f| f.inner().clone())
            .ok_or_else(|| anyhow!("the iframe has no document yet"))
    }

    /// The context to run scripts in the frame `frame_id`, a child of a frame in `parent`.
    async fn frame_ctx(&self, parent: &Ctx, frame_id: &str) -> Result<Ctx> {
        // same renderer as the top page: the frame's main world, as chromiumoxide tracks it
        if parent.session.is_none()
            && let Ok(Some(c)) = self
                .page()
                .frame_execution_context(FrameId::new(frame_id))
                .await
        {
            tracing::debug!("frame {frame_id}: main world in the page's renderer");
            return Ok(Ctx {
                session: None,
                context: Some(*c.inner()),
            });
        }
        let key = (parent.session.clone(), frame_id.to_string());
        if let Some(&w) = self.frames.worlds.lock().unwrap().get(&key) {
            return Ok(Ctx {
                session: parent.session.clone(),
                context: Some(w),
            });
        }
        if let Some(s) = self.frames.sessions.lock().unwrap().get(frame_id) {
            return Ok(Ctx {
                session: Some(s.clone()),
                context: None,
            });
        }
        // same renderer as its parent: an isolated world of our own in it
        let world = CreateIsolatedWorldParams::builder()
            .frame_id(FrameId::new(frame_id))
            .world_name("pneumatic")
            .build()
            .map_err(|e| anyhow!(e))?;
        if let Ok(w) = self.exec(parent.session.as_deref(), world).await {
            let id = *w.execution_context_id.inner();
            tracing::debug!("frame {frame_id}: isolated world in its parent's renderer");
            self.frames.worlds.lock().unwrap().insert(key, id);
            return Ok(Ctx {
                session: parent.session.clone(),
                context: Some(id),
            });
        }
        // another process (site isolation): the frame is a target of its own
        tracing::debug!("frame {frame_id}: attaching to its own target");
        let cdp = self.frames.cdp().await?;
        let r = cdp
            .call(
                "Target.attachToTarget",
                None,
                json!({ "targetId": frame_id, "flatten": true }),
            )
            .await
            .map_err(|e| anyhow!("attaching to the frame from another origin: {e}"))?;
        let session = r["sessionId"]
            .as_str()
            .ok_or_else(|| anyhow!("no session for the frame from another origin"))?
            .to_string();
        self.frames
            .sessions
            .lock()
            .unwrap()
            .insert(frame_id.to_string(), session.clone());
        Ok(Ctx {
            session: Some(session),
            context: None,
        })
    }

    /// A command on the page's session or on one of ours.
    async fn exec<C: Command>(&self, session: Option<&str>, cmd: C) -> Result<C::Response> {
        match session {
            None => Ok(self.page().execute(cmd).await?.result),
            Some(s) => {
                let method = cmd.identifier().to_string();
                let params = serde_json::to_value(&cmd)?;
                let v = self
                    .frames
                    .cdp()
                    .await?
                    .call(&method, Some(s), params)
                    .await?;
                Ok(C::response_from_value(v)?)
            }
        }
    }

    async fn eval_in(&self, ctx: &Ctx, expression: &str) -> Result<Value> {
        let mut b = EvaluateParams::builder()
            .expression(expression)
            .await_promise(true)
            .return_by_value(true)
            .user_gesture(true);
        if let Some(c) = ctx.context {
            b = b.context_id(ExecutionContextId::new(c));
        }
        let r = self
            .exec(ctx.session.as_deref(), b.build().map_err(|e| anyhow!(e))?)
            .await?;
        if let Some(ex) = r.exception_details {
            let msg = ex.exception.and_then(|e| e.description).unwrap_or(ex.text);
            bail!("page script error: {msg}");
        }
        Ok(r.result.value.unwrap_or(Value::Null))
    }

    /// [`Tab::helpers`] in another context: installs the helpers there first when needed.
    async fn helpers_in(&self, ctx: &Ctx, call: &str) -> Result<Value> {
        if ctx.is_top() {
            return self.helpers(call).await;
        }
        let expr = format!(
            "(window.__pneumatic && window.__pneumatic.v === '{}') ? (async (L) => ({call}))(window.__pneumatic) : '__pneumatic_missing__'",
            crate::tab::pneumatic_version()
        );
        let v = self.eval_in(ctx, &expr).await?;
        if v.as_str() == Some("__pneumatic_missing__") {
            self.eval_in(ctx, crate::tab::pneumatic_js()).await?;
            return self.eval_in(ctx, &expr).await;
        }
        Ok(v)
    }

    /// Turn the point and box a call returned (in the innermost frame's viewport) into the top
    /// page's viewport. When a frame is covered at the point, the result becomes a failed check.
    async fn place(&self, hops: &[Hop], v: &mut Value, hit: bool) -> Result<()> {
        let (Some(mut x), Some(mut y)) = (v["x"].as_f64(), v["y"].as_f64()) else {
            return Ok(());
        };
        if v["ok"].as_bool() != Some(true) {
            return Ok(());
        }
        let (mut dx, mut dy) = (0.0, 0.0);
        for hop in hops.iter().rev() {
            let p = serde_json::to_string(&hop.prefix)?;
            let r = self
                .helpers_in(&hop.parent, &format!("L.frameBox({p}, {x}, {y}, {hit})"))
                .await?;
            if r["ok"].as_bool() != Some(true) {
                *v = json!({ "ok": false, "reason": r["reason"], "count": v["count"] });
                return Ok(());
            }
            x = r["x"].as_f64().unwrap_or(x);
            y = r["y"].as_f64().unwrap_or(y);
            dx += r["dx"].as_f64().unwrap_or(0.0);
            dy += r["dy"].as_f64().unwrap_or(0.0);
        }
        v["x"] = json!(x);
        v["y"] = json!(y);
        if let Some(b) = v.get_mut("box").and_then(Value::as_object_mut) {
            for (k, d) in [("x", dx), ("y", dy)] {
                if let Some(n) = b.get(k).and_then(Value::as_f64) {
                    b.insert(k.into(), json!(n + d));
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_chains_like_the_page_script() {
        assert_eq!(
            split_chain("#pay >> enter-frame >> #card"),
            ["#pay", "enter-frame", "#card"]
        );
        assert_eq!(
            split_chain(r#"text="a >> b" >> role=button[name="x >> y"] >> nth=0"#),
            [r#"text="a >> b""#, r#"role=button[name="x >> y"]"#, "nth=0"]
        );
        assert_eq!(split_chain(r#"text="say \"hi\" >> " >> b"#).len(), 2);
        assert_eq!(split_chain(":is(a >> b) >> c"), [":is(a >> b)", "c"]);
        assert!(split_chain("  ").is_empty());
    }

    #[test]
    fn finds_enter_frame_steps_only() {
        assert!(has_enter_frame("#pay >> enter-frame >> #card"));
        assert!(has_enter_frame("a>>enter-frame>>b"));
        assert!(!has_enter_frame("#card"));
        assert!(!has_enter_frame(r#"text="enter-frame""#));
        assert!(!has_enter_frame("#enter-frame >> b"));
    }

    #[test]
    fn spots_the_cross_origin_marker() {
        let m = format!("{CROSS_MARKER}: the frame #pay is from another origin");
        assert!(crossed(&Err(anyhow!("page script error: Error: {m}"))));
        assert!(crossed(&Ok(
            json!({"ok": false, "fatal": true, "reason": format!("bad selector: {m}")})
        )));
        assert!(crossed(&Ok(
            json!({ "error": format!("bad selector: {m}") })
        )));
        assert!(!crossed(&Ok(json!({"ok": true, "x": 1, "y": 2}))));
        assert!(!crossed(&Ok(json!(["a", "b"]))));
        assert!(!crossed(&Err(anyhow!("no element matches"))));
    }
}
