//! A fault-injecting TCP proxy, for breaking the link between the app and SQL Server (or
//! between the browser and the web server) on purpose, in the way of Toxiproxy.
//!
//! Point the app's connection string at the proxy (`Server=tcp:apphost,14330`) and the proxy
//! at the real server (`sql01:1433`). With no fault set it passes bytes straight through. A
//! [`ProxyFault`] then breaks it:
//!
//! | Fault | What the app sees |
//! |---|---|
//! | `cut` | every open connection is reset at once (a failed-over or restarted server, a killed session); new ones work |
//! | `refuse` | open connections are reset and new ones are closed as soon as they arrive (server down, port closed) |
//! | `blackhole` | connections stay open but no byte moves (a dead link or a firewall dropping packets): the app only notices through its own timeouts |
//! | `latency` | each chunk waits `latency` ± `jitter` in each direction (a slow WAN link) |
//! | `loss` | `percent` of chunks wait for a retransmission timeout (200 ms, doubling up to 3.2 s while losses repeat) |
//!
//! TCP never shows packet loss to the application: the kernel resends what was lost, and the
//! app sees stalls. `loss` reproduces those stalls. To drop real packets use an OS tool
//! (clumsy on Windows, `tc netem` on Linux) through a `command` fault.
//!
//! Run it inside a drill (the drill file's `proxies`), or on its own with a control port the
//! drill talks to (`pneumatic-drill proxy --listen 0.0.0.0:14330 --upstream sql01:1433 --control
//! 127.0.0.1:14339`). The control port speaks plain HTTP: `GET /status`, `POST /fault` with a
//! [`FaultRequest`] as JSON, `POST /clear`. It has no TLS; keep it on loopback or a test
//! network, and set a token (`Authorization: Bearer ...`) when it listens on anything else.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, watch};
use tokio::task::JoinHandle;

use crate::dbcheck::Dur;

/// One way of breaking the link. See the module docs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProxyFault {
    Cut,
    Refuse,
    Blackhole,
    Latency {
        latency: Dur,
        #[serde(default = "zero")]
        jitter: Dur,
    },
    Loss {
        percent: f64,
    },
}

fn zero() -> Dur {
    Dur(Duration::ZERO)
}

impl ProxyFault {
    /// `latency 800ms ± 200ms`
    pub fn describe(&self) -> String {
        match self {
            Self::Cut => "cut every connection".into(),
            Self::Refuse => "refuse connections".into(),
            Self::Blackhole => "blackhole (connections open, nothing moves)".into(),
            Self::Latency { latency, jitter } if jitter.0.is_zero() => {
                format!("latency {}", crate::dbcheck::fmt_duration(latency.0))
            }
            Self::Latency { latency, jitter } => format!(
                "latency {} ± {}",
                crate::dbcheck::fmt_duration(latency.0),
                crate::dbcheck::fmt_duration(jitter.0)
            ),
            Self::Loss { percent } => format!("{percent}% loss"),
        }
    }

    /// One-shot faults act once; the others last until cleared or their time is up.
    pub fn is_one_shot(&self) -> bool {
        matches!(self, Self::Cut)
    }

    fn check(&self) -> Result<()> {
        match self {
            Self::Loss { percent } if !(0.0..=100.0).contains(percent) => {
                bail!("loss percent must be between 0 and 100")
            }
            Self::Latency { latency, jitter } if jitter.0 > latency.0 => {
                bail!("jitter must not be more than the latency")
            }
            _ => Ok(()),
        }
    }
}

/// A fault and how long it lasts (`for`; none: until cleared).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FaultRequest {
    #[serde(flatten)]
    pub fault: ProxyFault,
    #[serde(default, rename = "for", skip_serializing_if = "Option::is_none")]
    pub duration: Option<Dur>,
}

/// Counters, for the report and `GET /status`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProxyStatus {
    pub listen: String,
    pub upstream: String,
    pub connections: u64,
    pub active: u64,
    pub refused: u64,
    pub resets: u64,
    pub upstream_failures: u64,
    pub bytes_up: u64,
    pub bytes_down: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fault: Option<ProxyFault>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fault_left_ms: Option<u64>,
}

