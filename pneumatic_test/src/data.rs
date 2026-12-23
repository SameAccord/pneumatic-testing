//! Data-driven tests: one test function, run once per row of a CSV or JSON file (or a list in
//! code), each row a test of its own with its own result, retries, trace and report line.
//!
//! ```no_run
//! use pneumatic_test::{Runner, TestContext, data::Row, expect};
//!
//! async fn finds_record(t: TestContext, row: Row) -> anyhow::Result<()> {
//!     let page = t.goto("/search").await?;
//!     page.fill("label=Record number", row.get("record")?).await?;
//!     page.click("role=button[name=Search]").await?;
//!     expect(&page, "#result .name").to_have_text(row.get("name")?).await?;
//!     Ok(())
//! }
//!
//! fn main() {
//!     Runner::new(Vec::new())
//!         // tests/data/records.csv: record,name\nREC-0042,"Example, Alice"\n...
//!         .tests(pneumatic_test::data::each_csv("finds_record", "tests/data/records.csv", finds_record))
//!         .exit();
//! }
//! ```
//!
//! Tests are named `finds_record[REC-0042]` after the row's `case`, `name`, `title` or `id`
//! column, else its first column (duplicates get `#2`, `#3`). Use synthetic test data: the
//! values end up in test names, reports and traces (personal-data-like values are masked in
//! reports, not in names you choose).

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, anyhow, bail};

use crate::{Test, TestContext, TestFuture};

/// One row: column name to text, in file order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Row {
    columns: Vec<(String, String)>,
}

impl Row {
    pub fn new<K: Into<String>, V: Into<String>>(pairs: impl IntoIterator<Item = (K, V)>) -> Self {
        Self {
            columns: pairs
                .into_iter()
                .map(|(k, v)| (k.into(), v.into()))
                .collect(),
        }
    }
    /// The value of `column`, or an error naming the columns there are.
    pub fn get(&self, column: &str) -> Result<&str> {
        self.opt(column).ok_or_else(|| {
            let names: Vec<&str> = self.columns.iter().map(|(k, _)| k.as_str()).collect();
            anyhow!(
                "no column {column:?} in this row (columns: {})",
                names.join(", ")
            )
        })
    }
    pub fn opt(&self, column: &str) -> Option<&str> {
        self.columns
            .iter()
            .find(|(k, _)| k == column)
            .map(|(_, v)| v.as_str())
    }
    pub fn columns(&self) -> impl Iterator<Item = (&str, &str)> {
        self.columns.iter().map(|(k, v)| (k.as_str(), v.as_str()))
    }
    pub fn to_map(&self) -> BTreeMap<String, String> {
        self.columns.iter().cloned().collect()
    }
    /// The label used in the test name.
    pub fn label(&self) -> String {
        ["case", "name", "title", "id"]
            .iter()
            .find_map(|c| self.opt(c).filter(|v| !v.trim().is_empty()))
            .or_else(|| self.columns.first().map(|(_, v)| v.as_str()))
            .unwrap_or("")
            .trim()
            .chars()
            .take(60)
            .collect()
    }
}

/// Read a CSV file (first line = column names; quotes, doubled quotes and line breaks inside
/// quotes as in RFC 4180; a `,` or `;` separator, whichever the header uses more).
pub fn csv(path: impl AsRef<Path>) -> Result<Vec<Row>> {
    let p = resolve(path.as_ref());
    let text = std::fs::read_to_string(&p).with_context(|| format!("reading {}", p.display()))?;
    parse_csv(&text).with_context(|| format!("in {}", p.display()))
}

/// Read a JSON file: a list of objects (values that are not text are written as JSON).
pub fn json(path: impl AsRef<Path>) -> Result<Vec<Row>> {
    let p = resolve(path.as_ref());
    let text = std::fs::read_to_string(&p).with_context(|| format!("reading {}", p.display()))?;
    parse_json(&text).with_context(|| format!("in {}", p.display()))
}

/// A path as given, else relative to the package folder (cargo runs tests from there, but a
/// binary started by hand may not be).
fn resolve(p: &Path) -> PathBuf {
    if p.is_absolute() || p.exists() {
        return p.to_path_buf();
    }
    match std::env::var("CARGO_MANIFEST_DIR") {
        Ok(d) if Path::new(&d).join(p).exists() => Path::new(&d).join(p),
        _ => p.to_path_buf(),
    }
}

