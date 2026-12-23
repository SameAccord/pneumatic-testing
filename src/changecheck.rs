//! Score a baseline drill: an app shipped in two versions with every difference written down
//! (`changes.json`), the suite recorded on the old version and run on the new one. This reads
//! what that run wrote (locator drift, the redesign report, the results file and the grid
//! reports) and says, change by change, how it was caught, or that it was missed.
//!
//! The demo sites carry one such app: `demo-sites/baseline/` (Order desk 1.0 and 1.1, twelve
//! changes in `CHANGES.md`); `docs/demo-sites.md` has the commands. Nothing here drives a
//! browser: it only reads files, so it can be checked without one.
//!
//! How a change can be caught:
//!
//! | label | evidence |
//! |---|---|
//! | `healed` | a selector in the change's list was healed and accepted on its score (or approved) |
//! | `flagged for approval` | a selector was healed with a low score: the test waits for a person |
//! | `flagged missing` | the feature inventory lists the feature as gone, or a test failed on it as a missing feature |
//! | `flow changed` | a test of the change failed as a changed flow, or the inventory lists a new page or a gone link |
//! | `new feature listed` | the inventory lists the feature as new (it needs a test) |
//! | `visual mismatch` | a masked visual check of that name failed |
//! | `data mismatch` | a grid check found the value, row or column difference |
//! | `missed` | none of the above |

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::baseline::RedesignReport;
use crate::grid::{GridCompareOptions, GridData, GridReport};
use crate::report::{Outcome, TestRun};
use crate::selfheal::{Approval, Drift};
use crate::triage::FailureKind;

/// The written list of changes between two versions.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChangeList {
    pub app: String,
    pub from: String,
    pub to: String,
    pub changes: Vec<Change>,
}

impl ChangeList {
    pub fn load(path: &Path) -> Result<Self> {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))
    }
}

/// One change, and where its traces would show.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Change {
    pub id: String,
    /// `redesign`, `functionality` or `data`
    pub kind: String,
    pub page: String,
    pub what: String,
    /// the labels this change should be caught as (any one is enough)
    pub expect: Vec<String>,
    pub evidence: Evidence,
}

/// Where a change can show up in a run's output.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Evidence {
    /// selectors the old tests use for the changed element
    pub selectors: Vec<String>,
    /// visual check names
    pub visual: Vec<String>,
    /// words in the name of a feature the inventory lists as gone
    pub features_missing: Vec<String>,
    /// words in the name of a feature the inventory lists as new
    pub features_added: Vec<String>,
    /// page keys the inventory lists as new
    pub pages_added: Vec<String>,
    /// tests that exercise the change
    pub tests: Vec<String>,
    pub grid: Vec<GridEvidence>,
}

/// A difference a grid check should report.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GridEvidence {
    /// `value`, `format`, `missing_row`, `extra_row`, `page_column` (on the page, not in the
    /// record) or `expected_column` (in the record, gone from the page)
    pub kind: String,
    /// the column, when it matters
    pub column: String,
}

/// What a run left behind.
#[derive(Debug, Clone, Default)]
pub struct Inputs {
    pub drift: Vec<Drift>,
    pub redesign: Option<RedesignReport>,
    pub run: Option<TestRun>,
    pub grids: Vec<GridReport>,
    /// files that were looked for and not found (said in the report, so a missing file is
    /// not taken for a clean run)
    pub absent: Vec<String>,
}

