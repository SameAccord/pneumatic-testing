//! Live view: watch the browser pneumatic-mcp drives, and drive it yourself.
//!
//! At start pneumatic-mcp listens on a free port of 127.0.0.1 and writes
//! `<temp>/pneumatic-live/<pid>.json` (port, a random token, the working folder), so a viewer
//! can find every running server. Only requests that carry the token are answered, and only
//! with a `Host` of 127.0.0.1 or localhost (a web page elsewhere cannot reach it by renaming).
//!
//! - `GET /?t=<token>`: a page showing the browser as it is now, what each agent is doing,
//!   and the steps recorded so far. Clicks, typing and scrolling on the picture reach the
//!   page, and each click and keystroke is recorded like the agents' own actions, so
//!   "Save as test" (or `test_generate`) writes a test from what you did.
//! - `GET /status`, `GET /frame` (PNG), `GET /frame.json` (`{ png, width, height, css_width,
//!   css_height }`), `POST /input` (`{ kind, ... }`) and `POST /who` (`{ tool, who }`, which
//!   agent the next call of `tool` comes from) for other viewers, such as the Claude Code
//!   pneumatic-live mod.
//!
//! The browser is never started by looking: `/frame` answers 204 until an agent or the viewer
//! opens a page. `PNEUMATIC_LIVE=0` turns all of this off. Everything the viewer does goes
//! through the same origin allowlist as the tools, and into the audit log as `live_<kind>`.

