//! Access-control checks. **These act on the app**: they send requests the test did not send.
//! They are off unless the caller passes `allow_active: true` (pneumatic-mcp needs
//! `--allow-active-checks`). Use them on test environments with test accounts only.
//!
//! The check takes the pages and API calls the test already opened as the signed-in user,
//! and opens them again:
//!
//! 1. as that same user, in a fresh context (the baseline: what the user is allowed to see now),
//! 2. with no session at all (`anonymous`),
//! 3. as each lower-privilege account you give it (a saved login state, see
//!    [`crate::storage_state`], and optional extra headers).
//!
//! Each answer is compared with the baseline. A 401, 403 or 404, a redirect, landing on another
//! page (the sign-in page), your "access denied" marker or content that looks nothing like the
//! baseline counts as **denied**. Content that matches the baseline counts as **allowed**.
//! Rules say who should be allowed: anonymous users are expected to be refused everything that
//! is not listed as public, and other accounts are checked against `rules`
//! (`{"url": "**/api/admin/**", "allow": ["admin"]}`). Without a rule for a URL, a lower account
//! that sees the same content is listed for review, not failed.
//!
//! What it sends: only `GET` requests, only to the origin of the page under test, never URLs
//! that look like logout or delete actions (see [`AccessSpec::skip`]). Cookie sessions are
//! replayed (Blazor Server, ASP.NET cookie auth); APIs that need an `Authorization` header only
//! work when you give that header for each account. Reports name URLs (masked), statuses and how
//! alike the content was, never the content itself.

use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use chromiumoxide::cdp::browser_protocol::network::{Headers, SetExtraHttpHeadersParams};
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::driver::Driver;
use crate::observe::Observations;
use crate::route::UrlPattern;
use crate::security::{Finding, SecurityReport, Severity};
use crate::sensitive::Scanner;
use crate::storage_state::StorageState;
use crate::tab::Tab;

pub const NOTE: &str = "Active check on a test environment: GET requests the test already made \
were sent again with no session and as other test accounts, and the answers compared with what \
the signed-in user gets. It cannot see access decisions inside Blazor Server's SignalR circuit \
other than through the pages it renders. Supports a pen test, does not replace one.";

pub const GATE: &str = "Access-control checks act on the app (they send the test's GET requests \
again with no session and as other accounts). They are for test environments only and are off by \
default: pass allow_active: true in the library, or start pneumatic-mcp with --allow-active-checks.";

/// Fails with [`GATE`] unless active checks were turned on.
pub fn gate(allow_active: bool) -> Result<()> {
    if !allow_active {
        bail!(GATE);
    }
    Ok(())
}

/// The name used for the no-session identity in rules and reports.
pub const ANONYMOUS: &str = "anonymous";

/// Requests that are part of the framework, not the app's own data, and are never replayed.
pub(crate) const FRAMEWORK: &str = r"(?i)/(_framework|_content|_blazor)(/|\?|$)|/signalr|/negotiate|/hubs?/|\.(js|css|map|woff2?|ttf|png|jpe?g|gif|svg|ico|wasm|dll|pdb|dat|blat)(\?|$)";

fn yes() -> bool {
    true
}
fn d_max() -> usize {
    30
}
fn d_same() -> f64 {
    0.8
}
fn d_diff() -> f64 {
    0.3
}
fn d_settle() -> u64 {
    1000
}
/// URLs that look like they change something even though they are `GET`.
pub fn default_skip() -> Vec<String> {
    vec![r"re:(?i)log-?out|sign-?out|log-?off|sign-?off|delete|remove|purge|reset|revoke|unlock|approve|cancel".into()]
}

/// Who may open which URLs. The first rule whose `url` matches decides.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AccessRule {
    /// URL pattern: a glob such as `**/api/admin/**`, `re:` and a regex, or an exact URL
    pub url: String,
    /// identities that may open it (`anonymous`, account names, or `*` for every signed-in
    /// account)
    #[serde(default)]
    pub allow: Vec<String>,
}

/// What to check. Loads from JSON; every field has a default.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccessSpec {
    /// Try every URL with no session at all. Default true.
    #[serde(default = "yes")]
    pub anonymous: bool,
    #[serde(default)]
    pub rules: Vec<AccessRule>,
    /// URLs anyone may open (the sign-in page, a public landing page); never checked.
    #[serde(default)]
    pub public: Vec<String>,
    /// URLs never sent again: by default anything that looks like logout, delete, remove,
    /// reset, approve or cancel. Replacing the list drops the defaults.
    #[serde(default = "default_skip")]
    pub skip: Vec<String>,
    /// Pages to check besides the ones the test opened (absolute, or relative to the origin).
    #[serde(default)]
    pub pages: Vec<String>,
    /// API URLs to check besides the ones the test called.
    #[serde(default)]
    pub apis: Vec<String>,
    /// A selector visible only on the sign-in or "access denied" page (for example `#login` or
    /// `text=Access denied`). Makes page verdicts certain when the app keeps the URL.
    #[serde(default)]
    pub denied_selector: Option<String>,
    /// At most this many URLs (pages and APIs together). Default 30.
    #[serde(default = "d_max")]
    pub max_urls: usize,
    /// Content at least this alike (0 to 1) counts as the same as the baseline. Default 0.8.
    #[serde(default = "d_same")]
    pub same_above: f64,
    /// Content less alike than this counts as a different (denied) page. Default 0.3.
    #[serde(default = "d_diff")]
    pub different_below: f64,
    /// Time to let a page render after it loads, in milliseconds. Default 1000.
    #[serde(default = "d_settle")]
    pub settle_ms: u64,
}

