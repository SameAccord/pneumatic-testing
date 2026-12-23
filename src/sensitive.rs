//! Sensitive data scan: looks for personal data (PII; health record numbers with the `healthcare` preset):
//! US SSNs, dates of birth, phone numbers, emails, payment card numbers, IBANs, plus optional
//! built-ins and your own patterns, in what the browser already holds: visible text, hidden
//! fields and elements, attributes, localStorage/sessionStorage, cookies, URLs, console output
//! and recorded API responses. Passive: it reads, it never sends anything.
//!
//! Reports carry the **location and a masked value only** (`***-**-6789`), never the full value.
//! The same masking is used by traces ([`crate::trace`]), reports and inventories; call
//! [`set_global`] once to make them use your pattern set too.
//!
//! Pattern sets: the defaults are `ssn`, `dob`, `phone`, `phone_intl`, `email`, `card` and
//! `iban`. Optional built-ins: `mrn` (medical record numbers). Presets: `healthcare` (= `mrn`).
//! Turn defaults off with `disable`, add optional ones with `enable`, or add your own regexes
//! with `patterns`:
//!
//! ```json
//! { "enable": ["healthcare"], "disable": ["phone_intl"],
//!   "patterns": [{ "name": "acct", "regex": "\\bACCT\\d{8}\\b", "severity": "high" }] }
//! ```

use std::collections::BTreeMap;
use std::sync::OnceLock;

use anyhow::{Context, Result};
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::observe::enum_str;
use crate::security::{Finding, SecurityReport, Severity};
use crate::tab::Tab;

pub const NOTE: &str = "Values are masked: only the location and a masked value are reported. \
Personal data shown on a screen that is meant to show it is listed as INFO; the same values in \
hidden fields, attributes, storage, cookies, URLs, console output or unshown API data rank higher.";

/// Where a value was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    Visible,
    Hidden,
    Attribute,
    Storage,
    Cookie,
    Url,
    Console,
    Network,
}

impl SourceKind {
    pub fn label(self) -> &'static str {
        match self {
            SourceKind::Visible => "visible text",
            SourceKind::Hidden => "hidden field or element",
            SourceKind::Attribute => "an HTML attribute",
            SourceKind::Storage => "web storage",
            SourceKind::Cookie => "a cookie",
            SourceKind::Url => "a URL",
            SourceKind::Console => "the console",
            SourceKind::Network => "an API response",
        }
    }
}

/// One piece of text to scan.
#[derive(Debug, Clone)]
pub struct Source {
    pub kind: SourceKind,
    pub location: String,
    pub text: String,
    /// For API responses: whether the value also appears on the page.
    pub page_text: Option<std::sync::Arc<String>>,
}

/// A pattern from config. `context` (optional) must match within 40 characters before the
/// value, or in the location/key, for the hit to count (used for dates of birth).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PatternSpec {
    pub name: String,
    pub regex: String,
    #[serde(default)]
    pub context: Option<String>,
    /// Severity when found outside visible text (default medium; storage/cookie/URL/console
    /// are raised to high).
    #[serde(default)]
    pub severity: Option<Severity>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SensitiveOptions {
    /// Extra patterns, for example your account or customer number formats.
    pub patterns: Vec<PatternSpec>,
    /// Use the default built-in patterns (see the module docs).
    pub use_defaults: bool,
    /// Optional built-ins or presets to add, by name (`mrn`, `healthcare`).
    pub enable: Vec<String>,
    /// Built-ins to leave out, by name (`phone_intl`, `iban`...).
    pub disable: Vec<String>,
    pub include_visible: bool,
    /// Fetch recorded XHR/fetch bodies (JSON and text) and scan them too.
    pub include_network: bool,
    pub max_bodies: usize,
    pub max_body_bytes: usize,
    /// Examples listed per finding.
    pub max_examples: usize,
}

impl Default for SensitiveOptions {
    fn default() -> Self {
        Self {
            patterns: Vec::new(),
            use_defaults: true,
            enable: Vec::new(),
            disable: Vec::new(),
            include_visible: true,
            include_network: true,
            max_bodies: 50,
            max_body_bytes: 2_000_000,
            max_examples: 5,
        }
    }
}

impl SensitiveOptions {
    /// Read options (or just a list of patterns) from a JSON file.
    pub fn from_file(path: &std::path::Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading pattern file {}", path.display()))?;
        if let Ok(o) = serde_json::from_str::<SensitiveOptions>(&text)
            && text.trim_start().starts_with('{')
        {
            return Ok(o);
        }
        let patterns: Vec<PatternSpec> = serde_json::from_str(&text)
            .context("pattern file must be options JSON or a list of {name, regex}")?;
        Ok(Self {
            patterns,
            ..Default::default()
        })
    }
}

