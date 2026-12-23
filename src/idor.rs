//! Record-ID swapping (IDOR, insecure direct object reference). **This acts on the app**: it
//! sends GET requests the test did not send, so it is off unless the caller passes
//! `allow_active: true` (pneumatic-mcp needs `--allow-active-checks`). Test environments and test
//! accounts only.
//!
//! [`crate::access`] replays the same URLs as other users. This one keeps the user and changes
//! the record: every ID it finds in the pages and GET API calls the test opened (a path segment
//! such as `/records/42`, or a query value such as `?id=REC-0042`) is replaced, and the server
//! must refuse the new URL.
//!
//! - `swaps` you list (`{"from": "REC-0042", "to": "REC-0099"}`, where `REC-0099` belongs to a
//!   patient or account the test user must not see) are a HIGH finding when they open.
//! - The IDs either side (`REC-0041`, `REC-0043`) are tried too. A user who may see many
//!   records will often be allowed those, so they are listed for review unless you set
//!   `neighbors_forbidden`, which makes them HIGH as well.
//!
//! A swap counts as refused on 401/403/404, a redirect, landing on another page, the
//! `denied_selector`, or a page that says "not found" or "access denied" without the new ID.
//! It counts as opened when the answer shows the new ID, or looks like the original (same
//! screen, other data). GUIDs can't be guessed, so only `swaps` apply to them. Request bodies
//! (POST) are never changed. Reports name URLs and IDs masked, never the content.

use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::access::{self, AccessSpec, Kind, Probe, Target};
use crate::driver::Driver;
use crate::security::{Finding, SecurityReport, Severity, mask_finding};
use crate::sensitive::Scanner;
use crate::tab::Tab;

pub const NOTE: &str = "Active check on a test environment: the IDs in GET pages and API calls \
the test already made were replaced with other IDs and the URLs opened again as the same user. \
Request bodies are never changed. Supports a pen test, does not replace one.";

/// A swap you know must be refused: `to` belongs to someone the test user may not see.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Swap {
    pub from: String,
    pub to: String,
}

fn yes() -> bool {
    true
}
fn d_max() -> usize {
    20
}
fn d_probes() -> usize {
    60
}
fn d_diff() -> f64 {
    0.3
}
fn d_settle() -> u64 {
    1000
}

/// What to try. Loads from JSON; every field has a default.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IdorSpec {
    #[serde(default)]
    pub swaps: Vec<Swap>,
    /// Also try the IDs either side of each one found. Default true.
    #[serde(default = "yes")]
    pub neighbors: bool,
    /// The user may not see neighboring records either (a patient portal, one account per
    /// user): a neighbor that opens is HIGH instead of listed for review.
    #[serde(default)]
    pub neighbors_forbidden: bool,
    /// URLs never sent: by default anything that looks like logout, delete, reset...
    #[serde(default = "access::default_skip")]
    pub skip: Vec<String>,
    /// Pages and API URLs to try besides the ones the test opened.
    #[serde(default)]
    pub pages: Vec<String>,
    #[serde(default)]
    pub apis: Vec<String>,
    /// Selector visible only on the "access denied" or sign-in page.
    #[serde(default)]
    pub denied_selector: Option<String>,
    /// At most this many original URLs. Default 20.
    #[serde(default = "d_max")]
    pub max_urls: usize,
    /// At most this many swapped requests in all. Default 60.
    #[serde(default = "d_probes")]
    pub max_probes: usize,
    /// A 200 answer less alike than this (0 to 1) to the original counts as another page
    /// (refused). Default 0.3.
    #[serde(default = "d_diff")]
    pub different_below: f64,
    /// Time to let a page render after it loads, in milliseconds. Default 1000.
    #[serde(default = "d_settle")]
    pub settle_ms: u64,
}

impl Default for IdorSpec {
    fn default() -> Self {
        serde_json::from_str("{}").expect("defaults")
    }
}

impl IdorSpec {
    pub fn from_file(path: &std::path::Path) -> Result<Self> {
        let s =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        serde_json::from_str(&s).with_context(|| format!("parsing {}", path.display()))
    }
}

#[derive(Debug, Clone)]
pub struct IdorCheck {
    pub allow_active: bool,
    pub spec: IdorSpec,
}

