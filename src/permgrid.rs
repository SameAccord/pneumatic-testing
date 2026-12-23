//! Permissions grid: for every role, which screens, reports, API calls and buttons it can and
//! cannot reach, checked against the app itself and written as a grid an auditor can read
//! (Markdown, CSV, HTML, JSON). **This acts on the app** like [`crate::access`]: it opens the
//! listed pages as each test account. It is off unless the caller passes `allow_active: true`
//! (pneumatic-mcp needs `--allow-active-checks`). Test environments and test accounts only.
//!
//! ```json
//! {
//!   "title": "Downtime viewer, release 4.2",
//!   "denied_selector": "text=Access denied",
//!   "items": [
//!     { "name": "Patient search", "url": "/patients", "allow": ["*"] },
//!     { "name": "Census report", "kind": "report", "url": "/reports/census", "allow": ["admin", "nurse"] },
//!     { "name": "Census CSV", "kind": "api", "url": "/api/reports/census.csv", "allow": ["admin", "nurse"] },
//!     { "name": "Print chart", "kind": "button", "url": "/patients/REC-0042",
//!       "selector": "role=button[name=\"Print\"]", "allow": ["admin", "nurse"] },
//!     { "name": "User admin", "url": "/admin", "allow": ["admin"] }
//!   ]
//! }
//! ```
//!
//! Roles are saved login states ([`crate::access::Identity`]); with `anonymous` (default true)
//! the grid also has a column for no session at all. `allow` lists the roles that may reach an
//! item: role names, `*` for every signed-in role, `anonymous` for no session. An item without
//! `allow` is shown in the grid but not judged.
//!
//! How each cell is decided:
//!
//! - `screen` and `report` items are opened as a page; `api` items (and any item with
//!   `"fetch": true`, for downloads) are fetched from a page of the app, as
//!   [`crate::access`] does. A 401/403/404, a redirect, landing on another page or the
//!   `denied_selector` showing means **denied**. A page that opens cleanly is compared with the
//!   same item opened by a role that may reach it (the `reference` role first, by default the
//!   first role): about the same content is **allowed**, very different content is **denied**
//!   (an "access denied" page kept on the same URL), in between is **partly**.
//! - `button` items open their page and look for the selector, never clicking it: visible and
//!   enabled is **shown**, visible but disabled is **disabled**, missing or invisible is
//!   **hidden**. A hidden button is not access control on its own: the server must also refuse
//!   the action, which [`crate::access`] and [`crate::csrf`] check.
//!
//! What it sends: only page loads and `GET` fetches, only to the app's origin, never URLs that
//! look like logout or delete actions ([`GridSpec::skip`]). Reports show URLs (masked),
//! statuses and how alike pages were, never their content.

use std::collections::HashMap;
use std::fmt::Write as _;

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};

use crate::access::{self, ANONYMOUS, AccessSpec, Expect, Identity, Kind, Outcome, Probe};
use crate::driver::Driver;
use crate::security::{Finding, SecurityReport, Severity};
use crate::sensitive::Scanner;

pub const NOTE: &str = "Active check on a test environment: each listed screen, report and API \
call was opened as each test account and with no session, and each listed button looked for on \
its page. Hidden buttons show what the interface offers, not what the server allows. Supports an \
access review, does not replace one.";

fn yes() -> bool {
    true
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ItemKind {
    /// a page of the app
    #[default]
    Screen,
    /// a report page (or, with `fetch`, a report download)
    Report,
    /// a `GET` API call
    Api,
    /// a control on a page, found by `selector`
    Button,
}

impl ItemKind {
    pub fn label(self) -> &'static str {
        match self {
            ItemKind::Screen => "screen",
            ItemKind::Report => "report",
            ItemKind::Api => "api",
            ItemKind::Button => "button",
        }
    }
}

/// One row of the grid.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GridItem {
    pub name: String,
    #[serde(default)]
    pub kind: ItemKind,
    /// absolute, or relative to the app's origin
    pub url: String,
    /// for buttons: the control (`role=button[name="Print"]`, `#print`, `text=Export`)
    #[serde(default)]
    pub selector: Option<String>,
    /// fetch instead of opening as a page (default: true for `api`, false otherwise)
    #[serde(default)]
    pub fetch: Option<bool>,
    /// roles that may reach it (`*` = every signed-in role, `anonymous` = no session);
    /// omitted: shown, not judged
    #[serde(default)]
    pub allow: Option<Vec<String>>,
}

impl GridItem {
    fn access_kind(&self) -> Kind {
        if self.fetch.unwrap_or(self.kind == ItemKind::Api) {
            Kind::Api
        } else {
            Kind::Page
        }
    }
}

/// What to check. Loads from JSON; everything but `items` has a default.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GridSpec {
    /// Shown at the top of the grid (application and release, for example)
    #[serde(default)]
    pub title: Option<String>,
    pub items: Vec<GridItem>,
    /// Add a column for no session at all. Default true.
    #[serde(default = "yes")]
    pub anonymous: bool,
    /// The role whose pages the others are compared with, when it may reach them. Default: the
    /// first role.
    #[serde(default)]
    pub reference: Option<String>,
    /// A selector visible only on the sign-in or "access denied" page
    #[serde(default)]
    pub denied_selector: Option<String>,
    /// URLs never opened: by default anything that looks like logout, delete, remove, reset,
    /// approve or cancel. Replacing the list drops the defaults.
    #[serde(default = "access::default_skip")]
    pub skip: Vec<String>,
    /// Content at least this alike (0 to 1) counts as the same. Default 0.8.
    #[serde(default = "d_same")]
    pub same_above: f64,
    /// Content less alike than this counts as a different (denied) page. Default 0.3.
    #[serde(default = "d_diff")]
    pub different_below: f64,
    /// Time to let a page render after it loads, in milliseconds. Default 1000.
    #[serde(default = "d_settle")]
    pub settle_ms: u64,
}