impl Inputs {
    /// Read a run's output folder: `drift.json`, `redesign/redesign-report.json`, the results
    /// file (`results` or `<output>/results.json`) and every `*.json` grid report in
    /// `grid_dir` (default `<output>/grid`).
    pub fn load(output: &Path, results: Option<&Path>, grid_dir: Option<&Path>) -> Result<Self> {
        let mut i = Inputs::default();
        let mut read = |p: PathBuf| -> Result<Option<String>> {
            if p.is_file() {
                Ok(Some(
                    std::fs::read_to_string(&p)
                        .with_context(|| format!("reading {}", p.display()))?,
                ))
            } else {
                i.absent.push(p.display().to_string());
                Ok(None)
            }
        };
        let drift = read(output.join("drift.json"))?;
        let redesign = read(output.join("redesign").join("redesign-report.json"))?;
        let run = read(
            results
                .map(Path::to_path_buf)
                .unwrap_or_else(|| output.join("results.json")),
        )?;
        if let Some(t) = drift {
            i.drift = serde_json::from_str(&t).context("parsing drift.json")?;
        }
        if let Some(t) = redesign {
            i.redesign = Some(serde_json::from_str(&t).context("parsing redesign-report.json")?);
        }
        if let Some(t) = run {
            i.run = Some(serde_json::from_str(&t).context("parsing the results file")?);
        }
        let gdir = grid_dir
            .map(Path::to_path_buf)
            .unwrap_or_else(|| output.join("grid"));
        match std::fs::read_dir(&gdir) {
            Ok(entries) => {
                let mut files: Vec<PathBuf> = entries
                    .filter_map(|e| e.ok().map(|e| e.path()))
                    .filter(|p| p.extension().is_some_and(|x| x == "json"))
                    .filter(|p| {
                        p.file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| n.ends_with("-report.json"))
                    })
                    .collect();
                files.sort();
                for p in files {
                    let t = std::fs::read_to_string(&p)?;
                    i.grids.push(
                        serde_json::from_str(&t)
                            .with_context(|| format!("parsing {}", p.display()))?,
                    );
                }
            }
            Err(_) => i.absent.push(gdir.display().to_string()),
        }
        Ok(i)
    }

    /// Every heal seen, from `drift.json` and the redesign report, once each.
    fn all_drift(&self) -> Vec<&Drift> {
        let mut seen = BTreeSet::new();
        let from_report = self.redesign.iter().flat_map(|r| {
            r.moved
                .iter()
                .chain(&r.renamed)
                .chain(&r.pending)
                .chain(&r.not_found)
        });
        self.drift
            .iter()
            .chain(from_report)
            .filter(|d| seen.insert((d.selector.clone(), d.healed_to.clone())))
            .collect()
    }
}

/// How one change came out.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Score {
    pub id: String,
    pub kind: String,
    pub what: String,
    pub expect: Vec<String>,
    /// how it was caught (empty: missed)
    pub caught: Vec<String>,
    /// the evidence, one line each
    pub why: Vec<String>,
}

impl Score {
    pub fn missed(&self) -> bool {
        self.caught.is_empty()
    }
    /// Caught in one of the ways the change list expects.
    pub fn as_expected(&self) -> bool {
        self.caught.iter().any(|c| self.expect.contains(c))
    }
    pub fn verdict(&self) -> &'static str {
        if self.missed() {
            "missed"
        } else if self.expect.is_empty() || self.as_expected() {
            "caught"
        } else {
            "caught another way"
        }
    }
}

fn words_in(hay: &str, needle: &str) -> bool {
    hay.to_lowercase().contains(&needle.to_lowercase())
}

fn add(caught: &mut Vec<String>, label: &str) {
    if !caught.iter().any(|c| c == label) {
        caught.push(label.into());
    }
}

