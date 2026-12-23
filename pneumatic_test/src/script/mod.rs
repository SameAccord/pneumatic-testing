//! Plain-English test scripts: tests that support and QA staff can read and write, run by the
//! same runner as Rust tests (workers, retries, traces, reports).
//!
//! A script is a `.pn` text file. Each `Test:` is a list of steps, one per line:
//!
//! ```text
//! Suite: Ward desk
//! Data patients: patients.csv
//!
//! Recipe: Log in as {role}
//!   Go to /ward/
//!   Type "test.{role}" into User name
//!   Select {role} from Role
//!   Click Sign in
//!
//! Test: A new medication order starts as pending @smoke
//!   Log in as nurse
//!   Open patient Smith, John
//!   Go to the Meds tab
//!   Type "Tylenol" into Medication
//!   Click Add order
//!   Check the row with "Tylenol" shows "Pending"
//! ```
//!
//! - **Elements are named the way the screen shows them**: "Search", "the Save button", "the
//!   Meds tab", "Customer" (a field's label), "the row with Tylenol", "the second View link",
//!   "Dose in the Add medication form". The runner tries the strictest reading first (a button
//!   called exactly "Save"), then looser ones (names that contain the words, labels,
//!   placeholders, ids spelt like the words, visible text). A name that fits several elements is
//!   an error that asks which one; it never guesses. A selector in backticks is used as is.
//! - **Recipes** (`Recipe: Log in as {role}`) are steps written once and used by name from any
//!   script in the run. `{slots}` take the words the call puts there.
//! - **Data**: `Data patients: patients.csv` (or `.json`) names a set of rows. `Use a patient
//!   from patients where unit is Oncology` picks a row (always the same one for the same test)
//!   as `{patient.name}`, `{patient.mrn}`...; `For each patient in patients` as a test's first
//!   line makes one test per row.
//! - **Files**: Word, Excel, CSV and PDF lines read a file's values (`Read "lab.pdf" as
//!   {lab}`), fill a template (`Fill the template "letter.docx" and save it as
//!   "out/{patient.name}.docx"`), change cells, keep a download, and check what a file holds
//!   ([`office`]). A test of file lines only opens no browser.
//! - Every step auto-waits (the page's timeout), and every line is a step in the report.
//!
//! [`step`] lists the sentences, [`target`] how element names are read. `pneumatic-script
//! --check` reads scripts without a browser and reports every line it cannot understand.

pub mod office;
pub mod page;
pub mod parse;
pub mod run;
pub mod step;
pub mod target;

use std::collections::HashSet;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::Arc;

pub use parse::{Library, Problems};

use crate::{Test, TestContext, TestFuture};
use parse::LineKind;

/// Read scripts (files, or folders of `.pn` files) and make one runner test per `Test:` (one
/// per row for a `For each` test).
pub fn tests(paths: &[PathBuf]) -> Result<Vec<Test>, Problems> {
    let lib = Arc::new(Library::load(paths)?);
    Ok(tests_from(lib))
}

/// The runner tests of an already read library.
pub fn tests_from(lib: Arc<Library>) -> Vec<Test> {
    let mut out = Vec::new();
    for (fi, file) in lib.files.iter().enumerate() {
        if !file.run_tests {
            continue;
        }
        for (ti, tc) in file.tests.iter().enumerate() {
            let base = parse::test_name(file, &tc.title);
            let rows: Vec<(String, Option<crate::data::Row>)> = match &tc.for_each {
                Some((_, set)) => {
                    let rows = lib
                        .data_set(set)
                        .map(|d| d.rows.clone())
                        .unwrap_or_default();
                    let mut seen = HashSet::new();
                    rows.iter()
                        .map(|r| {
                            let mut label = r.label();
                            let mut n = 2;
                            while !seen.insert(label.clone()) {
                                label = format!("{} #{n}", r.label());
                                n += 1;
                            }
                            (format!("{base} [{label}]"), Some(r.clone()))
                        })
                        .collect()
                }
                None => vec![(base.clone(), None)],
            };
            for (name, row) in rows {
                let lib = lib.clone();
                let site = file.site.clone();
                let mut test = Test::from_fn(&name, move |t: TestContext| -> TestFuture {
                    let lib = lib.clone();
                    let row = row.clone();
                    let site = site.clone();
                    Box::pin(async move {
                        // a test of files only (Word, Excel, PDF) opens no browser
                        if !lib.needs_browser(fi, ti) {
                            let host = page::ContextHost { t, site };
                            return run::run_test(
                                &lib,
                                fi,
                                ti,
                                row.as_ref(),
                                &page::NoBrowser,
                                &host,
                            )
                            .await;
                        }
                        let page = t.page().await?;
                        let host = page::ContextHost { t, site };
                        run::run_test(&lib, fi, ti, row.as_ref(), &*page, &host).await
                    })
                })
                .source(&file.path.to_string_lossy());
                for tag in &tc.tags {
                    test = test.tag(tag);
                }
                let covers: Vec<&str> = tc.covers.iter().map(String::as_str).collect();
                test = test.covers(&covers);
                if let Some(reason) = &tc.skip {
                    test = test.skip(reason);
                }
                out.push(test);
            }
        }
    }
    out
}

/// A summary line: how many tests, recipes and data sets were read.
pub fn summary(lib: &Library) -> String {
    let files = lib.files.iter().filter(|f| f.run_tests).count();
    let tests: usize = lib
        .files
        .iter()
        .filter(|f| f.run_tests)
        .map(|f| f.tests.len())
        .sum();
    format!(
        "{tests} test(s) in {files} file(s), {} recipe(s), {} data set(s)",
        lib.recipes.len(),
        lib.data.len()
    )
}

