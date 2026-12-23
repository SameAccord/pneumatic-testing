//! Test results as JUnit XML (for Azure DevOps `PublishTestResults@2`, Jenkins, GitLab) and a
//! self-contained HTML page with links to the traces of failed tests.
//!
//! Failure messages are passed through the sensitive-data scanner before they are written, so
//! an SSN or card number in an assertion message shows up masked in the report.
//!
//! Every result has one [`Status`], the single list of outcomes the reports, the runner and
//! telemetry use: `passed`, `flaky`, `healed`, `fixed`, `failed`, `error`, `known_issue`,
//! `quarantined`, `blocked`, `skipped`. [`Outcome`] stays the raw JUnit result it is derived
//! from.
//!
//! ```no_run
//! use pneumatic::report::{Outcome, TestResult, TestRun};
//! let mut run = TestRun::new("Smoke");
//! run.add(TestResult::passed("login", 1.2));
//! run.add(TestResult::failed("search", 3.4, "Timeout 30000ms waiting for `#record`")
//!     .with_trace("traces/search/index.html"));
//! run.write_junit("results/junit.xml")?;
//! run.write_html("results/report.html")?;
//! # anyhow::Ok(())
//! ```

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::diagnose::Diagnosis;
use crate::watchdog::TestUsage;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    Passed,
    Failed,
    /// An unexpected error rather than a failed check (JUnit `<error>`).
    Error,
    Skipped,
}

impl Outcome {
    pub fn label(self) -> &'static str {
        match self {
            Outcome::Passed => "passed",
            Outcome::Failed => "failed",
            Outcome::Error => "error",
            Outcome::Skipped => "skipped",
        }
    }
}

/// What a result means for the people reading the report: one status per test, derived from
/// its [`Outcome`] and what the runner knows about it ([`TestResult::status`]).
///
/// | status | outcome | means | fails the run |
/// |---|---|---|---|
/// | `passed` | passed | passed on the first try, nothing healed | no |
/// | `flaky` | passed | passed only on a retry | no |
/// | `healed` | passed | passed after self-healing replaced a selector | no |
/// | `fixed` | passed | a known issue's test passes again: close the ticket | no |
/// | `failed` | failed | a check failed | yes |
/// | `error` | error | the test broke (not a failed check) | yes |
/// | `known_issue` | failed/error | failed the way a known issue says it does | no |
/// | `quarantined` | failed/error | a parked flaky test failed | no |
/// | `blocked` | skipped | could not run: a precondition or the application was down | no |
/// | `skipped` | skipped | not run on purpose | no |
///
/// A failure that does not match its known issue's pattern stays `failed`, so a known issue
/// never hides a new bug.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Passed,
    Flaky,
    Healed,
    Fixed,
    Failed,
    Error,
    KnownIssue,
    Quarantined,
    Blocked,
    Skipped,
}

impl Status {
    pub const ALL: [Status; 10] = [
        Status::Passed,
        Status::Flaky,
        Status::Healed,
        Status::Fixed,
        Status::Failed,
        Status::Error,
        Status::KnownIssue,
        Status::Quarantined,
        Status::Blocked,
        Status::Skipped,
    ];

    /// `known_issue`: the name written in reports, JSON and telemetry.
    pub fn label(self) -> &'static str {
        match self {
            Status::Passed => "passed",
            Status::Flaky => "flaky",
            Status::Healed => "healed",
            Status::Fixed => "fixed",
            Status::Failed => "failed",
            Status::Error => "error",
            Status::KnownIssue => "known_issue",
            Status::Quarantined => "quarantined",
            Status::Blocked => "blocked",
            Status::Skipped => "skipped",
        }
    }

    /// The short tag of the console line (`ok`, `FAIL`...).
    pub fn tag(self) -> &'static str {
        match self {
            Status::Passed => "ok",
            Status::Flaky => "flaky",
            Status::Healed => "heal",
            Status::Fixed => "FIXED",
            Status::Failed | Status::Error => "FAIL",
            Status::KnownIssue => "KNOWN",
            Status::Quarantined => "PARK",
            Status::Blocked => "BLOCK",
            Status::Skipped => "skip",
        }
    }

    /// Whether a result with this status fails the run.
    pub fn fails_run(self) -> bool {
        matches!(self, Status::Failed | Status::Error)
    }

    /// Passed in some way (the check held).
    pub fn is_pass(self) -> bool {
        matches!(
            self,
            Status::Passed | Status::Flaky | Status::Healed | Status::Fixed
        )
    }

    /// Order in reports: what needs a person first.
    pub fn rank(self) -> u8 {
        match self {
            Status::Error => 0,
            Status::Failed => 1,
            Status::Fixed => 2,
            Status::Blocked => 3,
            Status::KnownIssue => 4,
            Status::Quarantined => 5,
            Status::Healed => 6,
            Status::Flaky => 7,
            Status::Passed => 8,
            Status::Skipped => 9,
        }
    }

    pub fn parse(s: &str) -> Option<Status> {
        Status::ALL.into_iter().find(|st| st.label() == s)
    }
}

impl std::fmt::Display for Status {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.label())
    }
}

/// The known issue a result was matched to (see [`crate::known_issues`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnownIssueMark {
    /// The ticket that tracks it: `PNE-123`.
    pub ticket: String,
    /// One line on what is wrong.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub summary: String,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestResult {
    pub name: String,
    /// Group shown by CI ("classname" in JUnit). Defaults to the run name.
    pub classname: Option<String>,
    pub duration_s: f64,
    pub outcome: Outcome,
    pub message: String,
    /// Longer detail: a stack, the last page state.
    pub details: String,
    /// Path to the test's trace (`index.html` of the trace folder), relative to the report
    /// or absolute.
    pub trace: Option<String>,
    pub screenshot: Option<String>,
    pub usage: Option<TestUsage>,
    /// 1 for a first-try result; more when retried.
    pub attempts: u32,
    /// Extra lines shown with the result: security findings, annotations.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    /// Why it timed out, when it did (see [`crate::diagnose`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<Diagnosis>,
    /// Requirement IDs this test covers (`REQ-12`), and external test-case IDs with a prefix
    /// (`ado:1234`, `xray:PROJ-12`, `testrail:C345`); see docs/validation-evidence.md.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requirements: Vec<String>,
    /// Named steps of the last attempt, in the order they started (Playwright's `test.step`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<StepRecord>,
    /// Why a failing test is quarantined (known flaky, parked): it is reported, but it does
    /// not fail the run. JUnit shows it as skipped with this reason; the HTML report as
    /// "quarantined".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quarantined: Option<String>,
    /// The known issue this result matched: a failure of it does not fail the run, and a pass
    /// means it is fixed (see [`Status`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub known_issue: Option<KnownIssueMark>,
    /// Selectors self-healing replaced in the last attempt.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub healed: u32,
    /// Why the test could not run (the application was down, a precondition failed). Set
    /// only on a skipped result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked: Option<String>,
}

