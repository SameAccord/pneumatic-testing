//! A W3C WebDriver (classic, HTTP) endpoint on top of [`Driver`](crate::Driver) and
//! [`Tab`](crate::Tab), so Selenium suites (and any WebDriver client) run on pneumatic
//! unchanged: point `webdriver.Remote` at it. The `pneumatic-webdriver` binary serves it; see
//! `docs/webdriver.md` for what is supported.
//!
//! ```no_run
//! # async fn demo() -> anyhow::Result<()> {
//! use pneumatic::webdriver::{ServerDefaults, serve};
//! let (addr, server, task) = serve("127.0.0.1:4444", ServerDefaults::default()).await?;
//! println!("WebDriver at http://{addr}");
//! task.await?;
//! server.shutdown().await;
//! # Ok(()) }
//! ```
//!
//! Element ids are pneumatic `ref=` selectors, so Element Click and Element Send Keys go through
//! the Tab's actions: they auto-wait (up to `pneumatic:options.actionTimeout`, 5 s by default) for
//! the element to be visible, enabled, still and not covered before they act, where a stock
//! driver fails at once with "element click intercepted".

pub mod caps;
pub mod error;
pub mod http;
pub mod keys;
pub mod route;
pub mod session;
pub mod upload;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use serde_json::{Value, json};
use tokio::io::BufReader;
use tokio::net::TcpListener;
use tokio::sync::Mutex;
use tokio::task::JoinHandle;

pub use caps::{ServerDefaults, SessionConfig, Timeouts};
pub use error::{ErrorCode, WdError};
pub(crate) use http::is_loopback_host;
pub use route::{Command, route};
use session::Session;

type Shared = Arc<Mutex<Session>>;

/// Connections served at once.
const MAX_CONNECTIONS: usize = 256;
/// How long a client may take to send one request, once it started.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);

/// The WebDriver server: its sessions and defaults.
pub struct Server {
    sessions: Mutex<HashMap<String, Shared>>,
    defaults: ServerDefaults,
    loopback_only: bool,
}

/// Listen on `addr` and serve WebDriver until the task is dropped. Binding anything but a
/// loopback address lets other machines start browsers on this one: the binary asks for
/// `--allow-remote` first.
pub async fn serve(
    addr: &str,
    defaults: ServerDefaults,
) -> Result<(SocketAddr, Arc<Server>, JoinHandle<()>)> {
    let listener = TcpListener::bind(addr).await?;
    let bound = listener.local_addr()?;
    let server = Arc::new(Server {
        sessions: Mutex::new(HashMap::new()),
        defaults,
        loopback_only: bound.ip().is_loopback(),
    });
    let srv = server.clone();
    let slots = Arc::new(tokio::sync::Semaphore::new(MAX_CONNECTIONS));
    let task = tokio::spawn(async move {
        loop {
            let (sock, peer) = match listener.accept().await {
                Ok(x) => x,
                Err(e) => {
                    tracing::warn!("accept: {e}");
                    // out of handles, most likely: do not spin until there are some
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    continue;
                }
            };
            let Ok(slot) = slots.clone().try_acquire_owned() else {
                tracing::warn!("refused a connection from {peer}: {MAX_CONNECTIONS} are open");
                continue;
            };
            let srv = srv.clone();
            tokio::spawn(async move {
                let _slot = slot;
                let _ = sock.set_nodelay(true);
                if let Err(e) = srv.connection(sock).await {
                    tracing::debug!("connection from {peer}: {e}");
                }
            });
        }
    });
    Ok((bound, server, task))
}

fn new_session_id() -> String {
    use std::hash::{BuildHasher, Hasher};
    static COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    // RandomState is seeded from the OS's random source
    let mut out = String::new();
    for i in 0..2u64 {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u128(t);
        h.write_u64(n);
        h.write_u64(i);
        out.push_str(&format!("{:016x}", h.finish()));
    }
    out
}

impl Server {
    async fn connection(&self, sock: tokio::net::TcpStream) -> std::io::Result<()> {
        let (r, mut w) = sock.into_split();
        let mut r = BufReader::new(r);
        loop {
            // between requests a client may wait as long as it likes
            if tokio::io::AsyncBufReadExt::fill_buf(&mut r)
                .await?
                .is_empty()
            {
                return Ok(());
            }
            let read = http::read_request(&mut r, self.loopback_only);
            let read = tokio::time::timeout(REQUEST_TIMEOUT, read)
                .await
                .unwrap_or_else(|_| {
                    Err(http::BadRequest {
                        status: 408,
                        message: "the request took too long to arrive".into(),
                    })
                });
            let req = match read {
                Ok(Some(req)) => req,
                Ok(None) => return Ok(()),
                Err(bad) => {
                    let e = if bad.status == 403 {
                        tracing::warn!("refused a request: {}", bad.message);
                        WdError::new(ErrorCode::UnknownError, bad.message)
                    } else {
                        WdError::invalid_argument(bad.message)
                    };
                    let body = serde_json::to_vec(&e.body()).unwrap_or_default();
                    http::write_json(&mut w, bad.status, &body, false).await?;
                    return Ok(());
                }
            };
            let started = std::time::Instant::now();
            let (status, value) = self.handle(&req.method, &req.path, &req.body).await;
            tracing::debug!(
                "{} {} -> {status} in {} ms",
                req.method,
                req.path,
                started.elapsed().as_millis()
            );
            let body = serde_json::to_vec(&value).unwrap_or_default();
            http::write_json(&mut w, status, &body, req.keep_alive).await?;
            if !req.keep_alive {
                return Ok(());
            }
        }
    }

