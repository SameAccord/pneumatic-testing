//! Compare a table or grid on the page with rows from the database, cell by cell.
//!
//! The rows usually come from a read-only SQL Server query ([`crate::sql::Sql`] with the
//! `mssql` feature, or any other database client), as JSON objects keyed by column name.
//! Rows are matched by key columns (or by position), page columns are matched to fields by name
//! (or an explicit map), and each cell is compared the way a tester would: `12.7` and `12.70`
//! are the same number, a date shown as `01/05/2024` matches `2024-01-05` when the column has a
//! date format, and the format checks from [`crate::format`] run on the page cells too.
//!
//! Reports never carry whole values: they give the row, the column, where the cell is and a
//! masked form of each value (see [`crate::sensitive::mask`]). `show_values` shows values that
//! no personal-data pattern or sensitive column name flags, for synthetic test data.

use std::collections::{BTreeMap, HashMap};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::format::{self, Compare, FormatRule, Kind};
use crate::sensitive::{self, Scanner};

/// A table read from the page.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GridData {
    pub headers: Vec<String>,
    pub rows: Vec<GridRow>,
    /// body rows on the page (more than `rows` when the read stopped at its limit)
    pub total: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GridRow {
    /// 1-based body row number
    pub row: usize,
    /// where the row is (`#results tr:nth-child(3)`)
    pub loc: String,
    /// one value per header column
    pub cells: Vec<String>,
}

impl GridData {
    /// Build from plain text rows (for tests, or a grid read some other way).
    pub fn from_rows(headers: &[&str], rows: &[&[&str]]) -> Self {
        Self {
            headers: headers.iter().map(|h| h.to_string()).collect(),
            rows: rows
                .iter()
                .enumerate()
                .map(|(i, r)| GridRow {
                    row: i + 1,
                    loc: String::new(),
                    cells: r.iter().map(|c| c.to_string()).collect(),
                })
                .collect(),
            total: rows.len(),
        }
    }
}

/// How to line the page up with the expected rows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GridCompareOptions {
    /// Page columns that identify a row (`["Order #"]`). Empty: compare row 1 with row 1.
    pub key: Vec<String>,
    /// Page header to expected field, where the names differ (`{"Order #": "OrderId"}`).
    /// Other columns match a field with the same name, ignoring case, spaces and `_`.
    pub columns: BTreeMap<String, String>,
    /// Page columns to leave out (an Actions column, a checkbox column).
    pub ignore: Vec<String>,
    /// Page column to format rule (`date:MM/DD/YYYY`, `decimal:2`, `currency:$:2`...): the
    /// page cells are checked against it, and dates are compared as dates.
    pub formats: BTreeMap<String, String>,
    /// Count `12.7` against `12.70` as a format difference (by default the same number passes).
    pub exact_numbers: bool,
    pub ignore_case: bool,
    /// Show values that no personal-data pattern or sensitive column name flags. Off by default:
    /// every value in the report is masked.
    pub show_values: bool,
    /// Most issues to list (the rest are counted).
    pub max_issues: usize,
}

impl Default for GridCompareOptions {
    fn default() -> Self {
        Self {
            key: Vec::new(),
            columns: BTreeMap::new(),
            ignore: Vec::new(),
            formats: BTreeMap::new(),
            exact_numbers: false,
            ignore_case: false,
            show_values: false,
            max_issues: 50,
        }
    }
}

/// One difference between the page and the expected rows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GridIssue {
    /// `value`, `format`, `missing_row` (in the database, not on the page), `extra_row` (on the
    /// page, not in the database) or `duplicate_key`
    pub kind: String,
    /// page row (1-based), when the issue is on the page
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub row: Option<usize>,
    /// the row's key values, masked
    #[serde(default)]
    pub key: String,
    #[serde(default)]
    pub column: String,
    /// where on the page
    #[serde(default)]
    pub loc: String,
    /// page value, masked
    #[serde(default)]
    pub page: String,
    /// expected value, masked
    #[serde(default)]
    pub expected: String,
    pub problem: String,
}

