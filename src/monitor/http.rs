//! The `http` engine: checks that need no browser. A few MB of memory and one request each.
//!
//! - `http`: status, body text, headers and response time.
//! - `blazor_negotiate`: the Blazor Server hub answers its SignalR negotiate request and
//!   offers WebSockets. That proves the app is up and its circuit endpoint is reachable
//!   through the proxy, without rendering anything.
//! - `security`: the passive header, cookie, TLS and error-leak checks from
//!   [`crate::security`] and [`crate::leaks`], run on the raw response. Checks that need a
//!   rendered page (forms, storage, console) need a `browser` check with `scans: [security]`.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde_json::json;

use super::config::{BlazorCheck, Check, Config, HttpCheck, SecurityCheck};
use super::{Outcome, Problems, Status};
use crate::leaks::{LeakKind, LeakSource};
use crate::observe::{Observations, ResponseInfo, TlsInfo};
use crate::security::{CookieFact, PageFacts, Severity};

/// Most a check reads of a response body.
pub const MAX_BODY: usize = 5 * 1024 * 1024;

pub(crate) fn client(
    cfg: &Config,
    tls_verify: Option<bool>,
    follow: bool,
) -> Result<reqwest::Client> {
    let redirects = if follow {
        reqwest::redirect::Policy::limited(10)
    } else {
        reqwest::redirect::Policy::none()
    };
    client_with(cfg, tls_verify, redirects)
}