/// Score every change against what the run left behind.
pub fn score(list: &ChangeList, inputs: &Inputs) -> Vec<Score> {
    let drift = inputs.all_drift();
    let features = inputs.redesign.as_ref().and_then(|r| r.features.as_ref());
    let failures = inputs
        .redesign
        .iter()
        .flat_map(|r| r.missing.iter().chain(&r.flow_changed).chain(&r.other));
    let failures: Vec<_> = failures.collect();
    let failed_results: Vec<_> = inputs
        .run
        .iter()
        .flat_map(|r| &r.results)
        .filter(|r| matches!(r.outcome, Outcome::Failed | Outcome::Error))
        .collect();
    list.changes
        .iter()
        .map(|c| {
            let e = &c.evidence;
            let mut caught = Vec::new();
            let mut why = Vec::new();
            for d in &drift {
                if !e.selectors.contains(&d.selector) {
                    continue;
                }
                let label = match d.approval {
                    Approval::Pending => "flagged for approval",
                    Approval::Auto | Approval::Approved => "healed",
                };
                add(&mut caught, label);
                why.push(format!(
                    "`{}` healed to `{}` (score {:.2}, {})",
                    d.selector, d.healed_to, d.score, label
                ));
            }
            if let Some(f) = features {
                for m in &f.missing {
                    let name = m.feature.title().to_string();
                    if e.features_missing.iter().any(|w| words_in(&name, w)) {
                        add(&mut caught, "flagged missing");
                        why.push(format!("inventory: `{}` gone from `{}`", name, m.page));
                    }
                }
                for a in &f.added {
                    let name = a.feature.title().to_string();
                    if e.features_added.iter().any(|w| words_in(&name, w)) {
                        add(&mut caught, "new feature listed");
                        why.push(format!("inventory: new `{}` on `{}`", name, a.page));
                    }
                }
                for p in &f.pages_added {
                    if e.pages_added.iter().any(|w| p == w) {
                        add(&mut caught, "flow changed");
                        why.push(format!("inventory: new page `{p}`"));
                    }
                }
            }
            for f in &failures {
                if !e.tests.iter().any(|t| words_in(&f.test, t)) {
                    continue;
                }
                let label = match f.triage.kind {
                    FailureKind::MissingFeature => "flagged missing",
                    _ => "flow changed",
                };
                add(&mut caught, label);
                why.push(format!(
                    "test `{}` failed: {} ({})",
                    f.test,
                    f.triage.kind.label(),
                    f.triage.reason
                ));
            }
            for r in &failed_results {
                for v in &e.visual {
                    if words_in(&r.message, v) || words_in(&r.details, v) {
                        add(&mut caught, "visual mismatch");
                        why.push(format!("visual check `{v}` failed in `{}`", r.name));
                    }
                }
                // a test of the change failed but no redesign report sorted it
                if failures.is_empty() && e.tests.iter().any(|t| words_in(&r.name, t)) {
                    add(&mut caught, "flow changed");
                    why.push(format!(
                        "test `{}` failed: {}",
                        r.name,
                        first_line(&r.message)
                    ));
                }
            }
            for g in &inputs.grids {
                for want in &e.grid {
                    for line in grid_hits(g, want) {
                        add(&mut caught, "data mismatch");
                        why.push(line);
                    }
                }
            }
            Score {
                id: c.id.clone(),
                kind: c.kind.clone(),
                what: c.what.clone(),
                expect: c.expect.clone(),
                caught,
                why,
            }
        })
        .collect()
}

fn first_line(s: &str) -> &str {
    s.lines().next().unwrap_or("")
}

/// The lines of a grid report that show this difference.
fn grid_hits(g: &GridReport, want: &GridEvidence) -> Vec<String> {
    let col = |c: &str| want.column.is_empty() || c.eq_ignore_ascii_case(&want.column);
    match want.kind.as_str() {
        "page_column" => g
            .unmatched_page_columns
            .iter()
            .filter(|c| col(c))
            .map(|c| {
                format!(
                    "grid `{}`: column `{c}` is on the page, not in the record",
                    g.name
                )
            })
            .collect(),
        "expected_column" => g
            .unmatched_expected_columns
            .iter()
            .filter(|c| col(c))
            .map(|c| {
                format!(
                    "grid `{}`: recorded column `{c}` is gone from the page",
                    g.name
                )
            })
            .collect(),
        kind => g
            .issues
            .iter()
            .filter(|i| i.kind == kind && col(&i.column))
            .map(|i| format!("grid `{}`: {}", g.name, i.line()))
            .collect(),
    }
}

/// The scores as a Markdown report: a table, then the evidence per change.
pub fn to_markdown(list: &ChangeList, scores: &[Score], inputs: &Inputs) -> String {
    let caught = scores.iter().filter(|s| !s.missed()).count();
    let mut s = format!(
        "# Baseline drill: {} {} to {}\n\n**{caught} of {} changes caught**, {} as expected.\n\n",
        list.app,
        list.from,
        list.to,
        scores.len(),
        scores.iter().filter(|s| s.as_expected()).count()
    );
    s.push_str("| Id | Kind | Change | Caught as | Verdict |\n|---|---|---|---|---|\n");
    for x in scores {
        s.push_str(&format!(
            "| {} | {} | {} | {} | {} |\n",
            x.id,
            x.kind,
            x.what.replace('|', "/"),
            if x.caught.is_empty() {
                "missed".to_string()
            } else {
                x.caught.join(", ")
            },
            x.verdict()
        ));
    }
    s.push_str("\n## Evidence\n\n");
    for x in scores {
        if x.why.is_empty() {
            s.push_str(&format!(
                "- **{}**: nothing in the run's output (expected: {})\n",
                x.id,
                x.expect.join(" or ")
            ));
        }
        for w in &x.why {
            s.push_str(&format!("- **{}**: {w}\n", x.id));
        }
    }
    if !inputs.absent.is_empty() {
        s.push_str("\n## Not found\n\nThese were looked for and missing, so their kind of evidence could not count:\n\n");
        for a in &inputs.absent {
            s.push_str(&format!("- `{a}`\n"));
        }
    }
    s
}

