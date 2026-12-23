//! Passive scans on recorded traffic, with no live page: a HAR file ([`crate::har`]) or the
//! network log of a page that closed before it could be scanned ([`crate::watch`]).
//!
//! The scans that only need responses, headers, bodies and cookies run as they do on a live
//! tab: `security`, `sensitive`, `leaks` and `persistence`. What needs the rendered page is left
//! out, and [`unsupported`] says so: `a11y`, `overshare` (it compares API fields with what the
//! page shows), `formats`, `layout` and `scripts`. Facts the browser would have read from the DOM (a
//! `<meta>` CSP, forms, password fields, hidden inputs) are read from the document's HTML
//! instead, so a page built by script after load has fewer of them.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use regex::Regex;

use crate::leaks::{self, LeakKind, LeakSource};
use crate::observe::Observations;
use crate::persistence::{self, CachedResponse, PersistenceFacts, RequestRef};
use crate::scans::{ScanFinding, ScanKind, ScanOptions};
use crate::security::{self, CookieFact, Finding, FormFact, PageFacts, PasswordField, Severity};
use crate::sensitive::{self, Scanner, Source, SourceKind};

/// The scans that work on recorded traffic.
pub const SUPPORTED: [ScanKind; 4] = [
    ScanKind::Security,
    ScanKind::Sensitive,
    ScanKind::Leaks,
    ScanKind::Persistence,
];

/// The chosen scans that need a live page, with the reason, for the report.
pub fn unsupported(kinds: &[ScanKind]) -> Vec<(ScanKind, &'static str)> {
    kinds
        .iter()
        .filter(|k| !SUPPORTED.contains(k))
        .map(|&k| {
            (
                k,
                match k {
                    ScanKind::A11y => "axe-core needs the rendered page",
                    ScanKind::Overshare => {
                        "it compares API fields with the text the page shows, which a recording does not have"
                    }
                    ScanKind::Formats | ScanKind::Layout => "its rules read the rendered page",
                    ScanKind::Scripts => {
                        "it reads script tags and library versions from the running page"
                    }
                    _ => "needs a live page",
                },
            )
        })
        .collect()
}

/// One page's worth of recorded traffic.
#[derive(Debug, Clone, Default)]
pub struct RecordedPage {
    /// The page's address (its main document).
    pub url: String,
    /// When the page loaded, seconds since the Unix epoch (certificate expiry is judged
    /// against this, so an old recording is judged as of when it was made).
    pub time: f64,
    pub obs: Observations,
    /// Response bodies as text, by [`crate::observe::ResponseInfo::request_id`].
    pub bodies: BTreeMap<String, String>,
    /// Cookies the server set (from `Set-Cookie`), with their values for the sensitive scan.
    pub cookies: Vec<RecordedCookie>,
    /// Addresses of the documents this page went through, in order (redirects included).
    pub history: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct RecordedCookie {
    pub fact: CookieFact,
    pub value: String,
}

impl RecordedPage {
    /// The main document's HTML, if the recording kept it.
    pub fn html(&self) -> Option<&str> {
        let doc = self
            .obs
            .responses
            .iter()
            .rev()
            .find(|r| r.resource_type == "Document" && r.url == self.url)
            .or_else(|| self.obs.last_document())?;
        self.bodies.get(&doc.request_id).map(String::as_str)
    }