use std::collections::VecDeque;
use std::hash::{BuildHasher, Hasher};
use std::path::PathBuf;
use std::sync::{Mutex as StdMutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use pneumatic::codegen::Action;
use pneumatic::mouse::{ClickOptions, MouseButton};
use pneumatic::sensitive::Scanner;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::CallToolResult;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use super::{GenerateArgs, Server};

const VIEWER: &str = include_str!("live.html");
/// Activity lines kept.
const MAX_ENTRIES: usize = 200;
/// How long a frame or status request waits for an agent's action to let go of the browser.
const LOCK_WAIT: Duration = Duration::from_millis(250);
const PICK: &str = "data-pneumatic-pick";

#[derive(Clone, serde::Serialize)]
struct Entry {
    id: u64,
    /// milliseconds since the epoch
    at: u64,
    /// the agent that made the call when a viewer said so (`/who`), `you` for the viewer
    who: String,
    tool: String,
    summary: String,
    /// running, ok or failed
    state: &'static str,
    ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

#[derive(Default)]
struct Live {
    entries: VecDeque<Entry>,
    next_id: u64,
    /// (tool, who, when): who the next call of a tool comes from
    labels: VecDeque<(String, String, Instant)>,
    url: String,
    title: String,
    /// last frame: png, css width and height
    frame: Option<(Vec<u8>, u64, u64)>,
}

fn live() -> &'static StdMutex<Live> {
    static L: OnceLock<StdMutex<Live>> = OnceLock::new();
    L.get_or_init(Default::default)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// One line about a call's arguments, as the audit log shows them (see [`super::audit`]).
fn summary(tool: &str, args: Option<&Map<String, Value>>) -> String {
    let Value::Object(a) = super::audit::redact(tool, args) else {
        return String::new();
    };
    let mut parts = Vec::new();
    for key in [
        "url", "element", "selector", "ref", "kind", "key", "text", "value", "name", "values",
    ] {
        match a.get(key) {
            Some(Value::String(s)) if !s.is_empty() => {
                let s = if matches!(key, "text" | "value") {
                    format!("{s:?}")
                } else {
                    s.clone()
                };
                parts.push(if matches!(key, "url" | "element" | "selector") {
                    s
                } else {
                    format!("{key} {s}")
                });
            }
            Some(Value::Array(v)) if !v.is_empty() => {
                parts.push(format!("{key} {}", Value::Array(v.clone())))
            }
            _ => {}
        }
        if parts.len() >= 2 {
            break;
        }
    }
    let s = parts.join(" · ");
    if s.chars().count() > 140 {
        format!("{}…", s.chars().take(140).collect::<String>())
    } else {
        s
    }
}

fn push(who: String, tool: &str, summary: String) -> u64 {
    let Ok(mut l) = live().lock() else { return 0 };
    l.next_id += 1;
    let id = l.next_id;
    if l.entries.len() >= MAX_ENTRIES {
        l.entries.pop_front();
    }
    l.entries.push_back(Entry {
        id,
        at: now_ms(),
        who,
        tool: tool.to_string(),
        summary,
        state: "running",
        ms: 0,
        error: None,
    });
    id
}

/// A tool call starts: shown as running, with the agent a viewer said it comes from.
pub fn begin(tool: &str, args: Option<&Map<String, Value>>) -> u64 {
    let who = live()
        .lock()
        .ok()
        .and_then(|mut l| {
            l.labels
                .retain(|(_, _, at)| at.elapsed() < Duration::from_secs(20));
            let i = l.labels.iter().position(|(t, _, _)| t == tool)?;
            l.labels.remove(i).map(|(_, w, _)| w)
        })
        .unwrap_or_else(|| "agent".into());
    push(who, tool, summary(tool, args))
}

/// A tool call ended.
pub fn end(id: u64, ok: bool, ms: u128, error: Option<&str>) {
    if let Ok(mut l) = live().lock()
        && let Some(e) = l.entries.iter_mut().rev().find(|e| e.id == id)
    {
        e.state = if ok { "ok" } else { "failed" };
        e.ms = ms as u64;
        e.error = error.map(|s| s.chars().take(300).collect());
    }
}

/// Removes the registry file when pneumatic-mcp exits.
pub struct Guard(Option<PathBuf>);

impl Drop for Guard {
    fn drop(&mut self) {
        if let Some(p) = &self.0 {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// Where running servers list themselves.
pub fn registry_dir() -> PathBuf {
    std::env::temp_dir().join("pneumatic-live")
}

fn new_token() -> String {
    let mut s = String::new();
    for _ in 0..2 {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u128(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0),
        );
        h.write_u32(std::process::id());
        s.push_str(&format!("{:016x}", h.finish()));
    }
    s
}

/// Listen, list this server in the registry, and serve viewers until the process ends.
pub async fn start(server: Server) -> Guard {
    if std::env::var("PNEUMATIC_LIVE").is_ok_and(|v| matches!(v.as_str(), "0" | "off" | "false")) {
        return Guard(None);
    }
    let listener = match TcpListener::bind("127.0.0.1:0").await {
        Ok(l) => l,
        Err(e) => {
            tracing::warn!("live view off: {e}");
            return Guard(None);
        }
    };
    let Ok(port) = listener.local_addr().map(|a| a.port()) else {
        return Guard(None);
    };
    let token = new_token();
    let dir = registry_dir();
    let file = dir.join(format!("{}.json", std::process::id()));
    let info = json!({
        "pid": std::process::id(),
        "port": port,
        "token": token,
        "cwd": std::env::current_dir().map(|d| d.display().to_string()).unwrap_or_default(),
        "output_dir": server.cfg.output_dir.display().to_string(),
        "started": now_ms(),
        "version": env!("CARGO_PKG_VERSION"),
    });
    // the token opens the view: for this user only
    if let Err(e) = pneumatic::storage_state::private_dir(&dir).and_then(|_| {
        let info = serde_json::to_vec_pretty(&info).unwrap_or_default();
        pneumatic::storage_state::write_private(&file, &info)
    }) {
        tracing::warn!("live view: could not write {}: {e}", file.display());
    }
    eprintln!("pneumatic-mcp: live view at http://127.0.0.1:{port}/?t={token}");
    tokio::spawn(prune_registry(dir, file.clone()));
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                continue;
            };
            let (server, token) = (server.clone(), token.clone());
            tokio::spawn(async move {
                let _ = tokio::time::timeout(
                    Duration::from_secs(120),
                    handle(stream, server, token, port),
                )
                .await;
            });
        }
    });
    Guard(Some(file))
}

/// Remove entries of servers that are gone (killed, so their own file stayed).
async fn prune_registry(dir: PathBuf, mine: PathBuf) {
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return;
    };
    for f in rd.flatten() {
        let p = f.path();
        if p == mine || p.extension().is_none_or(|e| e != "json") {
            continue;
        }
        let port = std::fs::read(&p)
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .and_then(|v| v["port"].as_u64());
        let alive = match port {
            Some(port) => matches!(
                tokio::time::timeout(
                    Duration::from_millis(500),
                    TcpStream::connect(("127.0.0.1", port as u16))
                )
                .await,
                Ok(Ok(_))
            ),
            None => false,
        };
        if !alive {
            let _ = std::fs::remove_file(&p);
        }
    }
}

