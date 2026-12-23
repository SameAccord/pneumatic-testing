//! Cross-site request forgery (CSRF) checks on requests that change data. **This acts on the
//! app**: it sends the test's POST, PUT and PATCH requests again, so records get created or
//! changed a second time. Off unless the caller passes `allow_active: true` (pneumatic-mcp needs
//! `--allow-active-checks`). Test environments and test accounts only.
//!
//! Every same-origin write the tab recorded (form posts, XHR and fetch calls) is replayed as the
//! signed-in user, in a fresh context:
//!
//! 1. **as recorded**, to see what success looks like (status and where it ends);
//! 2. **as another site would send it**: no antiforgery token (header or form/JSON field
//!    removed), a foreign `Origin` and `Referer`, only the headers a cross-site form may send,
//!    and a `text/plain` body type when the original was JSON. This must be refused.
//!
//! When the attack is refused and `diagnose` is on (the default), two more replays tell which
//! defense held: without the token from the app's own origin, and with the token from the
//! foreign origin.
//!
//! Tokens are found by name: `__RequestVerificationToken` / `RequestVerificationToken` (ASP.NET
//! Core), `X-CSRF-Token`, `X-XSRF-Token`, `_csrf`, `csrf_token`, `csrfmiddlewaretoken`,
//! `authenticity_token`, plus `token_names`. Blazor Server form events travel over the SignalR
//! circuit and are not HTTP writes: this covers static SSR forms, MVC and Razor Pages posts,
//! and APIs. Reports name URLs (masked), methods and statuses, never bodies.

use std::collections::BTreeMap;

use anyhow::{Context as _, Result, bail};
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::access;
use crate::driver::Driver;
use crate::observe::WriteSeen;
use crate::route::{Overrides, Route};
use crate::security::{Finding, SecurityReport, Severity, mask_finding};
use crate::storage_state::StorageState;
use crate::tab::Tab;

pub const NOTE: &str = "Active check on a test environment: requests that change data were \
sent again as the same user, as recorded and as another site would send them (no antiforgery \
token, foreign Origin). Each replay changes data again. Supports a pen test, does not replace one.";

/// The `Origin` the forged requests claim. `.invalid` never resolves, so nothing is sent there.
pub const FOREIGN_ORIGIN: &str = "https://pneumatic-csrf.invalid";

fn d_methods() -> Vec<String> {
    vec!["POST".into(), "PUT".into(), "PATCH".into()]
}
fn d_max() -> usize {
    10
}
fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CsrfSpec {
    /// Methods to replay. Default POST, PUT, PATCH (DELETE only when you add it).
    #[serde(default = "d_methods")]
    pub methods: Vec<String>,
    /// URLs never replayed: by default anything that looks like logout, delete, reset...
    #[serde(default = "access::default_skip")]
    pub skip: Vec<String>,
    /// More header or field names that carry an antiforgery token.
    #[serde(default)]
    pub token_names: Vec<String>,
    /// At most this many distinct requests. Default 10.
    #[serde(default = "d_max")]
    pub max_requests: usize,
    /// When the attack is refused, find out which defense held (two more replays). Default true.
    #[serde(default = "yes")]
    pub diagnose: bool,
}

impl Default for CsrfSpec {
    fn default() -> Self {
        serde_json::from_str("{}").expect("defaults")
    }
}

impl CsrfSpec {
    pub fn from_file(path: &std::path::Path) -> Result<Self> {
        let s =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        serde_json::from_str(&s).with_context(|| format!("parsing {}", path.display()))
    }
}

#[derive(Debug, Clone)]
pub struct CsrfCheck {
    pub allow_active: bool,
    pub spec: CsrfSpec,
}

// ------------------------------------------------------------------------------------------
// building the requests

/// One request to send.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Send {
    pub url: String,
    pub method: String,
    /// headers to set from the page (forbidden ones are left out)
    pub headers: BTreeMap<String, String>,
    pub body: Option<Vec<u8>>,
    /// `Origin` and `Referer` to claim, when not the page's own
    pub origin: Option<String>,
}