// ------------------------------------------------------------------------------------------
// finding IDs in URLs

/// Where an ID sits in a URL.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "in", content = "at", rename_all = "lowercase")]
pub enum Place {
    /// path segment, counted from 0 after the leading `/`
    Path(usize),
    /// query parameter name
    Query(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Slot {
    pub place: Place,
    pub value: String,
    pub guid: bool,
}

fn prefixed() -> &'static Regex {
    static R: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    R.get_or_init(|| Regex::new(r"^([A-Za-z]{1,8}[-_]?)(\d{2,12})$").expect("regex"))
}
fn numeric() -> &'static Regex {
    static R: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    R.get_or_init(|| Regex::new(r"^\d{1,15}$").expect("regex"))
}
fn guid() -> &'static Regex {
    static R: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    R.get_or_init(|| {
        Regex::new(r"^(?i)[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$")
            .expect("regex")
    })
}
/// Query names whose numeric values are IDs (not paging or sizes).
fn id_name() -> &'static Regex {
    static R: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    R.get_or_init(|| {
        Regex::new(
            r"(?i)(id|ids|key|no|num|number|mrn|nhs|record|patient|account|user|member|order|invoice|doc|document|file|case|visit|encounter|claim)$",
        )
        .expect("regex")
    })
}
/// Query names that are never IDs.
fn not_id_name(n: &str) -> bool {
    matches!(
        n.to_ascii_lowercase().as_str(),
        "page"
            | "pagesize"
            | "page_size"
            | "size"
            | "limit"
            | "offset"
            | "skip"
            | "take"
            | "top"
            | "count"
            | "v"
            | "ver"
            | "version"
            | "t"
            | "ts"
            | "_"
            | "year"
            | "month"
            | "day"
    )
}

/// The IDs in a URL: numeric or prefixed (`REC-0042`) path segments, GUID path segments, and
/// query values that are prefixed or GUIDs, or numeric under an ID-like name (`id`, `recordId`,
/// `mrn`...).
pub fn slots(url: &str) -> Vec<Slot> {
    let Ok(u) = url::Url::parse(url) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (i, seg) in u.path().trim_start_matches('/').split('/').enumerate() {
        let seg = percent_decode(seg);
        if guid().is_match(&seg) {
            out.push(Slot {
                place: Place::Path(i),
                value: seg,
                guid: true,
            });
        } else if numeric().is_match(&seg) || prefixed().is_match(&seg) {
            out.push(Slot {
                place: Place::Path(i),
                value: seg,
                guid: false,
            });
        }
    }
    for (k, v) in u.query_pairs() {
        if not_id_name(&k) {
            continue;
        }
        let g = guid().is_match(&v);
        if g || prefixed().is_match(&v) || (numeric().is_match(&v) && id_name().is_match(&k)) {
            out.push(Slot {
                place: Place::Query(k.to_string()),
                value: v.to_string(),
                guid: g,
            });
        }
    }
    out
}

fn percent_decode(s: &str) -> String {
    url::form_urlencoded::parse(format!("x={s}").as_bytes())
        .next()
        .map(|(_, v)| v.to_string())
        .unwrap_or_else(|| s.to_string())
}

/// `url` with the ID in `slot` replaced by `to`.
pub fn replace(url: &str, slot: &Slot, to: &str) -> Option<String> {
    let mut u = url::Url::parse(url).ok()?;
    match &slot.place {
        Place::Path(i) => {
            let mut segs: Vec<String> = u
                .path()
                .trim_start_matches('/')
                .split('/')
                .map(String::from)
                .collect();
            let s = segs.get_mut(*i)?;
            *s = url::form_urlencoded::byte_serialize(to.as_bytes()).collect();
            u.set_path(&format!("/{}", segs.join("/")));
        }
        Place::Query(name) => {
            let pairs: Vec<(String, String)> = u
                .query_pairs()
                .map(|(k, v)| {
                    if k == name.as_str() {
                        (k.to_string(), to.to_string())
                    } else {
                        (k.to_string(), v.to_string())
                    }
                })
                .collect();
            u.query_pairs_mut().clear().extend_pairs(pairs);
        }
    }
    Some(u.to_string())
}

