//! Input fuzzing: awkward but harmless values typed into the app's fields, watching for the
//! app to break. **This acts on the app**: it types into fields (and presses Enter only when
//! `submit` is on), so it is off unless the caller passes `allow_active: true`
//! (pneumatic-mcp needs `--allow-active-checks`). Test environments only.
//!
//! Every value is non-destructive. There is no `DROP`, `DELETE`, `UPDATE` or `INSERT`, no
//! sleep (`SLEEP`, `WAITFOR`, `BENCHMARK`, `pg_sleep`), no always-true condition (`OR 1=1`)
//! and no `UNION`: a single unbalanced quote is enough to show that a value reaches a query
//! unescaped. A unit test checks the list.
//!
//! The classes:
//! - `quote`: a lone `'` or `"` after a marker (broken SQL or script strings show up as
//!   database errors, stack traces or 500s)
//! - `template`: `{{7*191}}`, `${7*191}`, `<%= 7*191 %>`, `#{7*191}`; seeing `1337` next to
//!   the marker means the server or the page evaluated the input as a template
//! - `long`: 5000 characters (missing length limits, buffer handling)
//! - `unicode`: right-to-left override, combining marks, emoji, a zero-width joiner
//! - `numeric`: `-1`, `0`, `2147483648`, `1e309`, `NaN` in number fields only
//! - `format`: `%s%n%x{0}` (format-string handling)
//! - `crlf`: a carriage return and line feed followed by a made-up header; seeing
//!   `x-pneumatic` come back as a response header means header injection
//! - `html`: a harmless custom tag; finding it in the DOM means the value was parsed as HTML
//!   (`dom_xss_check` looks at this in depth)
//!
//! After each value the check looks for: new responses with status 500 or above, database
//! errors and stack traces in the page or the console that were not there before (the
//! `leaky_error_scan` rules), the template result, the custom tag, the header, Blazor's
//! error bar, and new console exceptions. Findings show the field, the class and a short
//! masked snippet, never whole values. This supports a pen test, it does not replace one.

use std::collections::BTreeSet;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::access;
use crate::driver::Driver;
use crate::leaks::{self, LeakKind, LeakSource};
use crate::security::{Finding, SecurityReport, Severity, mask_finding};
use crate::tab::Tab;

pub const NOTE: &str = "Active check on a test environment: non-destructive values (lone quotes, \
template expressions, long and unusual text, edge numbers, a header-injection probe, a harmless \
tag) were typed into fields while the page, console and responses were watched. No destructive \
or time-based SQL. Supports a pen test, does not replace one.";

/// Words that never appear in a payload (checked in the tests).
pub const FORBIDDEN: &[&str] = &[
    "drop",
    "delete",
    "update ",
    "insert",
    "truncate",
    "union",
    "sleep",
    "waitfor",
    "benchmark",
    "or 1=1",
    "' or '",
    "exec",
    "xp_",
    "shutdown",
    "alter",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PayloadClass {
    Quote,
    Template,
    Long,
    Unicode,
    Numeric,
    Format,
    Crlf,
    Html,
}

impl PayloadClass {
    pub const ALL: [PayloadClass; 8] = [
        PayloadClass::Quote,
        PayloadClass::Template,
        PayloadClass::Long,
        PayloadClass::Unicode,
        PayloadClass::Numeric,
        PayloadClass::Format,
        PayloadClass::Crlf,
        PayloadClass::Html,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            PayloadClass::Quote => "quote",
            PayloadClass::Template => "template",
            PayloadClass::Long => "long",
            PayloadClass::Unicode => "unicode",
            PayloadClass::Numeric => "numeric",
            PayloadClass::Format => "format",
            PayloadClass::Crlf => "crlf",
            PayloadClass::Html => "html",
        }
    }

    /// Numeric values go only into number fields; the rest only into text fields.
    pub fn for_number_fields(self) -> bool {
        self == PayloadClass::Numeric
    }
}

/// One value to type: its class, a short label for reports, and the text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Payload {
    pub class: PayloadClass,
    pub label: &'static str,
    pub value: String,
}