fn token_re(extra: &[String]) -> Regex {
    let mut alts = vec![
        r"__requestverificationtoken".to_string(),
        r"requestverificationtoken".into(),
        r"x-?(csrf|xsrf)(-?token)?".into(),
        r"(csrf|xsrf)(_?token)?".into(),
        r"_csrf".into(),
        r"csrfmiddlewaretoken".into(),
        r"authenticity_token".into(),
        r"_token".into(),
        r"anti-?forgery.*".into(),
    ];
    alts.extend(extra.iter().map(|e| regex::escape(&e.to_ascii_lowercase())));
    Regex::new(&format!("(?i)^({})$", alts.join("|"))).expect("token regex")
}

/// Headers a page may not set on `fetch`; the browser adds its own.
fn forbidden(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    matches!(
        n.as_str(),
        "accept-charset"
            | "accept-encoding"
            | "connection"
            | "content-length"
            | "cookie"
            | "cookie2"
            | "date"
            | "dnt"
            | "expect"
            | "host"
            | "keep-alive"
            | "origin"
            | "referer"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
            | "via"
            | "user-agent"
            | "authorization"
    ) || n.starts_with("sec-")
        || n.starts_with("proxy-")
        || n.starts_with("access-control-request-")
}

/// Headers a cross-site form or `no-cors` fetch may send.
fn simple_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "accept" | "accept-language" | "content-language" | "content-type"
    )
}

fn simple_content_type(ct: &str) -> bool {
    let base = ct
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    matches!(
        base.as_str(),
        "application/x-www-form-urlencoded" | "multipart/form-data" | "text/plain"
    )
}