impl GridIssue {
    pub fn line(&self) -> String {
        let mut s = match self.row {
            Some(r) => format!("row {r}"),
            None => "row -".to_string(),
        };
        if !self.key.is_empty() {
            s.push_str(&format!(" [{}]", self.key));
        }
        if !self.column.is_empty() {
            s.push_str(&format!(" {}", self.column));
        }
        s.push_str(&format!(": {}", self.problem));
        if !self.page.is_empty() || !self.expected.is_empty() {
            s.push_str(&format!(
                " (page {:?}, expected {:?})",
                self.page, self.expected
            ));
        }
        s
    }
}

/// The result of [`compare_grid`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GridReport {
    pub name: String,
    pub page_rows: usize,
    pub expected_rows: usize,
    pub matched_rows: usize,
    /// page column and the field it was compared with
    pub compared: Vec<(String, String)>,
    pub unmatched_page_columns: Vec<String>,
    pub unmatched_expected_columns: Vec<String>,
    pub issues: Vec<GridIssue>,
    /// issues past `max_issues`, not listed
    pub more: usize,
    /// counts by kind
    pub counts: BTreeMap<String, usize>,
}

impl GridReport {
    pub fn ok(&self) -> bool {
        self.issues.is_empty() && self.more == 0
    }

    pub fn summary(&self, max: usize) -> String {
        if self.ok() {
            return format!(
                "{}: {} row(s) and {} column(s) match",
                self.name,
                self.matched_rows,
                self.compared.len()
            );
        }
        let counts: Vec<String> = self
            .counts
            .iter()
            .map(|(k, n)| format!("{k} {n}"))
            .collect();
        let mut out = format!(
            "{}: {} difference(s) ({}); {} page row(s), {} expected, {} matched",
            self.name,
            self.issues.len() + self.more,
            counts.join(", "),
            self.page_rows,
            self.expected_rows,
            self.matched_rows
        );
        for i in self.issues.iter().take(max) {
            out.push_str("\n  ");
            out.push_str(&i.line());
        }
        let hidden = self.issues.len().saturating_sub(max) + self.more;
        if hidden > 0 {
            out.push_str(&format!("\n  ... and {hidden} more"));
        }
        if !self.unmatched_page_columns.is_empty() {
            out.push_str(&format!(
                "\n  page columns with no field: {}",
                self.unmatched_page_columns.join(", ")
            ));
        }
        out
    }
}

