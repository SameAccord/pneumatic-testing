//! Open redirects on `returnUrl`-style parameters. **This acts on the app**: it opens the app's
//! URLs with changed parameters, so it is off unless the caller passes `allow_active: true`
//! (pneumatic-mcp needs `--allow-active-checks`). Test environments only.
//!
//! Every parameter of the pages the test opened whose name looks like a redirect target
//! (`returnUrl`, `ReturnUrl`, `redirect`, `next`, `continue`, `goto`, `dest`...) or whose value
//! is a path or URL, plus the URLs you list (`/Account/Login?ReturnUrl=/` is the usual one), is
//! set to an address on [`TARGET_HOST`] in a few spellings that slip past naive checks
//! (`https://host/`, `//host/`, `/\host/`, `/<tab>/host/`). The page is opened as the signed-in
//! user (a sign-in page with `ReturnUrl` usually redirects at once when the user is signed in)
//! and with no session. If the browser then tries to load anything from that host, by HTTP
//! redirect, meta refresh or script, the parameter is an open redirect: phishing links can
//! start on the real site and end on the attacker's. `.invalid` never resolves, so nothing is
//! sent anywhere.

use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::access;
use crate::driver::Driver;
use crate::security::{Finding, SecurityReport, Severity, mask_finding};
use crate::tab::Tab;

pub const NOTE: &str = "Active check on a test environment: redirect-like parameters of the \
app's pages were set to an outside address and the pages opened again. Nothing was sent to that \
address (.invalid never resolves). Supports a pen test, does not replace one.";

/// The outside host the payloads point at.
pub const TARGET_HOST: &str = "pneumatic-redirect.invalid";

/// The spellings tried: name and value.
pub fn payloads() -> Vec<(&'static str, String)> {
    vec![
        ("absolute URL", format!("https://{TARGET_HOST}/")),
        ("protocol-relative", format!("//{TARGET_HOST}/")),
        ("backslash", format!("/\\{TARGET_HOST}/")),
        ("tab in path", format!("/\t/{TARGET_HOST}/")),
    ]
}

fn yes() -> bool {
    true
}
fn d_max() -> usize {
    40
}
fn d_settle() -> u64 {
    1500
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RedirectSpec {
    /// URLs to try besides the pages the test opened (absolute, or relative to the origin),
    /// for example `/Account/Login?ReturnUrl=%2F`.
    #[serde(default)]
    pub urls: Vec<String>,
    /// More parameter names to treat as redirect targets.
    #[serde(default)]
    pub params: Vec<String>,
    /// URLs never opened: by default anything that looks like logout, delete, reset...
    #[serde(default = "access::default_skip")]
    pub skip: Vec<String>,
    /// Try as the signed-in user. Default true.
    #[serde(default = "yes")]
    pub signed_in: bool,
    /// Try with no session. Default true.
    #[serde(default = "yes")]
    pub anonymous: bool,
    /// At most this many page loads. Default 40.
    #[serde(default = "d_max")]
    pub max_probes: usize,
    /// Time to give a page for script and meta-refresh redirects, in milliseconds. Default 1500.
    #[serde(default = "d_settle")]
    pub settle_ms: u64,
}

impl Default for RedirectSpec {
    fn default() -> Self {
        serde_json::from_str("{}").expect("defaults")
    }
}

impl RedirectSpec {
    pub fn from_file(path: &std::path::Path) -> Result<Self> {
        let s =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        serde_json::from_str(&s).with_context(|| format!("parsing {}", path.display()))
    }
}

#[derive(Debug, Clone)]
pub struct RedirectCheck {
    pub allow_active: bool,
    pub spec: RedirectSpec,
}

fn name_re() -> &'static Regex {
    static R: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    R.get_or_init(|| {
        Regex::new(
            r"(?i)^(return_?(url|uri|to|path)?|returnto|redirect(_?(url|uri|to|path))?|redir|next|continue|dest(ination)?|goto|go|target|to|url|uri|callback(_?url)?|forward|success_?url|back(_?url)?|from|ref(errer)?|r|u)$",
        )
        .expect("regex")
    })
}

/// A parameter to try: the page and the parameter name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Param {
    pub url: String,
    pub name: String,
}

/// Whether a parameter looks like a redirect target, by name or by value (a path or URL).
pub fn is_redirect_param(name: &str, value: &str, extra: &[String]) -> bool {
    name_re().is_match(name)
        || extra.iter().any(|e| e.eq_ignore_ascii_case(name))
        || (value.starts_with('/') && value.len() > 1 && !value.starts_with("/_"))
        || value.starts_with("http://")
        || value.starts_with("https://")
}

