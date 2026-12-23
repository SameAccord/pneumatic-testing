//! WebSocket mocking, like Playwright's `page.route_web_socket`: answer a page's WebSocket
//! yourself, or connect it to the real server and watch or change the messages on the way.
//! Built for SignalR (Blazor Server and others), whose JSON hub protocol ends each message with
//! `\x1e` and whose MessagePack protocol sends binary frames; both go through unchanged.
//!
//! ```no_run
//! # async fn demo(tab: &pneumatic::Tab) -> anyhow::Result<()> {
//! use pneumatic::websocket::{WsMessage, signalr};
//!
//! // a mock SignalR hub: answer the handshake and one call
//! tab.route_web_socket("**/hubs/ward*", |ws| {
//!     let page = ws.clone();
//!     ws.on_message(move |m| {
//!         for rec in signalr::records(m.text().unwrap_or("")) {
//!             let v: serde_json::Value = serde_json::from_str(rec).unwrap_or_default();
//!             if v.get("protocol").is_some() {
//!                 page.send(signalr::HANDSHAKE_OK);
//!             } else if v["target"] == "GetBeds" {
//!                 page.send(signalr::completion(&v["invocationId"], serde_json::json!([12, 14])));
//!             }
//!         }
//!     });
//! })
//! .await?;
//!
//! // the real Blazor circuit, with every message the server sends counted
//! tab.route_web_socket("**/_blazor*", |ws| {
//!     let server = ws.connect_to_server();
//!     let page = ws.clone();
//!     server.on_message(move |m| page.send(m));
//! })
//! .await?;
//! # Ok(()) }
//! ```
//!
//! How it works: the DevTools protocol can watch WebSocket frames but not stop or answer them,
//! so routed sockets are replaced in the page. A small script, added before the page's own
//! scripts on every new document (`Page.addScriptToEvaluateOnNewDocument`), wraps the page's
//! `WebSocket`: a socket whose URL no route matches is the browser's own, untouched; one that
//! matches is a stand-in with the same API (`instanceof WebSocket` still holds), whose traffic
//! comes here through a DevTools binding (`Runtime.addBinding`) and whose answers go back with
//! `Runtime.evaluate`. [`WebSocketRoute::connect_to_server`] makes the stand-in open the real
//! socket inside the page, so cookies, Windows sign-in and the `Origin` header are the
//! browser's own, and pneumatic sits in the middle of every message.
//!
//! As in Playwright: without `connect_to_server` the socket is mocked and opens at once; with
//! it, messages the page sends go to the server unless [`WebSocketRoute::on_message`] is set,
//! and messages the server sends go to the page unless [`WebSocketServer::on_message`] is set.
//! When the page closes the socket, the server side is closed too (unless
//! [`WebSocketRoute::on_close`] is set); when the server closes, so does the page's side
//! (unless [`WebSocketServer::on_close`] is set).
//!
//! Limits: routes apply to sockets opened after [`crate::Tab::route_web_socket`] (reload the
//! page if it opened its socket already) and to the page and its same-process frames, not
//! workers or frames from another origin running in their own process. Callbacks run on a
//! background task in order; keep them short. Messages are not logged; their lengths are, at
//! `trace` level, with the URL masked.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Result, anyhow};
use base64::Engine;
use chromiumoxide::Page;
use chromiumoxide::cdp::browser_protocol::page::{
    AddScriptToEvaluateOnNewDocumentParams, RemoveScriptToEvaluateOnNewDocumentParams,
    ScriptIdentifier,
};
use chromiumoxide::cdp::js_protocol::runtime::{
    AddBindingParams, EvaluateParams, EventBindingCalled, ExecutionContextId,
};
use futures::StreamExt;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::route::UrlPattern;
use crate::tab::Tab;

const BINDING: &str = "__pneumaticWsBind";
const SHIM: &str = include_str!("js/websocket_shim.js");

/// A WebSocket message: text, or binary (SignalR's MessagePack protocol, protobuf...).
#[derive(Clone, PartialEq, Eq)]
pub enum WsMessage {
    Text(String),
    Binary(Vec<u8>),
}

