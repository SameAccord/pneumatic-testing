//! SignalR hub checks for Blazor Server and apps with their own hubs. **These act on the
//! app**: they open hub connections and call hub methods the test called, so they are off
//! unless the caller passes `allow_active: true` (pneumatic-mcp needs `--allow-active-checks`).
//! Test environments and test accounts only.
//!
//! [`check`] covers what the tab already talked to (every `.../negotiate` it called and every
//! JSON-protocol invocation it sent on a WebSocket), plus the hubs and calls you list:
//!
//! 1. **Cross-origin handshake.** The WebSocket is opened from a page on another origin of the
//!    same site (a subdomain, or another port on an IP host), so the session cookie still goes
//!    along and only the `Origin` header differs. The server should refuse it (ASP.NET Core
//!    checks nothing unless `WebSocketOptions.AllowedOrigins` or a CORS policy says so). It
//!    also checks whether `negotiate` answers another origin's credentialed `fetch` (CORS).
//! 2. **Hub methods as other users.** The recorded invocations (not Blazor's own `_blazor`
//!    hub, and not methods whose names sound like writes, see `skip_methods`) are called again
//!    as the signed-in user, with no session and as each lower-privilege account; `rules` say
//!    who may call what. A completion without an error counts as allowed.
//!
//! [`circuit_after_logout`] signs out in a second tab and then navigates inside the first
//! tab's Blazor Server circuit: a circuit that keeps rendering protected pages for a user who
//! signed out is the classic gap that `RevalidatingServerAuthenticationStateProvider` closes.
//!
//! Only the JSON hub protocol is spoken. Reports name hubs, methods and statuses, never
//! arguments or results.

use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::access::{self, ANONYMOUS, Identity};
use crate::driver::Driver;
use crate::observe::Observations;
use crate::route::{Route, UrlPattern};
use crate::security::{Finding, SecurityReport, Severity, mask_finding};
use crate::session::{Logout, SessionReport, Step};
use crate::storage_state::StorageState;
use crate::tab::Tab;

pub const NOTE: &str = "Active check on a test environment: hub connections were opened from \
another origin of the same site, and hub methods the test called were called again with no \
session and as other test accounts. Supports a pen test, does not replace one.";

pub const CIRCUIT_NOTE: &str = "Active check on a test environment: signed out in a second tab, \
then navigated inside the first tab's Blazor Server circuit. Supports a pen test, does not \
replace one.";

/// Who may call which hub method. `method` is a glob on `<hub path>/<method>`, such as
/// `/hubs/notify/GetUnread` or `**/AdminStats`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HubRule {
    pub method: String,
    #[serde(default)]
    pub allow: Vec<String>,
}

/// A hub method call to try besides the recorded ones.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Call {
    /// hub URL or path, such as `/hubs/notify`
    pub hub: String,
    pub target: String,
    #[serde(default)]
    pub arguments: Vec<Value>,
}

