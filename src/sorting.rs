//! Is a column sorted the way it should be? Ascending or descending; compared as text
//! (case-insensitive by default), naturally (`item 2` before `item 10`), as numbers
//! (`$1,200.00`, `(3.00)`, `45%`) or as dates; empty values first, last or anywhere.
//!
//! The report names every place the order breaks (`row 4 "Baker" comes after row 3 "Carter"`),
//! the first row that differs from the correctly sorted column, and values that could not be
//! read as the chosen kind.

use std::cmp::Ordering;

use serde::{Deserialize, Serialize};

use crate::format::Cell;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Order {
    #[default]
    Asc,
    Desc,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SortKind {
    /// numbers if every value is a number, dates if every value is a date, else natural text
    #[default]
    Auto,
    Text,
    Natural,
    Numeric,
    /// a date format like `MM/DD/YYYY`; empty to detect common formats
    Date(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Nulls {
    First,
    Last,
    /// empty values are skipped
    #[default]
    Any,
}

/// How a column should be sorted. In JSON either `"asc"`/`"desc"` or an object.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct SortSpec {
    pub order: Order,
    pub kind: SortKind,
    pub case_sensitive: bool,
    pub nulls: Nulls,
}

impl<'de> Deserialize<'de> for SortSpec {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Short(String),
            Full {
                #[serde(default)]
                order: Order,
                #[serde(default)]
                kind: Option<String>,
                #[serde(default)]
                date_format: Option<String>,
                #[serde(default)]
                case_sensitive: bool,
                #[serde(default)]
                nulls: Nulls,
            },
        }
        match Raw::deserialize(d)? {
            Raw::Short(s) => SortSpec::parse(&s).map_err(serde::de::Error::custom),
            Raw::Full {
                order,
                kind,
                date_format,
                case_sensitive,
                nulls,
            } => {
                let kind = match kind.as_deref().map(str::to_ascii_lowercase).as_deref() {
                    None | Some("auto") => SortKind::Auto,
                    Some("text") => SortKind::Text,
                    Some("natural") => SortKind::Natural,
                    Some("numeric") | Some("number") => SortKind::Numeric,
                    Some("date") => SortKind::Date(date_format.unwrap_or_default()),
                    Some(other) => {
                        return Err(serde::de::Error::custom(format!(
                            "unknown sort kind {other}"
                        )));
                    }
                };
                Ok(SortSpec {
                    order,
                    kind,
                    case_sensitive,
                    nulls,
                })
            }
        }
    }
}

impl SortSpec {
    pub fn asc() -> Self {
        Self::default()
    }
    pub fn desc() -> Self {
        Self {
            order: Order::Desc,
            ..Self::default()
        }
    }
    /// `asc`, `desc`, optionally with words: `desc numeric`, `asc date:MM/DD/YYYY nulls-last`,
    /// `asc text case-sensitive`.
    pub fn parse(s: &str) -> anyhow::Result<Self> {
        let mut spec = Self::default();
        for w in s.split_whitespace() {
            let lw = w.to_ascii_lowercase();
            match lw.as_str() {
                "asc" | "ascending" => spec.order = Order::Asc,
                "desc" | "descending" => spec.order = Order::Desc,
                "auto" => spec.kind = SortKind::Auto,
                "text" => spec.kind = SortKind::Text,
                "natural" => spec.kind = SortKind::Natural,
                "numeric" | "number" => spec.kind = SortKind::Numeric,
                "date" => spec.kind = SortKind::Date(String::new()),
                "case-sensitive" => spec.case_sensitive = true,
                "case-insensitive" => spec.case_sensitive = false,
                "nulls-first" => spec.nulls = Nulls::First,
                "nulls-last" => spec.nulls = Nulls::Last,
                _ if lw.starts_with("date:") => spec.kind = SortKind::Date(w[5..].to_string()),
                _ => anyhow::bail!(
                    "unknown sort word `{w}` (asc, desc, text, natural, numeric, date[:FORMAT], case-sensitive, nulls-first, nulls-last)"
                ),
            }
        }
        Ok(spec)
    }
    pub fn describe(&self) -> String {
        let kind = match &self.kind {
            SortKind::Auto => "auto".to_string(),
            SortKind::Text => "text".into(),
            SortKind::Natural => "natural".into(),
            SortKind::Numeric => "numeric".into(),
            SortKind::Date(f) if f.is_empty() => "date".into(),
            SortKind::Date(f) => format!("date {f}"),
        };
        format!(
            "{} {kind}{}{}",
            if self.order == Order::Asc {
                "ascending"
            } else {
                "descending"
            },
            if self.case_sensitive {
                ", case-sensitive"
            } else {
                ""
            },
            match self.nulls {
                Nulls::First => ", empty first",
                Nulls::Last => ", empty last",
                Nulls::Any => "",
            }
        )
    }
}