pub fn parse_json(text: &str) -> Result<Vec<Row>> {
    let v: serde_json::Value = serde_json::from_str(text)?;
    let list = v
        .as_array()
        .ok_or_else(|| anyhow!("expected a list of objects"))?;
    list.iter()
        .enumerate()
        .map(|(i, item)| {
            let o = item
                .as_object()
                .ok_or_else(|| anyhow!("item {} is not an object", i + 1))?;
            Ok(Row::new(o.iter().map(|(k, v)| {
                (
                    k.clone(),
                    match v {
                        serde_json::Value::String(s) => s.clone(),
                        serde_json::Value::Null => String::new(),
                        other => other.to_string(),
                    },
                )
            })))
        })
        .collect()
}

/// Rows from an Excel workbook's first visible sheet: its first filled row is the header.
/// Dates read as `2026-12-22`, numbers without trailing zeros.
pub fn xlsx(path: impl AsRef<Path>) -> Result<Vec<Row>> {
    let path = path.as_ref();
    let wb = pneumatic::office::xlsx::Workbook::open(path)?;
    let t = wb.sheet("")?.table();
    if t.headers.iter().all(|h| h.trim().is_empty()) {
        bail!("{}: the first sheet is empty", path.display());
    }
    Ok(t.rows
        .iter()
        .filter(|r| r.iter().any(|v| !v.trim().is_empty()))
        .map(|r| {
            Row::new(
                t.headers
                    .iter()
                    .zip(r)
                    .filter(|(h, _)| !h.trim().is_empty())
                    .map(|(h, v)| (h.trim().to_string(), v.clone())),
            )
        })
        .collect())
}

pub fn parse_csv(text: &str) -> Result<Vec<Row>> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let header_line = text.lines().next().unwrap_or("");
    let sep = if header_line.matches(';').count() > header_line.matches(',').count() {
        ';'
    } else {
        ','
    };
    let records = split_records(text, sep)?;
    let mut it = records.into_iter();
    let header = it.next().ok_or_else(|| anyhow!("empty file"))?;
    let header: Vec<String> = header.into_iter().map(|h| h.trim().to_string()).collect();
    if header.iter().any(String::is_empty) {
        bail!("a column in the first line has no name");
    }
    let mut rows = Vec::new();
    for (n, rec) in it.enumerate() {
        if rec.len() == 1 && rec[0].trim().is_empty() {
            continue; // blank line
        }
        if rec.len() != header.len() {
            bail!(
                "row {} has {} value(s), the header has {} column(s)",
                n + 2,
                rec.len(),
                header.len()
            );
        }
        rows.push(Row::new(header.iter().cloned().zip(rec)));
    }
    Ok(rows)
}

fn split_records(text: &str, sep: char) -> Result<Vec<Vec<String>>> {
    let mut out = Vec::new();
    let mut rec = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if quoted {
            match c {
                '"' if chars.peek() == Some(&'"') => {
                    chars.next();
                    field.push('"');
                }
                '"' => quoted = false,
                c => field.push(c),
            }
            continue;
        }
        match c {
            '"' if field.is_empty() => quoted = true,
            c if c == sep => rec.push(std::mem::take(&mut field)),
            '\r' => {}
            '\n' => {
                rec.push(std::mem::take(&mut field));
                out.push(std::mem::take(&mut rec));
            }
            c => field.push(c),
        }
    }
    if quoted {
        bail!("a quoted value is not closed");
    }
    if !field.is_empty() || !rec.is_empty() {
        rec.push(field);
        out.push(rec);
    }
    Ok(out)
}

/// One test per case: `name[label]`. `f` gets the test's context and its case.
pub fn each<T, F, Fut>(name: &str, cases: impl IntoIterator<Item = (String, T)>, f: F) -> Vec<Test>
where
    T: Clone + Send + Sync + 'static,
    F: Fn(TestContext, T) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<()>> + Send + 'static,
{
    let f = Arc::new(f);
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    cases
        .into_iter()
        .map(|(label, case)| {
            let n = seen.entry(label.clone()).or_insert(0);
            *n += 1;
            let label = if *n > 1 {
                format!("{label}#{n}")
            } else {
                label
            };
            let f = f.clone();
            Test::from_fn(&format!("{name}[{label}]"), move |t| -> TestFuture {
                Box::pin(f(t, case.clone()))
            })
        })
        .collect()
}