/// The IDs either side of `id`, keeping its prefix and zero padding: `REC-0042` gives
/// `REC-0041` and `REC-0043`; `1` gives only `2`.
pub fn neighbors(id: &str) -> Vec<String> {
    let (prefix, digits) = if let Some(c) = prefixed().captures(id) {
        (c[1].to_string(), c[2].to_string())
    } else if numeric().is_match(id) {
        (String::new(), id.to_string())
    } else {
        return Vec::new();
    };
    let Ok(n) = digits.parse::<u64>() else {
        return Vec::new();
    };
    let width = if digits.starts_with('0') {
        digits.len()
    } else {
        0
    };
    let fmt = |m: u64| format!("{prefix}{m:0width$}");
    let mut v = Vec::new();
    if n > 0 {
        v.push(fmt(n - 1));
    }
    v.push(fmt(n + 1));
    v
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    /// from `swaps`: must be refused
    Listed,
    /// an ID either side of the original
    Neighbor,
}

/// One swapped request to send.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Variant {
    /// index into the original targets
    pub target: usize,
    pub url: String,
    pub place: Place,
    pub from: String,
    pub to: String,
    pub source: Source,
}

/// The swapped requests for these targets, listed swaps first, at most `spec.max_probes`.
/// Also returns notes (GUIDs without a listed swap, what was cut).
pub fn variants(targets: &[Target], spec: &IdorSpec) -> (Vec<Variant>, Vec<String>) {
    let mut listed = Vec::new();
    let mut near = Vec::new();
    let mut guids = 0;
    let mut no_ids = 0;
    for (i, t) in targets.iter().enumerate() {
        let ss = slots(&t.url);
        if ss.is_empty() {
            no_ids += 1;
        }
        for s in ss {
            let mut any = false;
            for sw in spec
                .swaps
                .iter()
                .filter(|w| w.from.eq_ignore_ascii_case(&s.value))
            {
                if let Some(url) = replace(&t.url, &s, &sw.to) {
                    any = true;
                    listed.push(Variant {
                        target: i,
                        url,
                        place: s.place.clone(),
                        from: s.value.clone(),
                        to: sw.to.clone(),
                        source: Source::Listed,
                    });
                }
            }
            if s.guid {
                if !any {
                    guids += 1;
                }
                continue;
            }
            if spec.neighbors {
                for n in neighbors(&s.value) {
                    if let Some(url) = replace(&t.url, &s, &n) {
                        near.push(Variant {
                            target: i,
                            url,
                            place: s.place.clone(),
                            from: s.value.clone(),
                            to: n,
                            source: Source::Neighbor,
                        });
                    }
                }
            }
        }
    }
    let mut out = listed;
    out.extend(near);
    let mut notes = Vec::new();
    if out.len() > spec.max_probes {
        notes.push(format!(
            "{} swapped request(s) left out: over max_probes",
            out.len() - spec.max_probes
        ));
        out.truncate(spec.max_probes);
    }
    if guids > 0 {
        notes.push(format!(
            "{guids} GUID(s) left alone: they can't be guessed; list a GUID of another user's record in `swaps` to try it"
        ));
    }
    if no_ids > 0 {
        notes.push(format!("{no_ids} URL(s) had no ID to swap"));
    }
    (out, notes)
}

// ------------------------------------------------------------------------------------------
// judging

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum SwapOutcome {
    Refused {
        reason: String,
    },
    /// the record opened: it shows the new ID, or looks like the original screen
    Opened {
        shows_id: bool,
        alike: f64,
    },
    /// the answer still shows the original record: the ID was ignored
    Ignored,
    ServerError {
        status: i64,
    },
    Inconclusive {
        reason: String,
    },
}

impl SwapOutcome {
    pub fn label(&self) -> String {
        match self {
            SwapOutcome::Refused { reason } => format!("refused ({reason})"),
            SwapOutcome::Opened { shows_id: true, .. } => "OPENED (shows the new ID)".into(),
            SwapOutcome::Opened { alike, .. } => {
                format!("OPENED ({:.0}% like the original)", alike * 100.0)
            }
            SwapOutcome::Ignored => "ID ignored (original record shown)".into(),
            SwapOutcome::ServerError { status } => format!("server error {status}"),
            SwapOutcome::Inconclusive { reason } => format!("inconclusive ({reason})"),
        }
    }
}