fn yes() -> bool {
    true
}
fn d_timeout() -> u64 {
    5000
}
pub fn default_skip_methods() -> Vec<String> {
    vec![r"re:(?i)^(delete|remove|purge|reset|revoke|cancel|approve|reject|update|save|create|add|insert|set|send|post|submit|edit|write|upload|import|move|assign|close|logout|signout|transfer|pay)".into()]
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignalrSpec {
    /// Hubs to check besides the ones the tab negotiated with (paths or URLs).
    #[serde(default)]
    pub hubs: Vec<String>,
    /// Calls to try besides the recorded ones.
    #[serde(default)]
    pub calls: Vec<Call>,
    #[serde(default)]
    pub rules: Vec<HubRule>,
    /// Method names never called (patterns on the method name). By default anything that
    /// sounds like a write (Delete, Update, Save, Send...). An empty list calls everything.
    #[serde(default = "default_skip_methods")]
    pub skip_methods: Vec<String>,
    /// Open hub connections from another origin. Default true.
    #[serde(default = "yes")]
    pub cross_origin: bool,
    /// Call methods with no session. Default true.
    #[serde(default = "yes")]
    pub anonymous: bool,
    /// How long to wait for a hub to answer, in milliseconds. Default 5000.
    #[serde(default = "d_timeout")]
    pub timeout_ms: u64,
}

impl Default for SignalrSpec {
    fn default() -> Self {
        serde_json::from_str("{}").expect("defaults")
    }
}

impl SignalrSpec {
    pub fn from_file(path: &std::path::Path) -> Result<Self> {
        let s =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        serde_json::from_str(&s).with_context(|| format!("parsing {}", path.display()))
    }
}

#[derive(Debug, Clone)]
pub struct SignalrCheck {
    pub allow_active: bool,
    pub spec: SignalrSpec,
    /// lower-privilege accounts to call the methods as
    pub identities: Vec<Identity>,
}

// ------------------------------------------------------------------------------------------
// what the tab talked to

/// The hub URL (http or https, no query) for a negotiate or socket URL.
pub fn hub_of(url: &str) -> Option<String> {
    let mut u = url::Url::parse(url).ok()?;
    let scheme = match u.scheme() {
        "ws" => "http",
        "wss" => "https",
        s @ ("http" | "https") => s,
        _ => return None,
    }
    .to_string();
    u.set_scheme(&scheme).ok()?;
    u.set_query(None);
    u.set_fragment(None);
    let p = u.path().trim_end_matches('/').to_string();
    let p = p.strip_suffix("/negotiate").unwrap_or(&p).to_string();
    u.set_path(&p);
    Some(u.to_string().trim_end_matches('/').to_string())
}

/// Whether a hub is Blazor Server's own (`/_blazor`).
pub fn is_blazor_hub(hub: &str) -> bool {
    url::Url::parse(hub)
        .map(|u| u.path().trim_end_matches('/').ends_with("/_blazor"))
        .unwrap_or(false)
}

/// The JSON-protocol invocations in a frame (records end with 0x1e).
pub fn invocations(payload: &str) -> Vec<(String, Vec<Value>)> {
    payload
        .split('\u{1e}')
        .filter_map(|r| serde_json::from_str::<Value>(r).ok())
        .filter(|m| matches!(m.get("type").and_then(Value::as_i64), Some(1 | 4)))
        .filter_map(|m| {
            let t = m.get("target")?.as_str()?.to_string();
            let args = m
                .get("arguments")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            Some((t, args))
        })
        .collect()
}

/// A hub to check and the calls to make on it.
#[derive(Debug, Clone, PartialEq)]
pub struct Hub {
    pub url: String,
    pub calls: Vec<(String, Vec<Value>)>,
}

/// The same-origin hubs the tab used or `spec` lists, and their calls (Blazor's own hub never
/// gets calls). Returns notes on what was left out.
pub fn hubs(
    obs: &Observations,
    page_url: &str,
    spec: &SignalrSpec,
) -> Result<(Vec<Hub>, Vec<String>)> {
    let base = access::origin_of(page_url)?;
    let skip = access::patterns(&spec.skip_methods)?;
    let mut out: Vec<Hub> = Vec::new();
    let mut notes = Vec::new();
    let add_hub = |url: &str, out: &mut Vec<Hub>| -> Option<usize> {
        let h = hub_of(base.join(url).ok()?.as_str())?;
        if !url::Url::parse(&h).is_ok_and(|u| access::same_origin(&u, &base)) {
            return None;
        }
        Some(match out.iter().position(|x| x.url == h) {
            Some(i) => i,
            None => {
                out.push(Hub {
                    url: h,
                    calls: Vec::new(),
                });
                out.len() - 1
            }
        })
    };
    for r in &obs.requests {
        if r.url.contains("/negotiate") {
            add_hub(&r.url, &mut out);
        }
    }
    for h in &spec.hubs {
        add_hub(h, &mut out);
    }
    let (mut skipped, mut other) = (0, 0);
    let mut add_call = |hub: usize, target: String, args: Vec<Value>, out: &mut Vec<Hub>| {
        if skip.iter().any(|p| p.matches(&target)) {
            skipped += 1;
            return;
        }
        let h = &mut out[hub];
        if is_blazor_hub(&h.url) {
            return;
        }
        if !h.calls.iter().any(|(t, a)| *t == target && *a == args) {
            h.calls.push((target, args));
        }
    };
    for f in &obs.ws_sent {
        let Some(i) = add_hub(&f.url, &mut out) else {
            other += 1;
            continue;
        };
        for (t, a) in invocations(&f.payload) {
            add_call(i, t, a, &mut out);
        }
    }
    for c in &spec.calls {
        if let Some(i) = add_hub(&c.hub, &mut out) {
            add_call(i, c.target.clone(), c.arguments.clone(), &mut out);
        }
    }
    if skipped > 0 {
        notes.push(format!(
            "{skipped} call(s) left out: the method name matches skip_methods (sounds like a write)"
        ));
    }
    if other > 0 {
        notes.push(format!(
            "{other} frame(s) left out: socket on another origin"
        ));
    }
    if out.iter().any(|h| is_blazor_hub(&h.url)) {
        notes.push("Blazor's own hub (_blazor) is checked for cross-origin connections only: its methods are the framework's; use access_control_check on the pages it renders".into());
    }
    Ok((out, notes))
}

// ------------------------------------------------------------------------------------------
// the browser side

const NEGOTIATE_JS: &str = r#"(async (hub) => {
  try {
    const r = await fetch(hub + '/negotiate?negotiateVersion=1', { method: 'POST', credentials: 'include', cache: 'no-store', headers: { 'X-Requested-With': 'XMLHttpRequest' } });
    const out = { status: r.status, token: null, transports: [], error: null };
    if (!r.ok) return out;
    const j = await r.json().catch(() => ({}));
    if (j.url) { out.error = 'negotiate sends clients to another service (Azure SignalR); check that service'; return out; }
    out.token = j.connectionToken || j.connectionId || null;
    out.transports = (j.availableTransports || []).map(t => t.transport);
    return out;
  } catch (e) { return { status: -1, token: null, transports: [], error: String(e) }; }
})"#;

const CORS_JS: &str = r#"(async (hub) => {
  try {
    const r = await fetch(hub + '/negotiate?negotiateVersion=1', { method: 'POST', credentials: 'include', cache: 'no-store' });
    return { readable: true, status: r.status };
  } catch (e) { return { readable: false, status: 0 }; }
})"#;

