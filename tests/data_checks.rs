//! Format, sort, layout, personal-data-left-behind, auto-logoff and PDF checks against the
//! synthetic data fixtures, with no browser.
//!
//! `tests/fixtures/data/issues/` holds an order statement with known problems and `clean/` the
//! same page done right. `columns.json` and `inventory.json` are what pneumatic.js reads from each
//! `page.html` (tests/js/data.test.js proves that); `layout-facts.json` and
//! `persistence-facts.json` are what a browser reports for the page. PDFs are generated here:
//! one that matches the clean page and one that does not. Each check must find its issues on the
//! issue set and report nothing at all on the clean one, and no personal-data finding may hold
//! a full value.

#![cfg(feature = "pdf")]

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use pneumatic::format::{self, Cell, ColumnData, ColumnReport, Rules};
use pneumatic::inventory::{Inventory, norm_label};
use pneumatic::layout::{self, LayoutFacts};
use pneumatic::pdf::{self, CompareOptions};
use pneumatic::persistence::{self, PersistenceFacts};
use pneumatic::security::Finding;
use pneumatic::sensitive::Scanner;
use pneumatic::sorting::{self, SortReport};

/// Full synthetic values that must never appear unmasked in a personal-data finding.
const SECRETS: &[&str] = &["123-45-6789", "04/12/1980", "(555) 010-0142"];

fn dir(set: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/data")
        .join(set)
}

fn json<T: serde::de::DeserializeOwned>(path: PathBuf) -> T {
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn columns(set: &str) -> BTreeMap<String, ColumnData> {
    json(dir(set).join("columns.json"))
}

fn inventory(set: &str) -> Inventory {
    json(dir(set).join("inventory.json"))
}

fn rules() -> Rules {
    Rules::from_file(&dir("").join("rules.json")).unwrap()
}

/// The rules file applied to the fixture columns and labels, as `format::check_rules` does on
/// a live page.
fn run_rules(set: &str) -> (Vec<ColumnReport>, Vec<SortReport>) {
    let cols = columns(set);
    let inv = inventory(set);
    let mut formats = Vec::new();
    let mut sorts = Vec::new();
    for spec in &rules().rules {
        let name = spec.target.name();
        let cells: Vec<Cell> = match (&spec.target.column, &spec.target.label) {
            (Some(c), _) => cols[c].cells.clone(),
            (None, Some(l)) => {
                let v = inv
                    .pairs
                    .iter()
                    .find(|p| norm_label(&p.label) == norm_label(l))
                    .unwrap_or_else(|| panic!("no label {l}"))
                    .value
                    .clone();
                vec![Cell::new(1, v)]
            }
            _ => unreachable!(),
        };
        if spec.format.is_some() || spec.rule.is_some() {
            formats.push(format::check_column(&name, &spec.rule().unwrap(), &cells));
        }
        if let Some(s) = &spec.sorted {
            sorts.push(sorting::check_sorted(&name, s, &cells));
        }
    }
    (formats, sorts)
}

fn issue_rows(formats: &[ColumnReport], name: &str) -> Vec<(usize, String)> {
    formats
        .iter()
        .find(|r| r.name == name)
        .unwrap_or_else(|| panic!("no report {name}"))
        .issues
        .iter()
        .map(|i| (i.row, i.problem.clone()))
        .collect()
}

fn has(rows: &[(usize, String)], row: usize, words: &str) -> bool {
    rows.iter().any(|(r, p)| *r == row && p.contains(words))
}

fn assert_masked(findings: &[Finding]) {
    let text = serde_json::to_string(findings).unwrap();
    for s in SECRETS {
        assert!(!text.contains(s), "unmasked {s} in {text}");
    }
}

// ------------------------------------------------------------------------------------------
// formats and sorting

#[test]
fn clean_page_passes_every_format_and_sort_rule() {
    let (formats, sorts) = run_rules("clean");
    for r in &formats {
        assert!(r.ok(), "{}", r.summary(10));
    }
    for r in &sorts {
        assert!(r.ok(), "{}", r.summary(10));
    }
    assert_eq!(formats.len(), 7);
    assert_eq!(sorts.len(), 2);
}

#[test]
fn issue_page_fails_with_each_problem_named() {
    let (formats, sorts) = run_rules("issues");
    let date = issue_rows(&formats, "#orders column Date");
    assert!(has(&date, 1, "uses \"-\" instead of \"/\""), "{date:?}");
    assert!(has(&date, 3, "leading zero"), "{date:?}");
    let amount = issue_rows(&formats, "#orders column Amount");
    assert!(has(&amount, 2, "1 decimal place, expected 2"), "{amount:?}");
    assert!(has(&amount, 4, "leading zero"), "{amount:?}");
    assert!(has(&amount, 5, "non-breaking space"), "{amount:?}");
    let rate = issue_rows(&formats, "#orders column Rate");
    assert!(has(&rate, 3, "2 decimal places, expected 1"), "{rate:?}");
    let phone = issue_rows(&formats, "#orders column Phone");
    assert!(phone.iter().any(|(r, _)| *r == 4), "{phone:?}");
    let customer = issue_rows(&formats, "#orders column Customer");
    assert!(has(&customer, 5, "non-breaking space"), "{customer:?}");
    let statement = issue_rows(&formats, "Statement date");
    assert!(!statement.is_empty(), "{statement:?}");
    let balance = issue_rows(&formats, "Balance");
    assert!(has(&balance, 1, "1 decimal place"), "{balance:?}");
    // the rows in the right format are not reported
    assert!(!date.iter().any(|(r, _)| *r == 2), "{date:?}");
    assert!(
        !amount.iter().any(|(r, _)| *r == 1 || *r == 3),
        "{amount:?}"
    );

    for s in &sorts {
        assert!(!s.ok(), "{} should be out of order", s.name);
        let b = &s.breaks[0];
        assert_eq!((b.prev_row, b.row), (4, 5), "{}", s.summary(5));
    }
    // the summaries name rows and values
    let text = formats
        .iter()
        .map(|r| r.summary(10))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("row 2"), "{text}");
}