impl WsMessage {
    /// The text of a text message.
    pub fn text(&self) -> Option<&str> {
        match self {
            WsMessage::Text(t) => Some(t),
            WsMessage::Binary(_) => None,
        }
    }
    /// The bytes (UTF-8 for a text message).
    pub fn as_bytes(&self) -> &[u8] {
        match self {
            WsMessage::Text(t) => t.as_bytes(),
            WsMessage::Binary(b) => b,
        }
    }
    pub fn len(&self) -> usize {
        self.as_bytes().len()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    fn to_json(&self) -> Value {
        match self {
            WsMessage::Text(t) => json!({ "text": t }),
            WsMessage::Binary(b) => {
                json!({ "b64": base64::engine::general_purpose::STANDARD.encode(b) })
            }
        }
    }
    fn from_json(v: &Value) -> WsMessage {
        if let Some(t) = v.get("text").and_then(Value::as_str) {
            return WsMessage::Text(t.to_string());
        }
        let b64 = v.get("b64").and_then(Value::as_str).unwrap_or("");
        WsMessage::Binary(
            base64::engine::general_purpose::STANDARD
                .decode(b64)
                .unwrap_or_default(),
        )
    }
}

// messages can hold patient data: print only their size
impl std::fmt::Debug for WsMessage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WsMessage::Text(t) => write!(f, "Text({} bytes)", t.len()),
            WsMessage::Binary(b) => write!(f, "Binary({} bytes)", b.len()),
        }
    }
}

impl From<&str> for WsMessage {
    fn from(s: &str) -> Self {
        WsMessage::Text(s.to_string())
    }
}
impl From<String> for WsMessage {
    fn from(s: String) -> Self {
        WsMessage::Text(s)
    }
}
impl From<&String> for WsMessage {
    fn from(s: &String) -> Self {
        WsMessage::Text(s.clone())
    }
}
impl From<Vec<u8>> for WsMessage {
    fn from(b: Vec<u8>) -> Self {
        WsMessage::Binary(b)
    }
}
impl From<&[u8]> for WsMessage {
    fn from(b: &[u8]) -> Self {
        WsMessage::Binary(b.to_vec())
    }
}

/// Helpers for SignalR's JSON hub protocol: records are JSON objects each ending with `\x1e`.
pub mod signalr {
    use serde_json::{Value, json};

    /// The record separator ending each JSON hub protocol message.
    pub const RS: char = '\u{1e}';
    /// The server's answer to a successful handshake.
    pub const HANDSHAKE_OK: &str = "{}\u{1e}";

    /// The records in one frame (a frame can hold several), without separators.
    pub fn records(frame: &str) -> Vec<&str> {
        frame.split(RS).filter(|r| !r.trim().is_empty()).collect()
    }

    /// The records of a frame parsed as JSON (records that do not parse are left out).
    pub fn messages(frame: &str) -> Vec<Value> {
        records(frame)
            .into_iter()
            .filter_map(|r| serde_json::from_str(r).ok())
            .collect()
    }

    /// One record: `value` as JSON followed by the separator.
    pub fn record(value: &Value) -> String {
        format!("{value}{RS}")
    }

    /// An invocation the server sends to the client (`type: 1`), as hubs call
    /// `Clients.All.SendAsync(target, args...)`.
    pub fn invocation(target: &str, arguments: Value) -> String {
        record(&json!({ "type": 1, "target": target, "arguments": arguments }))
    }

    /// The result of the client's invocation `invocation_id` (`type: 3`).
    pub fn completion(invocation_id: &Value, result: Value) -> String {
        record(&json!({ "type": 3, "invocationId": invocation_id, "result": result }))
    }

    /// A failed invocation (`type: 3` with `error`).
    pub fn completion_error(invocation_id: &Value, error: &str) -> String {
        record(&json!({ "type": 3, "invocationId": invocation_id, "error": error }))
    }

    /// A ping (`type: 6`), which keeps the connection alive.
    pub fn ping() -> String {
        record(&json!({ "type": 6 }))
    }
}

type MsgFn = Arc<dyn Fn(WsMessage) + Send + Sync>;
type CloseFn = Arc<dyn Fn(Option<u16>, String) + Send + Sync>;