impl Default for AccessSpec {
    fn default() -> Self {
        serde_json::from_str("{}").expect("defaults")
    }
}

impl AccessSpec {
    pub fn from_file(path: &std::path::Path) -> Result<Self> {
        let s =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        serde_json::from_str(&s).with_context(|| format!("parsing {}", path.display()))
    }
}

/// An account to replay as.
#[derive(Debug, Clone)]
pub struct Identity {
    pub name: String,
    /// its saved login (cookies and storage); `None` for no session
    pub state: Option<StorageState>,
    /// extra request headers, for example `Authorization: Bearer ...` from an environment
    /// variable. Never printed.
    pub headers: Vec<(String, String)>,
}

impl Identity {
    pub fn new(name: &str, state: StorageState) -> Self {
        Self {
            name: name.into(),
            state: Some(state),
            headers: Vec::new(),
        }
    }
    /// Load a saved login state file (see [`crate::storage_state`]).
    pub fn from_file(name: &str, path: &std::path::Path) -> Result<Self> {
        Ok(Self::new(name, StorageState::load(path)?))
    }
    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }
}

#[derive(Debug, Clone)]
pub struct AccessCheck {
    pub allow_active: bool,
    pub spec: AccessSpec,
    /// lower-privilege accounts to try (the no-session identity is added by `spec.anonymous`)
    pub identities: Vec<Identity>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// opened as a page, in a tab, and judged by where it lands and what it shows
    Page,
    /// fetched from inside a page, and judged by status and body
    Api,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    pub url: String,
    pub kind: Kind,
}