    fn bodies_of(&self, types: &[&str]) -> Vec<(&crate::observe::ResponseInfo, &str)> {
        self.obs
            .responses
            .iter()
            .filter(|r| types.contains(&r.resource_type.as_str()))
            .filter_map(|r| self.bodies.get(&r.request_id).map(|b| (r, b.as_str())))
            .collect()
    }
}

/// Run the chosen scans on a recorded page. Scans in [`unsupported`] are skipped.
pub fn run(page: &RecordedPage, kinds: &[ScanKind], opts: &ScanOptions) -> Vec<ScanFinding> {
    let mut out = Vec::new();
    for &k in kinds {
        let res: anyhow::Result<Vec<Finding>> = match k {
            ScanKind::Security => Ok(security_findings(page)),
            ScanKind::Sensitive => sensitive_findings(page, &opts.sensitive),
            ScanKind::Leaks => Ok(leak_findings(page)),
            ScanKind::Persistence => persistence_findings(page, &opts.sensitive),
            _ => continue,
        };
        match res {
            Ok(f) => out.extend(
                f.into_iter()
                    .map(|finding| ScanFinding { scan: k, finding }),
            ),
            Err(e) => out.push(ScanFinding {
                scan: k,
                finding: Finding {
                    id: "scan-error".into(),
                    severity: Severity::Info,
                    title: format!("{} scan did not run", k.name()),
                    detail: e.to_string(),
                    evidence: String::new(),
                    url: String::new(),
                },
            }),
        }
    }
    out
}

fn scanner_for(opts: &sensitive::SensitiveOptions) -> anyhow::Result<Option<Scanner>> {
    if opts.patterns.is_empty()
        && opts.use_defaults
        && opts.enable.is_empty()
        && opts.disable.is_empty()
    {
        Ok(None)
    } else {
        Scanner::new(opts).map(Some)
    }
}

// ------------------------------------------------------------------------------------------
// security

fn security_findings(page: &RecordedPage) -> Vec<Finding> {
    let html = page.html();
    let facts = page_facts(&page.url, html.unwrap_or(""));
    let cookies: Vec<CookieFact> = page.cookies.iter().map(|c| c.fact.clone()).collect();
    let mut out = security::analyze(&facts, &page.obs, &cookies, page.time);
    if html.is_none() {
        // without the HTML a `<meta>` policy cannot be seen
        out.retain(|f| f.id != "header.csp_missing");
    }
    out
}

/// The DOM facts the security scan reads, taken from HTML text.
pub fn page_facts(url: &str, html: &str) -> PageFacts {
    let origin = url::Url::parse(url)
        .map(|u| u.origin().ascii_serialization())
        .unwrap_or_default();
    let mut facts = PageFacts {
        url: url.to_string(),
        is_secure_context: url.starts_with("https://") || origin.starts_with("http://localhost"),
        origin,
        ..Default::default()
    };
    let html = strip_blocks(html, &["script", "style"]);
    // forms, in order, so a password field can name the form it is in
    let mut forms: Vec<(usize, BTreeMap<String, String>)> = Vec::new();
    for m in tag_re("form").find_iter(&html) {
        let a = attrs(m.as_str());
        facts.forms.push(FormFact {
            action: resolve(url, a.get("action").map(String::as_str).unwrap_or("")),
            method: a
                .get("method")
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_else(|| "get".into()),
        });
        forms.push((m.start(), a));
    }
    for m in tag_re("meta").find_iter(&html) {
        let a = attrs(m.as_str());
        if a.get("http-equiv")
            .is_some_and(|v| v.eq_ignore_ascii_case("content-security-policy"))
            && let Some(c) = a.get("content")
        {
            facts.meta_csp.push(c.clone());
        }
    }
    for m in tag_re("input").find_iter(&html) {
        let a = attrs(m.as_str());
        if !a
            .get("type")
            .is_some_and(|t| t.eq_ignore_ascii_case("password"))
        {
            continue;
        }
        let form = forms.iter().rev().find(|(at, _)| *at < m.start());
        let fa = |k: &str| {
            form.and_then(|(_, f)| f.get(k).cloned())
                .unwrap_or_default()
        };
        facts.password.push(PasswordField {
            name: a
                .get("name")
                .or_else(|| a.get("id"))
                .cloned()
                .unwrap_or_default(),
            autocomplete: a.get("autocomplete").cloned().unwrap_or_default(),
            form_autocomplete: fa("autocomplete"),
            form_action: if form.is_some() {
                resolve(url, &fa("action"))
            } else {
                String::new()
            },
            form_method: if form.is_some() {
                let m = fa("method").to_ascii_lowercase();
                if m.is_empty() { "get".into() } else { m }
            } else {
                String::new()
            },
        });
    }
    for m in tag_re("a").find_iter(&html) {
        let a = attrs(m.as_str());
        if a.get("target").is_some_and(|t| t == "_blank")
            && !a
                .get("rel")
                .is_some_and(|r| r.contains("noopener") || r.contains("noreferrer"))
        {
            facts.blank_no_opener += 1;
        }
    }
    facts.inline_handlers = Regex::new(r#"(?i)\son[a-z]+\s*="#)
        .map(|r| r.find_iter(&html).count())
        .unwrap_or(0);
    facts
}

/// Resolve a form action against the page; an empty action posts to the page itself.
fn resolve(base: &str, href: &str) -> String {
    if href.is_empty() {
        return base.to_string();
    }
    url::Url::parse(base)
        .and_then(|b| b.join(href))
        .map(|u| u.to_string())
        .unwrap_or_else(|_| href.to_string())
}

fn tag_re(name: &str) -> &'static Regex {
    static RES: OnceLock<std::sync::Mutex<BTreeMap<String, &'static Regex>>> = OnceLock::new();
    let map = RES.get_or_init(Default::default);
    let mut g = map.lock().unwrap_or_else(|e| e.into_inner());
    g.entry(name.to_string()).or_insert_with(|| {
        Box::leak(Box::new(
            Regex::new(&format!(r#"(?is)<{name}\b(?:[^>"']|"[^"]*"|'[^']*')*>"#))
                .expect("tag regex"),
        ))
    })
}

/// Attributes of one start tag, names lower-cased, entities in values decoded.
fn attrs(tag: &str) -> BTreeMap<String, String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(
            r#"([A-Za-z_:][-A-Za-z0-9_:.]*)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'=<>`]+)))?"#,
        )
        .expect("attr regex")
    });
    // skip the tag name
    let body = tag
        .trim_start_matches('<')
        .trim_end_matches('>')
        .trim_end_matches('/');
    let body = body
        .split_once(char::is_whitespace)
        .map(|x| x.1)
        .unwrap_or("");
    re.captures_iter(body)
        .map(|c| {
            let v = c
                .get(2)
                .or_else(|| c.get(3))
                .or_else(|| c.get(4))
                .map(|m| decode_entities(m.as_str()))
                .unwrap_or_default();
            (c[1].to_ascii_lowercase(), v)
        })
        .collect()
}

fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    s.replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
}

/// Drop `<script>...</script>` and similar blocks (their text is not page content).
fn strip_blocks(html: &str, names: &[&str]) -> String {
    let mut s = html.to_string();
    for n in names {
        if let Ok(re) = Regex::new(&format!(r"(?is)<{n}\b[^>]*>.*?</{n}\s*>")) {
            s = re.replace_all(&s, " ").into_owned();
        }
    }
    s
}

/// The text a reader would see, roughly: tags and scripts removed, whitespace collapsed.
pub fn html_text(html: &str) -> String {
    static TAG: OnceLock<Regex> = OnceLock::new();
    let tag = TAG.get_or_init(|| Regex::new(r#"(?s)<(?:[^>"']|"[^"]*"|'[^']*')*>"#).expect("tag"));
    let s = strip_blocks(html, &["script", "style", "noscript", "template", "head"]);
    let s = decode_entities(&tag.replace_all(&s, " "));
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

// ------------------------------------------------------------------------------------------
// sensitive data

fn sensitive_findings(
    page: &RecordedPage,
    opts: &sensitive::SensitiveOptions,
) -> anyhow::Result<Vec<Finding>> {
    let custom = scanner_for(opts)?;
    let scanner = custom.as_ref().unwrap_or_else(|| Scanner::default_ref());
    let src = |kind, location: String, text: String| Source {
        kind,
        location,
        text,
        page_text: None,
    };
    let mut sources = Vec::new();
    if let Some(html) = page.html() {
        let body = strip_blocks(html, &["script", "style"]);
        if opts.include_visible {
            sources.push(src(
                SourceKind::Visible,
                "page text".into(),
                html_text(html),
            ));
        }
        for m in tag_re("input").find_iter(&body) {
            let a = attrs(m.as_str());
            let hidden = a
                .get("type")
                .is_some_and(|t| t.eq_ignore_ascii_case("hidden"));
            if let Some(v) = a.get("value").filter(|v| !v.is_empty()) {
                let name = a
                    .get("name")
                    .or_else(|| a.get("id"))
                    .cloned()
                    .unwrap_or_default();
                if hidden {
                    sources.push(src(
                        SourceKind::Hidden,
                        format!("input[type=hidden] {name}"),
                        v.clone(),
                    ));
                } else {
                    sources.push(src(
                        SourceKind::Attribute,
                        format!("input {name} value"),
                        v.clone(),
                    ));
                }
            }
        }
        static ANY: OnceLock<Regex> = OnceLock::new();
        let any = ANY.get_or_init(|| {
            Regex::new(r#"(?is)<([a-z][a-z0-9-]*)\b(?:[^>"']|"[^"]*"|'[^']*')*>"#).expect("tag")
        });
        for m in any.find_iter(&body) {
            let tag_name = m.as_str()[1..]
                .split(|c: char| c.is_whitespace() || c == '>' || c == '/')
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();
            if tag_name == "input" {
                continue;
            }
            for (k, v) in attrs(m.as_str()) {
                if !v.is_empty() && (k.starts_with("data-") || k == "title" || k == "value") {
                    sources.push(src(SourceKind::Attribute, format!("{tag_name}[{k}]"), v));
                }
            }
        }
    }
    for c in &page.cookies {
        sources.push(src(
            SourceKind::Cookie,
            format!("cookie {} ({})", c.fact.name, c.fact.domain),
            c.value.clone(),
        ));
    }
    sources.push(src(SourceKind::Url, "page URL".into(), page.url.clone()));
    for r in &page.obs.requests {
        sources.push(src(
            SourceKind::Url,
            format!("{} request", r.resource_type),
            r.url.clone(),
        ));
    }
    for c in &page.obs.console {
        sources.push(src(
            SourceKind::Console,
            format!("console {} {}", c.level, c.url),
            c.text.clone(),
        ));
    }
    if opts.include_network {
        for (r, body) in page
            .bodies_of(&["XHR", "Fetch"])
            .into_iter()
            .filter(|(_, b)| b.len() <= opts.max_body_bytes)
            .take(opts.max_bodies)
        {
            sources.push(src(
                SourceKind::Network,
                format!("{} {}", r.status, sensitive::strip_query(&r.url)),
                body.to_string(),
            ));
        }
    }
    let mut hits = scanner.scan(&sources);
    hits.dedup();
    Ok(sensitive::to_report(&page.url, &hits, opts.max_examples).findings)
}

// ------------------------------------------------------------------------------------------
// leaks

fn leak_findings(page: &RecordedPage) -> Vec<Finding> {
    let mut sources = leaks::sources_from(&page.obs);
    for (r, body) in page.bodies_of(&["Document", "XHR", "Fetch"]) {
        sources.push(LeakSource {
            kind: LeakKind::Body,
            location: format!(
                "{} {} {}",
                r.resource_type,
                r.status,
                sensitive::strip_query(&r.url)
            ),
            name: String::new(),
            text: body.to_string(),
        });
    }
    for (r, body) in page.bodies_of(&["Script"]) {
        sources.push(LeakSource {
            kind: LeakKind::Script,
            location: format!("Script {}", sensitive::strip_query(&r.url)),
            name: String::new(),
            text: body.to_string(),
        });
    }
    leaks::analyze(&page.url, &sources, 3)
}

// ------------------------------------------------------------------------------------------
// personal data left behind

fn persistence_findings(
    page: &RecordedPage,
    opts: &sensitive::SensitiveOptions,
) -> anyhow::Result<Vec<Finding>> {
    let custom = scanner_for(opts)?;
    let scanner = custom.as_ref().unwrap_or_else(|| Scanner::default_ref());
    let facts = PersistenceFacts {
        page_url: page.url.clone(),
        history: page.history.clone(),
        requests: page
            .obs
            .referers
            .iter()
            .map(|r| RequestRef {
                url: r.url.clone(),
                referer: r.referer.clone(),
            })
            .collect(),
        indexed_db: Vec::new(),
        responses: page
            .bodies_of(&["Document", "XHR", "Fetch"])
            .into_iter()
            .map(|(r, body)| CachedResponse {
                url: r.url.clone(),
                resource_type: r.resource_type.clone(),
                cache_control: r.headers.get("cache-control").cloned().unwrap_or_default(),
                pragma: r.headers.get("pragma").cloned().unwrap_or_default(),
                expires: r.headers.get("expires").cloned().unwrap_or_default(),
                body: body.to_string(),
            })
            .collect(),
    };
    Ok(persistence::report(
        &persistence::safe_url(&page.url),
        persistence::analyze(&facts, scanner),
    )
    .findings)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn facts_from_html() {
        let html = r#"<html><head><meta http-equiv="Content-Security-Policy" content="default-src 'self'">
            <script>var x = '<form action="http://evil">';</script></head><body>
            <form action="/login" method="POST" autocomplete="off">
              <input type="text" name="user"><input type='password' name="pw">
            </form>
            <form action="http://other.example.test/search"><input name=q></form>
            <a href="/x" target="_blank">x</a><a href="/y" target="_blank" rel="noopener">y</a>
            <button onclick="go()">go</button></body></html>"#;
        let f = page_facts("https://app.example.test/start", html);
        assert_eq!(f.meta_csp, vec!["default-src 'self'".to_string()]);
        assert_eq!(
            f.forms.len(),
            2,
            "the form inside the script is not counted"
        );
        assert_eq!(f.forms[0].action, "https://app.example.test/login");
        assert_eq!(f.forms[0].method, "post");
        assert_eq!(f.forms[1].method, "get");
        assert_eq!(f.password.len(), 1);
        assert_eq!(f.password[0].name, "pw");
        assert_eq!(f.password[0].form_autocomplete, "off");
        assert_eq!(f.password[0].form_method, "post");
        assert_eq!(f.blank_no_opener, 1);
        assert_eq!(f.inline_handlers, 1);
        assert!(f.is_secure_context);
        assert_eq!(f.origin, "https://app.example.test");
    }

    #[test]
    fn text_of_html() {
        assert_eq!(
            html_text(
                "<head><title>T</title></head><p>Hello&nbsp;<b>you</b></p><script>no()</script>"
            ),
            "Hello you"
        );
    }

    #[test]
    fn unsupported_kinds_have_reasons() {
        let u = unsupported(&ScanKind::ALL);
        let names: Vec<_> = u.iter().map(|(k, _)| k.name()).collect();
        assert_eq!(names, ["overshare", "a11y", "formats", "layout", "scripts"]);
    }
}