/// Text form of a database value as a page would show it (strings without quotes, NULL empty).
pub fn value_text(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn norm_name(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// A key value in a form that does not care how a number is written.
fn key_part(v: &str) -> String {
    let t = v.trim();
    match format::parse_number(t) {
        Some(n) if t.chars().any(|c| c.is_ascii_digit()) => format!("#{n}"),
        _ => t.to_lowercase(),
    }
}

fn shown(v: &str, column: &str, opts: &GridCompareOptions) -> String {
    if v.is_empty() {
        return String::new();
    }
    if opts.show_values && sensitive::sensitive_key(column).is_none() {
        return Scanner::default_ref().mask_text(v);
    }
    sensitive::mask("", v)
}

/// A format message without a suggested fix that would repeat the value (`(12.70)`).
fn without_value(problem: &str) -> String {
    match problem.rfind(" (") {
        Some(i) if problem[i..].chars().any(|c| c.is_ascii_digit()) => problem[..i].to_string(),
        _ => problem.to_string(),
    }
}

/// A database date or time (`2024-01-05`, `2024-01-05 13:45:00.123`, `2024-01-05T13:45:00Z`).
fn db_date(v: &str) -> Option<format::DateParts> {
    let mut t = v.trim().replace('T', " ");
    if let Some(i) = t.find('.') {
        t.truncate(i);
    }
    // drop a time zone (`+00:00`, `Z`) after the time
    if t.len() > 19 {
        t.truncate(19);
    }
    let t = t.trim_end_matches('Z');
    for f in ["YYYY-MM-DD HH:mm:ss", "YYYY-MM-DD HH:mm", "YYYY-MM-DD"] {
        if let Some(p) = format::parse_date_parts(f, t) {
            return Some(p);
        }
    }
    None
}

/// Does a page cell match the expected value? `None` when it does, else (problem, kind).
fn compare_cell(
    page: &str,
    expected: &str,
    rule: Option<&FormatRule>,
    opts: &GridCompareOptions,
) -> Option<(String, &'static str)> {
    let (p, e) = (page.trim(), expected.trim());
    if p == e || (opts.ignore_case && p.to_lowercase() == e.to_lowercase()) {
        return None;
    }
    if let Some(FormatRule {
        kind: Kind::Date { format: f },
        ..
    }) = rule
    {
        let (Some(a), Some(b)) = (format::parse_date_parts(f, p), db_date(e)) else {
            return Some(("not the same date".into(), "value"));
        };
        let with_time = f.contains('H') || f.contains('h');
        let with_secs = f.contains("ss");
        let same = a.0 == b.0
            && a.1 == b.1
            && a.2 == b.2
            && (!with_time || (a.3 == b.3 && a.4 == b.4))
            && (!with_secs || a.5 == b.5);
        return if same {
            None
        } else {
            Some(("a different date".into(), "value"))
        };
    }
    match format::compare_values(p, e) {
        Compare::Same => None,
        Compare::SameNumberDifferentFormat if !opts.exact_numbers => None,
        Compare::SameNumberDifferentFormat => {
            Some(("same number, written differently".into(), "format"))
        }
        Compare::DifferentNumber => Some(("a different number".into(), "value")),
        Compare::Different if p.is_empty() => Some(("empty on the page".into(), "value")),
        Compare::Different if e.is_empty() => Some(("expected empty".into(), "value")),
        Compare::Different => Some(("different text".into(), "value")),
    }
}

/// Compare a page table with expected rows (JSON objects keyed by field name).
pub fn compare_grid(
    name: &str,
    page: &GridData,
    expected: &[Map<String, Value>],
    opts: &GridCompareOptions,
) -> Result<GridReport> {
    let mut report = GridReport {
        name: name.to_string(),
        page_rows: page.rows.len(),
        expected_rows: expected.len(),
        ..Default::default()
    };
    // every field name, in first-seen order
    let mut fields: Vec<String> = Vec::new();
    for r in expected {
        for k in r.keys() {
            if !fields.contains(k) {
                fields.push(k.clone());
            }
        }
    }
    let ignored = |h: &str| opts.ignore.iter().any(|i| norm_name(i) == norm_name(h));
    let find_header = |want: &str| -> Option<usize> {
        page.headers.iter().position(|h| h == want).or_else(|| {
            page.headers
                .iter()
                .position(|h| norm_name(h) == norm_name(want))
        })
    };
    for k in opts.columns.keys() {
        find_header(k).with_context(|| {
            format!(
                "columns: no page column {k:?} (headers: {})",
                page.headers.join(", ")
            )
        })?;
    }
    // (page column index, header, field)
    let mut pairs: Vec<(usize, String, String)> = Vec::new();
    for (i, h) in page.headers.iter().enumerate() {
        if ignored(h) {
            continue;
        }
        let mapped = opts
            .columns
            .iter()
            .find(|(k, _)| *k == h || norm_name(k) == norm_name(h))
            .map(|(_, v)| v.clone());
        let field = match mapped {
            Some(f) => Some(f),
            None => fields
                .iter()
                .find(|f| norm_name(f) == norm_name(h))
                .cloned(),
        };
        match field {
            Some(f) => pairs.push((i, h.clone(), f)),
            None => report.unmatched_page_columns.push(h.clone()),
        }
    }
    report.unmatched_expected_columns = fields
        .iter()
        .filter(|f| !pairs.iter().any(|(_, _, pf)| pf == *f))
        .cloned()
        .collect();
    report.compared = pairs
        .iter()
        .map(|(_, h, f)| (h.clone(), f.clone()))
        .collect();
    let mut rules: HashMap<usize, FormatRule> = HashMap::new();
    for (col, spec) in &opts.formats {
        let i = find_header(col).with_context(|| format!("formats: no page column {col:?}"))?;
        rules.insert(
            i,
            FormatRule::parse(spec).with_context(|| format!("formats: {col}"))?,
        );
    }
    // key columns: (page index, field)
    let mut keys: Vec<(usize, String)> = Vec::new();
    for k in &opts.key {
        let i = find_header(k).with_context(|| {
            format!(
                "key: no page column {k:?} (headers: {})",
                page.headers.join(", ")
            )
        })?;
        let f = pairs
            .iter()
            .find(|(pi, _, _)| *pi == i)
            .map(|(_, _, f)| f.clone())
            .with_context(|| format!("key: page column {k:?} has no matching field"))?;
        keys.push((i, f));
    }
    let mut issues: Vec<GridIssue> = Vec::new();
    let cell = |r: &GridRow, i: usize| r.cells.get(i).cloned().unwrap_or_default();
    let page_key = |r: &GridRow| -> (String, String) {
        let raw: Vec<String> = keys.iter().map(|(i, _)| cell(r, *i)).collect();
        let shownk: Vec<String> = keys
            .iter()
            .zip(&raw)
            .map(|((i, _), v)| shown(v, &page.headers[*i], opts))
            .collect();
        (
            raw.iter()
                .map(|v| key_part(v))
                .collect::<Vec<_>>()
                .join("|"),
            shownk.join(", "),
        )
    };
    let exp_key = |r: &Map<String, Value>| -> (String, String) {
        let raw: Vec<String> = keys
            .iter()
            .map(|(_, f)| r.get(f).map(value_text).unwrap_or_default())
            .collect();
        let shownk: Vec<String> = keys
            .iter()
            .zip(&raw)
            .map(|((_, f), v)| shown(v, f, opts))
            .collect();
        (
            raw.iter()
                .map(|v| key_part(v))
                .collect::<Vec<_>>()
                .join("|"),
            shownk.join(", "),
        )
    };
    // pair page rows with expected rows
    let mut matched: Vec<(usize, usize)> = Vec::new();
    if keys.is_empty() {
        let n = page.rows.len().min(expected.len());
        matched.extend((0..n).map(|i| (i, i)));
        for r in page.rows.iter().skip(n) {
            issues.push(GridIssue {
                kind: "extra_row".into(),
                row: Some(r.row),
                key: String::new(),
                column: String::new(),
                loc: r.loc.clone(),
                page: String::new(),
                expected: String::new(),
                problem: "on the page, not in the expected rows".into(),
            });
        }
        for i in n..expected.len() {
            issues.push(GridIssue {
                kind: "missing_row".into(),
                row: None,
                key: format!("expected row {}", i + 1),
                column: String::new(),
                loc: String::new(),
                page: String::new(),
                expected: String::new(),
                problem: "in the expected rows, not on the page".into(),
            });
        }
    } else {
        let mut by_key: HashMap<String, usize> = HashMap::new();
        for (i, r) in expected.iter().enumerate() {
            let (k, s) = exp_key(r);
            if by_key.insert(k, i).is_some() {
                issues.push(GridIssue {
                    kind: "duplicate_key".into(),
                    row: None,
                    key: s,
                    column: String::new(),
                    loc: String::new(),
                    page: String::new(),
                    expected: String::new(),
                    problem: "the key is on more than one expected row".into(),
                });
            }
        }
        let mut seen_page: HashMap<String, usize> = HashMap::new();
        let mut used = vec![false; expected.len()];
        for (pi, r) in page.rows.iter().enumerate() {
            let (k, s) = page_key(r);
            if let Some(first) = seen_page.insert(k.clone(), r.row) {
                issues.push(GridIssue {
                    kind: "duplicate_key".into(),
                    row: Some(r.row),
                    key: s,
                    column: String::new(),
                    loc: r.loc.clone(),
                    page: String::new(),
                    expected: String::new(),
                    problem: format!("the key is also on page row {first}"),
                });
                continue;
            }
            match by_key.get(&k) {
                Some(&ei) => {
                    used[ei] = true;
                    matched.push((pi, ei));
                }
                None => issues.push(GridIssue {
                    kind: "extra_row".into(),
                    row: Some(r.row),
                    key: s,
                    column: String::new(),
                    loc: r.loc.clone(),
                    page: String::new(),
                    expected: String::new(),
                    problem: "on the page, not in the expected rows".into(),
                }),
            }
        }
        for (i, r) in expected.iter().enumerate() {
            if !used[i] && by_key.values().any(|&v| v == i) {
                issues.push(GridIssue {
                    kind: "missing_row".into(),
                    row: None,
                    key: exp_key(r).1,
                    column: String::new(),
                    loc: String::new(),
                    page: String::new(),
                    expected: String::new(),
                    problem: "in the expected rows, not on the page".into(),
                });
            }
        }
    }
    report.matched_rows = matched.len();
    for (pi, ei) in matched {
        let r = &page.rows[pi];
        let e = &expected[ei];
        let key = if keys.is_empty() {
            String::new()
        } else {
            page_key(r).1
        };
        for (ci, h, f) in &pairs {
            let pv = cell(r, *ci);
            let ev = e.get(f).map(value_text).unwrap_or_default();
            let rule = rules.get(ci);
            if let Some(rule) = rule
                && let Some((problem, _)) = format::check_value(rule, &pv, false)
            {
                issues.push(GridIssue {
                    kind: "format".into(),
                    row: Some(r.row),
                    key: key.clone(),
                    column: h.clone(),
                    loc: r.loc.clone(),
                    page: shown(&pv, h, opts),
                    expected: String::new(),
                    problem: format!(
                        "not {}: {}",
                        rule.describe(),
                        if opts.show_values {
                            problem
                        } else {
                            without_value(&problem)
                        }
                    ),
                });
            }
            if let Some((problem, kind)) = compare_cell(&pv, &ev, rule, opts) {
                issues.push(GridIssue {
                    kind: kind.into(),
                    row: Some(r.row),
                    key: key.clone(),
                    column: h.clone(),
                    loc: r.loc.clone(),
                    page: shown(&pv, h, opts),
                    expected: shown(&ev, f, opts),
                    problem,
                });
            }
        }
    }
    for i in &issues {
        *report.counts.entry(i.kind.clone()).or_default() += 1;
    }
    let max = opts.max_issues.max(1);
    if issues.len() > max {
        report.more = issues.len() - max;
        issues.truncate(max);
    }
    report.issues = issues;
    Ok(report)
}

impl crate::tab::Tab {
    /// Read a whole table or ARIA grid: headers and up to `max` body rows (default 5000).
    pub async fn read_grid(&self, selector: &str, max: Option<usize>) -> Result<GridData> {
        let v = self
            .helpers(&format!(
                "L.grid({}, {})",
                serde_json::to_string(selector)?,
                max.unwrap_or(0)
            ))
            .await?;
        Ok(serde_json::from_value(v)?)
    }

    /// Read a table and compare it with expected rows (for example from
    /// [`crate::sql::Sql::query_read_only`]).
    pub async fn compare_grid(
        &self,
        selector: &str,
        expected: &[Map<String, Value>],
        opts: &GridCompareOptions,
    ) -> Result<GridReport> {
        let page = self.read_grid(selector, None).await?;
        compare_grid(selector, &page, expected, opts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn rows(v: Value) -> Vec<Map<String, Value>> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|r| r.as_object().unwrap().clone())
            .collect()
    }

    fn page() -> GridData {
        GridData::from_rows(
            &["Order #", "Customer", "Total", "Placed", "Actions"],
            &[
                &["1001", "Ada Park", "$1,200.00", "01/05/2024", "Edit"],
                &["1002", "Bo Lee", "12.7", "02/10/2024", "Edit"],
                &["1004", "Cy Ray", "3.00", "03/01/2024", "Edit"],
            ],
        )
    }

    fn db() -> Vec<Map<String, Value>> {
        rows(json!([
            {"OrderId": 1001, "Customer": "Ada Park", "Total": "1200.00", "Placed": "2024-01-05"},
            {"OrderId": 1002, "Customer": "Bo Lee", "Total": 12.07, "Placed": "2024-02-11 00:00:00"},
            {"OrderId": 1003, "Customer": "Di Fox", "Total": 5, "Placed": "2024-03-02"},
        ]))
    }

    fn opts() -> GridCompareOptions {
        GridCompareOptions {
            key: vec!["Order #".into()],
            columns: [("Order #".to_string(), "OrderId".to_string())].into(),
            ignore: vec!["Actions".into()],
            formats: [("Placed".to_string(), "date:MM/DD/YYYY".to_string())].into(),
            ..Default::default()
        }
    }

    #[test]
    fn matches_rows_by_key_and_reports_masked_differences() {
        let r = compare_grid("#orders", &page(), &db(), &opts()).unwrap();
        assert_eq!(r.matched_rows, 2);
        assert!(r.unmatched_page_columns.is_empty());
        assert_eq!(r.counts.get("value"), Some(&2), "{}", r.summary(20));
        assert_eq!(r.counts.get("extra_row"), Some(&1));
        assert_eq!(r.counts.get("missing_row"), Some(&1));
        let total = r.issues.iter().find(|i| i.column == "Total").unwrap();
        assert_eq!(total.problem, "a different number");
        assert_eq!(total.row, Some(2));
        // no whole value in the report by default
        let text = serde_json::to_string(&r).unwrap();
        assert!(
            !text.contains("12.07") && !text.contains("Di Fox"),
            "{text}"
        );
        let date = r.issues.iter().find(|i| i.column == "Placed").unwrap();
        assert_eq!(date.problem, "a different date");
        assert!(r.summary(10).contains("2 matched"));
    }

    #[test]
    fn same_numbers_and_dates_written_differently_pass() {
        let p = GridData::from_rows(&["Id", "Amount", "Day"], &[&["7", "12.70", "1/5/2024"]]);
        let e = rows(json!([{"id": 7, "amount": 12.7, "day": "2024-01-05T00:00:00Z"}]));
        let mut o = GridCompareOptions {
            key: vec!["Id".into()],
            formats: [("Day".to_string(), "date:M/D/YYYY".to_string())].into(),
            ..Default::default()
        };
        let r = compare_grid("t", &p, &e, &o).unwrap();
        assert!(r.ok(), "{}", r.summary(10));
        o.exact_numbers = true;
        let r = compare_grid("t", &p, &e, &o).unwrap();
        assert_eq!(r.counts.get("format"), Some(&1));
    }

    #[test]
    fn format_rules_run_on_page_cells() {
        let p = GridData::from_rows(&["Id", "Amount"], &[&["1", "12.7"]]);
        let e = rows(json!([{"Id": 1, "Amount": "12.70"}]));
        let o = GridCompareOptions {
            formats: [("Amount".to_string(), "decimal:2".to_string())].into(),
            ..Default::default()
        };
        let r = compare_grid("t", &p, &e, &o).unwrap();
        assert_eq!(r.counts.get("format"), Some(&1), "{}", r.summary(10));
        assert_eq!(r.counts.get("value"), None);
        assert!(
            !r.issues[0].problem.contains("12.70"),
            "{}",
            r.issues[0].problem
        );
    }

    #[test]
    fn by_position_and_show_values() {
        let p = GridData::from_rows(&["Name", "Email"], &[&["Ann", "ann@example.com"]]);
        let e = rows(json!([
            {"name": "Anne", "email": "ann@example.com"},
            {"name": "Ben", "email": "b@example.com"}
        ]));
        let o = GridCompareOptions {
            show_values: true,
            ..Default::default()
        };
        let r = compare_grid("t", &p, &e, &o).unwrap();
        assert_eq!(r.counts.get("missing_row"), Some(&1));
        let name = r.issues.iter().find(|i| i.column == "Name").unwrap();
        assert_eq!(
            (name.page.as_str(), name.expected.as_str()),
            ("Ann", "Anne")
        );
        // a sensitive column name stays masked even with show_values
        let p = GridData::from_rows(&["SSN"], &[&["123-45-6789"]]);
        let e = rows(json!([{"SSN": "123-45-6780"}]));
        let r = compare_grid("t", &p, &e, &o).unwrap();
        assert!(!r.issues[0].page.contains("123-45"), "{:?}", r.issues[0]);
    }

    #[test]
    fn duplicate_keys_and_bad_options() {
        let p = GridData::from_rows(&["Id"], &[&["1"], &["1"]]);
        let e = rows(json!([{"Id": 1}, {"Id": "1.0"}]));
        let o = GridCompareOptions {
            key: vec!["Id".into()],
            ..Default::default()
        };
        let r = compare_grid("t", &p, &e, &o).unwrap();
        assert_eq!(r.counts.get("duplicate_key"), Some(&2), "{}", r.summary(10));
        let bad = GridCompareOptions {
            key: vec!["Nope".into()],
            ..Default::default()
        };
        assert!(compare_grid("t", &p, &e, &bad).is_err());
    }
}