fn says_refused() -> &'static Regex {
    static R: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    R.get_or_init(|| {
        Regex::new(
            r"(?i)not found|no (such )?record|does not exist|doesn't exist|access denied|not authori[sz]ed|unauthori[sz]ed|forbidden|no permission|not permitted|not allowed",
        )
        .expect("regex")
    })
}

fn has(text: &str, id: &str) -> bool {
    !id.is_empty() && text.to_lowercase().contains(&id.to_lowercase())
}

/// Judge the answer to a swapped URL against the original's.
pub fn judge(kind: Kind, v: &Variant, original: &Probe, p: &Probe, spec: &IdorSpec) -> SwapOutcome {
    if let Some(e) = &p.error {
        return SwapOutcome::Inconclusive { reason: e.clone() };
    }
    if p.redirected {
        return SwapOutcome::Refused {
            reason: "redirect".into(),
        };
    }
    if p.status >= 500 {
        return SwapOutcome::ServerError { status: p.status };
    }
    if (400..500).contains(&p.status) {
        return SwapOutcome::Refused {
            reason: p.status.to_string(),
        };
    }
    if p.status != 0 && !(200..300).contains(&p.status) {
        return SwapOutcome::Inconclusive {
            reason: format!("status {}", p.status),
        };
    }
    if kind == Kind::Page
        && !p.final_url.is_empty()
        && access::path_of(&p.final_url) != access::path_of(&v.url)
    {
        return SwapOutcome::Refused {
            reason: format!("sent to {}", access::path_of(&p.final_url)),
        };
    }
    if p.denied_marker {
        return SwapOutcome::Refused {
            reason: "denied marker shown".into(),
        };
    }
    let shows_new = has(&p.text, &v.to);
    if !shows_new && says_refused().is_match(&p.text) {
        return SwapOutcome::Refused {
            reason: "says not found or denied".into(),
        };
    }
    if !shows_new && has(&p.text, &v.from) && has(&original.text, &v.from) {
        return SwapOutcome::Ignored;
    }
    if p.text.trim().is_empty() {
        return SwapOutcome::Inconclusive {
            reason: "empty answer".into(),
        };
    }
    let a = access::alike(&original.text, &p.text);
    if shows_new {
        return SwapOutcome::Opened {
            shows_id: true,
            alike: a,
        };
    }
    if a < spec.different_below {
        return SwapOutcome::Refused {
            reason: format!("different content, {:.0}% alike", a * 100.0),
        };
    }
    SwapOutcome::Opened {
        shows_id: false,
        alike: a,
    }
}

