//! Page inventory: the visible label/value pairs, form fields, headings and tables of a page as
//! JSON, a diff against a saved baseline, and a comparison with expected values (for example a
//! row from SQL Server). Read-only.
//!
//! Inventories written to disk are masked by default (SSN, DOB, phone... through
//! [`crate::sensitive`]), so a baseline file does not hold personal data. Diffs still notice changes,
//! because masked values keep the year or last digits.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::sensitive::Scanner;
use crate::tab::Tab;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Field {
    pub label: String,
    pub kind: String,
    pub value: String,
    pub disabled: bool,
    pub required: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Pair {
    pub label: String,
    pub value: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Table {
    pub name: String,
    pub headers: Vec<String>,
    pub rows: Vec<Vec<String>>,
    pub row_count: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Inventory {
    pub url: String,
    pub title: String,
    pub headings: Vec<String>,
    pub fields: Vec<Field>,
    pub pairs: Vec<Pair>,
    pub tables: Vec<Table>,
    pub buttons: Vec<String>,
    pub links: usize,
    /// true when values were masked before saving
    pub masked: bool,
}

impl Inventory {
    /// Every labelled value (form fields first, then label/value pairs). Labels repeat on some
    /// pages; later duplicates get " #2", " #3".
    pub fn values(&self) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        let mut add = |label: &str, value: &str| {
            let base = if label.is_empty() {
                "(no label)"
            } else {
                label
            };
            let mut key = base.to_string();
            let mut n = 2;
            while out.contains_key(&key) {
                key = format!("{base} #{n}");
                n += 1;
            }
            out.insert(key, value.to_string());
        };
        for f in &self.fields {
            add(&f.label, &f.value);
        }
        for p in &self.pairs {
            add(&p.label, &p.value);
        }
        out
    }

    /// Mask personal-data values in place (fields, pairs, table cells).
    pub fn mask(&mut self, scanner: &Scanner) {
        // the label goes in front so "DOB" context reaches the value
        let m = |label: &str, value: &str| {
            let label = label.replace(": ", " ");
            let t = scanner.mask_text(&format!("{label}: {value}"));
            match t.split_once(": ") {
                Some((_, v)) => v.to_string(),
                None => scanner.mask_text(value),
            }
        };
        for f in &mut self.fields {
            f.value = m(&f.label, &f.value);
        }
        for p in &mut self.pairs {
            p.value = m(&p.label, &p.value);
        }
        for t in &mut self.tables {
            for row in &mut t.rows {
                for (i, c) in row.iter_mut().enumerate() {
                    let h = t.headers.get(i).cloned().unwrap_or_default();
                    *c = m(&h, c);
                }
            }
        }
        self.masked = true;
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        std::fs::write(path, serde_json::to_string_pretty(self)?)
            .with_context(|| format!("writing {}", path.display()))
    }

    pub fn load(path: &Path) -> Result<Self> {
        let t = std::fs::read_to_string(path)
            .with_context(|| format!("reading baseline {}", path.display()))?;
        Ok(serde_json::from_str(&t)?)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Change {
    pub label: String,
    pub before: Option<String>,
    pub after: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct InventoryDiff {
    pub changed: Vec<Change>,
    pub headings_added: Vec<String>,
    pub headings_removed: Vec<String>,
    pub buttons_added: Vec<String>,
    pub buttons_removed: Vec<String>,
    /// table name -> (rows before, rows after, header change)
    pub tables: Vec<String>,
}

impl InventoryDiff {
    pub fn is_empty(&self) -> bool {
        self.changed.is_empty()
            && self.headings_added.is_empty()
            && self.headings_removed.is_empty()
            && self.buttons_added.is_empty()
            && self.buttons_removed.is_empty()
            && self.tables.is_empty()
    }

    pub fn to_markdown(&self) -> String {
        if self.is_empty() {
            return "No differences from the baseline.\n".into();
        }
        let mut out = String::from("| Label | Baseline | Now |\n|---|---|---|\n");
        let show = |v: &Option<String>| v.clone().unwrap_or_else(|| "(missing)".into());
        for c in &self.changed {
            out.push_str(&format!(
                "| {} | {} | {} |\n",
                c.label.replace('|', "\\|"),
                show(&c.before).replace('|', "\\|"),
                show(&c.after).replace('|', "\\|")
            ));
        }
        let list = |name: &str, v: &Vec<String>, out: &mut String| {
            if !v.is_empty() {
                out.push_str(&format!("\n{name}: {}\n", v.join(", ")));
            }
        };
        list("Headings added", &self.headings_added, &mut out);
        list("Headings removed", &self.headings_removed, &mut out);
        list("Buttons added", &self.buttons_added, &mut out);
        list("Buttons removed", &self.buttons_removed, &mut out);
        list("Tables", &self.tables, &mut out);
        out
    }
}

fn set_diff(a: &[String], b: &[String]) -> (Vec<String>, Vec<String>) {
    let added = b.iter().filter(|x| !a.contains(x)).cloned().collect();
    let removed = a.iter().filter(|x| !b.contains(x)).cloned().collect();
    (added, removed)
}

/// Compare two inventories. Labels in `ignore` (normalized, e.g. "printed at") are skipped,
/// for values that change every run.
pub fn diff(baseline: &Inventory, current: &Inventory, ignore: &[String]) -> InventoryDiff {
    let ign: Vec<String> = ignore.iter().map(|s| norm_label(s)).collect();
    let skip = |l: &str| {
        let n = norm_label(l);
        ign.iter().any(|i| n.starts_with(i.as_str()))
    };
    let (a, b) = (baseline.values(), current.values());
    let mut changed = Vec::new();
    for (k, v) in &a {
        if skip(k) {
            continue;
        }
        match b.get(k) {
            Some(w) if w == v => {}
            other => changed.push(Change {
                label: k.clone(),
                before: Some(v.clone()),
                after: other.cloned(),
            }),
        }
    }
    for (k, w) in &b {
        if !a.contains_key(k) && !skip(k) {
            changed.push(Change {
                label: k.clone(),
                before: None,
                after: Some(w.clone()),
            });
        }
    }
    let (headings_added, headings_removed) = set_diff(&baseline.headings, &current.headings);
    let (buttons_added, buttons_removed) = set_diff(&baseline.buttons, &current.buttons);
    let mut tables = Vec::new();
    for t in &baseline.tables {
        match current.tables.iter().find(|x| x.name == t.name) {
            None => tables.push(format!("{} removed", t.name)),
            Some(x) => {
                if x.headers != t.headers {
                    tables.push(format!(
                        "{} columns changed: [{}] -> [{}]",
                        t.name,
                        t.headers.join(", "),
                        x.headers.join(", ")
                    ));
                }
                if x.row_count != t.row_count {
                    tables.push(format!(
                        "{} rows {} -> {}",
                        t.name, t.row_count, x.row_count
                    ));
                } else if x.rows != t.rows {
                    let n = x.rows.iter().zip(&t.rows).filter(|(p, q)| p != q).count();
                    tables.push(format!("{} {n} row(s) changed", t.name));
                }
            }
        }
    }
    for x in &current.tables {
        if !baseline.tables.iter().any(|t| t.name == x.name) {
            tables.push(format!("{} added ({} rows)", x.name, x.row_count));
        }
    }
    InventoryDiff {
        changed,
        headings_added,
        headings_removed,
        buttons_added,
        buttons_removed,
        tables,
    }
}

/// "Date of Birth:" and "date_of_birth" both become "dateofbirth".
pub fn norm_label(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .collect::<String>()
        .to_lowercase()
}

fn norm_value(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Mismatch {
    pub label: String,
    pub expected: String,
    /// None when no label on the page matched
    pub actual: Option<String>,
}

/// Compare expected label -> value (for example SQL column -> value) with the page. Labels
/// match ignoring case, spaces and punctuation, and a page label that contains the expected
/// one counts (`Customer name` matches `name`). Values match ignoring case and spacing; an ISO
/// date also matches m/d/yyyy.
pub fn compare_expected(inv: &Inventory, expected: &BTreeMap<String, String>) -> Vec<Mismatch> {
    let vals = inv.values();
    let page: Vec<(String, &String)> = vals.iter().map(|(k, v)| (norm_label(k), v)).collect();
    let mut out = Vec::new();
    for (label, want) in expected {
        let n = norm_label(label);
        let found = page.iter().find(|(k, _)| *k == n).or_else(|| {
            page.iter()
                .find(|(k, _)| k.contains(&n) || (k.len() >= 3 && n.contains(k.as_str())))
        });
        match found {
            Some((_, got)) if same_value(want, got) => {}
            Some((_, got)) => out.push(Mismatch {
                label: label.clone(),
                expected: want.clone(),
                actual: Some((*got).clone()),
            }),
            None => out.push(Mismatch {
                label: label.clone(),
                expected: want.clone(),
                actual: None,
            }),
        }
    }
    out
}

fn same_value(want: &str, got: &str) -> bool {
    let (w, g) = (norm_value(want), norm_value(got));
    if w == g {
        return true;
    }
    if w.len() >= 10 && w.as_bytes()[4] == b'-' && w.as_bytes()[7] == b'-' {
        let (y, m, d) = (&w[0..4], &w[5..7], &w[8..10]);
        let short = format!(
            "{}/{}/{y}",
            m.trim_start_matches('0'),
            d.trim_start_matches('0')
        );
        return g == format!("{m}/{d}/{y}") || g == short || g.starts_with(&w[..10]);
    }
    // numbers: 12.50 vs 12.5
    if let (Ok(a), Ok(b)) = (w.parse::<f64>(), g.parse::<f64>()) {
        return (a - b).abs() < 1e-9;
    }
    false
}

/// First row of a `query_json` result (column -> value as text), for [`compare_expected`].
pub fn expected_from_row(row: &Value) -> BTreeMap<String, String> {
    row.as_object()
        .map(|m| {
            m.iter()
                .map(|(k, v)| {
                    (
                        k.clone(),
                        v.as_str()
                            .map(String::from)
                            .unwrap_or_else(|| v.to_string()),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Read the current page's inventory.
pub async fn capture(tab: &Tab) -> Result<Inventory> {
    let v = tab.helpers("L.inventory({maxRows: 50})").await?;
    Ok(serde_json::from_value(v)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inv() -> Inventory {
        Inventory {
            url: "http://x.test/app".into(),
            title: "Fixture Records".into(),
            headings: vec!["Record".into()],
            fields: vec![Field {
                label: "Record ID".into(),
                kind: "text".into(),
                value: "REC-0042".into(),
                ..Default::default()
            }],
            pairs: vec![
                Pair {
                    label: "Name".into(),
                    value: "Example, Alice".into(),
                },
                Pair {
                    label: "Date of birth".into(),
                    value: "03/12/1984".into(),
                },
                Pair {
                    label: "SSN".into(),
                    value: "123-45-6789".into(),
                },
            ],
            tables: vec![Table {
                name: "activity".into(),
                headers: vec!["Item".into(), "Status".into()],
                rows: vec![vec!["Item 1".into(), "Open".into()]],
                row_count: 500,
            }],
            buttons: vec!["Search".into()],
            links: 0,
            masked: false,
        }
    }

    #[test]
    fn diff_finds_changes() {
        let a = inv();
        let mut b = inv();
        b.pairs[0].value = "Example, Alicia".into();
        b.pairs.push(Pair {
            label: "Printed".into(),
            value: "now".into(),
        });
        b.tables[0].row_count = 499;
        b.buttons.push("Print".into());
        let d = diff(&a, &b, &["printed".into()]);
        assert_eq!(
            d.changed,
            vec![Change {
                label: "Name".into(),
                before: Some("Example, Alice".into()),
                after: Some("Example, Alicia".into())
            }]
        );
        assert_eq!(d.tables, vec!["activity rows 500 -> 499".to_string()]);
        assert_eq!(d.buttons_added, vec!["Print".to_string()]);
        assert!(diff(&a, &inv(), &[]).is_empty());
    }

    #[test]
    fn expected_values_from_sql_row() {
        let row = serde_json::json!({"record_id": "REC-0042", "name": "Example, Alice", "date_of_birth": "1984-03-12", "region": "North"});
        let m = compare_expected(&inv(), &expected_from_row(&row));
        assert_eq!(
            m,
            vec![Mismatch {
                label: "region".into(),
                expected: "North".into(),
                actual: None
            }]
        );
        let row = serde_json::json!({"name": "Sample, Bruno"});
        assert_eq!(
            compare_expected(&inv(), &expected_from_row(&row))[0]
                .actual
                .as_deref(),
            Some("Example, Alice")
        );
    }

    #[test]
    fn masking_for_baselines() {
        let mut i = inv();
        i.mask(Scanner::default_ref());
        let v = i.values();
        assert_eq!(v["SSN"], "***-**-6789");
        assert_eq!(v["Date of birth"], "**/**/1984");
        assert!(i.masked);
    }
}
