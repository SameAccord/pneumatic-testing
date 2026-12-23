//! Excel workbooks (.xlsx, .xlsm): read sheets and cells, change cells, fill `{{name}}`
//! placeholders, and write a new workbook from a table.
//!
//! What it reads: the value each cell holds (shared strings, inline strings, numbers, booleans,
//! errors) and dates, which Excel keeps as numbers with a date format. A formula's value is the
//! one Excel saved with the file; after this changes cells, Excel works the formulas out again
//! when the file is opened, but reading the changed file here still shows the old results.
//! Not read: charts, pictures, comments, pivot tables, the old binary .xls.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use anyhow::{Context, Result, bail};

use super::pkg::Package;
use super::xml::{self, Doc, Element, Node};
use super::{FillReport, Table, Values, fill_text};

/// What a cell holds.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Empty,
    Text(String),
    Number(f64),
    Bool(bool),
    /// a date and/or time, as Excel's serial number (days since 1899-12-30)
    Date(f64),
    /// `#DIV/0!`, `#N/A`...
    Error(String),
}

impl Value {
    /// The value as text: numbers without trailing zeros, dates as `2026-12-22` (with
    /// `14:30` when there is a time), booleans as TRUE/FALSE.
    pub fn display(&self) -> String {
        match self {
            Value::Empty => String::new(),
            Value::Text(t) => t.clone(),
            Value::Number(n) => number_text(*n),
            Value::Bool(b) => if *b { "TRUE" } else { "FALSE" }.into(),
            Value::Date(d) => date_text(*d),
            Value::Error(e) => e.clone(),
        }
    }
    pub fn is_empty(&self) -> bool {
        matches!(self, Value::Empty) || matches!(self, Value::Text(t) if t.is_empty())
    }
}

/// A number as Excel shows it in General format (15 significant digits, no trailing zeros).
pub fn number_text(n: f64) -> String {
    if !n.is_finite() {
        return n.to_string();
    }
    if n == n.trunc() && n.abs() < 1e15 {
        return format!("{}", n as i64);
    }
    let mag = n.abs().log10().floor() as i32;
    let p = 10f64.powi(14 - mag);
    let r = (n * p).round() / p;
    let s = format!("{r}");
    if s.contains('e') { format!("{n}") } else { s }
}

/// Days since 1970-01-01 to a civil date.
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = if m > 2 { m - 3 } else { m + 9 } as i64;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Excel's day 0 (1899-12-30, which also absorbs Excel's made-up 1900-02-29) in Unix days.
const EXCEL_EPOCH: i64 = -25_569;

