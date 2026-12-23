//! The demo sites server: static pages under `demo-sites/` plus a few small endpoints, for
//! baselines (memory, which browsers handle which kinds of page) on sites that get harder to
//! drive level by level. Everything it serves is made up.
//!
//! | Path | What |
//! |---|---|
//! | `/`, `/l1-static/`, `/l2-dynamic/`, `/l3-spa/`, `/l5-canvas/`, `/l6-heavy/` | files under the root folder |
//! | `POST /l1-static/submit` | the contact form's answer page |
//! | `/l3-spa/*` | any path without a file falls back to the app's `index.html` (client routing) |
//! | `/l4-blazor-wasm/*` | the published Blazor WebAssembly app (`--wasm DIR`), same fallback |
//! | `/api/items?page=&count=&delay=` | made-up orders as JSON (`delay` in ms, at most 10 s) |
//! | `/api/health` | `ok` |
//! | `/api/records?page=&size=&sort=&dir=&q=&region=&status=&all=1` | 5,000 seeded records, filtered, sorted and paged on the server (`all=1`: every match, the source of truth) |
//! | `/api/sales` | monthly made-up sales for the charts |
//! | `/api/files` | every download with its saved name, type, size and SHA-1, and the rows the report files hold |
//! | `/download/<name>` | the downloads: PDF, CSV, XLSX, DOCX, ZIP, PNG, a non-ASCII name and a 20 MB file |
//! | `POST /api/upload` | multipart upload: each file's name, type, size and SHA-1 |
//! | `POST /api/register` | server-side form checks (taken user names) |
//! | `/api/session/login`, `me`, `extend`, `logout` | sign-in with a session that runs out (`ttl` seconds) |
//! | `/api/slow?ms=`, `/api/flaky?key=&fail=`, `/api/fail?code=` | slow, sometimes failing and always failing endpoints |
//! | `/ws/ticker` | a WebSocket that sends a made-up price every 250 ms and echoes what it gets |
//! | `/error/403`, `/error/500`, any unknown path | error pages with their real status codes |
//! | `/baseline/v1.0/`, `/baseline/v1.1/` | the same small app before and after a release, side by side (see `demo-sites/baseline/CHANGES.md`) |
//! | `/shifter/?level=&seed=&every=` | the shape-shifter page: one word to click among buttons whose look keeps changing, for timing screen reading (OCR) |
//! | `/order-desk/*` | that app at one address, in the version `--order-desk` picks (`v1.0` by default), so a suite recorded on 1.0 runs unchanged against 1.1 |
//!
//! Blazor Server needs its own .NET process; see `docs/demo-sites.md`.
//!
//! ```no_run
//! # async fn run() -> anyhow::Result<()> {
//! let cfg = pneumatic::demo::DemoConfig::new("demo-sites");
//! let (addr, _task) = pneumatic::demo::serve("127.0.0.1:0", cfg).await?;
//! println!("demo sites at http://{addr}/");
//! # Ok(()) }
//! ```

use std::net::SocketAddr;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

mod data;
mod files;
mod live;

pub use data::{RECORD_TOTAL, Record, RecordQuery, records, sales};
pub use files::{DemoFile, FILES, LARGE_BYTES, LETTER, file, manifest, report_rows};
pub use live::{DemoState, Req, multipart};

use anyhow::Result;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

/// Where the demo server finds its files.
#[derive(Debug, Clone)]
pub struct DemoConfig {
    /// the `demo-sites` folder
    pub root: PathBuf,
    /// the published Blazor WebAssembly app's `wwwroot` (`dotnet publish` output), served
    /// under `/l4-blazor-wasm/`
    pub wasm: Option<PathBuf>,
    /// sign-in sessions and retry counters
    pub state: Arc<DemoState>,
    /// which version of the baseline app `/order-desk/` serves (`v1.0` or `v1.1`)
    pub order_desk: String,
}

