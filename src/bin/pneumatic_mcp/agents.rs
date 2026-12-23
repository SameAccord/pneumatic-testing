//! Tools for the long-running agents (explorer, pen-tester, adversary): a run folder with an
//! action and time budget that survives agent sessions (`agent_run`), the explorer's frontier
//! (`explore_frontier`), replaying a captured request with changes (`http_replay`), findings
//! that a second agent must reproduce before they are reported (`finding_log`), and faked
//! server responses for empty and error states (`browser_route`).
//!
//! The state lives in the run folder, `<output-dir>/<kind>/<name>/`, not in the agent's
//! context, so a run can stop and resume.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex as StdMutex;
use std::time::Instant;

use anyhow::{Context as _, Result};
use pneumatic::Severity;
use pneumatic::sensitive::Scanner;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::schemars::{self, JsonSchema};
use rmcp::{tool, tool_router};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::explore::{self, Frontier, PageExtras};
use super::replay;
use super::{Server, Tab, ToolResult, UNTRUSTED, fail, ok_text, plain_path};
use rmcp::model::CallToolResult;

pub const KINDS: &[&str] = &["explore", "pentest", "adversary"];

/// Tools that count against a run's action budget besides the browser actions.
const COUNTED: &[&str] = &["browser_tabs", "http_replay"];

/// Time between two tool calls counted against the budget at most (a pause, or the run
/// resumed the next day, is not work).
const MAX_GAP_S: u64 = 300;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct RunFile {
    pub kind: String,
    pub name: String,
    pub started: String,
    pub budget_actions: u64,
    pub budget_minutes: u64,
    pub actions_used: u64,
    /// seconds of work so far (gaps longer than five minutes count as five)
    pub active_seconds: u64,
    /// running, finished
    pub state: String,
    /// how many times it was started or resumed
    pub sessions: u32,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub finished: String,
}

impl RunFile {
    pub fn over(&self) -> Option<String> {
        if self.budget_actions > 0 && self.actions_used >= self.budget_actions {
            return Some(format!(
                "its action budget ({} actions) is used up",
                self.budget_actions
            ));
        }
        if self.budget_minutes > 0 && self.active_seconds >= self.budget_minutes * 60 {
            return Some(format!(
                "its time budget ({} minutes) is used up",
                self.budget_minutes
            ));
        }
        None
    }

    pub fn line(&self) -> String {
        format!(
            "{}/{}: {} of {} actions, {} of {} minutes used, {}",
            self.kind,
            self.name,
            self.actions_used,
            self.budget_actions,
            self.active_seconds / 60,
            self.budget_minutes,
            self.state
        )
    }
}

struct Active {
    dir: PathBuf,
    run: RunFile,
    last: Instant,
}

static ACTIVE: StdMutex<Option<Active>> = StdMutex::new(None);
/// One writer at a time for the frontier and findings files.
static FILES: StdMutex<()> = StdMutex::new(());

/// Whether a call counts against the action budget: browser actions and sent replays (a
/// replay `list` only reads).
pub fn counts(tool: &str, args: Option<&serde_json::Map<String, Value>>) -> bool {
    if COUNTED.contains(&tool) {
        return args
            .and_then(|a| a.get("action"))
            .and_then(Value::as_str)
            .is_none_or(|a| a != "list");
    }
    super::ACTION_TOOLS.contains(&tool)
}

/// Before a tool call: the refusal when the active run's budget is used up.
pub fn budget_refusal(tool: &str, args: Option<&serde_json::Map<String, Value>>) -> Option<String> {
    if !counts(tool, args) {
        return None;
    }
    let g = ACTIVE.lock().ok()?;
    let a = g.as_ref()?;
    let why = a.run.over()?;
    Some(format!(
        "Stopped: run {}/{}: {why}. Finish it with agent_run finish (write the outcome with what \
         was covered and what was not), or ask the user before resuming it with a bigger budget.",
        a.run.kind, a.run.name
    ))
}

/// After a tool call: count it against the active run.
pub fn tick(tool: &str, args: Option<&serde_json::Map<String, Value>>) {
    let Ok(mut g) = ACTIVE.lock() else {
        return;
    };
    let Some(a) = g.as_mut() else {
        return;
    };
    let gap = a.last.elapsed().as_secs().min(MAX_GAP_S);
    a.last = Instant::now();
    a.run.active_seconds += gap;
    if counts(tool, args) {
        a.run.actions_used += 1;
    }
    let _ = write_json(&a.dir.join("run.json"), &a.run);
}

fn write_json<T: Serialize>(path: &Path, v: &T) -> Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(v)?)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn read_json<T: for<'de> Deserialize<'de> + Default>(path: &Path) -> Result<T> {
    if !path.exists() {
        return Ok(T::default());
    }
    let t = std::fs::read_to_string(path).with_context(|| path.display().to_string())?;
    serde_json::from_str(&t).with_context(|| format!("{} is not valid", path.display()))
}

/// A run name: letters, digits, `-` and `_`.
pub fn clean_name(s: &str) -> Option<String> {
    let n: String = s
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let n = n.trim_matches('-').chars().take(60).collect::<String>();
    (!n.is_empty()).then_some(n)
}

fn default_budget(kind: &str) -> (u64, u64) {
    match kind {
        "explore" => (400, 90),
        "pentest" => (300, 120),
        _ => (200, 60),
    }
}

// ---------- outcome ----------

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(default)]
pub struct OutcomeItem {
    /// short id: AC1, F3, nurse-double-save...
    pub id: String,
    pub title: String,
    /// one of the statuses in docs/outcomes.md: passed, flaky, healed, fixed, failed, error,
    /// known_issue, quarantined, blocked, skipped
    pub status: String,
    /// what happened, or why it was blocked or skipped
    pub detail: String,
    pub steps: Vec<String>,
    /// screenshots, tests, files (relative to the run folder or absolute)
    pub evidence: Vec<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub role: String,
}