/// The values for a class, built around the marker `m`.
pub fn payloads(class: PayloadClass, m: &str) -> Vec<Payload> {
    let p = |label, value: String| Payload {
        class,
        label,
        value,
    };
    match class {
        PayloadClass::Quote => vec![
            p("single quote", format!("{m}'")),
            p("double quote", format!("{m}\"")),
        ],
        PayloadClass::Template => vec![
            p("{{ }}", format!("{m}{{{{7*191}}}}")),
            p("${ }", format!("{m}${{7*191}}")),
            p("<%= %>", format!("{m}<%= 7*191 %>")),
            p("#{ }", format!("{m}#{{7*191}}")),
        ],
        PayloadClass::Long => vec![p("5000 characters", format!("{m}{}", "A".repeat(5000)))],
        PayloadClass::Unicode => vec![p(
            "rtl, combining, emoji",
            format!("{m}\u{202e}abc\u{202c} e\u{301}\u{301}\u{301} \u{1f9ea}\u{200d}\u{1f4a5}"),
        )],
        PayloadClass::Numeric => ["-1", "0", "2147483648", "1e309", "NaN"]
            .into_iter()
            .map(|v| p("edge number", v.to_string()))
            .collect(),
        PayloadClass::Format => vec![p("format string", format!("{m}%s%n%x{{0}}"))],
        PayloadClass::Crlf => vec![p("crlf header", format!("{m}\r\nX-Pneumatic: 1"))],
        PayloadClass::Html => vec![p("custom tag", format!("{m}<pnzb-{m}></pnzb-{m}>"))],
    }
}