impl DemoConfig {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            wasm: None,
            state: Arc::new(DemoState::default()),
            order_desk: "v1.0".into(),
        }
    }
    pub fn wasm(mut self, dir: impl Into<PathBuf>) -> Self {
        self.wasm = Some(dir.into());
        self
    }
    /// Serve this version of the baseline app at `/order-desk/` (`v1.0` or `v1.1`).
    pub fn order_desk(mut self, version: impl Into<String>) -> Self {
        self.order_desk = version.into();
        self
    }
}

/// One answer: status line, content type, extra header lines, body.
#[derive(Debug, Clone, PartialEq)]
pub struct DemoResponse {
    pub status: &'static str,
    pub content_type: &'static str,
    pub headers: String,
    pub body: Vec<u8>,
    /// wait this long before answering (`/api/items?delay=`)
    pub delay: Duration,
}

impl DemoResponse {
    fn new(status: &'static str, content_type: &'static str, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status,
            content_type,
            headers: String::new(),
            body: body.into(),
            delay: Duration::ZERO,
        }
    }
    fn not_found(what: &str) -> Self {
        Self::new(
            "404 Not Found",
            "text/html; charset=utf-8",
            format!(
                "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>Not found</title></head>\
                 <body><h1 id=\"error-title\">Not found</h1><p id=\"error-message\">{}</p></body></html>",
                escape_html(what)
            ),
        )
    }
}

/// Start the demo server on `addr` (`127.0.0.1:0` for a free port).
pub async fn serve(addr: &str, cfg: DemoConfig) -> Result<(SocketAddr, JoinHandle<()>)> {
    let listener = TcpListener::bind(addr).await?;
    let local = listener.local_addr()?;
    let cfg = Arc::new(cfg);
    let task = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                continue;
            };
            let cfg = cfg.clone();
            tokio::spawn(async move {
                let Some((head, body)) = read_request(&mut sock).await else {
                    return;
                };
                let mut first = head.split_whitespace();
                let method = first.next().unwrap_or("").to_string();
                let path = first.next().unwrap_or("").to_string();
                let (p, q) = path.split_once('?').unwrap_or((&path, ""));
                let req = Req {
                    method: &method,
                    path: p,
                    query: q,
                    headers: &head,
                    body: &body,
                };
                if p == "/ws/ticker" {
                    if let Some(key) = req.header("sec-websocket-key") {
                        live::ticker(sock, &key).await;
                    }
                    return;
                }
                let r = route_req(&cfg, &req);
                if !r.delay.is_zero() {
                    tokio::time::sleep(r.delay).await;
                }
                let head = format!(
                    "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\nServer: pneumatic-demo\r\n{}\r\n",
                    r.status,
                    r.content_type,
                    r.body.len(),
                    r.headers
                );
                let _ = sock.write_all(head.as_bytes()).await;
                if method != "HEAD" {
                    let _ = sock.write_all(&r.body).await;
                }
                let _ = sock.shutdown().await;
            });
        }
    });
    Ok((local, task))
}

async fn read_request(sock: &mut tokio::net::TcpStream) -> Option<(String, Vec<u8>)> {
    let mut buf = vec![0u8; 16384];
    let mut n = 0;
    let head_end = loop {
        match sock.read(&mut buf[n..]).await {
            Ok(0) | Err(_) => return None,
            Ok(k) => n += k,
        }
        if let Some(p) = buf[..n].windows(4).position(|w| w == b"\r\n\r\n") {
            break p + 4;
        }
        if n == buf.len() {
            return None;
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let len = head
        .lines()
        .skip(1)
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.trim()
                .eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse::<usize>().ok())?
        })
        .unwrap_or(0)
        .min(MAX_BODY);
    if buf.len() < head_end + len {
        buf.resize(head_end + len, 0);
    }
    while n < head_end + len {
        match sock.read(&mut buf[n..head_end + len]).await {
            Ok(0) | Err(_) => break,
            Ok(k) => n += k,
        }
    }
    let body = buf[head_end..n.min(head_end + len)].to_vec();
    Some((head, body))
}