struct Request {
    method: String,
    path: String,
    query: Vec<(String, String)>,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
    fn param(&self, name: &str) -> Option<&str> {
        self.query
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' => match s
                .get(i + 1..i + 3)
                .and_then(|h| u8::from_str_radix(h, 16).ok())
            {
                Some(v) => {
                    out.push(v);
                    i += 2;
                }
                None => out.push(b'%'),
            },
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

async fn read_request(stream: &mut TcpStream) -> Option<Request> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    let head_end = loop {
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
        if buf.len() > 32 * 1024 {
            return None;
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let method = first.next()?.to_string();
    let target = first.next()?.to_string();
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect();
    let (path, q) = target.split_once('?').unwrap_or((&target, ""));
    let query = q
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (decode(k), decode(v))
        })
        .collect();
    let len: usize = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.parse().ok())
        .unwrap_or(0);
    if len > 256 * 1024 {
        return None;
    }
    let mut body = buf[head_end + 4..].to_vec();
    while body.len() < len {
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    body.truncate(len);
    Some(Request {
        method,
        path: path.to_string(),
        query,
        headers,
        body,
    })
}

async fn respond(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    extra: &[(&str, String)],
    body: &[u8],
) {
    let mut head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n",
        body.len()
    );
    for (k, v) in extra {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes()).await;
    let _ = stream.write_all(body).await;
    let _ = stream.shutdown().await;
}

async fn respond_json(stream: &mut TcpStream, status: &str, v: &Value) {
    respond(
        stream,
        status,
        "application/json",
        &[],
        v.to_string().as_bytes(),
    )
    .await
}

async fn handle(mut stream: TcpStream, server: Server, token: String, port: u16) {
    let Some(req) = read_request(&mut stream).await else {
        return;
    };
    // only this machine's names: a page elsewhere that points a name at 127.0.0.1 is refused
    let host_ok = req
        .header("host")
        .is_some_and(|h| h == format!("127.0.0.1:{port}") || h == format!("localhost:{port}"));
    let token_ok = req.param("t") == Some(token.as_str())
        || req.header("x-pneumatic-token") == Some(token.as_str());
    if !host_ok || !token_ok {
        respond(
            &mut stream,
            "403 Forbidden",
            "text/plain",
            &[],
            b"forbidden",
        )
        .await;
        return;
    }
    let body: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/") => {
            respond(
                &mut stream,
                "200 OK",
                "text/html; charset=utf-8",
                &[(
                    "Content-Security-Policy",
                    "default-src 'self'; img-src 'self' blob: data:; style-src 'unsafe-inline'; script-src 'unsafe-inline'; connect-src 'self'".into(),
                )],
                VIEWER.as_bytes(),
            )
            .await
        }
        ("GET", "/status") => respond_json(&mut stream, "200 OK", &status(&server).await).await,
        ("GET", "/frame") => match frame(&server).await {
            Some((png, w, h, busy)) => {
                respond(
                    &mut stream,
                    "200 OK",
                    "image/png",
                    &[
                        ("X-Css-Width", w.to_string()),
                        ("X-Css-Height", h.to_string()),
                        ("X-Busy", (busy as u8).to_string()),
                    ],
                    &png,
                )
                .await
            }
            None => respond(&mut stream, "204 No Content", "text/plain", &[], b"").await,
        },
        ("GET", "/frame.json") => {
            use base64::Engine as _;
            let v = match frame(&server).await {
                Some((png, w, h, busy)) => json!({
                    "png": base64::engine::general_purpose::STANDARD.encode(&png),
                    "css_width": w, "css_height": h, "busy": busy,
                }),
                None => json!({ "none": true }),
            };
            respond_json(&mut stream, "200 OK", &v).await
        }
        ("POST", "/who") => {
            let tool = body["tool"].as_str().unwrap_or("").trim_start_matches("mcp__pneumatic__");
            let who = body["who"].as_str().unwrap_or("").chars().take(60).collect::<String>();
            if !tool.is_empty() && !who.is_empty()
                && let Ok(mut l) = live().lock()
            {
                l.labels.push_back((tool.to_string(), who, Instant::now()));
                while l.labels.len() > 50 {
                    l.labels.pop_front();
                }
            }
            respond_json(&mut stream, "200 OK", &json!({ "ok": true })).await
        }
        ("POST", "/input") => {
            let v = input(&server, &body).await;
            respond_json(&mut stream, "200 OK", &v).await
        }
        _ => respond(&mut stream, "404 Not Found", "text/plain", &[], b"not found").await,
    }
}