/// Remove token fields from a body. Returns the new body and whether anything was removed.
pub fn strip_body(content_type: &str, body: &[u8], token: &Regex) -> (Vec<u8>, bool) {
    let ct = content_type.to_ascii_lowercase();
    if ct.starts_with("application/x-www-form-urlencoded") {
        let pairs: Vec<(String, String)> = url::form_urlencoded::parse(body)
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let kept: Vec<&(String, String)> =
            pairs.iter().filter(|(k, _)| !token.is_match(k)).collect();
        if kept.len() == pairs.len() {
            return (body.to_vec(), false);
        }
        let s = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(kept.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .finish();
        return (s.into_bytes(), true);
    }
    if ct.starts_with("multipart/form-data")
        && let Some(b) = ct
            .split(';')
            .find_map(|p| p.trim().strip_prefix("boundary="))
            .map(|b| b.trim_matches('"').to_string())
    {
        // the boundary keeps its original case in the body
        let orig = content_type
            .split(';')
            .find_map(|p| {
                let p = p.trim();
                p.to_ascii_lowercase()
                    .starts_with("boundary=")
                    .then(|| p["boundary=".len()..].trim_matches('"').to_string())
            })
            .unwrap_or(b);
        let text = String::from_utf8_lossy(body);
        let sep = format!("--{orig}");
        let parts: Vec<&str> = text.split(sep.as_str()).collect();
        let name_re =
            Regex::new(r#"(?i)content-disposition:[^\r\n]*\bname="([^"]*)""#).expect("re");
        let mut removed = false;
        let kept: Vec<&str> = parts
            .iter()
            .copied()
            .filter(|p| {
                let is_token = name_re.captures(p).is_some_and(|c| token.is_match(&c[1]));
                removed |= is_token;
                !is_token
            })
            .collect();
        if !removed {
            return (body.to_vec(), false);
        }
        return (kept.join(&sep).into_bytes(), true);
    }
    if (ct.contains("json") || body.first() == Some(&b'{'))
        && let Ok(serde_json::Value::Object(mut m)) =
            serde_json::from_slice::<serde_json::Value>(body)
    {
        let before = m.len();
        m.retain(|k, _| !token.is_match(k));
        if m.len() != before {
            return (serde_json::to_vec(&m).unwrap_or_default(), true);
        }
    }
    (body.to_vec(), false)
}

/// The replays for one recorded write.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub as_recorded: Send,
    /// what another site could send: no token, foreign origin, simple headers only
    pub attack: Send,
    /// no token, the app's own origin
    pub no_token: Send,
    /// token kept, foreign origin
    pub foreign: Send,
    /// a token was found (and removed in `attack` and `no_token`)
    pub token_found: bool,
}

pub fn plan(w: &WriteSeen, token: &Regex) -> Plan {
    let headers: BTreeMap<String, String> = w
        .headers
        .iter()
        .filter(|(k, _)| !forbidden(k))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let ct = headers.get("content-type").cloned().unwrap_or_default();
    let no_token_headers: BTreeMap<String, String> = headers
        .iter()
        .filter(|(k, _)| !token.is_match(k))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let header_token = no_token_headers.len() != headers.len();
    let (stripped, body_token) = match &w.body {
        Some(b) => {
            let (s, t) = strip_body(&ct, b, token);
            (Some(s), t)
        }
        None => (None, false),
    };
    let mut attack_headers: BTreeMap<String, String> = no_token_headers
        .iter()
        .filter(|(k, _)| simple_header(k))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    if !ct.is_empty() && !simple_content_type(&ct) {
        attack_headers.insert("content-type".into(), "text/plain;charset=UTF-8".into());
    }
    let base = Send {
        url: w.url.clone(),
        method: w.method.clone(),
        headers: headers.clone(),
        body: w.body.clone(),
        origin: None,
    };
    Plan {
        attack: Send {
            headers: attack_headers,
            body: stripped.clone(),
            origin: Some(FOREIGN_ORIGIN.into()),
            ..base.clone()
        },
        no_token: Send {
            headers: no_token_headers,
            body: stripped,
            ..base.clone()
        },
        foreign: Send {
            origin: Some(FOREIGN_ORIGIN.into()),
            ..base.clone()
        },
        as_recorded: base,
        token_found: header_token || body_token,
    }
}

/// The writes to replay, distinct by method, URL and body, and notes on what was left out.
pub fn targets(
    writes: &[WriteSeen],
    page_url: &str,
    spec: &CsrfSpec,
) -> Result<(Vec<WriteSeen>, Vec<String>)> {
    let base = access::origin_of(page_url)?;
    let framework = Regex::new(access::FRAMEWORK).expect("framework regex");
    let skip = access::patterns(&spec.skip)?;
    let mut out: Vec<WriteSeen> = Vec::new();
    let (mut other, mut method, mut skipped, mut missing, mut over, mut fw) = (0, 0, 0, 0, 0, 0);
    for w in writes {
        let Ok(u) = url::Url::parse(&w.url) else {
            continue;
        };
        if !spec
            .methods
            .iter()
            .any(|m| m.eq_ignore_ascii_case(&w.method))
        {
            method += 1;
        } else if !access::same_origin(&u, &base) {
            other += 1;
        } else if framework.is_match(u.path()) {
            fw += 1;
        } else if skip.iter().any(|p| p.matches(&w.url)) {
            skipped += 1;
        } else if w.body_missing {
            missing += 1;
        } else if out
            .iter()
            .any(|o| o.method == w.method && o.url == w.url && o.body == w.body)
        {
        } else if out.len() >= spec.max_requests {
            over += 1;
        } else {
            out.push(w.clone());
        }
    }
    let mut notes = Vec::new();
    let mut note = |n: usize, what: &str| {
        if n > 0 {
            notes.push(format!("{n} {what}"));
        }
    };
    note(method, "request(s) left out: method not in `methods`");
    note(other, "request(s) left out: another origin");
    note(
        fw,
        "request(s) left out: framework traffic (SignalR negotiate and the like)",
    );
    note(
        skipped,
        "request(s) left out: match `skip` (logout, delete and the like)",
    );
    note(missing, "request(s) left out: body too large to record");
    note(over, "request(s) left out: over max_requests");
    Ok((out, notes))
}

// ------------------------------------------------------------------------------------------
// judging

/// What came back for one replay.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Answer {
    pub status: i64,
    /// where it ended after redirects
    pub final_url: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Verdict {
    Accepted,
    Refused { reason: String },
    Inconclusive { reason: String },
}

impl Verdict {
    pub fn label(&self) -> String {
        match self {
            Verdict::Accepted => "ACCEPTED".into(),
            Verdict::Refused { reason } => format!("refused ({reason})"),
            Verdict::Inconclusive { reason } => format!("inconclusive ({reason})"),
        }
    }
}

/// Whether the as-recorded replay worked; if not, nothing can be compared.
pub fn baseline_problem(b: &Answer) -> Option<String> {
    if let Some(e) = &b.error {
        return Some(format!("the replay failed: {e}"));
    }
    if !(200..400).contains(&b.status) {
        return Some(format!(
            "the replay as recorded was refused ({}); a one-time token or a stale form",
            b.status
        ));
    }
    None
}

/// Judge one replay against the as-recorded one.
pub fn verdict(baseline: &Answer, a: &Answer) -> Verdict {
    if let Some(e) = &a.error {
        return Verdict::Inconclusive { reason: e.clone() };
    }
    if (400..500).contains(&a.status) {
        return Verdict::Refused {
            reason: a.status.to_string(),
        };
    }
    if a.status >= 500 {
        return Verdict::Inconclusive {
            reason: format!("server error {}", a.status),
        };
    }
    if access::path_of(&a.final_url) != access::path_of(&baseline.final_url) {
        return Verdict::Refused {
            reason: format!("sent to {}", access::path_of(&a.final_url)),
        };
    }
    if (200..400).contains(&a.status) {
        Verdict::Accepted
    } else {
        Verdict::Inconclusive {
            reason: format!("status {}", a.status),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Row {
    /// masked
    pub url: String,
    pub method: String,
    pub token_found: bool,
    pub as_recorded: Option<i64>,
    pub attack: Option<Verdict>,
    pub no_token: Option<Verdict>,
    pub foreign_origin: Option<Verdict>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CsrfReport {
    pub rows: Vec<Row>,
    pub notes: Vec<String>,
    pub report: SecurityReport,
}

impl CsrfReport {
    pub fn to_markdown(&self) -> String {
        let mut out = String::from(
            "| Request | Token | As recorded | Forged (no token, foreign Origin) | No token | Foreign Origin |\n|---|---|---|---|---|---|\n",
        );
        let v = |x: &Option<Verdict>| x.as_ref().map(|v| v.label()).unwrap_or_else(|| "-".into());
        for r in &self.rows {
            out.push_str(&format!(
                "| {} {} | {} | {} | {} | {} | {} |\n",
                r.method,
                r.url.replace('|', "\\|"),
                if r.token_found { "found" } else { "none" },
                r.as_recorded
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| "-".into()),
                v(&r.attack),
                v(&r.no_token),
                v(&r.foreign_origin),
            ));
        }
        for n in &self.notes {
            out.push_str(&format!("\n- {n}"));
        }
        out.push_str("\n\n");
        out.push_str(&self.report.to_markdown());
        out
    }
}

/// The answers for one write, in plan order; diagnostics only when sent.
#[derive(Debug, Clone, Default)]
pub struct Answers {
    pub as_recorded: Answer,
    pub attack: Option<Answer>,
    pub no_token: Option<Answer>,
    pub foreign: Option<Answer>,
}

/// The session cookies' SameSite values decide how bad an accepted forgery is: browsers don't
/// send `Strict` or `Lax` cookies on another site's POST.
pub fn samesite_protects(state: &StorageState) -> bool {
    let sessions: Vec<_> = state
        .cookies
        .iter()
        .filter(|c| crate::security::looks_like_session(&c.name))
        .collect();
    !sessions.is_empty()
        && sessions
            .iter()
            .all(|c| matches!(c.same_site.to_ascii_lowercase().as_str(), "strict" | "lax"))
}

pub fn analyze(
    writes: &[WriteSeen],
    plans: &[Plan],
    answers: &[Answers],
    samesite: bool,
    notes: Vec<String>,
    page_url: &str,
) -> CsrfReport {
    let sc = crate::sensitive::Scanner::default_ref();
    let mask = |s: &str| crate::trace::mask_url(sc, s);
    let mut notes = notes;
    let mut rows = Vec::new();
    let mut findings = Vec::new();
    for ((w, p), a) in writes.iter().zip(plans).zip(answers) {
        let shown = mask(&w.url);
        let mut row = Row {
            url: shown.clone(),
            method: w.method.clone(),
            token_found: p.token_found,
            as_recorded: Some(a.as_recorded.status),
            attack: None,
            no_token: None,
            foreign_origin: None,
        };
        if let Some(problem) = baseline_problem(&a.as_recorded) {
            notes.push(format!("{} {shown}: not compared, {problem}", w.method));
            rows.push(row);
            continue;
        }
        let b = &a.as_recorded;
        row.attack = a.attack.as_ref().map(|x| verdict(b, x));
        row.no_token = a.no_token.as_ref().map(|x| verdict(b, x));
        row.foreign_origin = a.foreign.as_ref().map(|x| verdict(b, x));
        let what = format!("{} request", w.method);
        if row.attack == Some(Verdict::Accepted) {
            let (sev, extra) = if samesite {
                (
                    Severity::Medium,
                    " Only the SameSite attribute of the session cookie stops it today: an older browser, a cookie set without SameSite, a same-site subdomain or a top-level GET that triggers the write would get through.",
                )
            } else {
                (Severity::High, "")
            };
            findings.push(Finding {
                id: "csrf".into(),
                severity: sev,
                title: format!("A {what} that changes data is accepted when another site sends it"),
                detail: format!(
                    "Sent with the session cookie but no antiforgery token, a foreign Origin and only the headers a cross-site form may set, the request was accepted like the original. Any site the user visits could make it for them (CSRF, OWASP A01). Validate an antiforgery token on every unsafe method ([ValidateAntiForgeryToken] or AutoValidateAntiforgeryToken in ASP.NET Core) and check Origin.{extra}"
                ),
                evidence: format!(
                    "as recorded {}; forged {}; token {}",
                    a.as_recorded.status,
                    row.attack.as_ref().map(|v| v.label()).unwrap_or_default(),
                    if p.token_found { "found" } else { "none in the request" }
                ),
                url: shown.clone(),
            });
        } else {
            if p.token_found && row.no_token == Some(Verdict::Accepted) {
                findings.push(Finding {
                    id: "csrf-token-not-checked".into(),
                    severity: Severity::Low,
                    title: format!("The antiforgery token of a {what} is not checked"),
                    detail: "The request carries a token, but it was accepted without one from the app's own origin. Something else (an Origin or content-type check) stopped the forged request; validate the token too.".into(),
                    evidence: format!("no token: {}", row.no_token.as_ref().map(|v| v.label()).unwrap_or_default()),
                    url: shown.clone(),
                });
            }
            if row.foreign_origin == Some(Verdict::Accepted) {
                findings.push(Finding {
                    id: "csrf-origin-not-checked".into(),
                    severity: Severity::Info,
                    title: format!("A {what} with a foreign Origin is accepted when it carries the token"),
                    detail: "The token protects this request. Checking Origin (or Sec-Fetch-Site) as well is cheap defense in depth.".into(),
                    evidence: format!("foreign Origin: {}", row.foreign_origin.as_ref().map(|v| v.label()).unwrap_or_default()),
                    url: shown.clone(),
                });
            }
        }
        rows.push(row);
    }
    for f in &mut findings {
        mask_finding(f);
    }
    findings.sort_by_key(|f| std::cmp::Reverse(f.severity));
    CsrfReport {
        rows,
        notes,
        report: SecurityReport {
            url: mask(page_url),
            findings,
            note: NOTE.into(),
        },
    }
}

// ------------------------------------------------------------------------------------------
// the browser side

const SEND_JS: &str = r#"(async (a) => {
  try {
    const init = { method: a.method, headers: a.headers, credentials: 'include', redirect: 'follow', cache: 'no-store' };
    if (a.body !== null) init.body = Uint8Array.from(atob(a.body), c => c.charCodeAt(0));
    const r = await fetch(a.url, init);
    return { status: r.status, final_url: r.url, error: null };
  } catch (e) { return { status: -1, final_url: '', error: String(e) }; }
})"#;

async fn send(t: &Tab, s: &Send) -> Answer {
    let pattern = s.url.split('#').next().unwrap_or(&s.url).to_string();
    if let Some(o) = &s.origin {
        let r = Route::new(&pattern).map(|r| {
            r.method(&s.method).continue_with(Overrides {
                headers: vec![
                    ("Origin".into(), o.clone()),
                    ("Referer".into(), format!("{o}/")),
                ],
                ..Default::default()
            })
        });
        match r {
            Ok(r) => {
                if let Err(e) = t.route(r).await {
                    return Answer {
                        error: Some(format!("{e:#}")),
                        ..Default::default()
                    };
                }
            }
            Err(e) => {
                return Answer {
                    error: Some(format!("{e:#}")),
                    ..Default::default()
                };
            }
        }
    }
    let arg = serde_json::json!({
        "url": s.url,
        "method": s.method,
        "headers": s.headers,
        "body": s.body.as_ref().map(|b| base64::Engine::encode(&base64::engine::general_purpose::STANDARD, b)),
    });
    let r = t.eval(&format!("{SEND_JS}({arg})")).await;
    if s.origin.is_some() {
        let _ = t.unroute(&pattern).await;
    }
    match r.and_then(|v| Ok(serde_json::from_value::<Answer>(v)?)) {
        Ok(a) => a,
        Err(e) => Answer {
            error: Some(format!("{e:#}")),
            ..Default::default()
        },
    }
}

/// Replay the writes `tab` has recorded, as recorded and forged. The tab must be signed in.
pub async fn check(driver: &Driver, tab: &Tab, o: &CsrfCheck) -> Result<CsrfReport> {
    access::gate(o.allow_active)?;
    let page_url = tab.url().await?;
    let base = access::origin_of(&page_url)?;
    let (writes, notes) = targets(&tab.observations().writes, &page_url, &o.spec)?;
    if writes.is_empty() {
        bail!(
            "nothing to check: the tab has not sent any same-origin {} request yet (submit a form or save something as the signed-in user first). {}",
            o.spec.methods.join("/"),
            notes.join("; ")
        );
    }
    let token = token_re(&o.spec.token_names);
    let plans: Vec<Plan> = writes.iter().map(|w| plan(w, &token)).collect();
    let me = tab.storage_state().await?;
    let samesite = samesite_protects(&me);
    let (ctx, t) = access::fresh_tab(driver, Some(&me), &[]).await?;
    let r = async {
        // a blank page on the app's origin, so fetch is same-origin without running the app
        let blank = base.join("/__pneumatic_csrf_blank")?.to_string();
        t.route(Route::new(&blank)?.fulfill(
            200,
            "text/html",
            "<!doctype html><title>pneumatic</title>",
        ))
        .await?;
        access::allow_local_network(driver, &t, &base.origin().ascii_serialization()).await;
        t.goto(&blank).await?;
        let mut answers = Vec::with_capacity(plans.len());
        for p in &plans {
            let mut a = Answers {
                as_recorded: send(&t, &p.as_recorded).await,
                ..Default::default()
            };
            if baseline_problem(&a.as_recorded).is_none() {
                let attack = send(&t, &p.attack).await;
                let refused = !matches!(verdict(&a.as_recorded, &attack), Verdict::Accepted);
                a.attack = Some(attack);
                if refused && o.spec.diagnose {
                    if p.token_found {
                        a.no_token = Some(send(&t, &p.no_token).await);
                    }
                    a.foreign = Some(send(&t, &p.foreign).await);
                }
            }
            answers.push(a);
        }
        anyhow::Ok(answers)
    }
    .await;
    let _ = t.close().await;
    let _ = driver.close_context(ctx).await;
    let answers = r?;
    Ok(analyze(
        &writes, &plans, &answers, samesite, notes, &page_url,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(method: &str, url: &str, headers: &[(&str, &str)], body: &str) -> WriteSeen {
        WriteSeen {
            request_id: "1".into(),
            url: url.into(),
            method: method.into(),
            resource_type: "Fetch".into(),
            headers: headers
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            body: Some(body.as_bytes().to_vec()),
            body_missing: false,
        }
    }

    #[test]
    fn strips_tokens_from_forms_json_and_multipart() {
        let t = token_re(&["MyToken".into()]);
        let (b, found) = strip_body(
            "application/x-www-form-urlencoded",
            b"name=Alice&__RequestVerificationToken=abc&x=1",
            &t,
        );
        assert!(found);
        assert_eq!(String::from_utf8(b).unwrap(), "name=Alice&x=1");
        let (b, found) = strip_body(
            "application/json",
            br#"{"name":"A","_csrf":"t","mytoken":"z"}"#,
            &t,
        );
        assert!(found);
        assert_eq!(String::from_utf8(b).unwrap(), r#"{"name":"A"}"#);
        let mp = "--XyZ\r\nContent-Disposition: form-data; name=\"name\"\r\n\r\nA\r\n--XyZ\r\nContent-Disposition: form-data; name=\"__RequestVerificationToken\"\r\n\r\ntok\r\n--XyZ--\r\n";
        let (b, found) = strip_body("multipart/form-data; boundary=XyZ", mp.as_bytes(), &t);
        assert!(found);
        let s = String::from_utf8(b).unwrap();
        assert!(!s.contains("tok") && s.contains("name=\"name\"") && s.ends_with("--XyZ--\r\n"));
        let (_, found) = strip_body("text/plain", b"hello", &t);
        assert!(!found);
    }

    #[test]
    fn attack_sends_only_what_another_site_could() {
        let t = token_re(&[]);
        let w = write(
            "POST",
            "https://a.test/api/items",
            &[
                ("content-type", "application/json"),
                ("x-xsrf-token", "abc"),
                ("x-requested-with", "XMLHttpRequest"),
                ("origin", "https://a.test"),
                ("accept", "application/json"),
            ],
            r#"{"name":"A"}"#,
        );
        let p = plan(&w, &t);
        assert!(p.token_found);
        assert_eq!(p.attack.origin.as_deref(), Some(FOREIGN_ORIGIN));
        assert_eq!(
            p.attack.headers.keys().cloned().collect::<Vec<_>>(),
            vec!["accept", "content-type"]
        );
        assert_eq!(p.attack.headers["content-type"], "text/plain;charset=UTF-8");
        assert!(!p.no_token.headers.contains_key("x-xsrf-token"));
        assert!(p.no_token.headers.contains_key("x-requested-with"));
        assert!(p.foreign.headers.contains_key("x-xsrf-token"));
        assert!(
            !p.as_recorded.headers.contains_key("origin"),
            "the browser sets Origin"
        );
    }

    #[test]
    fn picks_same_origin_writes() {
        let ws = vec![
            write("POST", "https://a.test/api/items", &[], "a=1"),
            write("POST", "https://a.test/api/items", &[], "a=1"),
            write("POST", "https://a.test/api/items", &[], "a=2"),
            write("DELETE", "https://a.test/api/items/1", &[], ""),
            write("POST", "https://other.test/x", &[], ""),
            write(
                "POST",
                "https://a.test/_blazor/negotiate?negotiateVersion=1",
                &[],
                "",
            ),
            write("POST", "https://a.test/Account/Logout", &[], ""),
        ];
        let (t, notes) = targets(&ws, "https://a.test/app", &CsrfSpec::default()).unwrap();
        assert_eq!(t.len(), 2);
        let n = notes.join("\n");
        assert!(
            n.contains("method")
                && n.contains("another origin")
                && n.contains("framework")
                && n.contains("skip")
        );
    }

    fn ans(status: i64, url: &str) -> Answer {
        Answer {
            status,
            final_url: url.into(),
            error: None,
        }
    }

    #[test]
    fn verdicts_and_findings() {
        let b = ans(200, "https://a.test/api/items");
        assert_eq!(
            verdict(&b, &ans(201, "https://a.test/api/items")),
            Verdict::Accepted
        );
        assert_eq!(
            verdict(&b, &ans(400, "https://a.test/api/items")),
            Verdict::Refused {
                reason: "400".into()
            }
        );
        assert!(matches!(
            verdict(&b, &ans(200, "https://a.test/login")),
            Verdict::Refused { .. }
        ));

        let t = token_re(&[]);
        let ws = vec![
            write(
                "POST",
                "https://a.test/api/items",
                &[("content-type", "application/json")],
                "{}",
            ),
            write(
                "POST",
                "https://a.test/form",
                &[("content-type", "application/x-www-form-urlencoded")],
                "a=1&__RequestVerificationToken=x",
            ),
            write("POST", "https://a.test/once", &[], ""),
        ];
        let plans: Vec<Plan> = ws.iter().map(|w| plan(w, &t)).collect();
        let answers = vec![
            Answers {
                as_recorded: b.clone(),
                attack: Some(ans(201, &b.final_url)),
                ..Default::default()
            },
            Answers {
                as_recorded: ans(302, "https://a.test/done"),
                attack: Some(ans(400, "https://a.test/form")),
                no_token: Some(ans(302, "https://a.test/done")),
                foreign: Some(ans(302, "https://a.test/done")),
            },
            Answers {
                as_recorded: ans(400, "https://a.test/once"),
                ..Default::default()
            },
        ];
        let r = analyze(&ws, &plans, &answers, false, vec![], "https://a.test/app");
        let ids: Vec<_> = r
            .report
            .findings
            .iter()
            .map(|f| (f.id.as_str(), f.severity))
            .collect();
        assert_eq!(
            ids,
            vec![
                ("csrf", Severity::High),
                ("csrf-token-not-checked", Severity::Low),
                ("csrf-origin-not-checked", Severity::Info)
            ]
        );
        assert!(r.notes.iter().any(|n| n.contains("one-time token")));
        let soft = analyze(&ws, &plans, &answers, true, vec![], "https://a.test/app");
        assert_eq!(soft.report.findings[0].severity, Severity::Medium);
        assert!(r.to_markdown().contains("ACCEPTED"));
    }

    #[test]
    fn samesite_needs_every_session_cookie() {
        let c = |name: &str, ss: &str| crate::storage_state::StateCookie {
            name: name.into(),
            value: "v".into(),
            domain: "a.test".into(),
            path: "/".into(),
            expires: -1.0,
            http_only: true,
            secure: true,
            same_site: ss.into(),
        };
        let st = |cs: Vec<crate::storage_state::StateCookie>| StorageState {
            cookies: cs,
            origins: vec![],
        };
        assert!(samesite_protects(&st(vec![
            c(".AspNetCore.Cookies", "Lax"),
            c("theme", "None")
        ])));
        assert!(!samesite_protects(&st(vec![
            c(".AspNetCore.Cookies", "Lax"),
            c("sessionid", "")
        ])));
        assert!(!samesite_protects(&st(vec![c("theme", "Strict")])));
    }
}