/// One named step of a test: `t.step("Sign in", async { ... })` in `pneumatic_test`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StepRecord {
    pub title: String,
    /// 0 for a top-level step, 1 for a step inside it...
    #[serde(default)]
    pub depth: u32,
    /// Seconds from the start of the attempt.
    #[serde(default)]
    pub start_s: f64,
    pub duration_s: f64,
    pub passed: bool,
    /// The error (first line) when the step failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// A failed soft assertion: the test went on and failed at the end.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub soft: bool,
}

impl TestResult {
    pub fn new(name: &str, outcome: Outcome, duration_s: f64) -> Self {
        Self {
            name: name.to_string(),
            classname: None,
            duration_s,
            outcome,
            message: String::new(),
            details: String::new(),
            trace: None,
            screenshot: None,
            usage: None,
            attempts: 1,
            notes: Vec::new(),
            cause: None,
            steps: Vec::new(),
            requirements: Vec::new(),
            quarantined: None,
            known_issue: None,
            healed: 0,
            blocked: None,
        }
    }
    /// What this result means: see [`Status`].
    pub fn status(&self) -> Status {
        match self.outcome {
            Outcome::Skipped if self.blocked.is_some() => Status::Blocked,
            Outcome::Skipped => Status::Skipped,
            Outcome::Failed | Outcome::Error if self.known_issue.is_some() => Status::KnownIssue,
            Outcome::Failed | Outcome::Error if self.quarantined.is_some() => Status::Quarantined,
            Outcome::Failed => Status::Failed,
            Outcome::Error => Status::Error,
            Outcome::Passed if self.known_issue.is_some() => Status::Fixed,
            Outcome::Passed if self.healed > 0 => Status::Healed,
            Outcome::Passed if self.attempts > 1 => Status::Flaky,
            Outcome::Passed => Status::Passed,
        }
    }
    /// Whether this result fails the run: failed or errored, and neither a known issue nor
    /// quarantined.
    pub fn fails_run(&self) -> bool {
        self.status().fails_run()
    }
    /// A test that could not run: skipped, with the reason (shown as `blocked`).
    pub fn blocked(name: &str, reason: &str) -> Self {
        Self {
            message: reason.to_string(),
            blocked: Some(reason.to_string()),
            ..Self::new(name, Outcome::Skipped, 0.0)
        }
    }
    /// Mark this result as matching a known issue (see [`Status::KnownIssue`] and
    /// [`Status::Fixed`]).
    pub fn with_known_issue(mut self, ticket: &str, summary: &str) -> Self {
        self.known_issue = Some(KnownIssueMark {
            ticket: ticket.to_string(),
            summary: summary.to_string(),
        });
        self
    }
    /// Record how many selectors self-healing replaced.
    pub fn with_healed(mut self, n: u32) -> Self {
        self.healed = n;
        self
    }
    /// Park a failure of a known flaky test: still reported, no longer failing the run.
    pub fn with_quarantine(mut self, reason: &str) -> Self {
        self.quarantined = Some(reason.to_string());
        self
    }
    pub fn passed(name: &str, duration_s: f64) -> Self {
        Self::new(name, Outcome::Passed, duration_s)
    }
    pub fn failed(name: &str, duration_s: f64, message: &str) -> Self {
        Self {
            message: message.to_string(),
            ..Self::new(name, Outcome::Failed, duration_s)
        }
    }
    pub fn error(name: &str, duration_s: f64, message: &str) -> Self {
        Self {
            message: message.to_string(),
            ..Self::new(name, Outcome::Error, duration_s)
        }
    }
    pub fn skipped(name: &str, reason: &str) -> Self {
        Self {
            message: reason.to_string(),
            ..Self::new(name, Outcome::Skipped, 0.0)
        }
    }
    pub fn with_trace(mut self, path: &str) -> Self {
        self.trace = Some(path.to_string());
        self
    }
    pub fn with_screenshot(mut self, path: &str) -> Self {
        self.screenshot = Some(path.to_string());
        self
    }
    pub fn with_usage(mut self, u: TestUsage) -> Self {
        self.usage = Some(u);
        self
    }
    pub fn with_details(mut self, d: &str) -> Self {
        self.details = d.to_string();
        self
    }
    pub fn with_classname(mut self, c: &str) -> Self {
        self.classname = Some(c.to_string());
        self
    }
    pub fn with_attempts(mut self, n: u32) -> Self {
        self.attempts = n;
        self
    }
    pub fn with_note(mut self, n: &str) -> Self {
        self.notes.push(n.to_string());
        self
    }
    /// Attach a timeout diagnosis (shown in the JUnit output and the HTML report).
    pub fn with_cause(mut self, d: Diagnosis) -> Self {
        self.cause = Some(d);
        self
    }
    pub fn with_steps(mut self, steps: Vec<StepRecord>) -> Self {
        self.steps = steps;
        self
    }
    /// Requirement IDs (and prefixed external test-case IDs) this test covers.
    pub fn with_requirements<S: AsRef<str>>(mut self, ids: &[S]) -> Self {
        for id in ids {
            let id = id.as_ref().trim();
            if !id.is_empty() && !self.requirements.iter().any(|r| r == id) {
                self.requirements.push(id.to_string());
            }
        }
        self
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Counts {
    pub tests: usize,
    pub passed: usize,
    pub failed: usize,
    pub errors: usize,
    pub skipped: usize,
    /// Passed only after a retry.
    pub flaky: usize,
    /// Failed or errored while quarantined (not in `failed` or `errors`).
    pub quarantined: usize,
    /// Failed the way a known issue says (not in `failed` or `errors`).
    #[serde(default)]
    pub known_issues: usize,
    /// Known issues whose test passed (also in `passed`).
    #[serde(default)]
    pub fixed: usize,
    /// Passed after self-healing (also in `passed`).
    #[serde(default)]
    pub healed: usize,
    /// Could not run (not in `skipped`).
    #[serde(default)]
    pub blocked: usize,
    /// Results by [`Status`] label: each result counted once.
    #[serde(default)]
    pub by_status: BTreeMap<String, usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestRun {
    pub name: String,
    /// RFC 3339 start time.
    pub timestamp: String,
    pub hostname: String,
    pub results: Vec<TestResult>,
    /// Extra key/values shown in the report and written as JUnit `<properties>`.
    pub properties: Vec<(String, String)>,
    /// Where and how the run happened: `browser`, `browser_version`, `base_url`, `host`,
    /// `user`, `project`, `started_at`, `pneumatic_version`. Shown in the reports and recorded
    /// in evidence packages.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub environment: BTreeMap<String, String>,
}

impl TestRun {
    pub fn new(name: &str) -> Self {
        Self {
            name: name.to_string(),
            timestamp: rfc3339_now(),
            hostname: hostname(),
            results: Vec::new(),
            properties: Vec::new(),
            environment: BTreeMap::new(),
        }
    }

    pub fn add(&mut self, r: TestResult) {
        self.results.push(r);
    }

    pub fn property(&mut self, k: &str, v: &str) {
        self.properties.push((k.to_string(), v.to_string()));
    }

    pub fn counts(&self) -> Counts {
        let mut c = Counts {
            tests: self.results.len(),
            ..Default::default()
        };
        for r in &self.results {
            let st = r.status();
            *c.by_status.entry(st.label().to_string()).or_default() += 1;
            match st {
                Status::Passed | Status::Flaky | Status::Healed | Status::Fixed => {
                    c.passed += 1;
                    if r.attempts > 1 {
                        c.flaky += 1;
                    }
                    if st == Status::Fixed {
                        c.fixed += 1;
                    }
                    if r.healed > 0 {
                        c.healed += 1;
                    }
                }
                Status::KnownIssue => c.known_issues += 1,
                Status::Quarantined => c.quarantined += 1,
                Status::Failed => c.failed += 1,
                Status::Error => c.errors += 1,
                Status::Blocked => c.blocked += 1,
                Status::Skipped => c.skipped += 1,
            }
        }
        c
    }

    /// One line for the console: `12 passed, 1 failed, 2 known issue, 1 fixed` (only the
    /// statuses present, in report order).
    pub fn status_line(&self) -> String {
        let c = self.counts();
        let mut sts: Vec<Status> = Status::ALL
            .into_iter()
            .filter(|s| c.by_status.get(s.label()).is_some_and(|n| *n > 0))
            .collect();
        sts.sort_by_key(|s| s.rank());
        if sts.is_empty() {
            return "no tests".into();
        }
        sts.iter()
            .map(|s| format!("{} {}", c.by_status[s.label()], s.label().replace('_', " ")))
            .collect::<Vec<_>>()
            .join(", ")
    }

    pub fn duration_s(&self) -> f64 {
        self.results.iter().map(|r| r.duration_s).sum()
    }

    fn masked(&self, s: &str) -> String {
        crate::sensitive::mask_for_report(s)
    }

    /// How many failed tests each kind of timeout cause explains, most first: `low_memory 3,
    /// element_missing 1` (by each test's first cause). Empty when no test has a diagnosis.
    pub fn timeout_causes(&self) -> String {
        let mut counts: Vec<(String, usize)> = Vec::new();
        for r in &self.results {
            if r.outcome == Outcome::Passed {
                continue;
            }
            if let Some(d) = &r.cause {
                let k = d.kinds().split(',').next().unwrap_or("unknown").to_string();
                match counts.iter_mut().find(|(n, _)| *n == k) {
                    Some((_, c)) => *c += 1,
                    None => counts.push((k, 1)),
                }
            }
        }
        counts.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        counts
            .iter()
            .map(|(k, c)| format!("{k} {c}"))
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// JUnit XML in the shape Azure DevOps, Jenkins and GitLab read.
    pub fn junit_xml(&self) -> String {
        let c = self.counts();
        // everything written as <skipped>: skipped, blocked, known issues and quarantined
        let skipped = c.skipped + c.blocked + c.known_issues + c.quarantined;
        let mut x = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
        let _ = writeln!(
            x,
            "<testsuites name=\"{}\" tests=\"{}\" failures=\"{}\" errors=\"{}\" skipped=\"{}\" time=\"{:.3}\">",
            xml(&self.name),
            c.tests,
            c.failed,
            c.errors,
            skipped,
            self.duration_s()
        );
        let _ = writeln!(
            x,
            "  <testsuite name=\"{}\" tests=\"{}\" failures=\"{}\" errors=\"{}\" skipped=\"{}\" time=\"{:.3}\" timestamp=\"{}\" hostname=\"{}\">",
            xml(&self.name),
            c.tests,
            c.failed,
            c.errors,
            skipped,
            self.duration_s(),
            xml(&self.timestamp),
            xml(&self.hostname)
        );
        let causes = self.timeout_causes();
        let mut props = self.properties.clone();
        for (k, v) in &self.environment {
            if !props.iter().any(|(pk, _)| pk == k) {
                props.push((k.clone(), v.clone()));
            }
        }
        if !causes.is_empty() {
            props.push(("timeout_causes".into(), causes));
        }
        if !props.is_empty() {
            x.push_str("    <properties>\n");
            for (k, v) in &props {
                let _ = writeln!(
                    x,
                    "      <property name=\"{}\" value=\"{}\"/>",
                    xml(k),
                    xml(&self.masked(v))
                );
            }
            x.push_str("    </properties>\n");
        }
        for r in &self.results {
            let class = r.classname.as_deref().unwrap_or(&self.name);
            let _ = write!(
                x,
                "    <testcase name=\"{}\" classname=\"{}\" time=\"{:.3}\"",
                xml(&r.name),
                xml(class),
                r.duration_s
            );
            let mut out = Vec::new();
            if let Some(t) = &r.trace {
                out.push(format!("trace: {t}"));
            }
            if let Some(s) = &r.screenshot {
                out.push(format!("screenshot: {s}"));
            }
            if let Some(u) = &r.usage {
                out.push(format!("resources: {}", u.summary()));
            }
            if r.attempts > 1 {
                out.push(format!("attempts: {}", r.attempts));
            }
            for n in &r.notes {
                out.push(self.masked(n));
            }
            if !r.steps.is_empty() {
                out.push("steps:".into());
                out.extend(r.steps.iter().map(|s| self.masked(&step_line(s))));
            }
            if let Some(d) = &r.cause
                && r.outcome != Outcome::Passed
            {
                out.push(format!("timeout cause ({}):", d.kinds()));
                out.push(self.masked(&d.details()));
            }
            let msg = self.masked(&r.message);
            let details = self.masked(&r.details);
            let status = r.status();
            if !matches!(status, Status::Passed | Status::Skipped) {
                out.insert(0, format!("status: {status}"));
            }
            if status == Status::Fixed
                && let Some(k) = &r.known_issue
            {
                out.insert(
                    1,
                    format!(
                        "known issue {} no longer fails: close it and remove its entry",
                        self.masked(&k.ticket)
                    ),
                );
            }
            let body = match r.outcome {
                Outcome::Passed => String::new(),
                Outcome::Skipped if r.blocked.is_some() => {
                    let why = self.masked(r.blocked.as_deref().unwrap_or(""));
                    format!(
                        "      <skipped message=\"{}\"/>\n",
                        xml(&format!("blocked: {why}"))
                    )
                }
                Outcome::Skipped => format!("      <skipped message=\"{}\"/>\n", xml(&msg)),
                Outcome::Failed | Outcome::Error if r.known_issue.is_some() => {
                    // a known issue failing the way its entry says: shown, not failing the build
                    let k = r.known_issue.as_ref().expect("checked");
                    out.insert(1, format!("known issue failure: {msg}"));
                    let mut why = format!("known issue {}", self.masked(&k.ticket));
                    if !k.summary.is_empty() {
                        why.push_str(": ");
                        why.push_str(&self.masked(&k.summary));
                    }
                    format!("      <skipped message=\"{}\"/>\n", xml(&why))
                }
                Outcome::Failed | Outcome::Error if r.quarantined.is_some() => {
                    // a parked flaky test: CI shows it, but it does not fail the build
                    let why = self.masked(r.quarantined.as_deref().unwrap_or(""));
                    out.insert(1, format!("quarantined failure: {msg}"));
                    format!(
                        "      <skipped message=\"{}\"/>\n",
                        xml(&format!("quarantined: {why}"))
                    )
                }
                Outcome::Failed | Outcome::Error => {
                    let tag = if r.outcome == Outcome::Failed {
                        "failure"
                    } else {
                        "error"
                    };
                    let text = if details.is_empty() { &msg } else { &details };
                    format!(
                        "      <{tag} message=\"{}\" type=\"{}\">{}</{tag}>\n",
                        xml(first_line(&msg)),
                        r.outcome.label(),
                        xml(text)
                    )
                }
            };
            let reqs = junit_requirement_properties(&r.requirements);
            if body.is_empty() && out.is_empty() && reqs.is_empty() {
                x.push_str("/>\n");
                continue;
            }
            x.push_str(">\n");
            x.push_str(&reqs);
            x.push_str(&body);
            if !out.is_empty() {
                let _ = writeln!(x, "      <system-out>{}</system-out>", xml(&out.join("\n")));
            }
            x.push_str("    </testcase>\n");
        }
        x.push_str("  </testsuite>\n</testsuites>\n");
        x
    }

    pub fn write_junit(&self, path: impl AsRef<Path>) -> Result<()> {
        write(path.as_ref(), &self.junit_xml())
    }

    /// A single HTML page: summary, one row per test, failures first, with links to traces
    /// and screenshots. Links are written as given, so pass paths relative to the report.
    pub fn html(&self) -> String {
        let c = self.counts();
        let peak = self
            .results
            .iter()
            .filter_map(|r| r.usage.as_ref())
            .map(|u| u.peak_total_mb)
            .fold(0.0f64, f64::max);
        let mut rows: Vec<&TestResult> = self.results.iter().collect();
        rows.sort_by_key(|r| r.status().rank());
        // tiles for the statuses that only some runs have
        let mut extra = String::new();
        for (n, class, label) in [
            (
                c.known_issues,
                "known_issue",
                "known issues (not failing the run)",
            ),
            (c.fixed, "fixed", "known issues now passing: close them"),
            (c.healed, "healed", "passed after self-healing"),
            (c.blocked, "blocked", "blocked (could not run)"),
        ] {
            if n > 0 {
                let _ = writeln!(
                    extra,
                    "<div class=\"tile\"><b class=\"{class}\">{n}</b><span>{label}</span></div>"
                );
            }
        }
        let mut h = String::new();
        let _ = write!(
            h,
            r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><title>{title}</title>
<meta name="viewport" content="width=device-width, initial-scale=1">
<style>
body{{font:14px/1.45 system-ui,Segoe UI,sans-serif;margin:24px;color:#1d1d1f;background:#fafafa}}
h1{{font-size:20px;margin:0 0 4px}} .sub{{color:#666;margin-bottom:16px}}
.tiles{{display:flex;gap:10px;flex-wrap:wrap;margin-bottom:18px}}
.tile{{background:#fff;border:1px solid #e3e3e3;border-radius:8px;padding:10px 14px;min-width:90px}}
.tile b{{display:block;font-size:20px}} .tile span{{color:#666;font-size:12px}}
table{{border-collapse:collapse;width:100%;background:#fff;border:1px solid #e3e3e3}}
th,td{{text-align:left;padding:7px 10px;border-bottom:1px solid #eee;vertical-align:top}}
th{{background:#f3f3f3;font-weight:600;font-size:12px;color:#444}}
.passed,.flaky,.healed{{color:#1a7f37}} .failed,.error{{color:#cf222e;font-weight:600}} .skipped{{color:#8a6d00}} .quarantined,.known_issue{{color:#8250df;font-weight:600}}
.fixed{{color:#0969da;font-weight:600}} .blocked{{color:#bc4c00;font-weight:600}}
.msg{{white-space:pre-wrap;font-family:ui-monospace,Consolas,monospace;font-size:12px;color:#444;margin-top:4px}}
.num{{text-align:right;white-space:nowrap}} a{{color:#0969da}} .req{{color:#555;font-size:12px}}
.step.bad{{color:#cf222e}} summary{{cursor:pointer;color:#555;font-size:12px}}
</style></head><body>
<h1>{title}</h1>
<div class="sub">{ts} on {host}. Total test time {dur:.1} s.</div>
<div class="tiles">
<div class="tile"><b>{tests}</b><span>tests</span></div>
<div class="tile"><b class="passed">{passed}</b><span>passed</span></div>
<div class="tile"><b class="failed">{failed}</b><span>failed or errored</span></div>
<div class="tile"><b>{skipped}</b><span>skipped</span></div>
<div class="tile"><b>{flaky}</b><span>passed on retry</span></div>
<div class="tile"><b class="quarantined">{quarantined}</b><span>quarantined (not failing the run)</span></div>
{extra}<div class="tile"><b>{peak}</b><span>peak memory (MB)</span></div>
</div>
"#,
            title = html(&self.name),
            ts = html(&self.timestamp),
            host = html(&self.hostname),
            dur = self.duration_s(),
            tests = c.tests,
            passed = c.passed,
            failed = c.failed + c.errors,
            skipped = c.skipped,
            flaky = c.flaky,
            quarantined = c.quarantined,
            peak = if peak > 0.0 {
                format!("{peak:.0}")
            } else {
                "n/a".into()
            },
        );
        let causes = self.timeout_causes();
        if !causes.is_empty() {
            let _ = writeln!(
                h,
                "<div class=\"sub\">Timeouts by likely cause: {}</div>",
                html(&causes)
            );
        }
        if !self.properties.is_empty() || !self.environment.is_empty() {
            h.push_str("<div class=\"sub\">");
            let props: Vec<String> = self
                .properties
                .iter()
                .map(|(k, v)| (k, v))
                .chain(self.environment.iter())
                .map(|(k, v)| format!("{}: {}", html(k), html(&self.masked(v))))
                .collect();
            h.push_str(&props.join(" &middot; "));
            h.push_str("</div>\n");
        }
        h.push_str("<table><thead><tr><th>Test</th><th>Result</th><th class=\"num\">Time</th><th class=\"num\">Peak MB</th><th class=\"num\">Browser CPU</th><th>Links</th></tr></thead><tbody>\n");
        for r in rows {
            let status = r.status();
            let class = status.label();
            let mut links = Vec::new();
            if let Some(t) = &r.trace {
                links.push(format!("<a href=\"{}\">trace</a>", attr_url(t)));
            }
            if let Some(s) = &r.screenshot {
                links.push(format!("<a href=\"{}\">screenshot</a>", attr_url(s)));
            }
            let (peak, cpu) = match &r.usage {
                Some(u) => (
                    format!("{:.0}", u.peak_total_mb),
                    format!("{:.2} s", u.browser_cpu_s),
                ),
                None => (String::new(), String::new()),
            };
            let retry = if r.attempts > 1 {
                format!(" (attempt {})", r.attempts)
            } else {
                String::new()
            };
            let mut msg = self.masked(&r.message);
            match (status, &r.known_issue) {
                (Status::KnownIssue, Some(k)) => {
                    let s = if k.summary.is_empty() {
                        String::new()
                    } else {
                        format!(": {}", self.masked(&k.summary))
                    };
                    msg = format!("known issue {}{s}\n{msg}", self.masked(&k.ticket));
                }
                (Status::Fixed, Some(k)) => {
                    msg = format!(
                        "known issue {} no longer fails: close it and remove its entry\n{msg}",
                        self.masked(&k.ticket)
                    );
                }
                _ => {}
            }
            if status == Status::Quarantined
                && let Some(q) = &r.quarantined
            {
                msg = format!("quarantined: {}\n{msg}", self.masked(q));
            }
            msg.truncate(msg.trim_end().len());
            for n in &r.notes {
                if !msg.is_empty() {
                    msg.push('\n');
                }
                msg.push_str(&self.masked(n));
            }
            let why = match &r.cause {
                Some(d) if r.outcome != Outcome::Passed => format!(
                    "<details><summary>Why it timed out: {}</summary><div class=\"msg\">{}</div></details>",
                    html(&self.masked(&d.summary())),
                    html(&self.masked(&d.details()))
                ),
                _ => String::new(),
            };
            let steps = if r.steps.is_empty() {
                String::new()
            } else {
                let failed = r.steps.iter().filter(|s| !s.passed).count();
                let lines: Vec<String> = r
                    .steps
                    .iter()
                    .map(|s| {
                        format!(
                            "<div class=\"{}\">{}</div>",
                            if s.passed { "step" } else { "step bad" },
                            html(&self.masked(&step_line(s)))
                        )
                    })
                    .collect();
                format!(
                    "<details{}><summary>{} step(s){}</summary><div class=\"msg\">{}</div></details>",
                    if failed > 0 { " open" } else { "" },
                    r.steps.len(),
                    if failed > 0 {
                        format!(", {failed} failed")
                    } else {
                        String::new()
                    },
                    lines.join("")
                )
            };
            let covers = if r.requirements.is_empty() {
                String::new()
            } else {
                format!(
                    "<div class=\"req\">Covers: {}</div>",
                    html(&r.requirements.join(", "))
                )
            };
            let _ = writeln!(
                h,
                "<tr><td>{}{covers}{}{steps}{why}</td><td class=\"{class}\">{class}{retry}</td><td class=\"num\">{:.2} s</td><td class=\"num\">{peak}</td><td class=\"num\">{cpu}</td><td>{}</td></tr>",
                html(&r.name),
                if msg.is_empty() {
                    String::new()
                } else {
                    format!("<div class=\"msg\">{}</div>", html(&msg))
                },
                r.duration_s,
                links.join(" ")
            );
        }
        h.push_str("</tbody></table>\n</body></html>\n");
        h
    }

    pub fn write_html(&self, path: impl AsRef<Path>) -> Result<()> {
        write(path.as_ref(), &self.html())
    }
}

fn write(path: &Path, s: &str) -> Result<()> {
    if let Some(d) = path.parent()
        && !d.as_os_str().is_empty()
    {
        std::fs::create_dir_all(d)?;
    }
    std::fs::write(path, s)?;
    Ok(())
}

/// `  ok   Sign in (0.42 s)` / `  FAIL Save the order (1.10 s): expect(...) failed`, indented by depth.
pub fn step_line(s: &StepRecord) -> String {
    let tag = match (s.passed, s.soft) {
        (true, _) => "ok  ",
        (false, true) => "SOFT",
        (false, false) => "FAIL",
    };
    let mut l = format!(
        "{}{tag} {} ({:.2} s)",
        "  ".repeat(s.depth as usize),
        s.title,
        s.duration_s
    );
    if let Some(e) = &s.error {
        l.push_str(": ");
        l.push_str(first_line(e));
    }
    l
}

/// `<properties>` for a test case: one `requirement` entry per plain requirement ID, plus the
/// `requirements` (comma list) and `test_key` entries Xray's JUnit import reads.
fn junit_requirement_properties(ids: &[String]) -> String {
    if ids.is_empty() {
        return String::new();
    }
    let mut x = String::from("      <properties>\n");
    let mut plain = Vec::new();
    for id in ids {
        match id.split_once(':') {
            Some((p, key)) if p.eq_ignore_ascii_case("xray") => {
                let _ = writeln!(
                    x,
                    "        <property name=\"test_key\" value=\"{}\"/>",
                    xml(key)
                );
            }
            Some((p, _)) if matches!(p.to_ascii_lowercase().as_str(), "ado" | "testrail") => {}
            _ => {
                let _ = writeln!(
                    x,
                    "        <property name=\"requirement\" value=\"{}\"/>",
                    xml(id)
                );
                plain.push(id.as_str());
            }
        }
    }
    if !plain.is_empty() {
        let _ = writeln!(
            x,
            "        <property name=\"requirements\" value=\"{}\"/>",
            xml(&plain.join(","))
        );
    }
    if x.ends_with("<properties>\n") {
        return String::new();
    }
    x.push_str("      </properties>\n");
    x
}

fn first_line(s: &str) -> &str {
    s.lines().next().unwrap_or("")
}

/// XML text/attribute escaping; drops characters XML 1.0 cannot hold (ANSI escapes etc.).
fn xml(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&apos;"),
            '\n' => o.push_str("&#10;"),
            '\r' => o.push_str("&#13;"),
            '\t' => o.push('\t'),
            c if (c as u32) < 0x20 || c == '\u{FFFE}' || c == '\u{FFFF}' => {}
            c => o.push(c),
        }
    }
    o
}

fn html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Only plain relative or http(s)/file links; anything else (javascript: ...) is dropped.
pub(crate) fn attr_url(u: &str) -> String {
    let lower = u.trim().to_ascii_lowercase();
    let scheme = lower.split_once(':').map(|x| x.0).unwrap_or("");
    let ok = !lower.contains(':')
        || matches!(scheme, "http" | "https" | "file")
        || (scheme.len() == 1 && scheme.chars().all(|c| c.is_ascii_alphabetic())); // C:\...
    if ok {
        html(&u.replace('\\', "/"))
    } else {
        "#".into()
    }
}

fn hostname() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .or_else(|| {
            std::fs::read_to_string("/etc/hostname")
                .ok()
                .map(|s| s.trim().to_string())
        })
        .unwrap_or_else(|| "localhost".into())
}

fn rfc3339_now() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // civil-from-days (Howard Hinnant)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quarantined_failures_are_shown_but_do_not_count() {
        let mut run = TestRun::new("suite");
        run.add(TestResult::passed("ok", 0.1));
        run.add(TestResult::failed("real", 0.2, "boom"));
        run.add(
            TestResult::failed("parked", 0.3, "timed out")
                .with_quarantine("known flaky, parked since 2026-12-17 (auto)"),
        );
        let c = run.counts();
        assert_eq!((c.passed, c.failed, c.quarantined), (1, 1, 1));
        assert!(!run.results[2].fails_run() && run.results[1].fails_run());
        let xml = run.junit_xml();
        assert!(
            xml.contains("<skipped message=\"quarantined: known flaky"),
            "{xml}"
        );
        assert!(xml.contains("quarantined failure: timed out"), "{xml}");
        let html = run.html();
        assert!(html.contains("quarantined (not failing the run)"));
        assert!(html.contains("class=\"quarantined\""), "row class");
    }

    #[test]
    fn every_result_has_one_status() {
        let mut flaky = TestResult::passed("flaky", 0.1);
        flaky.attempts = 2;
        let cases = [
            (TestResult::passed("p", 0.1), Status::Passed),
            (flaky.clone(), Status::Flaky),
            (flaky.clone().with_healed(1), Status::Healed),
            (
                TestResult::passed("f", 0.1).with_known_issue("PNE-1", ""),
                Status::Fixed,
            ),
            (TestResult::failed("x", 0.1, "boom"), Status::Failed),
            (TestResult::error("x", 0.1, "panic"), Status::Error),
            (
                TestResult::failed("k", 0.1, "boom").with_known_issue("PNE-1", ""),
                Status::KnownIssue,
            ),
            (
                TestResult::failed("q", 0.1, "boom").with_quarantine("flaky"),
                Status::Quarantined,
            ),
            (
                // a known issue outranks quarantine
                TestResult::failed("kq", 0.1, "boom")
                    .with_quarantine("flaky")
                    .with_known_issue("PNE-1", ""),
                Status::KnownIssue,
            ),
            (TestResult::blocked("b", "app down"), Status::Blocked),
            (TestResult::skipped("s", "not on Firefox"), Status::Skipped),
        ];
        for (r, want) in &cases {
            assert_eq!(r.status(), *want, "{}", r.name);
            assert_eq!(r.fails_run(), want.fails_run(), "{}", r.name);
            assert_eq!(Status::parse(want.label()), Some(*want));
        }
        assert_eq!(Status::KnownIssue.to_string(), "known_issue");
        let json = serde_json::to_string(&Status::KnownIssue).unwrap();
        assert_eq!(json, "\"known_issue\"");
    }

    #[test]
    fn known_issues_fixed_and_blocked_reach_the_reports() {
        let mut run = TestRun::new("suite");
        run.add(TestResult::passed("ok", 0.1));
        run.add(TestResult::failed("real", 0.2, "boom"));
        run.add(
            TestResult::failed("search", 0.3, "Timeout 3000ms")
                .with_known_issue("PNE-7", "search is slow on accents"),
        );
        run.add(TestResult::passed("login", 0.1).with_known_issue("PNE-8", ""));
        run.add(TestResult::blocked(
            "print",
            "health check failed: HTTP 503",
        ));
        run.add(TestResult::skipped("later", "not today"));
        let c = run.counts();
        assert_eq!(
            (
                c.passed,
                c.failed,
                c.known_issues,
                c.fixed,
                c.blocked,
                c.skipped
            ),
            (2, 1, 1, 1, 1, 1)
        );
        assert_eq!(c.by_status["known_issue"], 1);
        assert_eq!(c.by_status.values().sum::<usize>(), c.tests);
        assert_eq!(
            run.status_line(),
            "1 failed, 1 fixed, 1 blocked, 1 known issue, 1 passed, 1 skipped"
        );
        let failing: Vec<&str> = run
            .results
            .iter()
            .filter(|r| r.fails_run())
            .map(|r| r.name.as_str())
            .collect();
        assert_eq!(failing, ["real"]);

        let xml = run.junit_xml();
        assert!(
            xml.contains("failures=\"1\" errors=\"0\" skipped=\"3\""),
            "{xml}"
        );
        assert!(
            xml.contains("<skipped message=\"known issue PNE-7: search is slow on accents\"/>"),
            "{xml}"
        );
        assert!(xml.contains("known issue failure: Timeout 3000ms"), "{xml}");
        assert!(xml.contains("status: fixed"), "{xml}");
        assert!(xml.contains("known issue PNE-8 no longer fails"), "{xml}");
        assert!(
            xml.contains("<skipped message=\"blocked: health check failed: HTTP 503\"/>"),
            "{xml}"
        );

        let html = run.html();
        for class in ["known_issue", "fixed", "blocked"] {
            assert!(html.contains(&format!("class=\"{class}\"")), "{class}");
        }
        assert!(html.contains("known issues now passing: close them"));
        // failures first, then what needs a person
        let pos = |s: &str| html.find(&format!("<tr><td>{s}")).unwrap();
        assert!(pos("real") < pos("login") && pos("login") < pos("print"));
        assert!(pos("print") < pos("search") && pos("search") < pos("ok"));

        // reloads from JSON with the marks
        let back: TestRun = serde_json::from_str(&serde_json::to_string(&run).unwrap()).unwrap();
        assert_eq!(back.results[2].status(), Status::KnownIssue);
        assert_eq!(back.results[4].status(), Status::Blocked);
    }

    #[test]
    fn steps_reach_json_html_and_junit() {
        let steps = vec![
            StepRecord {
                title: "Sign in".into(),
                depth: 0,
                start_s: 0.1,
                duration_s: 0.4,
                passed: true,
                error: None,
                soft: false,
            },
            StepRecord {
                title: "soft assertion".into(),
                depth: 1,
                start_s: 0.6,
                duration_s: 0.0,
                passed: false,
                error: Some("expect(`#ssn`) failed\n  actual: 123-45-6789".into()),
                soft: true,
            },
        ];
        let mut r = TestRun::new("s");
        r.add(
            TestResult::failed("chart", 1.0, "1 soft assertion(s) failed")
                .with_steps(steps.clone()),
        );
        let json = serde_json::to_string(&r).unwrap();
        let back: TestRun = serde_json::from_str(&json).unwrap();
        assert_eq!(back.results[0].steps, steps);
        // results written before steps existed still load
        let old: TestResult = serde_json::from_str(
            r#"{"name":"a","classname":null,"duration_s":1.0,"outcome":"passed","message":"","details":"","trace":null,"screenshot":null,"usage":null,"attempts":1}"#,
        )
        .unwrap();
        assert!(old.steps.is_empty());
        let html = r.html();
        assert!(html.contains("2 step(s), 1 failed"), "{html}");
        assert!(html.contains("ok   Sign in"));
        assert!(html.contains("SOFT soft assertion"));
        assert!(
            !html.contains("123-45-6789"),
            "personal data in a step must be masked"
        );
        let x = r.junit_xml();
        assert!(x.contains("steps:"));
        assert!(!x.contains("123-45-6789"));
        assert_eq!(step_line(&steps[1]).lines().count(), 1);
    }

    fn run() -> TestRun {
        let mut r = TestRun::new("Smoke <suite>");
        r.property("browser", "chromium");
        r.add(TestResult::passed("login", 1.25));
        r.add(
            TestResult::failed(
                "search \"ID\"",
                3.5,
                "expected 1 row for id 42 & SSN 123-45-6789\nsecond line",
            )
            .with_trace("traces/search/index.html")
            .with_usage(TestUsage {
                peak_total_mb: 210.4,
                browser_cpu_s: 0.8,
                ..Default::default()
            }),
        );
        r.add(TestResult::passed("flaky", 2.0).with_attempts(2));
        r.add(TestResult::skipped("later", "not ready"));
        r.add(TestResult::error("boom", 0.1, "panic\u{1b}[31m"));
        r.add(TestResult::passed("x", 0.1).with_trace("javascript:alert(1)"));
        r
    }

    #[test]
    fn junit_is_escaped_counted_and_masked() {
        let x = run().junit_xml();
        assert!(x.contains(
            r#"<testsuite name="Smoke &lt;suite&gt;" tests="6" failures="1" errors="1" skipped="1""#
        ));
        assert!(x.contains(r#"<testcase name="search &quot;ID&quot;""#));
        assert!(x.contains("<failure message=\"expected 1 row"));
        assert!(!x.contains("123-45-6789"), "SSN must be masked:\n{x}");
        assert!(x.contains("&amp;"));
        assert!(x.contains("trace: traces/search/index.html"));
        assert!(x.contains("peak 210 MB"));
        assert!(x.contains("<skipped message=\"not ready\"/>"));
        assert!(x.contains("<error message=\"panic[31m\""));
        assert!(!x.contains('\u{1b}'));
        assert!(x.contains("attempts: 2"));
        assert!(x.contains(r#"<property name="browser" value="chromium"/>"#));
        // every testcase is either self-closing or closed
        let open = x.matches("<testcase ").count();
        let selfclosed = x
            .lines()
            .filter(|l| l.trim_start().starts_with("<testcase ") && l.ends_with("/>"))
            .count();
        assert_eq!(open, 6);
        assert_eq!(selfclosed + x.matches("</testcase>").count(), open);
    }

    #[test]
    fn html_lists_failures_first_with_safe_links() {
        let h = run().html();
        let fail = h.find("search &quot;ID&quot;").unwrap();
        let pass = h.find(">login<").unwrap();
        assert!(fail < pass);
        assert!(h.contains("<a href=\"traces/search/index.html\">trace</a>"));
        assert!(!h.contains("javascript:"));
        assert!(!h.contains("123-45-6789"));
        assert!(h.contains(">210<"));
        assert!(h.contains("(attempt 2)"));
        assert_eq!(run().counts().flaky, 1);
    }

    #[test]
    fn requirements_and_environment_reach_reports_and_old_json_still_loads() {
        let mut run = TestRun::new("Smoke");
        run.environment.insert("browser".into(), "chrome".into());
        run.add(TestResult::passed("login", 1.0).with_requirements(&[
            "REQ-1",
            "REQ-2",
            "REQ-1",
            "xray:PROJ-7",
            "ado:12",
        ]));
        run.add(TestResult::passed("plain", 1.0));
        assert_eq!(
            run.results[0].requirements,
            ["REQ-1", "REQ-2", "xray:PROJ-7", "ado:12"]
        );
        let x = run.junit_xml();
        assert!(
            x.contains(r#"<property name="requirement" value="REQ-1"/>"#),
            "{x}"
        );
        assert!(x.contains(r#"<property name="requirements" value="REQ-1,REQ-2"/>"#));
        assert!(x.contains(r#"<property name="test_key" value="PROJ-7"/>"#));
        assert!(!x.contains("ado:12"));
        assert!(x.contains(r#"<property name="browser" value="chrome"/>"#));
        assert!(x.contains(r#"<testcase name="plain" classname="Smoke" time="1.000"/>"#));
        let h = run.html();
        assert!(h.contains("Covers: REQ-1, REQ-2, xray:PROJ-7, ado:12"));
        assert!(h.contains("browser: chrome"));
        // round trip, and files written before these fields existed
        let back: TestRun = serde_json::from_str(&serde_json::to_string(&run).unwrap()).unwrap();
        assert_eq!(back.environment["browser"], "chrome");
        let mut old = serde_json::to_value(TestRun::new("Old")).unwrap();
        old.as_object_mut().unwrap().remove("environment");
        let old: TestRun = serde_json::from_value(old).unwrap();
        assert!(old.environment.is_empty());
        let plain = serde_json::to_string(&TestResult::passed("p", 1.0)).unwrap();
        assert!(!plain.contains("requirements"));
        let back: TestResult = serde_json::from_str(&plain).unwrap();
        assert!(back.requirements.is_empty());
    }

    #[test]
    fn writes_files() {
        let d = std::env::temp_dir().join(format!("pneumatic-report-test-{}", std::process::id()));
        run().write_junit(d.join("out/junit.xml")).unwrap();
        run().write_html(d.join("out/report.html")).unwrap();
        assert!(d.join("out/junit.xml").exists() && d.join("out/report.html").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn timestamp_shape() {
        let t = rfc3339_now();
        assert_eq!(t.len(), 19);
        assert_eq!(&t[4..5], "-");
        assert_eq!(&t[10..11], "T");
    }

    #[test]
    fn timeout_causes_reach_junit_and_html() {
        use crate::diagnose::{Thresholds, TimeoutFacts, diagnose};
        use crate::memory::SystemMemory;
        let d = diagnose(
            TimeoutFacts {
                action: "click".into(),
                target: "#save".into(),
                element: Some("no element matches".into()),
                memory: Some(SystemMemory {
                    total_mb: 8000.0,
                    available_mb: 200.0,
                    limited: false,
                }),
                ..Default::default()
            },
            &Thresholds::default(),
        );
        let mut run = TestRun::new("Smoke");
        run.add(
            TestResult::failed("save", 5.0, "Timeout 5000ms waiting for `#save`")
                .with_cause(d.clone()),
        );
        run.add(TestResult::failed("open", 5.0, "x").with_cause(d));
        run.add(TestResult::passed("login", 1.0));
        assert_eq!(run.timeout_causes(), "low_memory 2");
        let x = run.junit_xml();
        assert!(
            x.contains("name=\"timeout_causes\" value=\"low_memory 2\""),
            "{x}"
        );
        assert!(x.contains("timeout cause (low_memory,element_missing):"));
        assert!(x.contains("200 MB free of 8000 MB"));
        let h = run.html();
        assert!(h.contains("Timeouts by likely cause: low_memory 2"));
        assert!(h.contains("<details><summary>Why it timed out: low memory"));
        let json = serde_json::to_string(&run.results[0]).unwrap();
        let back: TestResult = serde_json::from_str(&json).unwrap();
        assert!(back.cause.is_some());
    }
}