/// A masked hit. There is deliberately no field for the raw value.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Hit {
    pub pattern: String,
    pub kind: SourceKind,
    pub location: String,
    pub masked: String,
    pub severity: Severity,
    /// API responses only: the value is not shown anywhere on the page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shown_on_page: Option<bool>,
}

struct Compiled {
    name: String,
    re: Regex,
    context: Option<Regex>,
    severity: Severity,
    check: fn(&str) -> bool,
}

fn any(_: &str) -> bool {
    true
}

fn valid_ssn(s: &str) -> bool {
    let d: String = s.chars().filter(char::is_ascii_digit).collect();
    if d.len() != 9 {
        return false;
    }
    let (a, g, n) = (&d[0..3], &d[3..5], &d[5..9]);
    !(a == "000" || a == "666" || a.starts_with('9') || g == "00" || n == "0000")
}

fn luhn(s: &str) -> bool {
    let d: Vec<u32> = s.chars().filter_map(|c| c.to_digit(10)).collect();
    if !(13..=19).contains(&d.len()) || d.iter().all(|x| *x == d[0]) {
        return false;
    }
    let mut sum = 0;
    for (i, x) in d.iter().rev().enumerate() {
        let mut v = *x;
        if i % 2 == 1 {
            v *= 2;
            if v > 9 {
                v -= 9;
            }
        }
        sum += v;
    }
    sum % 10 == 0
}

fn valid_phone(s: &str) -> bool {
    let d: String = s.chars().filter(char::is_ascii_digit).collect();
    d.len() == 10 && !d.starts_with('0') && !d.starts_with('1')
}

fn valid_intl_phone(s: &str) -> bool {
    let d = s.chars().filter(char::is_ascii_digit).count();
    (8..=15).contains(&d)
}

/// ISO 13616 mod-97 check.
fn valid_iban(s: &str) -> bool {
    let c: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    if !(15..=34).contains(&c.len()) {
        return false;
    }
    let (head, rest) = c.split_at(4);
    let mut r: u32 = 0;
    for ch in rest.chars().chain(head.chars()) {
        let v = match ch {
            '0'..='9' => ch as u32 - '0' as u32,
            'A'..='Z' => ch as u32 - 'A' as u32 + 10,
            _ => return false,
        };
        r = if v >= 10 {
            (r * 100 + v) % 97
        } else {
            (r * 10 + v) % 97
        };
    }
    r == 1
}

/// Optional built-ins (off unless named in `enable`), and presets that expand to them.
pub const OPTIONAL: &[&str] = &["mrn"];
pub const PRESETS: &[(&str, &[&str])] = &[("healthcare", &["mrn"])];

/// Every built-in pattern name, defaults first.
pub fn builtin_names() -> Vec<&'static str> {
    let mut v: Vec<&str> = Vec::new();
    for (n, ..) in BUILTINS {
        if !v.contains(n) {
            v.push(n);
        }
    }
    v
}

const BUILTINS: &[(&str, &str, Option<&str>, Severity)] = &[
    ("ssn", r"\b\d{3}-\d{2}-\d{4}\b", None, Severity::High),
    (
        "ssn",
        r"\b\d{9}\b",
        Some(r"(?i)\b(ssn|social\s*sec)"),
        Severity::High,
    ),
    (
        "mrn",
        r"(?i)\bMRN\s*[#:-]?\s*[A-Z]?\d{3,12}\b",
        None,
        Severity::Medium,
    ),
    (
        "mrn",
        r"\b[A-Z]?\d{5,12}\b",
        Some(r"(?i)\b(mrn|medical\s*record|med\s*rec)"),
        Severity::Medium,
    ),
    (
        "dob",
        r"\b(?:(?:19|20)\d{2}-\d{2}-\d{2}|\d{1,2}/\d{1,2}/(?:19|20)\d{2})\b",
        Some(r"(?i)\b(dob|d\.o\.b|birth|born)"),
        Severity::Medium,
    ),
    (
        "phone",
        r"(?:\(\d{3}\)\s?|\b\d{3}[-. ])\d{3}[-. ]\d{4}\b",
        None,
        Severity::Medium,
    ),
    (
        "email",
        r"\b[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,}\b",
        None,
        Severity::Medium,
    ),
    ("card", r"\b\d(?:[ -]?\d){12,18}\b", None, Severity::High),
    (
        "phone_intl",
        r"\+\d{1,3}(?:[ .-]?\(?\d{1,4}\)?){2,4}\b",
        None,
        Severity::Medium,
    ),
    (
        "iban",
        r"\b[A-Z]{2}\d{2}(?: ?[A-Z0-9]{4}){2,7}(?: ?[A-Z0-9]{1,3})?\b",
        None,
        Severity::High,
    ),
];

