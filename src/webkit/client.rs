//! A W3C WebDriver (classic, HTTP) client: just enough HTTP/1.1 over a tokio `TcpStream` for a
//! driver on this machine (`WebKitWebDriver`, `WPEWebDriver`, `safaridriver`), with keep-alive,
//! `Content-Length` and chunked bodies. No TLS: drivers listen on plain HTTP, normally on
//! loopback. This keeps reqwest, hyper and rustls out of the default build.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::Mutex;

/// Largest response accepted (a full-page screenshot of a long page is the biggest).
const MAX_BODY: usize = 256 * 1024 * 1024;

/// An error the driver answered with (the spec's `{"value": {"error", "message"}}`).
#[derive(Debug, Clone, PartialEq)]
pub struct WebDriverError {
    /// HTTP status of the answer.
    pub status: u16,
    /// The spec's error code, such as `no such window` or `javascript error`.
    pub error: String,
    pub message: String,
}

impl std::fmt::Display for WebDriverError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.message.is_empty() {
            write!(f, "WebDriver error: {}", self.error)
        } else {
            write!(f, "WebDriver error: {}: {}", self.error, self.message)
        }
    }
}

impl std::error::Error for WebDriverError {}

/// The spec error code of `e`, when the driver answered with one.
pub(crate) fn error_code(e: &anyhow::Error) -> Option<&str> {
    e.chain()
        .find_map(|c| c.downcast_ref::<WebDriverError>())
        .map(|w| w.error.as_str())
}

/// Turn a driver's answer into its `value`, or the error it reports. Also reads the older JSON
/// Wire Protocol shape (`{"status": 7, "value": {"message": ...}}`).
pub(crate) fn parse_reply(status: u16, body: &[u8]) -> Result<Value> {
    let v: Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(_) => {
            let text = String::from_utf8_lossy(body);
            let snippet: String = text.chars().take(200).collect();
            bail!(
                "the WebDriver server answered HTTP {status} with something that is not JSON: {snippet:?}"
            );
        }
    };
    let value = v.get("value").cloned().unwrap_or(Value::Null);
    let error = value.get("error").and_then(Value::as_str).map(String::from);
    let legacy = v
        .get("status")
        .and_then(Value::as_i64)
        .filter(|s| *s != 0)
        .map(|s| format!("status {s}"));
    if status >= 400 || error.is_some() || legacy.is_some() {
        let message = value
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        return Err(WebDriverError {
            status,
            error: error.or(legacy).unwrap_or_else(|| format!("HTTP {status}")),
            message,
        }
        .into());
    }
    Ok(value)
}

/// What came back for one request.
#[derive(Debug)]
pub(crate) struct Reply {
    pub status: u16,
    pub body: Vec<u8>,
    pub keep_alive: bool,
}

/// Read one HTTP/1.1 response. `Ok(None)`: the server closed the connection before sending
/// anything (a kept-alive connection it had dropped; safe to retry).
pub(crate) async fn read_reply<R: AsyncBufRead + Unpin>(r: &mut R) -> Result<Option<Reply>> {
    loop {
        let mut line = String::new();
        if r.read_line(&mut line).await? == 0 {
            return Ok(None);
        }
        let line = line.trim_end();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.splitn(3, ' ');
        let version = parts.next().unwrap_or("");
        let status: u16 = parts
            .next()
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| anyhow!("bad HTTP status line from the driver: {line:?}"))?;
        if !version.starts_with("HTTP/1.") {
            bail!("bad HTTP status line from the driver: {line:?}");
        }
        let mut headers: Vec<(String, String)> = Vec::new();
        loop {
            let mut h = String::new();
            if r.read_line(&mut h).await? == 0 {
                bail!("the driver closed the connection in the middle of a response");
            }
            let h = h.trim_end();
            if h.is_empty() {
                break;
            }
            if let Some((k, v)) = h.split_once(':') {
                headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
            }
        }
        // 100 Continue and other interim answers: the real one follows
        if (100..200).contains(&status) {
            continue;
        }
        let header = |n: &str| {
            headers
                .iter()
                .find(|(k, _)| k == n)
                .map(|(_, v)| v.as_str())
        };
        let close = header("connection").is_some_and(|c| c.eq_ignore_ascii_case("close"))
            || version == "HTTP/1.0";
        let mut body = Vec::new();
        let mut delimited = true;
        if header("transfer-encoding").is_some_and(|t| t.to_ascii_lowercase().contains("chunked")) {
            body = read_chunked(r).await?;
        } else if let Some(len) = header("content-length") {
            let len: usize = len
                .parse()
                .map_err(|_| anyhow!("bad Content-Length from the driver: {len}"))?;
            if len > MAX_BODY {
                bail!("the driver's answer is too large ({len} bytes)");
            }
            body.resize(len, 0);
            r.read_exact(&mut body).await?;
        } else if status != 204 && status != 304 {
            // no length: the body runs to the end of the connection
            delimited = false;
            r.take(MAX_BODY as u64 + 1).read_to_end(&mut body).await?;
            if body.len() > MAX_BODY {
                bail!("the driver's answer is too large");
            }
        }
        return Ok(Some(Reply {
            status,
            body,
            keep_alive: delimited && !close,
        }));
    }
}

