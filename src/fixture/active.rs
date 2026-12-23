//! Fixture pages for the active security checks, each with a hole on purpose and, where it
//! helps, the same thing done right. Synthetic content only.
//!
//! - CSRF: `/csrf` saves a note through `/csrf/save` (antiforgery token checked: done right)
//!   and adds one through `/api/notes` (session cookie only: broken).
//! - Open redirect: `/redirect-login?ReturnUrl=` follows any address (broken);
//!   `/redirect-safe?ReturnUrl=` follows local paths only.
//! - DOM XSS: `/xss?q=` writes `q` with `innerHTML` and the fragment into a string timer
//!   (broken), `s` with `textContent` (fine); the `#name` field is echoed with `innerHTML`
//!   (broken), `#city` with `textContent` (fine).
//! - Third-party scripts: `/scripts` loads an old jQuery from the other loopback name
//!   (`localhost` for a page on `127.0.0.1`) without Subresource Integrity.
//! - SignalR: `/hub` talks to `/hubs/notify`, whose negotiate needs a session but whose
//!   socket takes any Origin (broken); `GetUnread` is for everyone, `AdminStats` should be
//!   admin-only but is not (broken), `ExportAll` is admin-only (done right).
//! - Login lockout: `/login-pw` never locks (broken); `/login-pw?lock=1` answers 429 after
//!   three wrong passwords for a user.

use std::collections::HashMap;
use std::sync::Mutex;

use tokio::io::AsyncWriteExt;

use super::{Resp, redirect, resp, ws_accept, ws_frame, ws_read};

pub(super) const CSRF: &str = r##"<!doctype html>
<html><head><title>Notes</title>/*STYLE*/</head>
<body><h1>Notes</h1>
<form id="note-form"><input type="hidden" name="__RequestVerificationToken" value="/*TOKEN*/">
<label>Note <input id="note" name="note"></label>
<button id="save" type="button">Save note</button>
<button id="add" type="button">Add quick note</button></form>
<p id="out"></p>
<script>
const out = document.getElementById('out');
document.getElementById('save').addEventListener('click', async () => {
  const body = new URLSearchParams(new FormData(document.getElementById('note-form')));
  const r = await fetch('/csrf/save', { method: 'POST', body });
  out.textContent = 'save ' + r.status;
});
document.getElementById('add').addEventListener('click', async () => {
  const r = await fetch('/api/notes', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ note: document.getElementById('note').value }) });
  out.textContent = 'add ' + r.status;
});
</script></body></html>"##;

pub(super) const XSS: &str = r##"<!doctype html>
<html><head><title>Search</title>/*STYLE*/</head>
<body><h1>Search</h1>
<p id="out"></p><p id="safe-out"></p>
<label>Name <input id="name"></label><p id="greet"></p>
<label>City <input id="city"></label><p id="city-out"></p>
<script>
const p = new URLSearchParams(location.search);
if (p.get('q')) document.getElementById('out').innerHTML = 'Results for ' + p.get('q');
if (p.get('s')) document.getElementById('safe-out').textContent = 'Showing ' + p.get('s');
if (location.hash.length > 1) setTimeout("window.__section = '" + decodeURIComponent(location.hash.slice(1)) + "'", 0);
document.getElementById('name').addEventListener('input', e => { document.getElementById('greet').innerHTML = 'Hello ' + e.target.value; });
document.getElementById('city').addEventListener('input', e => { document.getElementById('city-out').textContent = 'City: ' + e.target.value; });
</script></body></html>"##;

pub(super) const SCRIPTS: &str = r##"<!doctype html>
<html><head><title>Scripts</title>/*STYLE*/
<script src="/vendor/site.js"></script></head>
<body><h1>Scripts</h1><p id="v"></p>
<script>
// the other loopback name is another origin, as a CDN would be
const other = location.hostname === 'localhost' ? '127.0.0.1' : 'localhost';
const s = document.createElement('script');
s.src = location.protocol + '//' + other + ':' + location.port + '/vendor/jquery-1.12.4.min.js';
s.onload = () => { document.getElementById('v').textContent = 'jQuery ' + window.jQuery.fn.jquery; };
document.head.appendChild(s);
</script></body></html>"##;

pub(super) const OLD_JQUERY: &str =
    "window.jQuery = window.$ = function () {}; window.jQuery.fn = { jquery: '1.12.4' };";

pub(super) const HUB: &str = r##"<!doctype html>
<html><head><title>Notifications</title>/*STYLE*/</head>
<body><h1>Notifications</h1><ul id="log"></ul>
<script>
const log = t => { const li = document.createElement('li'); li.textContent = t; document.getElementById('log').appendChild(li); };
(async () => {
  const n = await fetch('/hubs/notify/negotiate?negotiateVersion=1', { method: 'POST' }).then(r => r.json());
  const ws = new WebSocket(location.origin.replace(/^http/, 'ws') + '/hubs/notify?id=' + encodeURIComponent(n.connectionToken));
  ws.onopen = () => ws.send('{"protocol":"json","version":1}\u001e');
  let shook = false;
  ws.onmessage = e => {
    for (const p of e.data.split('\u001e').filter(Boolean)) {
      const m = JSON.parse(p);
      if (!shook) {
        shook = true;
        ['GetUnread', 'AdminStats', 'ExportAll', 'DeleteAll'].forEach((t, i) =>
          ws.send(JSON.stringify({ type: 1, invocationId: String(i), target: t, arguments: [] }) + '\u001e'));
      } else if (m.type === 3) {
        log(m.invocationId + ': ' + (m.error ? 'error' : 'ok'));
        if (m.invocationId === '3') document.body.dataset.ready = '1';
      }
    }
  };
})();
</script></body></html>"##;