impl GridSpec {
    pub fn from_json(s: &str) -> Result<Self> {
        let spec: Self = serde_json::from_str(s).context("parsing the permissions grid spec")?;
        spec.validate()?;
        Ok(spec)
    }

    pub fn load(path: &std::path::Path) -> Result<Self> {
        let s =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        Self::from_json(&s).with_context(|| format!("in {}", path.display()))
    }

    pub fn validate(&self) -> Result<()> {
        if self.items.is_empty() {
            bail!("the grid has no items");
        }
        for i in &self.items {
            if i.kind == ItemKind::Button && i.selector.as_deref().is_none_or(str::is_empty) {
                bail!("button `{}` needs a selector", i.name);
            }
            if i.kind == ItemKind::Button && i.fetch == Some(true) {
                bail!(
                    "button `{}` cannot be fetched: it is looked for on its page",
                    i.name
                );
            }
        }
        access::patterns(&self.skip)?;
        Ok(())
    }

    fn access_spec(&self) -> AccessSpec {
        AccessSpec {
            denied_selector: self.denied_selector.clone(),
            same_above: self.same_above,
            different_below: self.different_below,
            settle_ms: self.settle_ms,
            ..Default::default()
        }
    }
}

/// What to run.
#[derive(Debug, Clone)]
pub struct GridCheck {
    pub allow_active: bool,
    pub spec: GridSpec,
    /// the roles, in column order
    pub roles: Vec<Identity>,
}

// ------------------------------------------------------------------------------------------
// observations and cells

/// What one role got for one item, before judging. `Probe::text` is compared, never reported.
#[derive(Debug, Clone)]
pub enum Obs {
    Page(Probe),
    Api(Probe),
    Button {
        page: Probe,
        /// matches of the selector
        count: usize,
        visible: bool,
        enabled: bool,
        error: Option<String>,
    },
    /// not opened (left out with a note)
    Skipped,
}

impl Obs {
    fn probe(&self) -> Option<&Probe> {
        match self {
            Obs::Page(p) | Obs::Api(p) | Obs::Button { page: p, .. } => Some(p),
            Obs::Skipped => None,
        }
    }
}

/// What a role could do with an item.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Reach {
    Allowed { alike: f64 },
    Partial { alike: f64 },
    Denied { reason: String },
    Shown,
    Disabled,
    Hidden { reason: String },
    ServerError { status: i64 },
    Inconclusive { reason: String },
}

impl Reach {
    /// Some(true) reached, Some(false) refused, None neither.
    pub fn reached(&self) -> Option<bool> {
        match self {
            Reach::Allowed { .. } | Reach::Shown => Some(true),
            Reach::Denied { .. } | Reach::Disabled | Reach::Hidden { .. } => Some(false),
            _ => None,
        }
    }

    pub fn label(&self) -> String {
        match self {
            Reach::Allowed { .. } => "allowed".into(),
            Reach::Partial { alike } => format!("partly ({:.0}% alike)", alike * 100.0),
            Reach::Denied { reason } => format!("denied ({reason})"),
            Reach::Shown => "shown".into(),
            Reach::Disabled => "disabled".into(),
            Reach::Hidden { reason } => format!("hidden ({reason})"),
            Reach::ServerError { status } => format!("server error {status}"),
            Reach::Inconclusive { reason } => format!("unclear ({reason})"),
        }
    }

