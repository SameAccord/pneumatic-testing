//! Where an AI agent may take the browser: an origin allowlist with a production guard.
//!
//! pneumatic-mcp is a development tool. An agent driving it should only ever reach the app under
//! test on a developer machine or a test environment, never a live system with real patient
//! data. [`OriginPolicy`] decides, for every address the browser is about to open (or has just
//! landed on), whether that is allowed:
//!
//! - **Allowed** by default: `localhost`, loopback addresses (`127.0.0.0/8`, `::1`) and the
//!   reserved test domains `*.localhost`, `*.test`, `*.example` and `*.invalid`. Anything else
//!   needs an `--allowed-origins` entry.
//! - **Refused** whatever the allowlist says: hosts that look like production (a `prod`, `prd`
//!   or `production` label, such as `app-prod.example.org`) and any `--deny-origins` entry.
//!   The production guard can be turned off (`production_guard: false`) for a lab that names
//!   its test servers that way.
//!
//! Patterns: `https://app.staging.example.org` (scheme, host and port must match),
//! `app.staging.example.org` (any scheme and port), `*.staging.example.org` (the domain and
//! every subdomain), `http://localhost:8080`, `[::1]`, `*` (anything: only for isolated labs).
//! `about:blank` is always allowed. Other non-web schemes (`file:`, `data:`, `javascript:`)
//! are refused unless allowed explicitly, e.g. `file://*`.
//!
//! This is a guard rail against mistakes and against a page that talks an agent into going
//! somewhere else. It is not a sandbox: point pneumatic-mcp at test environments only.

use std::fmt;
use std::net::IpAddr;

use anyhow::{Result, bail};

/// Host labels that mark a production system.
pub const PRODUCTION_LABELS: &[&str] = &["prod", "prd", "production"];

/// The allowlist used when none is given.
pub const DEFAULT_ALLOWED: &[&str] = &[
    "localhost",
    "*.localhost",
    "127.0.0.1",
    "[::1]",
    "*.test",
    "*.example",
    "*.invalid",
];

#[derive(Debug, Clone, PartialEq, Eq)]
enum HostPattern {
    Any,
    Exact(String),
    /// `*.example.test`: the domain itself and every subdomain
    Domain(String),
}

/// One `--allowed-origins` / `--deny-origins` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OriginPattern {
    scheme: Option<String>,
    host: HostPattern,
    port: Option<u16>,
    raw: String,
}

impl fmt::Display for OriginPattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.raw)
    }
}