/// A stand-in for a Blazor Server page: navigation happens in the page (popstate), the way a
/// circuit renders without a new HTTP request. `/circuit` keeps rendering the signed-in view
/// after logout (the bug); `/circuit-safe` asks the server on every navigation and reloads.
pub(super) const CIRCUIT: &str = r##"<!doctype html>
<html><head><title>Chart</title>/*STYLE*/</head>
<body><main id="view"></main>
<script>
const safe = location.pathname === '/circuit-safe';
const view = document.getElementById('view');
const render = () => { view.innerHTML = '<h1 id="chart">Chart for REC-0042</h1><p>' + location.search + '</p>'; };
window.addEventListener('popstate', async () => {
  if (safe) {
    const r = await fetch('/api/circuit-ping');
    if (r.status === 401) { location.href = '/'; return; }
  }
  render();
});
render();
</script></body></html>"##;

pub(super) const LOGIN_PW: &str = r##"<!doctype html>
<html><head><title>Sign in</title>/*STYLE*/</head>
<body><h1>Sign in</h1>
<form id="f"><label>User <input id="user" name="user"></label>
<label>Password <input id="pw" type="password" name="pw"></label>
<button id="signin" type="submit">Sign in</button></form>
<p id="msg"></p>
<script>
document.getElementById('f').addEventListener('submit', async e => {
  e.preventDefault();
  const body = new URLSearchParams({ user: document.getElementById('user').value, pw: document.getElementById('pw').value });
  const r = await fetch('/api/login-pw' + location.search, { method: 'POST', body });
  const j = await r.json().catch(() => ({}));
  document.getElementById('msg').textContent = j.error || 'ok';
});
</script></body></html>"##;

fn fails() -> &'static Mutex<HashMap<String, u32>> {
    static F: std::sync::OnceLock<Mutex<HashMap<String, u32>>> = std::sync::OnceLock::new();
    F.get_or_init(|| Mutex::new(HashMap::new()))
}

fn form(body: &str, key: &str) -> Option<String> {
    url::form_urlencoded::parse(body.as_bytes())
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.to_string())
}

/// The antiforgery token for a session (synthetic: derived from the session id).
pub(super) fn token_for(sid: &str) -> String {
    format!("tok-{}", sid.chars().rev().collect::<String>())
}