/// Problems with an outcome list, empty when it is acceptable.
pub fn check_outcome(items: &[OutcomeItem]) -> Vec<String> {
    let allowed: Vec<&str> = pneumatic::report::Status::ALL
        .iter()
        .map(|s| s.label())
        .collect();
    let mut p = Vec::new();
    for (i, it) in items.iter().enumerate() {
        let who = if it.id.is_empty() {
            format!("item {}", i + 1)
        } else {
            it.id.clone()
        };
        if it.title.trim().is_empty() {
            p.push(format!("{who}: no title"));
        }
        match pneumatic::report::Status::parse(it.status.trim()) {
            None => p.push(format!(
                "{who}: status \"{}\" is not one of {}",
                it.status,
                allowed.join(", ")
            )),
            Some(s) => {
                let label = s.label();
                if matches!(label, "failed" | "error")
                    && (it.detail.trim().is_empty()
                        || (it.steps.is_empty() && it.evidence.is_empty()))
                {
                    p.push(format!(
                        "{who}: a {label} result needs detail and steps or evidence"
                    ));
                }
                if matches!(label, "blocked" | "skipped" | "known_issue")
                    && it.detail.trim().is_empty()
                {
                    p.push(format!(
                        "{who}: a {label} result needs the reason in detail"
                    ));
                }
            }
        }
    }
    p
}

fn outcome_markdown(run: &RunFile, summary: &str, items: &[OutcomeItem]) -> String {
    let mut by: BTreeMap<&str, usize> = BTreeMap::new();
    for it in items {
        *by.entry(it.status.as_str()).or_default() += 1;
    }
    let mut md = format!(
        "# {} run {}\n\nStarted {}, finished {}. {} actions, {} minutes of {} and {}.\n\n{}\n\n",
        run.kind,
        run.name,
        run.started,
        run.finished,
        run.actions_used,
        run.active_seconds / 60,
        run.budget_actions,
        run.budget_minutes,
        summary.trim()
    );
    md.push_str(
        &by.iter()
            .map(|(s, n)| format!("{n} {s}"))
            .collect::<Vec<_>>()
            .join(", "),
    );
    md.push_str("\n\n| id | status | title | detail |\n|---|---|---|---|\n");
    for it in items {
        md.push_str(&format!(
            "| {} | {} | {} | {} |\n",
            it.id,
            it.status,
            it.title.replace('|', "\\|"),
            it.detail.replace('|', "\\|").replace('\n', " ")
        ));
    }
    for it in items.iter().filter(|i| !i.steps.is_empty()) {
        md.push_str(&format!("\n## {} {}\n\n", it.id, it.title));
        for (n, s) in it.steps.iter().enumerate() {
            md.push_str(&format!("{}. {s}\n", n + 1));
        }
        for e in &it.evidence {
            md.push_str(&format!("\nEvidence: {e}\n"));
        }
    }
    md
}