/// Values that count as empty.
pub fn is_null(v: &str) -> bool {
    let t = v.trim();
    t.is_empty()
        || matches!(
            t.to_ascii_lowercase().as_str(),
            "-" | "--" | "\u{2014}" | "\u{2013}" | "n/a" | "na" | "null" | "none"
        )
}

#[derive(Debug, Clone, PartialEq)]
enum Key {
    Num(f64),
    Text(Vec<Part>),
}

#[derive(Debug, Clone, PartialEq, PartialOrd)]
enum Part {
    Num(f64),
    Str(String),
}

fn natural_key(v: &str, case_sensitive: bool) -> Vec<Part> {
    let s = if case_sensitive {
        v.to_string()
    } else {
        v.to_lowercase()
    };
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut digits = false;
    for c in s.trim().chars() {
        if c.is_ascii_digit() != digits && !cur.is_empty() {
            out.push(if digits {
                Part::Num(cur.parse().unwrap_or(0.0))
            } else {
                Part::Str(std::mem::take(&mut cur))
            });
            cur.clear();
        }
        digits = c.is_ascii_digit();
        cur.push(c);
    }
    if !cur.is_empty() {
        out.push(if digits {
            Part::Num(cur.parse().unwrap_or(0.0))
        } else {
            Part::Str(cur)
        });
    }
    out
}

fn cmp_parts(a: &[Part], b: &[Part]) -> Ordering {
    for (x, y) in a.iter().zip(b) {
        let o = match (x, y) {
            (Part::Num(p), Part::Num(q)) => p.total_cmp(q),
            (Part::Str(p), Part::Str(q)) => p.cmp(q),
            (Part::Num(_), Part::Str(_)) => Ordering::Less,
            (Part::Str(_), Part::Num(_)) => Ordering::Greater,
        };
        if o != Ordering::Equal {
            return o;
        }
    }
    a.len().cmp(&b.len())
}

fn cmp_key(a: &Key, b: &Key) -> Ordering {
    match (a, b) {
        (Key::Num(x), Key::Num(y)) => x.total_cmp(y),
        (Key::Text(x), Key::Text(y)) => cmp_parts(x, y),
        (Key::Num(_), Key::Text(_)) => Ordering::Less,
        (Key::Text(_), Key::Num(_)) => Ordering::Greater,
    }
}

const DATE_FORMATS: [&str; 8] = [
    "MM/DD/YYYY",
    "M/D/YYYY",
    "YYYY-MM-DD",
    "MM-DD-YYYY",
    "MM/DD/YYYY hh:mm A",
    "MM/DD/YYYY HH:mm",
    "YYYY-MM-DDTHH:mm:ss",
    "DD-MMM-YYYY",
];

/// A date as a sortable number (seconds-ish), with the given format or the common ones.
pub fn date_key(v: &str, format: &str) -> Option<f64> {
    let fmts: Vec<&str> = if format.is_empty() {
        DATE_FORMATS.to_vec()
    } else {
        vec![format]
    };
    let t = v.trim();
    for f in fmts {
        if let Some((y, mo, d, h, mi, s)) = crate::format::parse_date_parts(f, t) {
            return Some(
                ((((y as f64 * 13.0 + mo as f64) * 32.0 + d as f64) * 24.0 + h as f64) * 60.0
                    + mi as f64)
                    * 60.0
                    + s as f64,
            );
        }
    }
    None
}