/// What one routed socket knows. Shared by its [`WebSocketRoute`] and [`WebSocketServer`].
struct Socket {
    id: String,
    url: String,
    protocols: Vec<String>,
    ctx: ExecutionContextId,
    out: mpsc::UnboundedSender<(ExecutionContextId, String)>,
    page_on_message: Mutex<Option<MsgFn>>,
    page_on_close: Mutex<Option<CloseFn>>,
    server_on_message: Mutex<Option<MsgFn>>,
    server_on_close: Mutex<Option<CloseFn>>,
    connected: AtomicBool,
    opened: AtomicBool,
    closed: AtomicBool,
}

impl Socket {
    /// Queue a command for the page's stand-in (sent in order by one task).
    fn deliver(&self, cmd: Value) {
        let expr = format!(
            "window.__pneumaticWsDeliver && window.__pneumaticWsDeliver({}, {})",
            serde_json::to_string(&self.id).unwrap_or_default(),
            cmd
        );
        let _ = self.out.send((self.ctx, expr));
    }

    fn with(m: &WsMessage, t: &str) -> Value {
        let mut v = m.to_json();
        v["t"] = json!(t);
        v
    }
}

/// The page's side of a routed WebSocket (Playwright's `WebSocketRoute`). Cheap to clone.
#[derive(Clone)]
pub struct WebSocketRoute {
    s: Arc<Socket>,
}

/// The real server's side, after [`WebSocketRoute::connect_to_server`]. Cheap to clone.
#[derive(Clone)]
pub struct WebSocketServer {
    s: Arc<Socket>,
}

impl std::fmt::Debug for WebSocketRoute {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "WebSocketRoute({})",
            crate::trace::mask_url(crate::sensitive::Scanner::default_ref(), &self.s.url)
        )
    }
}

impl WebSocketRoute {
    /// The socket's URL (absolute, `ws:` or `wss:`).
    pub fn url(&self) -> &str {
        &self.s.url
    }
    /// The subprotocols the page asked for.
    pub fn protocols(&self) -> &[String] {
        &self.s.protocols
    }
    /// Send a message to the page, as if the server sent it.
    pub fn send(&self, m: impl Into<WsMessage>) {
        let m = m.into();
        tracing::trace!("ws {} -> page: {} bytes", self.s.id, m.len());
        self.s.deliver(Socket::with(&m, "message"));
    }
    /// Close the page's socket (and the server's, when connected). `code` 1000 or 3000-4999.
    pub fn close(&self, code: Option<u16>, reason: &str) {
        if self.s.connected.load(Ordering::SeqCst) {
            self.s
                .deliver(json!({ "t": "server-close", "code": code, "reason": reason }));
        }
        self.close_page(code, reason, true);
    }
    fn close_page(&self, code: Option<u16>, reason: &str, clean: bool) {
        if self.s.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        self.s.deliver(
            json!({ "t": "close", "code": code.unwrap_or(1005), "reason": reason, "clean": clean }),
        );
    }
    /// Handle the messages the page sends (instead of forwarding them to the server).
    pub fn on_message(&self, f: impl Fn(WsMessage) + Send + Sync + 'static) {
        *self.s.page_on_message.lock().unwrap() = Some(Arc::new(f));
    }
    /// Called when the page closes the socket, with its code and reason (instead of closing
    /// the server side).
    pub fn on_close(&self, f: impl Fn(Option<u16>, String) + Send + Sync + 'static) {
        *self.s.page_on_close.lock().unwrap() = Some(Arc::new(f));
    }
    /// Make the stand-in open the real socket to the same URL. Call it in the route handler;
    /// the page's socket opens when the server's does.
    pub fn connect_to_server(&self) -> WebSocketServer {
        if !self.s.connected.swap(true, Ordering::SeqCst) {
            self.s.deliver(json!({ "t": "connect" }));
        }
        WebSocketServer { s: self.s.clone() }
    }
    /// Fail the page's socket as a network error would: an `error` event, then `close` with
    /// code 1006.
    pub fn error(&self) {
        self.s.deliver(json!({ "t": "error" }));
        self.close_page(Some(1006), "", false);
    }
}

