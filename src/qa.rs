//! The report of an agentic QA run (`/qa <ticket>`, docs/agentic-qa.md).
//!
//! The agents write what they found to `qa-result.json` in the run's folder
//! (`qa/<TICKET>/<run>/`, schema: [`QaResult`]); [`render`] checks it ([`validate`]) and writes
//! `report.html` (screenshots copied into `assets/`, so the folder stands alone) and
//! `report.md` (a short summary for the ticket).
//!
//! The checks keep a report honest: a PASS needs every acceptance criterion passed with a test
//! or a screenshot behind it and no serious bug open; a bug needs steps, evidence and what
//! reproduced it; a BLOCKED run says why. A result that breaks a rule is refused with the list
//! of problems, for the agent to fix. Free text is passed through the sensitive-data masker.

use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::report::{Outcome, TestResult, TestRun};
use crate::sensitive::Scanner;

pub const RESULT_FILE: &str = "qa-result.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Pass,
    Fail,
    Blocked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Pass,
    Fail,
    Blocked,
    NotTested,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Critical,
    High,
    Medium,
    Low,
}

/// What the agents found, as they write it to `qa-result.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QaResult {
    /// `PROJ-123`
    pub ticket: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub ticket_url: String,
    pub verdict: Verdict,
    /// a paragraph for a person who reads nothing else
    #[serde(default)]
    pub summary: String,
    /// why the run could not finish (verdict `blocked`)
    #[serde(default)]
    pub blocked_reason: String,
    /// `quick`, `standard`...
    #[serde(default)]
    pub depth: String,
    /// `off`, `passive`, `active`
    #[serde(default)]
    pub security: String,
    /// base URL, browsers, roles, application build...
    #[serde(default)]
    pub environment: BTreeMap<String, String>,
    #[serde(default)]
    pub started: String,
    #[serde(default)]
    pub finished: String,
    pub criteria: Vec<Criterion>,
    #[serde(default)]
    pub bugs: Vec<Bug>,
    /// results files of test runs (pneumatic_test `--json`), relative to the run folder or absolute
    #[serde(default)]
    pub test_results: Vec<String>,
    #[serde(default)]
    pub tests_written: Vec<TestFile>,
    #[serde(default)]
    pub tests_healed: Vec<Healed>,
    #[serde(default)]
    pub checks: Vec<Check>,
    /// what was in scope but not tested, and why
    #[serde(default)]
    pub not_covered: Vec<NotCovered>,
    /// questions for the ticket's owner
    #[serde(default)]
    pub open_questions: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Criterion {
    /// `AC1`
    pub id: String,
    pub text: String,
    pub status: Status,
    /// written by the agent because the ticket had none
    #[serde(default)]
    pub derived: bool,
    /// the tests that check it
    #[serde(default)]
    pub tests: Vec<String>,
    #[serde(default)]
    pub evidence: Vec<Evidence>,
    #[serde(default)]
    pub notes: String,
}