// ---------- findings ----------

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct FindingRec {
    pub id: String,
    pub title: String,
    /// info, low, medium, high, critical
    pub severity: String,
    /// where in the testing guide: WSTG-ATHZ-04, ASVS 4.2.1...
    pub category: String,
    pub url: String,
    pub steps: Vec<String>,
    pub expected: String,
    pub actual: String,
    pub evidence: Vec<String>,
    pub reported_by: String,
    /// candidate, confirmed, not_reproduced
    pub status: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub checked_by: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub check_notes: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub check_evidence: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Findings {
    pub findings: Vec<FindingRec>,
}

impl Findings {
    pub fn add(&mut self, mut f: FindingRec) -> Result<String> {
        anyhow::ensure!(!f.title.trim().is_empty(), "a finding needs a title");
        anyhow::ensure!(!f.steps.is_empty(), "a finding needs steps to reproduce it");
        anyhow::ensure!(
            !f.actual.trim().is_empty(),
            "a finding needs what actually happened (actual)"
        );
        anyhow::ensure!(
            !f.reported_by.trim().is_empty(),
            "say which agent found it (agent), so a different one can reproduce it"
        );
        severity_of(&f.severity)?;
        f.id = format!("F{}", self.findings.len() + 1);
        f.status = "candidate".into();
        let id = f.id.clone();
        self.findings.push(f);
        Ok(id)
    }

    /// A different agent reproduced it (or did not).
    pub fn check(
        &mut self,
        id: &str,
        agent: &str,
        reproduced: bool,
        notes: &str,
        evidence: Vec<String>,
    ) -> Result<()> {
        let f = self
            .findings
            .iter_mut()
            .find(|f| f.id.eq_ignore_ascii_case(id))
            .with_context(|| format!("no finding {id}"))?;
        anyhow::ensure!(
            !agent.trim().is_empty(),
            "say which agent reproduced it (agent)"
        );
        anyhow::ensure!(
            !agent.trim().eq_ignore_ascii_case(f.reported_by.trim()),
            "{id} was reported by {}: a different agent has to reproduce it",
            f.reported_by
        );
        anyhow::ensure!(
            !reproduced || !evidence.is_empty() || !notes.trim().is_empty(),
            "say how it was reproduced (notes or evidence)"
        );
        f.status = if reproduced {
            "confirmed"
        } else {
            "not_reproduced"
        }
        .into();
        f.checked_by = agent.trim().to_string();
        f.check_notes = notes.to_string();
        f.check_evidence = evidence;
        Ok(())
    }

    pub fn list(&self) -> String {
        if self.findings.is_empty() {
            return "No findings yet.".into();
        }
        self.findings
            .iter()
            .map(|f| {
                format!(
                    "{} [{}] {} {}: {}{}",
                    f.id,
                    f.status,
                    f.severity,
                    f.category,
                    f.title,
                    if f.status == "candidate" {
                        format!(
                            " (reported by {}; needs another agent to reproduce it)",
                            f.reported_by
                        )
                    } else {
                        format!(" (checked by {})", f.checked_by)
                    }
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// SARIF with the confirmed findings only, steps to reproduce in each message.
    pub fn sarif(&self) -> pneumatic::sarif::Sarif {
        let mut s = pneumatic::sarif::Sarif::new();
        for f in self.findings.iter().filter(|f| f.status == "confirmed") {
            let sev = severity_of(&f.severity).unwrap_or(Severity::Medium);
            let mut ev = String::from("Steps to reproduce:\n");
            for (i, st) in f.steps.iter().enumerate() {
                ev.push_str(&format!("{}. {st}\n", i + 1));
            }
            if !f.expected.is_empty() {
                ev.push_str(&format!("Expected: {}\n", f.expected));
            }
            ev.push_str(&format!("Actual: {}\n", f.actual));
            ev.push_str(&format!(
                "Found by {}, reproduced by {}{}",
                f.reported_by,
                f.checked_by,
                if f.check_notes.is_empty() {
                    String::new()
                } else {
                    format!(": {}", f.check_notes)
                }
            ));
            let title = if f.severity.eq_ignore_ascii_case("critical") {
                format!("[critical] {}", f.title)
            } else {
                f.title.clone()
            };
            let id = if f.category.is_empty() {
                f.id.clone()
            } else {
                format!("{} {}", f.category, f.id)
            };
            s.add(
                "pentest",
                &pneumatic::security::Finding {
                    id,
                    severity: sev,
                    title,
                    detail: format!("{} (category {})", f.title, or_dash(&f.category)),
                    evidence: ev,
                    url: f.url.clone(),
                },
            );
        }
        s
    }

    pub fn markdown(&self) -> String {
        let mut md = String::from(
            "# Findings\n\nOnly findings a second agent reproduced are reported; the rest are listed at the end.\n",
        );
        for f in self.findings.iter().filter(|f| f.status == "confirmed") {
            md.push_str(&format!(
                "\n## {} {} ({}, {})\n\n",
                f.id,
                f.title,
                f.severity,
                or_dash(&f.category)
            ));
            if !f.url.is_empty() {
                md.push_str(&format!("Where: {}\n\n", f.url));
            }
            for (i, st) in f.steps.iter().enumerate() {
                md.push_str(&format!("{}. {st}\n", i + 1));
            }
            md.push_str(&format!(
                "\nExpected: {}\n\nActual: {}\n\nFound by {}; reproduced by {}. {}\n",
                or_dash(&f.expected),
                f.actual,
                f.reported_by,
                f.checked_by,
                f.check_notes
            ));
            for e in f.evidence.iter().chain(&f.check_evidence) {
                md.push_str(&format!("\nEvidence: {e}\n"));
            }
        }
        let rest: Vec<&FindingRec> = self
            .findings
            .iter()
            .filter(|f| f.status != "confirmed")
            .collect();
        if !rest.is_empty() {
            md.push_str("\n## Not reported\n\n");
            for f in rest {
                md.push_str(&format!(
                    "- {} {}: {}\n",
                    f.id,
                    f.title,
                    if f.status == "candidate" {
                        "seen once, not reproduced yet".to_string()
                    } else {
                        format!("{} could not reproduce it. {}", f.checked_by, f.check_notes)
                    }
                ));
            }
        }
        md
    }
}

fn or_dash(s: &str) -> &str {
    if s.trim().is_empty() { "-" } else { s }
}

fn severity_of(s: &str) -> Result<Severity> {
    if s.eq_ignore_ascii_case("critical") {
        return Ok(Severity::High);
    }
    Severity::parse(s)
        .with_context(|| format!("severity \"{s}\" must be info, low, medium, high or critical"))
}

// ---------- tool parameters ----------

#[derive(Deserialize, JsonSchema)]
pub(crate) struct AgentRunArgs {
    /// start (also resumes with resume: true), status, finish, list
    action: String,
    /// explore, pentest or adversary (start)
    kind: Option<String>,
    /// the run's name: letters, digits, - and _ (start; default: the time)
    name: Option<String>,
    /// browser actions and request replays allowed (start; default explore 400, pentest 300,
    /// adversary 200)
    budget_actions: Option<u64>,
    /// minutes of work allowed (start; default explore 90, pentest 120, adversary 60)
    budget_minutes: Option<u64>,
    /// continue an existing run of this kind and name (start)
    resume: Option<bool>,
    /// finish: one entry per thing tested, each with one status from docs/outcomes.md
    #[serde(default)]
    results: Vec<OutcomeItem>,
    /// finish: a paragraph for someone who reads nothing else
    summary: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
pub(crate) struct FrontierArgs {
    /// observe (after opening a page or after each action), next, skip, unreachable, status,
    /// coverage
    action: String,
    /// the exploration's run name (default: the active explore run)
    run: Option<String>,
    /// the role being explored, as you name it (nurse, clerk...); one role at a time
    role: Option<String>,
    /// observe: the id of the action you just performed (from next)
    after: Option<String>,
    /// observe: how that action failed, if it did
    error: Option<String>,
    /// observe: anything worth a closer look that the action showed (console error, odd
    /// message): it counts as something new
    finding: Option<String>,
    /// next: how many actions to suggest (default 5)
    count: Option<usize>,
    /// skip: the action id to leave out
    id: Option<String>,
    /// skip, unreachable: why
    reason: Option<String>,
    /// unreachable: what could not be reached (a page, feature or flow)
    item: Option<String>,
    /// observe: stop the role after this many actions in a row found nothing new (default 25)
    stop_after: Option<u32>,
}

#[derive(Deserialize, JsonSchema)]
pub(crate) struct ReplayArgs {
    /// list (the requests this page sent, numbered) or send
    action: String,
    /// list: only requests whose URL contains this (or this method)
    filter: Option<String>,
    /// send: which captured request: #3, 3 or its request id
    request: Option<String>,
    /// send: another method
    method: Option<String>,
    /// send: another URL (must be an origin the browser may open)
    url: Option<String>,
    /// send: query parameters to set; null removes one
    #[serde(default)]
    query: BTreeMap<String, Option<String>>,
    /// send: headers to set; null removes one (Cookie included)
    #[serde(default)]
    headers: BTreeMap<String, Option<String>>,
    /// send: the whole body instead of the captured one
    body: Option<String>,
    /// send: values to set in a JSON body by JSON pointer, {"/patient/id": 18}
    #[serde(default)]
    json_set: BTreeMap<String, Value>,
    /// send: fields to set in a form body; null removes one
    #[serde(default)]
    form_set: BTreeMap<String, Option<String>>,
    /// send: whose cookies: page (default, the signed-in tab's), none, or the path of a
    /// browser_storage_state_save file (another role)
    cookies: Option<String>,
    /// send: needed for any method but GET, HEAD and OPTIONS (it may change data)
    allow_write: Option<bool>,
}

#[derive(Deserialize, JsonSchema)]
pub(crate) struct FindingArgs {
    /// add, confirm, reject (could not reproduce), list, export
    action: String,
    /// the run: name, or kind/name (default: the active run)
    run: Option<String>,
    /// confirm, reject: the finding's id (F1...)
    id: Option<String>,
    /// add
    title: Option<String>,
    /// add: info, low, medium, high, critical
    severity: Option<String>,
    /// add: the testing guide item, WSTG-ATHZ-04 or ASVS 4.2.1
    category: Option<String>,
    /// add: the page or endpoint
    url: Option<String>,
    /// add: steps to reproduce, one per entry
    #[serde(default)]
    steps: Vec<String>,
    /// add
    expected: Option<String>,
    /// add
    actual: Option<String>,
    /// add, confirm: screenshots, replay numbers, files
    #[serde(default)]
    evidence: Vec<String>,
    /// add: the agent that found it; confirm, reject: the agent that tried to reproduce it
    /// (must be a different one)
    agent: Option<String>,
    /// confirm, reject: how it was reproduced, or what happened instead
    notes: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
pub(crate) struct RouteArgs {
    /// add, remove or clear
    action: String,
    /// URL pattern: a glob (**/api/patients*), re:<regex> or an exact URL
    pattern: Option<String>,
    /// add: only this method
    method: Option<String>,
    /// add: the status to answer with (default 200)
    status: Option<u16>,
    /// add: a JSON body ([] for an empty list)
    json: Option<Value>,
    /// add: a text body
    body: Option<String>,
    /// add: its content type (default text/plain, or application/json with json)
    content_type: Option<String>,
    /// add: fail the request as a network error instead (offline in the middle of a save)
    abort: Option<bool>,
    /// add: apply to this many requests only
    times: Option<usize>,
}

// ---------- the tools ----------

impl Server {
    /// Every tool: the main set and these.
    pub(crate) fn all_tools() -> rmcp::handler::server::router::tool::ToolRouter<Self> {
        Self::tool_router() + Self::agent_router()
    }
}

#[tool_router(router = agent_router, vis = "pub(crate)")]
impl Server {
    fn run_dir(&self, kind: &str, name: &str) -> PathBuf {
        self.cfg.output_dir.join(kind).join(name)
    }

    /// The run a call means: `name` or `kind/name`, else the active one (of `kind`, if given).
    fn resolve_run(&self, run: Option<&str>, kind: Option<&str>) -> Result<(PathBuf, String)> {
        if let Some(r) = run {
            let (k, n) = match r.split_once('/') {
                Some((k, n)) => (k.to_string(), n.to_string()),
                None => (kind.unwrap_or("pentest").to_string(), r.to_string()),
            };
            anyhow::ensure!(
                KINDS.contains(&k.as_str()),
                "kind {k} is not one of {KINDS:?}"
            );
            let n = clean_name(&n).context("bad run name")?;
            return Ok((self.run_dir(&k, &n), format!("{k}/{n}")));
        }
        let g = ACTIVE
            .lock()
            .map_err(|_| anyhow::anyhow!("run state poisoned"))?;
        match g.as_ref() {
            Some(a) if kind.is_none_or(|k| k == a.run.kind) => {
                Ok((a.dir.clone(), format!("{}/{}", a.run.kind, a.run.name)))
            }
            _ => anyhow::bail!(
                "no active {}run: start one with agent_run start{}, or name it with run",
                kind.map(|k| format!("{k} ")).unwrap_or_default(),
                kind.map(|k| format!(" kind={k}")).unwrap_or_default()
            ),
        }
    }

    fn test_dirs(&self) -> Vec<PathBuf> {
        let mut d = vec![self.cfg.output_dir.join("tests")];
        if let Some(s) = &self.cfg.suite {
            d.push(s.dir.clone());
        }
        d
    }

    fn write_coverage(&self, dir: &Path, f: &Frontier) -> Result<String> {
        let c = explore::coverage(f, &explore::load_test_prints(&self.test_dirs()));
        write_json(&dir.join("coverage.json"), &c)?;
        std::fs::write(dir.join("coverage.md"), c.to_markdown())?;
        Ok(format!(
            "{} controls seen, {} with a test, {} without; {} item(s) could not be reached. Map: {}",
            c.rows.len(),
            c.tested(),
            c.rows.len() - c.tested(),
            c.unreachable.len(),
            plain_path(&dir.join("coverage.md"))
        ))
    }

    #[tool(
        name = "agent_run",
        description = "Run folder and budget for a long agent run (explore, pentest, adversary), kept on disk so the run survives agent sessions. start makes <output-dir>/<kind>/<name>/ with an action budget (browser actions and request replays) and a time budget; once one is used up those tools are refused until the run is finished or resumed with a bigger budget. start with resume: true continues a run where it stopped. status shows what is used. finish takes the results (each with one status from docs/outcomes.md: passed, failed, error, blocked, skipped...) and writes outcome.json and outcome.md (plus coverage for explore and the reproduced findings as SARIF)."
    )]
    pub(crate) async fn agent_run(&self, Parameters(a): Parameters<AgentRunArgs>) -> ToolResult {
        match a.action.as_str() {
            "start" => {
                let kind = a.kind.as_deref().unwrap_or("").trim().to_lowercase();
                if !KINDS.contains(&kind.as_str()) {
                    return fail(format!("kind must be one of {}", KINDS.join(", ")));
                }
                let name = match a.name.as_deref() {
                    Some(n) => match clean_name(n) {
                        Some(n) => n,
                        None => return fail("the name needs letters or digits"),
                    },
                    None => pneumatic::report::TestRun::new("")
                        .timestamp
                        .chars()
                        .filter(|c| c.is_ascii_alphanumeric())
                        .collect(),
                };
                let dir = self.run_dir(&kind, &name);
                let path = dir.join("run.json");
                let resume = a.resume.unwrap_or(false);
                let mut run: RunFile = match (path.exists(), resume) {
                    (true, false) => {
                        let old: RunFile = read_json(&path).unwrap_or_default();
                        return fail(format!(
                            "Run {} exists ({}). Pass resume: true to carry on with it, or choose another name.",
                            plain_path(&dir),
                            old.line()
                        ));
                    }
                    (false, true) => {
                        return fail(format!("There is no run {kind}/{name} to resume."));
                    }
                    (true, true) => match read_json(&path) {
                        Ok(r) => r,
                        Err(e) => return fail(format!("{e:#}")),
                    },
                    (false, false) => {
                        let (ba, bm) = default_budget(&kind);
                        RunFile {
                            kind: kind.clone(),
                            name: name.clone(),
                            started: pneumatic::report::TestRun::new("").timestamp,
                            budget_actions: ba,
                            budget_minutes: bm,
                            ..Default::default()
                        }
                    }
                };
                if let Some(b) = a.budget_actions {
                    run.budget_actions = b;
                }
                if let Some(b) = a.budget_minutes {
                    run.budget_minutes = b;
                }
                run.state = "running".into();
                run.finished.clear();
                run.sessions += 1;
                if let Err(e) = std::fs::create_dir_all(dir.join("screenshots"))
                    .map_err(anyhow::Error::from)
                    .and_then(|_| write_json(&path, &run))
                {
                    return fail(format!("{}: {e:#}", dir.display()));
                }
                let mut text = format!(
                    "Run folder: {}\n{}{}\n",
                    plain_path(&std::fs::canonicalize(&dir).unwrap_or(dir.clone())),
                    run.line(),
                    run.over()
                        .map(|w| format!("\nWARNING: {w}: raise it (budget_actions, budget_minutes) only if the user agreed"))
                        .unwrap_or_default()
                );
                if resume {
                    let ff = dir.join("frontier.json");
                    if ff.exists()
                        && let Ok(f) = Frontier::load(&ff)
                    {
                        text.push_str(&format!("\nFrontier so far:\n{}", f.status()));
                    }
                    let fd: Findings = read_json(&dir.join("findings.json")).unwrap_or_default();
                    if !fd.findings.is_empty() {
                        text.push_str(&format!("\nFindings so far:\n{}\n", fd.list()));
                    }
                }
                *ACTIVE.lock().expect("run state") = Some(Active {
                    dir,
                    run,
                    last: Instant::now(),
                });
                ok_text(text)
            }
            "status" => match ACTIVE.lock().expect("run state").as_ref() {
                Some(a) => ok_text(format!(
                    "{}{}\nFolder: {}",
                    a.run.line(),
                    a.run
                        .over()
                        .map(|w| format!("\nSTOP: {w}. Finish the run (agent_run finish)."))
                        .unwrap_or_default(),
                    plain_path(&a.dir)
                )),
                None => ok_text("No active run. agent_run start makes or resumes one."),
            },
            "list" => {
                let mut lines = Vec::new();
                for k in KINDS {
                    let Ok(rd) = std::fs::read_dir(self.cfg.output_dir.join(k)) else {
                        continue;
                    };
                    for e in rd.flatten() {
                        let p = e.path().join("run.json");
                        if let Ok(r) = read_json::<RunFile>(&p)
                            && !r.name.is_empty()
                        {
                            lines.push(format!("- {}", r.line()));
                        }
                    }
                }
                ok_text(if lines.is_empty() {
                    "No runs yet.".to_string()
                } else {
                    lines.join("\n")
                })
            }
            "finish" => {
                let (dir, mut run) = match ACTIVE.lock().expect("run state").as_ref() {
                    Some(a) => (a.dir.clone(), a.run.clone()),
                    None => {
                        return fail(
                            "No active run to finish: start or resume it first (agent_run start, resume: true).",
                        );
                    }
                };
                if a.results.is_empty() {
                    return fail(
                        "finish needs results: one entry per thing tested, each with a status, even when it was blocked or skipped.",
                    );
                }
                let problems = check_outcome(&a.results);
                if !problems.is_empty() {
                    return fail(format!(
                        "The results were not written. Fix these (add the missing evidence or reason; never change a status just to get past this):\n- {}",
                        problems.join("\n- ")
                    ));
                }
                run.state = "finished".into();
                run.finished = pneumatic::report::TestRun::new("").timestamp;
                let summary = a.summary.unwrap_or_default();
                let mut by: BTreeMap<String, usize> = BTreeMap::new();
                for it in &a.results {
                    *by.entry(it.status.clone()).or_default() += 1;
                }
                let out = serde_json::json!({
                    "kind": run.kind, "name": run.name, "started": run.started,
                    "finished": run.finished, "summary": summary,
                    "budget": {"actions": run.budget_actions, "minutes": run.budget_minutes},
                    "used": {"actions": run.actions_used, "minutes": run.active_seconds / 60},
                    "counts": by, "results": a.results,
                });
                let mut extra = String::new();
                let written = (|| -> Result<()> {
                    write_json(&dir.join("outcome.json"), &out)?;
                    std::fs::write(
                        dir.join("outcome.md"),
                        outcome_markdown(&run, &summary, &a.results),
                    )?;
                    let ff = dir.join("frontier.json");
                    if ff.exists() {
                        let f = Frontier::load(&ff)?;
                        extra.push_str(&format!("\nCoverage: {}", self.write_coverage(&dir, &f)?));
                    }
                    let fd: Findings = read_json(&dir.join("findings.json"))?;
                    if !fd.findings.is_empty() {
                        fd.sarif().write(dir.join("findings.sarif"))?;
                        std::fs::write(dir.join("findings.md"), fd.markdown())?;
                        let confirmed = fd
                            .findings
                            .iter()
                            .filter(|f| f.status == "confirmed")
                            .count();
                        extra.push_str(&format!(
                            "\nFindings: {confirmed} reproduced (in findings.sarif), {} not reported",
                            fd.findings.len() - confirmed
                        ));
                    }
                    write_json(&dir.join("run.json"), &run)?;
                    Ok(())
                })();
                if let Err(e) = written {
                    return fail(format!("{e:#}"));
                }
                *ACTIVE.lock().expect("run state") = None;
                ok_text(format!(
                    "Finished {}: {}. Outcome: {}{extra}",
                    run.line(),
                    by.iter()
                        .map(|(s, n)| format!("{n} {s}"))
                        .collect::<Vec<_>>()
                        .join(", "),
                    plain_path(&dir.join("outcome.md"))
                ))
            }
            other => fail(format!("action {other}: use start, status, finish or list")),
        }
    }

    #[tool(
        name = "explore_frontier",
        description = "The explorer's memory, kept on disk in the run folder instead of the agent's context: every state seen (page, open dialog, role) and the actions each offers, tried or not. observe after opening a page and after every action (with after = the action's id): it records the state, adds its controls and probes (keyboard only, small screen, offline, empty and error states, grid sort/filter/paging), and says whether the action found anything new; once stop_after actions in a row found nothing new (default 25) the role is done. next suggests untried actions, the current state's first, with the way to reach the others. skip leaves an action out with a reason; unreachable records what could not be reached and why (missing data, missing role). coverage writes the map: feature x role x has-a-test. Sign-out and destructive controls start as skipped. One role at a time."
    )]
    pub(crate) async fn explore_frontier(
        &self,
        Parameters(a): Parameters<FrontierArgs>,
    ) -> ToolResult {
        let (dir, label) = match self.resolve_run(a.run.as_deref(), Some("explore")) {
            Ok(v) => v,
            Err(e) => return fail(format!("{e:#}")),
        };
        let path = dir.join("frontier.json");
        let role = a.role.clone().unwrap_or_default().trim().to_string();
        let need_role = || -> Result<(), String> {
            if role.is_empty() {
                Err("say which role you are exploring (role)".into())
            } else {
                Ok(())
            }
        };
        match a.action.as_str() {
            "observe" => {
                if let Err(e) = need_role() {
                    return fail(e);
                }
                with_tab!(self, |tab| {
                    let (page, extras) = read_state(tab).await?;
                    let (o, next, status) = with_frontier(&path, |f| {
                        if let Some(n) = a.stop_after {
                            f.stop_after = n.max(1);
                        }
                        let o = f.observe(
                            &role,
                            page,
                            &extras,
                            a.after.as_deref(),
                            a.error.as_deref(),
                            a.finding.as_deref(),
                        )?;
                        Ok((o, f.next(&role, 3), f.status()))
                    })?;
                    let mut text = format!("{UNTRUSTED}\n{label}, role {role}\n");
                    if !o.outcome.is_empty() {
                        text.push_str(&format!("That action: {}\n", o.outcome));
                    }
                    text.push_str(&format!(
                        "State: {} ({}), {} new action(s). {} action(s) in a row with nothing new.\n",
                        o.key,
                        if o.new_state { "new" } else { "seen before" },
                        o.new_actions,
                        o.streak
                    ));
                    if o.stop {
                        text.push_str(&format!(
                            "STOP: role {role} is done ({} actions in a row found nothing new). Record what you could not reach (unreachable), then coverage, then the next role or agent_run finish.\n",
                            o.streak
                        ));
                    }
                    text.push_str(&format!("\nNext:\n{}\n{status}", next_lines(&next)));
                    Ok(rmcp::model::CallToolResult::success(vec![
                        rmcp::model::ContentBlock::text(text),
                    ]))
                })
            }
            "next" => {
                if let Err(e) = need_role() {
                    return fail(e);
                }
                match Frontier::load(&path) {
                    Ok(f) => {
                        let n = f.next(&role, a.count.unwrap_or(5).clamp(1, 50));
                        if n.is_empty() {
                            return ok_text(format!(
                                "Nothing left to try for {role}{}.\n{}",
                                if f.roles.contains_key(&role) {
                                    ""
                                } else {
                                    " (not observed yet: open its first page and observe)"
                                },
                                f.status()
                            ));
                        }
                        ok_text(format!("{UNTRUSTED}\n{}", next_lines(&n)))
                    }
                    Err(e) => fail(format!("{e:#}")),
                }
            }
            "skip" => {
                if let Err(e) = need_role() {
                    return fail(e);
                }
                let (Some(id), Some(reason)) = (a.id.as_deref(), a.reason.as_deref()) else {
                    return fail("skip needs id and reason");
                };
                match with_frontier(&path, |f| f.skip(&role, id, reason)) {
                    Ok(()) => ok_text(format!("Skipped {id}: {reason}")),
                    Err(e) => fail(format!("{e:#}")),
                }
            }
            "unreachable" => {
                if let Err(e) = need_role() {
                    return fail(e);
                }
                let (Some(item), Some(reason)) = (a.item.as_deref(), a.reason.as_deref()) else {
                    return fail(
                        "unreachable needs item and reason (missing data, missing role...)",
                    );
                };
                match with_frontier(&path, |f| {
                    f.unreachable(&role, item, reason);
                    Ok(())
                }) {
                    Ok(()) => ok_text(format!(
                        "Recorded: {item} could not be reached as {role}: {reason}"
                    )),
                    Err(e) => fail(format!("{e:#}")),
                }
            }
            "status" => match Frontier::load(&path) {
                Ok(f) => ok_text(format!("{label}\n{}", f.status())),
                Err(e) => fail(format!("{e:#}")),
            },
            "coverage" => {
                let r = Frontier::load(&path).and_then(|f| self.write_coverage(&dir, &f));
                match r {
                    Ok(t) => ok_text(t),
                    Err(e) => fail(format!("{e:#}")),
                }
            }
            other => fail(format!(
                "action {other}: use observe, next, skip, unreachable, status or coverage"
            )),
        }
    }

    #[tool(
        name = "http_replay",
        description = "ACTIVE, test environments only (needs --allow-active-checks to send). list: the document, XHR and fetch requests this page sent, numbered. send: take one (#3), change its method, URL, query parameters, headers, JSON or form body, or whose cookies it carries (page, none, or another role's browser_storage_state_save file), and send it again; redirects are not followed. Only to origins the browser may open; any method but GET, HEAD and OPTIONS needs allow_write (it may change data: use harmless test values). Returns status, key headers and the body with personal data masked, next to the original status. Requests that change data keep their headers (Cookie and Authorization are never kept); GET requests are sent with no headers but the cookies."
    )]
    pub(crate) async fn http_replay(&self, Parameters(a): Parameters<ReplayArgs>) -> ToolResult {
        match a.action.as_str() {
            "list" => with_tab!(self, |tab| {
                let all = replay::captured(&tab.observations());
                Ok(rmcp::model::CallToolResult::success(vec![
                    rmcp::model::ContentBlock::text(replay::list(&all, a.filter.as_deref())),
                ]))
            }),
            "send" => {
                if let Err(e) = pneumatic::access::gate(self.cfg.allow_active) {
                    return fail(e);
                }
                let Some(which) = a.request.clone() else {
                    return fail("send needs request: #n from http_replay list");
                };
                with_tab!(self, |tab| {
                    let all = replay::captured(&tab.observations());
                    let Some(c) = replay::pick(&all, &which) else {
                        anyhow::bail!(
                            "no request {which} on this page: http_replay list shows them"
                        );
                    };
                    let target = replay::set_query(a.url.as_deref().unwrap_or(&c.url), &a.query)?;
                    if let Err(r) = self.allowed(&target) {
                        return Ok(r);
                    }
                    let method = a
                        .method
                        .clone()
                        .unwrap_or(c.method.clone())
                        .to_ascii_uppercase();
                    if replay::is_write(&method) && !a.allow_write.unwrap_or(false) {
                        anyhow::bail!(
                            "{method} may change data: pass allow_write: true, with harmless test values"
                        );
                    }
                    let source = a.cookies.clone().unwrap_or_else(|| "page".into());
                    let cookies = match source.as_str() {
                        "none" => None,
                        "page" => {
                            replay::cookie_header(&tab.storage_state().await?.cookies, &target)
                        }
                        file => {
                            let st = pneumatic::storage_state::StorageState::load(Path::new(file))?;
                            replay::cookie_header(&st.cookies, &target)
                        }
                    };
                    let out = replay::build(
                        c,
                        Some(&method),
                        a.url.as_deref(),
                        &a.query,
                        &a.headers,
                        a.body.as_deref(),
                        &a.json_set,
                        &a.form_set,
                        cookies,
                    )?;
                    let ans = replay::send(&out, self.cfg.launch.ignore_https_errors).await?;
                    let changed = describe_changes(&a, &source);
                    let body = super::mask_for_report(&ans.body);
                    let shown: String = body.chars().take(2000).collect();
                    let mut text = format!(
                        "{UNTRUSTED}\n{} {} -> {} ({} ms, {} bytes)\nOriginal #{}: {} {} -> {}\nChanged: {}\n",
                        out.method,
                        super::shown_url(&out.url),
                        ans.status,
                        ans.ms,
                        ans.length,
                        c.n,
                        c.method,
                        super::shown_url(&c.url),
                        c.status,
                        changed
                    );
                    for (k, v) in &ans.headers {
                        text.push_str(&format!("{k}: {}\n", super::mask_for_report(v)));
                    }
                    if (200..300).contains(&ans.status) && source != "page" {
                        text.push_str("\nThe changed request was accepted. Before calling it a finding, check the body is the protected data and not a sign-in page or a generic answer, then reproduce it.\n");
                    }
                    text.push_str(&format!(
                        "\nBody{} (personal data masked):\n{shown}",
                        if body.chars().count() > 2000 {
                            ", first 2000 characters"
                        } else {
                            ""
                        }
                    ));
                    // the run keeps every replay, for steps to reproduce
                    if let Ok(g) = ACTIVE.lock()
                        && let Some(run) = g.as_ref()
                    {
                        let line = serde_json::json!({
                            "from": format!("#{}", c.n), "method": out.method,
                            "url": super::shown_url(&out.url), "changed": changed,
                            "status": ans.status, "length": ans.length,
                            "original_status": c.status,
                        });
                        let _ = append_line(&run.dir.join("replays.jsonl"), &line);
                    }
                    Ok(rmcp::model::CallToolResult::success(vec![
                        rmcp::model::ContentBlock::text(text),
                    ]))
                })
            }
            other => fail(format!("action {other}: use list or send")),
        }
    }

    #[tool(
        name = "finding_log",
        description = "Findings of a pen-test or adversary run, kept in the run folder. add records a candidate with steps to reproduce, expected and actual, and the agent that found it. A different agent then reproduces it from the steps and calls confirm (or reject when it does not reproduce): the agent that found a finding cannot confirm it. Only confirmed findings are reported: export (and agent_run finish) writes findings.sarif with the steps in each result, and findings.md, which lists the rest as not reproduced."
    )]
    pub(crate) async fn finding_log(&self, Parameters(a): Parameters<FindingArgs>) -> ToolResult {
        let (dir, label) = match self.resolve_run(a.run.as_deref(), None) {
            Ok(v) => v,
            Err(e) => return fail(format!("{e:#}")),
        };
        let path = dir.join("findings.json");
        let r: Result<String> = (|| {
            let _g = FILES
                .lock()
                .map_err(|_| anyhow::anyhow!("file lock poisoned"))?;
            let mut fd: Findings = read_json(&path)?;
            let text = match a.action.as_str() {
                "add" => {
                    let id = fd.add(FindingRec {
                        title: a.title.clone().unwrap_or_default(),
                        severity: a.severity.clone().unwrap_or_else(|| "medium".into()),
                        category: a.category.clone().unwrap_or_default(),
                        url: a.url.clone().unwrap_or_default(),
                        steps: a.steps.clone(),
                        expected: a.expected.clone().unwrap_or_default(),
                        actual: a.actual.clone().unwrap_or_default(),
                        evidence: a.evidence.clone(),
                        reported_by: a.agent.clone().unwrap_or_default(),
                        ..Default::default()
                    })?;
                    write_json(&path, &fd)?;
                    format!(
                        "{label}: {id} recorded as a candidate. It is reported only once a different agent reproduces it (finding_log confirm)."
                    )
                }
                "confirm" | "reject" => {
                    let id = a.id.as_deref().context("give the finding's id")?;
                    fd.check(
                        id,
                        a.agent.as_deref().unwrap_or(""),
                        a.action == "confirm",
                        a.notes.as_deref().unwrap_or(""),
                        a.evidence.clone(),
                    )?;
                    write_json(&path, &fd)?;
                    format!(
                        "{label}: {id} {}",
                        if a.action == "confirm" {
                            "confirmed"
                        } else {
                            "marked not reproduced"
                        }
                    )
                }
                "list" => format!("{label}\n{}", fd.list()),
                "export" => {
                    fd.sarif().write(dir.join("findings.sarif"))?;
                    std::fs::write(dir.join("findings.md"), fd.markdown())?;
                    let c = fd
                        .findings
                        .iter()
                        .filter(|f| f.status == "confirmed")
                        .count();
                    format!(
                        "{c} reproduced finding(s) in {}; {} not reported (see findings.md)",
                        plain_path(&dir.join("findings.sarif")),
                        fd.findings.len() - c
                    )
                }
                other => anyhow::bail!("action {other}: use add, confirm, reject, list or export"),
            };
            Ok(text)
        })();
        match r {
            Ok(t) => ok_text(t),
            Err(e) => fail(format!("{e:#}")),
        }
    }

    #[tool(
        name = "browser_route",
        description = "Fake the server's answers in this browser only, to see empty and error states: add answers requests matching pattern (a glob like **/api/patients*, re:<regex>, or a URL) with a status and a JSON or text body, or fails them like a lost connection (abort: offline in the middle of a save). remove takes a pattern's routes away; clear removes them all. Nothing reaches or changes the server. Reload or repeat the action after adding a route."
    )]
    pub(crate) async fn browser_route(&self, Parameters(a): Parameters<RouteArgs>) -> ToolResult {
        with_tab!(self, |tab| {
            let text = match a.action.as_str() {
                "add" => {
                    let pattern = a.pattern.as_deref().context("add needs pattern")?;
                    let mut r = pneumatic::route::Route::new(pattern)?;
                    if let Some(m) = a.method.as_deref() {
                        r = r.method(m);
                    }
                    if let Some(n) = a.times {
                        r = r.times(n);
                    }
                    let status = a.status.unwrap_or(200);
                    let what = if a.abort.unwrap_or(false) {
                        r = r.abort();
                        "fail as a network error".to_string()
                    } else if let Some(j) = &a.json {
                        r = r.fulfill_json(status, j);
                        format!("answer {status} with JSON")
                    } else {
                        let ct = a.content_type.as_deref().unwrap_or("text/plain");
                        r = r.fulfill(status, ct, a.body.clone().unwrap_or_default().into_bytes());
                        format!("answer {status} ({ct})")
                    };
                    tab.route(r).await?;
                    format!(
                        "Requests matching {pattern} now {what}. Reload or repeat the action to see it."
                    )
                }
                "remove" => {
                    let pattern = a.pattern.as_deref().context("remove needs pattern")?;
                    let n = tab.unroute(pattern).await?;
                    format!("Removed {n} route(s) for {pattern}")
                }
                "clear" => {
                    tab.unroute_all().await?;
                    "All routes removed: requests reach the server again".to_string()
                }
                other => anyhow::bail!("action {other}: use add, remove or clear"),
            };
            Ok(rmcp::model::CallToolResult::success(vec![
                rmcp::model::ContentBlock::text(text),
            ]))
        })
    }
}