/// What each test will do, line by line, with recipes opened up: a dry run for reviewing a
/// script without a browser.
pub fn explain(lib: &Library) -> String {
    let mut out = String::new();
    for file in lib.files.iter().filter(|f| f.run_tests) {
        for tc in &file.tests {
            let _ = write!(
                out,
                "{}  ({})",
                parse::test_name(file, &tc.title),
                tc.src.at()
            );
            for t in &tc.tags {
                let _ = write!(out, " @{t}");
            }
            out.push('\n');
            if let Some(reason) = &tc.skip {
                let _ = writeln!(out, "    skipped: {reason}");
            }
            if let Some((var, set)) = &tc.for_each {
                let n = lib.data_set(set).map_or(0, |d| d.rows.len());
                let _ = writeln!(
                    out,
                    "    once for each of the {n} rows of {set}, as {{{var}}}"
                );
            }
            for l in file.before_each.iter().chain(&tc.body) {
                explain_line(lib, l, 1, &mut out);
            }
            out.push('\n');
        }
    }
    out
}

fn explain_line(lib: &Library, l: &parse::Line, depth: usize, out: &mut String) {
    let pad = "    ".repeat(depth);
    match &l.kind {
        LineKind::Step(s) => {
            let _ = writeln!(
                out,
                "{pad}{:<4} {:<44} {}",
                l.src.line,
                l.src.text,
                s.describe()
            );
        }
        LineKind::Recipe { index, args } => {
            let r = &lib.recipes[*index];
            let with: Vec<String> = r
                .params
                .iter()
                .zip(args)
                .map(|(p, a)| format!("{{{p}}} = {a:?}"))
                .collect();
            let _ = writeln!(
                out,
                "{pad}{:<4} {:<44} recipe \"{}\"{}",
                l.src.line,
                l.src.text,
                r.pattern,
                if with.is_empty() {
                    String::new()
                } else {
                    format!(" with {}", with.join(", "))
                }
            );
            if depth < 6 {
                for b in &r.body {
                    explain_line(lib, b, depth + 1, out);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every example script in the repository reads without a problem.
    #[test]
    fn example_scripts_read() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../test-scripts");
        let lib = Library::load(&[dir]).unwrap_or_else(|e| panic!("{e}"));
        let tests = tests_from(Arc::new(lib));
        let names: Vec<&str> = tests.iter().map(|t| t.name.as_str()).collect();
        assert!(
            names.contains(&"Ward desk medications: A new medication order starts as pending"),
            "{names:?}"
        );
        assert!(
            names.contains(&"Ward desk patients: Every patient's chart opens [Smith, John]"),
            "{names:?}"
        );
        assert!(
            names.contains(&"Order desk: Search finds one order"),
            "{names:?}"
        );
        let smoke = tests
            .iter()
            .find(|t| t.name == "Ward desk medications: A new medication order starts as pending")
            .unwrap();
        assert_eq!(smoke.tags, vec!["smoke"]);
        assert_eq!(smoke.requirements, vec!["WARD-MEDS-1"]);
    }

    /// A test file given on its own still finds the recipes beside it, without running the
    /// other files' tests.
    #[test]
    fn one_file_uses_its_folders_recipes() {
        let file =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../test-scripts/ward/medications.pn");
        let lib = Library::load(&[file]).unwrap_or_else(|e| panic!("{e}"));
        let tests = tests_from(Arc::new(lib));
        assert!(
            tests
                .iter()
                .all(|t| t.name.starts_with("Ward desk medications:"))
        );
        assert_eq!(tests.len(), 4);
    }

    #[test]
    fn settings_reach_the_runner_and_rows_get_their_own_names() {
        let dir = std::env::temp_dir().join(format!("pn-mod-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("d.csv"), "name\nAda\nAda\n").unwrap();
        std::fs::write(
            dir.join("m.pn"),
            "Data people: d.csv\nTest: later @slow\n  Skip: not yet\n  Covers: REQ-1\n  Go to /\nTest: each\n  For each person in people\n  Note {person}\n",
        )
        .unwrap();
        let lib = Arc::new(Library::load(&[dir.join("m.pn")]).unwrap_or_else(|e| panic!("{e}")));
        let tests = tests_from(lib.clone());
        assert_eq!(tests[0].name, "m: later");
        assert_eq!(tests[0].skip.as_deref(), Some("not yet"));
        assert_eq!(tests[0].tags, vec!["slow"]);
        assert_eq!(tests[0].requirements, vec!["REQ-1"]);
        assert!(tests[0].source.as_deref().unwrap().ends_with("m.pn"));
        assert_eq!(tests[1].name, "m: each [Ada]");
        assert_eq!(tests[2].name, "m: each [Ada #2]");
        assert_eq!(
            summary(&lib),
            "2 test(s) in 1 file(s), 0 recipe(s), 1 data set(s)"
        );
        let text = explain(&lib);
        assert!(text.contains("skipped: not yet"), "{text}");
        assert!(
            text.contains("once for each of the 2 rows of people, as {person}"),
            "{text}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn explain_opens_recipes() {
        let file =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../test-scripts/ward/medications.pn");
        let lib = Library::load(&[file]).unwrap();
        let text = explain(&lib);
        assert!(
            text.contains("recipe \"Log in as {role}\" with {role} = \"nurse\""),
            "{text}"
        );
        assert!(text.contains("click the Meds tab"), "{text}");
        assert!(
            text.contains("check the Medication orders table has 1 row"),
            "{text}"
        );
    }
}