/// Largest request body read (uploads).
const MAX_BODY: usize = 16 * 1024 * 1024;

/// Answer one request (no network: the server calls this, and so do the tests).
pub fn route(cfg: &DemoConfig, method: &str, path: &str, body: &str) -> DemoResponse {
    let (p, q) = path.split_once('?').unwrap_or((path, ""));
    route_req(
        cfg,
        &Req {
            method,
            path: p,
            query: q,
            headers: "",
            body: body.as_bytes(),
        },
    )
}

/// Answer one request with its headers (cookies, content type).
pub fn route_req(cfg: &DemoConfig, r: &Req) -> DemoResponse {
    let p = percent_decode(r.path);
    let body = String::from_utf8_lossy(r.body);
    let json_answer = |(status, v, headers): live::JsonAnswer| {
        let mut out = DemoResponse::new(status, "application/json", v.to_string());
        out.headers = headers;
        out
    };
    match (r.method, p.as_str()) {
        ("GET" | "HEAD", "/api/health") => DemoResponse::new("200 OK", "text/plain", "ok"),
        ("GET" | "HEAD", "/api/items") => items(r.query),
        ("GET" | "HEAD", "/api/records") => DemoResponse::new(
            "200 OK",
            "application/json",
            data::records_json(&RecordQuery::parse(r.query)).to_string(),
        ),
        ("GET" | "HEAD", "/api/sales") => {
            DemoResponse::new("200 OK", "application/json", sales().to_string())
        }
        ("GET" | "HEAD", "/api/files") => {
            DemoResponse::new("200 OK", "application/json", manifest().to_string())
        }
        ("GET" | "HEAD", f) if f.starts_with("/download/") => match files::file(&f[10..]) {
            Some(file) => {
                let mut out = DemoResponse::new("200 OK", file.content_type, file.bytes);
                out.headers = format!(
                    "Content-Disposition: {}\r\n",
                    files::disposition(file.save_as)
                );
                out
            }
            None => DemoResponse::not_found(&format!("No file at {f}.")),
        },
        ("POST", "/api/upload") => json_answer(live::upload(r)),
        ("POST", "/api/register") => json_answer(live::register(r)),
        (_, s) if s.starts_with("/api/session/") => {
            json_answer(cfg.state.session_api(r, &s["/api/session/".len()..]))
        }
        ("GET" | "HEAD", "/api/slow") => {
            let ms: u64 = r.param("ms").parse().unwrap_or(2000);
            let mut out = DemoResponse::new(
                "200 OK",
                "application/json",
                json!({"ok": true, "waited_ms": ms.min(10_000)}).to_string(),
            );
            out.delay = Duration::from_millis(ms.min(10_000));
            out
        }
        ("GET" | "HEAD", "/api/flaky") => json_answer(cfg.state.flaky(r)),
        ("GET" | "HEAD", "/api/fail") => {
            let status = match r.param("code").as_str() {
                "400" => "400 Bad Request",
                "403" => "403 Forbidden",
                "404" => "404 Not Found",
                "502" => "502 Bad Gateway",
                "503" => "503 Service Unavailable",
                _ => "500 Internal Server Error",
            };
            DemoResponse::new(
                status,
                "application/json",
                json!({"error": "Something went wrong on the server.", "ref": "ERR-DEMO-1"})
                    .to_string(),
            )
        }
        ("GET" | "HEAD", "/error/403") => {
            error_page("403 Forbidden", "You do not have access to this page.")
        }
        ("GET" | "HEAD", "/error/500") => error_page(
            "500 Internal Server Error",
            "Something went wrong. Reference ERR-DEMO-1.",
        ),
        ("POST", "/l1-static/submit") => form_answer(&body),
        ("GET" | "HEAD", _) => {
            if let Some(rest) = p.strip_prefix("/l4-blazor-wasm") {
                return match &cfg.wasm {
                    Some(dir) => static_file(dir, rest, true),
                    None => DemoResponse::not_found(
                        "The Blazor WebAssembly demo is not published. Run dotnet publish \
                         demo-sites/l4-blazor-wasm -c Release -o target/demo-wasm, then start \
                         the demo server with --wasm target/demo-wasm/wwwroot.",
                    ),
                };
            }
            if let Some(rest) = p.strip_prefix("/order-desk") {
                if !rest.is_empty() && !rest.starts_with('/') {
                    return DemoResponse::not_found(&format!("No file at {p}."));
                }
                if rest.is_empty() {
                    let mut r = DemoResponse::new("301 Moved Permanently", "text/plain", "");
                    r.headers = "Location: /order-desk/\r\n".into();
                    return r;
                }
                let Some(ver) = ORDER_DESK_VERSIONS.iter().find(|v| **v == cfg.order_desk) else {
                    return DemoResponse::not_found("Unknown order desk version.");
                };
                return static_file(&cfg.root.join("baseline").join(ver), rest, false);
            }
            let spa = p == "/l3-spa" || p.starts_with("/l3-spa/");
            let mut r = static_file(&cfg.root, &p, false);
            if spa && r.status.starts_with("404") && extension(&p).is_none() {
                r = static_file(&cfg.root, "/l3-spa/index.html", false);
            }
            r
        }
        _ => DemoResponse::new("405 Method Not Allowed", "text/plain", "method not allowed"),
    }
}

