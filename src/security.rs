//! Passive security checks during a normal test run. Nothing here sends a request of its own:
//! it reads the responses, cookies, console and DOM the run already produced. It supports a
//! pen test (catches the common header/cookie/disclosure findings early); it does not replace
//! one.

use serde::{Deserialize, Serialize};

use crate::observe::enum_str;
use crate::observe::{Observations, ResponseInfo};
use crate::tab::Tab;

/// Mask what a finding repeats from the page before it reaches a report: query values that are
/// sensitive by name or by pattern, and personal data anywhere in the title, evidence and URL.
/// Every analyzer calls it, so a page URL like `/records?ssn=...` never shows the full value.
pub fn mask_finding(f: &mut Finding) {
    let sc = crate::sensitive::Scanner::default_ref();
    f.url = crate::trace::mask_url(sc, &f.url);
    f.title = crate::leaks::mask_secrets(&sc.mask_text(&f.title));
    f.evidence = crate::leaks::mask_secrets(&sc.mask_text(&f.evidence));
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Info,
    Low,
    Medium,
    High,
}

impl Severity {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s.to_ascii_lowercase().as_str() {
            "info" => Severity::Info,
            "low" => Severity::Low,
            "medium" | "med" => Severity::Medium,
            "high" => Severity::High,
            _ => return None,
        })
    }
    pub fn label(self) -> &'static str {
        match self {
            Severity::Info => "INFO",
            Severity::Low => "LOW",
            Severity::Medium => "MEDIUM",
            Severity::High => "HIGH",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Finding {
    pub id: String,
    pub severity: Severity,
    pub title: String,
    pub detail: String,
    pub evidence: String,
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecurityReport {
    pub url: String,
    pub findings: Vec<Finding>,
    pub note: String,
}

pub const NOTE: &str = "Passive checks from one test run (headers, cookies, TLS, mixed content, \
disclosure in URLs/console/storage, form settings). They support a pen test, they do not replace one.";

impl SecurityReport {
    pub fn max_severity(&self) -> Option<Severity> {
        self.findings.iter().map(|f| f.severity).max()
    }

    pub fn at_least(&self, s: Severity) -> Vec<&Finding> {
        self.findings.iter().filter(|f| f.severity >= s).collect()
    }

    /// Fail a test when anything at or above `s` was found.
    pub fn assert_below(&self, s: Severity) -> anyhow::Result<()> {
        let bad = self.at_least(s);
        if bad.is_empty() {
            return Ok(());
        }
        let list = bad
            .iter()
            .map(|f| format!("[{}] {}: {}", f.severity.label(), f.id, f.title))
            .collect::<Vec<_>>()
            .join("\n");
        anyhow::bail!(
            "{} security finding(s) at {} or above:\n{list}",
            bad.len(),
            s.label()
        )
    }

    pub fn to_markdown(&self) -> String {
        let mut out = format!("# Security findings for {}\n\n{}\n\n", self.url, self.note);
        if self.findings.is_empty() {
            out.push_str("No findings.\n");
            return out;
        }
        out.push_str("| Severity | Check | Finding | Evidence |\n|---|---|---|---|\n");
        for f in &self.findings {
            out.push_str(&format!(
                "| {} | {} | {} | {} |\n",
                f.severity.label(),
                f.id,
                f.title.replace('|', "\\|"),
                f.evidence.replace('|', "\\|").replace('\n', " ")
            ));
        }
        out.push('\n');
        for f in &self.findings {
            out.push_str(&format!(
                "- **{}** ({}): {}\n",
                f.id,
                f.severity.label(),
                f.detail
            ));
        }
        out
    }
}

/// DOM facts from `window.__pneumatic.securityFacts()`.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PageFacts {
    pub url: String,
    pub origin: String,
    pub is_secure_context: bool,
    pub password: Vec<PasswordField>,
    pub forms: Vec<FormFact>,
    pub meta_csp: Vec<String>,
    pub blank_no_opener: usize,
    pub storage_keys: Vec<String>,
    pub inline_handlers: usize,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PasswordField {
    pub name: String,
    pub autocomplete: String,
    pub form_autocomplete: String,
    pub form_action: String,
    pub form_method: String,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct FormFact {
    pub action: String,
    pub method: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CookieFact {
    pub name: String,
    pub domain: String,
    pub secure: bool,
    pub http_only: bool,
    /// "Strict", "Lax", "None" or empty when not set
    pub same_site: String,
}

/// Run the checks on what this tab has seen so far (since it opened, or since
/// `clear_observations`). Call it after the page has loaded and the flow has run.
pub async fn scan(tab: &Tab) -> anyhow::Result<SecurityReport> {
    let facts_v = tab.helpers("L.securityFacts()").await?;
    let facts: PageFacts = serde_json::from_value(facts_v).unwrap_or_default();
    let cookies = tab
        .page()
        .get_cookies()
        .await?
        .into_iter()
        .map(|c| CookieFact {
            name: c.name,
            domain: c.domain,
            secure: c.secure,
            http_only: c.http_only,
            same_site: c.same_site.as_ref().map(enum_str).unwrap_or_default(),
        })
        .collect::<Vec<_>>();
    let obs = tab.observations();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    let findings = analyze(&facts, &obs, &cookies, now);
    Ok(SecurityReport {
        url: facts.url.clone(),
        findings,
        note: NOTE.into(),
    })
}

fn f(
    id: &str,
    sev: Severity,
    title: &str,
    detail: &str,
    evidence: impl Into<String>,
    url: &str,
) -> Finding {
    Finding {
        id: id.into(),
        severity: sev,
        title: title.into(),
        detail: detail.into(),
        evidence: evidence.into(),
        url: url.into(),
    }
}

fn is_local(url: &str) -> bool {
    let host = url
        .split("://")
        .nth(1)
        .unwrap_or("")
        .split(['/', ':', '?', '#'])
        .next()
        .unwrap_or("");
    host == "localhost" || host.starts_with("127.") || host == "[::1]"
}

fn csp_directive<'a>(csp: &'a str, name: &str) -> Option<&'a str> {
    csp.split(';').map(str::trim).find_map(|d| {
        let mut it = d.splitn(2, char::is_whitespace);
        let n = it.next()?;
        n.eq_ignore_ascii_case(name)
            .then(|| it.next().unwrap_or("").trim())
    })
}

const SESSION_HINTS: [&str; 9] = [
    "session",
    "auth",
    "token",
    "jwt",
    "sid",
    ".aspnetcore",
    "asp.net_sessionid",
    "identity",
    "login",
];

pub(crate) fn looks_like_session(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    SESSION_HINTS.iter().any(|h| n.contains(h))
}

/// `123-45-6789` anywhere in the text.
pub fn has_ssn(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() < 11 {
        return false;
    }
    for i in 0..=b.len() - 11 {
        let w = &b[i..i + 11];
        let digits = |r: std::ops::Range<usize>| w[r].iter().all(u8::is_ascii_digit);
        if digits(0..3) && w[3] == b'-' && digits(4..6) && w[6] == b'-' && digits(7..11) {
            let before_ok = i == 0 || !b[i - 1].is_ascii_digit();
            let after_ok = i + 11 == b.len() || !b[i + 11].is_ascii_digit();
            if before_ok && after_ok {
                return true;
            }
        }
    }
    false
}

/// A JSON Web Token (`eyJ...`.`...`.`...`).
pub fn has_jwt(s: &str) -> bool {
    s.match_indices("eyJ").any(|(i, _)| {
        let tok: String = s[i..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            .collect();
        tok.split('.').filter(|p| p.len() >= 4).count() >= 3
    })
}

fn query_params(url: &str) -> Vec<(String, String)> {
    let q = url.split_once('?').map(|x| x.1).unwrap_or("");
    let q = q.split('#').next().unwrap_or("");
    q.split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (k.to_ascii_lowercase(), v.to_string())
        })
        .collect()
}

const SECRET_PARAMS: [&str; 7] = ["password", "passwd", "pwd", "pass", "secret", "ssn", "pin"];
const TOKEN_PARAMS: [&str; 9] = [
    "token",
    "access_token",
    "id_token",
    "refresh_token",
    "apikey",
    "api_key",
    "session",
    "sessionid",
    "auth",
];

pub fn analyze(
    facts: &PageFacts,
    obs: &Observations,
    cookies: &[CookieFact],
    now_secs: f64,
) -> Vec<Finding> {
    let mut out = Vec::new();
    let url = facts.url.as_str();
    let https = url.starts_with("https://");
    let local = is_local(url);
    let doc: Option<&ResponseInfo> = obs
        .responses
        .iter()
        .rev()
        .find(|r| r.resource_type == "Document" && same_page(&r.url, url))
        .or_else(|| obs.last_document());
    let h = |name: &str| doc.and_then(|d| d.headers.get(name)).map(String::as_str);

    // --- transport ---
    if url.starts_with("http://") {
        if local {
            out.push(f(
                "transport.http",
                Severity::Info,
                "Page served over plain HTTP (localhost)",
                "Fine for local tests; the real server must use HTTPS.",
                url,
                url,
            ));
        } else {
            out.push(f(
                "transport.http",
                Severity::High,
                "Page served over plain HTTP",
                "Credentials, session cookies and personal data travel unencrypted.",
                url,
                url,
            ));
        }
    }
    if let Some(tls) = doc.and_then(|d| d.tls.as_ref()) {
        let p = tls.protocol.to_ascii_uppercase();
        if p.contains("SSL") || p == "TLS 1" || p == "TLS 1.0" || p == "TLS 1.1" {
            out.push(f(
                "tls.old_protocol",
                Severity::High,
                "Outdated TLS version",
                "TLS 1.0/1.1 and SSL are deprecated; require TLS 1.2 or 1.3.",
                tls.protocol.clone(),
                url,
            ));
        }
        if tls.valid_to > 0.0 {
            let days = (tls.valid_to - now_secs) / 86400.0;
            if days < 0.0 {
                out.push(f(
                    "tls.cert_expired",
                    Severity::High,
                    "Certificate has expired",
                    "The server certificate is past its end date.",
                    format!("{} (issuer {})", tls.subject, tls.issuer),
                    url,
                ));
            } else if days < 30.0 {
                out.push(f(
                    "tls.cert_expiring",
                    Severity::Medium,
                    "Certificate expires within 30 days",
                    "Renew before it lapses.",
                    format!("{} expires in {:.0} days", tls.subject, days),
                    url,
                ));
            }
        }
    }
    if let Some(d) = doc
        && https
        && d.security_state != "secure"
        && !d.security_state.is_empty()
    {
        out.push(f("tls.state", Severity::Medium, "Browser does not rate the page as secure",
                "Chrome's security state for the page is not 'secure' (certificate or mixed content problem).",
                d.security_state.clone(), url));
    }

    // --- headers (only when we saw the document response) ---
    if doc.is_some() {
        let csp = h("content-security-policy")
            .map(String::from)
            .or_else(|| facts.meta_csp.first().cloned());
        match &csp {
            None => out.push(f("header.csp_missing", Severity::Medium, "No Content-Security-Policy",
                "A CSP limits the damage of any XSS. Blazor Server works with a CSP that allows its own scripts and the websocket.",
                "header absent", url)),
            Some(c) => {
                let scripts = csp_directive(c, "script-src").or_else(|| csp_directive(c, "default-src")).unwrap_or("");
                if scripts.contains("'unsafe-inline'") && !scripts.contains("'nonce-") && !scripts.contains("'sha") {
                    out.push(f("header.csp_unsafe_inline", Severity::Low, "CSP allows inline scripts",
                        "'unsafe-inline' in script-src lets injected inline script run.", truncate(c, 300), url));
                }
                if scripts.contains("'unsafe-eval'") {
                    out.push(f("header.csp_unsafe_eval", Severity::Low, "CSP allows eval",
                        "'unsafe-eval' in script-src. Blazor WebAssembly needs 'wasm-unsafe-eval', not 'unsafe-eval'.", truncate(c, 300), url));
                }
            }
        }
        let frame_ancestors = csp
            .as_deref()
            .and_then(|c| csp_directive(c, "frame-ancestors"));
        if h("x-frame-options").is_none() && frame_ancestors.is_none() {
            out.push(f(
                "header.clickjacking",
                Severity::Medium,
                "Page can be framed by other sites",
                "Neither X-Frame-Options nor CSP frame-ancestors is set (clickjacking).",
                "both absent",
                url,
            ));
        }
        if https {
            match h("strict-transport-security") {
                None => out.push(f(
                    "header.hsts_missing",
                    Severity::Medium,
                    "No Strict-Transport-Security",
                    "Without HSTS a first visit can be downgraded to HTTP.",
                    "header absent",
                    url,
                )),
                Some(v) => {
                    let age = v
                        .split(';')
                        .find_map(|p| p.trim().strip_prefix("max-age="))
                        .and_then(|s| s.trim_matches('"').parse::<u64>().ok())
                        .unwrap_or(0);
                    if age < 15_552_000 {
                        out.push(f("header.hsts_short", Severity::Low, "HSTS max-age under 180 days",
                            "Common guidance is at least 15552000 seconds (180 days), often one year.", v.to_string(), url));
                    }
                }
            }
        }
        if !h("x-content-type-options").is_some_and(|v| v.eq_ignore_ascii_case("nosniff")) {
            out.push(f(
                "header.nosniff",
                Severity::Low,
                "No X-Content-Type-Options: nosniff",
                "Browsers may MIME-sniff responses into script.",
                h("x-content-type-options")
                    .unwrap_or("header absent")
                    .to_string(),
                url,
            ));
        }
        match h("referrer-policy") {
            None => out.push(f("header.referrer_policy", Severity::Low, "No Referrer-Policy",
                "URLs (which may hold IDs) can leak to other sites in the Referer header. Browsers default to strict-origin-when-cross-origin.",
                "header absent", url)),
            Some(v) if v.contains("unsafe-url") => out.push(f("header.referrer_policy", Severity::Medium, "Referrer-Policy sends full URLs everywhere",
                "unsafe-url sends the full URL to every site.", v.to_string(), url)),
            _ => {}
        }
        if h("permissions-policy").is_none() {
            out.push(f("header.permissions_policy", Severity::Info, "No Permissions-Policy",
                "Optional hardening: turn off camera, microphone, geolocation and similar features the app does not use.", "header absent", url));
        }
        for name in [
            "server",
            "x-powered-by",
            "x-aspnet-version",
            "x-aspnetmvc-version",
        ] {
            if let Some(v) = h(name) {
                let versioned = v.chars().any(|c| c.is_ascii_digit());
                let sev = if versioned || name.starts_with("x-aspnet") {
                    Severity::Low
                } else {
                    Severity::Info
                };
                out.push(f(
                    "header.version_disclosure",
                    sev,
                    "Server software disclosed in headers",
                    "Version details help attackers pick exploits; remove or blank the header.",
                    format!("{name}: {v}"),
                    url,
                ));
            }
        }
        if https && !h("cache-control").is_some_and(|v| v.contains("no-store")) {
            out.push(f("header.cache", Severity::Low, "Page may be cached",
                "Pages showing personal data should send Cache-Control: no-store so they are not kept on shared machines.",
                h("cache-control").unwrap_or("header absent").to_string(), url));
        }
    }

    // CORS on any response we kept headers for
    for r in &obs.responses {
        let Some(acao) = r.headers.get("access-control-allow-origin") else {
            continue;
        };
        let creds = r
            .headers
            .get("access-control-allow-credentials")
            .is_some_and(|v| v.eq_ignore_ascii_case("true"));
        if acao == "*" && creds {
            out.push(f(
                "cors.wildcard_credentials",
                Severity::High,
                "CORS allows any origin with credentials",
                "Any site could read authenticated responses.",
                crate::trace::mask_url(crate::sensitive::Scanner::default_ref(), &r.url),
                url,
            ));
        } else if acao == "null" {
            out.push(f(
                "cors.null_origin",
                Severity::Medium,
                "CORS allows the 'null' origin",
                "Sandboxed iframes and local files can read the response.",
                crate::trace::mask_url(crate::sensitive::Scanner::default_ref(), &r.url),
                url,
            ));
        } else if acao == "*" && (r.resource_type == "XHR" || r.resource_type == "Fetch") {
            out.push(f(
                "cors.wildcard",
                Severity::Low,
                "API allows any origin",
                "Fine for public data only.",
                crate::trace::mask_url(crate::sensitive::Scanner::default_ref(), &r.url),
                url,
            ));
        }
    }

    // --- cookies ---
    for c in cookies {
        let session = looks_like_session(&c.name);
        if https && !c.secure {
            out.push(f(
                "cookie.secure",
                if session {
                    Severity::High
                } else {
                    Severity::Medium
                },
                "Cookie without Secure flag",
                "It can be sent over plain HTTP.",
                format!("{} ({})", c.name, c.domain),
                url,
            ));
        }
        if session && !c.http_only {
            out.push(f(
                "cookie.httponly",
                Severity::Medium,
                "Session-like cookie readable from JavaScript",
                "Without HttpOnly an XSS can steal it.",
                format!("{} ({})", c.name, c.domain),
                url,
            ));
        }
        if c.same_site.eq_ignore_ascii_case("none") && !c.secure {
            out.push(f(
                "cookie.samesite_none",
                Severity::Medium,
                "SameSite=None without Secure",
                "Browsers reject or downgrade it, and it is sent on cross-site requests.",
                c.name.clone(),
                url,
            ));
        } else if c.same_site.is_empty() && session {
            out.push(f(
                "cookie.samesite_missing",
                Severity::Low,
                "Session-like cookie without SameSite",
                "Set SameSite=Lax or Strict to limit CSRF.",
                c.name.clone(),
                url,
            ));
        }
    }

    // --- mixed content ---
    for m in &obs.mixed_content {
        let sev = if m.kind.to_ascii_lowercase().contains("optionally") {
            Severity::Medium
        } else {
            Severity::High
        };
        out.push(f(
            "transport.mixed_content",
            sev,
            "Mixed content (HTTP resource on HTTPS page)",
            "Plain-HTTP resources can be read or altered in transit.",
            format!("{} {}", m.resource_type, m.url),
            url,
        ));
    }

    // --- sensitive data in URLs ---
    let mut urls: Vec<&str> = vec![url];
    urls.extend(obs.responses.iter().map(|r| r.url.as_str()));
    let mut seen = std::collections::BTreeSet::new();
    for u in urls {
        for (k, v) in query_params(u) {
            let (sev, title) = if SECRET_PARAMS.contains(&k.as_str()) {
                (Severity::High, "Secret in URL query string")
            } else if TOKEN_PARAMS.contains(&k.as_str()) {
                (Severity::Medium, "Token or session id in URL query string")
            } else if has_ssn(&v) {
                (Severity::High, "SSN-like value in URL")
            } else if has_jwt(&v) {
                (Severity::Medium, "JWT in URL query string")
            } else {
                continue;
            };
            if seen.insert((k.clone(), title)) {
                out.push(f(
                    "disclosure.url",
                    sev,
                    title,
                    "URLs end up in logs, history and Referer headers.",
                    format!("parameter `{k}` in {}", strip_query_values(u)),
                    url,
                ));
            }
        }
    }

    // --- console ---
    let mut errors = Vec::new();
    let mut stack_shown = false;
    let mut secret_shown = false;
    for c in &obs.console {
        let t = &c.text;
        let lower = t.to_ascii_lowercase();
        if !secret_shown
            && (has_ssn(t)
                || has_jwt(t)
                || lower.contains("password=")
                || lower.contains("password:")
                || lower.contains("bearer "))
        {
            secret_shown = true;
            out.push(f(
                "disclosure.console",
                Severity::Medium,
                "Sensitive-looking data in the browser console",
                "Console output is visible to anyone with devtools and often ends up in logs.",
                redact(t),
                url,
            ));
        }
        let dotnet_stack = (t.contains("   at ") || t.contains("\n   at "))
            && (t.contains("System.") || t.contains("Microsoft.") || t.contains("Exception"));
        if !stack_shown
            && (dotnet_stack
                || lower.contains("detailederrors")
                || lower.contains("unhandled exception rendering component"))
        {
            stack_shown = true;
            out.push(f("disclosure.stack_trace", Severity::Medium, "Server error details shown to the browser",
                "Stack traces reveal code and library versions. For Blazor Server, make sure DetailedErrors is off in production.",
                truncate(t, 300), url));
        }
        if lower.contains("content security policy")
            || c.source == "violation" && lower.contains("csp")
        {
            out.push(f(
                "csp.violation",
                Severity::Info,
                "CSP violation reported",
                "The page tried something the CSP blocks.",
                truncate(t, 300),
                url,
            ));
        }
        if matches!(c.level.as_str(), "error" | "exception" | "assert") {
            errors.push(truncate(t, 160));
        }
    }
    if !errors.is_empty() {
        out.push(f(
            "console.errors",
            Severity::Info,
            &format!("{} console error(s)", errors.len()),
            "Errors in the console often point at broken or flaky behaviour.",
            errors
                .iter()
                .take(5)
                .cloned()
                .collect::<Vec<_>>()
                .join(" || "),
            url,
        ));
    }

    // --- forms and storage ---
    for p in &facts.password {
        let ac = if p.autocomplete.is_empty() {
            &p.form_autocomplete
        } else {
            &p.autocomplete
        };
        if !matches!(ac.as_str(), "off" | "new-password") {
            out.push(f("form.password_autocomplete", Severity::Low, "Password field allows autocomplete",
                "Pen tests usually flag this. Modern browsers may still offer to save it; agree the expected setting with the testers.",
                format!("field `{}` autocomplete=`{}`", p.name, ac), url));
        }
        if p.form_action.starts_with("http://") {
            out.push(f(
                "form.password_http_action",
                Severity::High,
                "Password form posts over HTTP",
                "The password is sent unencrypted.",
                p.form_action.clone(),
                url,
            ));
        }
        if p.form_method == "get" && !p.form_action.is_empty() {
            out.push(f(
                "form.password_get",
                Severity::High,
                "Password form uses GET",
                "The password ends up in the URL.",
                format!("action {}", p.form_action),
                url,
            ));
        }
    }
    for fm in &facts.forms {
        if https && fm.action.starts_with("http://") {
            out.push(f(
                "form.http_action",
                Severity::High,
                "Form on HTTPS page posts to HTTP",
                "Form data leaves unencrypted.",
                fm.action.clone(),
                url,
            ));
        }
    }
    let tokens: Vec<&String> = facts
        .storage_keys
        .iter()
        .filter(|k| {
            let k = k.to_ascii_lowercase();
            ["token", "jwt", "auth", "session", "password", "secret"]
                .iter()
                .any(|h| k.contains(h))
        })
        .collect();
    if !tokens.is_empty() {
        out.push(f(
            "storage.tokens",
            Severity::Medium,
            "Token-like keys in localStorage/sessionStorage",
            "Web storage is readable by any script on the page, so an XSS can take them.",
            tokens
                .iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(", "),
            url,
        ));
    }
    if facts.blank_no_opener > 0 {
        out.push(f("link.noopener", Severity::Info, "target=_blank links without rel=noopener",
            "Modern browsers add noopener by default; older ones let the new page control this one.", format!("{} link(s)", facts.blank_no_opener), url));
    }

    out.iter_mut().for_each(mask_finding);
    out.sort_by(|a, b| b.severity.cmp(&a.severity).then(a.id.cmp(&b.id)));
    out
}

fn same_page(a: &str, b: &str) -> bool {
    let strip = |s: &str| {
        s.split('#')
            .next()
            .unwrap_or("")
            .trim_end_matches('/')
            .to_string()
    };
    strip(a) == strip(b)
}

fn truncate(s: &str, n: usize) -> String {
    if s.len() <= n {
        return s.to_string();
    }
    let mut e = n;
    while !s.is_char_boundary(e) {
        e -= 1;
    }
    format!("{}…", &s[..e])
}

fn strip_query_values(u: &str) -> String {
    match u.split_once('?') {
        None => u.to_string(),
        Some((base, q)) => {
            let keys: Vec<&str> = q
                .split('&')
                .map(|p| p.split('=').next().unwrap_or(""))
                .collect();
            format!(
                "{base}?{}",
                keys.iter()
                    .map(|k| format!("{k}=…"))
                    .collect::<Vec<_>>()
                    .join("&")
            )
        }
    }
}

/// Keep the shape of a console line but hide the values themselves.
fn redact(s: &str) -> String {
    let mut out = String::new();
    let s = crate::leaks::mask_secrets(s);
    for word in truncate(&s, 300).split_inclusive(char::is_whitespace) {
        if has_ssn(word) || has_jwt(word) {
            out.push_str("[redacted] ");
        } else {
            out.push_str(word);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::observe::{ConsoleEntry, MixedRequest, TlsInfo};
    use std::collections::BTreeMap;

    fn doc(url: &str, headers: &[(&str, &str)]) -> ResponseInfo {
        ResponseInfo {
            url: url.into(),
            status: 200,
            request_id: String::new(),
            time: 0.0,
            mime: "text/html".into(),
            resource_type: "Document".into(),
            headers: headers
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect::<BTreeMap<_, _>>(),
            security_state: "secure".into(),
            tls: Some(TlsInfo {
                protocol: "TLS 1.3".into(),
                valid_to: 2e9,
                ..Default::default()
            }),
        }
    }

    fn ids(v: &[Finding]) -> Vec<&str> {
        v.iter().map(|f| f.id.as_str()).collect()
    }

    #[test]
    fn hardened_page_has_no_medium_or_high() {
        let url = "https://app.example.test/records";
        let obs = Observations {
            responses: vec![doc(
                url,
                &[
                    (
                        "content-security-policy",
                        "default-src 'self'; frame-ancestors 'none'",
                    ),
                    (
                        "strict-transport-security",
                        "max-age=31536000; includeSubDomains",
                    ),
                    ("x-content-type-options", "nosniff"),
                    ("referrer-policy", "strict-origin-when-cross-origin"),
                    ("permissions-policy", "camera=()"),
                    ("cache-control", "no-store"),
                ],
            )],
            ..Default::default()
        };
        let facts = PageFacts {
            url: url.into(),
            ..Default::default()
        };
        let cookies = vec![CookieFact {
            name: ".AspNetCore.Cookies".into(),
            domain: "app".into(),
            secure: true,
            http_only: true,
            same_site: "Strict".into(),
        }];
        let out = analyze(&facts, &obs, &cookies, 1.7e9);
        assert!(
            out.iter().all(|f| f.severity < Severity::Medium),
            "{:?}",
            ids(&out)
        );
        assert!(out.is_empty(), "{:?}", ids(&out));
    }

    #[test]
    fn bare_page_flags_the_usual_pen_test_items() {
        let url = "https://app.example.test/login?token=abc";
        let obs = Observations {
            responses: vec![doc(url, &[("server", "Microsoft-IIS/10.0"), ("x-powered-by", "ASP.NET")])],
            console: vec![ConsoleEntry { time: 0.0, level: "error".into(), source: "console".into(),
                text: "Unhandled exception rendering component: Object reference not set\n   at Foo.Bar() in System.Private".into(), url: String::new() }],
            mixed_content: vec![MixedRequest { url: "http://cdn.example.test/a.js".into(), kind: "blockable".into(), resource_type: "Script".into() }],
            dropped: 0,
            referers: vec![],
            methods: vec![],
            requests: vec![],
            pending: Default::default(),
            ..Default::default()
        };
        let facts = PageFacts {
            url: url.into(),
            password: vec![PasswordField {
                name: "pw".into(),
                form_method: "post".into(),
                ..Default::default()
            }],
            storage_keys: vec!["access_token".into()],
            ..Default::default()
        };
        let cookies = vec![CookieFact {
            name: "ASP.NET_SessionId".into(),
            domain: "app".into(),
            secure: false,
            http_only: false,
            same_site: String::new(),
        }];
        let out = analyze(&facts, &obs, &cookies, 1.7e9);
        let got = ids(&out);
        for want in [
            "header.csp_missing",
            "header.clickjacking",
            "header.hsts_missing",
            "header.nosniff",
            "header.version_disclosure",
            "cookie.secure",
            "cookie.httponly",
            "transport.mixed_content",
            "disclosure.url",
            "disclosure.stack_trace",
            "form.password_autocomplete",
            "storage.tokens",
            "console.errors",
        ] {
            assert!(got.contains(&want), "missing {want} in {got:?}");
        }
        assert_eq!(out[0].severity, Severity::High, "sorted high first");
    }

    #[test]
    fn plain_http_is_high_except_localhost() {
        let obs = Observations::default();
        let remote = analyze(
            &PageFacts {
                url: "http://records.example.test/".into(),
                ..Default::default()
            },
            &obs,
            &[],
            0.0,
        );
        assert_eq!(remote[0].severity, Severity::High);
        let local = analyze(
            &PageFacts {
                url: "http://127.0.0.1:8080/".into(),
                ..Default::default()
            },
            &obs,
            &[],
            0.0,
        );
        assert_eq!(local[0].severity, Severity::Info);
    }

    #[test]
    fn old_tls_and_expiring_cert() {
        let url = "https://old.example.test/";
        let mut d = doc(url, &[]);
        d.tls = Some(TlsInfo {
            protocol: "TLS 1.1".into(),
            valid_to: 1_000_000.0 + 10.0 * 86400.0,
            subject: "old".into(),
            ..Default::default()
        });
        let obs = Observations {
            responses: vec![d],
            ..Default::default()
        };
        let out = analyze(
            &PageFacts {
                url: url.into(),
                ..Default::default()
            },
            &obs,
            &[],
            1_000_000.0,
        );
        let got = ids(&out);
        assert!(got.contains(&"tls.old_protocol"));
        assert!(got.contains(&"tls.cert_expiring"));
    }

    #[test]
    fn detectors() {
        assert!(has_ssn("customer 123-45-6789 updated"));
        assert!(!has_ssn("order 1123-45-67890"));
        assert!(has_jwt(
            "Bearer eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.c2lnbmF0dXJl"
        ));
        assert!(!has_jwt("eyJust a word"));
        assert_eq!(
            csp_directive(
                "default-src 'self'; script-src 'self' 'unsafe-inline'",
                "script-src"
            ),
            Some("'self' 'unsafe-inline'")
        );
        assert_eq!(
            redact("ssn 123-45-6789 found").trim(),
            "ssn [redacted] found"
        );
    }

    #[test]
    fn report_assert_and_markdown() {
        let r = SecurityReport {
            url: "https://x.test".into(),
            findings: vec![
                f("a", Severity::Low, "t", "d", "e", "u"),
                f("b", Severity::High, "t|2", "d", "e", "u"),
            ],
            note: NOTE.into(),
        };
        assert!(r.assert_below(Severity::High).is_err());
        assert!(r.assert_below(Severity::Medium).is_err());
        let ok = SecurityReport {
            findings: vec![f("a", Severity::Low, "t", "d", "e", "u")],
            ..r.clone()
        };
        assert!(ok.assert_below(Severity::Medium).is_ok());
        assert!(r.to_markdown().contains("t\\|2"));
    }
}