/// Key names that mark the value as sensitive whatever it looks like (storage keys, JSON keys,
/// data attributes).
pub const SENSITIVE_KEYS: &[&str] = &[
    "ssn",
    "social",
    "dob",
    "birth",
    "mrn",
    "medicalrecord",
    "phone",
    "email",
    "address",
    "street",
    "zip",
    "insurance",
    "policy",
    "diagnos",
    "allerg",
    "medication",
    "notes",
    "password",
    "passwd",
    "secret",
    "token",
    "apikey",
    "creditcard",
    "cardnumber",
];

/// Normalized key (`user_DOB` -> `userdob`) contains a sensitive word.
pub fn sensitive_key(key: &str) -> Option<&'static str> {
    let k: String = key
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_lowercase();
    SENSITIVE_KEYS.iter().copied().find(|w| k.contains(w))
}

/// Mask text on its way into a report, a trace or a log: personal data by pattern, and the
/// values of passwords, tokens and keys. A person's name has no pattern and is not caught.
pub fn mask_for_report(s: &str) -> String {
    crate::leaks::mask_secrets(&Scanner::default_ref().mask_text(s))
}

pub struct Scanner {
    pats: Vec<Compiled>,
}

impl Scanner {
    pub fn new(opts: &SensitiveOptions) -> Result<Self> {
        let mut pats = Vec::new();
        let mut wanted: Vec<String> = Vec::new();
        for e in &opts.enable {
            let e = e.trim().to_ascii_lowercase();
            if let Some((_, list)) = PRESETS.iter().find(|(p, _)| *p == e) {
                wanted.extend(list.iter().map(|s| s.to_string()));
            } else if builtin_names().contains(&e.as_str()) {
                wanted.push(e);
            } else {
                anyhow::bail!(
                    "unknown pattern or preset `{e}` in enable (built-ins: {}; presets: {})",
                    builtin_names().join(", "),
                    PRESETS.iter().map(|p| p.0).collect::<Vec<_>>().join(", ")
                );
            }
        }
        for d in &opts.disable {
            let d = d.trim().to_ascii_lowercase();
            if !builtin_names().contains(&d.as_str()) {
                anyhow::bail!(
                    "unknown pattern `{d}` in disable (built-ins: {})",
                    builtin_names().join(", ")
                );
            }
        }
        let on = |name: &str| {
            let default_on = opts.use_defaults && !OPTIONAL.contains(&name);
            (default_on || wanted.iter().any(|w| w == name))
                && !opts
                    .disable
                    .iter()
                    .any(|d| d.trim().eq_ignore_ascii_case(name))
        };
        {
            for (name, re, ctx, sev) in BUILTINS.iter().filter(|b| on(b.0)) {
                pats.push(Compiled {
                    name: name.to_string(),
                    re: Regex::new(re)?,
                    context: ctx.map(Regex::new).transpose()?,
                    severity: *sev,
                    check: match *name {
                        "ssn" => valid_ssn,
                        "card" => luhn,
                        "phone" => valid_phone,
                        "phone_intl" => valid_intl_phone,
                        "iban" => valid_iban,
                        _ => any,
                    },
                });
            }
        }
        for p in &opts.patterns {
            pats.push(Compiled {
                name: p.name.clone(),
                re: Regex::new(&p.regex)
                    .with_context(|| format!("pattern `{}` is not a valid regex", p.name))?,
                context: p
                    .context
                    .as_deref()
                    .map(Regex::new)
                    .transpose()
                    .with_context(|| format!("context of `{}` is not a valid regex", p.name))?,
                severity: p.severity.unwrap_or(Severity::Medium),
                check: any,
            });
        }
        Ok(Self { pats })
    }