/// The routes of this module, or `None` for every other path.
pub(super) fn route(
    method: &str,
    p: &str,
    q: &str,
    sid: Option<&str>,
    role: Option<&str>,
    body: &str,
    html: &dyn Fn(&str) -> Vec<u8>,
) -> Option<Resp> {
    let signed_in = role.is_some();
    let param = |k: &str| {
        url::form_urlencoded::parse(q.as_bytes())
            .find(|(n, _)| n.eq_ignore_ascii_case(k))
            .map(|(_, v)| v.to_string())
    };
    let json = |status: &'static str, b: &str| resp(status, "application/json", "", b.to_string());
    Some(match (method, p) {
        (_, "/csrf") if signed_in => {
            let page = String::from_utf8(html(CSRF)).unwrap_or_default();
            resp(
                "200 OK",
                "text/html; charset=utf-8",
                "",
                page.replace("/*TOKEN*/", &token_for(sid.unwrap_or(""))),
            )
        }
        (_, "/csrf") => redirect("/", ""),
        ("POST", "/csrf/save") if !signed_in => {
            json("401 Unauthorized", r#"{"error":"sign in first"}"#)
        }
        ("POST", "/csrf/save") => {
            if form(body, "__RequestVerificationToken").as_deref()
                == Some(token_for(sid.unwrap_or("")).as_str())
            {
                json("200 OK", r#"{"saved":true}"#)
            } else {
                json(
                    "400 Bad Request",
                    r#"{"error":"antiforgery token missing or invalid"}"#,
                )
            }
        }
        ("POST", "/api/notes") if !signed_in => {
            json("401 Unauthorized", r#"{"error":"sign in first"}"#)
        }
        ("POST", "/api/notes") => json("201 Created", r#"{"added":true}"#),
        (_, "/redirect-login") => redirect(&param("ReturnUrl").unwrap_or_else(|| "/".into()), ""),
        (_, "/redirect-safe") => {
            let to = param("ReturnUrl").unwrap_or_default();
            let local = to.starts_with('/')
                && !to.starts_with("//")
                && !to.starts_with("/\\")
                && !to.contains(['\t', '\r', '\n']);
            redirect(if local { &to } else { "/" }, "")
        }
        (_, "/xss") => resp("200 OK", "text/html; charset=utf-8", "", html(XSS)),
        (_, "/scripts") => resp("200 OK", "text/html; charset=utf-8", "", html(SCRIPTS)),
        (_, "/vendor/site.js") => resp("200 OK", "application/javascript", "", "window.site = 1;"),
        (_, "/vendor/jquery-1.12.4.min.js") => {
            resp("200 OK", "application/javascript", "", OLD_JQUERY)
        }
        (_, "/hub") if signed_in => resp("200 OK", "text/html; charset=utf-8", "", html(HUB)),
        (_, "/hub") => redirect("/", ""),
        ("POST", "/hubs/notify/negotiate") if !signed_in => json("401 Unauthorized", ""),
        ("POST", "/hubs/notify/negotiate") => json(
            "200 OK",
            r#"{"negotiateVersion":1,"connectionId":"notify-conn","connectionToken":"notify-token","availableTransports":[{"transport":"WebSockets","transferFormats":["Text"]}]}"#,
        ),
        (_, "/circuit" | "/circuit-safe") if signed_in => resp(
            "200 OK",
            "text/html; charset=utf-8",
            "Cache-Control: no-store\r\n",
            html(CIRCUIT),
        ),
        (_, "/circuit" | "/circuit-safe") => redirect("/", ""),
        (_, "/api/circuit-ping") if signed_in => json("200 OK", r#"{"ok":true}"#),
        (_, "/api/circuit-ping") => json("401 Unauthorized", ""),
        (_, "/login-pw") => resp("200 OK", "text/html; charset=utf-8", "", html(LOGIN_PW)),
        ("POST", "/api/login-pw") => {
            let user = form(body, "user").unwrap_or_default();
            if param("lock").is_some() {
                let n = {
                    let mut f = fails().lock().expect("fails");
                    let n = f.entry(user).or_insert(0);
                    *n += 1;
                    *n
                };
                if n > 3 {
                    return Some(resp(
                        "429 Too Many Requests",
                        "application/json",
                        "Retry-After: 300\r\n",
                        r#"{"error":"Too many attempts. Try again in 5 minutes."}"#,
                    ));
                }
            }
            json("401 Unauthorized", r#"{"error":"Invalid login attempt."}"#)
        }
        _ => return None,
    })
}

/// The `/hubs/notify` socket: any Origin is accepted (the cross-origin hole); methods are
/// answered by the role the session cookie had at the handshake.
pub(super) async fn hub_socket(mut sock: tokio::net::TcpStream, head: &str, role: Option<String>) {
    let Some(key) = super::header(head, "sec-websocket-key") else {
        return;
    };
    if role.is_none() {
        let _ = sock
            .write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n")
            .await;
        return;
    }
    let hello = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n",
        ws_accept(&key)
    );
    if sock.write_all(hello.as_bytes()).await.is_err() {
        return;
    }
    let admin = role.as_deref() == Some("admin");
    let mut shook = false;
    while let Some((op, payload)) = ws_read(&mut sock).await {
        match op {
            1 => {
                let text = String::from_utf8_lossy(&payload).to_string();
                for rec in text.split('\u{1e}').filter(|r| !r.trim().is_empty()) {
                    let Ok(m) = serde_json::from_str::<serde_json::Value>(rec) else {
                        continue;
                    };
                    if !shook {
                        shook = true;
                        if sock.write_all(&ws_frame(1, b"{}\x1e")).await.is_err() {
                            return;
                        }
                        continue;
                    }
                    let id = m.get("invocationId").and_then(|v| v.as_str()).unwrap_or("");
                    let target = m.get("target").and_then(|v| v.as_str()).unwrap_or("");
                    let reply = match target {
                        "GetUnread" => {
                            serde_json::json!({"type": 3, "invocationId": id, "result": 3})
                        }
                        // should be admin-only, is not
                        "AdminStats" => {
                            serde_json::json!({"type": 3, "invocationId": id, "result": {"users": 3}})
                        }
                        "ExportAll" if admin => {
                            serde_json::json!({"type": 3, "invocationId": id, "result": "ok"})
                        }
                        "ExportAll" => {
                            serde_json::json!({"type": 3, "invocationId": id, "error": "Failed to invoke 'ExportAll' because user is unauthorized"})
                        }
                        _ => {
                            serde_json::json!({"type": 3, "invocationId": id, "error": format!("Method '{target}' does not exist.")})
                        }
                    };
                    if id.is_empty() {
                        continue;
                    }
                    let out = format!("{reply}\u{1e}");
                    if sock.write_all(&ws_frame(1, out.as_bytes())).await.is_err() {
                        return;
                    }
                }
            }
            8 => {
                let _ = sock
                    .write_all(&ws_frame(8, &payload[..payload.len().min(2)]))
                    .await;
                let _ = sock.shutdown().await;
                return;
            }
            9 => {
                let _ = sock.write_all(&ws_frame(10, &payload)).await;
            }
            _ => {}
        }
    }
}