/// The recorded steps as a list, and how many.
fn steps(server: &Server) -> (String, usize) {
    let text = server
        .recording
        .lock()
        .map(|r| r.describe())
        .unwrap_or_default();
    let n = if text.starts_with('(') {
        0
    } else {
        text.lines().count()
    };
    (text, n)
}

async fn status(server: &Server) -> Value {
    let (open, busy) = match tokio::time::timeout(LOCK_WAIT, server.session.lock()).await {
        Ok(g) => match g.as_ref() {
            Some(s) => {
                let read = async { (s.tab.url().await.ok(), s.tab.title().await.ok()) };
                if let Ok((url, title)) =
                    tokio::time::timeout(Duration::from_millis(500), read).await
                    && let Ok(mut l) = live().lock()
                {
                    l.url = url.unwrap_or_default();
                    l.title = title.unwrap_or_default();
                }
                (true, false)
            }
            None => (false, false),
        },
        Err(_) => (true, true),
    };
    let (step_text, step_count) = steps(server);
    let l = live().lock();
    let (url, title, entries) = match &l {
        Ok(l) => (
            l.url.clone(),
            l.title.clone(),
            l.entries.iter().rev().take(60).cloned().collect::<Vec<_>>(),
        ),
        Err(_) => (String::new(), String::new(), vec![]),
    };
    json!({
        "pid": std::process::id(),
        "cwd": std::env::current_dir().map(|d| d.display().to_string()).unwrap_or_default(),
        "browser_open": open,
        "busy": busy,
        "url": if open { url } else { String::new() },
        "title": if open { title } else { String::new() },
        "steps": step_text,
        "step_count": step_count,
        "activity": entries,
    })
}

/// The page as it is now (png, css width, css height, busy). While an agent's action holds the
/// browser the last frame comes back, marked busy. `None` with no browser open.
async fn frame(server: &Server) -> Option<(Vec<u8>, u64, u64, bool)> {
    let cached = || {
        live()
            .lock()
            .ok()
            .and_then(|l| l.frame.clone())
            .map(|(p, w, h)| (p, w, h, true))
    };
    let Ok(g) = tokio::time::timeout(LOCK_WAIT, server.session.lock()).await else {
        return cached();
    };
    let s = g.as_ref()?;
    let shot = async {
        let png = s.tab.screenshot(false).await.ok()?;
        let size = s.tab.eval("[innerWidth, innerHeight]").await.ok()?;
        Some((png, size[0].as_u64()?, size[1].as_u64()?))
    };
    match tokio::time::timeout(Duration::from_secs(3), shot).await {
        Ok(Some((png, w, h))) => {
            if let Ok(mut l) = live().lock() {
                l.frame = Some((png.clone(), w, h));
            }
            Some((png, w, h, false))
        }
        _ => {
            drop(g);
            cached()
        }
    }
}

fn result_text(r: &CallToolResult) -> String {
    r.content
        .iter()
        .filter_map(|c| c.as_text().map(|t| t.text.clone()))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Mark the element at a point (inside open shadow roots too) and say what it is.
fn pick_js(x: f64, y: f64) -> String {
    format!(
        r#"(() => {{
  document.querySelectorAll('[{PICK}]').forEach(e => e.removeAttribute('{PICK}'));
  let e = document.elementFromPoint({x}, {y});
  while (e && e.shadowRoot) {{ const i = e.shadowRoot.elementFromPoint({x}, {y}); if (!i || i === e) break; e = i; }}
  if (!e) return null;
  const t = e.closest('a,button,input,select,textarea,label,summary,option,[role=button],[role=link],[role=checkbox],[role=radio],[role=tab],[role=menuitem],[role=option],[role=switch],[onclick],[contenteditable=""],[contenteditable=true]') || e;
  t.setAttribute('{PICK}', '1');
  return {{
    tag: t.tagName.toLowerCase(), type: (t.type || '').toLowerCase(),
    text: ((t.innerText || t.value || '') + '').trim().replace(/\s+/g, ' ').slice(0, 300),
    options: t.tagName === 'SELECT' ? [...t.options].map(o => ({{ value: o.value, label: o.label || o.text }})) : null,
  }};
}})()"#
    )
}