    /// The process-wide scanner used for masking in traces, reports, inventories and
    /// snapshots: the defaults, or what [`set_global`] installed.
    pub fn default_ref() -> &'static Scanner {
        let g = global().read().unwrap_or_else(|e| e.into_inner());
        *g
    }

    /// Names of the patterns this scanner uses.
    pub fn pattern_names(&self) -> Vec<String> {
        let mut v: Vec<String> = Vec::new();
        for p in &self.pats {
            if !v.contains(&p.name) {
                v.push(p.name.clone());
            }
        }
        v
    }

    /// Masked matches in one text: (pattern name, masked value, byte range).
    pub fn find(&self, text: &str, location: &str) -> Vec<(String, String, Severity)> {
        let mut out: Vec<(String, String, Severity, usize, usize)> = Vec::new();
        for p in &self.pats {
            for m in p.re.find_iter(text) {
                if !(p.check)(m.as_str()) {
                    continue;
                }
                if let Some(ctx) = &p.context {
                    let mut start = m.start().saturating_sub(40);
                    while !text.is_char_boundary(start) {
                        start -= 1;
                    }
                    if !ctx.is_match(&text[start..m.start()]) && !ctx.is_match(location) {
                        continue;
                    }
                }
                // one value, one hit: skip matches inside an earlier match
                if out.iter().any(|o| m.start() < o.4 && m.end() > o.3) {
                    continue;
                }
                out.push((
                    p.name.clone(),
                    mask(&p.name, m.as_str()),
                    p.severity,
                    m.start(),
                    m.end(),
                ));
            }
        }
        out.into_iter().map(|(a, b, c, _, _)| (a, b, c)).collect()
    }

    /// Replace every sensitive value in `text` with its masked form. Used for traces,
    /// snapshots and inventories that are written to disk.
    pub fn mask_text(&self, text: &str) -> String {
        let mut spans: Vec<(usize, usize, String)> = Vec::new();
        for p in &self.pats {
            for m in p.re.find_iter(text) {
                if !(p.check)(m.as_str()) {
                    continue;
                }
                if let Some(ctx) = &p.context {
                    let mut start = m.start().saturating_sub(40);
                    while !text.is_char_boundary(start) {
                        start -= 1;
                    }
                    if !ctx.is_match(&text[start..m.start()]) {
                        continue;
                    }
                }
                if spans.iter().any(|s| m.start() < s.1 && m.end() > s.0) {
                    continue;
                }
                spans.push((m.start(), m.end(), mask(&p.name, m.as_str())));
            }
        }
        if spans.is_empty() {
            return text.to_string();
        }
        spans.sort_by_key(|s| s.0);
        let mut out = String::with_capacity(text.len());
        let mut at = 0;
        for (s, e, m) in spans {
            out.push_str(&text[at..s]);
            out.push_str(&m);
            at = e;
        }
        out.push_str(&text[at..]);
        out
    }

    /// Scan sources into masked hits with severities.
    pub fn scan(&self, sources: &[Source]) -> Vec<Hit> {
        let mut hits = Vec::new();
        for s in sources {
            for (pattern, masked, base) in self.find(&s.text, &s.location) {
                let (severity, shown) = rank(s, base, &pattern, &masked);
                hits.push(Hit {
                    pattern,
                    kind: s.kind,
                    location: s.location.clone(),
                    masked,
                    severity,
                    shown_on_page: shown,
                });
            }
        }
        hits
    }
}

fn global() -> &'static std::sync::RwLock<&'static Scanner> {
    static G: OnceLock<std::sync::RwLock<&'static Scanner>> = OnceLock::new();
    G.get_or_init(|| {
        let s = Scanner::new(&SensitiveOptions::default()).expect("default patterns");
        std::sync::RwLock::new(Box::leak(Box::new(s)))
    })
}

/// Use these options for all masking in this process (traces, reports, inventories, MCP
/// output), so a custom ID format or the `healthcare` preset is masked everywhere, not only
/// in [`scan`]. Call it once at start-up; each call keeps a small compiled pattern set alive.
pub fn set_global(opts: &SensitiveOptions) -> Result<()> {
    let s: &'static Scanner = Box::leak(Box::new(Scanner::new(opts)?));
    *global().write().unwrap_or_else(|e| e.into_inner()) = s;
    Ok(())
}

fn rank(s: &Source, base: Severity, pattern: &str, masked: &str) -> (Severity, Option<bool>) {
    let critical = base == Severity::High; // ssn, card, custom high
    match s.kind {
        SourceKind::Visible => (
            if critical {
                Severity::Low
            } else {
                Severity::Info
            },
            None,
        ),
        SourceKind::Hidden | SourceKind::Attribute => (base.max(Severity::Medium), None),
        SourceKind::Storage | SourceKind::Cookie | SourceKind::Url | SourceKind::Console => {
            (Severity::High, None)
        }
        SourceKind::Network => {
            let shown = s
                .page_text
                .as_ref()
                .map(|t| shown_on_page(t, pattern, masked));
            match shown {
                Some(true) => (Severity::Low, shown),
                _ => (base.max(Severity::Medium), shown),
            }
        }
    }
}