/// The redirect-like parameters of these URLs (same origin, not skipped), one per page and name.
pub fn params(urls: &[String], page_url: &str, spec: &RedirectSpec) -> Result<Vec<Param>> {
    let base = access::origin_of(page_url)?;
    let skip = access::patterns(&spec.skip)?;
    let mut out: Vec<Param> = Vec::new();
    for raw in urls {
        let Ok(u) = base.join(raw) else { continue };
        if !access::same_origin(&u, &base) || skip.iter().any(|p| p.matches(u.as_str())) {
            continue;
        }
        let mut page = u.clone();
        page.set_fragment(None);
        for (k, v) in u.query_pairs() {
            if is_redirect_param(&k, &v, &spec.params) {
                let p = Param {
                    url: page.to_string(),
                    name: k.to_string(),
                };
                // the same parameter on the same path is tried once
                if !out
                    .iter()
                    .any(|o| o.name == p.name && access::path_of(&o.url) == access::path_of(&p.url))
                {
                    out.push(p);
                }
            }
        }
    }
    Ok(out)
}

/// `url` with parameter `name` set to `value`.
pub fn with_param(url: &str, name: &str, value: &str) -> Option<String> {
    let mut u = url::Url::parse(url).ok()?;
    let pairs: Vec<(String, String)> = u
        .query_pairs()
        .map(|(k, v)| {
            if k == name {
                (k.to_string(), value.to_string())
            } else {
                (k.to_string(), v.to_string())
            }
        })
        .collect();
    u.query_pairs_mut().clear().extend_pairs(pairs);
    Some(u.to_string())
}