fn d_classes() -> Vec<PayloadClass> {
    PayloadClass::ALL.to_vec()
}
fn d_pages() -> usize {
    3
}
fn d_probes() -> usize {
    60
}
fn d_settle() -> u64 {
    1000
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FuzzSpec {
    /// Pages to try besides the ones the test opened.
    #[serde(default)]
    pub pages: Vec<String>,
    /// URLs never opened: by default anything that looks like logout, delete, reset...
    #[serde(default = "access::default_skip")]
    pub skip: Vec<String>,
    /// Which classes to send. Default: all.
    #[serde(default = "d_classes")]
    pub classes: Vec<PayloadClass>,
    /// Press Enter in the field after typing (submits forms). Default false.
    #[serde(default)]
    pub submit: bool,
    /// At most this many pages. Default 3.
    #[serde(default = "d_pages")]
    pub max_pages: usize,
    /// At most this many values typed in all. Default 60.
    #[serde(default = "d_probes")]
    pub max_probes: usize,
    /// Time to let the page react, in milliseconds. Default 1000.
    #[serde(default = "d_settle")]
    pub settle_ms: u64,
}

impl Default for FuzzSpec {
    fn default() -> Self {
        serde_json::from_str("{}").expect("defaults")
    }
}

impl FuzzSpec {
    pub fn from_file(path: &std::path::Path) -> Result<Self> {
        let s =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        serde_json::from_str(&s).with_context(|| format!("parsing {}", path.display()))
    }
}

#[derive(Debug, Clone)]
pub struct FuzzCheck {
    pub allow_active: bool,
    pub spec: FuzzSpec,
}

/// What one typed value did. Text fields are kept only until `analyze` masks what it reports.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Probe {
    /// masked page URL
    pub page: String,
    pub field: String,
    pub class: Option<PayloadClass>,
    pub label: String,
    /// statuses of responses that arrived after the value was typed
    pub statuses: Vec<i64>,
    /// a response header named x-pneumatic came back
    pub header_injected: bool,
    /// the marker followed by 1337 appeared in the page
    pub template_evaluated: bool,
    /// the custom tag is in the DOM
    pub tag_parsed: bool,
    /// Blazor's error bar became visible
    pub blazor_error: bool,
    /// page text before typing, and after (for the leak rules)
    #[serde(skip_serializing)]
    pub text_before: String,
    #[serde(skip_serializing)]
    pub text_after: String,
    /// console errors and exceptions that arrived after typing
    #[serde(skip_serializing)]
    pub console: Vec<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FuzzReport {
    pub url: String,
    pub findings: Vec<Finding>,
    /// values typed, per class
    pub tried: Vec<(String, usize)>,
    pub notes: Vec<String>,
    pub note: String,
}

impl FuzzReport {
    pub fn security_report(&self) -> SecurityReport {
        SecurityReport {
            url: self.url.clone(),
            findings: self.findings.clone(),
            note: NOTE.into(),
        }
    }
}

fn leak_ids(url: &str, kind: LeakKind, text: &str) -> BTreeSet<String> {
    if text.is_empty() {
        return BTreeSet::new();
    }
    let src = LeakSource {
        kind,
        location: "page".into(),
        name: String::new(),
        text: text.to_string(),
    };
    leaks::analyze(url, &[src], 1)
        .into_iter()
        .map(|f| f.id)
        .collect()
}

/// Turn probes into findings (pure, so it is tested without a browser).
pub fn analyze(probes: &[Probe], notes: Vec<String>, page_url: &str) -> FuzzReport {
    use std::collections::BTreeMap;
    // id -> (severity, title, detail, evidence lines)
    let mut groups: BTreeMap<String, (Severity, String, String, Vec<String>)> = BTreeMap::new();
    let mut add = |id: &str, sev: Severity, title: &str, detail: &str, ev: String| {
        let g =
            groups
                .entry(id.to_string())
                .or_insert((sev, title.into(), detail.into(), Vec::new()));
        g.0 = g.0.max(sev);
        if !g.3.contains(&ev) && g.3.len() < 10 {
            g.3.push(ev);
        }
    };
    let mut tried: BTreeMap<String, usize> = BTreeMap::new();
    for p in probes {
        let class = p.class.map(|c| c.as_str()).unwrap_or("?");
        *tried.entry(class.to_string()).or_default() += 1;
        let at = format!("{} field \"{}\" ({class}: {})", p.page, p.field, p.label);
        if let Some(s) = p.statuses.iter().copied().filter(|s| *s >= 500).max() {
            add(
                "fuzz-server-error",
                Severity::Medium,
                "Server error after unusual input",
                "A response with status 500 or above came back after a value was typed. The \
                 server does not handle that input; check its validation and error handling.",
                format!("{at}: status {s}"),
            );
        }
        if p.header_injected {
            add(
                "fuzz-header-injection",
                Severity::High,
                "Input reached a response header (CRLF injection)",
                "A line break in the input became a new response header. Strip CR and LF \
                 before input goes into headers or redirects.",
                at.clone(),
            );
        }
        if p.template_evaluated {
            add(
                "fuzz-template-injection",
                Severity::High,
                "Input was evaluated as a template expression",
                "7*191 came back as 1337 next to the marker, so a template engine (server or \
                 client) ran the input. Never build templates from input.",
                at.clone(),
            );
        }
        if p.tag_parsed {
            add(
                "fuzz-html-parsed",
                Severity::Medium,
                "Input was parsed as HTML",
                "A harmless custom tag from the input appeared in the DOM. Encode input before \
                 putting it in the page; run dom_xss_check for the sink.",
                at.clone(),
            );
        }
        if p.blazor_error {
            add(
                "fuzz-blazor-error",
                Severity::Medium,
                "The Blazor app hit an unhandled error after input",
                "Blazor's error bar appeared after a value was typed: the component threw. \
                 Validate the input and handle the error.",
                at.clone(),
            );
        }
        let before = leak_ids(&p.page, LeakKind::Page, &p.text_before);
        let after = leak_ids(&p.page, LeakKind::Page, &p.text_after);
        let leaked: Vec<&String> = after.difference(&before).collect();
        if !leaked.is_empty() {
            let sev = if leaked.iter().any(|id| id.contains("sql")) {
                Severity::High
            } else {
                Severity::Medium
            };
            add(
                "fuzz-error-disclosure",
                sev,
                "Input made the page show internal errors",
                "After the value was typed the page showed text matching the leaky-error rules \
                 (database errors, stack traces, framework error pages) that it did not show \
                 before. A database error after a lone quote usually means the value reaches a \
                 query unescaped.",
                format!(
                    "{at}: {}",
                    leaked
                        .iter()
                        .map(|s| s.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            );
        }
        let console_hits: BTreeSet<String> = p
            .console
            .iter()
            .flat_map(|t| leak_ids(&p.page, LeakKind::Console, t))
            .collect();
        if !p.console.is_empty() {
            add(
                "fuzz-console-error",
                if console_hits.is_empty() {
                    Severity::Low
                } else {
                    Severity::Medium
                },
                "Console errors after unusual input",
                "The page logged errors or exceptions after a value was typed.",
                format!("{at}: {} error(s)", p.console.len()),
            );
        }
    }
    let mut findings: Vec<Finding> = groups
        .into_iter()
        .map(|(id, (severity, title, detail, ev))| Finding {
            id,
            severity,
            title: format!(
                "{title} ({} field{})",
                ev.len(),
                if ev.len() == 1 { "" } else { "s" }
            ),
            detail,
            evidence: ev.join(" | "),
            url: page_url.to_string(),
        })
        .collect();
    findings.sort_by(|a, b| b.severity.cmp(&a.severity).then(a.id.cmp(&b.id)));
    findings.iter_mut().for_each(mask_finding);
    FuzzReport {
        url: crate::trace::mask_url(crate::sensitive::Scanner::default_ref(), page_url),
        findings,
        tried: tried.into_iter().collect(),
        notes,
        note: NOTE.into(),
    }
}

const TAG_FIELDS_JS: &str = r#"(() => {
  const text = ['text', 'search', 'url', 'email', 'tel', ''];
  const els = [...document.querySelectorAll('input, textarea')]
    .filter(e => {
      const t = (e.getAttribute('type') || '').toLowerCase();
      return e.tagName === 'TEXTAREA' || text.includes(t) || t === 'number';
    })
    .filter(e => !e.disabled && !e.readOnly && e.getClientRects().length > 0)
    .slice(0, 20);
  return els.map((e, i) => {
    e.setAttribute('data-pneumatic-fuzz', String(i));
    const t = (e.getAttribute('type') || '').toLowerCase();
    return { name: e.name || e.id || e.getAttribute('aria-label') || e.placeholder || (e.tagName.toLowerCase() + ' ' + (i + 1)), number: t === 'number' };
  });
})()"#;

const COLLECT_JS: &str = r#"((m) => {
  const text = (document.body && document.body.innerText || '').slice(0, 20000);
  const bar = document.getElementById('blazor-error-ui');
  return {
    text,
    template: text.includes(m + '1337') || [...document.querySelectorAll('input, textarea')].some(e => String(e.value || '').includes(m + '1337')),
    tag: !!document.querySelector('pnzb-' + m),
    blazor: !!bar && getComputedStyle(bar).display !== 'none' && bar.getClientRects().length > 0,
  };
})"#;

