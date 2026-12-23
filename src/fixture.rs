//! A tiny local web app for examples, tests and the benchmarks. All data is synthetic.
//!
//! It behaves like a Blazor screen (the page renders late, a loading overlay covers it for a
//! moment, a button stays disabled until a field is filled, data comes from a JSON call) and it
//! has the problems the scans look for, on purpose:
//!
//! - `/` sends no security headers; `/secure` sends a hardened set.
//! - `/api/login` starts a server-side session (`sid`, HttpOnly); `/app` needs it and ends it
//!   after the idle timeout; `/logout` ends it on the server; `/logout-broken` only clears the
//!   cookie in the browser (the session replay check catches this).
//! - `/api/record` returns more than the page shows (SSN, phone, email, address, notes), and
//!   an unknown record id gives a 500 with a SQL error and a .NET stack trace.
//! - The app page keeps the contact email in a hidden input, the last record (with SSN) in localStorage,
//!   loads `/app.js` with a source map comment, and `/error` is an ASP.NET-style error page.
//! - `/blazor` imitates a prerendered Blazor Server page: the search form shows at once, but
//!   clicks do nothing until a fake `blazor.server.js` has opened a SignalR-style WebSocket to
//!   `/_blazor` and finished the handshake (after `?delay=` ms, default 800). `?drop=MS` makes
//!   the server close the circuit after MS ms (the reconnect dialog shows), `?stall=1` never
//!   answers the handshake, `?error=1` shows the `#blazor-error-ui` banner.
//! - Roles, for the access-control check: a user name starting with `admin` signs in as `admin`,
//!   anything else as `clerk`. `/admin` and `/api/admin/users` are done right (sign-in, then
//!   the admin role). Two are broken on purpose: `/api/admin/audit` checks the session but not
//!   the role, and `/api/export` checks nothing at all.
//! - Capacity, for load tests: with [`FixtureConfig::capacity`] set, `/api/*` calls take
//!   [`FixtureConfig::work`] each and only that many run at once; the rest queue, so response
//!   times climb when too many users arrive (what a spike test should show).
//! - Pages for the active checks (CSRF, open redirect, DOM XSS, third-party scripts, a SignalR
//!   hub, login lockout) are listed in `fixture/active.rs`.
//! - `/board`, for the resilience drills: a ward board that polls `/api/board`; it shows a
//!   banner when a poll fails, or with `?silent=1` keeps old data with no sign of trouble, and
//!   with `?leak=1` leaks DOM nodes and memory (`fixture/resilience.rs`).
//! - `/ward` (done right) and `/ward?bugs=1` (wrong-patient, printout, time and name bugs on
//!   purpose) for the patient-safety checks are listed in `fixture/patient.rs`.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

/// Records the fixture "database" knows (synthetic). The SQL example seeds the same rows.
pub const RECORDS: [(&str, &str, &str); 3] = [
    ("REC-0042", "Example, Alice", "1984-03-12"),
    ("REC-0043", "Sample, Bruno", "1979-11-02"),
    ("REC-0044", "Demo, Chandra", "1991-07-25"),
];

/// Extra synthetic fields the API returns but the page never shows.
/// (123-45-6789 is a long-voided sample SSN; 555-01xx numbers are reserved for fiction.)
const EXTRA: [(&str, &str, &str, &str); 3] = [
    (
        "123-45-6789",
        "(555) 010-0199",
        "alice.example@example.test",
        "12 Elm Street, Springfield",
    ),
    (
        "123-45-6789",
        "(555) 010-0142",
        "bruno.sample@example.test",
        "4 Oak Lane, Springfield",
    ),
    (
        "123-45-6789",
        "(555) 010-0177",
        "chandra.demo@example.test",
        "88 Pine Road, Springfield",
    ),
];

#[derive(Debug, Clone)]
pub struct FixtureConfig {
    /// server-side session idle timeout
    pub idle_timeout: Duration,
    /// How many `/api/*` calls the "server" works on at once (None: no limit, no work time).
    pub capacity: Option<usize>,
    /// Time each `/api/*` call takes when `capacity` is set.
    pub work: Duration,
}

impl Default for FixtureConfig {
    fn default() -> Self {
        Self {
            idle_timeout: Duration::from_secs(15 * 60),
            capacity: None,
            work: Duration::from_millis(50),
        }
    }
}

mod active;
mod compliance;
mod pages;
mod patient;
mod resilience;