impl OriginPattern {
    pub fn parse(s: &str) -> Result<Self> {
        let raw = s.trim().to_string();
        if raw.is_empty() {
            bail!("empty origin pattern");
        }
        let lower = raw.to_ascii_lowercase();
        let (scheme, rest) = match lower.split_once("://") {
            Some((sch, rest)) => {
                if sch.is_empty()
                    || !sch
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
                {
                    bail!("origin pattern `{raw}`: bad scheme");
                }
                (Some(sch.to_string()), rest)
            }
            None => (None, lower.as_str()),
        };
        // drop any path: an origin is scheme, host and port
        let hostport = rest.split(['/', '?', '#']).next().unwrap_or("");
        if hostport.contains('@') {
            bail!("origin pattern `{raw}`: no user names");
        }
        let (host, port) = if let Some(end) = hostport.strip_prefix('[') {
            // [::1] or [::1]:8080
            let (h, after) = end
                .split_once(']')
                .ok_or_else(|| anyhow::anyhow!("origin pattern `{raw}`: missing `]`"))?;
            let port = match after.strip_prefix(':') {
                Some(p) => Some(
                    p.parse()
                        .map_err(|_| anyhow::anyhow!("origin pattern `{raw}`: bad port"))?,
                ),
                None if after.is_empty() => None,
                None => bail!("origin pattern `{raw}`: unexpected `{after}`"),
            };
            (format!("[{h}]"), port)
        } else {
            match hostport.rsplit_once(':') {
                Some((h, p)) if !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) => (
                    h.to_string(),
                    Some(
                        p.parse()
                            .map_err(|_| anyhow::anyhow!("origin pattern `{raw}`: bad port"))?,
                    ),
                ),
                Some((_, "*")) => bail!("origin pattern `{raw}`: leave the port out to allow any"),
                _ => (hostport.to_string(), None),
            }
        };
        let host = if host == "*" {
            HostPattern::Any
        } else if let Some(d) = host.strip_prefix("*.") {
            if d.is_empty() || d.contains('*') {
                bail!("origin pattern `{raw}`: `*` only as `*.domain`");
            }
            HostPattern::Domain(d.to_string())
        } else if host.contains('*') {
            bail!("origin pattern `{raw}`: `*` only as `*.domain` or on its own");
        } else if host.is_empty() {
            bail!("origin pattern `{raw}`: no host");
        } else {
            HostPattern::Exact(host)
        };
        // a full origin (`https://host`) means its default port; a bare host means any port
        let port = port.or(match scheme.as_deref() {
            Some("http") => Some(80),
            Some("https") => Some(443),
            _ => None,
        });
        Ok(Self {
            scheme,
            host,
            port,
            raw,
        })
    }

    fn matches(&self, scheme: &str, host: &str, port: Option<u16>) -> bool {
        if let Some(s) = &self.scheme
            && s != scheme
        {
            return false;
        }
        if let Some(p) = self.port
            && Some(p) != port
        {
            return false;
        }
        match &self.host {
            HostPattern::Any => true,
            HostPattern::Exact(h) => h == host,
            HostPattern::Domain(d) => host == d || host.ends_with(&format!(".{d}")),
        }
    }
}

/// Where a Blazor Hybrid (WebView2) app serves its own UI: allowed when pneumatic-mcp drives an
/// app with `--app`. .NET 8 and later use `0.0.0.1`, earlier versions `0.0.0.0`.
pub const HYBRID_APP_ORIGINS: &[&str] = &[
    "https://0.0.0.1",
    "http://0.0.0.1",
    "https://0.0.0.0",
    "http://0.0.0.0",
];

/// Which addresses the browser may open. See the module docs.
#[derive(Debug, Clone)]
pub struct OriginPolicy {
    pub allow: Vec<OriginPattern>,
    pub deny: Vec<OriginPattern>,
    /// Refuse hosts with a `prod`, `prd` or `production` label (default true).
    pub production_guard: bool,
}

impl Default for OriginPolicy {
    fn default() -> Self {
        Self {
            allow: DEFAULT_ALLOWED
                .iter()
                .map(|p| OriginPattern::parse(p).expect("built-in pattern"))
                .collect(),
            deny: Vec::new(),
            production_guard: true,
        }
    }
}

/// Parse a comma-separated list of patterns.
pub fn parse_list(s: &str) -> Result<Vec<OriginPattern>> {
    s.split(',')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(OriginPattern::parse)
        .collect()
}

impl OriginPolicy {
    /// The default allowlist plus `extra`.
    pub fn with_allowed(extra: Vec<OriginPattern>) -> Self {
        let mut p = Self::default();
        p.allow.extend(extra);
        p
    }