async fn read_chunked<R: AsyncBufRead + Unpin>(r: &mut R) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    loop {
        let mut line = String::new();
        if r.read_line(&mut line).await? == 0 {
            bail!("the driver closed the connection in the middle of a chunked answer");
        }
        let size = line.trim().split(';').next().unwrap_or("");
        let size = usize::from_str_radix(size, 16)
            .map_err(|_| anyhow!("bad chunk size from the driver: {:?}", line.trim()))?;
        if size == 0 {
            loop {
                let mut t = String::new();
                if r.read_line(&mut t).await? == 0 || t.trim().is_empty() {
                    return Ok(body);
                }
            }
        }
        if body.len() + size > MAX_BODY {
            bail!("the driver's answer is too large");
        }
        let start = body.len();
        body.resize(start + size, 0);
        r.read_exact(&mut body[start..]).await?;
        let mut crlf = String::new();
        r.read_line(&mut crlf).await?;
    }
}

/// The request bytes for one command.
pub(crate) fn request_bytes(method: &str, host: &str, path: &str, body: Option<&Value>) -> Vec<u8> {
    let mut head = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host}\r\nAccept: application/json\r\nConnection: keep-alive\r\n"
    );
    let payload = body.map(|b| b.to_string());
    match &payload {
        Some(p) => head.push_str(&format!(
            "Content-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\n\r\n",
            p.len()
        )),
        None => head.push_str("\r\n"),
    }
    let mut out = head.into_bytes();
    if let Some(p) = payload {
        out.extend_from_slice(p.as_bytes());
    }
    out
}

/// One keep-alive HTTP connection to the driver, reopened when the driver drops it.
pub(crate) struct Http {
    /// `host:port` (also sent as the `Host` header)
    host: String,
    /// path prefix, such as `/wd/hub`; empty for drivers that serve at the root
    base: String,
    conn: Mutex<Option<BufReader<TcpStream>>>,
    /// longest a single command may take before the call fails
    pub timeout: Duration,
}