fn client_with(
    cfg: &Config,
    tls_verify: Option<bool>,
    redirects: reqwest::redirect::Policy,
) -> Result<reqwest::Client> {
    let verify = tls_verify.unwrap_or(cfg.defaults.tls_verify);
    let mut b = reqwest::Client::builder()
        .user_agent(concat!("pneumatic-monitor/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(10))
        .redirect(redirects)
        // an address can hold a token; do not pass it on in Referer
        .referer(false);
    if !verify {
        b = b.danger_accept_invalid_certs(true);
    }
    b.build().context("building the HTTP client")
}

/// [`client`] for a request that carries a secret from the checks file: it follows redirects on
/// the same server only. The HTTP library drops `Authorization` and `Cookie` for another one,
/// but not a header like `X-Api-Key`, nor the body.
fn client_with_secret(cfg: &Config, tls_verify: Option<bool>) -> Result<reqwest::Client> {
    client_with(
        cfg,
        tls_verify,
        reqwest::redirect::Policy::custom(|next| {
            let from = next.previous().first().map(|u| u.origin());
            if from.is_some_and(|o| o != next.url().origin()) {
                next.stop()
            } else if next.previous().len() > 10 {
                next.error("too many redirects")
            } else {
                next.follow()
            }
        }),
    )
}

/// The client for a request that follows redirects: to other servers only when it carries no
/// secret.
fn following_client(
    cfg: &Config,
    tls_verify: Option<bool>,
    headers: &BTreeMap<String, String>,
    body: Option<&str>,
) -> Result<reqwest::Client> {
    if carries_secret(cfg, headers, body) {
        client_with_secret(cfg, tls_verify)
    } else {
        client(cfg, tls_verify, true)
    }
}

fn carries_secret(cfg: &Config, headers: &BTreeMap<String, String>, body: Option<&str>) -> bool {
    headers
        .values()
        .map(String::as_str)
        .chain(body)
        .any(|v| cfg.secrets.iter().any(|s| v.contains(s.as_str())))
}

pub(crate) struct Fetched {
    pub url: String,
    pub status: u16,
    /// lower-cased names; repeated headers joined with a newline (as Chrome reports them)
    pub headers: BTreeMap<String, String>,
    pub body: String,
    pub truncated: bool,
    pub ms: u64,
}

pub(crate) async fn fetch(
    client: &reqwest::Client,
    method: &str,
    url: &str,
    headers: &BTreeMap<String, String>,
    body: Option<&str>,
) -> Result<Fetched> {
    let m = reqwest::Method::from_bytes(method.to_ascii_uppercase().as_bytes())
        .with_context(|| format!("bad HTTP method {method:?}"))?;
    let mut req = client.request(m, url);
    for (k, v) in headers {
        req = req.header(k, v);
    }
    if let Some(b) = body {
        req = req.body(b.to_string());
    }
    let t = Instant::now();
    let mut resp = req.send().await.map_err(describe_error)?;
    let status = resp.status().as_u16();
    let final_url = resp.url().to_string();
    let mut hs: BTreeMap<String, String> = BTreeMap::new();
    for (k, v) in resp.headers() {
        let v = String::from_utf8_lossy(v.as_bytes()).to_string();
        hs.entry(k.as_str().to_ascii_lowercase())
            .and_modify(|e| {
                e.push('\n');
                e.push_str(&v);
            })
            .or_insert(v);
    }
    let mut buf: Vec<u8> = Vec::new();
    let mut truncated = false;
    while let Some(chunk) = resp.chunk().await.map_err(describe_error)? {
        if buf.len() + chunk.len() > MAX_BODY {
            buf.extend_from_slice(&chunk[..MAX_BODY - buf.len()]);
            truncated = true;
            break;
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(Fetched {
        url: final_url,
        status,
        headers: hs,
        body: String::from_utf8_lossy(&buf).to_string(),
        truncated,
        ms: t.elapsed().as_millis() as u64,
    })
}

/// reqwest's errors say "error sending request"; add the cause an operator can act on.
fn describe_error(e: reqwest::Error) -> anyhow::Error {
    let (timeout, connect) = (e.is_timeout(), e.is_connect());
    // the address can carry a token in its query, and the check's name already says which it is
    let e = e.without_url();
    let mut parts = vec![e.to_string()];
    let mut src = std::error::Error::source(&e);
    while let Some(s) = src {
        let t = s.to_string();
        if !parts.iter().any(|p| p.contains(&t)) {
            parts.push(t);
        }
        src = s.source();
    }
    let hint = if timeout {
        " (timed out)"
    } else if connect {
        " (could not connect: is the site up and the port open from this server?)"
    } else {
        ""
    };
    anyhow::anyhow!("{}{hint}", parts.join(": "))
}

fn method_allowed(cfg: &Config, method: &str) -> Result<()> {
    let m = method.to_ascii_uppercase();
    if matches!(m.as_str(), "GET" | "HEAD" | "OPTIONS") || cfg.run.allow_writes {
        Ok(())
    } else {
        bail!(
            "method {m} can change data; pneumatic-monitor only reads unless the checks file sets `run.allow_writes: true`"
        )
    }
}

pub async fn check_http(cfg: &Config, c: &Check, h: &HttpCheck) -> Result<Outcome> {
    method_allowed(cfg, &h.method)?;
    let url = cfg.url(&h.url)?;
    let mut headers = cfg.defaults.headers.clone();
    headers.extend(h.headers.clone());
    let client = if h.follow_redirects {
        following_client(cfg, h.tls_verify, &headers, h.body.as_deref())?
    } else {
        client(cfg, h.tls_verify, false)?
    };
    let r = fetch(&client, &h.method, &url, &headers, h.body.as_deref()).await?;

    let e = &h.expect;
    let mut p = Problems::default();
    let status_ok = match &e.status {
        Some(s) => s.accepts(r.status),
        None => (200..300).contains(&r.status),
    };
    if !status_ok {
        let want = e
            .status
            .as_ref()
            .map(|s| s.describe())
            .unwrap_or_else(|| "2xx".into());
        p.fail(format!("HTTP {} (expected {want})", r.status));
    }
    for needle in &e.contains {
        if !r.body.contains(needle.as_str()) {
            p.fail(format!("body does not contain {needle:?}"));
        }
    }
    for needle in &e.not_contains {
        if r.body.contains(needle.as_str()) {
            p.fail(format!("body contains {needle:?}"));
        }
    }
    if let Some(re) = &e.regex {
        let rx = regex::Regex::new(re).with_context(|| format!("bad regex {re:?}"))?;
        if !rx.is_match(&r.body) {
            p.fail(format!("body does not match /{re}/"));
        }
    }
    for (name, want) in &e.headers {
        match r.headers.get(&name.to_ascii_lowercase()) {
            None => p.fail(format!("no {name} header")),
            Some(v) if !want.is_empty() && !v.contains(want.as_str()) => p.fail(format!(
                "{name} is {}, expected it to contain {want:?}",
                header_for_report(name, v)
            )),
            _ => {}
        }
    }
    p.timing(r.ms, e.warn_ms, e.max_ms);
    if r.truncated {
        p.warn(format!(
            "body larger than {} MB; checked the first part only",
            MAX_BODY / 1024 / 1024
        ));
    }
    let (status, message) = p.finish(
        c.on_fail,
        format!("HTTP {} in {} ms, {} bytes", r.status, r.ms, r.body.len()),
    );
    Ok(Outcome::new(status, message).with(json!({
        "url": strip_query(&r.url),
        "http_status": r.status,
        "response_ms": r.ms,
        "bytes": r.body.len(),
    })))
}

pub async fn check_blazor(cfg: &Config, c: &Check, b: &BlazorCheck) -> Result<Outcome> {
    let hub = cfg.url(&b.url)?;
    let mut u = url::Url::parse(&hub).with_context(|| format!("bad hub url {hub:?}"))?;
    {
        let mut path = u.path().trim_end_matches('/').to_string();
        if !path.ends_with("/negotiate") {
            path.push_str("/negotiate");
        }
        u.set_path(&path);
    }
    u.query_pairs_mut().append_pair("negotiateVersion", "1");
    let client = following_client(cfg, b.tls_verify, &cfg.defaults.headers, None)?;
    // SignalR's negotiate is a POST, but it only hands out a connection id: no data changes.
    let r = fetch(&client, "POST", u.as_str(), &cfg.defaults.headers, Some("")).await?;
    let mut p = Problems::default();
    let mut transports: Vec<String> = Vec::new();
    if r.status != 200 {
        p.fail(format!(
            "negotiate returned HTTP {} (expected 200; 404 means no Blazor Server hub at {})",
            r.status, b.url
        ));
    } else {
        match serde_json::from_str::<serde_json::Value>(&r.body) {
            Err(_) => p.fail("negotiate did not return JSON (a proxy or login page in the way?)"),
            Ok(v) => {
                if v.get("connectionId").is_none() && v.get("connectionToken").is_none() {
                    if let Some(err) = v.get("error").and_then(|e| e.as_str()) {
                        p.fail(format!("hub refused: {err}"));
                    } else {
                        p.fail("negotiate answer has no connectionId");
                    }
                }
                transports = v
                    .get("availableTransports")
                    .and_then(|t| t.as_array())
                    .map(|a| {
                        a.iter()
                            .filter_map(|t| t.get("transport").and_then(|x| x.as_str()))
                            .map(String::from)
                            .collect()
                    })
                    .unwrap_or_default();
                if b.require_websockets && !transports.iter().any(|t| t == "WebSockets") {
                    p.warn(format!(
                        "WebSockets not offered (only {}): Blazor Server will fall back to long polling; check WebSocket support in IIS or the proxy",
                        if transports.is_empty() {
                            "none listed".to_string()
                        } else {
                            transports.join(", ")
                        }
                    ));
                }
            }
        }
    }
    p.timing(r.ms, b.warn_ms, b.max_ms);
    let (status, message) = p.finish(
        c.on_fail,
        format!(
            "hub answered in {} ms, transports: {}",
            r.ms,
            transports.join(", ")
        ),
    );
    Ok(Outcome::new(status, message).with(json!({
        "url": strip_query(u.as_str()),
        "http_status": r.status,
        "response_ms": r.ms,
        "transports": transports,
    })))
}

pub async fn check_security(cfg: &Config, c: &Check, s: &SecurityCheck) -> Result<Outcome> {
    let fail_on = Severity::parse(&s.fail_on)
        .with_context(|| format!("fail_on {:?}: use info, low, medium or high", s.fail_on))?;
    let warn_on = Severity::parse(&s.warn_on)
        .with_context(|| format!("warn_on {:?}: use info, low, medium or high", s.warn_on))?;
    let url = cfg.url(&s.url)?;
    let client = following_client(cfg, s.tls_verify, &cfg.defaults.headers, None)?;
    let r = fetch(&client, "GET", &url, &cfg.defaults.headers, None).await?;

    let parsed = url::Url::parse(&r.url).ok();
    let host = parsed
        .as_ref()
        .and_then(|u| u.host_str())
        .unwrap_or("")
        .to_string();

    // The certificate, from our own handshake (reqwest does not expose it).
    let mut tls_info = None;
    let mut security_state = String::new();
    if let Some(u) = parsed.as_ref().filter(|u| u.scheme() == "https") {
        let port = u.port_or_known_default().unwrap_or(443);
        match super::tls::probe(&host, port, Duration::from_secs(10)).await {
            Ok(t) => {
                security_state = if t.verify_error.is_none() {
                    "secure".into()
                } else {
                    "insecure".into()
                };
                tls_info = Some(TlsInfo {
                    protocol: t.protocol.clone(),
                    cipher: t.cipher.clone(),
                    subject: t.subject.clone(),
                    issuer: t.issuer.clone(),
                    valid_to: t.not_after as f64,
                });
            }
            Err(e) => tracing::debug!("tls probe for {host}: {e:#}"),
        }
    }

    let obs = Observations {
        responses: vec![ResponseInfo {
            request_id: String::new(),
            time: now_secs(),
            url: r.url.clone(),
            status: r.status as i64,
            mime: r.headers.get("content-type").cloned().unwrap_or_default(),
            resource_type: "Document".into(),
            headers: r.headers.clone(),
            security_state,
            tls: tls_info,
        }],
        ..Default::default()
    };
    let facts = PageFacts {
        url: r.url.clone(),
        origin: parsed
            .as_ref()
            .map(|u| u.origin().ascii_serialization())
            .unwrap_or_default(),
        is_secure_context: r.url.starts_with("https://"),
        ..Default::default()
    };
    let cookies = r
        .headers
        .get("set-cookie")
        .map(|v| v.lines().map(|l| parse_set_cookie(l, &host)).collect())
        .unwrap_or_else(Vec::new);

    let mut findings = crate::security::analyze(&facts, &obs, &cookies, now_secs());
    if s.leaks {
        let mut sources = crate::leaks::sources_from(&obs);
        sources.push(LeakSource {
            kind: LeakKind::Body,
            location: format!("Document {} {}", r.status, strip_query(&r.url)),
            name: String::new(),
            text: r.body.clone(),
        });
        findings.extend(crate::leaks::analyze(&r.url, &sources, 3));
    }
    findings.retain(|f| !s.ignore.iter().any(|i| i == &f.id));
    findings.sort_by(|a, b| b.severity.cmp(&a.severity).then(a.id.cmp(&b.id)));

    let failing: Vec<_> = findings.iter().filter(|f| f.severity >= fail_on).collect();
    let warning: Vec<_> = findings
        .iter()
        .filter(|f| f.severity >= warn_on && f.severity < fail_on)
        .collect();
    let list = |v: &[&crate::security::Finding]| {
        v.iter()
            .take(5)
            .map(|f| format!("{} ({})", f.id, f.severity.label().to_ascii_lowercase()))
            .collect::<Vec<_>>()
            .join(", ")
            + if v.len() > 5 { ", ..." } else { "" }
    };
    let (status, message) = if !failing.is_empty() {
        let st = match c.on_fail {
            super::OnFail::Critical => Status::Critical,
            super::OnFail::Warning => Status::Warning,
        };
        (
            st,
            format!(
                "{} finding(s) at or above {}: {}",
                failing.len(),
                s.fail_on,
                list(&failing)
            ),
        )
    } else if !warning.is_empty() {
        (
            Status::Warning,
            format!(
                "{} finding(s) at or above {}: {}",
                warning.len(),
                s.warn_on,
                list(&warning)
            ),
        )
    } else {
        (
            Status::Ok,
            format!(
                "no findings at or above {} ({} lower)",
                s.warn_on,
                findings.len()
            ),
        )
    };
    let details: Vec<_> = findings
        .iter()
        .map(|f| json!({ "id": f.id, "severity": f.severity, "title": f.title, "evidence": f.evidence }))
        .collect();
    Ok(Outcome::new(status, message).with(json!({
        "url": strip_query(&r.url),
        "http_status": r.status,
        "findings": details,
        "note": "Passive checks on one response; they support a pen test, they do not replace one.",
    })))
}

/// One `Set-Cookie` line as the facts the security analyzer reads.
pub(crate) fn parse_set_cookie(line: &str, host: &str) -> CookieFact {
    let mut parts = line.split(';');
    let name = parts
        .next()
        .and_then(|kv| kv.split('=').next())
        .unwrap_or("")
        .trim()
        .to_string();
    let mut c = CookieFact {
        name,
        domain: host.to_string(),
        ..Default::default()
    };
    for a in parts {
        let (k, v) = a.split_once('=').unwrap_or((a, ""));
        match k.trim().to_ascii_lowercase().as_str() {
            "secure" => c.secure = true,
            "httponly" => c.http_only = true,
            "domain" => c.domain = v.trim().trim_start_matches('.').to_string(),
            "samesite" => {
                let v = v.trim().to_ascii_lowercase();
                c.same_site = match v.as_str() {
                    "strict" => "Strict",
                    "lax" => "Lax",
                    "none" => "None",
                    _ => "",
                }
                .into()
            }
            _ => {}
        }
    }
    c
}

fn now_secs() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// A response header's value as a report may show it: no cookie values or credentials, and no
/// query string on an address (a sign-in redirect carries tokens there).
fn header_for_report(name: &str, value: &str) -> String {
    match name.to_ascii_lowercase().as_str() {
        "location" | "content-location" | "refresh" | "link" => {
            format!("{:?}", strip_query(value))
        }
        n if n.contains("cookie")
            || n.contains("auth")
            || n.contains("token")
            || n.contains("secret")
            || n.contains("key") =>
        {
            "different (not shown)".into()
        }
        _ => format!("{value:?}"),
    }
}

fn strip_query(u: &str) -> String {
    u.split(['?', '#']).next().unwrap_or(u).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reported_headers_carry_no_tokens() {
        let shown = header_for_report("Location", "https://idp.example.test/cb?code=abc123#x");
        assert_eq!(shown, "\"https://idp.example.test/cb\"");
        for h in [
            "Set-Cookie",
            "WWW-Authenticate",
            "X-Api-Key",
            "X-Auth-Token",
        ] {
            assert!(
                !header_for_report(h, "sid=abc123").contains("abc123"),
                "{h}"
            );
        }
        assert_eq!(header_for_report("Server", "nginx"), "\"nginx\"");
    }

    #[test]
    fn set_cookie_lines() {
        let c = parse_set_cookie(
            "sid=abc; Path=/; HttpOnly; Secure; SameSite=Lax",
            "h.example.test",
        );
        assert_eq!(c.name, "sid");
        assert!(c.http_only && c.secure);
        assert_eq!(c.same_site, "Lax");
        assert_eq!(c.domain, "h.example.test");
        let c = parse_set_cookie("pref=1; Domain=.example.test", "h.example.test");
        assert!(!c.secure && !c.http_only && c.same_site.is_empty());
        assert_eq!(c.domain, "example.test");
    }
}