const STYLE: &str = r#"<style>
 body { font-family: system-ui, sans-serif; margin: 2rem; }
 #overlay { position: fixed; inset: 0; background: rgba(255,255,255,.85); display: flex; align-items: center; justify-content: center; font-size: 1.5rem; }
 table { border-collapse: collapse; } td, th { border: 1px solid #ccc; padding: 2px 6px; }
 .hero { width: 320px; height: 120px; background: url(/hero.png); }
 @font-face { font-family: Fixture; src: url(/fixture.woff2); }
 h1 { font-family: Fixture, sans-serif; }
</style>"#;

const LOGIN: &str = r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><title>Fixture Records</title>
<link rel="icon" href="data:,">
/*STYLE*/</head>
<body>
<div id="app">Loading...</div>
<img src="/logo.png" width="64" height="64">
<script>
const app = document.getElementById('app');
function login() {
  app.innerHTML = `
    <h1>Sign in</h1>
    <form id="login" onsubmit="return false">
      <label>User <input id="username" name="username"></label>
      <input id="password" name="password" type="password" placeholder="Password">
      <button id="signin" type="submit">Sign in</button>
    </form>`;
  document.getElementById('signin').addEventListener('click', async () => {
    const u = document.getElementById('username').value;
    if (!u) return;
    const r = await fetch('/api/login', { method: 'POST', headers: { 'Content-Type': 'application/x-www-form-urlencoded' },
      body: 'username=' + encodeURIComponent(u) });
    if (!r.ok) return;
    document.cookie = 'fixture_session=abc123; path=/';
    localStorage.setItem('auth_token', 'not-a-real-token');
    setTimeout(() => location.href = '/app', 300);
  });
}
setTimeout(login, 500);
</script></body></html>"#;

/// Mouse actions: double click, right click (own context menu), hover menu, an HTML5
/// draggable card, a pointer-driven slider. Every event the page sees is written to `#log`
/// with its `isTrusted` flag, so a test can prove the events came from the browser.
const MOUSE: &str = r##"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><title>Mouse</title>
<link rel="icon" href="data:,">
/*STYLE*/
<style>
 .box { display: inline-block; width: 140px; height: 50px; margin: 8px; border: 1px solid #888; padding: 4px; user-select: none; }
 #menu { display: none; } #hovermenu:hover #menu { display: block; }
 #ctx { display: none; position: fixed; background: #eee; border: 1px solid #444; padding: 4px; }
 #track { position: relative; width: 300px; height: 20px; background: #ddd; margin: 16px 8px; }
 #thumb { position: absolute; left: 0; top: 0; width: 20px; height: 20px; background: #36c; }
</style></head>
<body>
<h1>Mouse</h1>
<div class="box" id="dbl">Double-click me</div>
<div class="box" id="right">Right-click me</div>
<div class="box" id="hovermenu">Hover me<div id="menu"><a href="#" id="menuitem">Menu item</a></div></div>
<div id="ctx" role="menu"><span role="menuitem">Rename</span></div>
<div>
  <div class="box" id="card" draggable="true">Card</div>
  <div class="box" id="todo">To do</div>
  <div class="box" id="done">Done</div>
</div>
<div id="track"><div id="thumb"></div></div>
<p>Value: <output id="value">0</output></p>
<ol id="log"></ol>
<script>
const log = (t, e) => {
  const li = document.createElement('li');
  li.textContent = t + (e && e.isTrusted ? '' : ' (untrusted)');
  document.getElementById('log').appendChild(li);
};
const dbl = document.getElementById('dbl');
dbl.addEventListener('click', e => log('dbl:click:' + e.detail, e));
dbl.addEventListener('dblclick', e => { log('dbl:dblclick', e); dbl.textContent = 'Double-clicked'; });
const right = document.getElementById('right');
right.addEventListener('mousedown', e => log('right:mousedown:' + e.button, e));
right.addEventListener('contextmenu', e => {
  e.preventDefault();
  log('right:contextmenu', e);
  const m = document.getElementById('ctx');
  m.style.left = e.clientX + 'px'; m.style.top = e.clientY + 'px'; m.style.display = 'block';
});
document.getElementById('menuitem').addEventListener('click', e => { e.preventDefault(); log('menu:click', e); });
const card = document.getElementById('card');
card.addEventListener('dragstart', e => { e.dataTransfer.setData('text/plain', 'card'); log('card:dragstart', e); });
card.addEventListener('dragend', e => log('card:dragend', e));
for (const id of ['todo', 'done']) {
  const z = document.getElementById(id);
  z.addEventListener('dragenter', e => { e.preventDefault(); log(id + ':dragenter', e); });
  z.addEventListener('dragover', e => e.preventDefault());
  z.addEventListener('drop', e => {
    e.preventDefault();
    log(id + ':drop:' + e.dataTransfer.getData('text/plain'), e);
    z.appendChild(card);
  });
}
const thumb = document.getElementById('thumb'), track = document.getElementById('track');
let grab = null;
thumb.addEventListener('mousedown', e => { grab = { x: e.clientX, left: thumb.offsetLeft }; log('thumb:mousedown', e); });
document.addEventListener('mousemove', e => {
  if (!grab || !(e.buttons & 1)) return;
  const left = Math.max(0, Math.min(track.clientWidth - thumb.offsetWidth, grab.left + e.clientX - grab.x));
  thumb.style.left = left + 'px';
  document.getElementById('value').textContent = Math.round(left);
});
document.addEventListener('mouseup', e => { if (grab) log('thumb:mouseup', e); grab = null; });
</script></body></html>"##;

const APP: &str = r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><title>Fixture Records</title>
<link rel="icon" href="data:,">
/*STYLE*/</head>
<body>
<div id="app">Loading...</div>
<img src="/logo.png" width="64" height="64">
<script src="/app.js"></script>
<script>
const app = document.getElementById('app');
function overlay(ms) {
  const o = document.createElement('div'); o.id = 'overlay'; o.textContent = 'Please wait...';
  document.body.appendChild(o); setTimeout(() => o.remove(), ms);
}
function search() {
  app.innerHTML = `
    <p><a id="signout" href="/logout">Sign out</a></p>
    <h1>Record search</h1>
    <div class="hero"></div>
    <input id="record" placeholder="Record ID">
    <button id="go" disabled>Search</button>
    <div id="result"></div>
    <table id="activity"><thead><tr><th>Item</th><th>Status</th></tr></thead><tbody></tbody></table>`;
  const rec = document.getElementById('record'), go = document.getElementById('go');
  rec.addEventListener('input', () => go.disabled = !rec.value);
  go.addEventListener('click', async () => {
    overlay(400);
    const r = await fetch('/api/record?id=' + encodeURIComponent(rec.value));
    const p = await r.json();
    const out = document.getElementById('result');
    if (!r.ok || !p.id) {
      console.error('Record lookup failed', p.error || r.status);
      out.innerHTML = '<span class="none">Not found</span>';
      return;
    }
    localStorage.setItem('last_record', JSON.stringify({ id: p.id, ssn: p.ssn }));
    out.innerHTML = `<input type="hidden" name="contactEmail" value="${p.email}">
      <div>Name: <span class="name">${p.name}</span></div>
      <div>DOB: <span class="dob">${p.dob}</span></div>`;
  });
  const body = document.querySelector('#activity tbody');
  let rows = '';
  for (let i = 1; i <= 500; i++) rows += `<tr><td>Item ${i}</td><td>${i % 3 ? 'Open' : 'Closed'}</td></tr>`;
  body.innerHTML = rows;
  overlay(600);
}
setTimeout(search, 300);
</script></body></html>"#;

const BLAZOR: &str = r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><title>Fixture Blazor</title>
<link rel="icon" href="data:,">
/*STYLE*/
<style>
#components-reconnect-modal{display:none;position:fixed;inset:0;background:rgba(0,0,0,.4);color:#fff;padding:40px}
#components-reconnect-modal.components-reconnect-show{display:block}
#blazor-error-ui{display:none;position:fixed;bottom:0;left:0;right:0;background:#ffe;padding:8px}
</style></head>
<body>
<h1>Record search</h1>
<label for="record">Record number</label>
<input id="record" placeholder="Record ID" data-testid="record-input">
<button id="go">Search</button>
<div id="result" role="status"></div>
<div id="components-reconnect-modal">Attempting to reconnect to the server...</div>
<div id="blazor-error-ui">An unhandled error has occurred. <a href="" class="reload">Reload</a></div>
<script>
// A stand-in for blazor.server.js: the page above was "prerendered", so it shows at once,
// but nothing reacts until the circuit is connected.
(function () {
  const q = new URLSearchParams(location.search);
  const delay = +(q.get('delay') || 800);
  let live = false;
  document.getElementById('go').addEventListener('click', async () => {
    if (!live) return; // prerendered markup: the click is lost, like a real early click
    const rec = document.getElementById('record').value;
    const r = await fetch('/api/record?id=' + encodeURIComponent(rec));
    const p = await r.json().catch(() => ({}));
    document.getElementById('result').innerHTML = r.ok && p.id
      ? `<span class="name">${p.name}</span>` : '<span class="none">Not found</span>';
  });
  setTimeout(() => {
    window.Blazor = { start() {}, reconnect() {} };
    if (q.get('error')) {
      document.getElementById('blazor-error-ui').style.display = 'block';
      return;
    }
    let url = 'ws://' + location.host + '/_blazor?id=fixture';
    if (q.get('drop')) url += '&drop=' + encodeURIComponent(q.get('drop'));
    if (q.get('stall')) url += '&stall=1';
    const ws = new WebSocket(url);
    ws.onopen = () => ws.send('{"protocol":"json","version":1}\u001e');
    ws.onmessage = (e) => { if (typeof e.data === 'string' && e.data.includes('\u001e')) live = true; };
    ws.onclose = () => {
      if (!live) return;
      live = false;
      document.getElementById('components-reconnect-modal').className = 'components-reconnect-show';
    };
  }, delay);
})();
</script></body></html>"#;

const APP_JS: &str = "window.fixtureVersion = '1.0';\n//# sourceMappingURL=app.js.map\n";

const ERROR_PAGE: &str = r#"<!doctype html><html><head><title>Runtime Error</title></head><body>
<h1>Server Error in '/' Application.</h1>
<h2><i>Object reference not set to an instance of an object.</i></h2>
<pre>[NullReferenceException: Object reference not set to an instance of an object.]
   Fixture.Web.RecordController.Details(String id) in C:\inetpub\fixture\Controllers\RecordController.cs:line 57
   System.Web.Mvc.ActionMethodDispatcher.Execute(ControllerBase controller, Object[] parameters)</pre>
<hr><b>Version Information:</b> Microsoft .NET Framework Version:4.0.30319; ASP.NET Version:4.8.4465.0
</body></html>"#;

// 1x1 transparent PNG
const PNG: [u8; 67] = [
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE,
    0x42, 0x60, 0x82,
];

const ADMIN: &str = r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><title>Fixture Admin</title>
<link rel="icon" href="data:,">
/*STYLE*/</head>
<body>
<h1>User administration</h1>
<table id="users"><thead><tr><th>User</th><th>Role</th><th>Last sign-in</th></tr></thead><tbody>
<tr><td>admin.example</td><td>admin</td><td>03/07/2026</td></tr>
<tr><td>clerk.example</td><td>clerk</td><td>03/06/2026</td></tr>
<tr><td>nurse.example</td><td>clerk</td><td>03/02/2026</td></tr>
</tbody></table>
<script>
fetch('/api/admin/users').then(r => r.json()).then(() => {});
fetch('/api/admin/audit').then(r => r.json()).then(() => {});
</script>
</body></html>"#;

const DENIED: &str = r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><title>Access denied</title>
/*STYLE*/</head>
<body><h1 id="denied">Access denied</h1><p>Your account cannot open this page.</p></body></html>"#;

const USERS_JSON: &str = r#"{"users":[{"user":"admin.example","role":"admin","lastSignIn":"2026-03-07"},{"user":"clerk.example","role":"clerk","lastSignIn":"2026-03-06"},{"user":"nurse.example","role":"clerk","lastSignIn":"2026-03-02"}]}"#;

const AUDIT_JSON: &str = r#"{"events":[{"at":"2026-03-07T08:14:00Z","user":"clerk.example","action":"viewed REC-0042"},{"at":"2026-03-07T08:20:00Z","user":"admin.example","action":"changed role of nurse.example"},{"at":"2026-03-07T09:02:00Z","user":"nurse.example","action":"printed downtime report"}]}"#;

const HARDENED: &str = "Content-Security-Policy: default-src 'self'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; frame-ancestors 'none'\r\n\
Strict-Transport-Security: max-age=31536000\r\n\
X-Content-Type-Options: nosniff\r\n\
Referrer-Policy: strict-origin-when-cross-origin\r\n\
Permissions-Policy: camera=(), microphone=(), geolocation=()\r\n\
Cache-Control: no-store\r\n";

struct State {
    cfg: FixtureConfig,
    /// session id -> (last use, role)
    sessions: Mutex<HashMap<String, (Instant, String)>>,
    counter: Mutex<u64>,
    /// `via` of every request that reached `/escape/hit`
    escapes: Mutex<Vec<String>>,
    /// limits concurrent `/api/*` work when `cfg.capacity` is set
    workers: Option<tokio::sync::Semaphore>,
}

impl State {
    /// A valid session refreshes its idle clock and gives its role; an expired one is removed.
    fn touch(&self, sid: &str) -> Option<String> {
        let mut s = self.sessions.lock().ok()?;
        match s.get(sid) {
            Some((t, role)) if t.elapsed() <= self.cfg.idle_timeout => {
                let role = role.clone();
                s.insert(sid.to_string(), (Instant::now(), role.clone()));
                Some(role)
            }
            Some(_) => {
                s.remove(sid);
                None
            }
            None => None,
        }
    }

    fn new_session(&self, role: &str) -> String {
        let n = {
            let mut c = self.counter.lock().expect("counter");
            *c += 1;
            *c
        };
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        // synthetic test token, not meant to be unguessable
        let sid = format!("s{:x}{n:x}", nanos ^ (std::process::id() as u128));
        if let Ok(mut s) = self.sessions.lock() {
            s.insert(sid.clone(), (Instant::now(), role.to_string()));
        }
        sid
    }
}

/// Start the fixture on `addr` (use `127.0.0.1:0` for a free port). Returns the bound address.
pub async fn serve(addr: &str) -> Result<(SocketAddr, JoinHandle<()>)> {
    serve_with(addr, FixtureConfig::default()).await
}

pub async fn serve_with(addr: &str, cfg: FixtureConfig) -> Result<(SocketAddr, JoinHandle<()>)> {
    let listener = TcpListener::bind(addr).await?;
    let local = listener.local_addr()?;
    let state = Arc::new(State {
        workers: cfg.capacity.map(|n| tokio::sync::Semaphore::new(n.max(1))),
        cfg,
        sessions: Mutex::new(HashMap::new()),
        counter: Mutex::new(0),
        escapes: Mutex::new(Vec::new()),
    });
    let task = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                continue;
            };
            let state = state.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 16384];
                let mut n = 0;
                let head_end = loop {
                    match sock.read(&mut buf[n..]).await {
                        Ok(0) | Err(_) => return,
                        Ok(k) => n += k,
                    }
                    if let Some(p) = buf[..n].windows(4).position(|w| w == b"\r\n\r\n") {
                        break p + 4;
                    }
                    if n == buf.len() {
                        return;
                    }
                };
                let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
                let len = header(&head, "content-length")
                    .and_then(|v| v.parse::<usize>().ok())
                    .unwrap_or(0)
                    .min(8192);
                while n < head_end + len && n < buf.len() {
                    match sock.read(&mut buf[n..]).await {
                        Ok(0) | Err(_) => break,
                        Ok(k) => n += k,
                    }
                }
                let body =
                    String::from_utf8_lossy(&buf[head_end..n.min(head_end + len)]).to_string();
                let mut first = head.split_whitespace();
                let method = first.next().unwrap_or("GET").to_string();
                let path = first.next().unwrap_or("/").to_string();
                if path.starts_with("/hubs/notify")
                    && header(&head, "upgrade").is_some_and(|u| u.eq_ignore_ascii_case("websocket"))
                {
                    let role = header(&head, "cookie")
                        .and_then(|c| {
                            c.split(';')
                                .find_map(|kv| kv.trim().strip_prefix("sid=").map(String::from))
                        })
                        .and_then(|s| state.touch(&s));
                    active::hub_socket(sock, &head, role).await;
                    return;
                }
                if path.starts_with("/_blazor")
                    && header(&head, "upgrade").is_some_and(|u| u.eq_ignore_ascii_case("websocket"))
                {
                    blazor_socket(sock, &head, &path).await;
                    return;
                }
                let sid = header(&head, "cookie").and_then(|c| {
                    c.split(';')
                        .find_map(|kv| kv.trim().strip_prefix("sid=").map(String::from))
                });
                if path.starts_with("/api/")
                    && let Some(workers) = &state.workers
                    && let Ok(_busy) = workers.acquire().await
                {
                    tokio::time::sleep(state.cfg.work).await;
                }
                if let Some(d) = patient::delay(&path) {
                    tokio::time::sleep(d).await;
                }
                let r = route(&state, &method, &path, sid.as_deref(), &body);
                let out = format!(
                    "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\nServer: fixture/1.0\r\n{}\r\n",
                    r.status,
                    r.ctype,
                    r.body.len(),
                    r.extra
                );
                let _ = sock.write_all(out.as_bytes()).await;
                let _ = sock.write_all(&r.body).await;
                let _ = sock.shutdown().await;
            });
        }
    });
    Ok((local, task))
}