    /// `Ok` when the browser may open `url`; otherwise why not, in words an agent and a
    /// developer can act on.
    pub fn check(&self, url: &str) -> std::result::Result<(), String> {
        let u = match url::Url::parse(url.trim()) {
            Ok(u) => u,
            Err(e) => return Err(format!("`{url}` is not an absolute address ({e})")),
        };
        let scheme = u.scheme().to_ascii_lowercase();
        if scheme == "about" || scheme == "chrome-error" {
            return Ok(());
        }
        // `app.example.org.` is the same host
        let host = u.host_str().unwrap_or("").to_ascii_lowercase();
        let host = host.strip_suffix('.').unwrap_or(&host).to_string();
        let port = u.port_or_known_default();
        if let Some(d) = self.deny.iter().find(|d| d.matches(&scheme, &host, port)) {
            return Err(format!(
                "pneumatic-mcp refuses {}: it matches --deny-origins `{d}`",
                origin_of(&u)
            ));
        }
        if self.production_guard
            && let Some(label) = production_label(&host)
        {
            return Err(format!(
                "pneumatic-mcp refuses {}: the host looks like production (`{label}`). pneumatic-mcp is \
                 for development and test environments only. If this really is a test server, \
                 start pneumatic-mcp with --no-production-guard.",
                origin_of(&u)
            ));
        }
        let web = scheme == "http" || scheme == "https";
        if web && is_loopback(&host) {
            return Ok(());
        }
        if self.allow.iter().any(|a| a.matches(&scheme, &host, port)) {
            return Ok(());
        }
        Err(format!(
            "pneumatic-mcp refuses {}: not in the allowed origins ({}). pneumatic-mcp is for development \
             and test environments; to allow a test environment, start pneumatic-mcp with \
             --allowed-origins {}",
            origin_of(&u),
            self.allow
                .iter()
                .map(|a| a.raw.as_str())
                .collect::<Vec<_>>()
                .join(", "),
            suggestion(&u)
        ))
    }

    /// One line for logs and the server's instructions.
    pub fn summary(&self) -> String {
        let allow: Vec<&str> = self.allow.iter().map(|a| a.raw.as_str()).collect();
        let mut s = format!("allowed origins: {}", allow.join(", "));
        if !self.deny.is_empty() {
            let deny: Vec<&str> = self.deny.iter().map(|a| a.raw.as_str()).collect();
            s.push_str(&format!("; denied: {}", deny.join(", ")));
        }
        if self.production_guard {
            s.push_str("; production-looking hosts refused");
        }
        s
    }
}

fn origin_of(u: &url::Url) -> String {
    match u.host_str() {
        Some(_) => u.origin().ascii_serialization(),
        None => format!("{}:", u.scheme()),
    }
}

fn suggestion(u: &url::Url) -> String {
    match u.host_str() {
        Some(_) if u.scheme() == "http" || u.scheme() == "https" => {
            u.origin().ascii_serialization()
        }
        _ => format!("{}://*", u.scheme()),
    }
}

fn is_loopback(host: &str) -> bool {
    let h = host.trim_start_matches('[').trim_end_matches(']');
    h == "localhost"
        || h.parse::<IpAddr>()
            .map(|ip| ip.is_loopback())
            .unwrap_or(false)
}