/// The versions of the baseline app under `demo-sites/baseline/`.
pub const ORDER_DESK_VERSIONS: [&str; 2] = ["v1.0", "v1.1"];

fn error_page(status: &'static str, msg: &str) -> DemoResponse {
    let code = &status[..3];
    DemoResponse::new(
        status,
        "text/html; charset=utf-8",
        format!(
            "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>Error {code}</title>\
             <link rel=\"stylesheet\" href=\"/shared.css\"></head><body><main><div class=\"card\">\
             <h1 id=\"error-title\">Error {code}</h1><p id=\"error-message\">{}</p>\
             <p><a id=\"error-home\" href=\"/\">Back to the demo sites</a></p></div></main></body></html>",
            escape_html(msg)
        ),
    )
}

/// A file under `root`; a folder gives its `index.html`. With `spa`, a missing path without a
/// file extension gives `root/index.html` (client-side routing).
fn static_file(root: &Path, url_path: &str, spa: bool) -> DemoResponse {
    let Some(rel) = safe_relative(url_path) else {
        return DemoResponse::not_found("That path is outside the demo sites.");
    };
    let mut file = root.join(&rel);
    if file.is_dir() {
        if !url_path.is_empty() && !url_path.ends_with('/') {
            // `/l1-static` -> `/l1-static/`, so relative links resolve inside the folder
            let mut r = DemoResponse::new("301 Moved Permanently", "text/plain", "");
            r.headers = format!("Location: {url_path}/\r\n");
            return r;
        }
        file = file.join("index.html");
    }
    match std::fs::read(&file) {
        Ok(bytes) => DemoResponse::new("200 OK", content_type(&file), bytes),
        Err(_) if spa && extension(url_path).is_none() => {
            match std::fs::read(root.join("index.html")) {
                Ok(bytes) => DemoResponse::new("200 OK", "text/html; charset=utf-8", bytes),
                Err(_) => DemoResponse::not_found("No index.html in the app folder."),
            }
        }
        Err(_) => DemoResponse::not_found(&format!("No file at {url_path}.")),
    }
}