/// A serial date as `2026-12-22`, `2026-12-22 14:30`, or `14:30` for a time alone.
pub fn date_text(serial: f64) -> String {
    let day = serial.floor().clamp(-1e9, 1e9);
    let mut secs = ((serial - day).clamp(0.0, 1.0) * 86_400.0).round() as i64;
    let mut day = day as i64;
    if secs >= 86_400 {
        day += 1;
        secs -= 86_400;
    }
    let (y, m, d) = civil(EXCEL_EPOCH + day);
    let (h, mi, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    let time = if s == 0 {
        format!("{h:02}:{mi:02}")
    } else {
        format!("{h:02}:{mi:02}:{s:02}")
    };
    if day == 0 && secs > 0 {
        time
    } else if secs == 0 {
        format!("{y:04}-{m:02}-{d:02}")
    } else {
        format!("{y:04}-{m:02}-{d:02} {time}")
    }
}

/// `2026-12-22`, `12/22/2026` (US order) or `2026-12-22 14:30` as an Excel serial date.
pub fn parse_date(s: &str) -> Option<f64> {
    let s = s.trim();
    let (date, time) = match s.split_once([' ', 'T']) {
        Some((d, t)) => (d, Some(t)),
        None => (s, None),
    };
    let nums: Vec<&str> = date.split(['-', '/']).collect();
    if nums.len() != 3 {
        return None;
    }
    let n: Vec<i64> = nums.iter().map(|x| x.parse().ok()).collect::<Option<_>>()?;
    let (y, m, d) = if nums[0].len() == 4 {
        (n[0], n[1], n[2])
    } else if nums[2].len() == 4 {
        (n[2], n[0], n[1])
    } else {
        return None;
    };
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || !(1900..=9999).contains(&y) {
        return None;
    }
    let mut serial = (days_from_civil(y, m as u32, d as u32) - EXCEL_EPOCH) as f64;
    if let Some(t) = time {
        let p: Vec<i64> = t
            .split(':')
            .map(|x| x.parse().ok())
            .collect::<Option<_>>()?;
        if p.len() < 2 || p[0] > 23 || p[1] > 59 {
            return None;
        }
        let secs = p[0] * 3600 + p[1] * 60 + p.get(2).copied().unwrap_or(0);
        serial += secs as f64 / 86_400.0;
    }
    Some(serial)
}

/// `B12` as (row 12, column 2), both from 1.
pub fn parse_ref(r: &str) -> Option<(u32, u32)> {
    let r = r.trim().replace('$', "");
    let split = r.find(|c: char| c.is_ascii_digit())?;
    let (letters, digits) = r.split_at(split);
    if letters.is_empty() || letters.len() > 3 || !letters.chars().all(|c| c.is_ascii_alphabetic())
    {
        return None;
    }
    let col = letters
        .to_ascii_uppercase()
        .bytes()
        .fold(0u32, |a, b| a * 26 + (b - b'A' + 1) as u32);
    let row: u32 = digits.parse().ok()?;
    (row >= 1 && col <= 16_384 && row <= 1_048_576).then_some((row, col))
}

/// Column 28 is `AB`.
pub fn col_name(mut col: u32) -> String {
    let mut s = Vec::new();
    while col > 0 {
        let r = (col - 1) % 26;
        s.push(b'A' + r as u8);
        col = (col - 1) / 26;
    }
    s.reverse();
    String::from_utf8(s).unwrap_or_default()
}

pub fn cell_ref(row: u32, col: u32) -> String {
    format!("{}{row}", col_name(col))
}

#[derive(Debug, Clone, PartialEq)]
pub struct Cell {
    pub value: Value,
    pub formula: Option<String>,
    /// the cell's number format (`mm/dd/yyyy`, `#,##0.00`), when it has one
    pub format: Option<String>,
}

impl Cell {
    /// The value as Excel shows it: dates and numbers in the cell's own format (`12/22/2026`,
    /// `1,250.00`, `45%`), else as [`Value::display`].
    pub fn text(&self) -> String {
        match (&self.value, &self.format) {
            (Value::Date(d), Some(f)) => format_date(*d, f).unwrap_or_else(|| date_text(*d)),
            (Value::Number(n), Some(f)) => format_number(*n, f).unwrap_or_else(|| number_text(*n)),
            (v, _) => v.display(),
        }
    }
}

/// The section of a format code that applies (`pos;neg;zero;text`) and whether it is the
/// negative one.
fn section(code: &str, n: f64) -> (String, bool) {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut q = false;
    for c in code.chars() {
        if c == '"' {
            q = !q;
        }
        if c == ';' && !q {
            parts.push(std::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
    }
    parts.push(cur);
    if n < 0.0 && parts.len() >= 2 {
        (parts[1].clone(), true)
    } else if n == 0.0 && parts.len() >= 3 {
        (parts[2].clone(), false)
    } else {
        (parts[0].clone(), false)
    }
}

/// A date in an Excel date format (`mm/dd/yyyy`, `d-mmm-yy`, `h:mm AM/PM`...). `None` for a
/// format this does not understand.
pub fn format_date(serial: f64, code: &str) -> Option<String> {
    let (code, _) = section(code, serial);
    let day = serial.floor().clamp(-1e9, 1e9);
    let mut secs = ((serial - day).clamp(0.0, 1.0) * 86_400.0).round() as i64;
    let mut dayn = day as i64;
    if secs >= 86_400 {
        dayn += 1;
        secs -= 86_400;
    }
    let (y, mo, d) = civil(EXCEL_EPOCH + dayn);
    let (h, mi, se) = (secs / 3600, secs / 60 % 60, secs % 60);
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    const DAYS: [&str; 7] = [
        "Thursday",
        "Friday",
        "Saturday",
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
    ];
    let weekday = DAYS[(EXCEL_EPOCH + dayn).rem_euclid(7) as usize];
    // tokens: (kind, text); kind: L literal, or a letter run
    let mut toks: Vec<(char, String)> = Vec::new();
    let chars: Vec<char> = code.chars().collect();
    let mut i = 0;
    let ampm =
        code.to_ascii_uppercase().contains("AM/PM") || code.to_ascii_uppercase().contains("A/P");
    while i < chars.len() {
        let c = chars[i];
        match c {
            '"' => {
                let mut lit = String::new();
                i += 1;
                while i < chars.len() && chars[i] != '"' {
                    lit.push(chars[i]);
                    i += 1;
                }
                toks.push(('L', lit));
            }
            '\\' => {
                if let Some(n) = chars.get(i + 1) {
                    toks.push(('L', n.to_string()));
                }
                i += 1;
            }
            '[' => {
                let mut inner = String::new();
                i += 1;
                while i < chars.len() && chars[i] != ']' {
                    inner.push(chars[i]);
                    i += 1;
                }
                let l = inner.to_ascii_lowercase();
                if l.chars().all(|c| c == 'h') && !l.is_empty() {
                    toks.push(('H', format!("{}", h + dayn * 24)));
                } else if l.chars().all(|c| c == 'm') && !l.is_empty() {
                    toks.push(('L', format!("{}", secs / 60 + dayn * 1440)));
                }
            }
            '_' | '*' => i += 1,
            'A' | 'a'
                if code[code.char_indices().nth(i).map(|x| x.0).unwrap_or(0)..]
                    .to_ascii_uppercase()
                    .starts_with("AM/PM") =>
            {
                toks.push(('L', if h < 12 { "AM" } else { "PM" }.into()));
                i += 4;
            }
            'A' | 'a'
                if code[code.char_indices().nth(i).map(|x| x.0).unwrap_or(0)..]
                    .to_ascii_uppercase()
                    .starts_with("A/P") =>
            {
                toks.push(('L', if h < 12 { "A" } else { "P" }.into()));
                i += 2;
            }
            c if c.is_ascii_alphabetic() && "ymdhsYMDHS".contains(c) => {
                let mut run = String::new();
                while i < chars.len() && chars[i].eq_ignore_ascii_case(&c) {
                    run.push(chars[i].to_ascii_lowercase());
                    i += 1;
                }
                toks.push((c.to_ascii_lowercase(), run));
                continue;
            }
            '0' if matches!(toks.last(), Some(('L', l)) if l == ".") => {}
            c if c.is_ascii_alphabetic() && c != 'e' && c != 'E' => return None,
            c => toks.push(('L', c.to_string())),
        }
        i += 1;
    }
    // m after h, or before s, is minutes
    let kinds: Vec<char> = toks.iter().map(|t| t.0).collect();
    let mut out = String::new();
    for (k, (kind, run)) in toks.iter().enumerate() {
        let prev = kinds[..k].iter().rev().find(|c| **c != 'L');
        let next = kinds[k + 1..].iter().find(|c| **c != 'L');
        let piece = match kind {
            'L' | 'H' => run.clone(),
            'y' => {
                if run.len() <= 2 {
                    format!("{:02}", y.rem_euclid(100))
                } else {
                    format!("{y:04}")
                }
            }
            'm' if matches!(prev, Some('h') | Some('H')) || matches!(next, Some('s')) => {
                if run.len() >= 2 {
                    format!("{mi:02}")
                } else {
                    mi.to_string()
                }
            }
            'm' => match run.len() {
                1 => mo.to_string(),
                2 => format!("{mo:02}"),
                3 => MONTHS[mo as usize - 1][..3].to_string(),
                4 => MONTHS[mo as usize - 1].to_string(),
                _ => MONTHS[mo as usize - 1][..1].to_string(),
            },
            'd' => match run.len() {
                1 => d.to_string(),
                2 => format!("{d:02}"),
                3 => weekday[..3].to_string(),
                _ => weekday.to_string(),
            },
            'h' => {
                let hh = if ampm {
                    let x = h % 12;
                    if x == 0 { 12 } else { x }
                } else {
                    h
                };
                if run.len() >= 2 {
                    format!("{hh:02}")
                } else {
                    hh.to_string()
                }
            }
            's' => {
                if run.len() >= 2 {
                    format!("{se:02}")
                } else {
                    se.to_string()
                }
            }
            _ => return None,
        };
        out.push_str(&piece);
    }
    Some(out)
}

/// The closest fraction to `x` (0 <= x < 1) with a denominator of at most `max_den`.
fn best_fraction(x: f64, max_den: u64) -> (u64, u64) {
    let (mut best_n, mut best_d, mut best_err) = (0u64, 1u64, x.abs());
    for d in 1..=max_den {
        let n = (x * d as f64).round() as u64;
        let err = (x - n as f64 / d as f64).abs();
        if err < best_err - 1e-12 {
            (best_n, best_d, best_err) = (n, d, err);
        }
    }
    (best_n, best_d)
}

/// Scientific (`0.00E+00`, engineering `##0.0E+0`) and fraction (`# ?/?`) formats; the code
/// is one section, with no quoted text left that holds `E`, `?` or `/`.
fn format_special(n: f64, sec: &str) -> Option<String> {
    let low = sec.to_ascii_lowercase();
    if let Some(e) = low.find('e') {
        let (mant, exp) = (&sec[..e], &sec[e + 1..]);
        let (ip, fp) = mant.split_once('.').unwrap_or((mant, ""));
        let int_digits = ip.chars().filter(|c| matches!(c, '0' | '#')).count().max(1);
        let decimals = fp.chars().filter(|c| matches!(c, '0' | '#')).count();
        let exp_digits = exp.chars().filter(|c| *c == '0').count().max(1);
        let show_plus = exp.starts_with('+');
        let a = n.abs();
        let mut x = if a == 0.0 {
            0
        } else {
            a.log10().floor() as i32
        };
        // engineering: the exponent is a multiple of the integer digits (`##0` -> 3)
        if int_digits > 1 && ip.contains('#') {
            x = x.div_euclid(int_digits as i32) * int_digits as i32;
        }
        let mut m = if a == 0.0 { 0.0 } else { a / 10f64.powi(x) };
        let mut body = format!("{m:.decimals$}");
        if a != 0.0
            && body
                .split('.')
                .next()
                .is_some_and(|i| i.len() > int_digits.max(1))
        {
            // rounding carried into another digit (9.995 -> 10.00)
            x += if int_digits > 1 && ip.contains('#') {
                int_digits as i32
            } else {
                1
            };
            m = a / 10f64.powi(x);
            body = format!("{m:.decimals$}");
        }
        let sign = if n < 0.0 { "-" } else { "" };
        let es = if x < 0 {
            "-"
        } else if show_plus {
            "+"
        } else {
            ""
        };
        return Some(format!(
            "{sign}{body}E{es}{:0width$}",
            x.unsigned_abs(),
            width = exp_digits
        ));
    }
    let (whole_part, frac) = match low.split_once(' ') {
        Some((w, f)) if w.contains(['#', '0']) => (true, f.trim()),
        _ => (false, low.trim()),
    };
    let (num, den) = frac.split_once('/')?;
    let a = n.abs();
    let (w, rest) = if whole_part {
        (a.trunc(), a.fract())
    } else {
        (0.0, a)
    };
    let fixed: Option<u64> = den.trim().parse().ok();
    let (mut fn_, fd) = match fixed {
        Some(d) if d > 0 => ((rest * d as f64).round() as u64, d),
        _ => {
            let digits = den
                .chars()
                .filter(|c| matches!(c, '?' | '#' | '0'))
                .count()
                .clamp(1, 4);
            let max = 10u64.pow(digits as u32) - 1;
            if whole_part {
                best_fraction(rest, max)
            } else {
                // no whole part: the whole number goes into the fraction (1.5 -> 3/2)
                let (fn0, fd0) = best_fraction(rest.fract(), max);
                (fn0 + rest.trunc() as u64 * fd0, fd0)
            }
        }
    };
    let mut w = w as u64;
    if whole_part && fn_ == fd && fd > 0 {
        w += 1;
        fn_ = 0;
    }
    let _ = num;
    let sign = if n < 0.0 { "-" } else { "" };
    Some(match (whole_part, w, fn_) {
        (true, 0, 0) => "0".to_string(),
        (true, w, 0) => format!("{sign}{w}"),
        (true, 0, f) => format!("{sign}{f}/{fd}"),
        (true, w, f) => format!("{sign}{w} {f}/{fd}"),
        (false, _, f) => format!("{sign}{f}/{fd}"),
    })
}

/// A number in an Excel number format (`0.00`, `#,##0`, `$#,##0.00`, `0%`, `0.00E+00`,
/// `# ?/?`). `None` for a format this does not understand.
pub fn format_number(n: f64, code: &str) -> Option<String> {
    // Excel's own limit is 255 characters; far longer ones ask for more digits than Rust formats
    if code.len() > 1024 {
        return None;
    }
    let (sec, neg_section) = section(code, n);
    let low = sec.to_ascii_lowercase();
    if low.trim().is_empty() || low.contains("general") || low.trim() == "@" {
        return Some(number_text(n));
    }
    // fractions and scientific notation (outside quoted text) are not done here
    let bare: String = {
        let mut b = String::new();
        let (mut q, mut br) = (false, false);
        for c in low.chars() {
            match c {
                '"' => q = !q,
                '[' if !q => br = true,
                ']' if !q => br = false,
                c if !q && !br => b.push(c),
                _ => {}
            }
        }
        b
    };
    if bare.contains('e') || bare.contains('?') || bare.contains('/') {
        if sec.contains('"') || sec.contains('[') || !n.is_finite() {
            return None;
        }
        return format_special(n, sec.trim());
    }
    let (mut pre, mut num, mut post) = (String::new(), String::new(), String::new());
    let chars: Vec<char> = sec.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let lit = match c {
            '"' => {
                let mut l = String::new();
                i += 1;
                while i < chars.len() && chars[i] != '"' {
                    l.push(chars[i]);
                    i += 1;
                }
                Some(l)
            }
            '\\' => {
                i += 1;
                chars.get(i).map(|c| c.to_string())
            }
            '[' => {
                let mut l = String::new();
                i += 1;
                while i < chars.len() && chars[i] != ']' {
                    l.push(chars[i]);
                    i += 1;
                }
                // [$€-407] is a currency symbol; [Red] and [<0] are not shown
                l.strip_prefix('$')
                    .map(|x| x.split('-').next().unwrap_or("").to_string())
            }
            '_' => {
                i += 1;
                Some(" ".into())
            }
            '*' => {
                i += 1;
                None
            }
            '0' | '#' | '.' | ',' => {
                num.push(c);
                None
            }
            c => Some(c.to_string()),
        };
        if let Some(l) = lit {
            if num.is_empty() {
                pre.push_str(&l)
            } else {
                post.push_str(&l)
            }
        }
        i += 1;
    }
    if num.is_empty() {
        return Some(format!("{pre}{post}"));
    }
    let pct = sec.contains('%');
    let v = if pct { n.abs() * 100.0 } else { n.abs() };
    // trailing commas scale by 1000
    let scale = num.len() - num.trim_end_matches(',').len();
    let num = num.trim_end_matches(',');
    let v = v / 1000f64.powi(scale as i32);
    let (int_part, frac_part) = num.split_once('.').unwrap_or((num, ""));
    let decimals = frac_part.chars().filter(|c| *c == '0').count();
    let optional = frac_part.chars().filter(|c| *c == '#').count();
    let mut s = format!("{:.*}", decimals + optional, v);
    if optional > 0 && s.contains('.') {
        let keep = s.find('.').unwrap() + 1 + decimals;
        while s.len() > keep && s.ends_with('0') {
            s.pop();
        }
        if s.ends_with('.') {
            s.pop();
        }
    }
    let (i_s, f_s) = match s.split_once('.') {
        Some((a, b)) => (a.to_string(), Some(b.to_string())),
        None => (s.clone(), None),
    };
    let min_int = int_part.chars().filter(|c| *c == '0').count();
    let mut i_s = if i_s == "0" && min_int == 0 {
        String::new()
    } else {
        i_s
    };
    while i_s.len() < min_int {
        i_s.insert(0, '0');
    }
    if int_part.contains(',') {
        let b = i_s.as_bytes();
        let mut g = String::new();
        for (k, ch) in b.iter().enumerate() {
            if k > 0 && (b.len() - k) % 3 == 0 {
                g.push(',');
            }
            g.push(*ch as char);
        }
        i_s = g;
    }
    let mut body = i_s;
    if let Some(f) = f_s {
        body.push('.');
        body.push_str(&f);
    }
    // Excel keeps the minus when rounding leaves only zeros (-0.4 as `0` shows -0)
    let sign = if n < 0.0 && !neg_section { "-" } else { "" };
    Some(format!("{sign}{pre}{body}{post}"))
}

/// Most cells one sheet's table holds (rows x columns), so a sheet with a cell at the far
/// corner (XFD1048576) cannot take all the memory.
pub const MAX_TABLE_CELLS: u64 = 5_000_000;

/// Excel's last row and column (XFD1048576).
const MAX_ROW: u32 = 1_048_576;
const MAX_COL: u32 = 16_384;

/// One sheet's cells.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Sheet {
    pub name: String,
    pub hidden: bool,
    /// (row, column) from 1
    pub cells: BTreeMap<(u32, u32), Cell>,
}

impl Sheet {
    pub fn get(&self, r: &str) -> Option<&Cell> {
        self.cells.get(&parse_ref(r)?)
    }
    /// A cell's value as text (empty when the cell is empty or not there).
    pub fn text(&self, r: &str) -> Result<String> {
        let at = parse_ref(r).with_context(|| format!("{r:?} is not a cell like B2"))?;
        Ok(self.cells.get(&at).map(Cell::text).unwrap_or_default())
    }
    /// The used area: (last row, last column).
    pub fn size(&self) -> (u32, u32) {
        let rows = self.cells.keys().map(|k| k.0).max().unwrap_or(0);
        let cols = self.cells.keys().map(|k| k.1).max().unwrap_or(0);
        (rows, cols)
    }
    /// Cells whose text contains `needle` (any case), as refs.
    pub fn find(&self, needle: &str) -> Vec<String> {
        let n = needle.to_lowercase();
        self.cells
            .iter()
            .filter(|(_, c)| c.text().to_lowercase().contains(&n))
            .map(|((r, c), _)| cell_ref(*r, *c))
            .collect()
    }
    /// The value beside a label: the first cell to the right of the cell whose text is
    /// `label` (any case, a trailing `:` ignored), else the one below it.
    pub fn value_of(&self, label: &str) -> Option<String> {
        let want = super::key(label.trim_end_matches(':'));
        let at = self.cells.iter().find(|(_, c)| {
            matches!(&c.value, Value::Text(t) if super::key(t.trim_end_matches(':')) == want)
        })?;
        let (r, c) = *at.0;
        let right = (c + 1..c + 4)
            .filter_map(|cc| self.cells.get(&(r, cc)))
            .find(|v| !v.value.is_empty());
        right
            .or_else(|| self.cells.get(&(r + 1, c)).filter(|v| !v.value.is_empty()))
            .map(Cell::text)
    }
    /// Every short text cell as a label with the value beside it ([`Sheet::value_of`] for all
    /// of them at once, in linear time): the first label of each name is kept.
    pub fn labels(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        let mut seen = super::Labels::of(&out);
        for (&(r, c), cell) in &self.cells {
            let Value::Text(t) = &cell.value else {
                continue;
            };
            let label = t.trim().trim_end_matches(':');
            if label.is_empty() || label.chars().count() > 40 {
                continue;
            }
            let right = (c + 1..c + 4)
                .filter_map(|cc| self.cells.get(&(r, cc)))
                .find(|v| !v.value.is_empty());
            let v = right.or_else(|| self.cells.get(&(r + 1, c)).filter(|v| !v.value.is_empty()));
            if let Some(v) = v {
                seen.add(&mut out, label, &v.text());
            } else {
                // still taken: a later cell with the same label does not stand for it
                seen.0.insert(super::key(label));
            }
        }
        out
    }

    /// The sheet as a table: the header is the first row with something in it; the columns
    /// run from its first to its last filled cell; rows that are wholly empty at the end are
    /// left out.
    pub fn table(&self) -> Table {
        let Some(&(hr, _)) = self
            .cells
            .iter()
            .find(|(_, c)| !c.value.is_empty())
            .map(|x| x.0)
        else {
            return Table {
                name: self.name.clone(),
                ..Default::default()
            };
        };
        let in_row: Vec<u32> = self
            .cells
            .range((hr, 0)..(hr + 1, 0))
            .filter(|(_, c)| !c.value.is_empty())
            .map(|(k, _)| k.1)
            .collect();
        let (c0, c1) = (in_row[0], *in_row.last().unwrap_or(&in_row[0]));
        let row = |r: u32| -> Vec<String> {
            (c0..=c1)
                .map(|c| self.cells.get(&(r, c)).map(Cell::text).unwrap_or_default())
                .collect()
        };
        let headers = row(hr);
        // the last row with a value in it (Excel keeps formatted empty cells far below the
        // data, sometimes down to row 1,048,576); and no more than MAX_TABLE_CELLS in all
        let last = self
            .cells
            .iter()
            .rev()
            .find(|(_, c)| !c.value.is_empty())
            .map_or(hr, |x| x.0.0);
        let width = (c1 - c0 + 1) as u64;
        let last =
            last.min(hr.saturating_add((MAX_TABLE_CELLS / width).min(u32::MAX as u64) as u32));
        let mut rows: Vec<Vec<String>> = (hr + 1..=last).map(row).collect();
        while rows
            .last()
            .is_some_and(|r| r.iter().all(|v| v.trim().is_empty()))
        {
            rows.pop();
        }
        Table {
            name: self.name.clone(),
            headers,
            rows,
        }
    }
}

#[derive(Debug, Clone)]
struct SheetInfo {
    name: String,
    part: String,
    hidden: bool,
}

/// An open workbook. Read with [`Workbook::read`], change with [`Workbook::set_cell`] and
/// [`Workbook::fill`], save with [`Workbook::to_bytes`].
#[derive(Debug, Clone)]
pub struct Workbook {
    pkg: Package,
    sheets: Vec<SheetInfo>,
    shared: Vec<String>,
    /// per cell style (index into cellXfs): whether it is a date format
    date_style: Vec<bool>,
    /// per cell style: its number format code (None for General)
    formats: Vec<Option<String>>,
    date1904: bool,
    /// parsed parts that were changed, written back by to_bytes
    changed: HashMap<String, Doc>,
}

/// Excel's built-in number formats, as shown with US settings.
fn builtin_format(id: u32) -> Option<String> {
    Some(
        match id {
            1 => "0",
            2 => "0.00",
            3 => "#,##0",
            4 => "#,##0.00",
            5 => "\"$\"#,##0_);(\"$\"#,##0)",
            6 => "\"$\"#,##0_);[Red](\"$\"#,##0)",
            7 => "\"$\"#,##0.00_);(\"$\"#,##0.00)",
            8 => "\"$\"#,##0.00_);[Red](\"$\"#,##0.00)",
            9 => "0%",
            10 => "0.00%",
            11 => "0.00E+00",
            12 => "# ?/?",
            13 => "# ??/??",
            14 => "m/d/yyyy",
            15 => "d-mmm-yy",
            16 => "d-mmm",
            17 => "mmm-yy",
            18 => "h:mm AM/PM",
            19 => "h:mm:ss AM/PM",
            20 => "h:mm",
            21 => "h:mm:ss",
            22 => "m/d/yyyy h:mm",
            37 => "#,##0 ;(#,##0)",
            38 => "#,##0 ;[Red](#,##0)",
            39 => "#,##0.00;(#,##0.00)",
            40 => "#,##0.00;[Red](#,##0.00)",
            45 => "mm:ss",
            46 => "[h]:mm:ss",
            47 => "mm:ss",
            48 => "##0.0E+0",
            49 => "@",
            _ => return None,
        }
        .to_string(),
    )
}

fn builtin_date_format(id: u32) -> bool {
    matches!(id, 14..=22 | 27..=36 | 45..=47 | 50..=58)
}

/// Whether a number format's code shows a date or time.
pub fn is_date_format(code: &str) -> bool {
    let mut plain = String::new();
    let mut chars = code.chars().peekable();
    let mut in_quote = false;
    let mut in_bracket = false;
    while let Some(c) = chars.next() {
        match c {
            '"' => in_quote = !in_quote,
            _ if in_quote => {}
            '\\' | '_' | '*' => {
                chars.next();
            }
            '[' => in_bracket = true,
            ']' => in_bracket = false,
            _ if in_bracket => {
                // [h], [mm], [ss] are elapsed times; [Red], [$-409] are not dates
                if matches!(c, 'h' | 'H' | 'm' | 'M' | 's' | 'S') && plain.is_empty() {
                    plain.push('h');
                }
            }
            c => plain.push(c),
        }
    }
    let p = plain.to_ascii_lowercase();
    if p.contains("general") {
        return false;
    }
    p.chars().any(|c| matches!(c, 'd' | 'm' | 'y' | 'h' | 's'))
        // "0.00E+00" has an e and no date letters; a lone "s" after a number is rare
        && !p.chars().all(|c| matches!(c, '0' | '#' | '.' | ',' | '%' | 'e' | '+' | '-' | ' ' | '?'))
}

fn si_text(si: &Element) -> String {
    // plain <t>, or rich text runs <r><t>; phonetic hints (<rPh>) are not part of the value
    let mut s = String::new();
    for c in si.elements() {
        if c.is("t") {
            s.push_str(&c.own_text());
        } else if c.is("r") {
            for t in c.elements().filter(|e| e.is("t")) {
                s.push_str(&t.own_text());
            }
        }
    }
    s
}

impl Workbook {
    pub fn open(path: &Path) -> Result<Workbook> {
        let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        Workbook::read(&bytes).with_context(|| format!("reading {}", path.display()))
    }

    pub fn read(bytes: &[u8]) -> Result<Workbook> {
        let pkg = Package::read(bytes)?;
        let wb_part = pkg
            .rels("")
            .into_iter()
            .find(|(_, t, _)| t.ends_with("/officeDocument"))
            .map(|(_, _, p)| p)
            .unwrap_or_else(|| "xl/workbook.xml".into());
        let wb = xml::parse(
            pkg.get(&wb_part)
                .context("not an Excel workbook (no workbook part)")?,
        )?;
        if !wb.root.is("workbook") {
            bail!("not an Excel workbook (this looks like a Word or PowerPoint file)");
        }
        let date1904 = wb
            .root
            .child("workbookPr")
            .and_then(|p| p.attr("date1904"))
            .is_some_and(|v| v == "1" || v == "true");
        let rels = pkg.rels(&wb_part);
        let mut sheets = Vec::new();
        if let Some(list) = wb.root.child("sheets") {
            for s in list.elements().filter(|e| e.is("sheet")) {
                let name = s.attr("name").unwrap_or_default().to_string();
                let Some(id) = s.attr("r:id").or_else(|| s.attr("id")) else {
                    continue;
                };
                let Some((_, _, part)) = rels.iter().find(|(i, _, _)| i == id) else {
                    continue;
                };
                // chart sheets have no cells
                if !pkg.has(part) || part.contains("chartsheets/") {
                    continue;
                }
                let hidden = s.attr("state").is_some_and(|v| v != "visible");
                sheets.push(SheetInfo {
                    name,
                    part: part.clone(),
                    hidden,
                });
            }
        }
        let mut shared = Vec::new();
        if let Some((_, _, p)) = rels.iter().find(|(_, t, _)| t.ends_with("/sharedStrings"))
            && let Some(b) = pkg.get(p)
        {
            let d = xml::parse(b)?;
            shared = d
                .root
                .elements()
                .filter(|e| e.is("si"))
                .map(si_text)
                .collect();
        }
        let mut date_style = Vec::new();
        let mut formats = Vec::new();
        if let Some((_, _, p)) = rels.iter().find(|(_, t, _)| t.ends_with("/styles"))
            && let Some(b) = pkg.get(p)
        {
            let d = xml::parse(b)?;
            let custom: HashMap<u32, String> = d
                .root
                .child("numFmts")
                .map(|n| {
                    n.elements()
                        .filter_map(|f| {
                            Some((
                                f.attr("numFmtId")?.parse().ok()?,
                                f.attr("formatCode")?.to_string(),
                            ))
                        })
                        .collect()
                })
                .unwrap_or_default();
            if let Some(xfs) = d.root.child("cellXfs") {
                for xf in xfs.elements().filter(|e| e.is("xf")) {
                    let id: u32 = xf
                        .attr("numFmtId")
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(0);
                    let code = custom.get(&id).cloned().or_else(|| builtin_format(id));
                    date_style.push(match custom.get(&id) {
                        Some(code) => is_date_format(code),
                        None => builtin_date_format(id),
                    });
                    formats.push(code);
                }
            }
        }
        Ok(Workbook {
            pkg,
            sheets,
            shared,
            date_style,
            formats,
            date1904,
            changed: HashMap::new(),
        })
    }

    /// Sheet names in the workbook's order (hidden ones too).
    pub fn sheet_names(&self) -> Vec<String> {
        self.sheets.iter().map(|s| s.name.clone()).collect()
    }

    fn find_sheet(&self, which: &str) -> Result<&SheetInfo> {
        let w = which.trim().trim_matches('"');
        if w.is_empty() {
            return self
                .sheets
                .iter()
                .find(|s| !s.hidden)
                .or(self.sheets.first())
                .context("the workbook has no sheets");
        }
        if let Some(s) = self.sheets.iter().find(|s| s.name == w) {
            return Ok(s);
        }
        if let Some(s) = self.sheets.iter().find(|s| s.name.eq_ignore_ascii_case(w)) {
            return Ok(s);
        }
        if let Ok(n) = w.parse::<usize>()
            && n >= 1
            && n <= self.sheets.len()
        {
            return Ok(&self.sheets[n - 1]);
        }
        bail!(
            "no sheet called {w:?} (sheets: {})",
            self.sheet_names().join(", ")
        )
    }

    fn part_doc(&self, part: &str) -> Result<Doc> {
        if let Some(d) = self.changed.get(part) {
            return Ok(d.clone());
        }
        xml::parse(
            self.pkg
                .get(part)
                .with_context(|| format!("{part} is missing"))?,
        )
    }

    /// A sheet by name (any case), by number from 1, or `""` for the first visible one.
    pub fn sheet(&self, which: &str) -> Result<Sheet> {
        let info = self.find_sheet(which)?.clone();
        let mut sheet = Sheet {
            name: info.name.clone(),
            hidden: info.hidden,
            cells: BTreeMap::new(),
        };
        match self.changed.get(&info.part) {
            Some(d) => self.stream_cells(&d.to_bytes(), &mut sheet)?,
            None => self.stream_cells(
                self.pkg
                    .get(&info.part)
                    .with_context(|| format!("{} is missing", info.part))?,
                &mut sheet,
            )?,
        }
        Ok(sheet)
    }

    /// A cell from its type (`t`), style (`s`), value (`<v>`), formula (`<f>`) and inline text.
    fn make_cell(
        &self,
        ty: &str,
        s: Option<&str>,
        v: Option<String>,
        f: Option<String>,
        inline: Option<String>,
    ) -> Cell {
        let formula = f.filter(|f| !f.is_empty());
        let style: usize = s.and_then(|s| s.parse().ok()).unwrap_or(0);
        let value = match (ty, v) {
            ("inlineStr", _) => Value::Text(inline.unwrap_or_default()),
            ("s", Some(v)) => v
                .trim()
                .parse::<usize>()
                .ok()
                .and_then(|i| self.shared.get(i))
                .map(|s| Value::Text(s.clone()))
                .unwrap_or(Value::Empty),
            ("str", Some(v)) => Value::Text(v),
            ("b", Some(v)) => Value::Bool(v.trim() == "1"),
            ("e", Some(v)) => Value::Error(v),
            ("d", Some(v)) => parse_date(&v.replace('T', " "))
                .map(Value::Date)
                .unwrap_or(Value::Text(v)),
            (_, Some(v)) if !v.trim().is_empty() => match v.trim().parse::<f64>() {
                Ok(n) => {
                    if self.date_style.get(style).copied().unwrap_or(false) {
                        Value::Date(if self.date1904 { n + 1462.0 } else { n })
                    } else {
                        Value::Number(n)
                    }
                }
                Err(_) => Value::Text(v),
            },
            _ => Value::Empty,
        };
        let format = self.formats.get(style).cloned().flatten();
        Cell {
            value,
            formula,
            format,
        }
    }

    /// A sheet's cells read straight from its XML, without building the whole tree first: a
    /// 50,000-row sheet then takes a fraction of the memory.
    fn stream_cells(&self, bytes: &[u8], sheet: &mut Sheet) -> Result<()> {
        use quick_xml::Reader;
        use quick_xml::events::Event;
        let text = super::decode_text(bytes);
        let mut r = Reader::from_str(text.trim_start_matches('\u{feff}'));
        r.config_mut().trim_text(false);
        // what is being read inside the current cell
        #[derive(PartialEq)]
        enum In {
            None,
            V,
            F,
            T,
        }
        let attr = |e: &quick_xml::events::BytesStart<'_>, name: &str| -> Option<String> {
            e.attributes().with_checks(false).flatten().find_map(|a| {
                (xml::local(AsRef::<str>::as_ref(&a.key)) == name).then(|| xml::unescape(&a.value))
            })
        };
        let (mut rnum, mut next_col, mut row_count) = (0u32, 1u32, 0u32);
        let mut in_data = false;
        let mut cell: Option<(u32, u32, String, Option<String>)> = None;
        let (mut v, mut f, mut inline): (Option<String>, Option<String>, Option<String>) =
            (None, None, None);
        let mut reading = In::None;
        let mut in_is = false;
        // shared text is copied into every cell that uses it, so a small file can ask for a lot
        let mut held = 0u64;
        let mut skip = 0u32; // inside <rPh> (phonetic hints, not part of the value)
        let push =
            |buf: &mut Option<String>, t: &str| buf.get_or_insert_with(String::new).push_str(t);
        loop {
            let ev = r.read_event().context("reading the sheet")?;
            let empty = matches!(ev, Event::Empty(_));
            match ev {
                Event::Start(e) | Event::Empty(e) => {
                    let n = AsRef::<str>::as_ref(&e.name()).to_string();
                    match xml::local(&n) {
                        "sheetData" => in_data = !empty,
                        "row" if in_data => {
                            row_count += 1;
                            rnum = attr(&e, "r")
                                .and_then(|v| v.parse().ok())
                                .unwrap_or(row_count);
                            next_col = 1;
                        }
                        "c" if in_data => {
                            let (rr, cc) = attr(&e, "r")
                                .and_then(|x| parse_ref(&x))
                                .unwrap_or((rnum.max(1), next_col));
                            if rr > MAX_ROW || cc > MAX_COL {
                                bail!("a cell at row {rr}, column {cc} is outside any Excel sheet");
                            }
                            next_col = cc + 1;
                            (v, f, inline) = (None, None, None);
                            let ty = attr(&e, "t").unwrap_or_else(|| "n".into());
                            let st = attr(&e, "s");
                            if empty {
                                let c = self.make_cell(&ty, st.as_deref(), None, None, None);
                                if c.value != Value::Empty {
                                    sheet.cells.insert((rr, cc), c);
                                }
                            } else {
                                cell = Some((rr, cc, ty, st));
                            }
                        }
                        "v" if cell.is_some() && !empty => reading = In::V,
                        "f" if cell.is_some() && !empty => reading = In::F,
                        "is" if cell.is_some() && !empty => in_is = true,
                        "rPh" if in_is && !empty => skip += 1,
                        "t" if in_is && skip == 0 && !empty => reading = In::T,
                        "t" if in_is && empty => push(&mut inline, ""),
                        _ => {}
                    }
                }
                Event::End(e) => {
                    let n = AsRef::<str>::as_ref(&e.name()).to_string();
                    match xml::local(&n) {
                        "sheetData" => in_data = false,
                        "v" | "f" | "t" => reading = In::None,
                        "rPh" => skip = skip.saturating_sub(1),
                        "is" => in_is = false,
                        "c" => {
                            if let Some((rr, cc, ty, st)) = cell.take() {
                                let c = self.make_cell(
                                    &ty,
                                    st.as_deref(),
                                    v.take(),
                                    f.take(),
                                    inline.take().or(Some(String::new())),
                                );
                                if let Value::Text(t) = &c.value {
                                    held += t.len() as u64;
                                    if held > super::pkg::MAX_UNPACKED {
                                        bail!("the sheet holds too much text");
                                    }
                                }
                                if c.value != Value::Empty || c.formula.is_some() {
                                    sheet.cells.insert((rr, cc), c);
                                }
                            }
                        }
                        _ => {}
                    }
                }
                Event::Text(t) => {
                    let s = xml::unescape(&t.into_inner());
                    match reading {
                        In::V => push(&mut v, &s),
                        In::F => push(&mut f, &s),
                        In::T => push(&mut inline, &s),
                        In::None => {}
                    }
                }
                Event::CData(t) => {
                    let s = t.into_inner().into_owned();
                    match reading {
                        In::V => push(&mut v, &s),
                        In::F => push(&mut f, &s),
                        In::T => push(&mut inline, &s),
                        In::None => {}
                    }
                }
                Event::GeneralRef(g) => {
                    let raw: &str = &g;
                    let c = xml::entity(raw).or_else(|| g.resolve_char_ref().ok().flatten());
                    let s = c
                        .map(|c| c.to_string())
                        .unwrap_or_else(|| format!("&{raw};"));
                    match reading {
                        In::V => push(&mut v, &s),
                        In::F => push(&mut f, &s),
                        In::T => push(&mut inline, &s),
                        In::None => {}
                    }
                }
                Event::DocType(d) if d.contains('[') => {
                    bail!("the sheet declares its own entities (a DOCTYPE with [...])")
                }
                Event::Eof => break,
                _ => {}
            }
        }
        Ok(())
    }

    /// Every sheet's table, in order.
    pub fn tables(&self) -> Result<Vec<Table>> {
        let mut out = Vec::new();
        let (mut cells, mut bytes) = (0u64, 0u64);
        for s in &self.sheets {
            let t = self.sheet(&s.name)?.table();
            for r in &t.rows {
                cells += r.len() as u64;
                bytes += r.iter().map(|v| v.len() as u64).sum::<u64>();
            }
            if cells > 4 * MAX_TABLE_CELLS || bytes > super::pkg::MAX_UNPACKED {
                bail!("the workbook's sheets hold too much to read at once; read one by name");
            }
            out.push(t);
        }
        Ok(out)
    }

    // ---------- changes ----------

    fn sheet_doc_mut(&mut self, which: &str) -> Result<(&mut Doc, bool)> {
        let info = self.find_sheet(which)?.clone();
        if !self.changed.contains_key(&info.part) {
            let d = self.part_doc(&info.part)?;
            self.changed.insert(info.part.clone(), d);
        }
        let d = self.changed.get_mut(&info.part).expect("inserted above");
        Ok((d, self.date1904))
    }

    /// Put a value in a cell. Text that is a plain number (`12`, `-3.5`, not `007`) is stored
    /// as a number; a date (`2026-12-22`, `12/22/2026`) in a cell formatted as a date is stored
    /// as that date; anything else as text. A formula in the cell is replaced by the value. The
    /// cell keeps its formatting.
    pub fn set_cell(&mut self, sheet: &str, at: &str, text: &str) -> Result<()> {
        let (row, col) = parse_ref(at).with_context(|| format!("{at:?} is not a cell like B2"))?;
        let date_style = self.date_style.clone();
        let (doc, date1904) = self.sheet_doc_mut(sheet)?;
        let root = &mut doc.root;
        let p = root.prefix().to_string();
        if root.child("sheetData").is_none() {
            root.children
                .push(Node::Element(Element::new(&format!("{p}sheetData"))));
        }
        let data = root.child_mut("sheetData").expect("added above");
        // the row, in order
        let pos = data.children.iter().position(|n| match n {
            Node::Element(e) if e.is("row") => {
                e.attr("r").and_then(|v| v.parse::<u32>().ok()).unwrap_or(0) >= row
            }
            _ => false,
        });
        let exists = pos.is_some_and(|i| match &data.children[i] {
            Node::Element(e) => e.attr("r").and_then(|v| v.parse::<u32>().ok()) == Some(row),
            _ => false,
        });
        let ri = if exists {
            pos.expect("found")
        } else {
            let mut r = Element::new(&format!("{p}row"));
            r.set_attr("r", &row.to_string());
            let i = pos.unwrap_or(data.children.len());
            data.children.insert(i, Node::Element(r));
            i
        };
        let Node::Element(r) = &mut data.children[ri] else {
            unreachable!()
        };
        // a row's `spans` would no longer be right
        r.remove_attr("spans");
        let want = cell_ref(row, col);
        let ci = r.children.iter().position(|n| match n {
            Node::Element(e) if e.is("c") => {
                e.attr("r").and_then(parse_ref).map(|x| x.1).unwrap_or(0) >= col
            }
            _ => false,
        });
        let has = ci.is_some_and(|i| match &r.children[i] {
            Node::Element(e) => e.attr("r").and_then(parse_ref) == Some((row, col)),
            _ => false,
        });
        let ci = if has {
            ci.expect("found")
        } else {
            let mut c = Element::new(&format!("{p}c"));
            c.set_attr("r", &want);
            let i = ci.unwrap_or(r.children.len());
            r.children.insert(i, Node::Element(c));
            i
        };
        let Node::Element(c) = &mut r.children[ci] else {
            unreachable!()
        };
        let style: usize = c.attr("s").and_then(|s| s.parse().ok()).unwrap_or(0);
        let is_date = date_style.get(style).copied().unwrap_or(false);
        c.children.clear();
        c.remove_attr("t");
        c.remove_attr("cm");
        c.remove_attr("vm");
        let mut v = Element::new(&format!("{p}v"));
        let t = text.trim();
        if let Some(d) = parse_date(t).filter(|_| is_date) {
            v.set_text(&number_text(if date1904 { d - 1462.0 } else { d }));
            c.children.push(Node::Element(v));
        } else if looks_numeric(t) {
            v.set_text(t);
            c.children.push(Node::Element(v));
        } else {
            c.set_attr("t", "inlineStr");
            let mut is = Element::new(&format!("{p}is"));
            let mut te = Element::new(&format!("{p}t"));
            if text != text.trim() || text.contains('\n') {
                te.set_attr("xml:space", "preserve");
            }
            te.set_text(text);
            is.children.push(Node::Element(te));
            c.children.push(Node::Element(is));
        }
        grow_dimension(root, row, col);
        Ok(())
    }

    /// Fill `{{name}}` placeholders in every text cell (shared and inline strings) from
    /// `values`. A cell that is only a placeholder and gets a number keeps it as text: use
    /// [`Workbook::set_cell`] for numbers.
    pub fn fill(&mut self, values: &Values) -> Result<FillReport> {
        let mut report = FillReport::default();
        // shared strings
        let rels = self.pkg.rels(&self.workbook_part());
        if let Some((_, _, p)) = rels.iter().find(|(_, t, _)| t.ends_with("/sharedStrings")) {
            let mut d = self.part_doc(p)?;
            let mut touched = false;
            for si in d.root.elements_mut().filter(|e| e.is("si")) {
                if fill_rich(si, values, &mut report) {
                    touched = true;
                }
            }
            if touched {
                self.shared = d
                    .root
                    .elements()
                    .filter(|e| e.is("si"))
                    .map(si_text)
                    .collect();
                self.changed.insert(p.clone(), d);
            }
        }
        // inline strings and formula text results
        for s in self.sheets.clone() {
            let mut d = self.part_doc(&s.part)?;
            let mut touched = false;
            let mut stack: Vec<&mut Element> = vec![&mut d.root];
            while let Some(e) = stack.pop() {
                if e.is("is") {
                    if fill_rich(e, values, &mut report) {
                        touched = true;
                    }
                    continue;
                }
                for c in e.elements_mut() {
                    stack.push(c);
                }
            }
            if touched {
                self.changed.insert(s.part.clone(), d);
            }
        }
        Ok(report)
    }

    fn workbook_part(&self) -> String {
        self.pkg
            .rels("")
            .into_iter()
            .find(|(_, t, _)| t.ends_with("/officeDocument"))
            .map(|(_, _, p)| p)
            .unwrap_or_else(|| "xl/workbook.xml".into())
    }

    /// Placeholders `{{...}}` still in the workbook.
    pub fn placeholders(&self) -> Result<Vec<String>> {
        let mut out = Vec::new();
        for t in self.tables()? {
            for v in t.headers.iter().chain(t.rows.iter().flatten()) {
                for (_, _, k) in super::placeholders(v) {
                    if !out.contains(&k) {
                        out.push(k);
                    }
                }
            }
        }
        Ok(out)
    }

    /// The workbook as a file, with every change. When cells changed, Excel recalculates the
    /// formulas when it opens the file.
    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        let mut pkg = self.pkg.clone();
        if !self.changed.is_empty() {
            let wbp = self.workbook_part();
            let mut wb = xml::parse(pkg.get(&wbp).context("no workbook part")?)?;
            let p = wb.root.prefix().to_string();
            if wb.root.child("calcPr").is_none() {
                // calcPr goes after sheets/definedNames; at the end is accepted by Excel when
                // nothing else follows, so put it before extLst if there is one
                let el = Node::Element(Element::new(&format!("{p}calcPr")));
                let at = wb
                    .root
                    .children
                    .iter()
                    .position(|n| matches!(n, Node::Element(e) if e.is("oleSize") || e.is("customWorkbookViews") || e.is("pivotCaches") || e.is("smartTagPr") || e.is("smartTagTypes") || e.is("webPublishing") || e.is("fileRecoveryPr") || e.is("webPublishObjects") || e.is("extLst")))
                    .unwrap_or(wb.root.children.len());
                wb.root.children.insert(at, el);
            }
            if let Some(c) = wb.root.child_mut("calcPr") {
                c.set_attr("fullCalcOnLoad", "1");
            }
            pkg.set(&wbp, wb.to_bytes());
            for (part, d) in &self.changed {
                pkg.set(part, d.to_bytes());
            }
        }
        pkg.to_bytes()
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        super::write_file(path, &self.to_bytes()?)
    }
}

