//! Traceability matrix: requirements against the tests that cover them.
//!
//! Requirements come from a CSV, YAML or JSON file (`id`, `title`, `risk`, optional `parent`);
//! coverage comes from [`TestResult::requirements`] in one or more run files. For each
//! requirement the matrix lists the covering tests, each test's latest outcome and links to its
//! trace and screenshot, and a status. It flags requirements with no test, tests with no
//! requirement, tests naming a requirement that is not in the file, and requirements whose tests
//! failed or were skipped. [`Matrix::gate`] lists requirements at or above a risk level with no
//! passing test, for a CI step that should fail on them.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use super::{csv_field, html_escape, mask, parse_csv, relative_to, requirement_ids, run_started};
use crate::report::{Outcome, TestRun};

/// Risk of a requirement (to the patient, the data or the process). A requirement with no risk
/// given counts as high, so a gap is never hidden by a missing column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Risk {
    Low,
    Medium,
    High,
}

impl Risk {
    pub fn parse(s: &str) -> Option<Risk> {
        match s.trim().to_ascii_lowercase().as_str() {
            "" => None,
            "high" | "h" | "3" | "critical" | "major" => Some(Risk::High),
            "medium" | "med" | "m" | "2" | "moderate" => Some(Risk::Medium),
            "low" | "l" | "1" | "minor" => Some(Risk::Low),
            _ => None,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Risk::Low => "low",
            Risk::Medium => "medium",
            Risk::High => "high",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Requirement {
    pub id: String,
    pub title: String,
    pub risk: Risk,
    /// The risk column was empty or unreadable (counted as high).
    pub risk_unset: bool,
    pub parent: Option<String>,
}

/// Read requirements from `.csv` (header row with `id`, `title`, `risk`, `parent`; other
/// columns are ignored), `.yaml`/`.yml` or `.json` (a list of objects, or `{requirements: [...]}`).
pub fn load_requirements(path: &Path) -> Result<Vec<Requirement>> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("reading requirements {}", path.display()))?;
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let reqs = match ext.as_str() {
        "csv" => requirements_from_csv(&text)?,
        "yaml" | "yml" => requirements_from_value(
            serde_norway::from_str(&text).context("reading the YAML requirements")?,
        )?,
        "json" => requirements_from_value(
            serde_json::from_str(&text).context("reading the JSON requirements")?,
        )?,
        _ => bail!(
            "{}: requirements must be .csv, .yaml, .yml or .json",
            path.display()
        ),
    }
    .into_iter()
    .collect::<Vec<_>>();
    let mut seen = BTreeSet::new();
    for r in &reqs {
        if !seen.insert(r.id.clone()) {
            bail!("requirement {} is listed twice in {}", r.id, path.display());
        }
    }
    Ok(reqs)
}

fn make(id: &str, title: &str, risk: &str, parent: &str) -> Requirement {
    let r = Risk::parse(risk);
    Requirement {
        id: id.trim().to_string(),
        title: title.trim().to_string(),
        risk: r.unwrap_or(Risk::High),
        risk_unset: r.is_none(),
        parent: Some(parent.trim().to_string()).filter(|p| !p.is_empty()),
    }
}

pub fn requirements_from_csv(text: &str) -> Result<Vec<Requirement>> {
    let rows = parse_csv(text);
    let Some((head, body)) = rows.split_first() else {
        return Ok(Vec::new());
    };
    let col = |names: &[&str]| {
        head.iter().position(|h| {
            let h = h.trim().to_ascii_lowercase().replace([' ', '-'], "_");
            names.contains(&h.as_str())
        })
    };
    let id = col(&[
        "id",
        "requirement",
        "requirement_id",
        "req",
        "req_id",
        "key",
    ])
    .context("the requirements CSV needs an `id` column")?;
    let title = col(&["title", "name", "summary", "description"]);
    let risk = col(&["risk", "risk_level", "criticality", "gxp_risk"]);
    let parent = col(&["parent", "parent_id", "epic"]);
    let get = |r: &Vec<String>, i: Option<usize>| -> String {
        i.and_then(|i| r.get(i)).cloned().unwrap_or_default()
    };
    Ok(body
        .iter()
        .filter(|r| !get(r, Some(id)).trim().is_empty())
        .map(|r| {
            make(
                &get(r, Some(id)),
                &get(r, title),
                &get(r, risk),
                &get(r, parent),
            )
        })
        .collect())
}

fn requirements_from_value(v: serde_json::Value) -> Result<Vec<Requirement>> {
    let list = match v {
        serde_json::Value::Array(a) => a,
        serde_json::Value::Object(mut o) => match o.remove("requirements") {
            Some(serde_json::Value::Array(a)) => a,
            _ => bail!("expected a list of requirements or `requirements: [...]`"),
        },
        _ => bail!("expected a list of requirements"),
    };
    let s = |o: &serde_json::Value, keys: &[&str]| -> String {
        keys.iter()
            .find_map(|k| o.get(*k))
            .map(|v| match v {
                serde_json::Value::String(s) => s.clone(),
                serde_json::Value::Null => String::new(),
                v => v.to_string(),
            })
            .unwrap_or_default()
    };
    list.iter()
        .map(|o| {
            let id = s(o, &["id", "requirement", "key"]);
            if id.trim().is_empty() {
                bail!("a requirement has no id: {o}");
            }
            Ok(make(
                &id,
                &s(o, &["title", "name", "summary"]),
                &s(o, &["risk", "risk_level"]),
                &s(o, &["parent"]),
            ))
        })
        .collect()
}

/// A run file and its contents, as given to [`Matrix::build`].
pub struct RunInput {
    pub run: TestRun,
    /// The file it was read from; relative trace and screenshot paths are taken from its folder.
    pub file: PathBuf,
}

impl RunInput {
    pub fn load(path: &Path) -> Result<Self> {
        Ok(Self {
            run: super::load_run(path)?,
            file: path.to_path_buf(),
        })
    }
}

/// One test's latest result.
#[derive(Debug, Clone, Serialize)]
pub struct TestEntry {
    pub name: String,
    /// `environment.project` (or `browser`) of its run, so the same test in Chrome and in Edge
    /// are two entries.
    pub project: String,
    pub outcome: Outcome,
    /// Masked failure or skip message.
    pub message: String,
    pub run: String,
    pub run_started: String,
    pub run_file: String,
    /// Links, relative to the matrix's folder when that can be worked out.
    pub trace: Option<String>,
    pub screenshot: Option<String>,
    pub requirements: Vec<String>,
}

impl TestEntry {
    pub fn label(&self) -> String {
        if self.project.is_empty() {
            self.name.clone()
        } else {
            format!("{} [{}]", self.name, self.project)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// Every covering test passed.
    Passed,
    /// Some passed, the rest were skipped (none failed).
    Partial,
    /// A covering test failed or errored.
    Failed,
    /// All covering tests were skipped.
    Skipped,
    /// No test covers it.
    NotTested,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Status::Passed => "passed",
            Status::Partial => "partly passed",
            Status::Failed => "failed",
            Status::Skipped => "skipped",
            Status::NotTested => "not tested",
        }
    }
    /// At least one covering test passed and none failed.
    pub fn has_pass(self) -> bool {
        matches!(self, Status::Passed | Status::Partial)
    }
    fn combine(items: impl IntoIterator<Item = Status>) -> Status {
        let v: Vec<Status> = items.into_iter().collect();
        if v.is_empty() {
            Status::NotTested
        } else if v.contains(&Status::Failed) {
            Status::Failed
        } else if v.iter().all(|s| *s == Status::Passed) {
            Status::Passed
        } else if v.iter().all(|s| *s == Status::NotTested) {
            Status::NotTested
        } else if v.iter().all(|s| *s == Status::Skipped) {
            Status::Skipped
        } else if v.iter().any(|s| s.has_pass()) {
            Status::Partial
        } else {
            Status::Skipped
        }
    }
    fn of(o: Outcome) -> Status {
        match o {
            Outcome::Passed => Status::Passed,
            Outcome::Failed | Outcome::Error => Status::Failed,
            Outcome::Skipped => Status::Skipped,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Row {
    pub requirement: Requirement,
    /// Indexes into [`Matrix::tests`].
    pub tests: Vec<usize>,
    pub status: Status,
    /// No test of its own; the status comes from its child requirements.
    pub via_children: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Matrix {
    pub rows: Vec<Row>,
    pub tests: Vec<TestEntry>,
    /// Tests that name no requirement (indexes into `tests`).
    pub untraced: Vec<usize>,
    /// Requirement IDs that tests name but the requirements file does not list, with the tests.
    pub unknown: BTreeMap<String, Vec<usize>>,
    /// Parents that are not in the requirements file.
    pub missing_parents: Vec<(String, String)>,
    pub runs: Vec<String>,
    pub generated_at: String,
}

impl Matrix {
    /// Build the matrix. `out_dir` is where the matrix files will be written (links to traces
    /// and screenshots are made relative to it). When several runs have the same test (same
    /// name and project), the run that started last wins; for equal start times, the later
    /// one in `runs`.
    pub fn build(reqs: &[Requirement], runs: &[RunInput], out_dir: &Path) -> Matrix {
        let mut order: Vec<usize> = (0..runs.len()).collect();
        order.sort_by(|a, b| run_started(&runs[*a].run).cmp(&run_started(&runs[*b].run)));
        let mut latest: BTreeMap<(String, String), TestEntry> = BTreeMap::new();
        for i in order {
            let RunInput { run, file } = &runs[i];
            let project = run
                .environment
                .get("project")
                .or_else(|| run.environment.get("browser"))
                .cloned()
                .unwrap_or_default();
            // the runner writes links relative to its report folder, which it records as the
            // `report_dir` property (relative to the results file)
            let dir = file.parent().unwrap_or(Path::new("."));
            let base_buf = run
                .properties
                .iter()
                .find(|(k, _)| k == "report_dir")
                .map(|(_, v)| dir.join(v))
                .unwrap_or_else(|| dir.to_path_buf());
            let base = base_buf.as_path();
            let link = |p: &Option<String>| -> Option<String> {
                let p = p.as_deref()?;
                if p.contains("://") {
                    return Some(p.to_string());
                }
                let full = if Path::new(p).is_absolute() {
                    PathBuf::from(p)
                } else {
                    base.join(p)
                };
                Some(relative_to(out_dir, &full))
            };
            for r in &run.results {
                // pneumatic_test names a project's result `test [project]` and sets the
                // project as its class name: that wins over the run-wide value
                let (name, project) = match r
                    .classname
                    .as_deref()
                    .and_then(|c| r.name.strip_suffix(&format!(" [{c}]")).map(|n| (n, c)))
                {
                    Some((n, c)) => (n.to_string(), c.to_string()),
                    None => (r.name.clone(), project.clone()),
                };
                let e = TestEntry {
                    name: name.clone(),
                    project: project.clone(),
                    outcome: r.outcome,
                    message: mask(r.message.lines().next().unwrap_or("")),
                    run: run.name.clone(),
                    run_started: run_started(run),
                    run_file: file.to_string_lossy().replace('\\', "/"),
                    trace: link(&r.trace),
                    screenshot: link(&r.screenshot),
                    requirements: requirement_ids(r).map(str::to_string).collect(),
                };
                latest.insert((name, project), e);
            }
        }
        let tests: Vec<TestEntry> = latest.into_values().collect();
        let known: BTreeSet<&str> = reqs.iter().map(|r| r.id.as_str()).collect();
        let mut by_req: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
        let mut untraced = Vec::new();
        let mut unknown: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for (i, t) in tests.iter().enumerate() {
            if t.requirements.is_empty() {
                untraced.push(i);
            }
            for id in &t.requirements {
                match known.get(id.as_str()) {
                    Some(k) => by_req.entry(k).or_default().push(i),
                    None => unknown.entry(id.clone()).or_default().push(i),
                }
            }
        }
        // direct status, then roll children up into requirements with no tests of their own
        let direct: BTreeMap<&str, Status> = reqs
            .iter()
            .map(|r| {
                let st = Status::combine(
                    by_req
                        .get(r.id.as_str())
                        .into_iter()
                        .flatten()
                        .map(|i| Status::of(tests[*i].outcome)),
                );
                (r.id.as_str(), st)
            })
            .collect();
        let mut children: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        let mut missing_parents = Vec::new();
        for r in reqs {
            if let Some(p) = &r.parent {
                if known.contains(p.as_str()) {
                    children.entry(p.as_str()).or_default().push(r.id.as_str());
                } else {
                    missing_parents.push((r.id.clone(), p.clone()));
                }
            }
        }
        fn rolled<'a>(
            id: &'a str,
            direct: &BTreeMap<&'a str, Status>,
            children: &BTreeMap<&'a str, Vec<&'a str>>,
            seen: &mut Vec<&'a str>,
        ) -> Status {
            let own = direct.get(id).copied().unwrap_or(Status::NotTested);
            if own != Status::NotTested || seen.contains(&id) {
                return own;
            }
            let Some(kids) = children.get(id) else {
                return own;
            };
            seen.push(id);
            let st = Status::combine(kids.iter().map(|k| rolled(k, direct, children, seen)));
            seen.pop();
            st
        }
        let rows = reqs
            .iter()
            .map(|r| {
                let tests_of = by_req.get(r.id.as_str()).cloned().unwrap_or_default();
                let status = rolled(&r.id, &direct, &children, &mut Vec::new());
                Row {
                    requirement: r.clone(),
                    via_children: tests_of.is_empty() && status != Status::NotTested,
                    tests: tests_of,
                    status,
                }
            })
            .collect();
        Matrix {
            rows,
            tests,
            untraced,
            unknown,
            missing_parents,
            runs: runs
                .iter()
                .map(|r| r.file.to_string_lossy().replace('\\', "/"))
                .collect(),
            generated_at: super::now(),
        }
    }

    /// Requirements at or above `level` with no passing test (not tested, failed, or only
    /// skipped). `None` turns the gate off.
    pub fn gate(&self, level: Option<Risk>) -> Vec<&Row> {
        let Some(level) = level else {
            return Vec::new();
        };
        self.rows
            .iter()
            .filter(|r| r.requirement.risk >= level && !r.status.has_pass())
            .collect()
    }

    pub fn count(&self, s: Status) -> usize {
        self.rows.iter().filter(|r| r.status == s).count()
    }

    /// One line for the console.
    pub fn summary(&self) -> String {
        format!(
            "{} requirement(s): {} passed, {} partly passed, {} failed, {} skipped, {} not tested; {} test(s), {} with no requirement, {} unknown requirement ID(s)",
            self.rows.len(),
            self.count(Status::Passed),
            self.count(Status::Partial),
            self.count(Status::Failed),
            self.count(Status::Skipped),
            self.count(Status::NotTested),
            self.tests.len(),
            self.untraced.len(),
            self.unknown.len()
        )
    }

    pub fn csv(&self) -> String {
        let mut s = String::from(
            "requirement_id,title,risk,parent,status,tests,outcomes,evidence,flags\r\n",
        );
        for r in &self.rows {
            let q = &r.requirement;
            let tests: Vec<String> = r.tests.iter().map(|i| self.tests[*i].label()).collect();
            let outcomes: Vec<String> = r
                .tests
                .iter()
                .map(|i| format!("{:?}", self.tests[*i].outcome).to_ascii_lowercase())
                .collect();
            let evidence: Vec<String> = r
                .tests
                .iter()
                .flat_map(|i| {
                    let t = &self.tests[*i];
                    t.trace.iter().chain(t.screenshot.iter()).cloned()
                })
                .collect();
            let _ = write!(
                s,
                "{},{},{},{},{},{},{},{},{}\r\n",
                csv_field(&q.id),
                csv_field(&mask(&q.title)),
                q.risk.label(),
                csv_field(q.parent.as_deref().unwrap_or("")),
                r.status.label(),
                csv_field(&tests.join("; ")),
                csv_field(&outcomes.join("; ")),
                csv_field(&evidence.join("; ")),
                csv_field(&self.flags(r).join("; "))
            );
        }
        for i in &self.untraced {
            let t = &self.tests[*i];
            let _ = write!(
                s,
                ",,,,{},{},{},,test has no requirement\r\n",
                format!("{:?}", t.outcome).to_ascii_lowercase(),
                csv_field(&t.label()),
                format!("{:?}", t.outcome).to_ascii_lowercase()
            );
        }
        for (id, ts) in &self.unknown {
            let names: Vec<String> = ts.iter().map(|i| self.tests[*i].label()).collect();
            let _ = write!(
                s,
                "{},,,,,{},,,requirement not in the requirements file\r\n",
                csv_field(id),
                csv_field(&names.join("; "))
            );
        }
        s
    }

    fn flags(&self, r: &Row) -> Vec<String> {
        let mut f = Vec::new();
        match r.status {
            Status::NotTested => f.push("no test".to_string()),
            Status::Failed => f.push("a test failed".into()),
            Status::Skipped => f.push("only skipped tests".into()),
            Status::Partial => f.push("some tests skipped".into()),
            Status::Passed => {}
        }
        if r.via_children {
            f.push("status from child requirements".into());
        }
        if r.requirement.risk_unset {
            f.push("no risk given (counted as high)".into());
        }
        if let Some(p) = &r.requirement.parent
            && self.missing_parents.iter().any(|(_, mp)| mp == p)
        {
            f.push(format!("parent {p} not in the file"));
        }
        f
    }

    /// A self-contained HTML page.
    pub fn html(&self, title: &str, gate: Option<Risk>) -> String {
        let e = html_escape;
        let failing = self.gate(gate);
        let mut h = String::new();
        let _ = write!(
            h,
            r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><title>{t}</title>
<meta name="viewport" content="width=device-width, initial-scale=1">
<style>
body{{font:14px/1.45 system-ui,Segoe UI,sans-serif;margin:24px;color:#1d1d1f;background:#fafafa}}
h1{{font-size:20px;margin:0 0 4px}} h2{{font-size:16px;margin:22px 0 8px}} .sub{{color:#555;margin-bottom:12px}}
table{{border-collapse:collapse;width:100%;background:#fff;border:1px solid #e3e3e3}}
th,td{{text-align:left;padding:6px 9px;border-bottom:1px solid #eee;vertical-align:top}}
th{{background:#f3f3f3;font-weight:600;font-size:12px;color:#444}}
.passed{{color:#1a7f37}} .failed,.error,.not_tested{{color:#cf222e;font-weight:600}} .skipped,.partial{{color:#8a6d00}}
.high{{font-weight:600}} .flag{{color:#8a6d00;font-size:12px}} .gate{{background:#ffebe9;border:1px solid #cf222e;padding:8px 12px;border-radius:6px}}
ul{{margin:0;padding-left:18px}} a{{color:#0969da}} .msg{{font-family:ui-monospace,Consolas,monospace;font-size:12px;color:#444}}
</style></head><body>
<h1>{t}</h1>
<div class="sub">Generated {gen} from {nruns} run file(s). {summary}</div>
"#,
            t = e(title),
            gen = e(&self.generated_at),
            nruns = self.runs.len(),
            summary = e(&self.summary()),
        );
        if let Some(level) = gate {
            if failing.is_empty() {
                let _ = writeln!(
                    h,
                    "<p class=\"sub\">Gate: every requirement of {} risk or higher has a passing test.</p>",
                    level.label()
                );
            } else {
                let ids: Vec<String> = failing
                    .iter()
                    .map(|r| format!("{} ({})", r.requirement.id, r.status.label()))
                    .collect();
                let _ = writeln!(
                    h,
                    "<p class=\"gate\">Gate failed: {} requirement(s) of {} risk or higher have no passing test: {}</p>",
                    failing.len(),
                    level.label(),
                    e(&ids.join(", "))
                );
            }
        }
        h.push_str("<table><thead><tr><th>Requirement</th><th>Risk</th><th>Status</th><th>Tests (latest result)</th><th>Evidence</th></tr></thead><tbody>\n");
        for r in &self.rows {
            let q = &r.requirement;
            let status_class = match r.status {
                Status::Passed => "passed",
                Status::Partial => "partial",
                Status::Failed => "failed",
                Status::Skipped => "skipped",
                Status::NotTested => "not_tested",
            };
            let mut tests = String::new();
            let mut ev = String::new();
            for i in &r.tests {
                let t = &self.tests[*i];
                let o = format!("{:?}", t.outcome).to_ascii_lowercase();
                let _ = write!(
                    tests,
                    "<li>{} <span class=\"{o}\">{o}</span>{}</li>",
                    e(&t.label()),
                    if t.message.is_empty() || t.outcome == Outcome::Passed {
                        String::new()
                    } else {
                        format!(" <span class=\"msg\">{}</span>", e(&t.message))
                    }
                );
                let mut links = Vec::new();
                if let Some(p) = &t.trace {
                    links.push(format!("<a href=\"{}\">trace</a>", link_attr(p)));
                }
                if let Some(p) = &t.screenshot {
                    links.push(format!("<a href=\"{}\">screenshot</a>", link_attr(p)));
                }
                if !links.is_empty() {
                    let _ = write!(ev, "<li>{}: {}</li>", e(&t.name), links.join(" "));
                }
            }
            let flags = self.flags(r);
            let _ = writeln!(
                h,
                "<tr><td><b>{}</b>{}{}{}</td><td class=\"{}\">{}</td><td class=\"{status_class}\">{}</td><td><ul>{tests}</ul></td><td><ul>{ev}</ul></td></tr>",
                e(&q.id),
                if q.title.is_empty() {
                    String::new()
                } else {
                    format!("<br>{}", e(&mask(&q.title)))
                },
                q.parent
                    .as_ref()
                    .map(|p| format!("<br><span class=\"flag\">parent {}</span>", e(p)))
                    .unwrap_or_default(),
                if flags.is_empty() {
                    String::new()
                } else {
                    format!("<br><span class=\"flag\">{}</span>", e(&flags.join("; ")))
                },
                q.risk.label(),
                q.risk.label(),
                r.status.label()
            );
        }
        h.push_str("</tbody></table>\n");
        if !self.untraced.is_empty() {
            h.push_str("<h2>Tests with no requirement</h2><ul>\n");
            for i in &self.untraced {
                let t = &self.tests[*i];
                let o = format!("{:?}", t.outcome).to_ascii_lowercase();
                let _ = writeln!(
                    h,
                    "<li>{} <span class=\"{o}\">{o}</span></li>",
                    e(&t.label())
                );
            }
            h.push_str("</ul>\n");
        }
        if !self.unknown.is_empty() {
            h.push_str("<h2>Requirement IDs not in the requirements file</h2><ul>\n");
            for (id, ts) in &self.unknown {
                let names: Vec<String> = ts.iter().map(|i| self.tests[*i].label()).collect();
                let _ = writeln!(
                    h,
                    "<li><b>{}</b> named by {}</li>",
                    e(id),
                    e(&names.join(", "))
                );
            }
            h.push_str("</ul>\n");
        }
        h.push_str("<h2>Run files</h2><ul>\n");
        for r in &self.runs {
            let _ = writeln!(h, "<li>{}</li>", e(r));
        }
        h.push_str("</ul>\n</body></html>\n");
        h
    }

    /// Write `traceability.html`, `.csv` and `.json` into `dir`.
    pub fn write(&self, dir: &Path, title: &str, gate: Option<Risk>) -> Result<Vec<PathBuf>> {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        let html = dir.join("traceability.html");
        let csv = dir.join("traceability.csv");
        let json = dir.join("traceability.json");
        std::fs::write(&html, self.html(title, gate))?;
        std::fs::write(&csv, self.csv())?;
        let mut masked = self.clone();
        for r in &mut masked.rows {
            r.requirement.title = mask(&r.requirement.title);
        }
        std::fs::write(&json, serde_json::to_string_pretty(&masked)?)?;
        Ok(vec![html, csv, json])
    }
}

/// Only relative links and http(s)/file URLs; anything else becomes `#`.
fn link_attr(u: &str) -> String {
    let lower = u.trim().to_ascii_lowercase();
    let scheme = lower.split_once(':').map(|x| x.0).unwrap_or("");
    let ok = !lower.contains(':')
        || matches!(scheme, "http" | "https" | "file")
        || (scheme.len() == 1 && scheme.chars().all(|c| c.is_ascii_alphabetic()));
    if ok {
        html_escape(&u.replace('\\', "/"))
    } else {
        "#".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::report::TestResult;

    fn reqs() -> Vec<Requirement> {
        requirements_from_csv(
            "ID,Title,Risk Level,Parent\n\
             REQ-1,Shows the patient banner,high,\n\
             REQ-2,Prints the MAR,high,REQ-1\n\
             REQ-3,Sorts by date,low,\n\
             REQ-4,Untested high risk,High,\n\
             REQ-5,Only skipped,medium,\n\
             REQ-6,No risk column value,,\n\
             REQ-7,Parent rolls up,high,\n\
             REQ-8,Child of 7,low,REQ-7\n\
             REQ-9,Orphan,low,REQ-404\n",
        )
        .unwrap()
    }

    fn input(name: &str, ts: &str, project: &str, results: Vec<TestResult>) -> RunInput {
        let mut run = TestRun::new(name);
        run.timestamp = ts.into();
        if !project.is_empty() {
            run.environment.insert("project".into(), project.into());
        }
        run.results = results;
        RunInput {
            run,
            file: PathBuf::from(format!("results/{name}.json")),
        }
    }

    #[test]
    fn statuses_flags_latest_and_gate() {
        let old = input(
            "old",
            "2026-12-16T10:00:00",
            "",
            vec![
                TestResult::failed("banner", 1.0, "old failure").with_requirements(&["REQ-1"]),
                TestResult::passed("sort", 1.0).with_requirements(&["REQ-3"]),
            ],
        );
        let new = input(
            "new",
            "2026-12-17T10:00:00",
            "",
            vec![
                TestResult::passed("banner", 1.0)
                    .with_requirements(&["REQ-1", "ado:77"])
                    .with_trace("traces/banner/index.html"),
                TestResult::failed("mar", 1.0, "SSN 123-45-6789 on page")
                    .with_requirements(&["REQ-2"]),
                TestResult::skipped("skip", "later").with_requirements(&["REQ-5"]),
                TestResult::passed("child", 1.0).with_requirements(&["REQ-8"]),
                TestResult::passed("stray", 1.0),
                TestResult::passed("typo", 1.0).with_requirements(&["REQ-99"]),
            ],
        );
        // later run given first: start time decides, not order
        let m = Matrix::build(&reqs(), &[new, old], Path::new("out"));
        let st = |id: &str| {
            m.rows
                .iter()
                .find(|r| r.requirement.id == id)
                .unwrap()
                .status
        };
        assert_eq!(st("REQ-1"), Status::Passed);
        assert_eq!(st("REQ-2"), Status::Failed);
        assert_eq!(st("REQ-3"), Status::Passed);
        assert_eq!(st("REQ-4"), Status::NotTested);
        assert_eq!(st("REQ-5"), Status::Skipped);
        assert_eq!(st("REQ-6"), Status::NotTested);
        assert_eq!(st("REQ-7"), Status::Passed);
        assert!(
            m.rows
                .iter()
                .find(|r| r.requirement.id == "REQ-7")
                .unwrap()
                .via_children
        );
        let r6 = m.rows.iter().find(|r| r.requirement.id == "REQ-6").unwrap();
        assert!(r6.requirement.risk_unset && r6.requirement.risk == Risk::High);
        assert_eq!(m.untraced.len(), 1);
        assert_eq!(m.tests[m.untraced[0]].name, "stray");
        assert!(m.unknown.contains_key("REQ-99"));
        assert_eq!(
            m.missing_parents,
            vec![("REQ-9".to_string(), "REQ-404".to_string())]
        );
        let gate: Vec<&str> = m
            .gate(Some(Risk::High))
            .iter()
            .map(|r| r.requirement.id.as_str())
            .collect();
        assert_eq!(gate, ["REQ-2", "REQ-4", "REQ-6"]);
        assert_eq!(m.gate(Some(Risk::Medium)).len(), 4);
        assert!(m.gate(None).is_empty());
        let banner = m.tests.iter().find(|t| t.name == "banner").unwrap();
        assert_eq!(
            banner.trace.as_deref(),
            Some("../results/traces/banner/index.html")
        );
        let csv = m.csv();
        assert!(
            csv.contains("REQ-4,Untested high risk,high,,not tested"),
            "{csv}"
        );
        assert!(csv.contains("test has no requirement"));
        let html = m.html("Matrix <x>", Some(Risk::High));
        assert!(html.contains("Gate failed: 3 requirement(s)"));
        assert!(html.contains("Matrix &lt;x&gt;"));
        assert!(!html.contains("123-45-6789") && !csv.contains("123-45-6789"));
        assert!(html.contains("href=\"../results/traces/banner/index.html\""));
    }

    #[test]
    fn runner_projects_come_from_each_result() {
        let mut a = TestResult::passed("login [chrome]", 1.0).with_requirements(&["REQ-1"]);
        a.classname = Some("chrome".into());
        let mut b = TestResult::failed("login [edge]", 1.0, "x").with_requirements(&["REQ-1"]);
        b.classname = Some("edge".into());
        let run = input("t", "2026-12-17T10:00:00Z", "chrome, edge", vec![a, b]);
        let m = Matrix::build(&reqs()[..1], &[run], Path::new("."));
        let labels: Vec<String> = m.tests.iter().map(TestEntry::label).collect();
        assert_eq!(labels, ["login [chrome]", "login [edge]"]);
    }

    #[test]
    fn projects_are_separate_and_any_failure_fails() {
        let chrome = input(
            "c",
            "2026-12-17T10:00:00",
            "chrome",
            vec![TestResult::passed("t", 1.0).with_requirements(&["REQ-1"])],
        );
        let edge = input(
            "e",
            "2026-12-17T10:00:00",
            "edge",
            vec![TestResult::failed("t", 1.0, "x").with_requirements(&["REQ-1"])],
        );
        let m = Matrix::build(&reqs()[..1], &[chrome, edge], Path::new("."));
        assert_eq!(m.tests.len(), 2);
        assert_eq!(m.rows[0].status, Status::Failed);
        assert_eq!(m.tests[0].label(), "t [chrome]");
    }

    #[test]
    fn yaml_and_json_requirements() {
        let y = requirements_from_value(
            serde_norway::from_str(
                "requirements:\n  - id: REQ-1\n    title: Banner\n    risk: high\n  - {id: REQ-2, risk: 2, parent: REQ-1}\n",
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(y[1].risk, Risk::Medium);
        assert_eq!(y[1].parent.as_deref(), Some("REQ-1"));
        let j = requirements_from_value(
            serde_json::from_str(r#"[{"id":"A","title":"t","risk":"low"}]"#).unwrap(),
        )
        .unwrap();
        assert_eq!(j[0].risk, Risk::Low);
        assert!(requirements_from_csv("title\nx\n").is_err());
    }
}