/// The label that makes a host look like production, if any (`app-prod.example.org` ->
/// `prod`). Labels are split on dots and dashes, and count when they are such a word or end
/// in one, with or without a number (`sqlprd01`, `prod2`); `prodapp`, `product`, `nonprod` and
/// `preprod` do not.
pub fn production_label(host: &str) -> Option<&'static str> {
    host.split(['.', '-', '_']).find_map(|label| {
        let l = label.to_ascii_lowercase();
        let l = l.trim_end_matches(|c: char| c.is_ascii_digit());
        PRODUCTION_LABELS.iter().copied().find(|p| {
            l.strip_suffix(p)
                .is_some_and(|before| !["non", "not", "pre"].iter().any(|n| before.ends_with(n)))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hybrid_app_origins_are_allowed_only_when_added() {
        let p = OriginPolicy::default();
        assert!(p.check("https://0.0.0.1/").is_err());
        let extra = HYBRID_APP_ORIGINS
            .iter()
            .map(|o| OriginPattern::parse(o).unwrap())
            .collect();
        let p = OriginPolicy::with_allowed(extra);
        assert!(p.check("https://0.0.0.1/").is_ok());
        assert!(p.check("https://0.0.0.0/details").is_ok());
        assert!(p.check("https://0.0.0.2/").is_err());
    }

    #[test]
    fn defaults_allow_local_and_test_domains_only() {
        let p = OriginPolicy::default();
        for ok in [
            "http://localhost:8099/",
            "http://127.0.0.1:8099/login",
            "http://127.3.4.5/",
            "http://[::1]:3000/",
            "https://app.test/",
            "https://records.staging.example/",
            "http://api.localhost:5000/x",
            "about:blank",
        ] {
            assert!(p.check(ok).is_ok(), "{ok}: {:?}", p.check(ok));
        }
        for bad in [
            "https://ehr.hospital.org/",
            "https://example.com/",
            "file:///C:/Windows/win.ini",
            "data:text/html,hi",
            "javascript:alert(1)",
            "not a url",
        ] {
            assert!(p.check(bad).is_err(), "{bad}");
        }
        let msg = p.check("https://app.staging.corp.org/login").unwrap_err();
        assert!(
            msg.contains("--allowed-origins https://app.staging.corp.org"),
            "{msg}"
        );
    }

    #[test]
    fn patterns() {
        let p = OriginPolicy::with_allowed(
            parse_list("https://app.staging.corp.org, *.qa.corp.org,http://10.0.0.5:8080").unwrap(),
        );
        assert!(p.check("https://app.staging.corp.org/x").is_ok());
        // scheme and port are part of a full origin
        assert!(p.check("http://app.staging.corp.org/x").is_err());
        assert!(p.check("https://app.staging.corp.org:8443/x").is_err());
        // a domain pattern covers the domain and its subdomains, not look-alikes
        assert!(p.check("https://qa.corp.org/").is_ok());
        assert!(p.check("https://web.qa.corp.org/").is_ok());
        assert!(p.check("https://evilqa.corp.org/").is_err());
        assert!(p.check("https://qa.corp.org.evil.test.com/").is_err());
        assert!(p.check("http://10.0.0.5:8080/").is_ok());
        assert!(p.check("http://10.0.0.5:8081/").is_err());
        let files = OriginPolicy::with_allowed(parse_list("file://*").unwrap());
        assert!(files.check("file:///tmp/x.html").is_ok());

        assert!(OriginPattern::parse("").is_err());
        assert!(OriginPattern::parse("a*.b.com").is_err());
        assert!(OriginPattern::parse("https://*.").is_err());
        assert!(OriginPattern::parse("https://x.com:*").is_err());
        assert!(OriginPattern::parse("https://user@x.com").is_err());
        assert_eq!(OriginPattern::parse("[::1]:3000").unwrap().port, Some(3000));
    }

    #[test]
    fn production_is_refused_even_when_allowed() {
        let p = OriginPolicy::with_allowed(parse_list("*.corp.org").unwrap());
        assert!(
            p.check("https://ehr-prod.corp.org/")
                .unwrap_err()
                .contains("production")
        );
        assert!(p.check("https://prd.corp.org/").is_err());
        assert!(p.check("https://app.production.corp.org/").is_err());
        // labels only: these are not production names
        assert!(p.check("https://product.corp.org/").is_ok());
        assert!(p.check("https://prodigy.corp.org/").is_ok());
        let mut off = p.clone();
        off.production_guard = false;
        assert!(off.check("https://ehr-prod.corp.org/").is_ok());
        assert_eq!(production_label("APP-PROD.x"), Some("prod"));
        for host in [
            "sqlprd01.x",
            "SQLPROD",
            "prod1",
            "web-prod2.x",
            "erpproduction.x",
        ] {
            assert!(production_label(host).is_some(), "{host}");
        }
        for host in [
            "nonprod.x",
            "preprod01",
            "product.x",
            "prodapp",
            "reproduce",
            "x1",
        ] {
            assert_eq!(production_label(host), None, "{host}");
        }
    }

    #[test]
    fn deny_wins() {
        let mut p = OriginPolicy::with_allowed(parse_list("*").unwrap());
        assert!(p.check("https://anything.org/").is_ok());
        p.deny = parse_list("*.live.corp.org").unwrap();
        assert!(
            p.check("https://a.live.corp.org/")
                .unwrap_err()
                .contains("--deny-origins")
        );
        assert!(p.summary().contains("denied: *.live.corp.org"));
    }
}