#[derive(Default)]
struct Counters {
    connections: AtomicU64,
    active: AtomicU64,
    refused: AtomicU64,
    resets: AtomicU64,
    upstream_failures: AtomicU64,
    bytes_up: AtomicU64,
    bytes_down: AtomicU64,
}

struct Shared {
    upstream: String,
    fault: Mutex<Option<(ProxyFault, Option<Instant>)>>,
    /// bumped to reset every open connection
    cut: watch::Sender<u64>,
    changed: Notify,
    n: Counters,
}

impl Shared {
    /// The fault in force, dropping one whose time is up.
    fn current(&self) -> Option<ProxyFault> {
        let mut g = self.fault.lock().unwrap();
        if let Some((_, Some(until))) = &*g
            && Instant::now() >= *until
        {
            *g = None;
            self.changed.notify_waiters();
        }
        g.as_ref().map(|(f, _)| f.clone())
    }
}

/// A running proxy. Dropping it stops listening; open connections end with it.
pub struct FaultProxy {
    addr: SocketAddr,
    shared: Arc<Shared>,
    task: JoinHandle<()>,
}

impl Drop for FaultProxy {
    fn drop(&mut self) {
        self.task.abort();
        self.shared.cut.send_modify(|n| *n += 1);
    }
}

impl FaultProxy {
    /// Listen on `listen` (`127.0.0.1:0` for a free port) and forward to `upstream`
    /// (`host:port`).
    pub async fn start(listen: &str, upstream: &str) -> Result<Self> {
        if !upstream.contains(':') {
            bail!("upstream {upstream:?} needs a port, as host:port");
        }
        let listener = TcpListener::bind(listen)
            .await
            .with_context(|| format!("listening on {listen}"))?;
        let addr = listener.local_addr()?;
        let (cut, _) = watch::channel(0u64);
        let shared = Arc::new(Shared {
            upstream: upstream.to_string(),
            fault: Mutex::new(None),
            cut,
            changed: Notify::new(),
            n: Counters::default(),
        });
        let s = shared.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((sock, _)) = listener.accept().await else {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                };
                s.n.connections.fetch_add(1, Ordering::Relaxed);
                if matches!(s.current(), Some(ProxyFault::Refuse)) {
                    s.n.refused.fetch_add(1, Ordering::Relaxed);
                    reset(sock);
                    continue;
                }
                tokio::spawn(serve_conn(sock, s.clone()));
            }
        });
        Ok(Self { addr, shared, task })
    }

    /// The address it listens on.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn upstream(&self) -> &str {
        &self.shared.upstream
    }

    /// Break the link. A `cut` acts at once and leaves nothing set; `refuse` also resets what
    /// is open. A new fault replaces the one in force.
    pub fn set(&self, req: &FaultRequest) -> Result<()> {
        req.fault.check()?;
        let resets = matches!(req.fault, ProxyFault::Cut | ProxyFault::Refuse);
        if !req.fault.is_one_shot() {
            let until = req.duration.map(|d| Instant::now() + d.0);
            *self.shared.fault.lock().unwrap() = Some((req.fault.clone(), until));
        }
        if resets {
            let open = self.shared.n.active.load(Ordering::Relaxed);
            self.shared.n.resets.fetch_add(open, Ordering::Relaxed);
            self.shared.cut.send_modify(|n| *n += 1);
        }
        self.shared.changed.notify_waiters();
        Ok(())
    }

    /// Back to passing everything through.
    pub fn clear(&self) {
        *self.shared.fault.lock().unwrap() = None;
        self.shared.changed.notify_waiters();
    }

    pub fn status(&self) -> ProxyStatus {
        let n = &self.shared.n;
        let fault = self.shared.current();
        let left = self
            .shared
            .fault
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|(_, u)| *u)
            .map(|u| u.saturating_duration_since(Instant::now()).as_millis() as u64);
        ProxyStatus {
            listen: self.addr.to_string(),
            upstream: self.shared.upstream.clone(),
            connections: n.connections.load(Ordering::Relaxed),
            active: n.active.load(Ordering::Relaxed),
            refused: n.refused.load(Ordering::Relaxed),
            resets: n.resets.load(Ordering::Relaxed),
            upstream_failures: n.upstream_failures.load(Ordering::Relaxed),
            bytes_up: n.bytes_up.load(Ordering::Relaxed),
            bytes_down: n.bytes_down.load(Ordering::Relaxed),
            fault,
            fault_left_ms: left,
        }
    }
}