impl WebSocketServer {
    /// Send a message to the server, as if the page sent it.
    pub fn send(&self, m: impl Into<WsMessage>) {
        let m = m.into();
        tracing::trace!("ws {} -> server: {} bytes", self.s.id, m.len());
        self.s.deliver(Socket::with(&m, "server-send"));
    }
    /// Close the connection to the server.
    pub fn close(&self, code: Option<u16>, reason: &str) {
        self.s
            .deliver(json!({ "t": "server-close", "code": code, "reason": reason }));
    }
    /// Handle the messages the server sends (instead of forwarding them to the page).
    pub fn on_message(&self, f: impl Fn(WsMessage) + Send + Sync + 'static) {
        *self.s.server_on_message.lock().unwrap() = Some(Arc::new(f));
    }
    /// Called when the server closes (instead of closing the page's side).
    pub fn on_close(&self, f: impl Fn(Option<u16>, String) + Send + Sync + 'static) {
        *self.s.server_on_close.lock().unwrap() = Some(Arc::new(f));
    }
}

type RouteFn = Arc<dyn Fn(WebSocketRoute) + Send + Sync>;

/// A WebSocket URL pattern as a JavaScript regular expression `(source, flags)` for the page's
/// quick check. It may match more than the pattern (never less): the driver checks again.
pub fn js_regex(p: &UrlPattern) -> (String, String) {
    fn esc(c: char, out: &mut String) {
        if "\\^$.|?*+()[]{}".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    match p {
        UrlPattern::Exact(e) => {
            let mut s = String::from("^");
            for c in e.chars() {
                esc(c, &mut s);
            }
            s.push('$');
            (s, String::new())
        }
        UrlPattern::Regex(r) => {
            let mut src = r.as_str().to_string();
            let mut flags = String::new();
            // Rust's leading inline flags; JavaScript takes them separately
            if let Some(rest) = src.strip_prefix("(?")
                && let Some(end) = rest.find(')')
                && rest[..end].chars().all(|c| matches!(c, 'i' | 's' | 'm'))
            {
                flags = rest[..end].to_string();
                src = rest[end + 1..].to_string();
            }
            (src, flags)
        }
        UrlPattern::Glob(_, g) => {
            let mut s = String::from("^");
            let chars: Vec<char> = g.chars().collect();
            let mut i = 0;
            let mut braces = 0;
            while i < chars.len() {
                let c = chars[i];
                match c {
                    '*' => {
                        if chars.get(i + 1) == Some(&'*') {
                            s.push_str(".*");
                            i += 1;
                        } else {
                            s.push_str("[^/]*");
                        }
                    }
                    '?' => s.push('.'),
                    '{' => {
                        braces += 1;
                        s.push_str("(?:");
                    }
                    '}' if braces > 0 => {
                        braces -= 1;
                        s.push(')');
                    }
                    ',' if braces > 0 => s.push('|'),
                    '[' => {
                        // a character class: copy up to `]`
                        let mut j = i + 1;
                        let mut class = String::from("[");
                        while j < chars.len() && chars[j] != ']' {
                            if chars[j] == '\\' {
                                class.push('\\');
                            }
                            class.push(chars[j]);
                            j += 1;
                        }
                        if j < chars.len() {
                            class.push(']');
                            s.push_str(&class);
                            i = j;
                        } else {
                            s.push_str("\\[");
                        }
                    }
                    '\\' => {
                        if let Some(n) = chars.get(i + 1) {
                            esc(*n, &mut s);
                            i += 1;
                        }
                    }
                    c => esc(c, &mut s),
                }
                i += 1;
            }
            s.push('$');
            (s, String::new())
        }
    }
}

/// The interception script with the current patterns.
pub fn shim_source(patterns: &[UrlPattern]) -> String {
    let list: Vec<Value> = patterns
        .iter()
        .map(|p| {
            let (s, f) = js_regex(p);
            json!([s, f])
        })
        .collect();
    SHIM.replace("__PATTERNS__", &Value::Array(list).to_string())
}

/// Per-tab WebSocket routing. Owned by the tab (see [`crate::Tab::route_web_socket`]).
pub(crate) struct WsRouter {
    routes: Mutex<Vec<(UrlPattern, RouteFn)>>,
    sockets: Mutex<HashMap<String, Arc<Socket>>>,
    out: mpsc::UnboundedSender<(ExecutionContextId, String)>,
    script: Mutex<Option<ScriptIdentifier>>,
}

impl WsRouter {
    async fn start(tab: &Tab) -> Result<Arc<WsRouter>> {
        let page = tab.page().clone();
        let (tx, mut rx) = mpsc::unbounded_channel::<(ExecutionContextId, String)>();
        let router = Arc::new(WsRouter {
            routes: Mutex::new(Vec::new()),
            sockets: Mutex::new(HashMap::new()),
            out: tx,
            script: Mutex::new(None),
        });
        let mut calls = page.event_listener::<EventBindingCalled>().await?;
        page.execute(AddBindingParams::new(BINDING)).await?;
        // commands to the page, one at a time so they arrive in order
        let p2 = page.clone();
        let sender = tokio::spawn(async move {
            while let Some((ctx, expr)) = rx.recv().await {
                let params = match EvaluateParams::builder()
                    .expression(expr)
                    .context_id(ctx)
                    .build()
                {
                    Ok(p) => p,
                    Err(_) => continue,
                };
                if let Err(e) = p2.execute(params).await {
                    // the document went away (navigation): its sockets went with it
                    tracing::trace!("ws delivery: {e}");
                }
            }
        });
        let weak = Arc::downgrade(&router);
        let listener = tokio::spawn(async move {
            while let Some(ev) = calls.next().await {
                if ev.name != BINDING {
                    continue;
                }
                let Some(r) = weak.upgrade() else { return };
                r.on_binding(&ev.payload, ev.execution_context_id);
            }
        });
        tab.addons.tasks.lock().unwrap().extend([sender, listener]);
        Ok(router)
    }

    /// Install the script for new documents and the current one, with the current patterns.
    async fn sync(&self, page: &Page) -> Result<()> {
        let pats: Vec<UrlPattern> = self
            .routes
            .lock()
            .unwrap()
            .iter()
            .map(|(p, _)| p.clone())
            .collect();
        let src = shim_source(&pats);
        let old = self.script.lock().unwrap().take();
        if let Some(id) = old {
            page.execute(RemoveScriptToEvaluateOnNewDocumentParams::new(id))
                .await?;
        }
        let r = page
            .execute(AddScriptToEvaluateOnNewDocumentParams::new(src.clone()))
            .await?;
        *self.script.lock().unwrap() = Some(r.result.identifier.clone());
        // the page already open: sockets it opens from now on are routed too
        let ev = EvaluateParams::builder()
            .expression(src)
            .build()
            .map_err(|e| anyhow!(e))?;
        if let Err(e) = page.execute(ev).await {
            tracing::debug!("ws shim in the current document: {e}");
        }
        Ok(())
    }

    fn on_binding(&self, payload: &str, ctx: ExecutionContextId) {
        let Ok(v) = serde_json::from_str::<Value>(payload) else {
            return;
        };
        let id = v
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let t = v.get("t").and_then(Value::as_str).unwrap_or("");
        if t == "open" {
            self.on_open(&id, &v, ctx);
            return;
        }
        let Some(s) = self.sockets.lock().unwrap().get(&id).cloned() else {
            return;
        };
        let route = WebSocketRoute { s: s.clone() };
        let code = v
            .get("code")
            .and_then(Value::as_u64)
            .map(|c| c.min(u16::MAX as u64) as u16);
        let reason = v
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        match t {
            // the page sent a message
            "send" => {
                let m = WsMessage::from_json(&v);
                tracing::trace!("ws {id} page -> {} bytes", m.len());
                let h = s.page_on_message.lock().unwrap().clone();
                match h {
                    Some(f) => call(|| f(m)),
                    None if s.connected.load(Ordering::SeqCst) => {
                        s.deliver(Socket::with(&m, "server-send"));
                    }
                    None => {}
                }
            }
            // the page closed its socket
            "close" => {
                let h = s.page_on_close.lock().unwrap().clone();
                match h {
                    Some(f) => call(|| f(code, reason.clone())),
                    None if s.connected.load(Ordering::SeqCst) => {
                        s.deliver(json!({ "t": "server-close", "code": code, "reason": reason }));
                    }
                    None => {}
                }
                route.close_page(code, &reason, true);
                self.sockets.lock().unwrap().remove(&id);
            }
            "server-open" => {
                if !s.opened.swap(true, Ordering::SeqCst) {
                    s.deliver(json!({ "t": "open", "protocol": v.get("protocol") }));
                }
            }
            "server-message" => {
                let m = WsMessage::from_json(&v);
                tracing::trace!("ws {id} server -> {} bytes", m.len());
                let h = s.server_on_message.lock().unwrap().clone();
                match h {
                    Some(f) => call(|| f(m)),
                    None => s.deliver(Socket::with(&m, "message")),
                }
            }
            "server-error" => {
                if s.server_on_close.lock().unwrap().is_none() {
                    s.deliver(json!({ "t": "error" }));
                }
            }
            "server-close" => {
                let h = s.server_on_close.lock().unwrap().clone();
                match h {
                    Some(f) => call(|| f(code, reason.clone())),
                    None => {
                        let clean = v.get("clean").and_then(Value::as_bool).unwrap_or(true);
                        route.close_page(code, &reason, clean);
                        self.sockets.lock().unwrap().remove(&id);
                    }
                }
            }
            _ => {}
        }
    }

    fn on_open(&self, id: &str, v: &Value, ctx: ExecutionContextId) {
        let url = v
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let protocols: Vec<String> = v
            .get("protocols")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|p| p.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        let s = Arc::new(Socket {
            id: id.to_string(),
            url: url.clone(),
            protocols,
            ctx,
            out: self.out.clone(),
            page_on_message: Mutex::new(None),
            page_on_close: Mutex::new(None),
            server_on_message: Mutex::new(None),
            server_on_close: Mutex::new(None),
            connected: AtomicBool::new(false),
            opened: AtomicBool::new(false),
            closed: AtomicBool::new(false),
        });
        {
            let mut g = self.sockets.lock().unwrap();
            // sockets of documents that went away are never closed: keep the table small
            if g.len() > 1000 {
                g.retain(|_, s| !s.closed.load(Ordering::SeqCst));
            }
            g.insert(id.to_string(), s.clone());
        }
        let handler = self
            .routes
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|(p, _)| p.matches(&url))
            .map(|(_, f)| f.clone());
        let route = WebSocketRoute { s: s.clone() };
        tracing::debug!(
            "ws routed: {}",
            crate::trace::mask_url(crate::sensitive::Scanner::default_ref(), &url)
        );
        match handler {
            Some(f) => call(|| f(route.clone())),
            // the page's quick check matched more than the pattern: pass it through
            None => {
                route.connect_to_server();
            }
        }
        if !s.connected.load(Ordering::SeqCst) && !s.opened.swap(true, Ordering::SeqCst) {
            // a mock opens at once
            s.deliver(json!({ "t": "open", "protocol": "" }));
        }
    }
}