/// The path below the root, or None when it climbs out (`..`) or names a drive or root.
fn safe_relative(url_path: &str) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for part in url_path.split('/').filter(|s| !s.is_empty()) {
        if part.contains('\\') || part.contains(':') || part.contains('\0') {
            return None;
        }
        match Path::new(part).components().next() {
            Some(Component::Normal(c)) => out.push(c),
            Some(Component::CurDir) => {}
            _ => return None,
        }
    }
    Some(out)
}

fn extension(url_path: &str) -> Option<&str> {
    let last = url_path.rsplit('/').next()?;
    let (_, ext) = last.rsplit_once('.')?;
    (!ext.is_empty()).then_some(ext)
}

/// Content type by file extension (what Blazor WebAssembly needs included).
pub fn content_type(file: &Path) -> &'static str {
    let ext = file
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "json" | "map" => "application/json",
        "wasm" => "application/wasm",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "pdf" => "application/pdf",
        "csv" => "text/csv; charset=utf-8",
        "md" => "text/markdown; charset=utf-8",
        "ico" => "image/x-icon",
        "txt" => "text/plain; charset=utf-8",
        "woff2" => "font/woff2",
        "webmanifest" => "application/manifest+json",
        _ => "application/octet-stream",
    }
}

const CUSTOMERS: [&str; 10] = [
    "Bluebird Bakery",
    "Cedar Hardware",
    "Maple Books",
    "Harbor Florist",
    "Summit Cycles",
    "Willow Tea Room",
    "Lantern Toys",
    "Pebble Pottery",
    "Juniper Outfitters",
    "Copper Kettle",
];

/// The made-up orders `/api/items` pages through.
pub const ITEM_TOTAL: usize = 120;

fn items(q: &str) -> DemoResponse {
    let num = |k: &str, default: u64| {
        q.split('&')
            .find_map(|kv| kv.strip_prefix(&format!("{k}=")))
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(default)
    };
    let count = num("count", 10).clamp(1, 100) as usize;
    let page = num("page", 0) as usize;
    let delay = Duration::from_millis(num("delay", 0).min(10_000));
    let start = page.saturating_mul(count).min(ITEM_TOTAL);
    let end = (start + count).min(ITEM_TOTAL);
    let list: Vec<_> = (start..end)
        .map(|i| {
            let qty = (i * 7 % 12 + 1) as u64;
            let price = 4.25 + (i % 9) as f64;
            json!({
                "id": format!("ORD-{}", 1000 + i),
                "customer": CUSTOMERS[i % CUSTOMERS.len()],
                "qty": qty,
                "total": ((qty as f64 * price) * 100.0).round() / 100.0,
                "note": "",
            })
        })
        .collect();
    let body = json!({ "items": list, "total": ITEM_TOTAL, "page": page, "count": count });
    let mut r = DemoResponse::new("200 OK", "application/json", body.to_string());
    r.delay = delay;
    r
}