/// Mark the focused field, when it takes text, and give its value.
const FOCUSED_JS: &str = r#"(() => {
  document.querySelectorAll('[data-pneumatic-pick]').forEach(e => e.removeAttribute('data-pneumatic-pick'));
  let e = document.activeElement;
  while (e && e.shadowRoot && e.shadowRoot.activeElement) e = e.shadowRoot.activeElement;
  if (!e) return null;
  const tag = e.tagName.toLowerCase(), type = (e.type || '').toLowerCase();
  const text = e.isContentEditable || tag === 'textarea' ||
    (tag === 'input' && !['checkbox','radio','button','submit','reset','file','image','range','color'].includes(type));
  if (!text) return null;
  e.setAttribute('data-pneumatic-pick', '1');
  return { value: e.isContentEditable ? e.innerText : e.value, type };
})()"#;

const UNPICK_JS: &str = "document.querySelectorAll('[data-pneumatic-pick]').forEach(e => e.removeAttribute('data-pneumatic-pick'))";

/// What the viewer asks, done on the live page and recorded as a test step where it is one.
async fn input(server: &Server, body: &Value) -> Value {
    let kind = body["kind"].as_str().unwrap_or("").to_string();
    let args = body.as_object().cloned().unwrap_or_default();
    let mut said = args.clone();
    said.remove("kind");
    let tool = format!("live_{kind}");
    let id = push("you".into(), &tool, summary(&tool, Some(&said)));
    let start = Instant::now();
    let r = run_input(server, &kind, body).await;
    let (ok, msg, extra) = match &r {
        Ok((m, x)) => (true, m.clone(), x.clone()),
        Err(e) => (false, e.clone(), Value::Null),
    };
    end(
        id,
        ok,
        start.elapsed().as_millis(),
        (!ok).then_some(msg.as_str()),
    );
    server.audit.record(
        &format!("live_{kind}"),
        Some(&args),
        ok,
        start.elapsed().as_millis(),
        (!ok).then_some(msg.as_str()),
    );
    let (steps, step_count) = steps(server);
    json!({ "ok": ok, "message": msg, "extra": extra, "steps": steps, "step_count": step_count })
}

fn num(v: &Value, k: &str) -> Result<f64, String> {
    v[k].as_f64().ok_or_else(|| format!("`{k}` is missing"))
}