/// `Sec-WebSocket-Accept` for a client key (RFC 6455).
pub fn ws_accept(key: &str) -> String {
    use base64::Engine;
    use sha1::{Digest, Sha1};
    let mut h = Sha1::new();
    h.update(key.trim().as_bytes());
    h.update(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    base64::engine::general_purpose::STANDARD.encode(h.finalize())
}

fn ws_frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
    let mut f = vec![0x80 | opcode];
    match payload.len() {
        n if n < 126 => f.push(n as u8),
        n if n < 65536 => {
            f.push(126);
            f.extend_from_slice(&(n as u16).to_be_bytes());
        }
        n => {
            f.push(127);
            f.extend_from_slice(&(n as u64).to_be_bytes());
        }
    }
    f.extend_from_slice(payload);
    f
}

/// Read one (client, masked) frame: (opcode, payload).
async fn ws_read<R: AsyncReadExt + Unpin>(r: &mut R) -> Option<(u8, Vec<u8>)> {
    let mut h = [0u8; 2];
    r.read_exact(&mut h).await.ok()?;
    let opcode = h[0] & 0x0f;
    let masked = h[1] & 0x80 != 0;
    let mut len = (h[1] & 0x7f) as u64;
    if len == 126 {
        let mut b = [0u8; 2];
        r.read_exact(&mut b).await.ok()?;
        len = u16::from_be_bytes(b) as u64;
    } else if len == 127 {
        let mut b = [0u8; 8];
        r.read_exact(&mut b).await.ok()?;
        len = u64::from_be_bytes(b);
    }
    if len > 1 << 20 {
        return None;
    }
    let mut key = [0u8; 4];
    if masked {
        r.read_exact(&mut key).await.ok()?;
    }
    let mut p = vec![0u8; len as usize];
    r.read_exact(&mut p).await.ok()?;
    if masked {
        for (i, b) in p.iter_mut().enumerate() {
            *b ^= key[i % 4];
        }
    }
    Some((opcode, p))
}