const SOCKET_JS: &str = r#"((a) => new Promise((resolve) => {
  const out = { opened: false, handshake: null, closed: null, calls: [] };
  let ws;
  try { ws = new WebSocket(a.url); } catch (e) { out.closed = 'error: ' + e; return resolve(out); }
  const pending = new Map();
  let finished = false;
  const done = () => { if (finished) return; finished = true; clearTimeout(timer); try { ws.close(); } catch (e) {} resolve(out); };
  const timer = setTimeout(() => { for (const c of pending.values()) c.result = 'timeout'; done(); }, a.timeout);
  let buf = '';
  ws.onopen = () => { out.opened = true; ws.send('{"protocol":"json","version":1}\u001e'); };
  ws.onclose = (e) => {
    if (out.closed === null) out.closed = String(e.code) + (e.reason ? ' ' + e.reason : '');
    for (const c of pending.values()) if (!c.result) c.result = 'closed';
    done();
  };
  ws.onmessage = (e) => {
    if (typeof e.data !== 'string') return;
    buf += e.data;
    const parts = buf.split('\u001e'); buf = parts.pop();
    for (const p of parts) {
      let m; try { m = JSON.parse(p); } catch (x) { continue; }
      if (out.handshake === null) {
        out.handshake = m.error ? 'error: ' + String(m.error).slice(0, 200) : 'ok';
        if (m.error || !a.calls.length) { done(); return; }
        a.calls.forEach((c, i) => {
          const r = { target: c.target, result: null, error: null };
          out.calls.push(r); pending.set(String(i), r);
          ws.send(JSON.stringify({ type: 1, invocationId: String(i), target: c.target, arguments: c.arguments }) + '\u001e');
        });
        continue;
      }
      if (m.type === 3 && pending.has(m.invocationId)) {
        const r = pending.get(m.invocationId); pending.delete(m.invocationId);
        if (m.error) { r.result = 'error'; r.error = String(m.error).slice(0, 200); } else r.result = 'ok';
        if (!pending.size) done();
      } else if (m.type === 7) {
        out.closed = 'close message' + (m.error ? ': ' + String(m.error).slice(0, 200) : '');
      }
    }
  };
}))"#;

#[derive(Debug, Clone, Default, Deserialize)]
struct Negotiated {
    status: i64,
    token: Option<String>,
    #[serde(default)]
    transports: Vec<String>,
    error: Option<String>,
}

/// What one hub connection did.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SocketResult {
    pub opened: bool,
    pub handshake: Option<String>,
    pub closed: Option<String>,
    #[serde(default)]
    pub calls: Vec<CallResult>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CallResult {
    pub target: String,
    /// `ok`, `error`, `timeout` or `closed`
    pub result: Option<String>,
    pub error: Option<String>,
}

/// A same-site page on another origin: a subdomain of a named host, another port on an IP
/// address. Its content is served by a route; nothing goes over the network.
pub fn sibling_origin(base: &url::Url) -> Option<String> {
    let host = base.host()?;
    let port = base.port_or_known_default()?;
    match host {
        url::Host::Domain(d) => Some(match base.port() {
            Some(p) => format!("{}://pneumatic-origin.{d}:{p}", base.scheme()),
            None => format!("{}://pneumatic-origin.{d}", base.scheme()),
        }),
        url::Host::Ipv4(ip) => Some(format!(
            "{}://{ip}:{}",
            base.scheme(),
            if port == 65535 { 65534 } else { port + 1 }
        )),
        url::Host::Ipv6(ip) => Some(format!(
            "{}://[{ip}]:{}",
            base.scheme(),
            if port == 65535 { 65534 } else { port + 1 }
        )),
    }
}

fn socket_url(hub: &str, token: &str) -> Option<String> {
    let mut u = url::Url::parse(hub).ok()?;
    let s = if u.scheme() == "https" { "wss" } else { "ws" };
    u.set_scheme(s).ok()?;
    u.query_pairs_mut().append_pair("id", token);
    Some(u.to_string())
}

async fn blank_page(driver: &Driver, t: &Tab, origin: &str) -> Result<()> {
    let origin = origin.trim_end_matches('/');
    access::allow_local_network(driver, t, origin).await;
    let url = format!("{}/__pneumatic_signalr_blank", origin.trim_end_matches('/'));
    t.route(Route::new(&url)?.fulfill(200, "text/html", "<!doctype html><title>pneumatic</title>"))
        .await?;
    t.goto(&url).await
}

async fn negotiate(t: &Tab, hub: &str) -> Negotiated {
    let expr = format!(
        "{NEGOTIATE_JS}({})",
        serde_json::to_string(hub).unwrap_or_default()
    );
    match t
        .eval(&expr)
        .await
        .and_then(|v| Ok(serde_json::from_value::<Negotiated>(v)?))
    {
        Ok(n) => n,
        Err(e) => Negotiated {
            status: -1,
            error: Some(format!("{e:#}")),
            ..Default::default()
        },
    }
}

async fn socket(
    t: &Tab,
    url: &str,
    calls: &[(String, Vec<Value>)],
    timeout_ms: u64,
) -> SocketResult {
    let arg = serde_json::json!({
        "url": url,
        "timeout": timeout_ms,
        "calls": calls.iter().map(|(t, a)| serde_json::json!({"target": t, "arguments": a})).collect::<Vec<_>>(),
    });
    match t
        .eval(&format!("{SOCKET_JS}({arg})"))
        .await
        .and_then(|v| Ok(serde_json::from_value::<SocketResult>(v)?))
    {
        Ok(r) => r,
        Err(e) => SocketResult {
            closed: Some(format!("{e:#}")),
            ..Default::default()
        },
    }
}