/// One place where the order breaks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Break {
    pub row: usize,
    pub value: String,
    pub prev_row: usize,
    pub prev: String,
    pub loc: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SortReport {
    pub name: String,
    pub expected: String,
    /// the kind actually used (`numeric` when `auto` found only numbers)
    pub compared_as: String,
    pub checked: usize,
    pub breaks: Vec<Break>,
    /// first row (1-based position) where the column differs from the sorted column
    pub first_difference: Option<FirstDiff>,
    /// values that could not be read as the kind (numbers or dates)
    pub unreadable: Vec<(usize, String)>,
    /// empty values in the wrong place (with nulls first/last)
    pub misplaced_empty: Vec<usize>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FirstDiff {
    pub position: usize,
    pub row: usize,
    pub found: String,
    pub expected: String,
}

impl SortReport {
    pub fn ok(&self) -> bool {
        self.breaks.is_empty() && self.unreadable.is_empty() && self.misplaced_empty.is_empty()
    }
    pub fn summary(&self, max: usize) -> String {
        let mut s = format!(
            "{} is not sorted {} (compared as {}): {} break{}",
            if self.name.is_empty() {
                "column"
            } else {
                &self.name
            },
            self.expected,
            self.compared_as,
            self.breaks.len(),
            if self.breaks.len() == 1 { "" } else { "s" }
        );
        if let Some(d) = &self.first_difference {
            s.push_str(&format!(
                "\n  first difference at position {}: found {:?}, sorted order has {:?}",
                d.position, d.found, d.expected
            ));
        }
        for b in self.breaks.iter().take(max) {
            s.push_str(&format!(
                "\n  row {} {:?} comes after row {} {:?}",
                b.row, b.value, b.prev_row, b.prev
            ));
        }
        if self.breaks.len() > max {
            s.push_str(&format!("\n  ... and {} more", self.breaks.len() - max));
        }
        for (row, v) in self.unreadable.iter().take(max) {
            s.push_str(&format!(
                "\n  row {row} {v:?} could not be read as {}",
                self.compared_as
            ));
        }
        if !self.misplaced_empty.is_empty() {
            s.push_str(&format!(
                "\n  empty values out of place at rows {:?}",
                self.misplaced_empty
            ));
        }
        s
    }
}

/// Check the order of a column.
pub fn check_sorted(name: &str, spec: &SortSpec, cells: &[Cell]) -> SortReport {
    let values: Vec<&Cell> = cells.iter().filter(|c| !is_null(&c.raw)).collect();
    let kind = match &spec.kind {
        SortKind::Auto
            if !values.is_empty()
                && values
                    .iter()
                    .all(|c| crate::format::parse_number(&c.raw).is_some()) =>
        {
            SortKind::Numeric
        }
        SortKind::Auto
            if !values.is_empty() && values.iter().all(|c| date_key(&c.raw, "").is_some()) =>
        {
            SortKind::Date(String::new())
        }
        SortKind::Auto => SortKind::Natural,
        k => k.clone(),
    };
    let mut unreadable = Vec::new();
    let mut keyed: Vec<(&Cell, Key)> = Vec::new();
    for c in &values {
        let k = match &kind {
            SortKind::Numeric => crate::format::parse_number(&c.raw).map(Key::Num),
            SortKind::Date(f) => date_key(&c.raw, f).map(Key::Num),
            SortKind::Text => Some(Key::Text(vec![Part::Str(if spec.case_sensitive {
                c.raw.trim().to_string()
            } else {
                c.raw.trim().to_lowercase()
            })])),
            _ => Some(Key::Text(natural_key(&c.raw, spec.case_sensitive))),
        };
        match k {
            Some(k) => keyed.push((c, k)),
            None => unreadable.push((c.row, c.raw.clone())),
        }
    }
    let wrong = |o: Ordering| match spec.order {
        Order::Asc => o == Ordering::Greater,
        Order::Desc => o == Ordering::Less,
    };
    let mut breaks = Vec::new();
    for w in keyed.windows(2) {
        let (a, ka) = &w[0];
        let (b, kb) = &w[1];
        if wrong(cmp_key(ka, kb)) {
            breaks.push(Break {
                row: b.row,
                value: b.raw.clone(),
                prev_row: a.row,
                prev: a.raw.clone(),
                loc: b.loc.clone(),
            });
        }
    }
    let mut sorted = keyed.clone();
    sorted.sort_by(|(_, a), (_, b)| {
        let o = cmp_key(a, b);
        if spec.order == Order::Desc {
            o.reverse()
        } else {
            o
        }
    });
    let first_difference = keyed
        .iter()
        .zip(&sorted)
        .enumerate()
        .find(|(_, ((_, a), (_, b)))| cmp_key(a, b) != Ordering::Equal)
        .map(|(i, ((c, _), (s, _)))| FirstDiff {
            position: i + 1,
            row: c.row,
            found: c.raw.clone(),
            expected: s.raw.clone(),
        });
    // empties: with First they must all come before any value, with Last after
    let mut misplaced_empty = Vec::new();
    let flags: Vec<bool> = cells.iter().map(|c| is_null(&c.raw)).collect();
    match spec.nulls {
        Nulls::First => {
            let first_value = flags.iter().position(|n| !n).unwrap_or(flags.len());
            misplaced_empty.extend(
                cells
                    .iter()
                    .zip(&flags)
                    .skip(first_value)
                    .filter(|(_, n)| **n)
                    .map(|(c, _)| c.row),
            );
        }
        Nulls::Last => {
            let last_value = flags.iter().rposition(|n| !n).map(|i| i + 1).unwrap_or(0);
            misplaced_empty.extend(
                cells
                    .iter()
                    .zip(&flags)
                    .take(last_value)
                    .filter(|(_, n)| **n)
                    .map(|(c, _)| c.row),
            );
        }
        Nulls::Any => {}
    }
    let compared_as = match &kind {
        SortKind::Date(f) if f.is_empty() => "date".to_string(),
        SortKind::Date(f) => format!("date {f}"),
        SortKind::Numeric => "numbers".into(),
        SortKind::Text => "text".into(),
        _ => "natural text".into(),
    };
    SortReport {
        name: name.into(),
        expected: spec.describe(),
        compared_as,
        checked: cells.len(),
        breaks,
        first_difference,
        unreadable,
        misplaced_empty,
    }
}

/// Plain strings to cells (row numbers from 1).
pub fn cells(values: &[impl AsRef<str>]) -> Vec<Cell> {
    values
        .iter()
        .enumerate()
        .map(|(i, v)| Cell::new(i + 1, v.as_ref()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(spec: &str, v: &[&str]) -> SortReport {
        check_sorted("col", &SortSpec::parse(spec).unwrap(), &cells(v))
    }

    #[test]
    fn text_and_natural() {
        assert!(check("asc", &["alpha", "Bravo", "charlie"]).ok());
        let r = check("asc text case-sensitive", &["alpha", "Bravo", "charlie"]);
        assert_eq!(r.breaks.len(), 1);
        assert!(check("asc", &["item 2", "item 10", "item 11"]).ok());
        let r = check("asc text", &["item 2", "item 10"]);
        assert!(!r.ok(), "plain text puts 10 before 2");
        let r = check("desc", &["Carter", "Baker", "Daniels", "Adams"]);
        assert_eq!(r.breaks.len(), 1);
        assert_eq!(r.breaks[0].row, 3);
        let d = r.first_difference.clone().unwrap();
        assert_eq!(
            (d.position, d.found.as_str(), d.expected.as_str()),
            (1, "Carter", "Daniels")
        );
        assert!(
            r.summary(5)
                .contains("row 3 \"Daniels\" comes after row 2 \"Baker\"")
        );
    }

    #[test]
    fn numbers_and_dates() {
        let r = check("asc", &["$1,200.00", "$950.00", "($3.00)"]);
        assert_eq!(r.compared_as, "numbers");
        assert_eq!(r.breaks.len(), 2);
        assert!(check("desc", &["$1,200.00", "$950.00", "($3.00)"]).ok());
        assert!(check("asc", &["9", "10", "100"]).ok());
        let r = check("desc date", &["03/07/2025", "12/01/2024", "01/15/2025"]);
        assert_eq!(r.compared_as, "date");
        assert_eq!(r.breaks.len(), 1);
        assert!(check("asc date:YYYY-MM-DD", &["2024-12-01", "2025-01-15"]).ok());
        let r = check("asc numeric", &["1", "two", "3"]);
        assert_eq!(r.unreadable, vec![(2, "two".to_string())]);
        assert!(!r.ok());
    }

    #[test]
    fn nulls() {
        assert!(check("asc", &["a", "", "b"]).ok());
        let r = check("asc nulls-last", &["a", "", "b", "N/A"]);
        assert_eq!(r.misplaced_empty, vec![2]);
        assert!(check("asc nulls-first", &["", "-", "a", "b"]).ok());
        assert_eq!(
            check("asc nulls-first", &["a", "", "b"]).misplaced_empty,
            vec![2]
        );
    }

    #[test]
    fn specs() {
        let s: SortSpec = serde_json::from_str("\"desc numeric\"").unwrap();
        assert_eq!((s.order, s.kind), (Order::Desc, SortKind::Numeric));
        let s: SortSpec = serde_json::from_str(
            r#"{"order":"asc","kind":"date","date_format":"MM/DD/YYYY","nulls":"last"}"#,
        )
        .unwrap();
        assert_eq!(s.kind, SortKind::Date("MM/DD/YYYY".into()));
        assert_eq!(s.nulls, Nulls::Last);
        assert!(SortSpec::parse("sideways").is_err());
    }
}