/// A screenshot, trace, video or other file, relative to the run folder or absolute.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Evidence {
    pub path: String,
    #[serde(default)]
    pub caption: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Bug {
    pub title: String,
    pub severity: Severity,
    /// the criteria it breaks (`AC2`)
    #[serde(default)]
    pub criteria: Vec<String>,
    pub steps: Vec<String>,
    #[serde(default)]
    pub expected: String,
    #[serde(default)]
    pub actual: String,
    pub evidence: Vec<Evidence>,
    /// the test or script that reproduces it
    pub reproduced_by: String,
    /// how many times it was reproduced
    #[serde(default)]
    pub reproduced: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestFile {
    pub name: String,
    pub file: String,
    #[serde(default)]
    pub criteria: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Healed {
    pub test: String,
    #[serde(default)]
    pub file: String,
    pub old_selector: String,
    pub new_selector: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Check {
    /// `accessibility_scan`, `security_scan`...
    pub name: String,
    /// the page or area
    #[serde(default)]
    pub scope: String,
    /// `pass`, `fail` or `warn`
    pub result: String,
    #[serde(default)]
    pub details: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotCovered {
    pub item: String,
    pub reason: String,
}

/// The rules a result must keep. Returns (problems that stop the report, warnings).
pub fn validate(r: &QaResult, run_dir: &Path) -> (Vec<String>, Vec<String>) {
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    if r.ticket.trim().is_empty() {
        errors.push("`ticket` is empty".into());
    }
    if r.criteria.is_empty() && r.verdict != Verdict::Blocked {
        errors.push(
            "no acceptance criteria: list them (derived ones too) or make the verdict blocked"
                .into(),
        );
    }
    let mut ids = HashSet::new();
    for c in &r.criteria {
        if !ids.insert(c.id.as_str()) {
            errors.push(format!("criterion id {} appears twice", c.id));
        }
        if matches!(c.status, Status::Pass | Status::Fail)
            && c.tests.is_empty()
            && c.evidence.is_empty()
        {
            errors.push(format!(
                "{} is {:?} with nothing behind it: name the tests that check it or add a screenshot",
                c.id, c.status
            ));
        }
        if c.status == Status::NotTested && c.notes.trim().is_empty() {
            errors.push(format!("{} was not tested: say why in its notes", c.id));
        }
        if c.derived {
            warnings.push(format!(
                "{} was written by the agent, not taken from the ticket",
                c.id
            ));
        }
    }
    for b in &r.bugs {
        if b.steps.is_empty() {
            errors.push(format!("bug {:?} has no steps to reproduce", b.title));
        }
        if b.evidence.is_empty() {
            errors.push(format!(
                "bug {:?} has no evidence (screenshot, trace or video)",
                b.title
            ));
        }
        if b.reproduced_by.trim().is_empty() {
            errors.push(format!(
                "bug {:?}: name the test or script that reproduces it (reproduced_by)",
                b.title
            ));
        }
        for c in &b.criteria {
            if !ids.contains(c.as_str()) {
                errors.push(format!("bug {:?} names unknown criterion {c}", b.title));
            }
        }
        if b.reproduced < 2 {
            warnings.push(format!(
                "bug {:?} was reproduced {} time(s); twice is the rule",
                b.title, b.reproduced
            ));
        }
    }
    let serious = r.bugs.iter().any(|b| b.severity <= Severity::High);
    let failed = r.criteria.iter().any(|c| c.status == Status::Fail);
    match r.verdict {
        Verdict::Pass => {
            if let Some(c) = r.criteria.iter().find(|c| c.status != Status::Pass) {
                errors.push(format!(
                    "verdict pass, but {} is {:?}: every criterion must pass",
                    c.id, c.status
                ));
            }
            if serious {
                errors.push("verdict pass with a critical or high bug open".into());
            }
        }
        Verdict::Fail => {
            if !failed && r.bugs.is_empty() {
                errors.push("verdict fail, but no criterion failed and no bug is listed".into());
            }
        }
        Verdict::Blocked => {
            if r.blocked_reason.trim().is_empty() {
                errors.push("verdict blocked: say why in blocked_reason".into());
            }
        }
    }
    if r.verdict != Verdict::Fail && failed {
        errors.push("a criterion failed: the verdict must be fail".into());
    }
    // evidence files
    let mut all: Vec<&Evidence> = Vec::new();
    for c in &r.criteria {
        all.extend(&c.evidence);
    }
    for b in &r.bugs {
        all.extend(&b.evidence);
    }
    for e in all {
        if !e.path.contains("://") && !resolve(run_dir, &e.path).exists() {
            warnings.push(format!("evidence file not found: {}", e.path));
        }
    }
    for f in &r.test_results {
        if !resolve(run_dir, f).exists() {
            warnings.push(format!("test results file not found: {f}"));
        }
    }
    (errors, warnings)
}

fn resolve(run_dir: &Path, p: &str) -> PathBuf {
    let path = Path::new(p);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        run_dir.join(path)
    }
}

/// What [`render`] wrote.
#[derive(Debug, Clone)]
pub struct Rendered {
    pub html: PathBuf,
    pub markdown: PathBuf,
    pub warnings: Vec<String>,
    pub result: QaResult,
}

/// Read `<run_dir>/qa-result.json`, check it and write `report.html`, `report.md` and
/// `assets/`. Fails with the list of problems when the result breaks a rule.
pub fn render(run_dir: &Path) -> Result<Rendered> {
    let path = run_dir.join(RESULT_FILE);
    let text =
        std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    let r: QaResult =
        serde_json::from_str(&text).with_context(|| format!("{} is not valid", path.display()))?;
    let (errors, warnings) = validate(&r, run_dir);
    if !errors.is_empty() {
        bail!(
            "{} problem(s) in {}:\n- {}",
            errors.len(),
            path.display(),
            errors.join("\n- ")
        );
    }
    let mut assets = Assets::new(run_dir);
    let html = render_html(&r, run_dir, &mut assets);
    let md = render_markdown(&r);
    let html_path = run_dir.join("report.html");
    let md_path = run_dir.join("report.md");
    std::fs::write(&html_path, html)?;
    std::fs::write(&md_path, md)?;
    Ok(Rendered {
        html: html_path,
        markdown: md_path,
        warnings,
        result: r,
    })
}

/// Evidence files linked from the report: files outside the run folder are copied into
/// `assets/`, so the folder can be zipped or attached as it is.
struct Assets {
    run_dir: PathBuf,
    copied: BTreeMap<PathBuf, String>,
}

impl Assets {
    fn new(run_dir: &Path) -> Self {
        Self {
            run_dir: run_dir.to_path_buf(),
            copied: BTreeMap::new(),
        }
    }
    /// A link for `p`, relative to the run folder.
    fn link(&mut self, p: &str) -> String {
        if p.contains("://") {
            // it becomes a link: nothing but a web address may (`javascript://...` would run)
            let web = p.starts_with("https://") || p.starts_with("http://");
            return if web { p.to_string() } else { "#".into() };
        }
        let full = resolve(&self.run_dir, p);
        let canon_run = self.run_dir.canonicalize().unwrap_or(self.run_dir.clone());
        let canon = full.canonicalize().unwrap_or(full.clone());
        if let Ok(rel) = canon.strip_prefix(&canon_run) {
            return rel.to_string_lossy().replace('\\', "/");
        }
        if let Some(l) = self.copied.get(&canon) {
            return l.clone();
        }
        let name = canon
            .file_name()
            .map(|n| safe_name(&n.to_string_lossy()))
            .unwrap_or_else(|| "file".into());
        let link = format!("assets/{}-{name}", self.copied.len() + 1);
        let dest = self.run_dir.join(&link);
        let ok = if canon.is_dir() {
            copy_dir(&canon, &dest).is_ok()
        } else {
            std::fs::create_dir_all(self.run_dir.join("assets")).is_ok()
                && std::fs::copy(&canon, &dest).is_ok()
        };
        let link = if ok {
            link
        } else {
            // not copied (missing): link the original
            format!("file:///{}", canon.to_string_lossy().replace('\\', "/"))
        };
        self.copied.insert(canon, link.clone());
        link
    }
}

fn safe_name(n: &str) -> String {
    let s: String = n
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if s.trim_matches('.').is_empty() {
        "file".into()
    } else {
        s
    }
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        let target = to.join(e.file_name());
        if e.file_type()?.is_dir() {
            copy_dir(&e.path(), &target)?;
        } else {
            std::fs::copy(e.path(), target)?;
        }
    }
    Ok(())
}

fn h(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn m(s: &str) -> String {
    Scanner::default_ref().mask_text(s)
}

/// Escaped and masked.
fn hm(s: &str) -> String {
    h(&m(s))
}

fn is_image(p: &str) -> bool {
    let l = p.to_ascii_lowercase();
    [".png", ".jpg", ".jpeg", ".gif", ".webp"]
        .iter()
        .any(|e| l.ends_with(e))
}

fn verdict_word(v: Verdict) -> &'static str {
    match v {
        Verdict::Pass => "PASS",
        Verdict::Fail => "FAIL",
        Verdict::Blocked => "BLOCKED",
    }
}

fn status_word(s: Status) -> &'static str {
    match s {
        Status::Pass => "pass",
        Status::Fail => "fail",
        Status::Blocked => "blocked",
        Status::NotTested => "not tested",
    }
}

fn severity_word(s: Severity) -> &'static str {
    match s {
        Severity::Critical => "critical",
        Severity::High => "high",
        Severity::Medium => "medium",
        Severity::Low => "low",
    }
}