// The masked value keeps the last digits, which is enough to tell whether the page shows the
// same value (the page text is compared in masked form too).
fn shown_on_page(page: &str, pattern: &str, masked: &str) -> bool {
    Scanner::default_ref()
        .find(page, "")
        .iter()
        .any(|(p, m, _)| p == pattern && m == masked)
}

/// Mask a value for reports: keep separators, the year of a date, and a few trailing digits
/// (at most 4, at most half). Emails keep the first letter and the domain.
pub fn mask(pattern: &str, value: &str) -> String {
    if (pattern == "email" || (value.contains('@') && !value.contains(' ')))
        && let Some((local, domain)) = value.split_once('@')
    {
        let first = local.chars().next().unwrap_or('*');
        return format!("{first}***@{domain}");
    }
    let digits = value.chars().filter(char::is_ascii_digit).count();
    if pattern == "dob" {
        // keep a 4-digit year only
        let mut out = String::new();
        let mut run = String::new();
        let flush = |run: &mut String, out: &mut String| {
            if run.len() == 4 && (run.starts_with("19") || run.starts_with("20")) {
                out.push_str(run);
            } else {
                out.extend(run.chars().map(|_| '*'));
            }
            run.clear();
        };
        for c in value.chars() {
            if c.is_ascii_digit() {
                run.push(c);
            } else {
                flush(&mut run, &mut out);
                out.push(c);
            }
        }
        flush(&mut run, &mut out);
        return out;
    }
    if digits >= 4 {
        let keep = (digits / 2).min(4);
        let mut seen = 0;
        return value
            .chars()
            .map(|c| {
                if c.is_ascii_digit() {
                    seen += 1;
                    if seen > digits - keep { c } else { '*' }
                } else if c.is_ascii_alphabetic() && pattern != "mrn" {
                    '*'
                } else {
                    c
                }
            })
            .collect();
    }
    let n = value.chars().count();
    if n <= 4 {
        return "*".repeat(n.max(3));
    }
    let first: String = value.chars().take(1).collect();
    let last: String = value.chars().skip(n - 2).collect();
    format!("{first}***{last}")
}

/// Mask a whole value whose key marks it as sensitive (for storage and JSON fields that are
/// sensitive by name but match no pattern).
pub fn mask_by_key(value: &str) -> String {
    let n = value.chars().count();
    if n == 0 {
        return String::new();
    }
    if n <= 4 {
        return "****".into();
    }
    let last: String = value.chars().skip(n - 2).collect();
    format!("*** ({n} chars, ends {last})")
}

/// Turn hits into grouped findings (one per pattern and place kind) with a few examples each.
pub fn to_report(url: &str, hits: &[Hit], max_examples: usize) -> SecurityReport {
    let mut groups: BTreeMap<(SourceKind, String), Vec<&Hit>> = BTreeMap::new();
    for h in hits {
        groups
            .entry((h.kind, h.pattern.clone()))
            .or_default()
            .push(h);
    }
    let mut findings = Vec::new();
    for ((kind, pattern), list) in groups {
        let sev = list
            .iter()
            .map(|h| h.severity)
            .max()
            .unwrap_or(Severity::Info);
        let examples = list
            .iter()
            .take(max_examples)
            .map(|h| format!("{} → {}", h.location, h.masked))
            .collect::<Vec<_>>()
            .join("; ");
        let unshown = list
            .iter()
            .filter(|h| h.shown_on_page == Some(false))
            .count();
        let detail = match kind {
            SourceKind::Visible => {
                "Shown on screen. Expected on screens meant to show it; worth a look for SSNs and card numbers, which are usually masked.".to_string()
            }
            SourceKind::Hidden => "Present in the page but not shown: hidden inputs or hidden elements still reach the browser and anyone who views source.".to_string(),
            SourceKind::Attribute => "Present in HTML attributes (data-*, value, title...), which are not shown but are in the page source.".to_string(),
            SourceKind::Storage => "Stored in localStorage/sessionStorage, readable by any script on the origin and (localStorage) kept after the tab closes.".to_string(),
            SourceKind::Cookie => "Stored in a cookie value, sent with every request and kept by the browser.".to_string(),
            SourceKind::Url => "In a URL, which ends up in server logs, proxy logs, history and Referer headers.".to_string(),
            SourceKind::Console => "Written to the browser console.".to_string(),
            SourceKind::Network => format!(
                "Returned by an API response; {unshown} of {} not shown on the page (see api_overshare_check).",
                list.len()
            ),
        };
        findings.push(Finding {
            id: format!("sensitive-{}-{}", pattern, enum_str(&kind)),
            severity: sev,
            title: format!(
                "{} {}-like value{} in {}",
                list.len(),
                pattern.to_uppercase(),
                if list.len() == 1 { "" } else { "s" },
                kind.label()
            ),
            detail,
            evidence: examples,
            url: url.to_string(),
        });
    }
    findings.iter_mut().for_each(crate::security::mask_finding);
    findings.sort_by(|a, b| b.severity.cmp(&a.severity).then(a.id.cmp(&b.id)));
    SecurityReport {
        url: crate::trace::mask_url(Scanner::default_ref(), url),
        findings,
        note: NOTE.into(),
    }
}