/// Close with RST rather than FIN, as a crashed server or a cut cable looks to the client.
#[allow(deprecated)] // set_linger: tokio prefers set_zero_linger in newer releases
fn reset(sock: TcpStream) {
    let _ = sock.set_linger(Some(Duration::ZERO));
    drop(sock);
}

struct ActiveGuard<'a>(&'a AtomicU64);
impl Drop for ActiveGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

async fn serve_conn(mut client: TcpStream, s: Arc<Shared>) {
    s.n.active.fetch_add(1, Ordering::Relaxed);
    let _guard = ActiveGuard(&s.n.active);
    let mut cut = s.cut.subscribe();
    let up = tokio::select! {
        r = tokio::time::timeout(Duration::from_secs(15), TcpStream::connect(&s.upstream)) => r,
        _ = cut.changed() => { reset(client); return; }
    };
    let mut up = match up {
        Ok(Ok(u)) => u,
        _ => {
            s.n.upstream_failures.fetch_add(1, Ordering::Relaxed);
            reset(client);
            return;
        }
    };
    let _ = client.set_nodelay(true);
    let _ = up.set_nodelay(true);
    let seed = seed();
    let was_cut = {
        let (cr, cw) = client.split();
        let (ur, uw) = up.split();
        let both = async {
            tokio::join!(
                pump(cr, uw, &s, &s.n.bytes_up, seed),
                pump(ur, cw, &s, &s.n.bytes_down, seed ^ 0x9E37_79B9_7F4A_7C15)
            )
        };
        tokio::select! {
            _ = both => false,
            _ = cut.changed() => true,
        }
    };
    if was_cut {
        reset(client);
        reset(up);
    }
}

fn seed() -> u64 {
    static N: AtomicU64 = AtomicU64::new(1);
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(7);
    (t ^ N.fetch_add(0x2545_F491_4F6C_DD1D, Ordering::Relaxed)) | 1
}

/// xorshift64*: a uniform number in [0, 1)
fn next(state: &mut u64) -> f64 {
    let mut x = *state;
    x ^= x >> 12;
    x ^= x << 25;
    x ^= x >> 27;
    *state = x;
    (x.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11) as f64 / (1u64 << 53) as f64
}

/// Retransmission wait after `n` losses in a row: 200 ms, 400, 800, 1600, then 3.2 s.
pub fn retransmit_wait(n: u32) -> Duration {
    Duration::from_millis(200 << n.min(4))
}

async fn pump<R, W>(mut r: R, mut w: W, s: &Shared, bytes: &AtomicU64, mut rng: u64)
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut buf = vec![0u8; 16 * 1024];
    let mut losses = 0u32;
    loop {
        let n = match r.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        loop {
            match s.current() {
                Some(ProxyFault::Blackhole) => {
                    // hold the bytes until the fault changes (or its time is up)
                    let _ = tokio::time::timeout(Duration::from_millis(200), s.changed.notified())
                        .await;
                    continue;
                }
                Some(ProxyFault::Latency { latency, jitter }) => {
                    let j = jitter.0.as_secs_f64() * (next(&mut rng) * 2.0 - 1.0);
                    let wait = (latency.0.as_secs_f64() + j).max(0.0);
                    tokio::time::sleep(Duration::from_secs_f64(wait)).await;
                }
                Some(ProxyFault::Loss { percent }) => {
                    if next(&mut rng) * 100.0 < percent {
                        tokio::time::sleep(retransmit_wait(losses)).await;
                        losses += 1;
                    } else {
                        losses = 0;
                    }
                }
                _ => {}
            }
            break;
        }
        if w.write_all(&buf[..n]).await.is_err() {
            break;
        }
        bytes.fetch_add(n as u64, Ordering::Relaxed);
    }
    let _ = w.shutdown().await;
}

// ---------------------------------------------------------------------------------------------
// Control port
// ---------------------------------------------------------------------------------------------

