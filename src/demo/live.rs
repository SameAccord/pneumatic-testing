//! The stateful endpoints of the live page: sign-in sessions that time out, a registration
//! check, file uploads, slow and failing endpoints, and a WebSocket ticker.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde_json::{Value, json};
use sha1::{Digest, Sha1};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use super::files::sha1_hex;

/// Sessions and retry counters, shared by every request.
#[derive(Debug, Default)]
pub struct DemoState {
    sessions: Mutex<HashMap<String, (String, Instant, Duration)>>,
    attempts: Mutex<HashMap<String, u32>>,
    next: Mutex<u64>,
}

/// A request as the routes see it.
#[derive(Debug, Clone, Default)]
pub struct Req<'a> {
    pub method: &'a str,
    pub path: &'a str,
    pub query: &'a str,
    pub headers: &'a str,
    pub body: &'a [u8],
}

impl Req<'_> {
    pub fn header(&self, name: &str) -> Option<String> {
        self.headers.lines().skip(1).find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.trim()
                .eq_ignore_ascii_case(name)
                .then(|| v.trim().to_string())
        })
    }
    pub fn cookie(&self, name: &str) -> Option<String> {
        let c = self.header("cookie")?;
        c.split(';').find_map(|kv| {
            let (k, v) = kv.trim().split_once('=')?;
            (k == name).then(|| v.to_string())
        })
    }
    pub fn param(&self, k: &str) -> String {
        self.query
            .split('&')
            .find_map(|kv| kv.strip_prefix(&format!("{k}=")))
            .map(|v| super::percent_decode(&v.replace('+', " ")))
            .unwrap_or_default()
    }
    fn json(&self) -> Value {
        serde_json::from_slice(self.body).unwrap_or(Value::Null)
    }
}