/// JSON body of a recorded response, if it is JSON or text and small enough.
pub(crate) async fn bodies(
    tab: &Tab,
    max: usize,
    max_bytes: usize,
    types: &[&str],
) -> Vec<(crate::observe::ResponseInfo, String)> {
    let obs = tab.observations();
    let mut out = Vec::new();
    for r in obs
        .responses
        .iter()
        .rev()
        .filter(|r| types.contains(&r.resource_type.as_str()))
        .take(max)
    {
        if r.request_id.is_empty() || r.status == 204 || (300..400).contains(&r.status) {
            continue;
        }
        let m = r.mime.to_ascii_lowercase();
        let texty = m.contains("json")
            || m.starts_with("text/")
            || m.contains("javascript")
            || m.contains("xml");
        if !texty {
            continue;
        }
        if let Ok(Some(b)) = tab.response_body(&r.request_id).await
            && b.len() <= max_bytes
        {
            out.push((r.clone(), b));
        }
    }
    out.reverse();
    out
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct DomSources {
    url: String,
    visible: Vec<Loc>,
    hidden: Vec<Loc>,
    attributes: Vec<Loc>,
    storage: Vec<StorageItem>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Loc {
    loc: String,
    text: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct StorageItem {
    pub area: String,
    pub key: String,
    pub text: String,
}

/// Run the scan on the current page and everything the tab has recorded.
pub async fn scan(tab: &Tab, opts: &SensitiveOptions) -> Result<(SecurityReport, Vec<Hit>)> {
    let scanner = if opts.patterns.is_empty()
        && opts.use_defaults
        && opts.enable.is_empty()
        && opts.disable.is_empty()
    {
        None
    } else {
        Some(Scanner::new(opts)?)
    };
    let scanner = scanner.as_ref().unwrap_or_else(|| Scanner::default_ref());
    let dom: DomSources = serde_json::from_value(tab.helpers("L.sensitiveSources(500000)").await?)
        .unwrap_or_default();
    let page_text = std::sync::Arc::new(
        tab.helpers("L.pageText()")
            .await?
            .as_str()
            .unwrap_or("")
            .to_string(),
    );
    let mut sources = Vec::new();
    let src = |kind, location: String, text: String| Source {
        kind,
        location,
        text,
        page_text: None,
    };
    if opts.include_visible {
        for l in dom.visible {
            sources.push(src(SourceKind::Visible, l.loc, l.text));
        }
    }
    for l in dom.hidden {
        sources.push(src(SourceKind::Hidden, l.loc, l.text));
    }
    for l in dom.attributes {
        sources.push(src(SourceKind::Attribute, l.loc, l.text));
    }
    let mut key_hits = Vec::new();
    for s in dom.storage {
        let loc = format!("{}[{}]", s.area, s.key);
        if let Some(word) = sensitive_key(&s.key)
            && scanner.find(&s.text, &loc).is_empty()
            && !s.text.is_empty()
            && !matches!(word, "token" | "secret" | "password" | "passwd" | "apikey")
        {
            key_hits.push(Hit {
                pattern: format!("key:{word}"),
                kind: SourceKind::Storage,
                location: loc.clone(),
                masked: mask_by_key(&s.text),
                severity: Severity::Medium,
                shown_on_page: None,
            });
        }
        sources.push(src(SourceKind::Storage, loc, s.text));
    }
    for c in tab.page().get_cookies().await.unwrap_or_default() {
        sources.push(src(
            SourceKind::Cookie,
            format!("cookie {} ({})", c.name, c.domain),
            c.value,
        ));
    }
    let obs = tab.observations();
    sources.push(src(SourceKind::Url, "page URL".into(), dom.url.clone()));
    for r in &obs.responses {
        sources.push(src(
            SourceKind::Url,
            format!("{} request", r.resource_type),
            r.url.clone(),
        ));
    }
    for c in &obs.console {
        sources.push(src(
            SourceKind::Console,
            format!("console {} {}", c.level, c.url),
            c.text.clone(),
        ));
    }
    if opts.include_network {
        for (r, body) in bodies(tab, opts.max_bodies, opts.max_body_bytes, &["XHR", "Fetch"]).await
        {
            sources.push(Source {
                kind: SourceKind::Network,
                location: format!("{} {}", r.status, strip_query(&r.url)),
                text: body,
                page_text: Some(page_text.clone()),
            });
        }
    }
    let mut hits = scanner.scan(&sources);
    hits.extend(key_hits);
    // the same URL can be recorded many times
    hits.dedup();
    let report = to_report(&dom.url, &hits, opts.max_examples);
    Ok((report, hits))
}

pub(crate) fn strip_query(u: &str) -> String {
    u.split(['?', '#']).next().unwrap_or(u).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(kind: SourceKind, loc: &str, text: &str) -> Source {
        Source {
            kind,
            location: loc.into(),
            text: text.into(),
            page_text: None,
        }
    }

    #[test]
    fn masks_never_show_the_whole_value() {
        assert_eq!(mask("ssn", "123-45-6789"), "***-**-6789");
        assert_eq!(mask("phone", "(555) 010-0199"), "(***) ***-0199");
        assert_eq!(
            mask("email", "alice.example@example.test"),
            "a***@example.test"
        );
        assert_eq!(mask("dob", "1984-03-12"), "1984-**-**");
        assert_eq!(mask("dob", "3/12/1984"), "*/**/1984");
        assert_eq!(mask("mrn", "MRN0042"), "MRN**42");
        assert_eq!(
            mask("iban", "GB82 WEST 1234 5698 7654 32"),
            "**** **** **** **** **54 32"
        );
        assert_eq!(mask("card", "4111 1111 1111 1111"), "**** **** **** 1111");
        assert_eq!(mask_by_key("12 Elm Street"), "*** (13 chars, ends et)");
    }

    #[test]
    fn finds_defaults_with_context_and_validation() {
        let sc = Scanner::default_ref();
        let names = |t: &str| sc.find(t, "").into_iter().map(|x| x.0).collect::<Vec<_>>();
        assert_eq!(names("SSN 123-45-6789"), vec!["ssn"]);
        assert!(names("id 000-12-3456").is_empty(), "invalid SSN area");
        assert_eq!(names("DOB: 1984-03-12"), vec!["dob"]);
        assert!(
            names("Admitted 2026-03-12").is_empty(),
            "plain dates are not DOBs"
        );
        assert!(names("MRN0042").is_empty(), "mrn is opt-in");
        assert!(
            names("REC-0042").is_empty(),
            "record ids are not personal data"
        );
        assert_eq!(names("IBAN GB82 WEST 1234 5698 7654 32"), vec!["iban"]);
        assert!(
            names("GB82 WEST 1234 5698 7654 33").is_empty(),
            "fails mod-97"
        );
        assert_eq!(names("tel +44 20 7946 0958"), vec!["phone_intl"]);
        assert_eq!(names("call (555) 010-0199"), vec!["phone"]);
        assert_eq!(names("card 4111111111111111"), vec!["card"]);
        assert!(names("order 4111111111111112").is_empty(), "fails Luhn");
        assert_eq!(names("ana@example.test"), vec!["email"]);
        // dob context can come from the location (a JSON key)
        assert_eq!(
            sc.find("1984-03-12", "$.customer.dob")
                .into_iter()
                .map(|x| x.0)
                .collect::<Vec<_>>(),
            vec!["dob"]
        );
    }

    #[test]
    fn severity_depends_on_where() {
        let sc = Scanner::default_ref();
        let hits = sc.scan(&[
            s(SourceKind::Visible, "#result .dob", "DOB 1984-03-12"),
            s(SourceKind::Visible, "#ssn", "123-45-6789"),
            s(
                SourceKind::Hidden,
                "input[name=contactEmail]",
                "alice.example@example.test",
            ),
            s(
                SourceKind::Storage,
                "localStorage[last_record]",
                r#"{"ssn":"123-45-6789"}"#,
            ),
        ]);
        let sev: Vec<_> = hits
            .iter()
            .map(|h| (h.pattern.as_str(), h.severity))
            .collect();
        assert_eq!(
            sev,
            vec![
                ("dob", Severity::Info),
                ("ssn", Severity::Low),
                ("email", Severity::Medium),
                ("ssn", Severity::High)
            ]
        );
        assert!(hits.iter().all(|h| !h.masked.contains("123-45")));
    }

    #[test]
    fn network_hits_know_if_the_page_shows_them() {
        let sc = Scanner::default_ref();
        let page = std::sync::Arc::new("Example, Alice  DOB 1984-03-12".to_string());
        let hits = sc.scan(&[Source {
            kind: SourceKind::Network,
            location: "200 /api/record".into(),
            text: r#"{"dob":"1984-03-12","ssn":"123-45-6789"}"#.into(),
            page_text: Some(page),
        }]);
        let dob = hits.iter().find(|h| h.pattern == "dob").unwrap();
        let ssn = hits.iter().find(|h| h.pattern == "ssn").unwrap();
        assert_eq!(dob.shown_on_page, Some(true));
        assert_eq!(dob.severity, Severity::Low);
        assert_eq!(ssn.shown_on_page, Some(false));
        assert_eq!(ssn.severity, Severity::High);
    }

    #[test]
    fn mask_text_and_report() {
        let sc = Scanner::default_ref();
        let t = sc.mask_text("Customer SSN 123-45-6789, phone (555) 010-0199, DOB 1984-03-12");
        assert_eq!(
            t,
            "Customer SSN ***-**-6789, phone (***) ***-0199, DOB 1984-**-**"
        );
        let hits = sc.scan(&[s(
            SourceKind::Url,
            "page URL",
            "https://x.test/p?ssn=123-45-6789",
        )]);
        let r = to_report("https://x.test/p", &hits, 3);
        assert_eq!(r.findings.len(), 1);
        assert_eq!(r.findings[0].severity, Severity::High);
        assert!(!serde_json::to_string(&r).unwrap().contains("123-45"));
    }

    #[test]
    fn custom_patterns() {
        let o = SensitiveOptions {
            patterns: vec![PatternSpec {
                name: "acct".into(),
                regex: r"\bACCT-\d{6}\b".into(),
                context: None,
                severity: Some(Severity::High),
            }],
            use_defaults: false,
            ..Default::default()
        };
        let sc = Scanner::new(&o).unwrap();
        let h = sc.scan(&[s(SourceKind::Attribute, "div[data-acct]", "ACCT-123456")]);
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].severity, Severity::High);
        assert_eq!(h[0].masked, "****-***456");
        assert_eq!(sensitive_key("customer_DOB"), Some("dob"));
    }

    #[test]
    fn enable_disable_and_presets() {
        let names = |o: &SensitiveOptions, t: &str| {
            Scanner::new(o)
                .unwrap()
                .find(t, "")
                .into_iter()
                .map(|x| x.0)
                .collect::<Vec<_>>()
        };
        let hc = SensitiveOptions {
            enable: vec!["healthcare".into()],
            ..Default::default()
        };
        assert_eq!(names(&hc, "MRN0042"), vec!["mrn"]);
        assert_eq!(
            names(&hc, "SSN 123-45-6789"),
            vec!["ssn"],
            "defaults stay on"
        );
        let no_phone = SensitiveOptions {
            disable: vec!["phone".into(), "phone_intl".into()],
            ..Default::default()
        };
        assert!(names(&no_phone, "call (555) 010-0199").is_empty());
        assert_eq!(names(&no_phone, "a@example.test"), vec!["email"]);
        let only_mrn = SensitiveOptions {
            use_defaults: false,
            enable: vec!["mrn".into()],
            ..Default::default()
        };
        assert_eq!(
            Scanner::new(&only_mrn).unwrap().pattern_names(),
            vec!["mrn".to_string()]
        );
        let bad = SensitiveOptions {
            enable: vec!["nope".into()],
            ..Default::default()
        };
        assert!(Scanner::new(&bad).is_err());
        let bad = SensitiveOptions {
            disable: vec!["nope".into()],
            ..Default::default()
        };
        assert!(Scanner::new(&bad).is_err());
        let json: SensitiveOptions =
            serde_json::from_str(r#"{"enable":["healthcare"],"disable":["iban"]}"#).unwrap();
        assert!(json.use_defaults && json.include_visible);
        assert!(
            !Scanner::new(&json)
                .unwrap()
                .pattern_names()
                .contains(&"iban".to_string())
        );
    }

    #[test]
    fn no_false_positives_on_ordinary_text() {
        let sc = Scanner::default_ref();
        let clean = "Order 12 shipped on 2026-03-12. Version 4.8.4465.0, build 20260312, \
            ticket #48213, port 8080, call us at extension 4421, total $1,234.56, \
            ISBN 978-3-16-148410-0, item SKU-55512345, temperature 72F, page 3 of 10, \
            uuid 0f8fad5b-d9cb-469f-a165-70867728950e, time 10:30:45, zip 75001";
        let found = sc.find(clean, "");
        assert!(found.is_empty(), "false positives: {found:?}");
    }
}