/// One test per row, named after [`Row::label`]; the row's values are noted on the result.
pub fn each_row<F, Fut>(name: &str, rows: Vec<Row>, f: F) -> Vec<Test>
where
    F: Fn(TestContext, Row) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<()>> + Send + 'static,
{
    let f = Arc::new(f);
    each(
        name,
        rows.into_iter().map(|r| (r.label(), r)),
        move |t: TestContext, row: Row| {
            let line: Vec<String> = row.columns().map(|(k, v)| format!("{k}={v}")).collect();
            t.annotate(&format!("data: {}", line.join(", ")));
            f(t, row)
        },
    )
}

/// [`each_row`] over a CSV file. A file that cannot be read gives one failing test saying why,
/// so a typo in a path shows up in the report instead of silently running nothing.
pub fn each_csv<F, Fut>(name: &str, path: impl AsRef<Path>, f: F) -> Vec<Test>
where
    F: Fn(TestContext, Row) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<()>> + Send + 'static,
{
    match csv(path.as_ref()) {
        Ok(rows) => each_row(name, rows, f),
        Err(e) => vec![failing(name, e)],
    }
}

/// [`each_row`] over a JSON file (a list of objects).
pub fn each_json<F, Fut>(name: &str, path: impl AsRef<Path>, f: F) -> Vec<Test>
where
    F: Fn(TestContext, Row) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<()>> + Send + 'static,
{
    match json(path.as_ref()) {
        Ok(rows) => each_row(name, rows, f),
        Err(e) => vec![failing(name, e)],
    }
}

fn failing(name: &str, e: anyhow::Error) -> Test {
    let msg = format!("test data not loaded: {e:#}");
    Test::from_fn(&format!("{name}[data]"), move |_t| -> TestFuture {
        let msg = msg.clone();
        Box::pin(async move { Err(anyhow!(msg)) })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_with_quotes_and_separators() {
        let rows = parse_csv(
            "\u{feff}record,name,note\r\nREC-1,\"Example, Alice\",\"said \"\"hi\"\"\"\nREC-2,Bob,\"two\nlines\"\n\n",
        )
        .unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].get("name").unwrap(), "Example, Alice");
        assert_eq!(rows[0].get("note").unwrap(), "said \"hi\"");
        assert_eq!(rows[1].get("note").unwrap(), "two\nlines");
        assert_eq!(rows[0].label(), "Example, Alice"); // the `name` column wins
        assert!(
            rows[0]
                .get("nope")
                .unwrap_err()
                .to_string()
                .contains("record, name, note")
        );
    }

    #[test]
    fn semicolon_csv_and_errors() {
        let rows = parse_csv("a;b\n1;2\n").unwrap();
        assert_eq!(rows[0].get("b").unwrap(), "2");
        assert_eq!(rows[0].label(), "1");
        assert!(parse_csv("a,b\n1\n").is_err());
        assert!(parse_csv("a,b\n\"1,2\n").is_err());
        assert!(parse_csv("a,,c\n1,2,3").is_err());
    }

    #[test]
    fn json_rows() {
        let rows = parse_json(r#"[{"id": 7, "ok": true, "name": null}, {"id": "x"}]"#).unwrap();
        assert_eq!(rows[0].get("id").unwrap(), "7");
        assert_eq!(rows[0].get("ok").unwrap(), "true");
        assert_eq!(rows[0].label(), "7"); // empty name, so id
        assert!(parse_json("{}").is_err());
    }

    #[test]
    fn each_names_cases_and_keeps_them_apart() {
        let tests = each(
            "t",
            vec![
                ("a".to_string(), 1),
                ("a".to_string(), 2),
                ("b".to_string(), 3),
            ],
            |_t, _n: i32| async { Ok(()) },
        );
        let names: Vec<&str> = tests.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["t[a]", "t[a#2]", "t[b]"]);
    }

    #[test]
    fn missing_file_is_a_failing_test() {
        let t = each_csv("t", "no/such/file.csv", |_t, _r| async { Ok(()) });
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].name, "t[data]");
    }
}