/// The cross-origin test of one hub.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CrossOrigin {
    /// masked hub URL
    pub hub: String,
    pub from: String,
    /// the same-origin connection worked (else nothing could be compared)
    pub baseline_opened: bool,
    pub opened: bool,
    pub handshake: Option<String>,
    /// another origin could read `negotiate`'s answer with credentials
    pub cors_readable: bool,
    pub note: Option<String>,
}

async fn cross_origin(
    driver: &Driver,
    me: &StorageState,
    base: &url::Url,
    hub: &str,
    timeout_ms: u64,
) -> Result<CrossOrigin> {
    let origin = base.origin().ascii_serialization();
    let from = sibling_origin(base).context("no sibling origin for this host")?;
    let mut r = CrossOrigin {
        hub: crate::trace::mask_url(crate::sensitive::Scanner::default_ref(), hub),
        from: from.clone(),
        ..Default::default()
    };
    let (ctx, t) = access::fresh_tab(driver, Some(me), &[]).await?;
    let res = async {
        blank_page(driver, &t, &origin).await?;
        let n = negotiate(&t, hub).await;
        let Some(tok) = n.token.filter(|_| n.error.is_none()) else {
            r.note = Some(
                n.error
                    .unwrap_or_else(|| format!("negotiate answered {}", n.status)),
            );
            return anyhow::Ok(());
        };
        if !n.transports.is_empty() && !n.transports.iter().any(|x| x == "WebSockets") {
            r.note = Some(format!(
                "the hub offers no WebSockets ({})",
                n.transports.join(", ")
            ));
            return Ok(());
        }
        let base_ws = socket(
            &t,
            &socket_url(hub, &tok).context("socket URL")?,
            &[],
            timeout_ms,
        )
        .await;
        r.baseline_opened = base_ws.opened;
        if !base_ws.opened {
            r.note = Some(format!(
                "the same-origin connection did not open either ({})",
                base_ws.closed.unwrap_or_default()
            ));
            return Ok(());
        }
        // a fresh token, then connect from the sibling origin
        let n = negotiate(&t, hub).await;
        let Some(tok) = n.token else {
            r.note = Some("the second negotiate failed".into());
            return Ok(());
        };
        blank_page(driver, &t, &from).await?;
        let x = socket(
            &t,
            &socket_url(hub, &tok).context("socket URL")?,
            &[],
            timeout_ms,
        )
        .await;
        r.opened = x.opened;
        r.handshake = x.handshake;
        let cors = t
            .eval(&format!(
                "{CORS_JS}({})",
                serde_json::to_string(hub).unwrap_or_default()
            ))
            .await
            .ok()
            .and_then(|v| v.get("readable").and_then(Value::as_bool))
            .unwrap_or(false);
        r.cors_readable = cors;
        Ok(())
    }
    .await;
    let _ = t.close().await;
    let _ = driver.close_context(ctx).await;
    res?;
    Ok(r)
}

/// One identity's calls on one hub.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HubAttempt {
    pub who: String,
    pub negotiate_status: i64,
    pub socket: Option<SocketResult>,
    pub error: Option<String>,
}

async fn call_as(
    driver: &Driver,
    who: &str,
    state: Option<&StorageState>,
    headers: &[(String, String)],
    base: &url::Url,
    hub: &Hub,
    timeout_ms: u64,
) -> Result<HubAttempt> {
    let (ctx, t) = access::fresh_tab(driver, state, headers).await?;
    let res = async {
        blank_page(driver, &t, &base.origin().ascii_serialization()).await?;
        let n = negotiate(&t, &hub.url).await;
        let mut a = HubAttempt {
            who: who.into(),
            negotiate_status: n.status,
            ..Default::default()
        };
        match (n.token, n.error) {
            (_, Some(e)) => a.error = Some(e),
            (None, None) => {}
            (Some(tok), None) => {
                let url = socket_url(&hub.url, &tok).context("socket URL")?;
                a.socket = Some(socket(&t, &url, &hub.calls, timeout_ms).await);
            }
        }
        anyhow::Ok(a)
    }
    .await;
    let _ = t.close().await;
    let _ = driver.close_context(ctx).await;
    res
}

// ------------------------------------------------------------------------------------------
// judging

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum CallOutcome {
    Allowed,
    Refused { reason: String },
    Inconclusive { reason: String },
}

impl CallOutcome {
    pub fn label(&self) -> String {
        match self {
            CallOutcome::Allowed => "ALLOWED".into(),
            CallOutcome::Refused { reason } => format!("refused ({reason})"),
            CallOutcome::Inconclusive { reason } => format!("inconclusive ({reason})"),
        }
    }
}