/// Whether any of these request URLs went to [`TARGET_HOST`].
pub fn left_for_target(request_urls: &[String]) -> bool {
    request_urls.iter().any(|u| {
        url::Url::parse(u)
            .ok()
            .and_then(|u| u.host_str().map(|h| h.eq_ignore_ascii_case(TARGET_HOST)))
            .unwrap_or(false)
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Row {
    /// the page, masked
    pub url: String,
    pub param: String,
    pub payload: String,
    /// `signed-in` or `anonymous`
    pub as_who: String,
    pub redirected: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RedirectReport {
    pub rows: Vec<Row>,
    pub notes: Vec<String>,
    pub report: SecurityReport,
}

impl RedirectReport {
    pub fn to_markdown(&self) -> String {
        let mut out =
            String::from("| Page | Parameter | Spelling | As | Result |\n|---|---|---|---|---|\n");
        for r in &self.rows {
            out.push_str(&format!(
                "| {} | {} | {} | {} | {} |\n",
                r.url.replace('|', "\\|"),
                r.param,
                r.payload,
                r.as_who,
                if r.redirected {
                    "REDIRECTED OUT".to_string()
                } else if let Some(e) = &r.error {
                    format!("stayed ({e})")
                } else {
                    "stayed".into()
                }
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

/// One finding per page and parameter that redirected out.
pub fn analyze(rows: Vec<Row>, notes: Vec<String>, page_url: &str) -> RedirectReport {
    let mut findings: Vec<Finding> = Vec::new();
    for r in rows.iter().filter(|r| r.redirected) {
        if let Some(f) = findings
            .iter_mut()
            .find(|f| f.url == r.url && f.title.contains(&format!("`{}`", r.param)))
        {
            if !f.evidence.contains(&r.payload) {
                f.evidence.push_str(&format!(", {}", r.payload));
            }
            continue;
        }
        findings.push(Finding {
            id: "open-redirect".into(),
            severity: Severity::Medium,
            title: format!("Parameter `{}` sends the browser to any site", r.param),
            detail: "Set to an outside address, the parameter made the page send the browser there. A link on the real site can then land a user on a phishing page, and a redirect after sign-in can carry tokens away. Accept only local paths (Url.IsLocalUrl / LocalRedirect in ASP.NET Core) or a list of known hosts.".into(),
            evidence: format!("as {}: {}", r.as_who, r.payload),
            url: r.url.clone(),
        });
    }
    for f in &mut findings {
        mask_finding(f);
    }
    RedirectReport {
        rows,
        notes,
        report: SecurityReport {
            url: crate::trace::mask_url(crate::sensitive::Scanner::default_ref(), page_url),
            findings,
            note: NOTE.into(),
        },
    }
}

async fn probe(t: &Tab, url: &str, settle: Duration) -> (bool, Option<String>) {
    t.clear_observations();
    // a redirect to the .invalid host fails the navigation; that is the expected way out
    let err = t.goto(url).await.err().map(|e| {
        let s = format!("{e:#}");
        s.lines()
            .next()
            .unwrap_or("")
            .chars()
            .take(120)
            .collect::<String>()
    });
    tokio::time::sleep(settle).await;
    let mut seen: Vec<String> = t
        .observations()
        .requests
        .iter()
        .map(|r| r.url.clone())
        .collect();
    if let Ok(u) = t.url().await {
        seen.push(u);
    }
    let out = left_for_target(&seen);
    (out, if out { None } else { err })
}

/// Try the redirect-like parameters of what `tab` has opened. The tab should be signed in.
pub async fn check(driver: &Driver, tab: &Tab, o: &RedirectCheck) -> Result<RedirectReport> {
    access::gate(o.allow_active)?;
    let page_url = tab.url().await?;
    let obs = tab.observations();
    let mut urls: Vec<String> = obs
        .requests
        .iter()
        .filter(|r| {
            r.method == "GET"
                && matches!(
                    r.resource_type.as_str(),
                    "Document" | "XHR" | "Xhr" | "Fetch"
                )
        })
        .map(|r| r.url.clone())
        .filter(|u| !u.ends_with('…'))
        .collect();
    urls.push(page_url.clone());
    urls.extend(o.spec.urls.iter().cloned());
    let params = params(&urls, &page_url, &o.spec)?;
    if params.is_empty() {
        bail!(
            "nothing to check: no page the tab opened has a redirect-like parameter (returnUrl, next, redirect...). \
             List the sign-in page in `urls`, for example /Account/Login?ReturnUrl=%2F"
        );
    }
    let mut who: Vec<(&str, Option<crate::storage_state::StorageState>)> = Vec::new();
    if o.spec.signed_in {
        who.push(("signed-in", Some(tab.storage_state().await?)));
    }
    if o.spec.anonymous {
        who.push((access::ANONYMOUS, None));
    }
    if who.is_empty() {
        bail!("turn on signed_in or anonymous");
    }
    let settle = Duration::from_millis(o.spec.settle_ms.min(30_000));
    let sc = crate::sensitive::Scanner::default_ref();
    let mut rows = Vec::new();
    let mut notes = Vec::new();
    let mut sent = 0usize;
    'all: for (name, state) in &who {
        let (ctx, t) = access::fresh_tab(driver, state.as_ref(), &[]).await?;
        for p in &params {
            for (label, value) in payloads() {
                if sent >= o.spec.max_probes {
                    notes.push("stopped at max_probes".into());
                    let _ = t.close().await;
                    let _ = driver.close_context(ctx).await;
                    break 'all;
                }
                sent += 1;
                let Some(url) = with_param(&p.url, &p.name, &value) else {
                    continue;
                };
                let (redirected, error) = probe(&t, &url, settle).await;
                rows.push(Row {
                    url: crate::trace::mask_url(sc, &p.url),
                    param: p.name.clone(),
                    payload: label.into(),
                    as_who: name.to_string(),
                    redirected,
                    error,
                });
                // one spelling that works is enough for this parameter
                if redirected {
                    break;
                }
            }
        }
        let _ = t.close().await;
        let _ = driver.close_context(ctx).await;
    }
    Ok(analyze(rows, notes, &page_url))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_redirect_params_by_name_and_value() {
        let urls = vec![
            "https://a.test/Account/Login?ReturnUrl=%2Frecords".to_string(),
            "https://a.test/Account/Login?ReturnUrl=%2Fother".into(),
            "https://a.test/search?q=x&page=2".into(),
            "https://a.test/go?target=https%3A%2F%2Fa.test%2Fhome".into(),
            "https://a.test/x?back=/home&_blazor=/_x".into(),
            "https://other.test/login?next=/".into(),
            "/cb?myReturn=1".into(),
            "https://a.test/Account/Logout?returnUrl=/".into(),
        ];
        let spec = RedirectSpec {
            params: vec!["myReturn".into()],
            ..Default::default()
        };
        let p = params(&urls, "https://a.test/records", &spec).unwrap();
        let got: Vec<(&str, &str)> = p
            .iter()
            .map(|p| (access_path(&p.url), p.name.as_str()))
            .collect();
        assert_eq!(
            got,
            vec![
                ("/Account/Login", "ReturnUrl"),
                ("/go", "target"),
                ("/x", "back"),
                ("/cb", "myReturn"),
            ]
        );
    }

    fn access_path(u: &str) -> &str {
        let p = u.split("://").nth(1).unwrap_or(u);
        let p = &p[p.find('/').unwrap_or(0)..];
        p.split('?').next().unwrap_or(p)
    }

    #[test]
    fn sets_the_parameter_and_spots_the_way_out() {
        let u = with_param(
            "https://a.test/login?ReturnUrl=%2F&x=1",
            "ReturnUrl",
            "//pneumatic-redirect.invalid/",
        )
        .unwrap();
        assert_eq!(
            u,
            "https://a.test/login?ReturnUrl=%2F%2Fpneumatic-redirect.invalid%2F&x=1"
        );
        assert!(left_for_target(&[
            "https://PNEUMATIC-REDIRECT.invalid/".into()
        ]));
        assert!(!left_for_target(&[
            "https://a.test/?u=https://pneumatic-redirect.invalid/".into()
        ]));
        assert_eq!(payloads().len(), 4);
    }

    #[test]
    fn one_finding_per_parameter() {
        let row = |p: &str, payload: &str, r: bool| Row {
            url: "https://a.test/login".into(),
            param: p.into(),
            payload: payload.into(),
            as_who: "signed-in".into(),
            redirected: r,
            error: None,
        };
        let r = analyze(
            vec![
                row("ReturnUrl", "absolute URL", true),
                row("ReturnUrl", "backslash", true),
                row("next", "absolute URL", false),
            ],
            vec![],
            "https://a.test/login",
        );
        assert_eq!(r.report.findings.len(), 1);
        assert_eq!(r.report.findings[0].id, "open-redirect");
        assert!(r.report.findings[0].evidence.contains("backslash"));
        assert!(r.to_markdown().contains("REDIRECTED OUT"));
    }
}