/// What one identity got for one URL. `text` is only compared, never reported.
#[derive(Debug, Clone, Default)]
pub struct Probe {
    /// HTTP status (for pages, of the document the URL ended on; 0 if unknown)
    pub status: i64,
    /// where a page ended up
    pub final_url: String,
    /// an API call answered with a redirect
    pub redirected: bool,
    /// visible text of the page, or the response body
    pub text: String,
    /// the spec's `denied_selector` was visible
    pub denied_marker: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Expect {
    Allow,
    Deny,
    /// no rule says; reported for review when the content matches
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Outcome {
    Denied {
        reason: String,
    },
    /// same content as the baseline (`alike` from 0 to 1)
    Allowed {
        alike: f64,
    },
    /// some of the baseline's content
    Partial {
        alike: f64,
    },
    ServerError {
        status: i64,
    },
    Inconclusive {
        reason: String,
    },
}

impl Outcome {
    pub fn label(&self) -> String {
        match self {
            Outcome::Denied { reason } => format!("denied ({reason})"),
            Outcome::Allowed { alike } => format!("ALLOWED ({:.0}% alike)", alike * 100.0),
            Outcome::Partial { alike } => format!("partly ({:.0}% alike)", alike * 100.0),
            Outcome::ServerError { status } => format!("server error {status}"),
            Outcome::Inconclusive { reason } => format!("inconclusive ({reason})"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Row {
    /// masked
    pub url: String,
    pub kind: Kind,
    pub identity: String,
    pub expect: Expect,
    pub outcome: Outcome,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccessReport {
    pub rows: Vec<Row>,
    /// what was left out and why
    pub notes: Vec<String>,
    pub report: SecurityReport,
}

impl AccessReport {
    pub fn to_markdown(&self) -> String {
        let mut out =
            String::from("| URL | Kind | As | Expected | Result |\n|---|---|---|---|---|\n");
        for r in &self.rows {
            out.push_str(&format!(
                "| {} | {} | {} | {} | {} |\n",
                r.url.replace('|', "\\|"),
                match r.kind {
                    Kind::Page => "page",
                    Kind::Api => "api",
                },
                r.identity,
                match r.expect {
                    Expect::Allow => "allow",
                    Expect::Deny => "deny",
                    Expect::Unknown => "-",
                },
                r.outcome.label()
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

// ------------------------------------------------------------------------------------------
// what to replay

pub(crate) fn patterns(list: &[String]) -> Result<Vec<UrlPattern>> {
    list.iter().map(|p| UrlPattern::parse(p)).collect()
}

pub(crate) fn origin_of(url: &str) -> Result<url::Url> {
    let u = url::Url::parse(url).with_context(|| format!("not an absolute URL: {url}"))?;
    if !matches!(u.scheme(), "http" | "https") {
        bail!("the tab is not on a web page ({url}); open the app first");
    }
    Ok(u)
}

pub(crate) fn same_origin(a: &url::Url, b: &url::Url) -> bool {
    a.origin() == b.origin()
}

/// Pick the URLs to replay from what the tab recorded: documents, XHR and fetch requests that
/// were `GET`, answered 2xx, on the same origin as `page_url`, not framework files, not public
/// and not skipped; then `spec.pages` and `spec.apis`. Returns the targets and notes on what was
/// left out.
pub fn targets(
    obs: &Observations,
    page_url: &str,
    spec: &AccessSpec,
) -> Result<(Vec<Target>, Vec<String>)> {
    let base = origin_of(page_url)?;
    let framework = Regex::new(FRAMEWORK).expect("framework regex");
    let public = patterns(&spec.public)?;
    let skip = patterns(&spec.skip)?;
    let mut out: Vec<Target> = Vec::new();
    let (mut other_origin, mut not_get, mut skipped, mut public_n, mut failed, mut over) =
        (0, 0, 0, 0, 0, 0);

    let mut add = |url: &str, kind: Kind, out: &mut Vec<Target>| {
        let url = url.split('#').next().unwrap_or(url);
        let Ok(u) = base.join(url) else {
            return;
        };
        let url = u.to_string();
        // framework and static files have nothing to learn from; duplicates are counted once
        if framework.is_match(u.path()) || out.iter().any(|t| t.url == url) {
            return;
        }
        if !same_origin(&u, &base) {
            other_origin += 1;
        } else if skip.iter().any(|p| p.matches(&url)) {
            skipped += 1;
        } else if public.iter().any(|p| p.matches(&url)) {
            public_n += 1;
        } else if out.len() >= spec.max_urls {
            over += 1;
        } else {
            out.push(Target { url, kind });
        }
    };

    for r in &obs.responses {
        let kind = match r.resource_type.as_str() {
            "Document" => Kind::Page,
            "XHR" | "Xhr" | "Fetch" => Kind::Api,
            _ => continue,
        };
        // truncated by the recorder: cannot be replayed faithfully
        if r.url.ends_with('…') {
            continue;
        }
        let method = obs.method_of(&r.request_id);
        let get = match (kind, method) {
            (_, Some(m)) => m.eq_ignore_ascii_case("GET"),
            // a navigation with no recorded method is a plain GET in practice
            (Kind::Page, None) => true,
            (Kind::Api, None) => false,
        };
        if !get {
            not_get += 1;
            continue;
        }
        if !(200..300).contains(&r.status) {
            failed += 1;
            continue;
        }
        add(&r.url, kind, &mut out);
    }
    for p in &spec.pages {
        add(p, Kind::Page, &mut out);
    }
    for a in &spec.apis {
        add(a, Kind::Api, &mut out);
    }

    let mut notes = Vec::new();
    let mut note = |n: usize, what: &str| {
        if n > 0 {
            notes.push(format!("{n} {what}"));
        }
    };
    note(
        not_get,
        "request(s) left out: not GET (only GET requests are replayed)",
    );
    note(other_origin, "request(s) left out: another origin");
    note(
        skipped,
        "URL(s) left out: match `skip` (logout, delete and the like)",
    );
    note(public_n, "URL(s) left out: listed as public");
    note(
        failed,
        "request(s) left out: did not succeed for the signed-in user either",
    );
    note(over, "URL(s) left out: over max_urls");
    Ok((out, notes))
}

/// What `identity` should get for `url`: the first matching rule decides; with none, the
/// anonymous identity should be refused and other accounts are unknown.
pub fn expectation(url: &str, identity: &str, rules: &[(UrlPattern, Vec<String>)]) -> Expect {
    if let Some((_, allow)) = rules.iter().find(|(p, _)| p.matches(url)) {
        let ok = allow
            .iter()
            .any(|a| a.eq_ignore_ascii_case(identity) || (a == "*" && identity != ANONYMOUS));
        return if ok { Expect::Allow } else { Expect::Deny };
    }
    if identity == ANONYMOUS {
        Expect::Deny
    } else {
        Expect::Unknown
    }
}

// ------------------------------------------------------------------------------------------
// judging one answer

fn tokens(s: &str) -> std::collections::HashSet<String> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|t| t.chars().count() >= 2)
        .take(50_000)
        .map(|t| t.to_lowercase())
        .collect()
}

/// How alike two texts are, from 0 to 1 (shared words over all words).
pub fn alike(a: &str, b: &str) -> f64 {
    let (x, y) = (tokens(a), tokens(b));
    if x.is_empty() && y.is_empty() {
        return if a.trim() == b.trim() { 1.0 } else { 0.0 };
    }
    let common = x.intersection(&y).count() as f64;
    let all = (x.len() + y.len()) as f64 - common;
    if all == 0.0 { 1.0 } else { common / all }
}

pub(crate) fn path_of(url: &str) -> String {
    url::Url::parse(url)
        .map(|u| {
            let p = u.path().trim_end_matches('/');
            if p.is_empty() {
                "/".into()
            } else {
                p.to_string()
            }
        })
        .unwrap_or_else(|_| url.to_string())
}

/// Whether the baseline itself worked; if not, nothing can be compared.
pub fn baseline_problem(kind: Kind, url: &str, b: &Probe) -> Option<String> {
    if let Some(e) = &b.error {
        return Some(format!("the signed-in replay failed: {e}"));
    }
    if b.redirected || (b.status != 0 && !(200..300).contains(&b.status)) {
        return Some(format!(
            "the signed-in replay was refused ({}); the session may need an Authorization header or the URL works only once",
            if b.redirected {
                "redirect".to_string()
            } else {
                b.status.to_string()
            }
        ));
    }
    if kind == Kind::Page && path_of(&b.final_url) != path_of(url) {
        return Some(format!(
            "the signed-in replay ended on another page ({})",
            path_of(&b.final_url)
        ));
    }
    if b.denied_marker {
        return Some("the signed-in replay shows the denied marker".into());
    }
    None
}

/// Judge one identity's answer against the baseline.
pub fn judge(kind: Kind, url: &str, baseline: &Probe, p: &Probe, spec: &AccessSpec) -> Outcome {
    if let Some(e) = &p.error {
        return Outcome::Inconclusive { reason: e.clone() };
    }
    if matches!(p.status, 401 | 403 | 404 | 405 | 410) {
        return Outcome::Denied {
            reason: p.status.to_string(),
        };
    }
    if p.redirected {
        return Outcome::Denied {
            reason: "redirect".into(),
        };
    }
    if p.status >= 500 {
        return Outcome::ServerError { status: p.status };
    }
    if kind == Kind::Page && !p.final_url.is_empty() && path_of(&p.final_url) != path_of(url) {
        return Outcome::Denied {
            reason: format!("sent to {}", path_of(&p.final_url)),
        };
    }
    if p.denied_marker {
        return Outcome::Denied {
            reason: "denied marker shown".into(),
        };
    }
    if (400..500).contains(&p.status) {
        return Outcome::Denied {
            reason: p.status.to_string(),
        };
    }
    if p.status != 0 && !(200..300).contains(&p.status) {
        return Outcome::Inconclusive {
            reason: format!("status {}", p.status),
        };
    }
    if baseline.text.trim().is_empty() && p.text.trim().is_empty() {
        return Outcome::Inconclusive {
            reason: "empty response for both".into(),
        };
    }
    let a = alike(&baseline.text, &p.text);
    if a >= spec.same_above {
        Outcome::Allowed { alike: a }
    } else if a < spec.different_below {
        Outcome::Denied {
            reason: format!("different content, {:.0}% alike", a * 100.0),
        }
    } else {
        Outcome::Partial { alike: a }
    }
}

// ------------------------------------------------------------------------------------------
// findings

fn finding(
    id: &str,
    sev: Severity,
    title: String,
    detail: &str,
    evidence: String,
    url: &str,
) -> Finding {
    Finding {
        id: id.into(),
        severity: sev,
        title,
        detail: detail.into(),
        evidence,
        url: url.into(),
    }
}

/// Turn the probes into rows and findings. `baseline[i]` and every `others[k].1[i]` answer
/// `targets[i]`.
pub fn analyze(
    targets: &[Target],
    baseline: &[Probe],
    others: &[(String, Vec<Probe>)],
    spec: &AccessSpec,
    notes: Vec<String>,
    page_url: &str,
) -> Result<AccessReport> {
    let rules: Vec<(UrlPattern, Vec<String>)> = spec
        .rules
        .iter()
        .map(|r| Ok((UrlPattern::parse(&r.url)?, r.allow.clone())))
        .collect::<Result<_>>()?;
    let mask = |s: &str| crate::trace::mask_url(Scanner::default_ref(), s);
    let mut rows = Vec::new();
    let mut findings = Vec::new();
    let mut notes = notes;
    let mut review: Vec<(String, Vec<String>)> = Vec::new();
    let mut refused: Vec<(String, Vec<String>)> = Vec::new();
    let push = |list: &mut Vec<(String, Vec<String>)>, who: &str, url: String| match list
        .iter_mut()
        .find(|(w, _)| w == who)
    {
        Some((_, v)) => v.push(url),
        None => list.push((who.to_string(), vec![url])),
    };

    for (i, t) in targets.iter().enumerate() {
        let shown = mask(&t.url);
        let Some(b) = baseline.get(i) else { continue };
        if let Some(problem) = baseline_problem(t.kind, &t.url, b) {
            notes.push(format!("{shown}: not compared, {problem}"));
            continue;
        }
        for (who, probes) in others {
            let Some(p) = probes.get(i) else { continue };
            let expect = expectation(&t.url, who, &rules);
            let outcome = judge(t.kind, &t.url, b, p, spec);
            let anon = who == ANONYMOUS;
            let what = if t.kind == Kind::Page { "page" } else { "API" };
            match (&outcome, expect) {
                (Outcome::Allowed { alike }, Expect::Deny) => findings.push(finding(
                    if anon { "access-anonymous" } else { "access-role" },
                    Severity::High,
                    if anon {
                        format!("Signed-in {what} opens without signing in")
                    } else {
                        format!("`{who}` can open a {what} the rules do not allow it")
                    },
                    if anon {
                        "With no session at all, this URL returned the same content the signed-in user gets. The server must check the session on every request, not only show or hide links."
                    } else {
                        "A lower-privilege account got the same content as the signed-in user, although the rules reserve this URL for other roles. The server must check the role on every request (broken access control, OWASP A01)."
                    },
                    format!("as {who}: status {}, {:.0}% alike", p.status, alike * 100.0),
                    &shown,
                )),
                (Outcome::Partial { alike }, Expect::Deny) => findings.push(finding(
                    if anon { "access-anonymous-partial" } else { "access-role-partial" },
                    Severity::Medium,
                    format!("`{who}` got part of a {what} it should not see"),
                    "The answer was neither refused nor the same as the signed-in user's: some content came back. Check what it shows; give denied_selector so a styled 'access denied' page is recognised.",
                    format!("as {who}: status {}, {:.0}% alike", p.status, alike * 100.0),
                    &shown,
                )),
                (Outcome::ServerError { status }, _) if expect != Expect::Allow => {
                    findings.push(finding(
                        "access-server-error",
                        Severity::Low,
                        format!("Server error when opened as `{who}`"),
                        "The request failed with a server error instead of a clean 401/403. Missing-session paths that crash can leak details (see error_leak_scan) and hide access bugs.",
                        format!("as {who}: status {status}"),
                        &shown,
                    ))
                }
                (Outcome::Allowed { .. }, Expect::Unknown) => push(&mut review, who, shown.clone()),
                (Outcome::Denied { .. }, Expect::Allow) => push(&mut refused, who, shown.clone()),
                _ => {}
            }
            rows.push(Row {
                url: shown.clone(),
                kind: t.kind,
                identity: who.clone(),
                expect,
                outcome,
            });
        }
    }
    let list = |v: &[String]| {
        let mut s = v.iter().take(10).cloned().collect::<Vec<_>>().join(", ");
        if v.len() > 10 {
            s.push_str(&format!(" and {} more", v.len() - 10));
        }
        s
    };
    for (who, urls) in &review {
        findings.push(finding(
            "access-review",
            Severity::Info,
            format!("`{who}` sees the same as the signed-in user on {} URL(s)", urls.len()),
            "No rule says whether this account may open these URLs. If it should not, add a rule (url, allow) and run again; if it may, add a rule to make that explicit.",
            list(urls),
            page_url,
        ));
    }
    for (who, urls) in &refused {
        findings.push(finding(
            "access-allowed-refused",
            Severity::Info,
            format!(
                "`{who}` was refused {} URL(s) the rules allow it",
                urls.len()
            ),
            "Either the rules are wrong or the account lacks a permission it should have.",
            list(urls),
            page_url,
        ));
    }
    findings.sort_by_key(|f| std::cmp::Reverse(f.severity));
    Ok(AccessReport {
        rows,
        notes,
        report: SecurityReport {
            url: mask(page_url),
            findings,
            note: NOTE.into(),
        },
    })
}

// ------------------------------------------------------------------------------------------
// the browser side

const FETCH_JS: &str = r#"(async (u) => {
  try {
    const r = await fetch(u, { credentials: 'include', redirect: 'manual', cache: 'no-store' });
    if (r.type === 'opaqueredirect') return { status: 0, redirected: true, text: '' };
    const t = await r.text();
    return { status: r.status, redirected: false, text: t.slice(0, 200000) };
  } catch (e) { return { status: -1, redirected: false, text: '', error: String(e) }; }
})"#;

pub(crate) async fn probe_page(t: &Tab, url: &str, spec: &AccessSpec) -> Probe {
    t.clear_observations();
    if let Err(e) = t.goto(url).await {
        return Probe {
            error: Some(format!("{e:#}")),
            ..Default::default()
        };
    }
    tokio::time::sleep(Duration::from_millis(spec.settle_ms.min(30_000))).await;
    let status = t
        .observations()
        .responses
        .iter()
        .find(|r| r.resource_type == "Document")
        .map(|r| r.status)
        .unwrap_or(0);
    let text = t
        .eval("document.body ? document.body.innerText : ''")
        .await
        .ok()
        .and_then(|v| v.as_str().map(String::from))
        .unwrap_or_default();
    let denied_marker = match &spec.denied_selector {
        Some(s) => t.is_visible(s).await.unwrap_or(false),
        None => false,
    };
    Probe {
        status,
        final_url: t.url().await.unwrap_or_default(),
        redirected: false,
        text,
        denied_marker,
        error: None,
    }
}

pub(crate) async fn probe_api(t: &Tab, url: &str, base: &url::Url) -> Probe {
    // fetch needs a page on the same origin to send that origin's cookies
    let here = t.url().await.unwrap_or_default();
    if !url::Url::parse(&here).is_ok_and(|u| same_origin(&u, base)) {
        let _ = t
            .goto(&base.join("/").map(|u| u.to_string()).unwrap_or_default())
            .await;
    }
    #[derive(Deserialize)]
    struct R {
        status: i64,
        redirected: bool,
        text: String,
        error: Option<String>,
    }
    let expr = format!(
        "{FETCH_JS}({})",
        serde_json::to_string(url).unwrap_or_default()
    );
    match t
        .eval(&expr)
        .await
        .and_then(|v| Ok(serde_json::from_value::<R>(v)?))
    {
        Ok(r) => Probe {
            status: r.status,
            final_url: url.into(),
            redirected: r.redirected,
            text: r.text,
            denied_marker: false,
            error: r.error,
        },
        Err(e) => Probe {
            error: Some(format!("{e:#}")),
            ..Default::default()
        },
    }
}

/// A tab in a fresh context, signed in as `state` (none: no session) with extra headers.
/// Close the context with [`Driver::close_context`] when done.
/// Let a page the check serves itself (through a route) reach the app. Chrome's Local Network
/// Access treats a fulfilled document as public, so its WebSockets to loopback or private
/// addresses close with 1006 until the origin holds these permissions. Browsers that do not know
/// the names are fine without them.
pub(crate) async fn allow_local_network(driver: &Driver, tab: &Tab, origin: &str) {
    for name in ["loopback-network", "local-network"] {
        let _ = driver.grant_permissions_for(tab, &[name], origin).await;
    }
}

pub(crate) async fn fresh_tab(
    driver: &Driver,
    state: Option<&StorageState>,
    headers: &[(String, String)],
) -> Result<(crate::driver::BrowserContext, Tab)> {
    let ctx = driver.new_context().await?;
    let r = async {
        let t = driver.new_tab_in(&ctx).await?;
        if let Some(st) = state {
            t.set_storage_state(st).await?;
        }
        if !headers.is_empty() {
            let map: serde_json::Map<String, serde_json::Value> = headers
                .iter()
                .map(|(k, v)| (k.clone(), serde_json::Value::String(v.clone())))
                .collect();
            t.page()
                .execute(SetExtraHttpHeadersParams::new(Headers::new(
                    serde_json::Value::Object(map),
                )))
                .await?;
        }
        anyhow::Ok(t)
    }
    .await;
    match r {
        Ok(t) => Ok((ctx, t)),
        Err(e) => {
            let _ = driver.close_context(ctx).await;
            Err(e)
        }
    }
}

/// Open every target in a fresh context as one identity.
pub(crate) async fn probe_all(
    driver: &Driver,
    state: Option<&StorageState>,
    headers: &[(String, String)],
    targets: &[Target],
    spec: &AccessSpec,
    base: &url::Url,
) -> Result<Vec<Probe>> {
    let (ctx, t) = fresh_tab(driver, state, headers).await?;
    let r = async {
        let mut out = Vec::with_capacity(targets.len());
        for tg in targets {
            out.push(match tg.kind {
                Kind::Page => probe_page(&t, &tg.url, spec).await,
                Kind::Api => probe_api(&t, &tg.url, base).await,
            });
        }
        t.close().await?;
        anyhow::Ok(out)
    }
    .await;
    let _ = driver.close_context(ctx).await;
    r
}

/// Replay what `tab` has opened so far as the same user (baseline), with no session, and as
/// each identity, then judge the answers. The tab must be signed in and on the app. Sends GET
/// requests only; see the module docs.
pub async fn check(driver: &Driver, tab: &Tab, o: &AccessCheck) -> Result<AccessReport> {
    gate(o.allow_active)?;
    let page_url = tab.url().await?;
    let base = origin_of(&page_url)?;
    let (targets, notes) = targets(&tab.observations(), &page_url, &o.spec)?;
    if targets.is_empty() {
        bail!(
            "nothing to check: the tab has not opened any same-origin pages or GET API calls yet \
             (open the app's screens as the signed-in user first, or list them in pages/apis). {}",
            notes.join("; ")
        );
    }
    let me = tab.storage_state().await?;
    let baseline = probe_all(driver, Some(&me), &[], &targets, &o.spec, &base).await?;
    let mut others = Vec::new();
    if o.spec.anonymous {
        others.push((
            ANONYMOUS.to_string(),
            probe_all(driver, None, &[], &targets, &o.spec, &base).await?,
        ));
    }
    for id in &o.identities {
        if id.name.eq_ignore_ascii_case(ANONYMOUS) {
            bail!("`{ANONYMOUS}` is reserved for the no-session identity; pick another name");
        }
        others.push((
            id.name.clone(),
            probe_all(
                driver,
                id.state.as_ref(),
                &id.headers,
                &targets,
                &o.spec,
                &base,
            )
            .await?,
        ));
    }
    analyze(&targets, &baseline, &others, &o.spec, notes, &page_url)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::observe::ResponseInfo;

    fn resp(id: &str, url: &str, ty: &str, status: i64) -> ResponseInfo {
        ResponseInfo {
            request_id: id.into(),
            url: url.into(),
            status,
            resource_type: ty.into(),
            ..Default::default()
        }
    }

    fn page(status: i64, url: &str, text: &str) -> Probe {
        Probe {
            status,
            final_url: url.into(),
            text: text.into(),
            ..Default::default()
        }
    }

    #[test]
    fn picks_get_same_origin_app_requests_only() {
        let mut obs = Observations::default();
        let o = "https://app.example.test";
        for (id, url, ty, st, m) in [
            ("1", format!("{o}/records"), "Document", 200, "GET"),
            (
                "2",
                format!("{o}/api/records?id=REC-0042"),
                "Fetch",
                200,
                "GET",
            ),
            ("3", format!("{o}/api/records"), "Fetch", 200, "POST"),
            (
                "4",
                "https://cdn.example.test/api/x".into(),
                "XHR",
                200,
                "GET",
            ),
            (
                "5",
                format!("{o}/_framework/blazor.boot.json"),
                "Fetch",
                200,
                "GET",
            ),
            ("6", format!("{o}/logout"), "Document", 200, "GET"),
            ("7", format!("{o}/api/missing"), "Fetch", 404, "GET"),
            ("8", format!("{o}/app.js"), "Script", 200, "GET"),
            ("9", format!("{o}/records#top"), "Document", 200, "GET"),
            (
                "10",
                format!("{o}/_blazor/negotiate?x=1"),
                "Fetch",
                200,
                "GET",
            ),
        ] {
            obs.responses.push(resp(id, &url, ty, st));
            obs.record_method(id, m);
        }
        let spec = AccessSpec {
            pages: vec!["/admin".into()],
            ..Default::default()
        };
        let (t, notes) = targets(&obs, &format!("{o}/records"), &spec).unwrap();
        let urls: Vec<_> = t.iter().map(|t| (t.url.as_str(), t.kind)).collect();
        assert_eq!(
            urls,
            vec![
                ("https://app.example.test/records", Kind::Page),
                (
                    "https://app.example.test/api/records?id=REC-0042",
                    Kind::Api
                ),
                ("https://app.example.test/admin", Kind::Page),
            ]
        );
        let n = notes.join("\n");
        assert!(n.contains("not GET") && n.contains("another origin") && n.contains("skip"));
        assert!(n.contains("did not succeed"));
    }

    #[test]
    fn public_and_max_urls() {
        let mut obs = Observations::default();
        for i in 0..5 {
            obs.responses.push(resp(
                &i.to_string(),
                &format!("https://a.test/p{i}"),
                "Document",
                200,
            ));
        }
        let spec = AccessSpec {
            public: vec!["https://a.test/p0".into()],
            max_urls: 2,
            ..Default::default()
        };
        let (t, notes) = targets(&obs, "https://a.test/p1", &spec).unwrap();
        assert_eq!(t.len(), 2);
        assert!(notes.iter().any(|n| n.contains("public")));
        assert!(notes.iter().any(|n| n.contains("max_urls")));
    }

    #[test]
    fn expectations_follow_rules() {
        let rules = vec![
            (
                UrlPattern::parse("**/api/admin/**").unwrap(),
                vec!["admin".into()],
            ),
            (
                UrlPattern::parse("**/help").unwrap(),
                vec![ANONYMOUS.into(), "*".into()],
            ),
            (UrlPattern::parse("**/records").unwrap(), vec!["*".into()]),
        ];
        let e = |u: &str, who: &str| expectation(u, who, &rules);
        assert_eq!(e("https://a.test/api/admin/users", "clerk"), Expect::Deny);
        assert_eq!(e("https://a.test/api/admin/users", "Admin"), Expect::Allow);
        assert_eq!(e("https://a.test/help", ANONYMOUS), Expect::Allow);
        assert_eq!(e("https://a.test/records", ANONYMOUS), Expect::Deny);
        assert_eq!(e("https://a.test/records", "clerk"), Expect::Allow);
        assert_eq!(e("https://a.test/other", ANONYMOUS), Expect::Deny);
        assert_eq!(e("https://a.test/other", "clerk"), Expect::Unknown);
    }

    #[test]
    fn judging_answers() {
        let s = AccessSpec::default();
        let u = "https://a.test/records";
        let b = page(
            200,
            u,
            "Record search Example Alice REC-0042 Visit history Sign out",
        );
        let j = |p: Probe| judge(Kind::Page, u, &b, &p, &s);
        assert!(matches!(j(page(200, u, &b.text)), Outcome::Allowed { .. }));
        assert_eq!(
            j(page(
                200,
                "https://a.test/login?returnUrl=%2Frecords",
                "Sign in"
            )),
            Outcome::Denied {
                reason: "sent to /login".into()
            }
        );
        assert_eq!(
            j(page(403, u, "")),
            Outcome::Denied {
                reason: "403".into()
            }
        );
        assert_eq!(
            j(page(500, u, "oops")),
            Outcome::ServerError { status: 500 }
        );
        assert!(matches!(
            j(page(200, u, "Please sign in to continue")),
            Outcome::Denied { .. }
        ));
        assert!(matches!(
            j(page(200, u, "Record search Example Alice Access denied")),
            Outcome::Partial { .. }
        ));
        let mut m = page(200, u, &b.text);
        m.denied_marker = true;
        assert!(matches!(j(m), Outcome::Denied { .. }));
        let api = Probe {
            redirected: true,
            ..Default::default()
        };
        assert_eq!(
            judge(Kind::Api, u, &b, &api, &s),
            Outcome::Denied {
                reason: "redirect".into()
            }
        );
        assert!(alike("a b c", "a b c") > 0.99 && alike("one two", "three four") < 0.01);
    }

    #[test]
    fn findings_by_expectation() {
        let o = "https://a.test";
        let targets = vec![
            Target {
                url: format!("{o}/records"),
                kind: Kind::Page,
            },
            Target {
                url: format!("{o}/api/admin/users"),
                kind: Kind::Api,
            },
            Target {
                url: format!("{o}/api/export"),
                kind: Kind::Api,
            },
            Target {
                url: format!("{o}/once"),
                kind: Kind::Page,
            },
        ];
        let data = r#"{"users":[{"name":"Example, Alice","role":"admin"},{"name":"Example, Bob","role":"clerk"}]}"#;
        let export = r#"{"id":"REC-0042","name":"Example, Alice","ssn":"123-45-6789"}"#;
        let baseline = vec![
            page(200, &targets[0].url, "Record search Example Alice Sign out"),
            page(200, &targets[1].url, data),
            page(200, &targets[2].url, export),
            page(200, &format!("{o}/expired"), "Link expired"),
        ];
        let anon = vec![
            page(200, &format!("{o}/login"), "Sign in"),
            page(401, &targets[1].url, r#"{"error":"sign in first"}"#),
            page(200, &targets[2].url, export),
            page(200, &format!("{o}/login"), "Sign in"),
        ];
        let clerk = vec![
            page(200, &targets[0].url, "Record search Example Alice Sign out"),
            page(200, &targets[1].url, data),
            page(500, &targets[2].url, "boom"),
            page(200, &format!("{o}/login"), "Sign in"),
        ];
        let spec = AccessSpec {
            rules: vec![AccessRule {
                url: "**/api/admin/**".into(),
                allow: vec!["admin".into()],
            }],
            ..Default::default()
        };
        let r = analyze(
            &targets,
            &baseline,
            &[(ANONYMOUS.into(), anon), ("clerk".into(), clerk)],
            &spec,
            vec![],
            &format!("{o}/records"),
        )
        .unwrap();
        let ids: Vec<_> = r.report.findings.iter().map(|f| f.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "access-role",
                "access-anonymous",
                "access-server-error",
                "access-review"
            ]
        );
        assert!(r.report.findings[0].url.ends_with("/api/admin/users"));
        assert!(r.report.findings[1].url.ends_with("/api/export"));
        assert_eq!(r.rows.len(), 6, "the expired baseline is not compared");
        assert!(r.notes.iter().any(|n| n.contains("another page")));
        let md = r.to_markdown();
        assert!(md.contains("ALLOWED") && md.contains("sent to /login"));
        assert!(!md.contains("123-45-6789"), "content is never reported");
    }

    #[test]
    fn spec_defaults_and_json() {
        let s: AccessSpec = serde_json::from_str(
            r##"{"rules":[{"url":"**/admin/**","allow":["admin"]}],"denied_selector":"#login"}"##,
        )
        .unwrap();
        assert!(s.anonymous && s.max_urls == 30 && !s.skip.is_empty());
        assert_eq!(s.rules[0].allow, vec!["admin".to_string()]);
        let skip = patterns(&s.skip).unwrap();
        for u in [
            "https://a.test/Account/LogOut",
            "https://a.test/api/orders/7/delete",
        ] {
            assert!(skip.iter().any(|p| p.matches(u)), "{u}");
        }
        assert!(!skip.iter().any(|p| p.matches("https://a.test/records")));
    }

    #[test]
    fn off_unless_turned_on() {
        assert!(
            gate(false)
                .unwrap_err()
                .to_string()
                .contains("test environments only")
        );
        assert!(gate(true).is_ok());
    }
}