async fn run_input(server: &Server, kind: &str, b: &Value) -> Result<(String, Value), String> {
    // steps that need no browser
    match kind {
        "clear" => {
            let n = server.recording.lock().map(|mut r| r.clear()).unwrap_or(0);
            return Ok((format!("Forgot {n} recorded steps."), Value::Null));
        }
        "save" => {
            let name = b["name"].as_str().unwrap_or("").trim();
            if name.is_empty() {
                return Err("give the test a name".into());
            }
            let r = server
                .test_generate(Parameters(GenerateArgs {
                    name: name.to_string(),
                    base_url: None,
                    save: Some(true),
                    covers: vec![],
                }))
                .await
                .map_err(|e| e.message.to_string())?;
            let text = result_text(&r);
            return if r.is_error == Some(true) {
                Err(text)
            } else {
                Ok((text, Value::Null))
            };
        }
        _ => {}
    }
    let guard = server.open().await.map_err(|r| result_text(&r))?;
    let s = guard.as_ref().ok_or("no browser")?;
    let tab = &s.tab;
    let err = |e: anyhow::Error| format!("{e:#}");
    let out = match kind {
        "open" => {
            let mut url = b["url"].as_str().unwrap_or("").trim().to_string();
            if url.is_empty() {
                return Err("give an address".into());
            }
            if !url.contains("://") && url != "about:blank" {
                url = format!("http://{url}");
            }
            server.allowed(&url).map_err(|r| result_text(&r))?;
            tab.goto(&url).await.map_err(err)?;
            if let Ok(mut r) = server.recording.lock() {
                r.goto(&url);
            }
            (format!("Opened {url}"), Value::Null)
        }
        "back" => {
            tab.back().await.map_err(err)?;
            ("Went back".into(), Value::Null)
        }
        "click" => {
            let (x, y) = (num(b, "x")?, num(b, "y")?);
            let button =
                MouseButton::parse(b["button"].as_str().unwrap_or("left")).unwrap_or_default();
            let double = b["double"].as_bool().unwrap_or(false);
            let picked = tab.eval(&pick_js(x, y)).await.map_err(err)?;
            if picked["tag"] == "select" && button == MouseButton::Left {
                // a native list never shows in a screenshot: the viewer offers its options
                let _ = tab.eval(UNPICK_JS).await;
                return Ok((
                    "Choose an option".into(),
                    json!({ "select": picked["options"], "x": x, "y": y }),
                ));
            }
            let d = if picked.is_null() {
                None
            } else {
                server.describe(tab, &format!("[{PICK}]"), false).await
            };
            let _ = tab.eval(UNPICK_JS).await;
            let d = d.filter(|d| !d.0.contains(PICK));
            let opts = ClickOptions {
                button,
                click_count: if double { 2 } else { 1 },
                ..ClickOptions::default()
            };
            tab.mouse_click(x, y, &opts).await.map_err(err)?;
            let step = match (button, double) {
                (MouseButton::Left, false) => Some("click"),
                (MouseButton::Left, true) => Some("dblclick"),
                (MouseButton::Right, false) => Some("right_click"),
                _ => None,
            };
            let msg = match (&d, step) {
                (Some(d), Some(step)) => format!("{step} {}", d.0),
                _ => "Clicked (not recorded: no stable selector for that spot)".into(),
            };
            if let Some(step) = step {
                server.record_step(step, d, |_| {});
            }
            (msg, Value::Null)
        }
        "select" => {
            let (x, y) = (num(b, "x")?, num(b, "y")?);
            let value = b["value"].as_str().ok_or("`value` is missing")?.to_string();
            let picked = tab.eval(&pick_js(x, y)).await.map_err(err)?;
            if picked["tag"] != "select" {
                let _ = tab.eval(UNPICK_JS).await;
                return Err("the list moved; click it again".into());
            }
            let d = server.describe(tab, &format!("[{PICK}]"), false).await;
            tab.select_option(&format!("[{PICK}]"), &[value.as_str()])
                .await
                .map_err(err)?;
            let _ = tab.eval(UNPICK_JS).await;
            let d = d.filter(|d| !d.0.contains(PICK));
            let msg = match &d {
                Some(d) => format!("select {:?} in {}", value, d.0),
                None => "Selected (not recorded: no stable selector)".into(),
            };
            server.record_step("select", d, |s| s.values = vec![value.clone()]);
            (msg, Value::Null)
        }
        "key" | "text" => {
            let named = |k: &str| k.chars().count() > 1 && !matches!(k, "Backspace" | "Delete");
            if kind == "text" {
                let text = b["text"].as_str().unwrap_or("");
                tab.eval(&format!(
                    "document.execCommand('insertText', false, {})",
                    serde_json::to_string(text).unwrap_or_default()
                ))
                .await
                .map_err(err)?;
            } else {
                let key = b["key"].as_str().ok_or("`key` is missing")?;
                if key == "+" {
                    tab.eval("document.execCommand('insertText', false, '+')")
                        .await
                        .map_err(err)?;
                } else {
                    tab.press(key).await.map_err(err)?;
                }
                if named(key) {
                    server.record(
                        Action {
                            action: "press".into(),
                            key: Some(key.to_string()),
                            ..Default::default()
                        },
                        None,
                    );
                    return Ok((format!("press {key}"), Value::Null));
                }
            }
            // a character, Backspace or a paste: record the field's whole value as a fill
            let f = tab.eval(FOCUSED_JS).await.map_err(err)?;
            if f.is_null() {
                return Ok(("Typed (no text field has the focus)".into(), Value::Null));
            }
            let d = server.describe(tab, &format!("[{PICK}]"), false).await;
            let _ = tab.eval(UNPICK_JS).await;
            let d = d.filter(|d| !d.0.contains(PICK));
            let value = f["value"].as_str().unwrap_or("").to_string();
            let secret = d.as_ref().is_some_and(|d| d.2)
                || f["type"] == "password"
                || !Scanner::default_ref().find(&value, "typed").is_empty();
            let msg = match &d {
                Some(d) if secret => format!("fill {} (secret)", d.0),
                Some(d) => format!("fill {} {:?}", d.0, value),
                None => "Typed (not recorded: no stable selector for that field)".into(),
            };
            server.record_step("fill", d, |s| {
                s.secret = secret;
                s.value = Some(if secret { String::new() } else { value.clone() });
            });
            (msg, Value::Null)
        }
        "wheel" => {
            let (x, y) = (num(b, "x")?, num(b, "y")?);
            tab.mouse_move(x, y, 1).await.map_err(err)?;
            tab.mouse_wheel(
                b["dx"].as_f64().unwrap_or(0.0),
                b["dy"].as_f64().unwrap_or(0.0),
            )
            .await
            .map_err(err)?;
            ("Scrolled".into(), Value::Null)
        }
        "expect" => {
            let (x, y) = (num(b, "x")?, num(b, "y")?);
            let check = b["check"].as_str().unwrap_or("text");
            let picked = tab.eval(&pick_js(x, y)).await.map_err(err)?;
            if picked.is_null() {
                return Err("nothing there".into());
            }
            let about_text = check == "text";
            let d = server.describe(tab, &format!("[{PICK}]"), about_text).await;
            let _ = tab.eval(UNPICK_JS).await;
            let d = d
                .filter(|d| !d.0.contains(PICK))
                .ok_or("no stable selector for that element")?;
            let text = picked["text"].as_str().unwrap_or("").to_string();
            let (action, value) = match check {
                "visible" => ("expect_visible", None),
                _ if text.is_empty() => ("expect_visible", None),
                _ if text.chars().count() > 80 => (
                    "expect_contains",
                    Some(text.chars().take(80).collect::<String>()),
                ),
                _ => ("expect_text", Some(text)),
            };
            let secret = value
                .as_deref()
                .is_some_and(|v| !Scanner::default_ref().find(v, "expected").is_empty());
            let msg = match &value {
                Some(v) if !secret => format!("{action} {} {v:?}", d.0),
                _ => format!("{action} {}", d.0),
            };
            server.record(
                Action {
                    action: action.into(),
                    selector: Some(d.0.clone()),
                    value: value.map(|v| if secret { String::new() } else { v }),
                    secret,
                    ..Default::default()
                },
                Some(d.1),
            );
            (msg, Value::Null)
        }
        other => return Err(format!("unknown input kind {other:?}")),
    };
    if let Some(r) = server.left_allowed(tab).await {
        return Err(result_text(&r));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_strings_decode() {
        assert_eq!(decode("a%20b+c"), "a b c");
        assert_eq!(decode("%zz"), "%zz");
        assert_eq!(decode("a%2F"), "a/");
        assert_eq!(decode("%aé%é"), "%aé%é");
    }

    #[test]
    fn summaries_mask_and_shorten() {
        let mut m = Map::new();
        m.insert("element".into(), json!("Save button"));
        m.insert("ref".into(), json!("e12"));
        assert_eq!(summary("browser_click", Some(&m)), "Save button · ref e12");
        assert_eq!(summary("browser_click", None), "");
        let mut m = Map::new();
        m.insert("text".into(), json!("hunter2"));
        let s = summary("browser_type", Some(&m));
        assert!(!s.contains("hunter2"), "{s}");
    }

    #[test]
    fn labels_name_the_next_call() {
        live().lock().unwrap().labels.push_back((
            "browser_click".into(),
            "healer".into(),
            Instant::now(),
        ));
        let a = begin("browser_type", None);
        let b = begin("browser_click", None);
        let l = live().lock().unwrap();
        let who = |id| l.entries.iter().find(|e| e.id == id).unwrap().who.clone();
        assert_eq!(who(a), "agent");
        assert_eq!(who(b), "healer");
    }
}