#[test]
fn value_differences_are_not_format_differences() {
    let cells = sorting::cells(&["12.7", "12.7", "$1,050.00"]);
    let expected: Vec<String> = ["12.07", "12.70", "1050"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    // by text: all three differ, each labelled by kind
    let strict = format::compare_column("Amount", &cells, &expected, false);
    let kinds: Vec<&str> = strict.issues.iter().map(|i| i.check.as_str()).collect();
    assert_eq!(
        kinds,
        ["value", "format", "format"],
        "{}",
        strict.summary(5)
    );
    // by value: only 12.7 vs 12.07 is a real difference
    let numeric = format::compare_column("Amount", &cells, &expected, true);
    assert_eq!(numeric.issues.len(), 1, "{}", numeric.summary(5));
    assert_eq!(numeric.issues[0].row, 1);
    assert_eq!(
        format::compare_values("12.7", "12.70"),
        format::Compare::SameNumberDifferentFormat
    );
    assert_eq!(
        format::compare_values("12.7", "12.07"),
        format::Compare::DifferentNumber
    );
}

#[test]
fn format_findings_follow_rule_severity_and_mask_on_request() {
    let (formats, sorts) = run_rules("issues");
    let f = format::rule_findings(
        &rules(),
        &formats,
        &sorts,
        "https://app.example.test/statement",
    );
    assert!(f.iter().any(|f| f.id.starts_with("format.")), "{f:?}");
    assert!(f.iter().any(|f| f.id == "format.sort"), "{f:?}");
    let mut rule = format::FormatRule::parse("phone").unwrap();
    rule.mask_values = true;
    let rep = format::check_column("Phone", &rule, &sorting::cells(&["555-010-0111"]));
    assert!(
        !serde_json::to_string(&rep)
            .unwrap()
            .contains("555-010-0111")
    );
    let (formats, sorts) = run_rules("clean");
    assert!(format::rule_findings(&rules(), &formats, &sorts, "x").is_empty());
}

// ------------------------------------------------------------------------------------------
// layout

#[test]
fn layout_rules() {
    let rules =
        layout::rules_from_json(&std::fs::read_to_string(dir("").join("layout.json")).unwrap())
            .unwrap();
    let clean: LayoutFacts = json(dir("clean").join("layout-facts.json"));
    let issues = layout::evaluate(&rules, &clean);
    assert!(issues.is_empty(), "{}", layout::summary(&issues));

    let bad: LayoutFacts = json(dir("issues").join("layout-facts.json"));
    let issues = layout::evaluate(&rules, &bad);
    let checks: BTreeSet<&str> = issues.iter().map(|i| i.check.as_str()).collect();
    for c in [
        "visible",
        "inside",
        "position",
        "no_overlap",
        "not_clipped",
        "in_viewport",
    ] {
        assert!(
            checks.contains(c),
            "{c} not reported:\n{}",
            layout::summary(&issues)
        );
    }
    let clipped: Vec<_> = issues.iter().filter(|i| i.check == "not_clipped").collect();
    assert_eq!(clipped.len(), 2, "{}", layout::summary(&issues));
    assert!(!layout::to_findings(&issues, "https://app.example.test/statement").is_empty());
}

// ------------------------------------------------------------------------------------------
// personal data left behind

#[test]
fn persistence() {
    let scanner = Scanner::default_ref();
    let clean: PersistenceFacts = json(dir("clean").join("persistence-facts.json"));
    let f = persistence::analyze(&clean, scanner);
    assert!(f.is_empty(), "{f:#?}");

    let bad: PersistenceFacts = json(dir("issues").join("persistence-facts.json"));
    let f = persistence::analyze(&bad, scanner);
    let ids: BTreeSet<&str> = f.iter().map(|f| f.id.as_str()).collect();
    for id in [
        "persist.url",
        "persist.referer",
        "persist.indexeddb",
        "persist.cache",
    ] {
        assert!(ids.contains(id), "{id} missing: {ids:?}");
    }
    assert_masked(&f);
}

// ------------------------------------------------------------------------------------------
// auto-logoff

#[test]
fn idle_timeout_verdicts() {
    use pneumatic::session::idle_verdict;
    let limit = Duration::from_secs(15 * 60);
    let grace = Duration::from_secs(30);
    // clean: the page logs off at 15m 2s and the server session is gone
    let (steps, f) = idle_verdict(
        limit,
        grace,
        Some(Duration::from_secs(902)),
        false,
        "https://app.example.test/app",
    );
    assert!(steps.iter().all(|s| s.passed), "{steps:?}");
    assert!(f.is_empty(), "{f:?}");
    // issue: the page never logs off and the session still works after the limit
    let (steps, f) = idle_verdict(limit, grace, None, true, "https://app.example.test/app");
    assert!(steps.iter().any(|s| !s.passed));
    let ids: Vec<&str> = f.iter().map(|f| f.id.as_str()).collect();
    assert!(ids.contains(&"session-idle-timeout"), "{ids:?}");
    // issue: the server ends the session but the page keeps showing data
    let (_, f) = idle_verdict(limit, grace, None, false, "https://app.example.test/app");
    assert!(f.iter().any(|f| f.id == "session-idle-client"), "{f:?}");
}

// ------------------------------------------------------------------------------------------
// PDFs

fn pdf_from(
    inv: &Inventory,
    overrides: &[(&str, &str)],
    drop_last_row: bool,
    extra: &[(&str, &str)],
    info: &[(&str, &str)],
) -> Vec<u8> {
    let mut pairs: Vec<(String, String)> = inv
        .pairs
        .iter()
        .map(|p| {
            let v = overrides
                .iter()
                .find(|(l, _)| *l == p.label)
                .map(|(_, v)| v.to_string());
            (p.label.clone(), v.unwrap_or_else(|| p.value.clone()))
        })
        .collect();
    pairs.extend(extra.iter().map(|(a, b)| (a.to_string(), b.to_string())));
    let t = &inv.tables[0];
    let mut rows = t.rows.clone();
    for (at, v) in overrides {
        if let Some((r, c)) = at.split_once(',') {
            let r: usize = r.parse().unwrap();
            let c = t.headers.iter().position(|h| h == c).unwrap();
            rows[r - 1][c] = v.to_string();
        }
    }
    if drop_last_row {
        rows.pop();
    }
    let p: Vec<(&str, &str)> = pairs
        .iter()
        .map(|(a, b)| (a.as_str(), b.as_str()))
        .collect();
    let h: Vec<&str> = t.headers.iter().map(String::as_str).collect();
    pdf::testing::report("Order statement", &p, &h, &rows, info)
}

#[test]
fn matching_pdf_matches_the_clean_page() {
    let inv = inventory("clean");
    let bytes = pdf_from(
        &inv,
        &[],
        false,
        &[],
        &[("Title", "Order statement"), ("Producer", "Report service")],
    );
    let doc = pdf::read(&bytes).unwrap();
    assert_eq!(doc.value("Balance").as_deref(), Some("$1,284.70"));
    assert_eq!(doc.column("Amount").unwrap()[1].raw, "$12.70");
    let cmp = pdf::compare_with_page(&doc, &inv, &CompareOptions::default());
    assert!(cmp.ok(), "{}", cmp.summary(20));
    assert!(cmp.matched >= 3 + 5 * 6, "{}", cmp.summary(5));
    // the same rules as the page pass on the PDF
    let scan = pdf::scan(
        &doc,
        Scanner::default_ref(),
        "statement.pdf",
        Some(&rules()),
    )
    .unwrap();
    for r in &scan.formats {
        assert!(r.ok(), "{}", r.summary(10));
    }
    for r in &scan.sorts {
        assert!(r.ok(), "{}", r.summary(10));
    }
    // a statement prints phone numbers on purpose: they are reported (masked) for review, and
    // nothing else is
    let other: Vec<_> = scan
        .findings
        .iter()
        .filter(|f| f.id != "pdf.sensitive.phone")
        .collect();
    assert!(other.is_empty(), "{other:#?}");
    assert_eq!(scan.findings.len(), 5);
    assert_masked(&scan.findings);
}

#[test]
fn mismatched_pdf_names_each_difference() {
    let inv = inventory("clean");
    let bytes = pdf_from(
        &inv,
        &[
            ("Balance", "$1,284.07"),
            ("2,Amount", "$12.07"),
            ("1,Amount", "$412.5"),
        ],
        true,
        &[("SSN", "123-45-6789")],
        &[
            ("Author", "jdoe"),
            ("Creator", "C:\\Users\\jdoe\\reports\\statement.rdl"),
        ],
    );
    let doc = pdf::read(&bytes).unwrap();
    let cmp = pdf::compare_with_page(&doc, &inv, &CompareOptions::default());
    assert!(!cmp.ok());
    let kind_at = |kind: &str, at: &str| {
        cmp.diffs
            .iter()
            .any(|d| d.kind == kind && d.at.contains(at))
    };
    assert!(kind_at("value", "Balance"), "{}", cmp.summary(20));
    assert!(kind_at("value", "Amount row 2"), "{}", cmp.summary(20));
    assert!(kind_at("format", "Amount row 1"), "{}", cmp.summary(20));
    assert!(
        cmp.diffs.iter().any(|d| d.kind == "row-count"),
        "{}",
        cmp.summary(20)
    );
    // by value, the format-only difference no longer counts, the value differences still do
    let loose = CompareOptions {
        numbers_by_value: true,
        ..Default::default()
    };
    let cmp2 = pdf::compare_with_page(&doc, &inv, &loose);
    assert!(
        !cmp2.diffs.iter().any(|d| d.kind == "format"),
        "{}",
        cmp2.summary(20)
    );
    assert!(
        cmp2.diffs.iter().any(|d| d.kind == "value"),
        "{}",
        cmp2.summary(20)
    );

    let scan = pdf::scan(
        &doc,
        Scanner::default_ref(),
        "statement.pdf",
        Some(&rules()),
    )
    .unwrap();
    let ids: BTreeSet<&str> = scan.findings.iter().map(|f| f.id.as_str()).collect();
    assert!(
        ids.iter()
            .any(|i| i.starts_with("pdf.sensitive") || i.starts_with("sensitive")),
        "{ids:?}"
    );
    assert!(ids.contains("pdf.meta.internal"), "{ids:?}");
    assert!(ids.contains("pdf.meta.author"), "{ids:?}");
    assert!(
        scan.formats.iter().any(|r| !r.ok()),
        "the $412.5 cell should fail currency:$:2"
    );
    assert_masked(&scan.findings);
    let text = serde_json::to_string(&scan.findings).unwrap();
    assert!(!text.contains("jdoe"), "author not masked: {text}");
}

#[test]
fn issue_page_values_in_a_pdf_fail_the_same_rules() {
    let inv = inventory("issues");
    let bytes = pdf_from(&inv, &[], false, &[], &[]);
    let doc = pdf::read(&bytes).unwrap();
    let scan = pdf::scan(
        &doc,
        Scanner::default_ref(),
        "statement.pdf",
        Some(&rules()),
    )
    .unwrap();
    let failed: Vec<&str> = scan
        .formats
        .iter()
        .filter(|r| !r.ok())
        .map(|r| r.name.as_str())
        .collect();
    for name in [
        "PDF column Date",
        "PDF column Amount",
        "PDF column Rate",
        "PDF Statement date",
        "PDF Balance",
    ] {
        assert!(failed.contains(&name), "{name} passed: {failed:?}");
    }
    assert!(scan.sorts.iter().all(|s| !s.ok()));
}

#[test]
fn scanned_pdf_says_it_needs_ocr() {
    let bytes = pdf::testing::build(&pdf::testing::Spec {
        pages: vec![vec![]],
        info: vec![],
    });
    let doc = pdf::read(&bytes).unwrap();
    assert_eq!(doc.looks_scanned(), vec![1]);
    assert!(
        doc.warnings
            .iter()
            .any(|w| w.to_lowercase().contains("ocr") || w.contains("no text")),
        "{:?}",
        doc.warnings
    );
}