fn evidence_html(ev: &[Evidence], assets: &mut Assets) -> String {
    let mut out = String::new();
    for e in ev {
        let link = assets.link(&e.path);
        let cap = if e.caption.is_empty() {
            Path::new(&e.path)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default()
        } else {
            e.caption.clone()
        };
        if is_image(&e.path) {
            let _ = write!(
                out,
                "<figure><a href=\"{l}\"><img src=\"{l}\" loading=\"lazy\" alt=\"{c}\"></a><figcaption>{c}</figcaption></figure>",
                l = h(&link),
                c = hm(&cap)
            );
        } else {
            let _ = write!(
                out,
                "<div class=\"file\"><a href=\"{}\">{}</a></div>",
                h(&link),
                hm(&cap)
            );
        }
    }
    if out.is_empty() {
        out
    } else {
        format!("<div class=\"ev\">{out}</div>")
    }
}

/// Tests from the runner's results files (a run object or a bare list).
fn load_tests(r: &QaResult, run_dir: &Path) -> Vec<(String, TestResult)> {
    let mut out = Vec::new();
    for f in &r.test_results {
        let p = resolve(run_dir, f);
        let Ok(text) = std::fs::read_to_string(&p) else {
            continue;
        };
        let results = serde_json::from_str::<TestRun>(&text)
            .map(|run| run.results)
            .or_else(|_| serde_json::from_str::<Vec<TestResult>>(&text))
            .unwrap_or_default();
        out.extend(results.into_iter().map(|t| (f.clone(), t)));
    }
    out
}