/// The control token from an environment variable. An empty one would let everybody in.
pub fn token_from_env(var: &str) -> Result<String> {
    match std::env::var(var) {
        Ok(v) if !v.trim().is_empty() => Ok(v),
        Ok(_) => bail!("{var} is empty: it must hold the control token"),
        Err(_) => bail!("{var} is not set"),
    }
}

/// Serve the control API for `proxy` on `addr` until the task is aborted. With a `token`,
/// requests need `Authorization: Bearer <token>`; beyond this machine a token is required.
/// Requests a web page sends are refused.
pub async fn serve_control(
    addr: &str,
    proxy: Arc<FaultProxy>,
    token: Option<String>,
) -> Result<(SocketAddr, JoinHandle<()>)> {
    let listener = TcpListener::bind(addr)
        .await
        .with_context(|| format!("control port {addr}"))?;
    let local = listener.local_addr()?;
    let loopback = local.ip().is_loopback();
    if token.as_deref().is_some_and(|t| t.trim().is_empty()) {
        bail!("the control token is empty");
    }
    if !loopback && token.is_none() {
        bail!(
            "control port {addr} listens beyond this machine: it needs a token (it can break the link)"
        );
    }
    let task = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            };
            let proxy = proxy.clone();
            let token = token.clone();
            tokio::spawn(async move {
                let Ok(Ok((head, body))) =
                    tokio::time::timeout(Duration::from_secs(10), read_request(&mut sock)).await
                else {
                    return;
                };
                let (status, out) = handle(&proxy, token.as_deref(), loopback, &head, &body);
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{out}",
                    out.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.shutdown().await;
            });
        }
    });
    Ok((local, task))
}

fn handle(
    proxy: &FaultProxy,
    token: Option<&str>,
    loopback: bool,
    head: &str,
    body: &str,
) -> (String, String) {
    let err = |code: &str, msg: &str| {
        (
            code.to_string(),
            serde_json::json!({ "error": msg }).to_string(),
        )
    };
    let header = |name: &str| {
        head.lines().skip(1).find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.trim().eq_ignore_ascii_case(name).then(|| v.trim())
        })
    };
    // a page open on this machine can send requests here, also to a loopback port, and under
    // a name of its own that resolves to it
    if header("origin").is_some()
        || (loopback && !crate::webdriver::is_loopback_host(header("host").unwrap_or("")))
    {
        return err("403 Forbidden", "requests from web pages are refused");
    }
    if let Some(t) = token {
        let given = header("authorization").and_then(|v| v.strip_prefix("Bearer "));
        if given != Some(t) {
            return err("401 Unauthorized", "missing or wrong token");
        }
    }
    let mut first = head.split_whitespace();
    let method = first.next().unwrap_or("");
    let path = first.next().unwrap_or("");
    let ok = |p: &FaultProxy| {
        (
            "200 OK".to_string(),
            serde_json::to_string(&p.status()).unwrap_or_default(),
        )
    };
    match (method, path) {
        ("GET", "/status") => ok(proxy),
        ("POST", "/clear") => {
            proxy.clear();
            ok(proxy)
        }
        ("POST", "/fault") => match serde_json::from_str::<FaultRequest>(body) {
            Ok(req) => match proxy.set(&req) {
                Ok(()) => ok(proxy),
                Err(e) => err("400 Bad Request", &e.to_string()),
            },
            Err(e) => err("400 Bad Request", &e.to_string()),
        },
        _ => err(
            "404 Not Found",
            "use GET /status, POST /fault or POST /clear",
        ),
    }
}

async fn read_request(sock: &mut TcpStream) -> Result<(String, String)> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        let n = sock.read(&mut chunk).await?;
        if n == 0 {
            bail!("closed");
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break p + 4;
        }
        if buf.len() > 64 * 1024 {
            bail!("request head too large");
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let len = head
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.trim()
                .eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse::<usize>().ok())?
        })
        .unwrap_or(0)
        .min(64 * 1024);
    while buf.len() < head_end + len {
        let n = sock.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let body = String::from_utf8_lossy(&buf[head_end..buf.len().min(head_end + len)]).to_string();
    Ok((head, body))
}