impl Http {
    pub fn new(host: String, base: String, timeout: Duration) -> Self {
        Self {
            host,
            base: base.trim_end_matches('/').to_string(),
            conn: Mutex::new(None),
            timeout,
        }
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    /// Send a command and return the driver's `value` (or its error).
    pub async fn call(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value> {
        let r = tokio::time::timeout(self.timeout, self.raw(method, path, body))
            .await
            .map_err(|_| {
                anyhow!(
                    "the WebDriver server did not answer {method} {path} within {} s",
                    self.timeout.as_secs()
                )
            })??;
        parse_reply(r.status, &r.body)
    }

    async fn raw(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Reply> {
        let full = format!("{}{path}", self.base);
        let bytes = request_bytes(method, &self.host, &full, body);
        let mut slot = self.conn.lock().await;
        // a kept-alive connection the driver has closed fails on first use: retry once on a
        // new one (before any answer arrived, so the command did not run twice)
        for attempt in 0..2 {
            let reused = slot.is_some();
            if slot.is_none() {
                let s = TcpStream::connect(&self.host).await.with_context(|| {
                    format!("connecting to the WebDriver server at {}", self.host)
                })?;
                let _ = s.set_nodelay(true);
                *slot = Some(BufReader::new(s));
            }
            let conn = slot.as_mut().expect("connected above");
            let sent = conn.get_mut().write_all(&bytes).await;
            let reply = match sent {
                Ok(()) => read_reply(conn).await,
                Err(e) => Err(e.into()),
            };
            match reply {
                Ok(Some(r)) => {
                    if !r.keep_alive {
                        *slot = None;
                    }
                    return Ok(r);
                }
                Ok(None) if reused && attempt == 0 => *slot = None,
                Err(_) if reused && attempt == 0 => *slot = None,
                Ok(None) => {
                    *slot = None;
                    bail!(
                        "the WebDriver server closed the connection without answering {method} {path}"
                    );
                }
                Err(e) => {
                    *slot = None;
                    return Err(e.context(format!("{method} {path}")));
                }
            }
        }
        unreachable!("the loop returns on its second attempt")
    }
}

/// Blocking `DELETE`, for `Drop` (no runtime to await on): ends the session so the browser
/// quits. Errors are ignored; it is a last resort.
pub(crate) fn delete_blocking(host: &str, path: &str) {
    use std::io::{Read, Write};
    use std::net::ToSocketAddrs;
    let Some(addr) = host.to_socket_addrs().ok().and_then(|mut a| a.next()) else {
        return;
    };
    let Ok(mut s) = std::net::TcpStream::connect_timeout(&addr, Duration::from_secs(2)) else {
        return;
    };
    let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = s.set_write_timeout(Some(Duration::from_secs(2)));
    let req = format!(
        "DELETE {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
    );
    if s.write_all(req.as_bytes()).is_ok() {
        let mut sink = [0u8; 4096];
        // the answer, so the driver finishes the delete before its process is killed
        let _ = s.read(&mut sink);
    }
}

/// A classic WebDriver session. Commands for a window switch to it first: classic WebDriver
/// has one "current window" per session, so tabs take turns.
pub(crate) struct Session {
    pub http: Http,
    pub id: String,
    current: Mutex<Option<String>>,
}

impl Session {
    /// `POST /session` and the new session's id and capabilities.
    pub async fn create(http: Http, caps: &Value) -> Result<(Arc<Self>, Value)> {
        let v = http
            .call("POST", "/session", Some(caps))
            .await
            .context("creating the WebDriver session")?;
        // spec shape: {"sessionId", "capabilities"}; JSON Wire Protocol drivers put the id beside value
        let id = v["sessionId"]
            .as_str()
            .ok_or_else(|| anyhow!("the new WebDriver session has no id: {v}"))?
            .to_string();
        let caps = v.get("capabilities").cloned().unwrap_or(Value::Null);
        Ok((
            Arc::new(Self {
                http,
                id,
                current: Mutex::new(None),
            }),
            caps,
        ))
    }

    fn path(&self, rest: &str) -> String {
        format!("/session/{}{rest}", self.id)
    }

    /// A session-level command (no window involved).
    pub async fn cmd(&self, method: &str, rest: &str, body: Option<Value>) -> Result<Value> {
        self.http
            .call(method, &self.path(rest), body.as_ref())
            .await
    }

    /// A command for one window: switch to it if another one is current, then send. A dialog
    /// left open (`unexpected alert open`) is dismissed and the command sent once more.
    pub async fn on(
        &self,
        window: &str,
        method: &str,
        rest: &str,
        body: Option<Value>,
    ) -> Result<Value> {
        let mut cur = self.current.lock().await;
        if cur.as_deref() != Some(window) {
            self.http
                .call(
                    "POST",
                    &self.path("/window"),
                    Some(&json!({"handle": window})),
                )
                .await
                .context("switching to the tab")?;
            *cur = Some(window.to_string());
        }
        let path = self.path(rest);
        match self.http.call(method, &path, body.as_ref()).await {
            Err(e) if error_code(&e) == Some("unexpected alert open") => {
                // not `e`: it quotes the dialog, which may name a patient
                tracing::info!("dismissing a dialog");
                let _ = self
                    .http
                    .call("POST", &self.path("/alert/dismiss"), Some(&json!({})))
                    .await;
                self.http.call(method, &path, body.as_ref()).await
            }
            r => r,
        }
    }

    /// Forget the current window (it was closed).
    pub async fn forget_window(&self, window: &str) {
        let mut cur = self.current.lock().await;
        if cur.as_deref() == Some(window) {
            *cur = None;
        }
    }

    pub async fn set_current(&self, window: &str) {
        *self.current.lock().await = Some(window.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn parse(raw: &[u8]) -> Result<Option<Reply>> {
        let mut r = BufReader::new(raw);
        read_reply(&mut r).await
    }

    #[tokio::test]
    async fn reads_length_chunked_and_close_delimited_answers() {
        let r = parse(b"HTTP/1.1 200 OK\r\nContent-Length: 14\r\n\r\n{\"value\":null}")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(r.status, 200);
        assert_eq!(r.body, b"{\"value\":null}");
        assert!(r.keep_alive);

        let r = parse(
            b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 404 Not Found\r\nTransfer-Encoding: chunked\r\n\r\n4\r\n{\"va\r\n6;x=y\r\nlue\":1\r\n1\r\n}\r\n0\r\n\r\n",
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(r.status, 404);
        assert_eq!(r.body, b"{\"value\":1}");

        let r = parse(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{\"value\":2}")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(r.body, b"{\"value\":2}");
        assert!(!r.keep_alive);

        assert!(parse(b"").await.unwrap().is_none());
        assert!(parse(b"garbage\r\n\r\n").await.is_err());
        assert!(
            parse(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nshort")
                .await
                .is_err()
        );
    }

    #[test]
    fn replies_become_values_or_webdriver_errors() {
        assert_eq!(
            parse_reply(200, br#"{"value": {"a": 1}}"#).unwrap(),
            json!({"a": 1})
        );
        assert_eq!(
            parse_reply(200, br#"{"value": null}"#).unwrap(),
            Value::Null
        );
        let e = parse_reply(
            404,
            br#"{"value": {"error": "no such window", "message": "gone", "stacktrace": ""}}"#,
        )
        .unwrap_err();
        assert_eq!(error_code(&e), Some("no such window"));
        assert_eq!(e.to_string(), "WebDriver error: no such window: gone");
        // an error code with HTTP 200 still counts, as does a bare failing status
        let e = parse_reply(200, br#"{"value": {"error": "javascript error"}}"#).unwrap_err();
        assert_eq!(error_code(&e), Some("javascript error"));
        let e = parse_reply(500, b"{}").unwrap_err();
        assert_eq!(error_code(&e), Some("HTTP 500"));
        // the JSON Wire Protocol shape
        let e =
            parse_reply(200, br#"{"status": 7, "value": {"message": "no element"}}"#).unwrap_err();
        assert_eq!(error_code(&e), Some("status 7"));
        assert!(e.to_string().contains("no element"));
        let e = parse_reply(502, b"<html>Bad gateway</html>").unwrap_err();
        assert!(e.to_string().contains("not JSON"), "{e}");
        // context added on the way up keeps the code reachable
        let e = parse_reply(
            400,
            br#"{"value": {"error": "invalid argument", "message": "x"}}"#,
        )
        .unwrap_err()
        .context("clicking");
        assert_eq!(error_code(&e), Some("invalid argument"));
    }

    #[test]
    fn requests_carry_json_bodies_and_the_host() {
        let b = request_bytes("POST", "127.0.0.1:4444", "/session", Some(&json!({"a": 1})));
        let s = String::from_utf8(b).unwrap();
        assert!(s.starts_with("POST /session HTTP/1.1\r\nHost: 127.0.0.1:4444\r\n"));
        assert!(s.contains("Content-Length: 7\r\n"));
        assert!(s.ends_with("\r\n\r\n{\"a\":1}"));
        let s = String::from_utf8(request_bytes("GET", "h:1", "/status", None)).unwrap();
        assert!(!s.contains("Content-Length"));
        assert!(s.ends_with("\r\n\r\n"));
    }
}