/// (status, JSON body, extra header lines)
pub type JsonAnswer = (&'static str, Value, String);

fn ok(v: Value) -> JsonAnswer {
    ("200 OK", v, String::new())
}

impl DemoState {
    fn session(&self, r: &Req) -> Option<(String, String, Duration)> {
        let sid = r.cookie("demo_sid")?;
        let mut g = self.sessions.lock().ok()?;
        let (user, until, ttl) = g.get(&sid)?.clone();
        if Instant::now() >= until {
            g.remove(&sid);
            return None;
        }
        Some((
            sid,
            user,
            until.saturating_duration_since(Instant::now()).min(ttl),
        ))
    }

    /// `/api/session/*`: `login` (`{"user","pass","ttl"}`, ttl in seconds, 2 to 600, default
    /// 30), `me` (401 once the session ran out), `extend`, `logout`.
    pub fn session_api(&self, r: &Req, what: &str) -> JsonAnswer {
        match (r.method, what) {
            ("POST", "login") => {
                let b = r.json();
                let user = b["user"].as_str().unwrap_or("");
                let pass = b["pass"].as_str().unwrap_or("");
                if user != "demo" || pass != "demo-pass" {
                    return (
                        "401 Unauthorized",
                        json!({"error": "Wrong user name or password."}),
                        String::new(),
                    );
                }
                let ttl = Duration::from_secs(b["ttl"].as_u64().unwrap_or(30).clamp(2, 600));
                let sid = {
                    let mut n = self.next.lock().unwrap_or_else(|e| e.into_inner());
                    *n += 1;
                    format!("s{:x}{}", Instant::now().elapsed().subsec_nanos(), *n)
                };
                if let Ok(mut g) = self.sessions.lock() {
                    g.insert(sid.clone(), (user.into(), Instant::now() + ttl, ttl));
                }
                (
                    "200 OK",
                    json!({"user": user, "expires_in": ttl.as_secs()}),
                    format!("Set-Cookie: demo_sid={sid}; Path=/; HttpOnly; SameSite=Lax\r\n"),
                )
            }
            ("GET", "me") => match self.session(r) {
                Some((_, user, left)) => {
                    ok(json!({"user": user, "expires_in": left.as_secs_f64()}))
                }
                None => (
                    "401 Unauthorized",
                    json!({"error": "Your session has expired. Please sign in again."}),
                    String::new(),
                ),
            },
            ("POST", "extend") => match self.session(r) {
                Some((sid, user, _)) => {
                    let mut left = 0.0;
                    if let Ok(mut g) = self.sessions.lock()
                        && let Some(s) = g.get_mut(&sid)
                    {
                        s.1 = Instant::now() + s.2;
                        left = s.2.as_secs_f64();
                    }
                    ok(json!({"user": user, "expires_in": left}))
                }
                None => (
                    "401 Unauthorized",
                    json!({"error": "Your session has expired. Please sign in again."}),
                    String::new(),
                ),
            },
            ("POST", "logout") => {
                if let (Some(sid), Ok(mut g)) = (r.cookie("demo_sid"), self.sessions.lock()) {
                    g.remove(&sid);
                }
                (
                    "200 OK",
                    json!({"signed_out": true}),
                    "Set-Cookie: demo_sid=; Path=/; Max-Age=0\r\n".into(),
                )
            }
            _ => (
                "404 Not Found",
                json!({"error": "no such session call"}),
                String::new(),
            ),
        }
    }

    /// `/api/flaky?key=K&fail=N`: 503 for the first N calls with that key, then 200.
    pub fn flaky(&self, r: &Req) -> JsonAnswer {
        let key = r.param("key");
        let fail: u32 = r.param("fail").parse().unwrap_or(1).min(10);
        let n = {
            let mut g = self.attempts.lock().unwrap_or_else(|e| e.into_inner());
            let c = g.entry(key.clone()).or_insert(0);
            *c += 1;
            *c
        };
        if n <= fail {
            (
                "503 Service Unavailable",
                json!({"error": "The service is busy. Try again.", "attempt": n}),
                "Retry-After: 1\r\n".into(),
            )
        } else {
            ok(
                json!({"ok": true, "attempt": n, "message": "Loaded on attempt ".to_string() + &n.to_string()}),
            )
        }
    }
}

/// `POST /api/register`: server-side checks the page cannot do (a taken user name), plus the
/// same rules the page checks, so a test can see both layers.
pub fn register(r: &Req) -> JsonAnswer {
    let b = r.json();
    let s = |k: &str| b[k].as_str().unwrap_or("").trim().to_string();
    let mut errors = serde_json::Map::new();
    let user = s("username");
    if user.len() < 3 {
        errors.insert("username".into(), "Use at least 3 characters.".into());
    } else if ["admin", "taken", "demo"].contains(&user.to_lowercase().as_str()) {
        errors.insert("username".into(), "That user name is taken.".into());
    }
    let email = s("email");
    let at = email.find('@');
    if !matches!(at, Some(i) if i > 0 && email[i..].contains('.')) {
        errors.insert(
            "email".into(),
            "Enter an email address like name@example.com.".into(),
        );
    }
    let pass = s("password");
    if pass.len() < 10 || !pass.chars().any(|c| c.is_ascii_digit()) {
        errors.insert(
            "password".into(),
            "Use 10 or more characters with a number.".into(),
        );
    }
    if b["terms"].as_bool() != Some(true) {
        errors.insert("terms".into(), "Accept the terms to go on.".into());
    }
    if errors.is_empty() {
        (
            "201 Created",
            json!({"id": "U-1001", "username": user}),
            String::new(),
        )
    } else {
        (
            "422 Unprocessable Entity",
            json!({"errors": errors}),
            String::new(),
        )
    }
}

/// `POST /api/upload` (multipart/form-data): each file's field, name, type, size and SHA-1.
pub fn upload(r: &Req) -> JsonAnswer {
    let Some(ct) = r.header("content-type") else {
        return (
            "400 Bad Request",
            json!({"error": "no content type"}),
            String::new(),
        );
    };
    let Some(boundary) = ct
        .split("boundary=")
        .nth(1)
        .map(|b| b.trim_matches('"').to_string())
    else {
        return (
            "400 Bad Request",
            json!({"error": "not multipart"}),
            String::new(),
        );
    };
    let files: Vec<Value> = multipart(r.body, &boundary)
        .into_iter()
        .filter(|p| p.filename.is_some())
        .map(|p| {
            json!({
                "field": p.name,
                "name": p.filename,
                "type": p.content_type,
                "size": p.data.len(),
                "sha1": sha1_hex(&p.data),
            })
        })
        .collect();
    ok(json!({ "files": files }))
}

/// One part of a multipart body.
#[derive(Debug, Clone, PartialEq)]
pub struct Part {
    pub name: String,
    pub filename: Option<String>,
    pub content_type: String,
    pub data: Vec<u8>,
}

pub fn multipart(body: &[u8], boundary: &str) -> Vec<Part> {
    let delim = format!("--{boundary}");
    let d = delim.as_bytes();
    let find = |hay: &[u8], from: usize, needle: &[u8]| {
        hay.get(from..)?
            .windows(needle.len())
            .position(|w| w == needle)
            .map(|p| p + from)
    };
    let mut out = Vec::new();
    let Some(mut at) = find(body, 0, d) else {
        return out;
    };
    loop {
        let start = at + d.len();
        if body.get(start..start + 2) == Some(b"--") {
            break;
        }
        let Some(head_end) = find(body, start, b"\r\n\r\n") else {
            break;
        };
        let Some(next) = find(body, head_end + 4, d) else {
            break;
        };
        let head = String::from_utf8_lossy(&body[start..head_end]).to_string();
        let mut data = body[head_end + 4..next].to_vec();
        if data.ends_with(b"\r\n") {
            data.truncate(data.len() - 2);
        }
        let attr = |k: &str| {
            head.lines()
                .find(|l| l.to_ascii_lowercase().starts_with("content-disposition"))
                .and_then(|l| {
                    l.split(';').find_map(|p| {
                        let p = p.trim();
                        p.strip_prefix(&format!("{k}="))
                            .map(|v| v.trim_matches('"').to_string())
                    })
                })
        };
        let content_type = head
            .lines()
            .find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.trim()
                    .eq_ignore_ascii_case("content-type")
                    .then(|| v.trim().to_string())
            })
            .unwrap_or_default();
        out.push(Part {
            name: attr("name").unwrap_or_default(),
            filename: attr("filename"),
            content_type,
            data,
        });
        at = next;
    }
    out
}