fn looks_numeric(t: &str) -> bool {
    if t.is_empty() || t.len() > 20 {
        return false;
    }
    let digits = t.trim_start_matches('-');
    if digits.len() > 1 && digits.starts_with('0') && !digits.starts_with("0.") {
        return false; // 007, an ID: keep as text
    }
    t.parse::<f64>().is_ok_and(f64::is_finite)
        && t.chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '-' | '.'))
}

fn grow_dimension(root: &mut Element, row: u32, col: u32) {
    let Some(d) = root.child_mut("dimension") else {
        return;
    };
    let r = d.attr("ref").unwrap_or("A1").to_string();
    let (a, b) = r.split_once(':').unwrap_or((&r, &r));
    let (Some((r0, c0)), Some((r1, c1))) = (parse_ref(a), parse_ref(b)) else {
        return;
    };
    let new = format!(
        "{}:{}",
        cell_ref(r0.min(row), c0.min(col)),
        cell_ref(r1.max(row), c1.max(col))
    );
    d.set_attr("ref", &new);
}

/// Fill placeholders in a string item (`<si>` or `<is>`): plain `<t>` or rich runs. Rich text
/// whose placeholders span runs becomes plain text in the first run's format.
fn fill_rich(si: &mut Element, values: &Values, report: &mut FillReport) -> bool {
    let text = si_text(si);
    if super::placeholders(&text).is_empty() {
        return false;
    }
    let filled = fill_text(&text, values, report);
    let p = si.prefix().to_string();
    let first_run_props = si
        .elements()
        .find(|e| e.is("r"))
        .and_then(|r| r.child("rPr"))
        .cloned();
    si.children
        .retain(|n| matches!(n, Node::Element(e) if e.is("rPh") || e.is("phoneticPr")));
    let mut t = Element::new(&format!("{p}t"));
    if filled != filled.trim() || filled.contains('\n') {
        t.set_attr("xml:space", "preserve");
    }
    t.set_text(&filled);
    match first_run_props {
        Some(rpr) => {
            let mut r = Element::new(&format!("{p}r"));
            r.children.push(Node::Element(rpr));
            r.children.push(Node::Element(t));
            si.children.insert(0, Node::Element(r));
        }
        None => si.children.insert(0, Node::Element(t)),
    }
    true
}