/// Talk to a proxy's control port (`http://host:port`): `GET /status`, `POST /fault`,
/// `POST /clear`. Plain HTTP only.
pub async fn control(
    base: &str,
    method: &str,
    path: &str,
    body: Option<&str>,
    token: Option<&str>,
) -> Result<ProxyStatus> {
    let u = url::Url::parse(base).with_context(|| format!("control URL {base:?}"))?;
    if u.scheme() != "http" {
        bail!("the control URL must be http:// (got {base})");
    }
    let host = u.host_str().ok_or_else(|| anyhow!("no host in {base}"))?;
    let port = u.port_or_known_default().unwrap_or(80);
    let mut sock = tokio::time::timeout(
        Duration::from_secs(10),
        TcpStream::connect((host.trim_matches(['[', ']']), port)),
    )
    .await
    .map_err(|_| anyhow!("connecting to {base} timed out"))?
    .with_context(|| format!("connecting to {base}"))?;
    let body = body.unwrap_or("");
    let auth = token
        .map(|t| format!("Authorization: Bearer {t}\r\n"))
        .unwrap_or_default();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host}:{port}\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    sock.write_all(req.as_bytes()).await?;
    let mut out = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), sock.read_to_end(&mut out))
        .await
        .map_err(|_| anyhow!("{base} did not answer"))??;
    let text = String::from_utf8_lossy(&out);
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status = head.split_whitespace().nth(1).unwrap_or("");
    if status != "200" {
        bail!("{base}{path}: HTTP {status} {}", body.trim());
    }
    serde_json::from_str(body).with_context(|| format!("reading {base}{path}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn echo() -> SocketAddr {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let a = l.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = l.accept().await else {
                    return;
                };
                tokio::spawn(async move {
                    let (mut r, mut w) = s.split();
                    let _ = tokio::io::copy(&mut r, &mut w).await;
                });
            }
        });
        a
    }

    async fn round_trip(c: &mut TcpStream, msg: &[u8], within: Duration) -> Result<Vec<u8>> {
        c.write_all(msg).await?;
        let mut got = vec![0u8; msg.len()];
        tokio::time::timeout(within, c.read_exact(&mut got))
            .await
            .map_err(|_| anyhow!("timed out"))??;
        Ok(got)
    }

    #[test]
    fn faults_parse_from_json() {
        let r: FaultRequest =
            serde_json::from_str(r#"{"action":"latency","latency":"800ms","for":"30s"}"#).unwrap();
        assert_eq!(
            r.fault,
            ProxyFault::Latency {
                latency: Dur(Duration::from_millis(800)),
                jitter: Dur(Duration::ZERO)
            }
        );
        assert_eq!(r.duration, Some(Dur(Duration::from_secs(30))));
        assert!(serde_json::from_str::<FaultRequest>(r#"{"action":"melt"}"#).is_err());
        let bad = FaultRequest {
            fault: ProxyFault::Loss { percent: 120.0 },
            duration: None,
        };
        assert!(bad.fault.check().is_err());
        assert_eq!(retransmit_wait(0), Duration::from_millis(200));
        assert_eq!(retransmit_wait(9), Duration::from_millis(3200));
    }

    #[tokio::test]
    async fn the_control_port_refuses_web_pages_and_wrong_tokens() {
        let upstream = echo().await.to_string();
        let p = FaultProxy::start("127.0.0.1:0", &upstream).await.unwrap();
        let ask = |token: Option<&str>, extra: &str| {
            let head = format!("GET /status HTTP/1.1\r\n{extra}\r\n");
            handle(&p, token, true, &head, "").0
        };
        assert_eq!(ask(None, "Host: 127.0.0.1:9\r\n"), "200 OK");
        // a page open in a browser on this machine, and one whose own name resolves to it
        let page = "Host: 127.0.0.1:9\r\nOrigin: https://evil.example\r\n";
        assert!(ask(None, page).starts_with("403"));
        assert!(ask(None, "Host: evil.example\r\n").starts_with("403"));
        let host = "Host: localhost\r\n";
        assert!(ask(Some("t"), host).starts_with("401"));
        assert!(ask(Some("t"), &format!("{host}Authorization: Bearer x\r\n")).starts_with("401"));
        assert_eq!(
            ask(Some("t"), &format!("{host}Authorization: Bearer t\r\n")),
            "200 OK"
        );
        let empty = serve_control("127.0.0.1:0", Arc::new(p), Some(" ".into())).await;
        assert!(empty.is_err());
    }

    #[test]
    fn random_numbers_stay_in_range() {
        let mut s = seed();
        let v: Vec<f64> = (0..1000).map(|_| next(&mut s)).collect();
        assert!(v.iter().all(|x| (0.0..1.0).contains(x)));
        let mean = v.iter().sum::<f64>() / v.len() as f64;
        assert!((0.4..0.6).contains(&mean), "mean {mean}");
    }

    #[tokio::test]
    async fn passes_through_then_cuts_blackholes_and_refuses() {
        let up = echo().await;
        let p = FaultProxy::start("127.0.0.1:0", &up.to_string())
            .await
            .unwrap();
        let mut c = TcpStream::connect(p.addr()).await.unwrap();
        let fast = Duration::from_secs(2);
        assert_eq!(round_trip(&mut c, b"hello", fast).await.unwrap(), b"hello");

        // cut: the open connection is reset, a new one works
        p.set(&FaultRequest {
            fault: ProxyFault::Cut,
            duration: None,
        })
        .unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(round_trip(&mut c, b"again", fast).await.is_err());
        let mut c = TcpStream::connect(p.addr()).await.unwrap();
        assert_eq!(round_trip(&mut c, b"new", fast).await.unwrap(), b"new");
        assert!(p.status().resets >= 1);

        // blackhole: nothing comes back while it lasts, everything after
        p.set(&FaultRequest {
            fault: ProxyFault::Blackhole,
            duration: Some(Dur(Duration::from_millis(600))),
        })
        .unwrap();
        assert!(
            round_trip(&mut c, b"held", Duration::from_millis(300))
                .await
                .is_err()
        );
        let mut rest = vec![0u8; 4];
        tokio::time::timeout(fast, c.read_exact(&mut rest))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&rest, b"held");
        assert!(
            p.status().fault.is_none(),
            "the blackhole should have expired"
        );

        // latency
        p.set(&FaultRequest {
            fault: ProxyFault::Latency {
                latency: Dur(Duration::from_millis(150)),
                jitter: Dur(Duration::ZERO),
            },
            duration: None,
        })
        .unwrap();
        let t = Instant::now();
        round_trip(&mut c, b"slow", fast).await.unwrap();
        assert!(
            t.elapsed() >= Duration::from_millis(280),
            "{:?}",
            t.elapsed()
        );
        p.clear();

        // refuse: new connections are closed straight away
        p.set(&FaultRequest {
            fault: ProxyFault::Refuse,
            duration: None,
        })
        .unwrap();
        let mut c2 = TcpStream::connect(p.addr()).await.unwrap();
        assert!(round_trip(&mut c2, b"x", fast).await.is_err());
        assert!(p.status().refused >= 1);
        p.clear();
        let mut c3 = TcpStream::connect(p.addr()).await.unwrap();
        assert_eq!(round_trip(&mut c3, b"ok", fast).await.unwrap(), b"ok");
    }

    #[tokio::test]
    async fn control_port_sets_and_clears_faults() {
        let up = echo().await;
        let p = Arc::new(
            FaultProxy::start("127.0.0.1:0", &up.to_string())
                .await
                .unwrap(),
        );
        let (addr, _task) = serve_control("127.0.0.1:0", p.clone(), Some("s3cret".into()))
            .await
            .unwrap();
        let base = format!("http://{addr}");
        assert!(control(&base, "GET", "/status", None, None).await.is_err());
        let st = control(
            &base,
            "POST",
            "/fault",
            Some(r#"{"action":"loss","percent":5}"#),
            Some("s3cret"),
        )
        .await
        .unwrap();
        assert_eq!(st.fault, Some(ProxyFault::Loss { percent: 5.0 }));
        let st = control(&base, "POST", "/clear", None, Some("s3cret"))
            .await
            .unwrap();
        assert!(st.fault.is_none());
        let bad = control(
            &base,
            "POST",
            "/fault",
            Some(r#"{"action":"loss","percent":500}"#),
            Some("s3cret"),
        )
        .await;
        assert!(bad.is_err());
    }
}
