//! Just enough HTTP/1.1 for WebDriver clients: one request at a time per connection,
//! `Content-Length` bodies, keep-alive. No dependency beyond tokio.

use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// Largest header block and body accepted.
const MAX_HEAD: usize = 64 * 1024;
const MAX_BODY: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub keep_alive: bool,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// A request that could not be read: answer with this status and close.
#[derive(Debug)]
pub struct BadRequest {
    pub status: u16,
    pub message: String,
}

fn bad(status: u16, message: impl Into<String>) -> BadRequest {
    BadRequest {
        status,
        message: message.into(),
    }
}

/// One line, its end included. A line longer than a whole header block may be is refused.
async fn read_line<R: AsyncBufRead + Unpin>(r: &mut R) -> Result<Vec<u8>, BadRequest> {
    let mut line = Vec::new();
    r.take(MAX_HEAD as u64 + 1)
        .read_until(b'\n', &mut line)
        .await
        .map_err(|e| bad(400, e.to_string()))?;
    if line.len() > MAX_HEAD {
        return Err(bad(431, "request header too large"));
    }
    Ok(line)
}

/// Read one request. `Ok(None)` when the client closed the connection between requests. A
/// request [`allowed`] refuses is answered 403 before its body is read.
pub async fn read_request<R: AsyncBufRead + Unpin>(
    r: &mut R,
    loopback_only: bool,
) -> Result<Option<Request>, BadRequest> {
    let mut head = Vec::new();
    loop {
        let line = read_line(r).await?;
        if line.is_empty() {
            if head.is_empty() {
                return Ok(None);
            }
            return Err(bad(400, "connection closed in the middle of a request"));
        }
        // blank lines before a request are allowed (RFC 9112 2.2)
        if head.is_empty() && (line == b"\r\n" || line == b"\n") {
            continue;
        }
        if line == b"\r\n" || line == b"\n" {
            break;
        }
        head.extend_from_slice(&line);
        if head.len() > MAX_HEAD {
            return Err(bad(431, "request header too large"));
        }
    }
    let text = String::from_utf8_lossy(&head);
    let mut lines = text.lines();
    let first = lines.next().unwrap_or("");
    let mut parts = first.split_whitespace();
    let (Some(method), Some(target), Some(version)) = (parts.next(), parts.next(), parts.next())
    else {
        return Err(bad(400, format!("bad request line: {first}")));
    };
    let mut headers = Vec::new();
    for l in lines {
        if let Some((k, v)) = l.split_once(':') {
            headers.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    let mut req = Request {
        method: method.to_string(),
        // an absolute-form target (proxies): keep the path only
        path: match target.find("://") {
            Some(i) => {
                let rest = &target[i + 3..];
                rest.find('/')
                    .map(|j| rest[j..].to_string())
                    .unwrap_or("/".into())
            }
            None => target.to_string(),
        },
        headers,
        body: Vec::new(),
        keep_alive: true,
    };
    allowed(&req, loopback_only).map_err(|why| bad(403, why))?;
    let conn = req.header("connection").map(str::to_ascii_lowercase);
    req.keep_alive = if version == "HTTP/1.0" {
        conn.as_deref() == Some("keep-alive")
    } else {
        conn.as_deref() != Some("close")
    };
    if req
        .header("transfer-encoding")
        .is_some_and(|t| t.to_ascii_lowercase().contains("chunked"))
    {
        req.body = read_chunked(r).await?;
        return Ok(Some(req));
    }
    let len: usize = match req.header("content-length") {
        Some(v) => v
            .parse()
            .map_err(|_| bad(400, format!("bad Content-Length: {v}")))?,
        None => 0,
    };
    if len > MAX_BODY {
        return Err(bad(413, "request body too large"));
    }
    req.body = vec![0; len];
    r.read_exact(&mut req.body)
        .await
        .map_err(|e| bad(400, format!("reading the body: {e}")))?;
    Ok(Some(req))
}

async fn read_chunked<R: AsyncBufRead + Unpin>(r: &mut R) -> Result<Vec<u8>, BadRequest> {
    let mut body = Vec::new();
    loop {
        let line = read_line(r).await?;
        let line = String::from_utf8_lossy(&line);
        let size = line.trim().split(';').next().unwrap_or("");
        let size = usize::from_str_radix(size, 16)
            .map_err(|_| bad(400, format!("bad chunk size: {}", line.trim())))?;
        if size > MAX_BODY - body.len() {
            return Err(bad(413, "request body too large"));
        }
        if size == 0 {
            // trailers, up to the blank line
            loop {
                if read_line(r).await?.trim_ascii().is_empty() {
                    return Ok(body);
                }
            }
        }
        let start = body.len();
        body.resize(start + size, 0);
        r.read_exact(&mut body[start..])
            .await
            .map_err(|e| bad(400, e.to_string()))?;
        read_line(r).await?;
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        413 => "Payload Too Large",
        431 => "Request Header Fields Too Large",
        _ => "Internal Server Error",
    }
}

/// Write a JSON response.
pub async fn write_json<W: AsyncWrite + Unpin>(
    w: &mut W,
    status: u16,
    body: &[u8],
    keep_alive: bool,
) -> std::io::Result<()> {
    let head = format!(
        "HTTP/1.1 {status} {}\r\nContent-Type: application/json; charset=utf-8\r\nCache-Control: no-cache\r\nContent-Length: {}\r\nConnection: {}\r\n\r\n",
        reason(status),
        body.len(),
        if keep_alive { "keep-alive" } else { "close" }
    );
    w.write_all(head.as_bytes()).await?;
    w.write_all(body).await?;
    w.flush().await
}

/// Whether a request may use the server. A WebDriver server starts browsers (with a binary
/// the client names) and runs any script, so a web page must not be able to reach it: requests
/// carrying an `Origin` header come from a browser page and are refused, and when the server
/// listens on loopback only, the `Host` must be a loopback name (DNS rebinding).
pub fn allowed(req: &Request, loopback_only: bool) -> Result<(), String> {
    if let Some(o) = req.header("origin") {
        return Err(format!(
            "requests from web pages are refused (Origin: {o}); WebDriver clients send no Origin"
        ));
    }
    if loopback_only {
        let host = req.header("host").unwrap_or("");
        if !is_loopback_host(host) {
            return Err(format!(
                "Host `{host}` is not a loopback name; this server listens on loopback only"
            ));
        }
    }
    Ok(())
}

pub(crate) fn is_loopback_host(host: &str) -> bool {
    let h = host.trim();
    let name = if let Some(rest) = h.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        h.rsplit_once(':').map(|(n, _)| n).unwrap_or(h)
    };
    let name = name.to_ascii_lowercase();
    name == "localhost"
        || name.ends_with(".localhost")
        || name == "::1"
        || name
            .parse::<std::net::Ipv4Addr>()
            .is_ok_and(|ip| ip.is_loopback())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::BufReader;

    async fn parse(raw: &str) -> Result<Option<Request>, BadRequest> {
        let mut r = BufReader::new(raw.as_bytes());
        read_request(&mut r, false).await
    }

    #[tokio::test]
    async fn reads_requests_with_bodies_and_keep_alive() {
        let raw = "POST /session HTTP/1.1\r\nHost: 127.0.0.1:4444\r\nContent-Length: 2\r\n\r\n{}GET /status HTTP/1.1\r\nConnection: close\r\n\r\n";
        let mut r = BufReader::new(raw.as_bytes());
        let a = read_request(&mut r, false).await.unwrap().unwrap();
        assert_eq!((a.method.as_str(), a.path.as_str()), ("POST", "/session"));
        assert_eq!(a.body, b"{}");
        assert!(a.keep_alive);
        assert_eq!(a.header("HOST"), Some("127.0.0.1:4444"));
        let b = read_request(&mut r, false).await.unwrap().unwrap();
        assert_eq!(b.path, "/status");
        assert!(!b.keep_alive);
        assert!(read_request(&mut r, false).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn reads_chunked_bodies_and_absolute_targets() {
        let raw = "POST http://127.0.0.1:4444/session HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n3\r\n{\"a\r\n4\r\n\":1}\r\n0\r\n\r\n";
        let a = parse(raw).await.unwrap().unwrap();
        assert_eq!(a.path, "/session");
        assert_eq!(a.body, br#"{"a":1}"#);
    }

    #[tokio::test]
    async fn rejects_bad_requests() {
        assert_eq!(parse("NONSENSE\r\n\r\n").await.unwrap_err().status, 400);
        let e = parse("POST / HTTP/1.1\r\nContent-Length: x\r\n\r\n")
            .await
            .unwrap_err();
        assert_eq!(e.status, 400);
        let big = format!(
            "POST / HTTP/1.1\r\nContent-Length: {}\r\n\r\n",
            MAX_BODY + 1
        );
        assert_eq!(parse(&big).await.unwrap_err().status, 413);
        // a line that never ends, in the header and as a chunk size
        let long = "x".repeat(MAX_HEAD + 10);
        assert_eq!(parse(&long).await.unwrap_err().status, 431);
        let chunked = "POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n";
        let e = parse(&format!("{chunked}{long}")).await.unwrap_err();
        assert_eq!(e.status, 431);
        let e = parse(&format!("{chunked}3\r\nabc\r\nffffffffffffffff\r\n"))
            .await
            .unwrap_err();
        assert_eq!(e.status, 413);
        // refused before the body is waited for
        let page =
            "POST /session HTTP/1.1\r\nOrigin: https://evil.example\r\nContent-Length: 9\r\n\r\n";
        assert_eq!(parse(page).await.unwrap_err().status, 403);
    }

    fn req(headers: &[(&str, &str)]) -> Request {
        Request {
            method: "POST".into(),
            path: "/session".into(),
            headers: headers
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            body: vec![],
            keep_alive: true,
        }
    }

    #[test]
    fn refuses_web_pages_and_rebound_hosts() {
        assert!(allowed(&req(&[("Host", "127.0.0.1:4444")]), true).is_ok());
        assert!(allowed(&req(&[("Host", "localhost:4444")]), true).is_ok());
        assert!(allowed(&req(&[("Host", "[::1]:4444")]), true).is_ok());
        assert!(allowed(&req(&[("Host", "evil.example:4444")]), true).is_err());
        assert!(allowed(&req(&[("Host", "evil.example:4444")]), false).is_ok());
        let page = req(&[
            ("Host", "127.0.0.1:4444"),
            ("Origin", "https://evil.example"),
        ]);
        assert!(allowed(&page, true).is_err());
        assert!(allowed(&page, false).is_err());
    }
}