/// A new workbook with one sheet holding a table (header row in bold is not attempted: plain
/// cells). Numbers that look like numbers are stored as numbers.
pub fn write_table(sheet_name: &str, headers: &[String], rows: &[Vec<String>]) -> Result<Vec<u8>> {
    let name: String = sheet_name
        .chars()
        .filter(|c| !matches!(c, '\\' | '/' | '?' | '*' | '[' | ']' | ':'))
        .take(31)
        .collect();
    let name = if name.trim().is_empty() {
        "Sheet1".to_string()
    } else {
        name
    };
    let mut data = String::new();
    for (ri, r) in std::iter::once(headers)
        .chain(rows.iter().map(|r| r.as_slice()))
        .enumerate()
    {
        let rn = ri as u32 + 1;
        data.push_str(&format!("<row r=\"{rn}\">"));
        for (ci, v) in r.iter().enumerate() {
            let at = cell_ref(rn, ci as u32 + 1);
            if ri > 0 && looks_numeric(v.trim()) {
                data.push_str(&format!("<c r=\"{at}\"><v>{}</v></c>", v.trim()));
            } else if !v.is_empty() {
                let space = if v != v.trim() || v.contains('\n') {
                    " xml:space=\"preserve\""
                } else {
                    ""
                };
                data.push_str(&format!(
                    "<c r=\"{at}\" t=\"inlineStr\"><is><t{space}>{}</t></is></c>",
                    xml::escape(v)
                ));
            }
        }
        data.push_str("</row>");
    }
    const NS: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
    const R: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
    const PR: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
    const DECL: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\r\n";
    let mut pkg = Package::new_empty();
    pkg.set("[Content_Types].xml", format!("{DECL}<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"><Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/><Default Extension=\"xml\" ContentType=\"application/xml\"/><Override PartName=\"/xl/workbook.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml\"/><Override PartName=\"/xl/worksheets/sheet1.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml\"/></Types>").into_bytes());
    pkg.set("_rels/.rels", format!("{DECL}<Relationships xmlns=\"{PR}\"><Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"xl/workbook.xml\"/></Relationships>").into_bytes());
    pkg.set("xl/workbook.xml", format!("{DECL}<workbook xmlns=\"{NS}\" xmlns:r=\"{R}\"><sheets><sheet name=\"{}\" sheetId=\"1\" r:id=\"rId1\"/></sheets></workbook>", xml::escape(&name)).into_bytes());
    pkg.set("xl/_rels/workbook.xml.rels", format!("{DECL}<Relationships xmlns=\"{PR}\"><Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/sheet1.xml\"/></Relationships>").into_bytes());
    pkg.set(
        "xl/worksheets/sheet1.xml",
        format!("{DECL}<worksheet xmlns=\"{NS}\"><sheetData>{data}</sheetData></worksheet>")
            .into_bytes(),
    );
    pkg.to_bytes()
}