#[derive(Debug, Clone, Default, Deserialize)]
struct Field {
    #[serde(default)]
    name: String,
    #[serde(default)]
    number: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct Collected {
    #[serde(default)]
    text: String,
    #[serde(default)]
    template: bool,
    #[serde(default)]
    tag: bool,
    #[serde(default)]
    blazor: bool,
}

async fn collect(t: &Tab, m: &str) -> Collected {
    t.eval(&format!(
        "{COLLECT_JS}({})",
        serde_json::to_string(m).unwrap_or_default()
    ))
    .await
    .ok()
    .and_then(|v| serde_json::from_value(v).ok())
    .unwrap_or_default()
}

async fn fresh_page(t: &Tab, page: &str, settle: Duration) -> Result<Vec<Field>> {
    let _ = t.goto("about:blank").await;
    t.goto(page).await?;
    tokio::time::sleep(settle).await;
    Ok(t.eval(TAG_FIELDS_JS)
        .await
        .ok()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default())
}

fn err_line(e: &anyhow::Error) -> String {
    format!("{e:#}")
        .lines()
        .next()
        .unwrap_or("")
        .chars()
        .take(120)
        .collect()
}

/// Type the payloads into the fields of the pages `tab` opened, as the signed-in user in a
/// fresh context.
pub async fn check(driver: &Driver, tab: &Tab, o: &FuzzCheck) -> Result<FuzzReport> {
    access::gate(o.allow_active)?;
    let page_url = tab.url().await?;
    let base = access::origin_of(&page_url)?;
    let skip = access::patterns(&o.spec.skip)?;
    let framework = Regex::new(access::FRAMEWORK).expect("framework regex");
    let mut pages: Vec<String> = Vec::new();
    let obs = tab.observations();
    let docs = obs
        .responses
        .iter()
        .filter(|r| r.resource_type == "Document" && (200..300).contains(&r.status))
        .map(|r| r.url.clone())
        .chain(std::iter::once(page_url.clone()))
        .chain(o.spec.pages.iter().cloned());
    for d in docs {
        let Ok(u) = base.join(&d) else { continue };
        let s = u.to_string();
        if !access::same_origin(&u, &base)
            || framework.is_match(u.path())
            || skip.iter().any(|p| p.matches(&s))
            || pages
                .iter()
                .any(|p| access::path_of(p) == access::path_of(&s))
        {
            continue;
        }
        pages.push(s);
    }
    let mut notes = Vec::new();
    if pages.len() > o.spec.max_pages {
        notes.push(format!(
            "{} page(s) left out: over max_pages",
            pages.len() - o.spec.max_pages
        ));
        pages.truncate(o.spec.max_pages);
    }
    if pages.is_empty() {
        bail!("nothing to check: the tab has not opened a page of the app yet");
    }
    let m = crate::domxss::marker();
    let me = tab.storage_state().await?;
    let settle = Duration::from_millis(o.spec.settle_ms.min(30_000));
    let sc = crate::sensitive::Scanner::default_ref();
    let mut classes = o.spec.classes.clone();
    classes.sort();
    classes.dedup();
    let (ctx, t) = access::fresh_tab(driver, Some(&me), &[]).await?;
    let res = async {
        let mut probes = Vec::new();
        let mut budget = o.spec.max_probes;
        'pages: for page in &pages {
            let shown = crate::trace::mask_url(sc, page);
            let fields = fresh_page(&t, page, settle).await?;
            if fields.is_empty() {
                notes.push(format!("{shown}: no visible text or number fields"));
            }
            for (i, field) in fields.iter().enumerate() {
                for class in &classes {
                    if class.for_number_fields() != field.number {
                        continue;
                    }
                    for p in payloads(*class, &m) {
                        if budget == 0 {
                            notes.push("stopped at max_probes".into());
                            break 'pages;
                        }
                        budget -= 1;
                        // a clean page for each value, so one value can't be blamed on another
                        let _ = fresh_page(&t, page, settle).await?;
                        let before = collect(&t, &m).await;
                        let seen = t.observations();
                        let (n_resp, n_console) = (seen.responses.len(), seen.console.len());
                        let sel = format!("[data-pneumatic-fuzz=\"{i}\"]");
                        let mut error = t.fill(&sel, &p.value).await.err().map(|e| err_line(&e));
                        if error.is_none() && o.spec.submit {
                            error = t.press_on(&sel, "Enter").await.err().map(|e| err_line(&e));
                        }
                        tokio::time::sleep(settle).await;
                        let after = collect(&t, &m).await;
                        let now = t.observations();
                        let new_resp = now.responses.iter().skip(n_resp);
                        let (statuses, header_injected) =
                            new_resp.fold((Vec::new(), false), |(mut s, h), r| {
                                s.push(r.status);
                                (s, h || r.headers.contains_key("x-pneumatic"))
                            });
                        let console = now
                            .console
                            .iter()
                            .skip(n_console)
                            .filter(|c| c.level == "error" || c.level == "exception")
                            .map(|c| c.text.chars().take(500).collect())
                            .collect();
                        probes.push(Probe {
                            page: shown.clone(),
                            field: field.name.chars().take(60).collect(),
                            class: Some(*class),
                            label: p.label.to_string(),
                            statuses,
                            header_injected,
                            template_evaluated: after.template,
                            tag_parsed: after.tag,
                            blazor_error: after.blazor && !before.blazor,
                            text_before: before.text,
                            text_after: after.text,
                            console,
                            error,
                        });
                    }
                }
            }
        }
        anyhow::Ok(probes)
    }
    .await;
    let _ = t.close().await;
    let _ = driver.close_context(ctx).await;
    let probes = res?;
    Ok(analyze(&probes, notes, &page_url))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payloads_are_non_destructive() {
        let m = "pneumaticabcd1234";
        for c in PayloadClass::ALL {
            let ps = payloads(c, m);
            assert!(!ps.is_empty(), "{c:?}");
            for p in ps {
                let low = p.value.to_lowercase();
                for w in FORBIDDEN {
                    assert!(!low.contains(w), "{c:?} payload contains {w:?}: {low:?}");
                }
                if !c.for_number_fields() {
                    assert!(p.value.starts_with(m), "{c:?} payload carries the marker");
                }
            }
        }
        let t = payloads(PayloadClass::Template, m);
        assert!(
            t.iter().all(|p| !p.value.contains("1337")),
            "1337 only appears if evaluated"
        );
        assert_eq!(
            payloads(PayloadClass::Template, m)[0].value,
            format!("{m}{{{{7*191}}}}")
        );
    }