// ---------- recording a grid on the old version, comparing on the new ----------

/// A table read on the old version as records (header to cell), blank headers left out:
/// what the new version's table is compared with.
pub fn grid_record(g: &GridData) -> Vec<Map<String, Value>> {
    g.rows
        .iter()
        .map(|r| {
            g.headers
                .iter()
                .zip(&r.cells)
                .filter(|(h, _)| !h.trim().is_empty())
                .map(|(h, c)| (h.clone(), Value::String(c.clone())))
                .collect()
        })
        .collect()
}

/// Compare options for a recorded table: rows lined up by `key`, blank headers (action
/// columns) left out.
pub fn grid_options(key: &[&str]) -> GridCompareOptions {
    GridCompareOptions {
        key: key.iter().map(|k| k.to_string()).collect(),
        ignore: vec![String::new()],
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::{Feature, FeatureDiff, FeatureRef};
    use crate::grid::compare_grid;
    use crate::report::TestResult;
    use crate::triage::Triage;

    const DEMO: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/demo-sites/baseline");

    fn changes() -> ChangeList {
        ChangeList::load(&Path::new(DEMO).join("changes.json")).unwrap()
    }

    /// The orders table of a version, read from its HTML the way a browser would see it
    /// (the table is static: no script fills it).
    fn table(version: &str) -> GridData {
        let html =
            std::fs::read_to_string(Path::new(DEMO).join(version).join("index.html")).unwrap();
        let start = html.find("data-testid=\"orders\"").unwrap();
        let end = start + html[start..].find("</table>").unwrap();
        let t = &html[start..end];
        let cells = |row: &str, tag: &str| -> Vec<String> {
            let open = format!("<{tag}");
            let close = format!("</{tag}>");
            let mut out = Vec::new();
            let mut rest = row;
            while let Some(i) = rest.find(&open) {
                let after = &rest[i..];
                let body_start = after.find('>').unwrap() + 1;
                let body_end = after.find(&close).unwrap();
                let inner = &after[body_start..body_end];
                // drop inner tags (the View link)
                let mut text = String::new();
                let mut in_tag = false;
                for ch in inner.chars() {
                    match ch {
                        '<' => in_tag = true,
                        '>' => in_tag = false,
                        c if !in_tag => text.push(c),
                        _ => {}
                    }
                }
                out.push(text.trim().to_string());
                rest = &after[body_end + close.len()..];
            }
            out
        };
        let head_end = t.find("</thead>").unwrap();
        let headers = cells(&t[..head_end], "th");
        let body = &t[head_end..];
        let rows: Vec<Vec<String>> = body
            .split("<tr>")
            .skip(1)
            .map(|r| cells(r, "td"))
            .filter(|r| !r.is_empty())
            .collect();
        let h: Vec<&str> = headers.iter().map(String::as_str).collect();
        let r: Vec<Vec<&str>> = rows
            .iter()
            .map(|r| r.iter().map(String::as_str).collect())
            .collect();
        let rr: Vec<&[&str]> = r.iter().map(Vec::as_slice).collect();
        GridData::from_rows(&h, &rr)
    }

    #[test]
    fn the_change_list_is_complete() {
        let l = changes();
        assert_eq!(l.changes.len(), 12);
        let ids: BTreeSet<&str> = l.changes.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids.len(), 12, "ids are unique");
        for c in &l.changes {
            assert!(
                !c.expect.is_empty(),
                "{} says how it should be caught",
                c.id
            );
            let e = &c.evidence;
            assert!(
                !(e.selectors.is_empty()
                    && e.visual.is_empty()
                    && e.features_missing.is_empty()
                    && e.features_added.is_empty()
                    && e.pages_added.is_empty()
                    && e.tests.is_empty()
                    && e.grid.is_empty()),
                "{} has somewhere to look",
                c.id
            );
        }
        let md = std::fs::read_to_string(Path::new(DEMO).join("CHANGES.md")).unwrap();
        for id in ids {
            assert!(md.contains(&format!("| {id} |")), "CHANGES.md lists {id}");
        }
    }

    #[test]
    fn the_two_versions_differ_as_written() {
        let old = table("v1.0");
        let new = table("v1.1");
        assert_eq!(
            old.headers,
            ["Order", "Customer", "Item", "Qty", "Total", ""]
        );
        assert_eq!(
            new.headers,
            ["Order", "Customer", "Item", "Status", "Total", ""]
        );
        assert_eq!((old.rows.len(), new.rows.len()), (6, 5));
        for f in [
            "index.html",
            "new.html",
            "order.html",
            "done.html",
            "reports.html",
        ] {
            for v in ["v1.0", "v1.1"] {
                assert!(Path::new(DEMO).join(v).join(f).is_file(), "{v}/{f}");
            }
        }
        let new_html = std::fs::read_to_string(Path::new(DEMO).join("v1.1/index.html")).unwrap();
        assert!(!new_html.contains("Export CSV") && !new_html.contains("id=\"search\""));
        let order = std::fs::read_to_string(Path::new(DEMO).join("v1.1/order.html")).unwrap();
        assert!(order.contains("Duplicate order"));
        assert!(Path::new(DEMO).join("v1.1/review.html").is_file());
        assert!(!Path::new(DEMO).join("v1.0/review.html").exists());
    }

    #[test]
    fn the_grid_check_catches_every_data_change() {
        let record = grid_record(&table("v1.0"));
        assert_eq!(record.len(), 6);
        assert!(!record[0].contains_key(""), "the View column is left out");
        // the old version against itself: clean
        let same =
            compare_grid("orders", &table("v1.0"), &record, &grid_options(&["Order"])).unwrap();
        assert!(
            same.ok() && same.unmatched_page_columns.is_empty(),
            "{}",
            same.summary(10)
        );
        let g = compare_grid("orders", &table("v1.1"), &record, &grid_options(&["Order"])).unwrap();
        let inputs = Inputs {
            grids: vec![g],
            ..Default::default()
        };
        let scores = score(&changes(), &inputs);
        for id in ["D1", "D2", "D3", "D4"] {
            let s = scores.iter().find(|s| s.id == id).unwrap();
            assert_eq!(s.caught, ["data mismatch"], "{id}: {:?}", s.why);
            assert_eq!(s.verdict(), "caught");
        }
        // one value issue only (the 48.00 to 52.00 total), and the masked report shows no
        // customer name
        let g = &inputs.grids[0];
        assert_eq!(g.counts.get("value"), Some(&1), "{}", g.summary(10));
        assert_eq!(g.counts.get("missing_row"), Some(&1));
        let json = serde_json::to_string(g).unwrap();
        assert!(!json.contains("Morgan Diaz"), "{json}");
        // nothing else counts as caught from a grid alone
        assert!(
            scores
                .iter()
                .filter(|s| s.kind != "data")
                .all(Score::missed)
        );
    }

    fn drift(sel: &str, to: &str, approval: Approval) -> Drift {
        Drift {
            selector: sel.into(),
            healed_to: to.into(),
            kind: crate::selfheal::DriftKind::Renamed,
            score: if approval == Approval::Pending {
                0.7
            } else {
                0.95
            },
            runner_up: None,
            why: vec![],
            action: "act".into(),
            url: String::new(),
            source: "learned".into(),
            test: String::new(),
            inventory: String::new(),
            approval,
        }
    }

    fn result(name: &str, outcome: Outcome, message: &str) -> TestResult {
        let mut r = TestResult::new(name, outcome, 1.0);
        r.message = message.into();
        r
    }

    #[test]
    fn heals_features_flows_and_pictures_are_scored() {
        let feature = |name: &str| Feature {
            role: "button".into(),
            name: name.into(),
            ..Default::default()
        };
        let mut redesign = RedesignReport {
            pending: vec![drift("#save-order", "#review-order", Approval::Pending)],
            features: Some(FeatureDiff {
                missing: vec![FeatureRef {
                    page: "/order-desk".into(),
                    feature: feature("Export CSV"),
                }],
                added: vec![FeatureRef {
                    page: "/order-desk/order.html".into(),
                    feature: feature("Duplicate order"),
                }],
                pages_added: vec!["/order-desk/review.html".into()],
                ..Default::default()
            }),
            ..Default::default()
        };
        redesign.flow_changed.push(crate::baseline::Failure {
            test: "order_desk_new_order".into(),
            message: "no #done-message".into(),
            triage: Triage {
                kind: FailureKind::FlowChanged,
                reason: "the element is gone".into(),
                next: "rewrite the steps".into(),
                confidence: "low".into(),
            },
        });
        let mut run = TestRun::new("drill");
        run.add(result(
            "order_desk_look",
            Outcome::Failed,
            "order-desk-masthead: 4210 pixels differ\norder-desk-summary: 900 pixels differ",
        ));
        let inputs = Inputs {
            drift: vec![
                drift("#search", "#find", Approval::Auto),
                drift("#search-btn", "#find-btn", Approval::Auto),
                drift("#nav-new", "#side-new", Approval::Auto),
                drift("label=Customer", "#customer", Approval::Auto),
            ],
            redesign: Some(redesign),
            run: Some(run),
            ..Default::default()
        };
        let scores = score(&changes(), &inputs);
        let get = |id: &str| scores.iter().find(|s| s.id == id).unwrap().clone();
        assert_eq!(get("R1").caught, ["healed"]);
        assert_eq!(get("R1").why.len(), 2);
        assert_eq!(get("R2").caught, ["healed"]);
        assert_eq!(get("R3").caught, ["healed"]);
        assert_eq!(get("R4").caught, ["visual mismatch"]);
        assert_eq!(get("R5").caught, ["visual mismatch"]);
        assert_eq!(get("F1").caught, ["flagged missing"]);
        assert_eq!(get("F2").caught, ["new feature listed"]);
        let f3 = get("F3");
        assert!(
            f3.caught.contains(&"flagged for approval".to_string()),
            "{f3:?}"
        );
        assert!(f3.caught.contains(&"flow changed".to_string()), "{f3:?}");
        assert_eq!(f3.verdict(), "caught");
        // no grid reports: the data changes are missed, and the report says the folder was absent
        assert!(get("D1").missed());
        let md = to_markdown(&changes(), &scores, &inputs);
        assert!(md.contains("**8 of 12 changes caught**"), "{md}");
        assert!(md.contains("| D1 | data |"));
    }

    #[test]
    fn a_change_caught_the_wrong_way_says_so() {
        let inputs = Inputs {
            drift: vec![drift("#export", "#find-btn", Approval::Auto)],
            ..Default::default()
        };
        let f1 = score(&changes(), &inputs)
            .into_iter()
            .find(|s| s.id == "F1")
            .unwrap();
        // a removed button healed onto a lookalike is a wrong heal: it shows, but not as expected
        assert_eq!(f1.caught, ["healed"]);
        assert_eq!(f1.verdict(), "caught another way");
    }

    #[test]
    fn inputs_load_from_a_run_folder() {
        let dir =
            std::env::temp_dir().join(format!("pneumatic-changecheck-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("grid")).unwrap();
        std::fs::write(
            dir.join("drift.json"),
            serde_json::to_string(&[drift("#search", "#find", Approval::Auto)]).unwrap(),
        )
        .unwrap();
        let g = compare_grid(
            "orders",
            &table("v1.1"),
            &grid_record(&table("v1.0")),
            &grid_options(&["Order"]),
        )
        .unwrap();
        std::fs::write(
            dir.join("grid/orders-report.json"),
            serde_json::to_string(&g).unwrap(),
        )
        .unwrap();
        // a recording beside it is not a report
        std::fs::write(dir.join("grid/orders.json"), "[]").unwrap();
        let i = Inputs::load(&dir, None, None).unwrap();
        assert_eq!(i.drift.len(), 1);
        assert_eq!(i.grids.len(), 1);
        assert!(i.run.is_none() && i.redesign.is_none());
        assert_eq!(i.absent.len(), 2, "{:?}", i.absent);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