impl Workbook {
    /// The first visible sheet's value beside a label, or a cell like `B2`.
    pub fn value(&self, which: &str) -> Result<Option<String>> {
        let s = self.sheet("")?;
        if parse_ref(which).is_some() {
            return Ok(Some(s.text(which)?));
        }
        Ok(s.value_of(which))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refs_dates_numbers() {
        assert_eq!(parse_ref("B12"), Some((12, 2)));
        assert_eq!(parse_ref("$AB$3"), Some((3, 28)));
        assert_eq!(parse_ref("12"), None);
        assert_eq!(parse_ref("XFE1"), None);
        assert_eq!(col_name(28), "AB");
        assert_eq!(col_name(16384), "XFD");
        assert_eq!(date_text(46013.0), "2025-12-22");
        assert_eq!(date_text(46378.5), "2026-12-22 12:00");
        assert_eq!(date_text(0.75), "18:00");
        assert_eq!(parse_date("2026-12-22"), Some(46378.0));
        assert_eq!(parse_date("12/22/2026"), Some(46378.0));
        assert_eq!(parse_date("2026-12-22 06:00"), Some(46378.25));
        assert_eq!(parse_date("22/13/2026"), None);
        assert_eq!(number_text(12.0), "12");
        assert_eq!(number_text(0.1 + 0.2), "0.3");
        assert_eq!(number_text(-3.25), "-3.25");
        assert!(looks_numeric("12.5") && looks_numeric("-3") && looks_numeric("0.5"));
        assert!(!looks_numeric("007") && !looks_numeric("1e5") && !looks_numeric("12 kg"));
        assert!(
            is_date_format("mm/dd/yyyy") && is_date_format("[h]:mm") && is_date_format("d-mmm")
        );
        assert!(
            !is_date_format("0.00") && !is_date_format("#,##0") && !is_date_format("\"days\" 0")
        );
        assert!(!is_date_format("General") && !is_date_format("[Red]0.00"));
        let d = 46378.75; // 2026-12-22 18:00, a Tuesday
        assert_eq!(format_date(d, "mm/dd/yyyy").unwrap(), "12/22/2026");
        assert_eq!(format_date(d, "m/d/yyyy h:mm").unwrap(), "12/22/2026 18:00");
        assert_eq!(format_date(d, "d-mmm-yy").unwrap(), "22-Dec-26");
        assert_eq!(
            format_date(d, "dddd, mmmm d, yyyy").unwrap(),
            "Tuesday, December 22, 2026"
        );
        assert_eq!(format_date(d, "h:mm AM/PM").unwrap(), "6:00 PM");
        assert_eq!(
            format_date(d, "yyyy-mm-dd\\ hh:mm:ss").unwrap(),
            "2026-12-22 18:00:00"
        );
        assert_eq!(
            format_date(d, "[$-409]mmm d, yyyy").unwrap(),
            "Dec 22, 2026"
        );
        assert_eq!(format_number(1250.5, "#,##0.00").unwrap(), "1,250.50");
        assert_eq!(
            format_number(-1250.5, "$#,##0.00;($#,##0.00)").unwrap(),
            "($1,250.50)"
        );
        assert_eq!(format_number(-3.0, "0").unwrap(), "-3");
        assert_eq!(format_number(0.456, "0.0%").unwrap(), "45.6%");
        assert_eq!(
            format_number(4.1, "0.00 \"mmol/L\"").unwrap(),
            "4.10 mmol/L"
        );
        assert_eq!(
            format_number(12.0, "[$\u{20ac}-407] #,##0").unwrap(),
            "\u{20ac} 12"
        );
        assert_eq!(format_number(0.5, "#.##").unwrap(), ".5");
        assert_eq!(format_number(1234567.0, "#,##0,\"K\"").unwrap(), "1,235K");
        // as Excel shows them (checked against openpyxl-made files read in LibreOffice)
        assert_eq!(format_number(0.5, "# ?/?").unwrap(), "1/2");
        assert_eq!(format_number(2.75, "# ?/?").unwrap(), "2 3/4");
        assert_eq!(format_number(0.3333, "# ??/??").unwrap(), "1/3");
        assert_eq!(format_number(3.1429, "# ??/??").unwrap(), "3 1/7");
        assert_eq!(format_number(2.1416, "# ?/?").unwrap(), "2 1/7");
        assert_eq!(format_number(1.5, "?/?").unwrap(), "3/2");
        assert_eq!(format_number(0.25, "# ?/4").unwrap(), "1/4");
        assert_eq!(format_number(0.000123, "0.00E+00").unwrap(), "1.23E-04");
        assert_eq!(format_number(123456.0, "0.00E+00").unwrap(), "1.23E+05");
        assert_eq!(format_number(-9.996, "0.00E+00").unwrap(), "-1.00E+01");
        assert_eq!(format_number(0.0, "0.00E+00").unwrap(), "0.00E+00");
        assert_eq!(format_number(123456.0, "##0.0E+0").unwrap(), "123.5E+3");
        assert_eq!(
            format_number(-1234.5, &builtin_format(8).unwrap()).unwrap(),
            "($1,234.50)"
        );
        assert_eq!(
            format_number(1234.5, &builtin_format(7).unwrap()).unwrap(),
            "$1,234.50 "
        );
        assert_eq!(format_number(-0.4, "0").unwrap(), "-0");
    }

    #[test]
    fn hostile_numbers_do_not_panic() {
        let bytes = write_table("S", &["Name".into()], &[vec!["x".into()]]).unwrap();
        let with_rows = |rows: &str| {
            let mut pkg = Package::read(&bytes).unwrap();
            let xml = format!(
                "<worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\"><sheetData>{rows}</sheetData></worksheet>"
            );
            pkg.set("xl/worksheets/sheet1.xml", xml.into_bytes());
            Workbook::read(&pkg.to_bytes().unwrap()).unwrap().tables()
        };
        let e = with_rows("<row r=\"4294967295\"><c><v>1</v></c></row>").unwrap_err();
        assert!(e.to_string().contains("outside"), "{e:#}");
        assert!(with_rows("<row r=\"1048576\"><c><v>1</v></c></row>").is_ok());
        assert_eq!(
            format_number(1.5, &format!("0.{}", "0".repeat(70_000))),
            None
        );
        for serial in [1e300, -1e300, f64::INFINITY, f64::NAN] {
            date_text(serial);
            format_date(serial, "mm/dd/yyyy");
        }
    }

    #[test]
    fn writes_reads_and_changes_a_workbook() {
        let h: Vec<String> = ["Name", "MRN", "Dose mg"].map(String::from).to_vec();
        let rows = vec![
            vec!["Example, Alice".into(), "007".into(), "12.5".into()],
            vec!["Sample, Bruno".into(), "008".into(), "{{dose}}".into()],
        ];
        let bytes = write_table("Patients", &h, &rows).unwrap();
        let mut wb = Workbook::read(&bytes).unwrap();
        assert_eq!(wb.sheet_names(), vec!["Patients"]);
        let s = wb.sheet("patients").unwrap();
        assert_eq!(s.text("B2").unwrap(), "007");
        assert_eq!(s.get("C2").unwrap().value, Value::Number(12.5));
        let t = s.table();
        assert_eq!(t.headers, h);
        assert_eq!(t.rows, rows);
        assert_eq!(s.value_of("name:"), Some("MRN".into()));
        assert_eq!(wb.placeholders().unwrap(), vec!["dose"]);

        wb.set_cell("", "C2", "15").unwrap();
        wb.set_cell("1", "E5", "  new note").unwrap();
        wb.set_cell("Patients", "A2", "Example, Alicia").unwrap();
        let mut v = Values::new();
        v.insert("dose".into(), "20".into());
        let rep = wb.fill(&v).unwrap();
        assert_eq!(rep.filled, vec!["dose"]);
        let again = Workbook::read(&wb.to_bytes().unwrap()).unwrap();
        let s = again.sheet("").unwrap();
        assert_eq!(s.get("C2").unwrap().value, Value::Number(15.0));
        assert_eq!(s.text("E5").unwrap(), "  new note");
        assert_eq!(s.text("A2").unwrap(), "Example, Alicia");
        assert_eq!(s.text("C3").unwrap(), "20");
        assert!(again.placeholders().unwrap().is_empty());
        assert!(
            wb.sheet("Nope")
                .unwrap_err()
                .to_string()
                .contains("sheets: Patients")
        );
        let wbx = String::from_utf8(again.pkg.get("xl/workbook.xml").unwrap().to_vec()).unwrap();
        assert!(wbx.contains("fullCalcOnLoad=\"1\""), "{wbx}");
        let sx =
            String::from_utf8(again.pkg.get("xl/worksheets/sheet1.xml").unwrap().to_vec()).unwrap();
        // rows and cells stay in order: row 5 after row 3, E5 created
        assert!(
            sx.find("r=\"3\"").unwrap() < sx.find("r=\"5\"").unwrap(),
            "{sx}"
        );
    }
}