/// Run a user callback; a panic is logged instead of stopping every socket's traffic.
fn call(f: impl FnOnce()) {
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).is_err() {
        tracing::warn!("a WebSocket route callback panicked");
    }
}

impl Tab {
    /// Route the WebSockets this page opens to URLs matching `pattern` (a glob such as
    /// `**/_blazor*`, `re:<regex>` or an exact URL) to `handler`, called once per socket.
    /// The newest matching route wins. See [`crate::websocket`].
    pub async fn route_web_socket(
        &self,
        pattern: &str,
        handler: impl Fn(WebSocketRoute) + Send + Sync + 'static,
    ) -> Result<()> {
        let p = UrlPattern::parse(pattern)?;
        let router = {
            let mut g = self.addons.ws.lock().await;
            match &*g {
                Some(r) => r.clone(),
                None => {
                    let r = WsRouter::start(self).await?;
                    *g = Some(r.clone());
                    r
                }
            }
        };
        router.routes.lock().unwrap().push((p, Arc::new(handler)));
        router.sync(self.page()).await
    }

    /// Remove the WebSocket routes with this pattern (sockets already open stay as they are).
    /// Returns how many were removed.
    pub async fn unroute_web_socket(&self, pattern: &str) -> Result<usize> {
        let g = self.addons.ws.lock().await;
        let Some(r) = &*g else { return Ok(0) };
        let n = {
            let mut routes = r.routes.lock().unwrap();
            let before = routes.len();
            routes.retain(|(p, _)| p.source() != pattern);
            before - routes.len()
        };
        r.sync(self.page()).await?;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn re(p: &str) -> regex::Regex {
        let (s, f) = js_regex(&UrlPattern::parse(p).unwrap());
        // the JavaScript sources used here are also valid Rust regexes
        let s = if f.is_empty() {
            s
        } else {
            format!("(?{f}){s}")
        };
        regex::Regex::new(&s.replace("\\/", "/")).unwrap()
    }

    #[test]
    fn globs_become_page_side_regexes() {
        let r = re("**/_blazor*");
        assert!(
            r.is_match(
                "ws://localhost:5000/_blazor?id=abc"
                    .split('?')
                    .next()
                    .unwrap()
            )
        );
        assert!(r.is_match("wss://ehr.test/app/_blazor"));
        assert!(!r.is_match("wss://ehr.test/hubs/ward"));
        let r = re("ws://*.test/hub");
        assert!(r.is_match("ws://ward.test/hub"));
        assert!(!r.is_match("ws://a/b.test/hub"));
        let r = re("**/hubs/{ward,beds}");
        assert!(r.is_match("ws://x.test/hubs/beds"));
        assert!(!r.is_match("ws://x.test/hubs/staff"));
        let r = re("ws://x.test/v[12]/s");
        assert!(r.is_match("ws://x.test/v2/s"));
        let r = re("re:(?i)/HUB$");
        assert!(r.is_match("ws://x.test/hub"));
        let r = re("ws://x.test/a.b?c");
        assert!(r.is_match("ws://x.test/a.b?c") && !r.is_match("ws://x.test/aXb?c"));
    }

    #[test]
    fn the_quick_check_never_misses_what_the_pattern_matches() {
        let urls = [
            "ws://localhost:5000/_blazor",
            "wss://ehr.test/app/hubs/ward",
            "ws://127.0.0.1:9/hubs/beds",
            "ws://x.test/v2/s",
        ];
        for p in [
            "**/_blazor*",
            "**/hubs/*",
            "ws://127.0.0.1:9/**",
            "**/v?/s",
            "**/{_blazor,x}",
        ] {
            let pat = UrlPattern::parse(p).unwrap();
            let r = re(p);
            for u in urls {
                if pat.matches(u) {
                    assert!(r.is_match(u), "{p} should pass {u} to the driver");
                }
            }
        }
    }

    #[test]
    fn signalr_records() {
        let frame = "{\"type\":1,\"target\":\"A\",\"arguments\":[]}\u{1e}{\"type\":6}\u{1e}";
        assert_eq!(signalr::records(frame).len(), 2);
        assert_eq!(signalr::messages(frame)[1]["type"], 6);
        assert_eq!(
            signalr::completion(&json!("3"), json!({"ok": true})),
            "{\"invocationId\":\"3\",\"result\":{\"ok\":true},\"type\":3}\u{1e}"
        );
        assert!(signalr::invocation("Notify", json!(["x"])).ends_with('\u{1e}'));
        assert_eq!(signalr::ping(), "{\"type\":6}\u{1e}");
    }

    #[test]
    fn messages_round_trip_and_hide_their_content() {
        let m = WsMessage::Binary(vec![0x95, 0x01, 0xc0]);
        assert_eq!(WsMessage::from_json(&m.to_json()), m);
        let t = WsMessage::from("ssn 123-45-6789");
        assert_eq!(WsMessage::from_json(&t.to_json()), t);
        assert_eq!(format!("{t:?}"), "Text(15 bytes)");
    }

    #[test]
    fn the_shim_gets_the_patterns() {
        let src = shim_source(&[UrlPattern::parse("**/_blazor*").unwrap()]);
        assert!(!src.contains("__PATTERNS__"));
        assert!(
            src.contains(r#"[["^.*/_blazor[^/]*$",""]]"#),
            "{}",
            &src[..600]
        );
    }
}