    /// One word, for the CSV `result` column.
    pub fn word(&self) -> &'static str {
        match self {
            Reach::Allowed { .. } => "allowed",
            Reach::Partial { .. } => "partly",
            Reach::Denied { .. } => "denied",
            Reach::Shown => "shown",
            Reach::Disabled => "disabled",
            Reach::Hidden { .. } => "hidden",
            Reach::ServerError { .. } => "server_error",
            Reach::Inconclusive { .. } => "unclear",
        }
    }

    fn from_outcome(o: Outcome) -> Self {
        match o {
            Outcome::Allowed { alike } => Reach::Allowed { alike },
            Outcome::Partial { alike } => Reach::Partial { alike },
            Outcome::Denied { reason } => Reach::Denied { reason },
            Outcome::ServerError { status } => Reach::ServerError { status },
            Outcome::Inconclusive { reason } => Reach::Inconclusive { reason },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// as the rules say
    Ok,
    /// against the rules
    Mismatch,
    /// no `allow` for this item
    NoRule,
    /// could not tell (server error, partial content for a denied role, a failed load)
    Unclear,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GridCell {
    pub role: String,
    pub expect: Expect,
    pub reach: Reach,
    pub verdict: Verdict,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GridRow {
    pub name: String,
    pub kind: ItemKind,
    /// masked
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selector: Option<String>,
    pub cells: Vec<GridCell>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PermissionGrid {
    pub title: String,
    /// UTC, `yyyy-mm-ddThh:mm:ssZ`
    pub generated: String,
    /// the app's origin, masked
    pub app: String,
    pub roles: Vec<String>,
    pub rows: Vec<GridRow>,
    pub notes: Vec<String>,
    pub report: SecurityReport,
}

/// What `role` should get: `None` (no rule) is Unknown.
pub fn expectation(allow: Option<&[String]>, role: &str) -> Expect {
    let Some(allow) = allow else {
        return Expect::Unknown;
    };
    let ok = allow
        .iter()
        .any(|a| a.eq_ignore_ascii_case(role) || (a == "*" && role != ANONYMOUS));
    if ok { Expect::Allow } else { Expect::Deny }
}

fn verdict(expect: Expect, reach: &Reach) -> Verdict {
    if expect == Expect::Unknown {
        return Verdict::NoRule;
    }
    match (reach.reached(), reach, expect) {
        (Some(true), _, Expect::Allow) | (Some(false), _, Expect::Deny) => Verdict::Ok,
        (Some(_), _, _) => Verdict::Mismatch,
        // a role that may see it sees a different version of it: usual (fewer columns)
        (None, Reach::Partial { .. }, Expect::Allow) => Verdict::Ok,
        (None, Reach::Partial { .. }, _) => Verdict::Mismatch,
        _ => Verdict::Unclear,
    }
}

/// How a page or API answer looks on its own: `Allowed` means nothing refused it (no error
/// status, redirect, other page or denied marker).
fn on_its_own(kind: Kind, url: &str, p: &Probe, spec: &AccessSpec) -> Outcome {
    access::judge(kind, url, p, p, spec)
}

/// Judge every cell. `obs[r][i]` is what role `roles[r]` got for `items[i]`; `urls[i]` is the
/// item's absolute URL. Plain Rust: the part the browser side and the tests share.
pub fn analyze(
    spec: &GridSpec,
    items: &[GridItem],
    urls: &[String],
    roles: &[String],
    obs: &[Vec<Obs>],
    notes: Vec<String>,
    app: &str,
) -> PermissionGrid {
    let aspec = spec.access_spec();
    let mask = |s: &str| crate::trace::mask_url(Scanner::default_ref(), s);
    let mut notes = notes;
    let mut rows = Vec::new();
    let reference = spec
        .reference
        .clone()
        .or_else(|| roles.iter().find(|r| *r != ANONYMOUS).cloned());

    for (i, item) in items.iter().enumerate() {
        let url = &urls[i];
        let allow = item.allow.as_deref();
        let kind = item.access_kind();
        let get = |r: usize| obs.get(r).and_then(|o| o.get(i));
        if get(0).is_some_and(|o| matches!(o, Obs::Skipped)) {
            continue;
        }

        // the page every other role is compared with: the reference role if it may reach the
        // item, then any role that may, then any role at all; it must open cleanly
        let mut order: Vec<usize> = (0..roles.len())
            .filter(|r| roles[*r] != ANONYMOUS)
            .collect();
        order.sort_by_key(|r| {
            (
                expectation(allow, &roles[*r]) == Expect::Deny,
                Some(&roles[*r]) != reference.as_ref(),
            )
        });
        let baseline = if item.kind == ItemKind::Button {
            None
        } else {
            order.into_iter().find(|r| {
                get(*r).and_then(Obs::probe).is_some_and(|p| {
                    matches!(on_its_own(kind, url, p, &aspec), Outcome::Allowed { .. })
                })
            })
        };
        if let Some(b) = baseline
            && expectation(allow, &roles[b]) == Expect::Deny
        {
            notes.push(format!(
                "{}: compared with `{}`, which the rules do not allow (no allowed role opened it); check this row by hand",
                item.name, roles[b]
            ));
        }

        let mut cells = Vec::new();
        for (r, role) in roles.iter().enumerate() {
            let reach = match get(r) {
                None | Some(Obs::Skipped) => Reach::Inconclusive {
                    reason: "not checked".into(),
                },
                Some(Obs::Button {
                    page,
                    count,
                    visible,
                    enabled,
                    error,
                }) => match on_its_own(Kind::Page, url, page, &aspec) {
                    Outcome::Allowed { .. } => match error {
                        Some(e) => Reach::Inconclusive { reason: e.clone() },
                        None if *count == 0 => Reach::Hidden {
                            reason: "not on the page".into(),
                        },
                        None if !visible => Reach::Hidden {
                            reason: "not visible".into(),
                        },
                        None if !enabled => Reach::Disabled,
                        None => Reach::Shown,
                    },
                    Outcome::Denied { reason } => Reach::Hidden {
                        reason: format!("page denied: {reason}"),
                    },
                    other => Reach::from_outcome(other),
                },
                Some(Obs::Page(p) | Obs::Api(p)) => match on_its_own(kind, url, p, &aspec) {
                    Outcome::Allowed { .. } => match baseline {
                        Some(b) if b == r => Reach::Allowed { alike: 1.0 },
                        Some(b) => match get(b).and_then(Obs::probe) {
                            Some(bp) => {
                                Reach::from_outcome(access::judge(kind, url, bp, p, &aspec))
                            }
                            None => Reach::Inconclusive {
                                reason: "no page to compare with".into(),
                            },
                        },
                        None => Reach::Inconclusive {
                            reason: "opens, but no role opened it to compare with".into(),
                        },
                    },
                    other => Reach::from_outcome(other),
                },
            };
            let expect = expectation(allow, role);
            cells.push(GridCell {
                role: role.clone(),
                expect,
                verdict: verdict(expect, &reach),
                reach,
            });
        }
        rows.push(GridRow {
            name: item.name.clone(),
            kind: item.kind,
            url: mask(url),
            selector: item.selector.clone(),
            cells,
        });
    }

    let report = findings(&rows, app);
    PermissionGrid {
        title: spec
            .title
            .clone()
            .unwrap_or_else(|| "Permissions grid".into()),
        generated: now_utc(),
        app: mask(app),
        roles: roles.to_vec(),
        rows,
        notes,
        report,
    }
}

fn now_utc() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    let t = crate::auditlog::sql_time(secs);
    format!("{}Z", &t[..19])
}

fn findings(rows: &[GridRow], app: &str) -> SecurityReport {
    let mut out = Vec::new();
    let mut refused: Vec<(String, Vec<String>)> = Vec::new();
    let mut no_rule = Vec::new();
    for row in rows {
        let what = match row.kind {
            ItemKind::Api => "API",
            k => k.label(),
        };
        for c in &row.cells {
            let anon = c.role == ANONYMOUS;
            let who = if anon {
                "With no session, anyone".to_string()
            } else {
                format!("`{}`", c.role)
            };
            let f = |id: &str, sev: Severity, title: String, detail: &str| Finding {
                id: id.into(),
                severity: sev,
                title,
                detail: detail.into(),
                evidence: format!("{}: {} as {}", row.name, c.reach.label(), c.role),
                url: row.url.clone(),
            };
            match (c.verdict, &c.reach) {
                (Verdict::Mismatch, Reach::Allowed { .. }) => out.push(f(
                    "permgrid-allowed",
                    Severity::High,
                    format!("{who} can open the {what} `{}`", row.name),
                    "The rules do not allow this role here, but it got the same content as a role that may. The server must check the role on every request, not only hide the link (broken access control, OWASP A01; HIPAA 164.312(a)(1)).",
                )),
                (Verdict::Mismatch, Reach::Partial { .. }) => out.push(f(
                    "permgrid-partial",
                    Severity::Medium,
                    format!("{who} gets part of the {what} `{}`", row.name),
                    "The answer was neither refused nor the same as an allowed role's. Check what it shows; give denied_selector so a styled 'access denied' page is recognised.",
                )),
                (Verdict::Mismatch, Reach::Shown) => out.push(f(
                    "permgrid-button-shown",
                    Severity::Medium,
                    format!("{who} is offered the button `{}`", row.name),
                    "The interface offers a control the rules reserve for other roles. Hide it, and make sure the server also refuses the action itself (access_control_check, csrf_check).",
                )),
                (Verdict::Mismatch, _) => match refused.iter_mut().find(|(w, _)| *w == c.role) {
                    Some((_, v)) => v.push(row.name.clone()),
                    None => refused.push((c.role.clone(), vec![row.name.clone()])),
                },
                (_, Reach::ServerError { .. }) => out.push(f(
                    "permgrid-server-error",
                    Severity::Low,
                    format!("Server error on `{}` as {}", row.name, c.role),
                    "The request failed with a server error instead of a clean 401/403 or the page. Errors on denied paths can leak details and hide access bugs.",
                )),
                _ => {}
            }
        }
        if row.cells.iter().any(|c| c.verdict == Verdict::NoRule) {
            no_rule.push(row.name.clone());
        }
    }
    for (who, names) in refused {
        out.push(Finding {
            id: "permgrid-refused".into(),
            severity: Severity::Info,
            title: format!(
                "`{who}` was refused {} item(s) the rules allow it",
                names.len()
            ),
            detail: "Either the rules are wrong or the role lacks a permission it should have."
                .into(),
            evidence: names.join(", "),
            url: app.into(),
        });
    }
    if !no_rule.is_empty() {
        out.push(Finding {
            id: "permgrid-no-rule".into(),
            severity: Severity::Info,
            title: format!("{} item(s) have no allow list", no_rule.len()),
            detail: "These rows show what each role got but are not judged. Add allow to make the expected access explicit.".into(),
            evidence: no_rule.join(", "),
            url: app.into(),
        });
    }
    out.sort_by_key(|f| std::cmp::Reverse(f.severity));
    SecurityReport {
        url: Scanner::default_ref().mask_text(app),
        findings: out,
        note: NOTE.into(),
    }
}

// ------------------------------------------------------------------------------------------
// output

impl PermissionGrid {
    pub fn count(&self, v: Verdict) -> usize {
        self.rows
            .iter()
            .flat_map(|r| &r.cells)
            .filter(|c| c.verdict == v)
            .count()
    }

    /// No cell is against the rules.
    pub fn passed(&self) -> bool {
        self.count(Verdict::Mismatch) == 0
    }

    pub fn summary(&self) -> String {
        format!(
            "{} item(s) x {} role(s): {} as expected, {} against the rules, {} unclear, {} without a rule",
            self.rows.len(),
            self.roles.len(),
            self.count(Verdict::Ok),
            self.count(Verdict::Mismatch),
            self.count(Verdict::Unclear),
            self.count(Verdict::NoRule)
        )
    }

    /// Fail with every mismatch when a cell is against the rules.
    pub fn assert_passed(&self) -> Result<()> {
        if self.passed() {
            return Ok(());
        }
        let lines: Vec<String> = self
            .rows
            .iter()
            .flat_map(|r| {
                r.cells
                    .iter()
                    .filter(|c| c.verdict == Verdict::Mismatch)
                    .map(move |c| {
                        format!(
                            "{} as {}: {}, expected {}",
                            r.name,
                            c.role,
                            c.reach.label(),
                            expect_word(c.expect)
                        )
                    })
            })
            .collect();
        bail!("{}\n{}", self.summary(), lines.join("\n"))
    }

    fn cell_text(c: &GridCell) -> String {
        match c.verdict {
            Verdict::Mismatch => format!(
                "**{}** (expected {})",
                c.reach.label().to_uppercase(),
                expect_word(c.expect)
            ),
            Verdict::Unclear => format!("? {}", c.reach.label()),
            _ => c.reach.label(),
        }
    }

    /// Items down, roles across; mismatches in bold capitals. Then notes and findings.
    pub fn to_markdown(&self) -> String {
        let mut s = format!(
            "## {}\n\n{} · generated {}\n\n{}\n\n| Item | Kind |",
            md(&self.title),
            md(&self.app),
            self.generated,
            self.summary()
        );
        for r in &self.roles {
            let _ = write!(s, " {} |", md(r));
        }
        s.push_str("\n|---|---|");
        s.push_str(&"---|".repeat(self.roles.len()));
        s.push('\n');
        for row in &self.rows {
            let _ = write!(s, "| {} | {} |", md(&row.name), row.kind.label());
            for c in &row.cells {
                let _ = write!(s, " {} |", md(&Self::cell_text(c)));
            }
            s.push('\n');
        }
        if !self.notes.is_empty() {
            s.push('\n');
            for n in &self.notes {
                let _ = writeln!(s, "- {}", md(n));
            }
        }
        s.push('\n');
        s.push_str(&self.report.to_markdown());
        s
    }

    /// One line per cell (item, kind, url, role, expected, result, detail, verdict), for a
    /// spreadsheet or an auditor's tooling.
    pub fn to_csv(&self) -> String {
        let mut s = String::from("item,kind,url,selector,role,expected,result,detail,verdict\r\n");
        for row in &self.rows {
            for c in &row.cells {
                let fields = [
                    row.name.as_str(),
                    row.kind.label(),
                    &row.url,
                    row.selector.as_deref().unwrap_or(""),
                    &c.role,
                    expect_word(c.expect),
                    c.reach.word(),
                    &c.reach.label(),
                    verdict_word(c.verdict),
                ];
                let line: Vec<String> = fields.iter().map(|f| csv(f)).collect();
                s.push_str(&line.join(","));
                s.push_str("\r\n");
            }
        }
        s
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default()
    }

    /// A self-contained page: the grid with coloured cells, a legend, notes and findings.
    pub fn to_html(&self) -> String {
        let mut s = String::new();
        let _ = write!(
            s,
            r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><title>{t}</title>
<style>
body{{font:14px/1.45 system-ui,sans-serif;margin:24px;color:#1a1a1a}}
h1{{font-size:20px;margin:0 0 4px}} .meta{{color:#555;margin:0 0 12px}}
table{{border-collapse:collapse;margin:12px 0}} th,td{{border:1px solid #ccc;padding:6px 10px;text-align:left;vertical-align:top}}
th{{background:#f3f3f3}} td.ok{{background:#eaf6ec}} td.mismatch{{background:#fbe3e1;font-weight:600}}
td.unclear{{background:#fff4d6}} td.no_rule{{background:#f5f5f5;color:#555}}
.sub{{display:block;font-size:12px;color:#555;font-weight:400}} code{{font-size:12px}}
@media print{{body{{margin:0}} td,th{{padding:4px 6px}}}}
</style></head><body>
<h1>{t}</h1><p class="meta">{app} · generated {g}</p><p>{sum}</p>
<table><thead><tr><th>Item</th><th>Kind</th>"#,
            t = esc(&self.title),
            app = esc(&self.app),
            g = esc(&self.generated),
            sum = esc(&self.summary())
        );
        for r in &self.roles {
            let _ = write!(s, "<th>{}</th>", esc(r));
        }
        s.push_str("</tr></thead><tbody>\n");
        for row in &self.rows {
            let _ = write!(
                s,
                "<tr><th>{}<span class=\"sub\"><code>{}</code>{}</span></th><td>{}</td>",
                esc(&row.name),
                esc(&row.url),
                row.selector
                    .as_deref()
                    .map(|x| format!(" <code>{}</code>", esc(x)))
                    .unwrap_or_default(),
                row.kind.label()
            );
            for c in &row.cells {
                let sub = match (c.verdict, c.expect) {
                    (Verdict::Mismatch, e) => format!("expected {}", expect_word(e)),
                    (Verdict::NoRule, _) => "no rule".into(),
                    _ => String::new(),
                };
                let _ = write!(
                    s,
                    "<td class=\"{}\">{}<span class=\"sub\">{}</span></td>",
                    verdict_word(c.verdict),
                    esc(&c.reach.label()),
                    esc(&sub)
                );
            }
            s.push_str("</tr>\n");
        }
        s.push_str(
            "</tbody></table>\n<p class=\"meta\">Green: as the rules say. Red: against the rules. \
             Yellow: could not tell. Grey: no rule given. Buttons are looked for, never clicked.</p>\n",
        );
        if !self.notes.is_empty() {
            s.push_str("<h2>Notes</h2><ul>");
            for n in &self.notes {
                let _ = write!(s, "<li>{}</li>", esc(n));
            }
            s.push_str("</ul>\n");
        }
        if !self.report.findings.is_empty() {
            s.push_str("<h2>Findings</h2><table><thead><tr><th>Severity</th><th>Finding</th><th>Evidence</th></tr></thead><tbody>");
            for f in &self.report.findings {
                let _ = write!(
                    s,
                    "<tr><td>{}</td><td>{}<span class=\"sub\">{}</span></td><td>{}</td></tr>",
                    f.severity.label(),
                    esc(&f.title),
                    esc(&f.detail),
                    esc(&f.evidence)
                );
            }
            s.push_str("</tbody></table>\n");
        }
        let _ = writeln!(
            s,
            "<p class=\"meta\">{}</p></body></html>",
            esc(&self.report.note)
        );
        s
    }

    /// Write `<stem>.md`, `.csv`, `.html` and `.json` into `dir`; returns the paths.
    pub fn write_all(&self, dir: &std::path::Path, stem: &str) -> Result<Vec<std::path::PathBuf>> {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        let mut out = Vec::new();
        for (ext, body) in [
            ("md", self.to_markdown()),
            ("csv", self.to_csv()),
            ("html", self.to_html()),
            ("json", self.to_json()),
        ] {
            let p = dir.join(format!("{stem}.{ext}"));
            std::fs::write(&p, body).with_context(|| format!("writing {}", p.display()))?;
            out.push(p);
        }
        Ok(out)
    }
}

fn expect_word(e: Expect) -> &'static str {
    match e {
        Expect::Allow => "allow",
        Expect::Deny => "deny",
        Expect::Unknown => "-",
    }
}

fn verdict_word(v: Verdict) -> &'static str {
    match v {
        Verdict::Ok => "ok",
        Verdict::Mismatch => "mismatch",
        Verdict::NoRule => "no_rule",
        Verdict::Unclear => "unclear",
    }
}

fn md(s: &str) -> String {
    s.replace('|', "\\|").replace('\n', " ")
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// A CSV field; also defuses spreadsheet formulas (a leading `=`, `+`, `-` or `@`).
fn csv(s: &str) -> String {
    let s = if s.starts_with(['=', '+', '-', '@']) {
        format!("'{s}")
    } else {
        s.to_string()
    };
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s
    }
}

// ------------------------------------------------------------------------------------------
// the browser side

/// Resolve item URLs against the app's origin. Items on another origin or matching `skip` are
/// left out with a note.
pub fn resolve(spec: &GridSpec, app: &str) -> Result<(Vec<Option<String>>, Vec<String>)> {
    let base = access::origin_of(app)?;
    let skip = access::patterns(&spec.skip)?;
    let mut urls = Vec::new();
    let mut notes = Vec::new();
    for i in &spec.items {
        let u = base
            .join(i.url.trim())
            .with_context(|| format!("item `{}`: bad url {}", i.name, i.url))?;
        let s = u.to_string();
        if !access::same_origin(&u, &base) {
            notes.push(format!("{}: left out, on another origin", i.name));
            urls.push(None);
        } else if skip.iter().any(|p| p.matches(&s)) {
            notes.push(format!(
                "{}: left out, its URL matches `skip` (logout, delete and the like)",
                i.name
            ));
            urls.push(None);
        } else {
            urls.push(Some(s));
        }
    }
    Ok((urls, notes))
}

async fn observe_role(
    driver: &Driver,
    id: Option<&Identity>,
    spec: &GridSpec,
    urls: &[Option<String>],
    base: &url::Url,
) -> Result<Vec<Obs>> {
    let aspec = spec.access_spec();
    let (state, headers) = match id {
        Some(i) => (i.state.as_ref(), i.headers.as_slice()),
        None => (None, &[][..]),
    };
    let (ctx, t) = access::fresh_tab(driver, state, headers).await?;
    let r = async {
        let mut pages: HashMap<String, Probe> = HashMap::new();
        let mut here: Option<String> = None;
        let mut out = Vec::with_capacity(urls.len());
        for (item, url) in spec.items.iter().zip(urls) {
            let Some(url) = url else {
                out.push(Obs::Skipped);
                continue;
            };
            out.push(match (item.kind, item.access_kind()) {
                (ItemKind::Button, _) => {
                    let page = match (pages.get(url), &here) {
                        (Some(p), Some(h)) if h == url => p.clone(),
                        _ => {
                            let p = access::probe_page(&t, url, &aspec).await;
                            pages.insert(url.clone(), p.clone());
                            here = Some(url.clone());
                            p
                        }
                    };
                    let sel = item.selector.as_deref().unwrap_or_default();
                    let (count, visible, enabled, error) = match t.probe(sel, None).await {
                        Ok(v) => (
                            v.get("count").and_then(|x| x.as_u64()).unwrap_or(0) as usize,
                            v.get("visible").and_then(|x| x.as_bool()).unwrap_or(false),
                            v.get("enabled").and_then(|x| x.as_bool()).unwrap_or(false),
                            None,
                        ),
                        Err(e) => (0, false, false, Some(format!("{e:#}"))),
                    };
                    Obs::Button {
                        page,
                        count,
                        visible,
                        enabled,
                        error,
                    }
                }
                (_, Kind::Page) => {
                    let p = access::probe_page(&t, url, &aspec).await;
                    pages.insert(url.clone(), p.clone());
                    here = Some(url.clone());
                    Obs::Page(p)
                }
                (_, Kind::Api) => {
                    let p = access::probe_api(&t, url, base).await;
                    if here.is_none() {
                        // probe_api opened the origin's root to fetch from
                        here = Some(String::new());
                    }
                    Obs::Api(p)
                }
            });
        }
        t.close().await?;
        anyhow::Ok(out)
    }
    .await;
    let _ = driver.close_context(ctx).await;
    r
}

/// Open every item as every role (and with no session), then build the grid. `app` is any URL
/// of the app; only its origin is used. Sends page loads and GET fetches only.
pub async fn run(driver: &Driver, app: &str, o: &GridCheck) -> Result<PermissionGrid> {
    access::gate(o.allow_active)?;
    o.spec.validate()?;
    if o.roles.is_empty() && !o.spec.anonymous {
        bail!("no roles: give at least one saved login, or keep anonymous on");
    }
    let base = access::origin_of(app)?;
    for id in &o.roles {
        if id.name.eq_ignore_ascii_case(ANONYMOUS) {
            bail!("`{ANONYMOUS}` is reserved for the no-session column; pick another name");
        }
    }
    if let Some(r) = &o.spec.reference
        && !o.roles.iter().any(|i| i.name.eq_ignore_ascii_case(r))
    {
        bail!("reference role `{r}` is not one of the roles");
    }
    let (urls, notes) = resolve(&o.spec, app)?;
    let mut names = Vec::new();
    let mut obs = Vec::new();
    for id in &o.roles {
        names.push(id.name.clone());
        obs.push(observe_role(driver, Some(id), &o.spec, &urls, &base).await?);
    }
    if o.spec.anonymous {
        names.push(ANONYMOUS.into());
        obs.push(observe_role(driver, None, &o.spec, &urls, &base).await?);
    }
    let shown: Vec<String> = urls
        .iter()
        .zip(&o.spec.items)
        .map(|(u, i)| u.clone().unwrap_or_else(|| i.url.clone()))
        .collect();
    let origin = base.origin().ascii_serialization();
    Ok(analyze(
        &o.spec,
        &o.spec.items,
        &shown,
        &names,
        &obs,
        notes,
        &origin,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const APP: &str = "https://app.example.test";

    fn page(status: i64, url: &str, text: &str) -> Probe {
        Probe {
            status,
            final_url: url.into(),
            text: text.into(),
            ..Default::default()
        }
    }

    fn spec() -> GridSpec {
        GridSpec::from_json(
            r##"{"title": "Fixture", "items": [
              {"name": "Patient search", "url": "/patients", "allow": ["*"]},
              {"name": "Census report", "kind": "report", "url": "/reports/census", "allow": ["admin", "nurse"]},
              {"name": "User list", "kind": "api", "url": "/api/admin/users", "allow": ["admin"]},
              {"name": "Print chart", "kind": "button", "url": "/patients", "selector": "#print", "allow": ["admin", "nurse"]},
              {"name": "Delete patient", "kind": "button", "url": "/patients", "selector": "#delete", "allow": ["admin"]},
              {"name": "Help", "url": "/help"},
              {"name": "Sign out", "url": "/logout", "allow": ["*"]}
            ]}"##,
        )
        .unwrap()
    }

    fn button(page: Probe, count: usize, visible: bool, enabled: bool) -> Obs {
        Obs::Button {
            page,
            count,
            visible,
            enabled,
            error: None,
        }
    }

    fn grid() -> PermissionGrid {
        let s = spec();
        let (urls, notes) = resolve(&s, &format!("{APP}/patients")).unwrap();
        let shown: Vec<String> = urls
            .iter()
            .zip(&s.items)
            .map(|(u, i)| u.clone().unwrap_or(i.url.clone()))
            .collect();
        let u = |p: &str| format!("{APP}{p}");
        let search = "Patient search Example Alice REC-0042 Print Delete Sign out";
        let census = "Census ICU 12 beds MED 20 beds generated today";
        let users = r#"{"users":[{"user":"admin.example","role":"admin"}]}"#;
        let login = page(200, &u("/login"), "Sign in");
        let help = page(200, &u("/help"), "Help and contact");
        let admin = vec![
            Obs::Page(page(200, &u("/patients"), search)),
            Obs::Page(page(200, &u("/reports/census"), census)),
            Obs::Api(page(200, &u("/api/admin/users"), users)),
            button(page(200, &u("/patients"), search), 1, true, true),
            button(page(200, &u("/patients"), search), 1, true, true),
            Obs::Page(help.clone()),
            Obs::Skipped,
        ];
        let nurse = vec![
            Obs::Page(page(200, &u("/patients"), search)),
            // refused on the same URL with a styled page
            Obs::Page(page(
                200,
                &u("/reports/census"),
                "Access denied for your account",
            )),
            // broken: the API never checks the role
            Obs::Api(page(200, &u("/api/admin/users"), users)),
            button(page(200, &u("/patients"), search), 1, true, false),
            // the UI offers delete to a nurse
            button(page(200, &u("/patients"), search), 1, true, true),
            Obs::Page(help.clone()),
            Obs::Skipped,
        ];
        let anon = vec![
            Obs::Page(login.clone()),
            Obs::Page(page(500, &u("/reports/census"), "boom")),
            Obs::Api(page(401, &u("/api/admin/users"), "")),
            button(login.clone(), 0, false, false),
            button(login, 0, false, false),
            Obs::Page(help),
            Obs::Skipped,
        ];
        analyze(
            &s,
            &s.items,
            &shown,
            &["admin".into(), "nurse".into(), ANONYMOUS.into()],
            &[admin, nurse, anon],
            notes,
            APP,
        )
    }

    fn cell<'a>(g: &'a PermissionGrid, item: &str, role: &str) -> &'a GridCell {
        g.rows
            .iter()
            .find(|r| r.name == item)
            .unwrap()
            .cells
            .iter()
            .find(|c| c.role == role)
            .unwrap()
    }

    #[test]
    fn judges_every_cell() {
        let g = grid();
        assert_eq!(g.rows.len(), 6, "sign out is skipped, not opened");
        assert!(
            g.notes
                .iter()
                .any(|n| n.contains("Sign out") && n.contains("skip"))
        );
        let c = |i, r| cell(&g, i, r);
        assert_eq!(c("Patient search", "nurse").reach.word(), "allowed");
        assert_eq!(
            c("Patient search", ANONYMOUS).reach,
            Reach::Denied {
                reason: "sent to /login".into()
            }
        );
        assert_eq!(c("Patient search", ANONYMOUS).verdict, Verdict::Ok);
        // nurse may see the census report but got the denied page: refused
        assert_eq!(c("Census report", "nurse").reach.word(), "denied");
        assert_eq!(c("Census report", "nurse").verdict, Verdict::Mismatch);
        assert_eq!(c("Census report", ANONYMOUS).verdict, Verdict::Unclear);
        assert_eq!(c("User list", "nurse").reach.word(), "allowed");
        assert_eq!(c("User list", "nurse").verdict, Verdict::Mismatch);
        assert_eq!(c("User list", ANONYMOUS).verdict, Verdict::Ok);
        assert_eq!(c("Print chart", "nurse").reach, Reach::Disabled);
        assert_eq!(c("Print chart", "nurse").verdict, Verdict::Mismatch);
        assert_eq!(c("Delete patient", "nurse").reach, Reach::Shown);
        assert_eq!(c("Delete patient", "nurse").verdict, Verdict::Mismatch);
        assert_eq!(
            c("Delete patient", ANONYMOUS).reach,
            Reach::Hidden {
                reason: "page denied: sent to /login".into()
            }
        );
        assert_eq!(c("Help", "nurse").verdict, Verdict::NoRule);
        assert!(!g.passed());
    }

    #[test]
    fn findings_rank_and_group() {
        let g = grid();
        let ids: Vec<_> = g.report.findings.iter().map(|f| f.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "permgrid-allowed",
                "permgrid-button-shown",
                "permgrid-server-error",
                "permgrid-refused",
                "permgrid-no-rule"
            ]
        );
        assert!(g.report.findings[3].evidence.contains("Census report"));
        assert!(g.report.findings[3].evidence.contains("Print chart"));
        let err = g.assert_passed().unwrap_err().to_string();
        assert!(
            err.contains("User list as nurse: allowed, expected deny"),
            "{err}"
        );
    }

    #[test]
    fn outputs() {
        let g = grid();
        let md = g.to_markdown();
        assert!(
            md.contains("| Item | Kind | admin | nurse | anonymous |"),
            "{md}"
        );
        assert!(md.contains("**ALLOWED** (expected deny)"));
        assert!(!md.contains("Example Alice"), "content is never reported");
        let csv = g.to_csv();
        assert_eq!(csv.lines().count(), 1 + 6 * 3);
        assert!(csv.contains("User list,api,https://app.example.test/api/admin/users,,nurse,deny,allowed,allowed,mismatch"));
        let html = g.to_html();
        assert!(html.contains(
            "<td class=\"mismatch\">allowed<span class=\"sub\">expected deny</span></td>"
        ));
        assert!(!html.contains("Example Alice"));
        let back: PermissionGrid = serde_json::from_str(&g.to_json()).unwrap();
        assert_eq!(back.rows.len(), 6);
        assert_eq!(csv_field("=cmd()"), "'=cmd()");
        assert_eq!(csv_field("a,b"), "\"a,b\"");
    }

    fn csv_field(s: &str) -> String {
        csv(s)
    }

    #[test]
    fn baseline_prefers_an_allowed_role() {
        // the reference (admin) may not open the nurse station page; nurse is the baseline
        let s = GridSpec::from_json(
            r#"{"items": [{"name": "Nurse station", "url": "/station", "allow": ["nurse"]}], "anonymous": false}"#,
        )
        .unwrap();
        let u = format!("{APP}/station");
        let station = "Nurse station ICU beds 12 tasks due";
        let g = analyze(
            &s,
            &s.items,
            std::slice::from_ref(&u),
            &["admin".into(), "nurse".into(), "clerk".into()],
            &[
                vec![Obs::Page(page(200, &u, "Access denied, nurses only"))],
                vec![Obs::Page(page(200, &u, station))],
                vec![Obs::Page(page(200, &u, station))],
            ],
            vec![],
            APP,
        );
        assert_eq!(cell(&g, "Nurse station", "admin").verdict, Verdict::Ok);
        assert_eq!(cell(&g, "Nurse station", "nurse").reach.word(), "allowed");
        assert_eq!(
            cell(&g, "Nurse station", "clerk").verdict,
            Verdict::Mismatch
        );
        assert!(g.notes.is_empty());
    }

    #[test]
    fn spec_rules() {
        assert!(GridSpec::from_json(r#"{"items": []}"#).is_err());
        let e = GridSpec::from_json(r#"{"items": [{"name": "x", "kind": "button", "url": "/"}]}"#)
            .unwrap_err();
        assert!(format!("{e:#}").contains("selector"));
        assert!(
            GridSpec::from_json(r#"{"items": [{"name": "x", "url": "/", "alow": []}]}"#).is_err()
        );
        let s = spec();
        assert!(s.anonymous && s.settle_ms == 1000 && !s.skip.is_empty());
        let (urls, notes) = resolve(
            &GridSpec::from_json(r#"{"items": [{"name": "x", "url": "https://other.test/a"}]}"#)
                .unwrap(),
            APP,
        )
        .unwrap();
        assert!(urls[0].is_none() && notes[0].contains("another origin"));
        assert_eq!(expectation(Some(&["*".into()]), ANONYMOUS), Expect::Deny);
        assert_eq!(expectation(Some(&["Nurse".into()]), "nurse"), Expect::Allow);
        assert_eq!(expectation(None, "nurse"), Expect::Unknown);
    }
}