/// How one call went for one identity.
pub fn call_outcome(a: &HubAttempt, index: usize) -> CallOutcome {
    if let Some(e) = &a.error {
        return CallOutcome::Inconclusive {
            reason: e.chars().take(120).collect(),
        };
    }
    if !(200..300).contains(&a.negotiate_status) {
        return CallOutcome::Refused {
            reason: format!("negotiate {}", a.negotiate_status),
        };
    }
    let Some(s) = &a.socket else {
        return CallOutcome::Inconclusive {
            reason: "no connection token".into(),
        };
    };
    if !s.opened {
        return CallOutcome::Refused {
            reason: format!(
                "connection refused ({})",
                s.closed.clone().unwrap_or_default()
            ),
        };
    }
    if let Some(h) = &s.handshake
        && h != "ok"
    {
        return CallOutcome::Refused { reason: h.clone() };
    }
    let Some(c) = s.calls.get(index) else {
        return CallOutcome::Refused {
            reason: format!(
                "closed before the call ({})",
                s.closed.clone().unwrap_or_default()
            ),
        };
    };
    match c.result.as_deref() {
        Some("ok") => CallOutcome::Allowed,
        Some("error") => CallOutcome::Refused {
            reason: c.error.clone().unwrap_or_else(|| "error".into()),
        },
        Some("closed") => CallOutcome::Refused {
            reason: "connection closed".into(),
        },
        Some(other) => CallOutcome::Inconclusive {
            reason: other.into(),
        },
        None => CallOutcome::Inconclusive {
            reason: "no answer".into(),
        },
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CallRow {
    /// masked hub URL
    pub hub: String,
    pub method: String,
    pub who: String,
    pub expect: access::Expect,
    pub outcome: CallOutcome,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignalrReport {
    pub cross_origin: Vec<CrossOrigin>,
    pub calls: Vec<CallRow>,
    pub notes: Vec<String>,
    pub report: SecurityReport,
}

impl SignalrReport {
    pub fn to_markdown(&self) -> String {
        let mut out = String::new();
        if !self.cross_origin.is_empty() {
            out.push_str("| Hub | Connected from | Result |\n|---|---|---|\n");
            for c in &self.cross_origin {
                let res = if let Some(n) = &c.note {
                    format!("not tested ({n})")
                } else if c.opened {
                    format!(
                        "OPENED (handshake {})",
                        c.handshake.clone().unwrap_or_else(|| "-".into())
                    )
                } else {
                    "refused".into()
                };
                out.push_str(&format!(
                    "| {} | {} | {} |\n",
                    c.hub,
                    c.from,
                    res.replace('|', "\\|")
                ));
            }
            out.push('\n');
        }
        if !self.calls.is_empty() {
            out.push_str("| Hub | Method | As | Expected | Result |\n|---|---|---|---|---|\n");
            for r in &self.calls {
                out.push_str(&format!(
                    "| {} | {} | {} | {} | {} |\n",
                    r.hub,
                    r.method,
                    r.who,
                    match r.expect {
                        access::Expect::Allow => "allow",
                        access::Expect::Deny => "deny",
                        access::Expect::Unknown => "-",
                    },
                    r.outcome.label().replace('|', "\\|")
                ));
            }
        }
        for n in &self.notes {
            out.push_str(&format!("\n- {n}"));
        }
        out.push_str("\n\n");
        out.push_str(&self.report.to_markdown());
        out
    }
}

fn method_key(hub: &str, target: &str) -> String {
    let path = url::Url::parse(hub)
        .map(|u| u.path().trim_end_matches('/').to_string())
        .unwrap_or_default();
    format!("{path}/{target}")
}

/// Turn the attempts into rows and findings. `attempts[k]` holds every identity's try at
/// `hubs[k]`, the signed-in baseline first.
pub fn analyze(
    hubs: &[Hub],
    cross: Vec<CrossOrigin>,
    attempts: &[Vec<HubAttempt>],
    spec: &SignalrSpec,
    notes: Vec<String>,
    page_url: &str,
) -> Result<SignalrReport> {
    let rules: Vec<(UrlPattern, Vec<String>)> = spec
        .rules
        .iter()
        .map(|r| Ok((UrlPattern::parse(&r.method)?, r.allow.clone())))
        .collect::<Result<_>>()?;
    let sc = crate::sensitive::Scanner::default_ref();
    let mut notes = notes;
    let mut findings = Vec::new();
    for c in &cross {
        if c.note.is_some() || !c.baseline_opened {
            continue;
        }
        if c.opened {
            findings.push(Finding {
                id: "signalr-cross-origin".into(),
                severity: Severity::Medium,
                title: "Hub accepts WebSocket connections from another origin".into(),
                detail: "A page on another origin of the same site (which still sends the session cookie) opened the hub's WebSocket. Any XSS on a sibling subdomain, or a browser that sends cookies cross-site, can then act through the user's hub connection (cross-site WebSocket hijacking). Check Origin on the upgrade: WebSocketOptions.AllowedOrigins in ASP.NET Core, or a CORS policy on the hub endpoint.".into(),
                evidence: format!("from {}, handshake {}", c.from, c.handshake.clone().unwrap_or_else(|| "-".into())),
                url: c.hub.clone(),
            });
        }
        if c.cors_readable {
            findings.push(Finding {
                id: "signalr-cors".into(),
                severity: Severity::High,
                title: "Another origin can negotiate with the hub using the user's cookies".into(),
                detail: "negotiate answered a credentialed cross-origin fetch with CORS headers that let the other origin read it. That origin can then open the user's hub connection. Allow only the app's own origins (WithOrigins, never SetIsOriginAllowed(_ => true) with AllowCredentials).".into(),
                evidence: format!("from {}", c.from),
                url: c.hub.clone(),
            });
        }
    }
    let mut rows = Vec::new();
    let mut review: Vec<String> = Vec::new();
    for (h, tries) in hubs.iter().zip(attempts) {
        if h.calls.is_empty() {
            continue;
        }
        let shown = crate::trace::mask_url(sc, &h.url);
        let Some(base) = tries.first() else { continue };
        for (i, (target, _)) in h.calls.iter().enumerate() {
            let b = call_outcome(base, i);
            if b != CallOutcome::Allowed {
                notes.push(format!(
                    "{shown} {target}: not compared, the signed-in call was {}",
                    b.label()
                ));
                continue;
            }
            let key = method_key(&h.url, target);
            for a in &tries[1..] {
                let expect = access::expectation(&key, &a.who, &rules);
                let outcome = call_outcome(a, i);
                let anon = a.who == ANONYMOUS;
                match (&outcome, expect) {
                    (CallOutcome::Allowed, access::Expect::Deny) => findings.push(Finding {
                        id: "signalr-method-access".into(),
                        severity: Severity::High,
                        title: if anon {
                            format!("Hub method `{target}` answers without signing in")
                        } else {
                            format!("`{}` can call hub method `{target}` the rules do not allow it", a.who)
                        },
                        detail: "The hub completed the call without an error. Put [Authorize] (with the right policy or role) on the hub or the method; the client hiding the button is not a check.".into(),
                        evidence: format!("as {}: completed", a.who),
                        url: shown.clone(),
                    }),
                    (CallOutcome::Allowed, access::Expect::Unknown) => review.push(format!("{} as {}", key, a.who)),
                    _ => {}
                }
                rows.push(CallRow {
                    hub: shown.clone(),
                    method: target.clone(),
                    who: a.who.clone(),
                    expect,
                    outcome,
                });
            }
        }
    }
    if !review.is_empty() {
        findings.push(Finding {
            id: "signalr-method-review".into(),
            severity: Severity::Info,
            title: format!("{} hub call(s) completed for a lower account with no rule", review.len()),
            detail: "No rule says whether these accounts may call these methods. Add rules ({\"method\": \"**/Name\", \"allow\": [...]}) and run again.".into(),
            evidence: review.join(", "),
            url: crate::trace::mask_url(sc, page_url),
        });
    }
    for f in &mut findings {
        mask_finding(f);
    }
    findings.sort_by_key(|f| std::cmp::Reverse(f.severity));
    Ok(SignalrReport {
        cross_origin: cross,
        calls: rows,
        notes,
        report: SecurityReport {
            url: crate::trace::mask_url(sc, page_url),
            findings,
            note: NOTE.into(),
        },
    })
}

/// Check the hubs `tab` used (and `spec` lists). The tab must be signed in and on the app.
pub async fn check(driver: &Driver, tab: &Tab, o: &SignalrCheck) -> Result<SignalrReport> {
    access::gate(o.allow_active)?;
    let page_url = tab.url().await?;
    let base = access::origin_of(&page_url)?;
    let (hubs, mut notes) = hubs(&tab.observations(), &page_url, &o.spec)?;
    if hubs.is_empty() {
        bail!(
            "nothing to check: the tab has not negotiated with a SignalR hub yet (open a page that connects, or list hubs in `hubs`)"
        );
    }
    for id in &o.identities {
        if id.name.eq_ignore_ascii_case(ANONYMOUS) {
            bail!("`{ANONYMOUS}` is reserved for the no-session identity; pick another name");
        }
    }
    let me = tab.storage_state().await?;
    let timeout = o.spec.timeout_ms.clamp(500, 60_000);
    let mut cross = Vec::new();
    if o.spec.cross_origin {
        for h in &hubs {
            match cross_origin(driver, &me, &base, &h.url, timeout).await {
                Ok(c) => cross.push(c),
                Err(e) => notes.push(format!("{}: cross-origin test failed: {e:#}", h.url)),
            }
        }
    }
    let mut attempts = Vec::new();
    for h in &hubs {
        let mut tries = Vec::new();
        if !h.calls.is_empty() {
            tries.push(call_as(driver, "signed-in", Some(&me), &[], &base, h, timeout).await?);
            if o.spec.anonymous {
                tries.push(call_as(driver, ANONYMOUS, None, &[], &base, h, timeout).await?);
            }
            for id in &o.identities {
                tries.push(
                    call_as(
                        driver,
                        &id.name,
                        id.state.as_ref(),
                        &id.headers,
                        &base,
                        h,
                        timeout,
                    )
                    .await?,
                );
            }
        }
        attempts.push(tries);
    }
    if hubs.iter().all(|h| h.calls.is_empty()) {
        notes.push("no hub method calls to replay (none recorded outside _blazor, or all skipped); list some in `calls`".into());
    }
    analyze(&hubs, cross, &attempts, &o.spec, notes, &page_url)
}

// ------------------------------------------------------------------------------------------
// Blazor Server circuit after logout

#[derive(Debug, Clone)]
pub struct CircuitCheck {
    pub allow_active: bool,
    /// a page of the Blazor Server app that needs a signed-in user
    pub protected_url: String,
    /// selector visible only when signed in
    pub signed_in_marker: String,
    pub logout: Logout,
    /// where to navigate inside the circuit after logout (default: the protected page's path
    /// with `?pneumatic-after-logout=1`, which makes the router render it again)
    pub navigate_to: Option<String>,
    pub settle: Duration,
}

const NAVIGATE_JS: &str = r#"((p) => {
  if (window.Blazor && typeof Blazor.navigateTo === 'function') { Blazor.navigateTo(p); return 'navigateTo'; }
  history.pushState(null, '', p); dispatchEvent(new PopStateEvent('popstate', { state: null })); return 'popstate';
})"#;

/// Sign out in a second tab, then navigate inside the first tab's circuit and see whether it
/// still renders protected content. The tab must be signed in.
pub async fn circuit_after_logout(
    driver: &Driver,
    tab: &Tab,
    o: &CircuitCheck,
) -> Result<SessionReport> {
    access::gate(o.allow_active)?;
    let base = access::origin_of(&o.protected_url)?;
    let target = match &o.navigate_to {
        Some(p) => base.join(p)?.to_string(),
        None => {
            let mut u = url::Url::parse(&o.protected_url)?;
            u.query_pairs_mut()
                .append_pair("pneumatic-after-logout", "1");
            u.to_string()
        }
    };
    let me = tab.storage_state().await?;
    let mut steps = Vec::new();
    let mut findings = Vec::new();
    let (ctx, a) = access::fresh_tab(driver, Some(&me), &[]).await?;
    let res = async {
        a.goto(&o.protected_url).await?;
        if !crate::session::visible_within(&a, &o.signed_in_marker, a.timeout()).await {
            bail!(
                "`{}` is not visible on the protected page: sign in first, or pick a marker that only shows when signed in",
                o.signed_in_marker
            );
        }
        let circuit = a.observations().requests.iter().any(|r| r.url.contains("/_blazor") && r.resource_type == "WebSocket")
            || a.eval("!!(window.Blazor && window.Blazor._internal)").await.ok().and_then(|v| v.as_bool()).unwrap_or(false);
        steps.push(Step {
            name: "signed in".into(),
            passed: true,
            detail: if circuit {
                "protected page open, Blazor circuit connected".into()
            } else {
                "protected page open; no Blazor Server circuit seen (the check needs one)".into()
            },
        });
        let b = driver.new_tab_in(&ctx).await?;
        match &o.logout {
            Logout::Click(sel) => {
                b.goto(&o.protected_url).await?;
                b.click(sel).await?;
            }
            Logout::Url(u) => b.goto(u).await?,
        }
        tokio::time::sleep(o.settle).await;
        b.goto(&o.protected_url).await?;
        tokio::time::sleep(o.settle).await;
        let still = crate::session::visible_within(&b, &o.signed_in_marker, Duration::from_millis(500)).await;
        let _ = b.close().await;
        steps.push(Step {
            name: "logout in another tab".into(),
            passed: !still,
            detail: if still {
                "the protected page still opens after logout; run session_logout_check".into()
            } else {
                "a fresh load of the protected page asks for sign-in".into()
            },
        });
        if still {
            return anyhow::Ok(());
        }
        a.clear_observations();
        let how = a
            .eval(&format!("{NAVIGATE_JS}({})", serde_json::to_string(&target).unwrap_or_default()))
            .await
            .ok()
            .and_then(|v| v.as_str().map(String::from))
            .unwrap_or_default();
        tokio::time::sleep(o.settle).await;
        let reloaded = a.observations().responses.iter().any(|r| r.resource_type == "Document");
        let here = a.url().await.unwrap_or_default();
        let shown = crate::session::visible_within(&a, &o.signed_in_marker, Duration::from_millis(500)).await;
        let kept = shown && !reloaded && access::path_of(&here) == access::path_of(&target);
        steps.push(Step {
            name: "navigate inside the old circuit".into(),
            passed: !kept,
            detail: if kept {
                format!("still renders protected content after logout ({how})")
            } else if reloaded {
                "the app reloaded the page and asked for sign-in".into()
            } else {
                "protected content no longer shown".into()
            },
        });
        if kept {
            findings.push(Finding {
                id: "blazor-circuit-after-logout".into(),
                severity: Severity::Medium,
                title: "Blazor circuit keeps the signed-in user after logout".into(),
                detail: "After signing out in another tab, the open circuit still rendered a protected page: the circuit's authentication state was captured when it connected and is not checked again. Use RevalidatingServerAuthenticationStateProvider with a short interval (and check that the security stamp changes on sign-out), or end the user's circuits on logout.".into(),
                evidence: format!("navigated with {how} after logout"),
                url: crate::trace::mask_url(crate::sensitive::Scanner::default_ref(), &target),
            });
        }
        Ok(())
    }
    .await;
    let _ = a.close().await;
    let _ = driver.close_context(ctx).await;
    res?;
    for f in &mut findings {
        mask_finding(f);
    }
    Ok(SessionReport {
        steps,
        report: SecurityReport {
            url: crate::trace::mask_url(crate::sensitive::Scanner::default_ref(), &o.protected_url),
            findings,
            note: CIRCUIT_NOTE.into(),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::observe::{RequestSeen, WsFrame};

    #[test]
    fn hub_urls() {
        assert_eq!(
            hub_of("https://a.test/hubs/notify/negotiate?negotiateVersion=1").unwrap(),
            "https://a.test/hubs/notify"
        );
        assert_eq!(
            hub_of("wss://a.test/hubs/notify?id=abc").unwrap(),
            "https://a.test/hubs/notify"
        );
        assert_eq!(
            hub_of("ws://127.0.0.1:5000/_blazor?id=x").unwrap(),
            "http://127.0.0.1:5000/_blazor"
        );
        assert!(is_blazor_hub("https://a.test/_blazor"));
        assert!(!is_blazor_hub("https://a.test/hubs/notify"));
        assert_eq!(
            socket_url("https://a.test/hubs/n", "t+1").unwrap(),
            "wss://a.test/hubs/n?id=t%2B1"
        );
    }

    #[test]
    fn sibling_origins_are_same_site() {
        let s = |u: &str| sibling_origin(&url::Url::parse(u).unwrap()).unwrap();
        assert_eq!(
            s("https://app.example.test/x"),
            "https://pneumatic-origin.app.example.test"
        );
        assert_eq!(
            s("http://localhost:5000/"),
            "http://pneumatic-origin.localhost:5000"
        );
        assert_eq!(s("http://127.0.0.1:5000/"), "http://127.0.0.1:5001");
        assert_eq!(s("https://10.0.0.5/"), "https://10.0.0.5:444");
    }

    #[test]
    fn reads_invocations_and_picks_hubs() {
        let frame = "{\"type\":1,\"invocationId\":\"0\",\"target\":\"GetUnread\",\"arguments\":[3]}\u{1e}{\"type\":6}\u{1e}{\"type\":1,\"target\":\"SendMessage\",\"arguments\":[\"hi\"]}\u{1e}";
        assert_eq!(
            invocations(frame),
            vec![
                ("GetUnread".to_string(), vec![serde_json::json!(3)]),
                ("SendMessage".to_string(), vec![serde_json::json!("hi")])
            ]
        );
        let mut obs = Observations::default();
        for u in [
            "https://a.test/hubs/notify/negotiate?negotiateVersion=1",
            "https://a.test/_blazor/negotiate?negotiateVersion=1",
        ] {
            obs.requests.push(RequestSeen {
                url: u.into(),
                method: "POST".into(),
                ..Default::default()
            });
        }
        obs.ws_sent.push(WsFrame {
            url: "wss://a.test/hubs/notify?id=1".into(),
            payload: frame.into(),
        });
        obs.ws_sent.push(WsFrame {
            url: "wss://a.test/_blazor?id=2".into(),
            payload: "{\"type\":1,\"target\":\"StartCircuit\",\"arguments\":[]}\u{1e}".into(),
        });
        obs.ws_sent.push(WsFrame {
            url: "wss://other.test/hub?id=3".into(),
            payload: frame.into(),
        });
        let spec = SignalrSpec {
            calls: vec![Call {
                hub: "/hubs/notify".into(),
                target: "AdminStats".into(),
                arguments: vec![],
            }],
            ..Default::default()
        };
        let (h, notes) = hubs(&obs, "https://a.test/app", &spec).unwrap();
        assert_eq!(h.len(), 2);
        assert_eq!(h[0].url, "https://a.test/hubs/notify");
        let names: Vec<_> = h[0].calls.iter().map(|(t, _)| t.as_str()).collect();
        assert_eq!(names, vec!["GetUnread", "AdminStats"]);
        assert!(h[1].calls.is_empty(), "no calls on _blazor");
        let n = notes.join("\n");
        assert!(
            n.contains("skip_methods") && n.contains("another origin") && n.contains("_blazor")
        );
    }

    fn attempt(who: &str, neg: i64, results: &[(&str, Option<&str>)]) -> HubAttempt {
        HubAttempt {
            who: who.into(),
            negotiate_status: neg,
            socket: Some(SocketResult {
                opened: true,
                handshake: Some("ok".into()),
                closed: None,
                calls: results
                    .iter()
                    .map(|(r, e)| CallResult {
                        target: "x".into(),
                        result: Some(r.to_string()),
                        error: e.map(String::from),
                    })
                    .collect(),
            }),
            error: None,
        }
    }

    #[test]
    fn judging_calls_and_findings() {
        let hubs = vec![Hub {
            url: "https://a.test/hubs/notify".into(),
            calls: vec![("GetUnread".into(), vec![]), ("AdminStats".into(), vec![])],
        }];
        let tries = vec![vec![
            attempt("signed-in", 200, &[("ok", None), ("ok", None)]),
            attempt(ANONYMOUS, 401, &[]),
            attempt("clerk", 200, &[("ok", None), ("ok", None)]),
            attempt(
                "viewer",
                200,
                &[
                    (
                        "error",
                        Some("Failed to invoke 'AdminStats' because user is unauthorized"),
                    ),
                    ("error", Some("unauthorized")),
                ],
            ),
        ]];
        let spec = SignalrSpec {
            rules: vec![HubRule {
                method: "**/AdminStats".into(),
                allow: vec!["admin".into()],
            }],
            ..Default::default()
        };
        let cross = vec![
            CrossOrigin {
                hub: "https://a.test/hubs/notify".into(),
                from: "https://pneumatic-origin.a.test".into(),
                baseline_opened: true,
                opened: true,
                handshake: Some("ok".into()),
                cors_readable: false,
                note: None,
            },
            CrossOrigin {
                hub: "https://a.test/_blazor".into(),
                from: "https://pneumatic-origin.a.test".into(),
                baseline_opened: true,
                opened: false,
                ..Default::default()
            },
        ];
        let r = analyze(&hubs, cross, &tries, &spec, vec![], "https://a.test/app").unwrap();
        let ids: Vec<_> = r.report.findings.iter().map(|f| f.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "signalr-method-access",
                "signalr-cross-origin",
                "signalr-method-review"
            ]
        );
        assert!(r.report.findings[0].title.contains("clerk"));
        assert_eq!(r.calls.len(), 6);
        assert!(r.calls.iter().any(|c| c.who == ANONYMOUS
            && matches!(&c.outcome, CallOutcome::Refused { reason } if reason == "negotiate 401")));
        let md = r.to_markdown();
        assert!(md.contains("OPENED") && md.contains("refused"));
    }
}