fn form_answer(body: &str) -> DemoResponse {
    let field = |k: &str| {
        body.split('&')
            .find_map(|kv| kv.strip_prefix(&format!("{k}=")))
            .map(|v| percent_decode(&v.replace('+', " ")))
            .unwrap_or_default()
    };
    let name = field("name");
    let topic = field("topic");
    let copy = field("copy") == "yes";
    let html = format!(
        "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>Level 1: Thanks</title>\
         <link rel=\"stylesheet\" href=\"/shared.css\"></head><body><header class=\"site\"><strong>Level 1</strong>\
         <nav><a id=\"nav-home\" href=\"/l1-static/index.html\">Home</a></nav></header><main><div class=\"card\">\
         <h1 id=\"thanks\">Thanks, {}</h1><p id=\"summary\">We got your message about: {}.</p>\
         <p id=\"copy\">{}</p></div></main></body></html>",
        escape_html(if name.trim().is_empty() {
            "there"
        } else {
            name.trim()
        }),
        escape_html(&topic),
        if copy {
            "A copy is on its way."
        } else {
            "No copy requested."
        }
    );
    DemoResponse::new("200 OK", "text/html; charset=utf-8", html)
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Some(v) = std::str::from_utf8(&b[i + 1..i + 3])
                .ok()
                .and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> DemoConfig {
        DemoConfig::new(concat!(env!("CARGO_MANIFEST_DIR"), "/demo-sites"))
    }

    #[test]
    fn serves_the_pages() {
        let r = route(&cfg(), "GET", "/", "");
        assert_eq!(r.status, "200 OK");
        assert!(String::from_utf8_lossy(&r.body).contains("Demo sites, easy to hard"));
        let r = route(&cfg(), "GET", "/l1-static/catalog.html", "");
        assert_eq!(r.content_type, "text/html; charset=utf-8");
        let r = route(&cfg(), "GET", "/l2-dynamic/app.js", "");
        assert_eq!(r.content_type, "text/javascript; charset=utf-8");
        let r = route(&cfg(), "GET", "/l1-static", "");
        assert!(r.status.starts_with("301"), "{}", r.status);
        assert!(r.headers.contains("Location: /l1-static/"));
    }

    #[test]
    fn refuses_paths_outside_the_root() {
        for p in [
            "/../Cargo.toml",
            "/l1-static/../../Cargo.toml",
            "/%2e%2e/Cargo.toml",
            "/l1-static/..%2f..%2fCargo.toml",
            "/C:/Windows/win.ini",
            "/l1-static\\..\\..\\Cargo.toml",
        ] {
            let r = route(&cfg(), "GET", p, "");
            assert!(r.status.starts_with("404"), "{p}: {}", r.status);
        }
    }

    #[test]
    fn single_page_app_routes_fall_back_to_its_page() {
        let r = route(&cfg(), "GET", "/l3-spa/orders/ORD-1003/edit", "");
        assert_eq!(r.status, "200 OK");
        assert!(String::from_utf8_lossy(&r.body).contains("/l3-spa/app.js"));
        // a missing file with an extension stays a 404
        let r = route(&cfg(), "GET", "/l3-spa/missing.js", "");
        assert!(r.status.starts_with("404"));
    }

    #[test]
    fn blazor_wasm_needs_a_publish_folder() {
        let r = route(&cfg(), "GET", "/l4-blazor-wasm/", "");
        assert!(r.status.starts_with("404"));
        assert!(String::from_utf8_lossy(&r.body).contains("dotnet publish"));
        let dir = std::env::temp_dir().join(format!("pneumatic-demo-wasm-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("_framework")).unwrap();
        std::fs::write(dir.join("index.html"), "<base href=\"/l4-blazor-wasm/\">").unwrap();
        std::fs::write(dir.join("_framework/dotnet.native.wasm"), b"\0asm").unwrap();
        let c = cfg().wasm(&dir);
        let r = route(
            &c,
            "GET",
            "/l4-blazor-wasm/_framework/dotnet.native.wasm",
            "",
        );
        assert_eq!(r.content_type, "application/wasm");
        let r = route(&c, "GET", "/l4-blazor-wasm/orders", "");
        assert_eq!(r.status, "200 OK");
        assert!(String::from_utf8_lossy(&r.body).contains("base href"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn items_page_and_delay() {
        let r = route(&cfg(), "GET", "/api/items?page=1&count=10&delay=800", "");
        assert_eq!(r.delay, Duration::from_millis(800));
        let v: serde_json::Value = serde_json::from_slice(&r.body).unwrap();
        assert_eq!(v["items"].as_array().unwrap().len(), 10);
        assert_eq!(v["items"][0]["id"], "ORD-1010");
        assert_eq!(v["total"], ITEM_TOTAL);
        let r = route(&cfg(), "GET", "/api/items?delay=999999&page=99", "");
        assert_eq!(r.delay, Duration::from_secs(10));
        let v: serde_json::Value = serde_json::from_slice(&r.body).unwrap();
        assert!(v["items"].as_array().unwrap().is_empty());
    }

    #[test]
    fn form_answer_escapes_what_was_typed() {
        let r = route(
            &cfg(),
            "POST",
            "/l1-static/submit",
            "name=Avery+%3Cb%3EX%3C%2Fb%3E&topic=order&message=hi&copy=yes",
        );
        let html = String::from_utf8_lossy(&r.body);
        assert!(
            html.contains("Thanks, Avery &lt;b&gt;X&lt;/b&gt;"),
            "{html}"
        );
        assert!(html.contains("A copy is on its way."));
        assert_eq!(
            route(&cfg(), "PUT", "/l1-static/submit", "").status,
            "405 Method Not Allowed"
        );
    }

    #[test]
    fn records_files_and_errors() {
        let r = route(
            &cfg(),
            "GET",
            "/api/records?region=East&size=5&sort=amount",
            "",
        );
        let v: serde_json::Value = serde_json::from_slice(&r.body).unwrap();
        assert_eq!(v["rows"].as_array().unwrap().len(), 5);
        assert_eq!(v["rows"][0]["region"], "East");
        let r = route(&cfg(), "GET", "/download/notes.txt", "");
        assert!(
            r.headers.contains("filename*=UTF-8''R%C3%A9sum%C3%A9"),
            "{}",
            r.headers
        );
        assert_eq!(r.content_type, "text/plain; charset=utf-8");
        let m: serde_json::Value =
            serde_json::from_slice(&route(&cfg(), "GET", "/api/files", "").body).unwrap();
        let csv = m["files"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["url"] == "/download/orders.csv")
            .unwrap();
        let body = route(&cfg(), "GET", "/download/orders.csv", "").body;
        assert_eq!(csv["size"], body.len());
        assert_eq!(csv["sha1"], files::sha1_hex(&body));
        assert_eq!(
            route(&cfg(), "GET", "/error/500", "").status,
            "500 Internal Server Error"
        );
        assert_eq!(
            route(&cfg(), "GET", "/api/fail?code=503", "").status,
            "503 Service Unavailable"
        );
        assert_eq!(
            route(&cfg(), "GET", "/api/slow?ms=1500", "").delay,
            Duration::from_millis(1500)
        );
        let r = route(&cfg(), "GET", "/no/such/page", "");
        assert!(r.status.starts_with("404"));
        assert!(String::from_utf8_lossy(&r.body).contains("error-title"));
    }

    #[test]
    fn order_desk_serves_the_chosen_version() {
        let old = route(&cfg(), "GET", "/order-desk/", "");
        assert!(String::from_utf8_lossy(&old.body).contains("Order desk 1.0"));
        let new = route(&cfg().order_desk("v1.1"), "GET", "/order-desk/new.html", "");
        assert!(String::from_utf8_lossy(&new.body).contains("Client name"));
        assert!(
            route(&cfg(), "GET", "/order-desk", "")
                .status
                .starts_with("301")
        );
        assert!(
            route(&cfg(), "GET", "/order-deskx", "")
                .status
                .starts_with("404")
        );
        assert!(
            route(&cfg().order_desk("v9"), "GET", "/order-desk/", "")
                .status
                .starts_with("404")
        );
        assert!(
            route(&cfg(), "GET", "/order-desk/../../Cargo.toml", "")
                .status
                .starts_with("404")
        );
        // only 1.1 has the review step
        assert!(
            route(&cfg(), "GET", "/order-desk/review.html", "")
                .status
                .starts_with("404")
        );
        let review = route(
            &cfg().order_desk("v1.1"),
            "GET",
            "/order-desk/review.html",
            "",
        );
        assert!(review.status.starts_with("200"));
    }

    #[test]
    fn every_page_folder_has_an_index() {
        for dir in [
            "modals",
            "data",
            "graphics",
            "files",
            "forms",
            "ux",
            "live",
            "baseline/v1.0",
            "baseline/v1.1",
        ] {
            let r = route(&cfg(), "GET", &format!("/{dir}/"), "");
            assert_eq!(r.status, "200 OK", "{dir}");
        }
    }

    #[tokio::test]
    async fn uploads_and_sessions_over_http() {
        let (addr, task) = serve("127.0.0.1:0", cfg()).await.unwrap();
        let send = |raw: Vec<u8>| async move {
            let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
            s.write_all(&raw).await.unwrap();
            let mut out = Vec::new();
            s.read_to_end(&mut out).await.unwrap();
            String::from_utf8_lossy(&out).to_string()
        };
        // a 1 MB upload: bigger than the first read buffer
        let data = vec![b'x'; 1 << 20];
        let mut body = b"--B\r\nContent-Disposition: form-data; name=\"f\"; filename=\"big.txt\"\r\nContent-Type: text/plain\r\n\r\n".to_vec();
        body.extend_from_slice(&data);
        body.extend_from_slice(b"\r\n--B--\r\n");
        let mut raw = format!(
            "POST /api/upload HTTP/1.1\r\nHost: x\r\nContent-Type: multipart/form-data; boundary=B\r\nContent-Length: {}\r\n\r\n",
            body.len()
        )
        .into_bytes();
        raw.extend_from_slice(&body);
        let out = send(raw).await;
        assert!(out.contains(&format!("\"size\":{}", data.len())), "{out}");
        assert!(out.contains(&files::sha1_hex(&data)));
        let login = br#"{"user":"demo","pass":"demo-pass","ttl":30}"#;
        let raw = format!(
            "POST /api/session/login HTTP/1.1\r\nHost: x\r\nContent-Length: {}\r\n\r\n{}",
            login.len(),
            String::from_utf8_lossy(login)
        );
        let out = send(raw.into_bytes()).await;
        let sid = out
            .split("demo_sid=")
            .nth(1)
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();
        let out = send(
            format!("GET /api/session/me HTTP/1.1\r\nCookie: demo_sid={sid}\r\n\r\n").into_bytes(),
        )
        .await;
        assert!(out.starts_with("HTTP/1.1 200 OK"), "{out}");
        task.abort();
    }

    #[tokio::test]
    async fn websocket_ticker_sends_and_echoes() {
        let (addr, task) = serve("127.0.0.1:0", cfg()).await.unwrap();
        let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
        s.write_all(b"GET /ws/ticker HTTP/1.1\r\nHost: x\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n").await.unwrap();
        let mut buf = vec![0u8; 4096];
        let mut got = Vec::new();
        while !String::from_utf8_lossy(&got).contains("\"seq\":1") {
            let n = s.read(&mut buf).await.unwrap();
            assert!(n > 0);
            got.extend_from_slice(&buf[..n]);
        }
        let text = String::from_utf8_lossy(&got).to_string();
        assert!(text.contains("s3pPLMBiTxaQ9kYGzzhZRbK+xOo="), "{text}");
        // a masked "ping" from the client
        let mask = [1u8, 2, 3, 4];
        let mut f = vec![0x81, 0x80 | 4];
        f.extend_from_slice(&mask);
        f.extend(b"ping".iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
        s.write_all(&f).await.unwrap();
        let mut got = Vec::new();
        while !String::from_utf8_lossy(&got).contains("pong") {
            let n = s.read(&mut buf).await.unwrap();
            assert!(n > 0);
            got.extend_from_slice(&buf[..n]);
        }
        task.abort();
    }

    #[tokio::test]
    async fn serves_over_http() {
        let (addr, task) = serve("127.0.0.1:0", cfg()).await.unwrap();
        let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
        s.write_all(b"GET /api/health HTTP/1.1\r\nHost: x\r\n\r\n")
            .await
            .unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).await.unwrap();
        assert!(out.starts_with("HTTP/1.1 200 OK"), "{out}");
        assert!(out.ends_with("ok"));
        task.abort();
    }
}