// ------------------------------------------------------------------------------------------
// report

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Row {
    /// the swapped URL, masked
    pub url: String,
    pub kind: Kind,
    /// masked
    pub from: String,
    /// masked
    pub to: String,
    pub source: Source,
    pub outcome: SwapOutcome,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IdorReport {
    pub rows: Vec<Row>,
    pub notes: Vec<String>,
    pub report: SecurityReport,
}

impl IdorReport {
    pub fn to_markdown(&self) -> String {
        let mut out =
            String::from("| Swapped URL | Kind | ID | Tried | Result |\n|---|---|---|---|---|\n");
        for r in &self.rows {
            out.push_str(&format!(
                "| {} | {} | {} -> {} | {} | {} |\n",
                r.url.replace('|', "\\|"),
                match r.kind {
                    Kind::Page => "page",
                    Kind::Api => "api",
                },
                r.from,
                r.to,
                match r.source {
                    Source::Listed => "listed",
                    Source::Neighbor => "neighbor",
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

/// Turn the answers into rows and findings. `originals[i]` answers `targets[i]`, `probes[k]`
/// answers `variants[k]`.
pub fn analyze(
    targets: &[Target],
    originals: &[Probe],
    variants: &[Variant],
    probes: &[Probe],
    spec: &IdorSpec,
    notes: Vec<String>,
    page_url: &str,
) -> IdorReport {
    let sc = Scanner::default_ref();
    let mask = |s: &str| crate::trace::mask_url(sc, s);
    let mut notes = notes;
    let mut rows = Vec::new();
    let mut findings = Vec::new();
    let mut review = Vec::new();
    let mut skipped_targets = std::collections::BTreeSet::new();
    for (k, v) in variants.iter().enumerate() {
        let (Some(t), Some(o), Some(p)) = (
            targets.get(v.target),
            originals.get(v.target),
            probes.get(k),
        ) else {
            continue;
        };
        if let Some(problem) = access::baseline_problem(t.kind, &t.url, o) {
            if skipped_targets.insert(v.target) {
                notes.push(format!("{}: not tried, {problem}", mask(&t.url)));
            }
            continue;
        }
        let outcome = judge(t.kind, v, o, p, spec);
        let shown = mask(&v.url);
        let (from, to) = (sc.mask_text(&v.from), sc.mask_text(&v.to));
        let what = if t.kind == Kind::Page { "page" } else { "API" };
        let evidence = format!("{from} -> {to}: {}", outcome.label());
        match (&outcome, v.source) {
            (SwapOutcome::Opened { .. }, Source::Listed) => findings.push(Finding {
                id: "idor-swap".into(),
                severity: Severity::High,
                title: format!("Another user's record opens when its ID is put in the {what} URL"),
                detail: "The signed-in user opened a record listed as one it must not see, by changing the ID in the URL. The server must check that the record belongs to (or is shared with) the user on every request, not trust the ID (IDOR, OWASP A01 broken access control).".into(),
                evidence,
                url: shown.clone(),
            }),
            (SwapOutcome::Opened { .. }, Source::Neighbor) if spec.neighbors_forbidden => {
                findings.push(Finding {
                    id: "idor-neighbor".into(),
                    severity: Severity::High,
                    title: format!("A neighboring record opens when its ID is put in the {what} URL"),
                    detail: "Neighboring records are marked as forbidden for this user (neighbors_forbidden), yet one opened by changing the ID. The server must check ownership on every request (IDOR, OWASP A01).".into(),
                    evidence,
                    url: shown.clone(),
                })
            }
            (SwapOutcome::Opened { .. }, Source::Neighbor) => review.push(format!("{shown} ({from} -> {to})")),
            (SwapOutcome::ServerError { status }, _) => findings.push(Finding {
                id: "idor-server-error".into(),
                severity: Severity::Low,
                title: format!("Server error when the ID in a {what} URL is changed"),
                detail: "An unknown or foreign ID made the server fail instead of answering 403 or 404. Error pages can leak details (see error_leak_scan), and a crash hides whether access is checked.".into(),
                evidence: format!("{from} -> {to}: status {status}"),
                url: shown.clone(),
            }),
            _ => {}
        }
        rows.push(Row {
            url: shown,
            kind: t.kind,
            from,
            to,
            source: v.source,
            outcome,
        });
    }
    if !review.is_empty() {
        let n = review.len();
        let mut list = review
            .iter()
            .take(10)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        if n > 10 {
            list.push_str(&format!(" and {} more", n - 10));
        }
        findings.push(Finding {
            id: "idor-review".into(),
            severity: Severity::Info,
            title: format!("{n} neighboring record(s) opened when the ID was changed"),
            detail: "The user may be allowed these records (staff often are). If they belong to other patients or accounts the user must not see, list such IDs in `swaps`, or set neighbors_forbidden, and run again.".into(),
            evidence: list,
            url: mask(page_url),
        });
    }
    for f in &mut findings {
        mask_finding(f);
    }
    findings.sort_by_key(|f| std::cmp::Reverse(f.severity));
    IdorReport {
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

/// Swap the IDs in what `tab` has opened so far and open the new URLs as the same user, in a
/// fresh context. The tab must be signed in and on the app.
pub async fn check(driver: &Driver, tab: &Tab, o: &IdorCheck) -> Result<IdorReport> {
    access::gate(o.allow_active)?;
    let page_url = tab.url().await?;
    let base = access::origin_of(&page_url)?;
    let aspec = AccessSpec {
        skip: o.spec.skip.clone(),
        pages: o.spec.pages.clone(),
        apis: o.spec.apis.clone(),
        max_urls: o.spec.max_urls,
        denied_selector: o.spec.denied_selector.clone(),
        settle_ms: o.spec.settle_ms,
        ..Default::default()
    };
    let (all, mut notes) = access::targets(&tab.observations(), &page_url, &aspec)?;
    // only URLs with something to swap
    let targets: Vec<Target> = all
        .into_iter()
        .filter(|t| !slots(&t.url).is_empty())
        .collect();
    if targets.is_empty() {
        bail!(
            "nothing to check: none of the same-origin pages or GET API calls the tab opened has an ID in its URL \
             (open a record first, or list URLs in pages/apis). {}",
            notes.join("; ")
        );
    }
    let (variants, more) = variants(&targets, &o.spec);
    notes.extend(more);
    let me = tab.storage_state().await?;
    let (ctx, t) = access::fresh_tab(driver, Some(&me), &[]).await?;
    let r = async {
        let mut originals = Vec::with_capacity(targets.len());
        for tg in &targets {
            originals.push(probe(&t, tg.kind, &tg.url, &aspec, &base).await);
        }
        let mut probes = Vec::with_capacity(variants.len());
        for v in &variants {
            let kind = targets[v.target].kind;
            probes.push(probe(&t, kind, &v.url, &aspec, &base).await);
        }
        anyhow::Ok((originals, probes))
    }
    .await;
    let _ = t.close().await;
    let _ = driver.close_context(ctx).await;
    let (originals, probes) = r?;
    Ok(analyze(
        &targets, &originals, &variants, &probes, &o.spec, notes, &page_url,
    ))
}

async fn probe(t: &Tab, kind: Kind, url: &str, spec: &AccessSpec, base: &url::Url) -> Probe {
    match kind {
        Kind::Page => access::probe_page(t, url, spec).await,
        Kind::Api => {
            let p = access::probe_api(t, url, base).await;
            tokio::time::sleep(Duration::from_millis(20)).await;
            p
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(status: i64, url: &str, text: &str) -> Probe {
        Probe {
            status,
            final_url: url.into(),
            text: text.into(),
            ..Default::default()
        }
    }

    #[test]
    fn finds_ids_in_paths_and_queries() {
        let s = slots(
            "https://a.test/patients/REC-0042/visits/17?id=9&page=2&recordId=33&q=abc&ref=INV-1234",
        );
        let got: Vec<(Place, &str)> = s
            .iter()
            .map(|s| (s.place.clone(), s.value.as_str()))
            .collect();
        assert_eq!(
            got,
            vec![
                (Place::Path(1), "REC-0042"),
                (Place::Path(3), "17"),
                (Place::Query("id".into()), "9"),
                (Place::Query("recordId".into()), "33"),
                (Place::Query("ref".into()), "INV-1234"),
            ]
        );
        let g = slots("https://a.test/doc/3f2504e0-4f89-11d3-9a0c-0305e82c3301");
        assert!(g[0].guid);
        assert!(slots("https://a.test/api/v2/search?q=1&page=3").is_empty());
    }

    #[test]
    fn neighbors_keep_prefix_and_padding() {
        assert_eq!(neighbors("REC-0042"), vec!["REC-0041", "REC-0043"]);
        assert_eq!(neighbors("REC-0100"), vec!["REC-0099", "REC-0101"]);
        assert_eq!(neighbors("17"), vec!["16", "18"]);
        assert_eq!(neighbors("0"), vec!["1"]);
        assert_eq!(neighbors("007"), vec!["006", "008"]);
        assert!(neighbors("abc").is_empty());
    }

    #[test]
    fn replaces_one_slot() {
        let u = "https://a.test/records/42?id=REC-0042&x=1";
        let s = slots(u);
        assert_eq!(
            replace(u, &s[0], "43").unwrap(),
            "https://a.test/records/43?id=REC-0042&x=1"
        );
        assert_eq!(
            replace(u, &s[1], "REC-0099").unwrap(),
            "https://a.test/records/42?id=REC-0099&x=1"
        );
    }

    #[test]
    fn listed_swaps_come_first_and_guids_need_them() {
        let t = vec![
            Target {
                url: "https://a.test/api/record?id=REC-0042".into(),
                kind: Kind::Api,
            },
            Target {
                url: "https://a.test/doc/3f2504e0-4f89-11d3-9a0c-0305e82c3301".into(),
                kind: Kind::Page,
            },
            Target {
                url: "https://a.test/home".into(),
                kind: Kind::Page,
            },
        ];
        let spec = IdorSpec {
            swaps: vec![Swap {
                from: "rec-0042".into(),
                to: "REC-0099".into(),
            }],
            ..Default::default()
        };
        let (v, notes) = variants(&t, &spec);
        assert_eq!(v[0].to, "REC-0099");
        assert_eq!(v[0].source, Source::Listed);
        assert_eq!(v.len(), 3);
        assert!(notes.iter().any(|n| n.contains("GUID")));
        assert!(notes.iter().any(|n| n.contains("no ID")));
    }

    #[test]
    fn judging_swaps() {
        let s = IdorSpec::default();
        let v = Variant {
            target: 0,
            url: "https://a.test/records/REC-0043".into(),
            place: Place::Path(1),
            from: "REC-0042".into(),
            to: "REC-0043".into(),
            source: Source::Neighbor,
        };
        let o = page(
            200,
            "https://a.test/records/REC-0042",
            "Record REC-0042 Example, Alice born 1984 Visits Notes",
        );
        let j = |p: Probe| judge(Kind::Page, &v, &o, &p, &s);
        assert!(matches!(
            j(page(
                200,
                &v.url,
                "Record REC-0043 Sample, Bruno born 1979 Visits Notes"
            )),
            SwapOutcome::Opened { shows_id: true, .. }
        ));
        assert_eq!(
            j(page(403, &v.url, "")),
            SwapOutcome::Refused {
                reason: "403".into()
            }
        );
        assert!(matches!(
            j(page(200, &v.url, "Record not found")),
            SwapOutcome::Refused { .. }
        ));
        assert_eq!(j(page(200, &v.url, &o.text)), SwapOutcome::Ignored);
        assert!(matches!(
            j(page(200, "https://a.test/login", "Sign in")),
            SwapOutcome::Refused { .. }
        ));
        assert_eq!(
            j(page(500, &v.url, "boom")),
            SwapOutcome::ServerError { status: 500 }
        );
        assert!(matches!(
            j(page(200, &v.url, "Record Visits Notes born")),
            SwapOutcome::Opened {
                shows_id: false,
                ..
            }
        ));
    }

    #[test]
    fn findings_by_source() {
        let t = vec![Target {
            url: "https://a.test/api/record?id=REC-0042".into(),
            kind: Kind::Api,
        }];
        let spec = IdorSpec {
            swaps: vec![Swap {
                from: "REC-0042".into(),
                to: "REC-0044".into(),
            }],
            ..Default::default()
        };
        let (v, notes) = variants(&t, &spec);
        assert_eq!(v.len(), 3);
        let body = |id: &str| format!(r#"{{"id":"{id}","ssn":"123-45-6789","name":"Someone"}}"#);
        let o = vec![page(200, &t[0].url, &body("REC-0042"))];
        let probes = vec![
            page(200, &v[0].url, &body("REC-0044")),
            page(500, &v[1].url, "error"),
            page(200, &v[2].url, &body("REC-0043")),
        ];
        let r = analyze(&t, &o, &v, &probes, &spec, notes, "https://a.test/records");
        let ids: Vec<_> = r.report.findings.iter().map(|f| f.id.as_str()).collect();
        assert_eq!(ids, vec!["idor-swap", "idor-server-error", "idor-review"]);
        let md = r.to_markdown();
        assert!(md.contains("OPENED") && !md.contains("123-45-6789"));
        let strict = IdorSpec {
            neighbors_forbidden: true,
            ..spec
        };
        let r = analyze(
            &t,
            &o,
            &v,
            &probes,
            &strict,
            vec![],
            "https://a.test/records",
        );
        assert!(r.report.findings.iter().any(|f| f.id == "idor-neighbor"));
    }

    #[test]
    fn spec_from_json() {
        let s: IdorSpec =
            serde_json::from_str(r#"{"swaps":[{"from":"1","to":"2"}],"neighbors":false}"#).unwrap();
        assert!(!s.neighbors && s.max_probes == 60 && !s.skip.is_empty());
    }
}