// ------------------------------------------------------------------------------------------
// WebSocket: `/ws/ticker` sends a made-up price every 250 ms and answers `ping` with `pong`;
// any other text comes back as `{"echo": text}`.

pub fn ws_accept(key: &str) -> String {
    let mut h = Sha1::new();
    h.update(key.trim().as_bytes());
    h.update(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    base64::engine::general_purpose::STANDARD.encode(h.finalize())
}

/// A server-to-client text frame (not masked).
pub fn ws_text(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut f = vec![0x81u8];
    if b.len() < 126 {
        f.push(b.len() as u8);
    } else {
        f.push(126);
        f.extend_from_slice(&(b.len() as u16).to_be_bytes());
    }
    f.extend_from_slice(b);
    f
}

/// Read one client frame (masked). Returns (opcode, payload), or None when the socket ends.
async fn ws_read(sock: &mut tokio::net::tcp::OwnedReadHalf) -> Option<(u8, Vec<u8>)> {
    let mut h = [0u8; 2];
    sock.read_exact(&mut h).await.ok()?;
    let op = h[0] & 0x0f;
    let masked = h[1] & 0x80 != 0;
    let mut len = (h[1] & 0x7f) as u64;
    if len == 126 {
        let mut b = [0u8; 2];
        sock.read_exact(&mut b).await.ok()?;
        len = u16::from_be_bytes(b) as u64;
    } else if len == 127 {
        let mut b = [0u8; 8];
        sock.read_exact(&mut b).await.ok()?;
        len = u64::from_be_bytes(b);
    }
    if len > 65_536 {
        return None;
    }
    let mut mask = [0u8; 4];
    if masked {
        sock.read_exact(&mut mask).await.ok()?;
    }
    let mut data = vec![0u8; len as usize];
    sock.read_exact(&mut data).await.ok()?;
    if masked {
        for (i, b) in data.iter_mut().enumerate() {
            *b ^= mask[i % 4];
        }
    }
    Some((op, data))
}

/// Answer the upgrade and run the ticker until the page closes it.
pub async fn ticker(sock: TcpStream, key: &str) {
    let head = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n",
        ws_accept(key)
    );
    let (mut rd, mut wr) = sock.into_split();
    if wr.write_all(head.as_bytes()).await.is_err() {
        return;
    }
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Vec<u8>>(32);
    let tick_tx = tx.clone();
    let ticks = tokio::spawn(async move {
        let mut rng = super::data::Seeded::new(99);
        let mut price: i64 = 10_000;
        for seq in 1..=2000u32 {
            price += rng.below(201) as i64 - 100;
            let msg = json!({"seq": seq, "symbol": "DEMO", "price": super::data::money(price)});
            if tick_tx.send(ws_text(&msg.to_string())).await.is_err() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    });
    let reader = tokio::spawn(async move {
        while let Some((op, data)) = ws_read(&mut rd).await {
            match op {
                0x8 => break,
                0x9 => {
                    let mut f = vec![0x8A, data.len().min(125) as u8];
                    f.extend_from_slice(&data[..data.len().min(125)]);
                    let _ = tx.send(f).await;
                }
                0x1 => {
                    let text = String::from_utf8_lossy(&data).to_string();
                    let reply = if text == "ping" {
                        "pong".to_string()
                    } else {
                        json!({ "echo": text }).to_string()
                    };
                    if tx.send(ws_text(&reply)).await.is_err() {
                        break;
                    }
                }
                _ => {}
            }
        }
    });
    while let Some(frame) = rx.recv().await {
        if wr.write_all(&frame).await.is_err() {
            break;
        }
        if reader.is_finished() {
            break;
        }
    }
    ticks.abort();
    reader.abort();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req<'a>(method: &'a str, headers: &'a str, body: &'a [u8]) -> Req<'a> {
        Req {
            method,
            headers,
            body,
            ..Default::default()
        }
    }

    #[test]
    fn sessions_sign_in_run_out_and_extend() {
        let st = DemoState::default();
        let bad = st.session_api(&req("POST", "", br#"{"user":"demo","pass":"x"}"#), "login");
        assert_eq!(bad.0, "401 Unauthorized");
        let (status, v, set) = st.session_api(
            &req("POST", "", br#"{"user":"demo","pass":"demo-pass","ttl":2}"#),
            "login",
        );
        assert_eq!(status, "200 OK");
        assert_eq!(v["expires_in"], 2);
        let sid = set
            .split("demo_sid=")
            .nth(1)
            .unwrap()
            .split(';')
            .next()
            .unwrap();
        let headers = format!("GET / HTTP/1.1\r\nCookie: a=b; demo_sid={sid}\r\n");
        let me = st.session_api(&req("GET", &headers, b""), "me");
        assert_eq!(me.0, "200 OK");
        assert_eq!(me.1["user"], "demo");
        assert_eq!(
            st.session_api(&req("GET", "", b""), "me").0,
            "401 Unauthorized"
        );
        // expire it by hand
        st.sessions.lock().unwrap().get_mut(sid).unwrap().1 = Instant::now();
        assert_eq!(
            st.session_api(&req("GET", &headers, b""), "me").0,
            "401 Unauthorized"
        );
        assert_eq!(
            st.session_api(&req("POST", &headers, b""), "extend").0,
            "401 Unauthorized"
        );
    }

    #[test]
    fn flaky_fails_the_first_calls_per_key() {
        let st = DemoState::default();
        let r = Req {
            query: "key=a&fail=2",
            ..Default::default()
        };
        assert_eq!(st.flaky(&r).0, "503 Service Unavailable");
        assert_eq!(st.flaky(&r).0, "503 Service Unavailable");
        assert_eq!(st.flaky(&r).0, "200 OK");
        let other = Req {
            query: "key=b&fail=2",
            ..Default::default()
        };
        assert_eq!(st.flaky(&other).0, "503 Service Unavailable");
    }

    #[test]
    fn register_checks_like_a_server() {
        let (s, v, _) = register(&req(
            "POST",
            "",
            br#"{"username":"taken","email":"x","password":"short","terms":false}"#,
        ));
        assert_eq!(s, "422 Unprocessable Entity");
        let e = v["errors"].as_object().unwrap();
        assert_eq!(e["username"], "That user name is taken.");
        assert_eq!(e.len(), 4);
        let (s, _, _) = register(&req(
            "POST",
            "",
            br#"{"username":"avery","email":"avery@example.com","password":"longenough1","terms":true}"#,
        ));
        assert_eq!(s, "201 Created");
    }

    #[test]
    fn multipart_parts_come_back_with_their_hash() {
        let body = b"--XyZ\r\nContent-Disposition: form-data; name=\"note\"\r\n\r\nhello\r\n--XyZ\r\nContent-Disposition: form-data; name=\"files\"; filename=\"a.csv\"\r\nContent-Type: text/csv\r\n\r\nid,v\r\n1,2\r\n--XyZ--\r\n";
        let headers =
            "POST /api/upload HTTP/1.1\r\nContent-Type: multipart/form-data; boundary=XyZ\r\n";
        let (s, v, _) = upload(&req("POST", headers, body));
        assert_eq!(s, "200 OK");
        let f = &v["files"][0];
        assert_eq!(f["name"], "a.csv");
        assert_eq!(f["size"], 9);
        assert_eq!(f["sha1"], sha1_hex(b"id,v\r\n1,2"));
        assert_eq!(v["files"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn websocket_accept_key_matches_the_rfc_example() {
        assert_eq!(
            ws_accept("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
        assert_eq!(ws_text("hi"), vec![0x81, 2, b'h', b'i']);
    }
}