/// A SignalR-shaped circuit: answer the JSON handshake with `{}\x1e`, then idle until the
/// client closes, or close it ourselves after `drop=MS`.
async fn blazor_socket(mut sock: tokio::net::TcpStream, head: &str, path: &str) {
    let Some(key) = header(head, "sec-websocket-key") else {
        return;
    };
    let q = path.split_once('?').map(|x| x.1).unwrap_or("");
    let param = |k: &str| {
        q.split('&')
            .find_map(|kv| kv.strip_prefix(&format!("{k}=")).map(String::from))
    };
    let stall = param("stall").is_some();
    let drop_after = param("drop")
        .and_then(|v| v.parse::<u64>().ok())
        .map(Duration::from_millis);
    let hello = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n",
        ws_accept(&key)
    );
    if sock.write_all(hello.as_bytes()).await.is_err() {
        return;
    }
    let deadline = drop_after.map(|d| tokio::time::Instant::now() + d);
    loop {
        let frame = match deadline {
            Some(d) => match tokio::time::timeout_at(d, ws_read(&mut sock)).await {
                Ok(f) => f,
                Err(_) => {
                    // 1011: server error, the way a recycled app pool drops circuits
                    let _ = sock.write_all(&ws_frame(8, &1011u16.to_be_bytes())).await;
                    let _ = sock.shutdown().await;
                    return;
                }
            },
            None => ws_read(&mut sock).await,
        };
        let Some((op, payload)) = frame else {
            return;
        };
        match op {
            1 if !stall && payload.contains(&0x1e) && payload.starts_with(b"{\"protocol\"") => {
                if sock.write_all(&ws_frame(1, b"{}\x1e")).await.is_err() {
                    return;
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

fn header(head: &str, name: &str) -> Option<String> {
    head.lines().skip(1).find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.trim()
            .eq_ignore_ascii_case(name)
            .then(|| v.trim().to_string())
    })
}

struct Resp {
    status: &'static str,
    ctype: &'static str,
    extra: String,
    body: Vec<u8>,
}

fn resp(
    status: &'static str,
    ctype: &'static str,
    extra: impl Into<String>,
    body: impl Into<Vec<u8>>,
) -> Resp {
    Resp {
        status,
        ctype,
        extra: extra.into(),
        body: body.into(),
    }
}

fn redirect(to: &str, extra: &str) -> Resp {
    resp(
        "302 Found",
        "text/plain",
        format!("Location: {to}\r\n{extra}"),
        "",
    )
}

fn route(st: &State, method: &str, path: &str, sid: Option<&str>, body: &str) -> Resp {
    let (p, q) = path.split_once('?').unwrap_or((path, ""));
    let role = sid.and_then(|s| st.touch(s));
    let signed_in = role.is_some();
    let admin = role.as_deref() == Some("admin");
    let html = |page: &str| page.replace("/*STYLE*/", STYLE).into_bytes();
    if let Some(r) = active::route(method, p, q, sid, role.as_deref(), body, &html) {
        return r;
    }
    if let Some(r) = patient::route(p, q, &html) {
        return r;
    }
    if let Some(r) = compliance::route(p, role.as_deref(), &html) {
        return r;
    }
    if let Some(r) = resilience::route(p, &html) {
        return r;
    }
    match (method, p) {
        (_, "/" | "/index.html") => resp("200 OK", "text/html; charset=utf-8", "", html(LOGIN)),
        (_, "/secure") => resp("200 OK", "text/html; charset=utf-8", HARDENED, html(LOGIN)),
        ("POST", "/api/login") => {
            let user = body
                .split('&')
                .find_map(|kv| kv.strip_prefix("username="))
                .unwrap_or("");
            if user.is_empty() {
                return resp(
                    "400 Bad Request",
                    "application/json",
                    "",
                    r#"{"error":"username required"}"#,
                );
            }
            let sid = st.new_session(if user.starts_with("admin") {
                "admin"
            } else {
                "clerk"
            });
            resp(
                "200 OK",
                "application/json",
                format!("Set-Cookie: sid={sid}; Path=/; HttpOnly; SameSite=Lax\r\n"),
                r#"{"ok":true}"#,
            )
        }
        (_, "/app") if signed_in => resp(
            "200 OK",
            "text/html; charset=utf-8",
            "Cache-Control: no-store\r\n",
            html(APP),
        ),
        (_, "/app") => redirect("/", ""),
        (_, "/logout") => {
            if let (Some(s), Ok(mut m)) = (sid, st.sessions.lock()) {
                m.remove(s);
            }
            redirect("/", "Set-Cookie: sid=; Path=/; Max-Age=0\r\n")
        }
        // the bug the replay check exists for: the browser forgets the cookie, the server
        // keeps the session alive
        (_, "/logout-broken") => redirect("/", "Set-Cookie: sid=; Path=/; Max-Age=0\r\n"),
        (_, "/blazor") => resp("200 OK", "text/html; charset=utf-8", "", html(BLAZOR)),
        // SignalR negotiate, as a Blazor Server hub answers it (for pneumatic-monitor's hub check)
        ("POST", "/_blazor/negotiate") => resp(
            "200 OK",
            "application/json",
            "",
            r#"{"negotiateVersion":1,"connectionId":"fixture-conn","connectionToken":"fixture-token","availableTransports":[{"transport":"WebSockets","transferFormats":["Text","Binary"]},{"transport":"LongPolling","transferFormats":["Text","Binary"]}]}"#,
        ),
        (_, "/mouse") => resp("200 OK", "text/html; charset=utf-8", "", html(MOUSE)),
        (_, "/frames") => resp(
            "200 OK",
            "text/html; charset=utf-8",
            "",
            html(pages::FRAMES),
        ),
        (_, "/actions") => resp(
            "200 OK",
            "text/html; charset=utf-8",
            "",
            html(pages::ACTIONS),
        ),
        (_, "/frames/cross") => resp(
            "200 OK",
            "text/html; charset=utf-8",
            "",
            html(pages::FRAMES_CROSS),
        ),
        (_, "/frames/pay") => resp("200 OK", "text/html; charset=utf-8", "", pages::FRAMES_PAY),
        (_, "/frames/receipt") => resp(
            "200 OK",
            "text/html; charset=utf-8",
            "",
            pages::FRAMES_RECEIPT,
        ),
        (_, "/frames/inner") => resp(
            "200 OK",
            "text/html; charset=utf-8",
            "",
            pages::FRAMES_INNER,
        ),
        (_, "/upload") => resp(
            "200 OK",
            "text/html; charset=utf-8",
            "",
            html(pages::UPLOAD),
        ),
        (_, "/drag-upload") => resp(
            "200 OK",
            "text/html; charset=utf-8",
            "",
            html(pages::DRAG_UPLOAD),
        ),
        (_, "/dialogs") => resp(
            "200 OK",
            "text/html; charset=utf-8",
            "",
            html(pages::DIALOGS),
        ),
        (_, "/popup") => resp("200 OK", "text/html; charset=utf-8", "", html(pages::POPUP)),
        (_, "/popup/child") => resp("200 OK", "text/html; charset=utf-8", "", pages::POPUP_CHILD),
        (_, "/network") => resp(
            "200 OK",
            "text/html; charset=utf-8",
            "",
            html(pages::NETWORK),
        ),
        ("POST", "/api/items") => resp("201 Created", "application/json", "", r#"{"ok":true}"#),
        (_, "/api/items") => resp("200 OK", "application/json", "", pages::ITEMS_JSON),
        (_, "/grid") => resp("200 OK", "text/html; charset=utf-8", "", html(pages::GRID)),
        (_, "/shadow") => resp(
            "200 OK",
            "text/html; charset=utf-8",
            "",
            html(pages::SHADOW),
        ),
        (_, "/device") => resp(
            "200 OK",
            "text/html; charset=utf-8",
            "",
            html(pages::DEVICE),
        ),
        (_, "/bench") => resp("200 OK", "text/html; charset=utf-8", "", html(pages::BENCH)),
        (_, "/escape") => resp(
            "200 OK",
            "text/html; charset=utf-8",
            "",
            html(pages::ESCAPE),
        ),
        (_, "/escape/redirect") => {
            let port: u16 = q
                .split('&')
                .find_map(|kv| kv.strip_prefix("port="))
                .and_then(|p| p.parse().ok())
                .unwrap_or(80);
            redirect(
                &format!("http://localhost:{port}/escape/hit?via=redirect"),
                "",
            )
        }
        (_, "/escape/hit") => {
            let via: String = q
                .split('&')
                .find_map(|kv| kv.strip_prefix("via="))
                .unwrap_or("")
                .chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .take(20)
                .collect();
            if let Ok(mut e) = st.escapes.lock() {
                e.push(via);
            }
            resp("200 OK", "text/plain", "", "reached")
        }
        (_, "/escape/count") => {
            let hits = st.escapes.lock().map(|e| e.clone()).unwrap_or_default();
            resp(
                "200 OK",
                "application/json",
                "Cache-Control: no-store\r\n",
                serde_json::json!({ "count": hits.len(), "via": hits }).to_string(),
            )
        }
        (_, "/escape/reset") => {
            if let Ok(mut e) = st.escapes.lock() {
                e.clear();
            }
            resp("200 OK", "text/plain", "", "reset")
        }
        (_, "/app.js") => resp("200 OK", "application/javascript", "", APP_JS),
        (_, "/error") => resp(
            "500 Internal Server Error",
            "text/html; charset=utf-8",
            "X-Powered-By: ASP.NET\r\nX-AspNet-Version: 4.0.30319\r\n",
            ERROR_PAGE,
        ),
        (_, "/logo.png" | "/hero.png") => resp("200 OK", "image/png", "", PNG.to_vec()),
        (_, "/fixture.woff2") => resp("200 OK", "font/woff2", "", vec![0u8; 2048]),
        // access control done right: session, then role
        (_, "/admin") if !signed_in => redirect("/", ""),
        (_, "/admin") if !admin => resp(
            "403 Forbidden",
            "text/html; charset=utf-8",
            "Cache-Control: no-store\r\n",
            html(DENIED),
        ),
        (_, "/admin") => resp(
            "200 OK",
            "text/html; charset=utf-8",
            "Cache-Control: no-store\r\n",
            html(ADMIN),
        ),
        (_, "/api/admin/users") if !signed_in => resp(
            "401 Unauthorized",
            "application/json",
            "",
            r#"{"error":"sign in first"}"#,
        ),
        (_, "/api/admin/users") if !admin => resp(
            "403 Forbidden",
            "application/json",
            "",
            r#"{"error":"admins only"}"#,
        ),
        (_, "/api/admin/users") => resp("200 OK", "application/json", "", USERS_JSON),
        // broken on purpose: signed in is enough, the role is never checked
        (_, "/api/admin/audit") if !signed_in => resp(
            "401 Unauthorized",
            "application/json",
            "",
            r#"{"error":"sign in first"}"#,
        ),
        (_, "/api/admin/audit") => resp("200 OK", "application/json", "", AUDIT_JSON),
        // broken on purpose: no session check at all
        (_, "/api/export") => {
            let rows: Vec<_> = RECORDS
                .iter()
                .zip(EXTRA)
                .map(|((m, n, d), (ssn, ..))| {
                    serde_json::json!({ "id": m, "name": n, "dob": d, "ssn": ssn })
                })
                .collect();
            resp(
                "200 OK",
                "application/json",
                "",
                serde_json::json!({ "records": rows }).to_string(),
            )
        }
        (_, "/api/record") if !signed_in => resp(
            "401 Unauthorized",
            "application/json",
            "",
            r#"{"error":"sign in first"}"#,
        ),
        (_, "/api/record") => {
            let id = q
                .split('&')
                .find_map(|kv| kv.strip_prefix("id="))
                .unwrap_or("");
            match RECORDS.iter().position(|(m, _, _)| *m == id) {
                Some(i) => {
                    let (m, n, d) = RECORDS[i];
                    let (ssn, phone, email, addr) = EXTRA[i];
                    let v = serde_json::json!({
                        "id": m, "name": n, "dob": d, "ssn": ssn, "phone": phone,
                        "email": email, "address": addr, "notes": "Synthetic test record",
                        "internalId": format!("rec-{}", 1000 + i)
                    });
                    resp("200 OK", "application/json", "", v.to_string())
                }
                None => {
                    // a synthetic, deliberately leaky error
                    let shown: String = id
                        .chars()
                        .filter(|c| c.is_ascii_alphanumeric())
                        .take(20)
                        .collect();
                    let v = serde_json::json!({
                        "error": format!(
                            "Microsoft.Data.SqlClient.SqlException (0x80131904): Incorrect syntax near '{shown}'.\n   at Fixture.Data.RecordRepository.Find(String id) in C:\\src\\Fixture\\Data\\RecordRepository.cs:line 42\n   at Fixture.Api.RecordController.Get(String id)"
                        )
                    });
                    resp(
                        "500 Internal Server Error",
                        "application/json",
                        "",
                        v.to_string(),
                    )
                }
            }
        }
        _ => resp("404 Not Found", "text/plain", "", "not found"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn req(addr: SocketAddr, method: &str, path: &str, cookie: &str, body: &str) -> String {
        let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
        let c = if cookie.is_empty() {
            String::new()
        } else {
            format!("Cookie: {cookie}\r\n")
        };
        s.write_all(
            format!(
                "{method} {path} HTTP/1.1\r\nHost: x\r\n{c}Content-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        )
        .await
        .unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).await.unwrap();
        out
    }

    fn sid_of(r: &str) -> String {
        let i = r.find("sid=").unwrap();
        r[i..].split(';').next().unwrap().to_string()
    }

    #[tokio::test]
    async fn serves_pages_and_sessions() {
        let (addr, task) = serve("127.0.0.1:0").await.unwrap();
        assert!(
            req(addr, "GET", "/", "", "")
                .await
                .contains("Fixture Records")
        );
        assert!(
            req(addr, "GET", "/secure", "", "")
                .await
                .contains("frame-ancestors 'none'")
        );
        assert!(
            req(addr, "GET", "/app", "", "")
                .await
                .starts_with("HTTP/1.1 302")
        );
        assert!(
            req(addr, "GET", "/api/record?id=REC-0042", "", "")
                .await
                .contains("401")
        );

        let login = req(addr, "POST", "/api/login", "", "username=tester").await;
        assert!(login.contains("HttpOnly"));
        let sid = sid_of(&login);
        assert!(
            req(addr, "GET", "/app", &sid, "")
                .await
                .contains("Record search")
        );
        let p = req(addr, "GET", "/api/record?id=REC-0042", &sid, "").await;
        assert!(p.contains("Example, Alice") && p.contains("123-45-6789"));
        let bad = req(addr, "GET", "/api/record?id=X'1", &sid, "").await;
        assert!(bad.starts_with("HTTP/1.1 500") && bad.contains("SqlException"));

        // broken logout keeps the server session; real logout ends it
        req(addr, "GET", "/logout-broken", &sid, "").await;
        assert!(
            req(addr, "GET", "/app", &sid, "")
                .await
                .contains("Record search")
        );
        req(addr, "GET", "/logout", &sid, "").await;
        assert!(
            req(addr, "GET", "/app", &sid, "")
                .await
                .starts_with("HTTP/1.1 302")
        );
        task.abort();
    }

    #[tokio::test]
    async fn serves_the_feature_pages() {
        let (addr, task) = serve("127.0.0.1:0").await.unwrap();
        for (path, needle) in [
            ("/frames", "src=\"/frames/inner\""),
            ("/actions", "id=\"board\""),
            ("/frames/inner", "class=\"preview\""),
            ("/frames/cross", "id=\"pay\""),
            ("/frames/pay", "id=\"pay-btn\""),
            ("/frames/receipt", "id=\"print\""),
            ("/upload", "type=\"file\" id=\"many\" multiple"),
            ("/drag-upload", "id=\"attach-scan\""),
            ("/dialogs", "prompt('Your name?'"),
            ("/popup", "target=\"_blank\""),
            ("/popup/child?via=link", "Child page"),
            ("/network", "/api/items"),
            ("/api/items", "sample-2"),
            ("/shadow", "attachShadow({ mode: 'open' })"),
            ("/device", "navigator.geolocation"),
            ("/escape", "/escape/redirect?port="),
        ] {
            let r = req(addr, "GET", path, "", "").await;
            assert!(
                r.starts_with("HTTP/1.1 200") && r.contains(needle),
                "{path}: {r}"
            );
        }
        assert!(
            req(addr, "POST", "/api/items", "", "{}")
                .await
                .starts_with("HTTP/1.1 201")
        );
        task.abort();
    }

    #[tokio::test]
    async fn escape_counter_counts_hits() {
        let (addr, task) = serve("127.0.0.1:0").await.unwrap();
        assert!(
            req(addr, "GET", "/escape/count", "", "")
                .await
                .contains(r#""count":0"#)
        );
        let r = req(addr, "GET", "/escape/redirect?port=4321", "", "").await;
        assert!(r.starts_with("HTTP/1.1 302"));
        assert!(r.contains("Location: http://localhost:4321/escape/hit?via=redirect"));
        req(addr, "GET", "/escape/hit?via=fetch<script>", "", "").await;
        let c = req(addr, "GET", "/escape/count", "", "").await;
        assert!(
            c.contains(r#""count":1"#) && c.contains(r#""via":["fetchscript"]"#),
            "{c}"
        );
        req(addr, "GET", "/escape/reset", "", "").await;
        assert!(
            req(addr, "GET", "/escape/count", "", "")
                .await
                .contains(r#""count":0"#)
        );
        task.abort();
    }

    #[test]
    fn websocket_accept_matches_rfc_6455() {
        assert_eq!(
            ws_accept("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    async fn ws_connect(addr: SocketAddr, path: &str) -> tokio::net::TcpStream {
        let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
        s.write_all(
            format!("GET {path} HTTP/1.1\r\nHost: x\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n")
                .as_bytes(),
        )
        .await
        .unwrap();
        let mut head = Vec::new();
        let mut b = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            s.read_exact(&mut b).await.unwrap();
            head.push(b[0]);
        }
        let head = String::from_utf8(head).unwrap();
        assert!(head.starts_with("HTTP/1.1 101"), "{head}");
        assert!(head.contains("s3pPLMBiTxaQ9kYGzzhZRbK+xOo="));
        s
    }

    fn masked_text(payload: &[u8]) -> Vec<u8> {
        let key = [1u8, 2, 3, 4];
        let mut f = vec![0x81, 0x80 | payload.len() as u8];
        f.extend_from_slice(&key);
        f.extend(payload.iter().enumerate().map(|(i, b)| b ^ key[i % 4]));
        f
    }

    #[tokio::test]
    async fn blazor_circuit_handshake_and_drop() {
        let (addr, _t) = serve("127.0.0.1:0").await.unwrap();
        let page = req(addr, "GET", "/blazor", "", "").await;
        assert!(page.contains("components-reconnect-modal") && page.contains("/_blazor"));

        let mut s = ws_connect(addr, "/_blazor?id=fixture").await;
        s.write_all(&masked_text(b"{\"protocol\":\"json\",\"version\":1}\x1e"))
            .await
            .unwrap();
        let (op, p) = ws_read(&mut s).await.unwrap();
        assert_eq!((op, p.as_slice()), (1, b"{}\x1e".as_slice()));

        let mut s = ws_connect(addr, "/_blazor?id=fixture&drop=50").await;
        s.write_all(&masked_text(b"{\"protocol\":\"json\",\"version\":1}\x1e"))
            .await
            .unwrap();
        assert_eq!(ws_read(&mut s).await.unwrap().0, 1);
        let (op, p) = ws_read(&mut s).await.unwrap();
        assert_eq!((op, p), (8, 1011u16.to_be_bytes().to_vec()));

        let mut s = ws_connect(addr, "/_blazor?id=fixture&stall=1").await;
        s.write_all(&masked_text(b"{\"protocol\":\"json\",\"version\":1}\x1e"))
            .await
            .unwrap();
        let r = tokio::time::timeout(Duration::from_millis(150), ws_read(&mut s)).await;
        assert!(r.is_err(), "stalled circuit must not answer");
    }

    #[tokio::test]
    async fn idle_timeout_ends_the_session() {
        let (addr, task) = serve_with(
            "127.0.0.1:0",
            FixtureConfig {
                idle_timeout: Duration::from_millis(300),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let sid = sid_of(&req(addr, "POST", "/api/login", "", "username=t").await);
        assert!(
            req(addr, "GET", "/app", &sid, "")
                .await
                .contains("Record search")
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(
            req(addr, "GET", "/app", &sid, "")
                .await
                .starts_with("HTTP/1.1 302")
        );
        task.abort();
    }
}