    /// Answer one request: the status and JSON body. Public for tests and embedding.
    pub async fn handle(&self, method: &str, path: &str, raw: &[u8]) -> (u16, Value) {
        match self.dispatch(method, path, raw).await {
            Ok(v) => (200, json!({ "value": v })),
            Err(e) => {
                if e.code != ErrorCode::NoSuchElement {
                    tracing::info!("{method} {path}: {e}");
                }
                (e.status(), e.body())
            }
        }
    }

    async fn dispatch(&self, method: &str, path: &str, raw: &[u8]) -> Result<Value, WdError> {
        let routed = route(method, path)?;
        let body: Value = if raw.iter().all(u8::is_ascii_whitespace) {
            json!({})
        } else {
            serde_json::from_slice(raw)
                .map_err(|e| WdError::invalid_argument(format!("the body is not JSON: {e}")))?
        };
        if method.eq_ignore_ascii_case("POST") && !body.is_object() {
            return Err(WdError::invalid_argument("the body must be a JSON object"));
        }
        match routed.command {
            Command::Status => {
                let n = self.sessions.lock().await.len();
                Ok(json!({
                    "ready": true,
                    "message": format!("pneumatic-webdriver ready ({n} session(s))"),
                    "build": {"version": env!("CARGO_PKG_VERSION")},
                }))
            }
            Command::NewSession => {
                let cfg = caps::match_capabilities(&body, &self.defaults)?;
                let id = new_session_id();
                let s = Session::start(id.clone(), &cfg).await?;
                let caps = s.capabilities.clone();
                tracing::info!(
                    "session {id}: {} {}{}",
                    caps["browserName"].as_str().unwrap_or(""),
                    caps["browserVersion"].as_str().unwrap_or(""),
                    if cfg.headless { " (headless)" } else { "" }
                );
                self.sessions
                    .lock()
                    .await
                    .insert(id.clone(), Arc::new(Mutex::new(s)));
                Ok(json!({ "sessionId": id, "capabilities": caps }))
            }
            Command::DeleteSession => {
                let id = routed.session.unwrap_or_default();
                let s = self
                    .sessions
                    .lock()
                    .await
                    .remove(&id)
                    .ok_or_else(|| no_session(&id))?;
                s.lock().await.close().await;
                tracing::info!("session {id} ended");
                Ok(Value::Null)
            }
            cmd => {
                let id = routed.session.unwrap_or_default();
                let s = self
                    .sessions
                    .lock()
                    .await
                    .get(&id)
                    .cloned()
                    .ok_or_else(|| no_session(&id))?;
                let mut g = s.lock().await;
                let r = g.exec(cmd, &body).await;
                if g.ended {
                    self.sessions.lock().await.remove(&id);
                    g.close().await;
                    tracing::info!("session {id} ended: its last window closed");
                }
                r
            }
        }
    }

    /// End every session (closing the browsers this server launched).
    pub async fn shutdown(&self) {
        let all: Vec<Shared> = self.sessions.lock().await.drain().map(|(_, s)| s).collect();
        for s in all {
            s.lock().await.close().await;
        }
    }
}

fn no_session(id: &str) -> WdError {
    WdError::new(
        ErrorCode::InvalidSessionId,
        format!("no session `{id}` (it ended, or never existed)"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server() -> Server {
        Server {
            sessions: Mutex::new(HashMap::new()),
            defaults: ServerDefaults::default(),
            loopback_only: true,
        }
    }

    #[tokio::test]
    async fn status_and_errors_without_a_browser() {
        let s = server();
        let (st, v) = s.handle("GET", "/status", b"").await;
        assert_eq!(st, 200);
        assert_eq!(v["value"]["ready"], true);

        let (st, v) = s.handle("GET", "/session/nope/url", b"").await;
        assert_eq!(st, 404);
        assert_eq!(v["value"]["error"], "invalid session id");

        let (st, v) = s.handle("POST", "/session/nope/url", b"not json").await;
        assert_eq!(st, 400);
        assert_eq!(v["value"]["error"], "invalid argument");

        let (st, v) = s.handle("POST", "/session/nope/url", b"[1]").await;
        assert_eq!(st, 400);
        assert_eq!(v["value"]["error"], "invalid argument");

        let (st, v) = s.handle("GET", "/session/nope/bogus", b"").await;
        assert_eq!(st, 404);
        assert_eq!(v["value"]["error"], "unknown command");

        let (st, v) = s.handle("PUT", "/status", b"").await;
        assert_eq!(st, 405);
        assert_eq!(v["value"]["error"], "unknown method");

        let (st, v) = s.handle("DELETE", "/session/nope", b"").await;
        assert_eq!(st, 404);
        assert_eq!(v["value"]["error"], "invalid session id");

        let body = br#"{"capabilities": {"alwaysMatch": {"browserName": "firefox"}}}"#;
        let (st, v) = s.handle("POST", "/session", body).await;
        assert_eq!(st, 500);
        assert_eq!(v["value"]["error"], "session not created");
        assert!(v["value"]["stacktrace"].is_string());
    }

    #[test]
    fn session_ids_are_unique_hex() {
        let a = new_session_id();
        let b = new_session_id();
        assert_eq!(a.len(), 32);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }
}