/// The page's features (personal data masked) and its dialog and grids.
async fn read_state(tab: &Tab) -> Result<(pneumatic::features::PageFeatures, PageExtras)> {
    let page = pneumatic::features::capture(tab).await?;
    let mut map = pneumatic::features::FeatureMap::new("");
    let path = page.path.clone();
    map.add_page(page);
    map.mask(Scanner::default_ref());
    let page = map.pages.remove(&path).unwrap_or_default();
    let extras: PageExtras =
        serde_json::from_value(tab.evaluate(explore::EXTRAS_JS).await?).unwrap_or_default();
    let mut extras = extras;
    extras.dialog = Scanner::default_ref().mask_text(&extras.dialog);
    Ok((page, extras))
}

fn with_frontier<T>(path: &Path, f: impl FnOnce(&mut Frontier) -> Result<T>) -> Result<T> {
    let _g = FILES
        .lock()
        .map_err(|_| anyhow::anyhow!("file lock poisoned"))?;
    let mut fr = Frontier::load(path)?;
    let out = f(&mut fr)?;
    fr.save(path)?;
    Ok(out)
}

fn next_lines(n: &[explore::Next]) -> String {
    if n.is_empty() {
        return "(nothing untried)".into();
    }
    n.iter()
        .map(|x| {
            let mut s = format!("{} [{}] {}", x.action.id, x.action.kind, x.action.target);
            if !x.action.selector.is_empty() {
                s.push_str(&format!(" -> {}", x.action.selector));
            }
            if !x.here {
                s.push_str(&format!(
                    "  (on {}: {})",
                    x.state,
                    if x.via.is_empty() {
                        format!("open {}", x.url)
                    } else {
                        x.via.join(", then ")
                    }
                ));
            }
            s
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn describe_changes(a: &ReplayArgs, cookies: &str) -> String {
    let mut c = Vec::new();
    if let Some(m) = &a.method {
        c.push(format!("method {m}"));
    }
    if a.url.is_some() {
        c.push("URL".into());
    }
    for (k, v) in &a.query {
        c.push(match v {
            Some(v) => format!("query {k}={v}"),
            None => format!("query {k} removed"),
        });
    }
    for (k, v) in &a.headers {
        c.push(match v {
            Some(_) => format!("header {k} set"),
            None => format!("header {k} removed"),
        });
    }
    if a.body.is_some() {
        c.push("body replaced".into());
    }
    for k in a.json_set.keys() {
        c.push(format!("json {k}"));
    }
    for k in a.form_set.keys() {
        c.push(format!("form {k}"));
    }
    if cookies != "page" {
        let who = Path::new(cookies)
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| cookies.to_string());
        c.push(format!("cookies: {who}"));
    }
    if c.is_empty() {
        "nothing (sent as captured)".into()
    } else {
        c.join("; ")
    }
}

fn append_line(path: &Path, v: &Value) -> Result<()> {
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    writeln!(f, "{v}")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(status: &str) -> OutcomeItem {
        OutcomeItem {
            id: "x".into(),
            title: "t".into(),
            status: status.into(),
            ..Default::default()
        }
    }

    #[test]
    fn outcomes_use_the_one_status_list_with_evidence() {
        assert!(check_outcome(&[item("passed")]).is_empty());
        assert!(check_outcome(&[item("pass")])[0].contains("not one of"));
        assert!(check_outcome(&[item("failed")])[0].contains("needs detail"));
        let mut f = item("failed");
        f.detail = "500 on save".into();
        f.steps = vec!["click Save twice".into()];
        assert!(check_outcome(&[f]).is_empty());
        assert!(check_outcome(&[item("blocked")])[0].contains("reason"));
    }

    #[test]
    fn a_finding_is_reported_only_after_another_agent_reproduces_it() {
        let mut fd = Findings::default();
        let bad = FindingRec {
            title: "x".into(),
            severity: "high".into(),
            ..Default::default()
        };
        assert!(fd.add(bad).is_err());
        let id = fd
            .add(FindingRec {
                title: "Clerk reads a nurse-only record".into(),
                severity: "high".into(),
                category: "WSTG-ATHZ-04".into(),
                url: "https://app.test/api/records/18".into(),
                steps: vec!["Sign in as clerk".into(), "GET /api/records/18".into()],
                expected: "403".into(),
                actual: "200 with the record".into(),
                reported_by: "pentester".into(),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(id, "F1");
        assert!(fd.sarif().is_empty());
        assert!(fd.check("F1", "pentester", true, "again", vec![]).is_err());
        assert!(fd.check("F1", "reproducer", true, "", vec![]).is_err());
        fd.check(
            "f1",
            "reproducer",
            true,
            "same 200 from a fresh sign-in",
            vec![],
        )
        .unwrap();
        let s = fd.sarif();
        assert_eq!(s.len(), 1);
        let text = s.to_string_pretty();
        assert!(text.contains("Steps to reproduce") && text.contains("reproduced by reproducer"));
        assert!(fd.markdown().contains("## F1"));
        assert!(severity_of("critical").is_ok() && severity_of("huge").is_err());
    }

    #[test]
    fn budgets_stop_at_actions_or_minutes() {
        let mut r = RunFile {
            budget_actions: 2,
            budget_minutes: 1,
            ..Default::default()
        };
        assert!(r.over().is_none());
        r.actions_used = 2;
        assert!(r.over().unwrap().contains("action budget"));
        r.actions_used = 0;
        r.active_seconds = 60;
        assert!(r.over().unwrap().contains("time budget"));
        let send = serde_json::json!({"action": "send"});
        let list = serde_json::json!({"action": "list"});
        assert!(counts("browser_click", None) && !counts("browser_snapshot", None));
        assert!(
            counts("http_replay", send.as_object()) && !counts("http_replay", list.as_object())
        );
    }

    #[test]
    fn run_names_are_cleaned() {
        assert_eq!(clean_name(" nurse run/1 ").as_deref(), Some("nurse-run-1"));
        assert_eq!(clean_name("../.."), None);
    }
}