    #[test]
    fn spec_defaults() {
        let s = FuzzSpec::default();
        assert_eq!(s.classes.len(), 8);
        assert!(!s.submit);
        assert_eq!(s.max_pages, 3);
        let s: FuzzSpec = serde_json::from_str(r#"{"classes":["quote","crlf"]}"#).unwrap();
        assert_eq!(s.classes, vec![PayloadClass::Quote, PayloadClass::Crlf]);
    }

    #[test]
    fn findings_from_probes() {
        let base = Probe {
            page: "https://app.example.test/search".into(),
            field: "q".into(),
            class: Some(PayloadClass::Quote),
            label: "single quote".into(),
            text_before: "Search results".into(),
            ..Default::default()
        };
        let sql = Probe {
            statuses: vec![200, 500],
            text_after: "Unclosed quotation mark after the character string 'pneumaticabcd1234''."
                .into(),
            ..base.clone()
        };
        let tmpl = Probe {
            class: Some(PayloadClass::Template),
            label: "{{ }}".into(),
            template_evaluated: true,
            ..base.clone()
        };
        let crlf = Probe {
            class: Some(PayloadClass::Crlf),
            header_injected: true,
            console: vec!["Uncaught TypeError: x is undefined".into()],
            ..base.clone()
        };
        let clean = Probe {
            text_after: "Search results".into(),
            statuses: vec![200],
            ..base.clone()
        };
        let r = analyze(
            &[sql, tmpl, crlf, clean],
            vec![],
            "https://app.example.test/search",
        );
        let ids: Vec<&str> = r.findings.iter().map(|f| f.id.as_str()).collect();
        assert!(ids.contains(&"fuzz-server-error"), "{ids:?}");
        assert!(ids.contains(&"fuzz-template-injection"), "{ids:?}");
        assert!(ids.contains(&"fuzz-header-injection"), "{ids:?}");
        assert!(ids.contains(&"fuzz-console-error"), "{ids:?}");
        let leak = r
            .findings
            .iter()
            .find(|f| f.id == "fuzz-error-disclosure")
            .expect("sql error found");
        assert_eq!(leak.severity, Severity::High);
        assert_eq!(r.findings[0].severity, Severity::High);
        assert!(r.note.contains("does not replace"));
        assert_eq!(
            r.tried.iter().map(|(_, n)| n).sum::<usize>(),
            4,
            "{:?}",
            r.tried
        );
        // the same error text before and after is not blamed on the input
        let r = analyze(
            &[Probe {
                text_before: "Unclosed quotation mark after the character string".into(),
                text_after: "Unclosed quotation mark after the character string".into(),
                ..base
            }],
            vec![],
            "https://app.example.test/search",
        );
        assert!(r.findings.is_empty(), "{:?}", r.findings);
    }

    #[test]
    fn findings_never_show_full_values() {
        let p = Probe {
            page: "https://app.example.test/p".into(),
            field: "note".into(),
            class: Some(PayloadClass::Quote),
            label: "single quote".into(),
            text_after: "SqlException: near 'alice.example@example.test' 123-45-6789".into(),
            ..Default::default()
        };
        let r = analyze(&[p], vec![], "https://app.example.test/p");
        let all = serde_json::to_string(&r).unwrap();
        assert!(!all.contains("123-45-6789"), "{all}");
        assert!(!all.contains("alice.example@example.test"), "{all}");
    }
}