const CSS: &str = "body{font:14px/1.45 system-ui,-apple-system,'Segoe UI',sans-serif;margin:24px auto;max-width:1100px;padding:0 16px;color:#1f2328}
h1{font-size:22px;margin:0 0 4px} h2{font-size:17px;margin:28px 0 8px;border-bottom:1px solid #d0d7de;padding-bottom:4px}
.verdict{display:inline-block;padding:4px 12px;border-radius:6px;font-weight:700;color:#fff;margin-right:8px}
.v-pass{background:#1a7f37} .v-fail{background:#cf222e} .v-blocked{background:#9a6700}
.meta{color:#59636e;font-size:13px} table{border-collapse:collapse;width:100%;margin:6px 0}
th,td{border:1px solid #d0d7de;padding:6px 8px;text-align:left;vertical-align:top} th{background:#f6f8fa}
.s-pass{color:#1a7f37;font-weight:600} .s-fail{color:#cf222e;font-weight:600} .s-blocked,.s-not-tested{color:#9a6700;font-weight:600}
.sev-critical,.sev-high{color:#cf222e;font-weight:700} .sev-medium{color:#9a6700;font-weight:600}
.ev{display:flex;flex-wrap:wrap;gap:8px;margin-top:6px} figure{margin:0;max-width:300px} figure img{max-width:300px;max-height:200px;border:1px solid #d0d7de;border-radius:4px}
figcaption{font-size:12px;color:#59636e} .note{color:#59636e;font-size:13px} .derived{font-size:11px;background:#fff8c5;padding:1px 5px;border-radius:4px}
.summary{background:#f6f8fa;border:1px solid #d0d7de;border-radius:6px;padding:10px 14px} ol{margin:4px 0 4px 18px;padding:0}
code{background:#f6f8fa;padding:1px 4px;border-radius:4px}";

fn render_html(r: &QaResult, run_dir: &Path, assets: &mut Assets) -> String {
    let mut o = String::new();
    let v = verdict_word(r.verdict);
    let _ = write!(
        o,
        "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>QA {} {}: {}</title><style>{CSS}</style></head><body>",
        hm(&r.ticket),
        v,
        hm(&r.title)
    );
    let ticket = if r.ticket_url.is_empty() {
        hm(&r.ticket)
    } else {
        format!(
            "<a href=\"{}\">{}</a>",
            crate::report::attr_url(&r.ticket_url),
            hm(&r.ticket)
        )
    };
    let _ = write!(
        o,
        "<h1><span class=\"verdict v-{}\">{v}</span>{ticket}: {}</h1>",
        v.to_ascii_lowercase(),
        hm(&r.title)
    );
    let mut meta = Vec::new();
    if !r.depth.is_empty() {
        meta.push(format!("depth {}", h(&r.depth)));
    }
    if !r.security.is_empty() {
        meta.push(format!("security {}", h(&r.security)));
    }
    if !r.started.is_empty() {
        meta.push(format!(
            "{} to {}",
            h(&r.started),
            h(if r.finished.is_empty() {
                "?"
            } else {
                &r.finished
            })
        ));
    }
    for (k, val) in &r.environment {
        meta.push(format!("{}: {}", h(k), hm(val)));
    }
    let _ = write!(o, "<div class=\"meta\">{}</div>", meta.join(" · "));

    let passed = r
        .criteria
        .iter()
        .filter(|c| c.status == Status::Pass)
        .count();
    let _ = write!(
        o,
        "<h2>Summary</h2><div class=\"summary\"><p>{}</p><p class=\"note\">{passed} of {} acceptance criteria passed · {} bug(s) · {} test(s) written · {} test(s) healed</p>{}</div>",
        hm(&r.summary),
        r.criteria.len(),
        r.bugs.len(),
        r.tests_written.len(),
        r.tests_healed.len(),
        if r.verdict == Verdict::Blocked {
            format!("<p><b>Blocked:</b> {}</p>", hm(&r.blocked_reason))
        } else {
            String::new()
        }
    );

    let _ = write!(
        o,
        "<h2>Acceptance criteria</h2><table><tr><th>ID</th><th>Criterion</th><th>Result</th><th>Tests and evidence</th></tr>"
    );
    for c in &r.criteria {
        let st = status_word(c.status);
        let tests = if c.tests.is_empty() {
            String::new()
        } else {
            format!(
                "<div>{}</div>",
                c.tests
                    .iter()
                    .map(|t| format!("<code>{}</code>", hm(t)))
                    .collect::<Vec<_>>()
                    .join(" ")
            )
        };
        let _ = write!(
            o,
            "<tr><td>{}</td><td>{}{}{}</td><td class=\"s-{}\">{st}</td><td>{tests}{}</td></tr>",
            h(&c.id),
            hm(&c.text),
            if c.derived {
                " <span class=\"derived\">derived</span>"
            } else {
                ""
            },
            if c.notes.is_empty() {
                String::new()
            } else {
                format!("<div class=\"note\">{}</div>", hm(&c.notes))
            },
            st.replace(' ', "-"),
            evidence_html(&c.evidence, assets)
        );
    }
    o.push_str("</table>");

    if !r.bugs.is_empty() {
        o.push_str("<h2>Bugs</h2>");
        let mut bugs: Vec<&Bug> = r.bugs.iter().collect();
        bugs.sort_by_key(|b| b.severity);
        for b in bugs {
            let sev = severity_word(b.severity);
            let _ = write!(
                o,
                "<h3><span class=\"sev-{sev}\">[{sev}]</span> {}</h3>",
                hm(&b.title)
            );
            if !b.criteria.is_empty() {
                let _ = write!(
                    o,
                    "<div class=\"note\">Breaks {}</div>",
                    h(&b.criteria.join(", "))
                );
            }
            o.push_str("<ol>");
            for s in &b.steps {
                let _ = write!(o, "<li>{}</li>", hm(s));
            }
            o.push_str("</ol>");
            if !b.expected.is_empty() || !b.actual.is_empty() {
                let _ = write!(
                    o,
                    "<p><b>Expected:</b> {}<br><b>Actual:</b> {}</p>",
                    hm(&b.expected),
                    hm(&b.actual)
                );
            }
            let _ = write!(
                o,
                "<div class=\"note\">Reproduced {} time(s) by <code>{}</code></div>{}",
                b.reproduced,
                hm(&b.reproduced_by),
                evidence_html(&b.evidence, assets)
            );
        }
    }

    let tests = load_tests(r, run_dir);
    if !tests.is_empty() {
        let failed = tests
            .iter()
            .filter(|(_, t)| matches!(t.outcome, Outcome::Failed | Outcome::Error))
            .count();
        let _ = write!(
            o,
            "<h2>Tests run</h2><p class=\"note\">{} test(s), {failed} failed</p><table><tr><th>Test</th><th>Result</th><th>Time</th><th>Details</th></tr>",
            tests.len()
        );
        for (file, t) in &tests {
            let (cls, word) = match t.outcome {
                Outcome::Passed if t.attempts > 1 => ("s-blocked", "flaky"),
                Outcome::Passed => ("s-pass", "passed"),
                Outcome::Error => ("s-fail", "error"),
                Outcome::Skipped => ("s-not-tested", "skipped"),
                Outcome::Failed => ("s-fail", "failed"),
            };
            let base = Path::new(file)
                .parent()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default();
            let mut details = hm(t.message.lines().next().unwrap_or(""));
            for (label, link) in [("trace", &t.trace), ("screenshot", &t.screenshot)] {
                if let Some(l) = link {
                    let rel = if Path::new(l).is_absolute() || base.is_empty() {
                        l.clone()
                    } else {
                        format!("{base}/{l}")
                    };
                    let a = assets.link(&rel);
                    let _ = write!(details, " <a href=\"{}\">{label}</a>", h(&a));
                }
            }
            let _ = write!(
                o,
                "<tr><td>{}</td><td class=\"{cls}\">{word}</td><td>{:.1} s</td><td>{details}</td></tr>",
                hm(&t.name),
                t.duration_s
            );
        }
        o.push_str("</table>");
    }

    if !r.tests_written.is_empty() {
        o.push_str(
            "<h2>Tests written</h2><table><tr><th>Test</th><th>File</th><th>Covers</th></tr>",
        );
        for t in &r.tests_written {
            let _ = write!(
                o,
                "<tr><td><code>{}</code></td><td>{}</td><td>{}</td></tr>",
                hm(&t.name),
                h(&t.file),
                h(&t.criteria.join(", "))
            );
        }
        o.push_str("</table><p class=\"note\">New tests are proposals: review them before they join the suite.</p>");
    }
    if !r.tests_healed.is_empty() {
        o.push_str("<h2>Tests healed</h2><table><tr><th>Test</th><th>Old selector</th><th>New selector</th><th>Why</th></tr>");
        for t in &r.tests_healed {
            let _ = write!(
                o,
                "<tr><td><code>{}</code><div class=\"note\">{}</div></td><td><code>{}</code></td><td><code>{}</code></td><td>{}</td></tr>",
                hm(&t.test),
                h(&t.file),
                hm(&t.old_selector),
                hm(&t.new_selector),
                hm(&t.reason)
            );
        }
        o.push_str("</table>");
    }
    if !r.checks.is_empty() {
        o.push_str(
            "<h2>Checks</h2><table><tr><th>Check</th><th>Scope</th><th>Result</th><th>Details</th></tr>",
        );
        for c in &r.checks {
            let cls = match c.result.to_ascii_lowercase().as_str() {
                "pass" => "s-pass",
                "fail" => "s-fail",
                _ => "s-blocked",
            };
            let _ = write!(
                o,
                "<tr><td>{}</td><td>{}</td><td class=\"{cls}\">{}</td><td>{}</td></tr>",
                h(&c.name),
                hm(&c.scope),
                h(&c.result),
                hm(&c.details)
            );
        }
        o.push_str("</table>");
    }
    if !r.not_covered.is_empty() {
        o.push_str("<h2>Not covered</h2><table><tr><th>What</th><th>Why</th></tr>");
        for n in &r.not_covered {
            let _ = write!(
                o,
                "<tr><td>{}</td><td>{}</td></tr>",
                hm(&n.item),
                hm(&n.reason)
            );
        }
        o.push_str("</table>");
    }
    if !r.open_questions.is_empty() {
        o.push_str("<h2>Open questions</h2><ul>");
        for q in &r.open_questions {
            let _ = write!(o, "<li>{}</li>", hm(q));
        }
        o.push_str("</ul>");
    }
    let _ = write!(
        o,
        "<p class=\"note\">Pneumatic {} agentic QA. Every result above links to the test or screenshot behind it.</p></body></html>",
        env!("CARGO_PKG_VERSION")
    );
    o
}

/// A short summary, for a ticket comment or a chat.
pub fn render_markdown(r: &QaResult) -> String {
    let mut o = String::new();
    let _ = writeln!(
        o,
        "## QA {}: {} ({})\n",
        verdict_word(r.verdict),
        m(&r.ticket),
        m(&r.title)
    );
    if !r.summary.is_empty() {
        let _ = writeln!(o, "{}\n", m(&r.summary));
    }
    if r.verdict == Verdict::Blocked {
        let _ = writeln!(o, "**Blocked:** {}\n", m(&r.blocked_reason));
    }
    let _ = writeln!(o, "| | Acceptance criterion | Result |\n|---|---|---|");
    for c in &r.criteria {
        let _ = writeln!(
            o,
            "| {} | {}{} | {} |",
            c.id,
            m(&c.text).replace('|', "\\|"),
            if c.derived { " (derived)" } else { "" },
            status_word(c.status)
        );
    }
    if !r.bugs.is_empty() {
        let _ = writeln!(o, "\n**Bugs**\n");
        for b in &r.bugs {
            let _ = writeln!(o, "- [{}] {}", severity_word(b.severity), m(&b.title));
        }
    }
    let _ = writeln!(
        o,
        "\n{} test(s) written, {} healed. Depth {}, security {}.",
        r.tests_written.len(),
        r.tests_healed.len(),
        if r.depth.is_empty() { "?" } else { &r.depth },
        if r.security.is_empty() {
            "?"
        } else {
            &r.security
        }
    );
    if !r.open_questions.is_empty() {
        let _ = writeln!(o, "\n**Open questions**\n");
        for q in &r.open_questions {
            let _ = writeln!(o, "- {}", m(q));
        }
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> QaResult {
        serde_json::from_str(
            r#"{"ticket":"PROJ-7","title":"Banner","verdict":"pass","summary":"All good.",
                "depth":"standard","security":"passive",
                "criteria":[{"id":"AC1","text":"shows the MRN","status":"pass","tests":["banner_shows_mrn"]}]}"#,
        )
        .unwrap()
    }

    #[test]
    fn rules_keep_the_verdict_honest() {
        let dir = Path::new(".");
        assert!(validate(&base(), dir).0.is_empty());

        let mut r = base();
        r.criteria[0].status = Status::Fail;
        let e = validate(&r, dir).0;
        assert!(
            e.iter().any(|e| e.contains("every criterion must pass")),
            "{e:?}"
        );
        assert!(e.iter().any(|e| e.contains("must be fail")));

        let mut r = base();
        r.criteria[0].tests.clear();
        assert!(validate(&r, dir).0[0].contains("nothing behind it"));

        let mut r = base();
        r.verdict = Verdict::Fail;
        r.bugs.push(Bug {
            title: "x".into(),
            severity: Severity::High,
            criteria: vec!["AC9".into()],
            steps: vec![],
            expected: String::new(),
            actual: String::new(),
            evidence: vec![],
            reproduced_by: String::new(),
            reproduced: 1,
        });
        let (e, w) = validate(&r, dir);
        assert_eq!(e.len(), 4, "{e:?}");
        assert!(w.iter().any(|w| w.contains("twice is the rule")));

        let mut r = base();
        r.verdict = Verdict::Blocked;
        assert!(validate(&r, dir).0[0].contains("blocked_reason"));

        let mut r = base();
        r.criteria[0].status = Status::NotTested;
        r.criteria[0].tests.clear();
        r.verdict = Verdict::Blocked;
        r.blocked_reason = "environment down".into();
        assert_eq!(
            validate(&r, dir).0,
            ["AC1 was not tested: say why in its notes"]
        );
    }

    #[test]
    fn renders_html_and_markdown_with_copied_screenshots() {
        let root = std::env::temp_dir().join(format!("pneumatic-qa-{}", std::process::id()));
        let run = root.join("run1");
        let outside = root.join("shots");
        std::fs::create_dir_all(&run).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("banner.png"), b"png").unwrap();
        std::fs::write(run.join("inside.png"), b"png").unwrap();
        let mut tr = TestRun::new("t");
        tr.add(TestResult::passed("banner_shows_mrn", 1.25));
        tr.add(TestResult::failed(
            "ssn_hidden",
            2.0,
            "SSN 123-45-6789 shown",
        ));
        std::fs::write(
            run.join("results.json"),
            serde_json::to_string(&tr).unwrap(),
        )
        .unwrap();
        let shot = outside.join("banner.png").display().to_string();
        let result = serde_json::json!({
            "ticket": "PROJ-7", "title": "Banner <b>", "ticket_url": "https://x.test/browse/PROJ-7",
            "verdict": "fail", "summary": "AC2 fails.", "depth": "standard", "security": "passive",
            "environment": {"base_url": "https://ehr.test"},
            "criteria": [
                {"id": "AC1", "text": "shows the MRN", "status": "pass", "tests": ["banner_shows_mrn"],
                 "evidence": [{"path": shot, "caption": "banner"}]},
                {"id": "AC2", "text": "hides the SSN", "status": "fail", "tests": ["ssn_hidden"],
                 "evidence": [{"path": "inside.png"}]}],
            "bugs": [{"title": "SSN shown in banner", "severity": "critical", "criteria": ["AC2"],
                      "steps": ["Open chart REC-1", "Look at the banner"], "expected": "masked",
                      "actual": "123-45-6789", "evidence": [{"path": shot}], "reproduced_by": "ssn_hidden",
                      "reproduced": 2}],
            "test_results": ["results.json"],
            "tests_written": [{"name": "ssn_hidden", "file": "tests/ssn.rs", "criteria": ["AC2"]}],
            "not_covered": [{"item": "printing", "reason": "no printer in the test environment"}]
        });
        std::fs::write(run.join(RESULT_FILE), result.to_string()).unwrap();
        let out = render(&run).unwrap();
        let html = std::fs::read_to_string(&out.html).unwrap();
        assert!(html.contains("<span class=\"verdict v-fail\">FAIL</span>"));
        assert!(html.contains("Banner &lt;b&gt;"));
        assert!(html.contains("src=\"assets/1-banner.png\""), "copied once");
        assert_eq!(html.matches("assets/1-banner.png").count(), 4);
        assert!(run.join("assets/1-banner.png").exists());
        assert!(
            html.contains("src=\"inside.png\""),
            "inside the run folder: linked"
        );
        assert!(!html.contains("123-45-6789"), "masked");
        assert!(html.contains("2 test(s), 1 failed"));
        assert!(html.contains("no printer in the test environment"));
        let md = std::fs::read_to_string(&out.markdown).unwrap();
        assert!(md.starts_with("## QA FAIL: PROJ-7"));
        assert!(md.contains("| AC2 | hides the SSN | fail |"));
        assert!(md.contains("- [critical] SSN shown in banner"));

        // a broken result is refused with its problems
        let mut bad = result.clone();
        bad["verdict"] = "pass".into();
        std::fs::write(run.join(RESULT_FILE), bad.to_string()).unwrap();
        let err = render(&run).unwrap_err().to_string();
        assert!(err.contains("every criterion must pass"), "{err}");
        let _ = std::fs::remove_dir_all(root);
    }
}
