//! Format consistency checks for values shown on a page (or read from a PDF): dates in one
//! format, a fixed number of decimal places, no stray whitespace or leading characters, phone,
//! currency and percent shapes, and one shape across a whole column.
//!
//! Two different questions, kept apart on purpose:
//!
//! - **Format**: is `12.7` written the way the column should be (`12.70`, two decimals)? Use a
//!   [`FormatRule`] (`"decimal:2"`, `"date:MM/DD/YYYY"`...).
//! - **Value**: is `12.07` the number you expected (`12.7`)? That is a different number, not a
//!   formatting slip. Use [`compare_values`], which says which of the two it is.
//!
//! Rules can be written as short specs:
//!
//! | Spec | Accepts | Flags, for example |
//! |---|---|---|
//! | `date:MM/DD/YYYY` | `03/07/2025` | `03-07-2025` (dash), `3/7/2025` (no leading zero), `02/30/2025` (no such day) |
//! | `decimal:2` | `12.70`, `-3.00`, `1,234.50` | `12.7`, `12`, `0012.70` |
//! | `integer` | `42`, `0` | `042`, `4.0` |
//! | `currency:$:2` | `$1,234.50`, `-$3.00` | `$1234.5`, `1,234.50` |
//! | `percent:1` | `12.5%` | `12.50%`, `12.5` |
//! | `phone:(###) ###-####` | `(555) 010-0199` | `555-010-0199` |
//! | `mask:AA-####` | `AB-1234` (`#` digit, `A` letter, `*` letter or digit) | `AB1234` |
//! | `regex:^[A-Z]{3}$` | anything the regex matches | everything else |
//! | `text` | anything | only whitespace problems |
//!
//! Every rule also flags leading or trailing spaces in field values, non-breaking or zero-width
//! spaces, tabs and doubled spaces, unless `allow_whitespace` is set. [`check_column`] adds a
//! consistency pass: values whose shape differs from most of the column are listed even when no
//! rule is given.

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail};
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::security::Severity;

/// One cell or field value as read from the page. `raw` keeps the characters exactly as
/// shown; for table cells the page helper strips only the HTML indentation whitespace at the
/// ends (which the browser does not show either), so a non-breaking space stays visible.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Cell {
    /// 1-based row number within the column (header excluded)
    pub row: usize,
    pub raw: String,
    /// where it was, for the report (`#results tr:nth-child(3) td:nth-child(2)`)
    #[serde(default)]
    pub loc: String,
    /// true for input/textarea values, whose leading and trailing spaces are real
    #[serde(default)]
    pub field: bool,
}

impl Cell {
    pub fn new(row: usize, raw: impl Into<String>) -> Self {
        Self {
            row,
            raw: raw.into(),
            loc: String::new(),
            field: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum Kind {
    /// Tokens: `YYYY`, `YY`, `MM`, `M`, `DD`, `D`, `HH`, `H`, `hh`, `h`, `mm`, `ss`, `A`
    /// (AM/PM), `MMM` (Jan), anything else is literal.
    Date {
        format: String,
    },
    Decimal {
        places: u32,
    },
    Integer,
    Currency {
        symbol: String,
        places: u32,
    },
    Percent {
        places: u32,
    },
    /// `#` digit, `A` letter, `*` letter or digit, anything else literal; used for phones too
    Mask {
        mask: String,
    },
    Regex {
        pattern: String,
    },
    /// no shape rule; whitespace and column consistency only
    Text,
}

fn yes() -> bool {
    true
}

/// A format rule for one column or field.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FormatRule {
    #[serde(flatten)]
    pub kind: Kind,
    /// thousands separators allowed in numbers (`1,234.50`); default true
    #[serde(default = "yes")]
    pub thousands: bool,
    /// empty cells pass; default true
    #[serde(default = "yes")]
    pub allow_empty: bool,
    /// skip the whitespace checks
    #[serde(default)]
    pub allow_whitespace: bool,
    /// flag values whose shape differs from most of the column; default true
    #[serde(default = "yes")]
    pub consistent: bool,
    /// show values only as their shape (`99/99/9999`) in reports, for personal data
    #[serde(default)]
    pub mask_values: bool,
    /// severity of each issue in scan findings; default medium
    #[serde(default = "medium")]
    pub severity: Severity,
}

fn medium() -> Severity {
    Severity::Medium
}

impl FormatRule {
    pub fn new(kind: Kind) -> Self {
        Self {
            kind,
            thousands: true,
            allow_empty: true,
            allow_whitespace: false,
            consistent: true,
            mask_values: false,
            severity: Severity::Medium,
        }
    }

    /// Parse a short spec: `date:MM/DD/YYYY`, `decimal:2`, `integer`, `currency:$:2`,
    /// `percent:1`, `phone:(###) ###-####`, `mask:AA-####`, `regex:...`, `text`.
    pub fn parse(spec: &str) -> Result<Self> {
        let spec = spec.trim();
        let (head, rest) = match spec.split_once(':') {
            Some((h, r)) => (h.trim().to_ascii_lowercase(), Some(r)),
            None => (spec.to_ascii_lowercase(), None),
        };
        let places = |r: Option<&str>, what: &str| -> Result<u32> {
            let p = r
                .map(|s| s.trim().parse::<u32>())
                .transpose()
                .with_context(|| format!("{what}: places must be a number"))?
                .unwrap_or(2);
            // past this no number on a page is meant, and the check's pattern gets too big
            if p > MAX_PLACES {
                bail!("{what}: at most {MAX_PLACES} decimal places, not {p}");
            }
            Ok(p)
        };
        let kind = match head.as_str() {
            "date" | "datetime" | "time" => Kind::Date {
                format: rest
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("MM/DD/YYYY")
                    .to_string(),
            },
            "decimal" | "number" | "fixed" => Kind::Decimal {
                places: places(rest, "decimal")?,
            },
            "integer" | "int" | "whole" => Kind::Integer,
            "currency" | "money" => {
                let r = rest.unwrap_or("$");
                let (sym, p) = match r.rsplit_once(':') {
                    Some((s, p)) => (s.to_string(), places(Some(p), "currency")?),
                    None if r.trim().parse::<u32>().is_ok() => {
                        ("$".into(), places(Some(r), "currency")?)
                    }
                    None => (r.to_string(), 2),
                };
                Kind::Currency {
                    symbol: sym,
                    places: p,
                }
            }
            "percent" | "pct" => Kind::Percent {
                places: rest
                    .map(|_| places(rest, "percent"))
                    .transpose()?
                    .unwrap_or(0),
            },
            "phone" => Kind::Mask {
                mask: rest.unwrap_or("(###) ###-####").to_string(),
            },
            "mask" | "pattern" => Kind::Mask {
                mask: rest
                    .context("mask: give a mask, like mask:###-##-####")?
                    .to_string(),
            },
            "regex" | "re" => {
                let p = rest.context("regex: give a pattern")?.to_string();
                Regex::new(&p).with_context(|| format!("bad regex {p}"))?;
                Kind::Regex { pattern: p }
            }
            "text" | "any" => Kind::Text,
            other => bail!(
                "unknown format `{other}` (use date:, decimal:, integer, currency:, percent:, phone:, mask:, regex: or text)"
            ),
        };
        if let Kind::Date { format } = &kind {
            date_regex(format)?;
        }
        if let Kind::Mask { mask } = &kind {
            mask_regex(mask).with_context(|| format!("mask too long or complex: {mask}"))?;
        }
        Ok(Self::new(kind))
    }

    /// The spec this rule would parse from (for messages).
    pub fn describe(&self) -> String {
        match &self.kind {
            Kind::Date { format } => format!("date {format}"),
            Kind::Decimal { places } => {
                format!("number with {places} decimal place{}", plural(*places))
            }
            Kind::Integer => "whole number".into(),
            Kind::Currency { symbol, places } => format!(
                "{symbol} amount with {places} decimal place{}",
                plural(*places)
            ),
            Kind::Percent { places } => {
                format!("percent with {places} decimal place{}", plural(*places))
            }
            Kind::Mask { mask } => format!("format {mask}"),
            Kind::Regex { pattern } => format!("pattern {pattern}"),
            Kind::Text => "text".into(),
        }
    }
}

fn plural(n: u32) -> &'static str {
    if n == 1 { "" } else { "s" }
}

/// One value that broke a rule.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Issue {
    pub row: usize,
    pub loc: String,
    /// the value as shown (or its shape when the rule masks values)
    pub value: String,
    /// what is wrong, in words: `uses "-" instead of "/"`
    pub problem: String,
    /// short id: `whitespace`, `separator`, `leading-zero`, `decimals`, `format`, `invalid-date`,
    /// `inconsistent`, `leading-char`, `trailing-char`
    pub check: String,
}

/// The result for one column or field.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ColumnReport {
    pub name: String,
    pub rule: String,
    pub checked: usize,
    pub issues: Vec<Issue>,
}

impl ColumnReport {
    pub fn ok(&self) -> bool {
        self.issues.is_empty()
    }
    /// One line per issue, for assertion messages: `row 3 "12.7": has 1 decimal place, expected 2`.
    pub fn summary(&self, max: usize) -> String {
        let mut s = format!(
            "{}: {} of {} value{} break the rule ({})",
            if self.name.is_empty() {
                "values"
            } else {
                &self.name
            },
            self.issues.len(),
            self.checked,
            if self.checked == 1 { "" } else { "s" },
            self.rule
        );
        for i in self.issues.iter().take(max) {
            s.push_str(&format!("\n  row {} {:?}: {}", i.row, i.value, i.problem));
        }
        if self.issues.len() > max {
            s.push_str(&format!("\n  ... and {} more", self.issues.len() - max));
        }
        s
    }
}

/// `99/99/9999` style shape: digits become 9, letters a, everything else stays. Runs of digits
/// before a decimal point collapse to one `9` so `1.50` and `12.50` share a shape while `12.5`
/// does not.
pub fn shape(v: &str) -> String {
    let chars: Vec<char> = v.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    let mut after_point = false;
    while i < chars.len() {
        let c = chars[i];
        if c.is_ascii_digit() {
            if after_point {
                out.push('9');
                i += 1;
                continue;
            }
            let start = i;
            while i < chars.len()
                && (chars[i].is_ascii_digit()
                    || (chars[i] == ',' && i + 1 < chars.len() && chars[i + 1].is_ascii_digit()))
            {
                i += 1;
            }
            let run = &chars[start..i];
            // keep date-like digit counts (2 vs 4), collapse amounts
            let next = chars.get(i).copied();
            if run.contains(&',') || next == Some('.') {
                out.push_str("9+");
            } else {
                out.extend(std::iter::repeat_n('9', run.len()));
            }
            continue;
        }
        after_point = c == '.' && i > 0 && chars[i - 1].is_ascii_digit();
        if c.is_alphabetic() {
            out.push('a');
        } else {
            out.push(c);
        }
        i += 1;
    }
    out
}

/// Characters that look like a space or nothing but are not a plain space.
fn odd_space(c: char) -> Option<&'static str> {
    Some(match c {
        '\u{00A0}' => "non-breaking space",
        '\u{200B}' => "zero-width space",
        '\u{200C}' | '\u{200D}' => "zero-width joiner",
        '\u{FEFF}' => "byte order mark",
        '\u{2007}' | '\u{202F}' => "narrow no-break space",
        '\u{2009}' | '\u{200A}' => "thin space",
        '\t' => "tab",
        '\r' | '\n' => "line break",
        c if c.is_control() => "control character",
        _ => return None,
    })
}

/// Whitespace problems in one value, or `None`.
pub fn whitespace_problem(raw: &str, field: bool) -> Option<String> {
    for c in raw.chars() {
        if let Some(name) = odd_space(c) {
            let at = if raw.starts_with(c) {
                " at the start"
            } else if raw.ends_with(c) {
                " at the end"
            } else {
                ""
            };
            return Some(format!("contains a {name}{at}"));
        }
    }
    if field && raw != raw.trim() {
        return Some(if raw.starts_with(' ') {
            "starts with a space".into()
        } else {
            "ends with a space".into()
        });
    }
    if !field && raw != raw.trim() {
        // cells: the helper already removed HTML indentation, so what is left is real
        return Some(if raw.starts_with(' ') {
            "starts with a space".into()
        } else {
            "ends with a space".into()
        });
    }
    if raw.trim().contains("  ") {
        return Some("contains a double space".into());
    }
    None
}

// ---------------------------------------------------------------------------------------------
// dates

struct DateRe {
    re: Regex,
    /// group names in order: Y, YY, M, D, H, h, m, s, A, MON
    tokens: Vec<&'static str>,
}

const TOKENS: [(&str, &str, &str); 14] = [
    ("YYYY", r"(\d{4})", "Y"),
    ("YY", r"(\d{2})", "YY"),
    ("MMM", r"([A-Za-z]{3})", "MON"),
    ("MM", r"(\d{2})", "M"),
    ("M", r"(\d{1,2})", "M"),
    ("DD", r"(\d{2})", "D"),
    ("D", r"(\d{1,2})", "D"),
    ("HH", r"(\d{2})", "H"),
    ("H", r"(\d{1,2})", "H"),
    ("hh", r"(\d{2})", "h"),
    ("h", r"(\d{1,2})", "h"),
    ("mm", r"(\d{2})", "m"),
    ("ss", r"(\d{2})", "s"),
    ("A", r"([AaPp][Mm])", "A"),
];

fn date_regex(format: &str) -> Result<DateRe> {
    let mut re = String::from("^");
    let mut tokens = Vec::new();
    let mut rest = format;
    'outer: while !rest.is_empty() {
        for (tok, pat, name) in TOKENS {
            if rest.starts_with(tok) {
                re.push_str(pat);
                tokens.push(name);
                rest = &rest[tok.len()..];
                continue 'outer;
            }
        }
        let c = rest.chars().next().unwrap();
        re.push_str(&regex::escape(&c.to_string()));
        rest = &rest[c.len_utf8()..];
    }
    re.push('$');
    if tokens.is_empty() {
        bail!("date format `{format}` has no date tokens (use YYYY, MM, DD...)");
    }
    Ok(DateRe {
        re: Regex::new(&re)?,
        tokens,
    })
}

const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];

fn days_in(y: i64, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        2 => 28,
        _ => 0,
    }
}

/// Year, month, day, hour, minute, second.
pub type DateParts = (i64, u32, u32, u32, u32, u32);

/// Parse with a format; `Err` says why it is not a real date.
fn parse_date(d: &DateRe, v: &str) -> Option<std::result::Result<DateParts, String>> {
    let caps = d.re.captures(v)?;
    let (mut y, mut mo, mut day, mut h, mut mi, mut s) = (2000i64, 1u32, 1u32, 0u32, 0u32, 0u32);
    let mut pm: Option<bool> = None;
    let mut twelve = false;
    for (i, t) in d.tokens.iter().enumerate() {
        let g = caps.get(i + 1).map(|m| m.as_str()).unwrap_or("");
        let n = g.parse::<u32>().unwrap_or(0);
        match *t {
            "Y" => y = n as i64,
            "YY" => y = 2000 + n as i64,
            "M" => mo = n,
            "MON" => match MONTHS.iter().position(|m| m.eq_ignore_ascii_case(g)) {
                Some(p) => mo = p as u32 + 1,
                None => return Some(Err(format!("`{g}` is not a month"))),
            },
            "D" => day = n,
            "H" => h = n,
            "h" => {
                h = n;
                twelve = true;
            }
            "m" => mi = n,
            "s" => s = n,
            "A" => pm = Some(g.eq_ignore_ascii_case("pm")),
            _ => {}
        }
    }
    if !(1..=12).contains(&mo) {
        return Some(Err(format!("month {mo} does not exist")));
    }
    if day == 0 || day > days_in(y, mo) {
        return Some(Err(format!(
            "day {day} does not exist in month {mo} of {y}"
        )));
    }
    if twelve {
        if !(1..=12).contains(&h) {
            return Some(Err(format!("hour {h} is not a 12-hour time")));
        }
        if pm == Some(true) && h != 12 {
            h += 12;
        } else if pm == Some(false) && h == 12 {
            h = 0;
        }
    }
    if h > 23 || mi > 59 || s > 59 {
        return Some(Err(format!("time {h}:{mi:02}:{s:02} does not exist")));
    }
    Some(Ok((y, mo, day, h, mi, s)))
}

/// Parse a date with a format (`MM/DD/YYYY`...) into (year, month, day, hour, minute, second);
/// `None` when it does not match or is not a real date.
pub fn parse_date_parts(format: &str, v: &str) -> Option<DateParts> {
    let d = date_regex(format).ok()?;
    parse_date(&d, v.trim())?.ok()
}

/// Why `v` does not match `format`, in words; `None` when it matches.
fn date_problem(format: &str, d: &DateRe, v: &str) -> Option<(String, &'static str)> {
    match parse_date(d, v) {
        Some(Ok(_)) => return None,
        Some(Err(why)) => return Some((format!("not a real date: {why}"), "invalid-date")),
        None => {}
    }
    // separators: the expected one, swapped for another
    let seps: Vec<char> = format.chars().filter(|c| "/-. ".contains(*c)).collect();
    if let Some(&want) = seps.first() {
        for other in ['-', '/', '.', ' '] {
            if other == want || !v.contains(other) {
                continue;
            }
            let swapped: String = v
                .chars()
                .map(|c| if c == other { want } else { c })
                .collect();
            if d.re.is_match(&swapped) {
                let mixed = v.contains(want);
                return Some((
                    if mixed {
                        format!("mixes \"{other}\" and \"{want}\" separators (expected {format})")
                    } else {
                        format!("uses \"{other}\" instead of \"{want}\" (expected {format})")
                    },
                    "separator",
                ));
            }
        }
    }
    // missing leading zeros: M/D/YYYY shaped when MM/DD/YYYY was wanted
    let loose = format
        .replace("MM", "M")
        .replace("DD", "D")
        .replace("HH", "H")
        .replace("hh", "h");
    if loose != format
        && let Ok(l) = date_regex(&loose)
        && l.re.is_match(v)
    {
        return Some((
            format!("missing a leading zero (expected {format})"),
            "leading-zero",
        ));
    }
    // two-digit year
    if format.contains("YYYY") {
        let short = format.replace("YYYY", "YY");
        if let Ok(s) = date_regex(&short)
            && s.re.is_match(v)
        {
            return Some((
                format!("has a two-digit year (expected {format})"),
                "format",
            ));
        }
    }
    edge_junk(v, |t| d.re.is_match(t))
        .or_else(|| Some((format!("does not match {format}"), "format")))
}

/// A stray character before or after an otherwise good value (`'12/01/2025`, `12.70-`).
fn edge_junk(v: &str, ok: impl Fn(&str) -> bool) -> Option<(String, &'static str)> {
    let t = v.trim();
    let lead: String = t
        .chars()
        .take_while(|c| !c.is_alphanumeric() && !"($-+".contains(*c))
        .collect();
    if !lead.is_empty() && ok(&t[lead.len()..]) {
        return Some((
            format!(
                "unexpected leading character{} {:?}",
                if lead.chars().count() > 1 { "s" } else { "" },
                lead
            ),
            "leading-char",
        ));
    }
    let trail: String = t
        .chars()
        .rev()
        .take_while(|c| !c.is_alphanumeric() && !")%".contains(*c))
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    if !trail.is_empty() && ok(&t[..t.len() - trail.len()]) {
        return Some((
            format!(
                "unexpected trailing character{} {:?}",
                if trail.chars().count() > 1 { "s" } else { "" },
                trail
            ),
            "trailing-char",
        ));
    }
    None
}

// ---------------------------------------------------------------------------------------------
// numbers

fn number_re(thousands: bool) -> &'static str {
    if thousands {
        r"(?:\d{1,3}(?:,\d{3})+|\d+)"
    } else {
        r"\d+"
    }
}

fn decimal_problem(
    v: &str,
    places: u32,
    thousands: bool,
    prefix: &str,
    suffix: &str,
) -> Option<(String, &'static str)> {
    decimal_problem_at(v, places, thousands, prefix, suffix, 0)
}

/// Tries of "would it pass with this fixed" nested at most this deep. Without a limit, adding a
/// missing sign and then dropping it again as stray trailing text goes round forever (found
/// by tests/fuzz_smoke.rs on `-` and `5$` against `currency:$:2`).
const MAX_FIX_DEPTH: u8 = 2;

fn decimal_problem_at(
    v: &str,
    places: u32,
    thousands: bool,
    prefix: &str,
    suffix: &str,
    depth: u8,
) -> Option<(String, &'static str)> {
    let fixes = depth < MAX_FIX_DEPTH;
    let again = |t: &str| decimal_problem_at(t, places, thousands, prefix, suffix, depth + 1);
    let int = number_re(thousands);
    let frac = if places == 0 {
        String::new()
    } else {
        format!(r"\.\d{{{places}}}")
    };
    let pre = regex::escape(prefix);
    let suf = regex::escape(suffix);
    // negatives as -$5.00, $-5.00 or ($5.00)
    // a rule built by hand (not parsed) can still ask for a pattern too big to compile
    let Ok(re) = Regex::new(&format!(
        r"^(?:-?{pre}-?{int}{frac}{suf}|\({pre}{int}{frac}{suf}\))$"
    )) else {
        return Some((
            "cannot be checked: the rule's pattern is too large".into(),
            "format",
        ));
    };
    if re.is_match(v) {
        // leading zeros: 007.50 (but 0.50 is fine)
        let digits = v.trim_start_matches(|c: char| !c.is_ascii_digit());
        if digits.len() > 1 && digits.starts_with('0') && !digits.starts_with("0.") {
            return Some(("has an unexpected leading zero".into(), "leading-zero"));
        }
        return None;
    }
    let core = v
        .trim_start_matches('(')
        .trim_end_matches(')')
        .trim_start_matches('-');
    if fixes
        && !prefix.is_empty()
        && !core.starts_with(prefix)
        && !core.trim_start_matches('-').starts_with(prefix)
    {
        let alt = format!("{prefix}{core}");
        if again(&alt).is_none() {
            return Some((format!("is missing the {prefix} sign"), "format"));
        }
    }
    if fixes && !suffix.is_empty() && !v.ends_with(suffix) {
        let alt = format!("{v}{suffix}");
        if again(&alt).is_none() {
            return Some((format!("is missing the {suffix} sign"), "format"));
        }
    }
    let body = core.trim_start_matches(prefix).trim_end_matches(suffix);
    let body_re = Regex::new(r"^(?:\d{1,3}(?:,\d{3})+|\d+)(?:\.(\d+))?$").unwrap();
    if let Some(c) = body_re.captures(body) {
        if !thousands && body.contains(',') {
            return Some(("uses a thousands separator".into(), "format"));
        }
        let got = c.get(1).map(|m| m.as_str().len() as u32).unwrap_or(0);
        if got != places {
            // Padding with zeros keeps the value, so suggest it; dropping digits would change
            // the value (3.25 is not 3.2 or 3.3 without a rounding rule), so suggest nothing.
            let fix = if got < places {
                format!(" ({})", format_fixed(body, places))
            } else {
                String::new()
            };
            return Some((
                if got == 0 {
                    format!("has no decimal places, expected {places}{fix}")
                } else {
                    format!(
                        "has {got} decimal place{}, expected {places}{fix}",
                        plural(got)
                    )
                },
                "decimals",
            ));
        }
        if thousands && body.contains(',') {
            // grouping is wrong (1,23.50)
            return Some(("has misplaced thousands separators".into(), "format"));
        }
    }
    if fixes && let Some(found) = edge_junk(v, |t| again(t).is_none()) {
        return Some(found);
    }
    Some(("is not a number in this format".into(), "format"))
}

/// `12.7` with 2 places -> `12.70` (for "expected" hints). Plain string padding, no rounding.
/// Pads `body` with zeros to `places` decimal places (only called when it has fewer).
fn format_fixed(body: &str, places: u32) -> String {
    let (i, f) = body.split_once('.').unwrap_or((body, ""));
    let mut f = f.to_string();
    while (f.len() as u32) < places {
        f.push('0');
    }
    format!("{i}.{}", &f[..places as usize])
}

/// Most decimal places a rule may ask for.
pub const MAX_PLACES: u32 = 30;

fn mask_regex(mask: &str) -> Result<Regex> {
    let mut re = String::from("^");
    for c in mask.chars() {
        match c {
            '#' => re.push_str(r"\d"),
            'A' => re.push_str("[A-Za-z]"),
            '*' => re.push_str("[A-Za-z0-9]"),
            other => re.push_str(&regex::escape(&other.to_string())),
        }
    }
    re.push('$');
    Ok(Regex::new(&re)?)
}

/// Check one value against a rule (no column consistency). `None` when it passes.
pub fn check_value(rule: &FormatRule, raw: &str, field: bool) -> Option<(String, String)> {
    if !rule.allow_whitespace
        && let Some(p) = whitespace_problem(raw, field)
    {
        return Some((p, "whitespace".into()));
    }
    let v = raw.trim_matches(|c: char| c.is_whitespace() || odd_space(c).is_some());
    if v.is_empty() {
        return if rule.allow_empty {
            None
        } else {
            Some(("is empty".into(), "empty".into()))
        };
    }
    let found = match &rule.kind {
        Kind::Date { format } => date_regex(format)
            .ok()
            .and_then(|d| date_problem(format, &d, v)),
        Kind::Decimal { places } => decimal_problem(v, *places, rule.thousands, "", ""),
        Kind::Integer => decimal_problem(v, 0, rule.thousands, "", "").map(|(p, c)| {
            if v.contains('.') {
                ("is not a whole number".to_string(), "format")
            } else {
                (p, c)
            }
        }),
        Kind::Currency { symbol, places } => {
            decimal_problem(v, *places, rule.thousands, symbol, "")
        }
        Kind::Percent { places } => decimal_problem(v, *places, rule.thousands, "", "%"),
        Kind::Mask { mask } => {
            let Ok(re) = mask_regex(mask) else {
                return Some((
                    "cannot be checked: the mask is too long".into(),
                    "format".into(),
                ));
            };
            if re.is_match(v) {
                None
            } else {
                edge_junk(v, |t| re.is_match(t))
                    .or_else(|| Some((format!("does not match {mask}"), "format")))
            }
        }
        Kind::Regex { pattern } => {
            let re = Regex::new(pattern).ok()?;
            if re.is_match(v) {
                None
            } else {
                Some((format!("does not match {pattern}"), "format"))
            }
        }
        Kind::Text => None,
    };
    found.map(|(p, c)| (p, c.to_string()))
}

/// Check a column: every value against the rule, then (if `consistent`) values whose shape
/// differs from most of the column. A value is reported once, with its first problem.
pub fn check_column(name: &str, rule: &FormatRule, cells: &[Cell]) -> ColumnReport {
    let mut issues = Vec::new();
    let mut flagged = std::collections::BTreeSet::new();
    let show = |c: &Cell| {
        if rule.mask_values {
            shape(&c.raw)
        } else {
            c.raw.clone()
        }
    };
    for c in cells {
        if let Some((problem, check)) = check_value(rule, &c.raw, c.field) {
            flagged.insert(c.row);
            issues.push(Issue {
                row: c.row,
                loc: c.loc.clone(),
                value: show(c),
                problem,
                check,
            });
        }
    }
    if rule.consistent {
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        let shapes: Vec<(usize, String)> = cells
            .iter()
            .filter(|c| !c.raw.trim().is_empty())
            .map(|c| (c.row, shape(c.raw.trim())))
            .collect();
        for (_, s) in &shapes {
            *counts.entry(s.clone()).or_default() += 1;
        }
        if let Some((usual, n)) = counts.iter().max_by_key(|(_, n)| **n)
            && counts.len() > 1
            && *n * 2 > shapes.len()
        {
            for (c, (_, s)) in cells
                .iter()
                .filter(|c| !c.raw.trim().is_empty())
                .zip(&shapes)
            {
                if s != usual && !flagged.contains(&c.row) {
                    issues.push(Issue {
                        row: c.row,
                        loc: c.loc.clone(),
                        value: show(c),
                        problem: format!(
                            "written as {s}, unlike most of the column ({usual}, {n} of {})",
                            shapes.len()
                        ),
                        check: "inconsistent".into(),
                    });
                }
            }
        }
    }
    issues.sort_by_key(|i| i.row);
    ColumnReport {
        name: name.to_string(),
        rule: rule.describe(),
        checked: cells.len(),
        issues,
    }
}

// ---------------------------------------------------------------------------------------------
// expected values

/// How an actual value relates to an expected one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Compare {
    /// same text (ignoring outer whitespace)
    Same,
    /// same number written differently: `12.7` vs `12.70`, `$1,200` vs `1200.00`
    SameNumberDifferentFormat,
    /// a different number: `12.07` vs `12.7`
    DifferentNumber,
    /// different text
    Different,
}

/// Parse a displayed number: `$1,234.50`, `(3.00)`, `-12.7`, `45%`.
pub fn parse_number(v: &str) -> Option<f64> {
    let t = v.trim();
    let neg = t.starts_with('-') || (t.starts_with('(') && t.ends_with(')'));
    let digits: String = t
        .chars()
        .filter(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    let junk = t
        .chars()
        .any(|c| c.is_alphabetic() && !matches!(c, 'e' | 'E'));
    if digits.is_empty() || junk || digits.matches('.').count() > 1 {
        return None;
    }
    let n: f64 = digits.parse().ok()?;
    Some(if neg { -n } else { n })
}

pub fn compare_values(actual: &str, expected: &str) -> Compare {
    let (a, e) = (actual.trim(), expected.trim());
    if a == e {
        return Compare::Same;
    }
    match (parse_number(a), parse_number(e)) {
        (Some(x), Some(y)) if (x - y).abs() < 1e-9 => Compare::SameNumberDifferentFormat,
        (Some(_), Some(_)) => Compare::DifferentNumber,
        _ => Compare::Different,
    }
}

/// Compare a column with expected values row by row. With `numeric`, `12.7` and `12.70` count
/// as equal; otherwise the text must match and a number written differently is reported as a
/// format difference, not a wrong value.
pub fn compare_column(
    name: &str,
    cells: &[Cell],
    expected: &[String],
    numeric: bool,
) -> ColumnReport {
    let mut issues = Vec::new();
    for (i, want) in expected.iter().enumerate() {
        let Some(c) = cells.get(i) else {
            issues.push(Issue {
                row: i + 1,
                loc: String::new(),
                value: String::new(),
                problem: format!("missing: expected {want:?}"),
                check: "missing".into(),
            });
            continue;
        };
        let problem = match compare_values(&c.raw, want) {
            Compare::Same => None,
            Compare::SameNumberDifferentFormat if numeric => None,
            Compare::SameNumberDifferentFormat => Some((
                format!("same number as expected {want:?}, written differently"),
                "format",
            )),
            Compare::DifferentNumber => Some((
                format!("a different number from expected {want:?}"),
                "value",
            )),
            Compare::Different => Some((format!("expected {want:?}"), "value")),
        };
        if let Some((p, k)) = problem {
            issues.push(Issue {
                row: c.row,
                loc: c.loc.clone(),
                value: c.raw.clone(),
                problem: p,
                check: k.into(),
            });
        }
    }
    for c in cells.iter().skip(expected.len()) {
        issues.push(Issue {
            row: c.row,
            loc: c.loc.clone(),
            value: c.raw.clone(),
            problem: "not expected (extra row)".into(),
            check: "extra".into(),
        });
    }
    ColumnReport {
        name: name.into(),
        rule: if numeric {
            "expected values (numbers compared by value)".into()
        } else {
            "expected values".into()
        },
        checked: cells.len().max(expected.len()),
        issues,
    }
}

// ---------------------------------------------------------------------------------------------
// rules files

/// Where a rule applies, for scans: a table column or a set of elements.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Target {
    /// a table or grid (`#results`, `role=grid`); with `column`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table: Option<String>,
    /// header text (case-insensitive, contains; `"quoted"` exact) or a 1-based number as text
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column: Option<String>,
    /// or: any selector; every match is one value (fields use their value)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selector: Option<String>,
    /// or: a label on a PDF or page inventory (`Date of service`), for PDF checks
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

impl Target {
    pub fn name(&self) -> String {
        match (&self.table, &self.column, &self.selector, &self.label) {
            (Some(t), Some(c), ..) => format!("{t} column {c}"),
            (Some(t), None, ..) => t.clone(),
            (_, _, Some(s), _) => s.clone(),
            (_, _, _, Some(l)) => l.clone(),
            _ => "values".into(),
        }
    }
}

/// One entry of a rules file: where, which format, optional expected values.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RuleSpec {
    #[serde(flatten)]
    pub target: Target,
    /// short spec (`decimal:2`) ...
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    /// ... or a full rule
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<FormatRule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mask_values: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub severity: Option<Severity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consistent: Option<bool>,
    /// also check the order: `asc`, `desc`, or a full sort spec (see [`crate::sorting`])
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sorted: Option<crate::sorting::SortSpec>,
}

impl RuleSpec {
    pub fn rule(&self) -> Result<FormatRule> {
        let mut r = match (&self.rule, &self.format) {
            (Some(r), _) => r.clone(),
            (None, Some(f)) => FormatRule::parse(f)?,
            (None, None) => FormatRule::new(Kind::Text),
        };
        if let Some(m) = self.mask_values {
            r.mask_values = m;
        }
        if let Some(s) = self.severity {
            r.severity = s;
        }
        if let Some(c) = self.consistent {
            r.consistent = c;
        }
        Ok(r)
    }
}

/// A rules file: `{ "rules": [ ... ] }` or a bare list.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Rules {
    pub rules: Vec<RuleSpec>,
}

impl Rules {
    pub fn from_json(s: &str) -> Result<Self> {
        let v: serde_json::Value = serde_json::from_str(s)?;
        let r = if v.is_array() {
            Rules {
                rules: serde_json::from_value(v)?,
            }
        } else {
            serde_json::from_value(v)?
        };
        for spec in &r.rules {
            spec.rule()
                .with_context(|| format!("rule for {}", spec.target.name()))?;
        }
        Ok(r)
    }
    pub fn from_file(path: &std::path::Path) -> Result<Self> {
        let s =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        Self::from_json(&s).with_context(|| format!("in {}", path.display()))
    }
}

/// Turn a column report into scan findings (one per issue, capped), masked like other findings.
pub fn to_findings(
    rep: &ColumnReport,
    severity: Severity,
    url: &str,
    max: usize,
) -> Vec<crate::security::Finding> {
    let mut out: Vec<crate::security::Finding> = rep
        .issues
        .iter()
        .take(max)
        .map(|i| crate::security::Finding {
            id: format!("format.{}", i.check),
            severity,
            title: format!("{} row {}: {}", rep.name, i.row, i.problem),
            detail: format!("Values in {} should be: {}.", rep.name, rep.rule),
            evidence: format!(
                "{:?} at {}",
                i.value,
                if i.loc.is_empty() {
                    "row ".to_string() + &i.row.to_string()
                } else {
                    i.loc.clone()
                }
            ),
            url: url.to_string(),
        })
        .collect();
    if rep.issues.len() > max {
        out.push(crate::security::Finding {
            id: "format.more".into(),
            severity: Severity::Info,
            title: format!(
                "{}: {} more format issues not listed",
                rep.name,
                rep.issues.len() - max
            ),
            detail: String::new(),
            evidence: String::new(),
            url: url.to_string(),
        });
    }
    for f in &mut out {
        crate::security::mask_finding(f);
    }
    out
}

// ---------------------------------------------------------------------------------------------
// reading columns from a page

/// A column read from the page.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ColumnData {
    pub header: String,
    pub headers: Vec<String>,
    pub cells: Vec<Cell>,
}

impl crate::tab::Tab {
    /// One column of a table or ARIA grid (`col` = header text, `"quoted"` exact header, or a
    /// 1-based number), or with `col = None` every element matching `selector`. Cell text keeps
    /// non-breaking and zero-width spaces; input values keep their spaces.
    pub async fn column(&self, selector: &str, col: Option<&str>) -> Result<ColumnData> {
        let v = self
            .helpers(&format!(
                "L.column({}, {})",
                serde_json::to_string(selector)?,
                serde_json::to_string(&col)?
            ))
            .await?;
        Ok(serde_json::from_value(v)?)
    }

    /// Check one column against a format rule.
    pub async fn check_format(
        &self,
        selector: &str,
        col: Option<&str>,
        rule: &FormatRule,
    ) -> Result<ColumnReport> {
        let c = self.column(selector, col).await?;
        let name = match col {
            Some(_) => format!("{selector} column {}", c.header),
            None => selector.to_string(),
        };
        Ok(check_column(&name, rule, &c.cells))
    }

    /// Check one column's order.
    pub async fn check_sorted(
        &self,
        selector: &str,
        col: Option<&str>,
        spec: &crate::sorting::SortSpec,
    ) -> Result<crate::sorting::SortReport> {
        let c = self.column(selector, col).await?;
        let name = match col {
            Some(_) => format!("{selector} column {}", c.header),
            None => selector.to_string(),
        };
        Ok(crate::sorting::check_sorted(&name, spec, &c.cells))
    }
}

/// Run every rule of a rules file that targets a table column or selector on this page. Rules
/// with only a `label` are for PDFs and are skipped here.
pub async fn check_rules(
    tab: &crate::tab::Tab,
    rules: &Rules,
) -> Result<(Vec<ColumnReport>, Vec<crate::sorting::SortReport>)> {
    let mut formats = Vec::new();
    let mut sorts = Vec::new();
    let mut inventory: Option<crate::inventory::Inventory> = None;
    for spec in &rules.rules {
        let (sel, col) = match (
            &spec.target.table,
            &spec.target.column,
            &spec.target.selector,
        ) {
            (Some(t), c, _) => (t.clone(), c.clone()),
            (None, _, Some(s)) => (s.clone(), None),
            _ => {
                // a label: its value as the page shows it (label/value pairs and fields)
                let Some(label) = &spec.target.label else {
                    continue;
                };
                if inventory.is_none() {
                    inventory = Some(crate::inventory::capture(tab).await?);
                }
                let inv = inventory.as_ref().expect("captured");
                let want = crate::inventory::norm_label(label);
                let value = inv
                    .pairs
                    .iter()
                    .find(|p| crate::inventory::norm_label(&p.label) == want)
                    .map(|p| p.value.clone())
                    .or_else(|| {
                        inv.fields
                            .iter()
                            .find(|f| crate::inventory::norm_label(&f.label) == want)
                            .map(|f| f.value.clone())
                    });
                let rule = spec.rule()?;
                let rep = match value {
                    Some(v) => {
                        let mut c = Cell::new(1, v);
                        c.loc = format!("label {label}");
                        check_column(label, &rule, &[c])
                    }
                    None => ColumnReport {
                        name: label.clone(),
                        rule: rule.describe(),
                        checked: 0,
                        issues: vec![Issue {
                            row: 0,
                            loc: String::new(),
                            value: String::new(),
                            problem: "no label with this name on the page".into(),
                            check: "missing".into(),
                        }],
                    },
                };
                formats.push(rep);
                continue;
            }
        };
        let rule = spec.rule()?;
        let data = match tab.column(&sel, col.as_deref()).await {
            Ok(d) => d,
            Err(e) => {
                formats.push(ColumnReport {
                    name: spec.target.name(),
                    rule: rule.describe(),
                    checked: 0,
                    issues: vec![Issue {
                        row: 0,
                        loc: String::new(),
                        value: String::new(),
                        problem: format!("could not read the column: {e}"),
                        check: "missing".into(),
                    }],
                });
                continue;
            }
        };
        let name = spec.target.name();
        if spec.format.is_some() || spec.rule.is_some() {
            formats.push(check_column(&name, &rule, &data.cells));
        }
        if let Some(s) = &spec.sorted {
            sorts.push(crate::sorting::check_sorted(&name, s, &data.cells));
        }
    }
    Ok((formats, sorts))
}

/// Findings for a scan report: one per format issue (capped per column) and one per sort
/// problem. Severity comes from each rule (default medium).
pub fn rule_findings(
    rules: &Rules,
    formats: &[ColumnReport],
    sorts: &[crate::sorting::SortReport],
    url: &str,
) -> Vec<crate::security::Finding> {
    let mut out = Vec::new();
    for rep in formats {
        let sev = rules
            .rules
            .iter()
            .find(|r| r.target.name() == rep.name)
            .and_then(|r| r.rule().ok())
            .map(|r| r.severity)
            .unwrap_or(Severity::Medium);
        out.extend(to_findings(rep, sev, url, 20));
    }
    for s in sorts.iter().filter(|s| !s.ok()) {
        let mut f = crate::security::Finding {
            id: "format.sort".into(),
            severity: Severity::Medium,
            title: format!("{} is not sorted {}", s.name, s.expected),
            detail: s.summary(5),
            evidence: s
                .first_difference
                .as_ref()
                .map(|d| format!("position {}: {:?}", d.position, d.found))
                .unwrap_or_default(),
            url: url.to_string(),
        };
        crate::security::mask_finding(&mut f);
        out.push(f);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oversized_rules_are_refused_not_a_panic() {
        // found by tests/fuzz_smoke.rs: the pattern for 2567 places is too big to compile
        let e = FormatRule::parse("currency:$:2567").unwrap_err();
        assert!(e.to_string().contains("at most 30"), "{e}");
        assert!(FormatRule::parse("decimal:31").is_err());
        assert!(FormatRule::parse("decimal:30").is_ok());
        let huge = format!("mask:{}", "#".repeat(100_000));
        assert!(FormatRule::parse(&huge).is_err());
        // a rule made by hand still does not panic when checking
        let r = FormatRule::new(Kind::Decimal { places: 100_000 });
        assert!(check_value(&r, "1.5", false).is_some());
        let r = FormatRule::new(Kind::Mask {
            mask: "#".repeat(100_000),
        });
        assert!(check_value(&r, "1", false).is_some());
    }

    #[test]
    fn sign_and_junk_fixes_do_not_loop() {
        // found by tests/fuzz_smoke.rs: each of these recursed until the stack overflowed
        let r = FormatRule::parse("currency:$:2").unwrap();
        for v in ["-", "$", "5$", "-$", "($)", "$$5.00$"] {
            let got = check_value(&r, v, false);
            assert!(got.is_some(), "{v:?} passed");
        }
        let pct = FormatRule::parse("percent:1").unwrap();
        for v in ["%", "%5", "-%"] {
            assert!(check_value(&pct, v, false).is_some(), "{v:?} passed");
        }
        // the one-step fixes are still named
        let (msg, _) = check_value(&r, "5.00", false).unwrap();
        assert!(msg.contains("missing the $ sign"), "{msg}");
    }

    fn bad(spec: &str, v: &str) -> String {
        let r = FormatRule::parse(spec).unwrap();
        check_value(&r, v, false)
            .map(|(p, _)| p)
            .unwrap_or_else(|| panic!("{v:?} passed {spec}"))
    }
    fn good(spec: &str, v: &str) {
        let r = FormatRule::parse(spec).unwrap();
        assert_eq!(check_value(&r, v, false), None, "{v:?} vs {spec}");
    }

    #[test]
    fn dates() {
        good("date:MM/DD/YYYY", "03/07/2025");
        good("date:MM/DD/YYYY", "02/29/2024");
        assert!(bad("date:MM/DD/YYYY", "03-07-2025").contains("\"-\" instead of \"/\""));
        assert!(bad("date:MM/DD/YYYY", "03/07-2025").contains("mixes"));
        assert!(bad("date:MM/DD/YYYY", "3/7/2025").contains("leading zero"));
        assert!(bad("date:MM/DD/YYYY", "02/30/2025").contains("not a real date"));
        assert!(bad("date:MM/DD/YYYY", "02/29/2025").contains("not a real date"));
        assert!(bad("date:MM/DD/YYYY", "13/01/2025").contains("month 13"));
        assert!(bad("date:MM/DD/YYYY", "03/07/25").contains("two-digit year"));
        assert!(bad("date:MM/DD/YYYY", "'03/07/2025").contains("leading character"));
        assert!(bad("date:MM/DD/YYYY", "2025-03-07").contains("does not match"));
        good("date:YYYY-MM-DD", "2025-03-07");
        good("date:MM/DD/YYYY hh:mm A", "03/07/2025 01:05 PM");
        assert!(bad("date:MM/DD/YYYY hh:mm A", "03/07/2025 13:05 PM").contains("12-hour"));
        good("date:DD-MMM-YYYY", "07-Mar-2025");
        assert!(bad("date:DD-MMM-YYYY", "07-Foo-2025").contains("not a month"));
        assert!(FormatRule::parse("date:xyz").is_err());
    }

    #[test]
    fn decimals_and_numbers() {
        good("decimal:2", "12.70");
        good("decimal:2", "-3.00");
        good("decimal:2", "1,234.50");
        good("decimal:2", "0.50");
        let p = bad("decimal:2", "12.7");
        assert!(p.contains("1 decimal place, expected 2 (12.70)"), "{p}");
        assert!(bad("decimal:2", "12").contains("no decimal places"));
        assert!(bad("decimal:2", "12.705").contains("3 decimal places"));
        assert!(bad("decimal:2", "0012.70").contains("leading zero"));
        assert!(bad("decimal:2", "12.70-").contains("trailing character"));
        assert!(bad("decimal:2", "abc").contains("not a number"));
        good("integer", "42");
        good("integer", "0");
        assert!(bad("integer", "042").contains("leading zero"));
        assert!(bad("integer", "4.0").contains("whole number"));
        good("currency:$:2", "$1,234.50");
        good("currency:$:2", "-$3.00");
        good("currency:$:2", "($3.00)");
        assert!(bad("currency:$:2", "$1234.5").contains("1 decimal place"));
        assert!(bad("currency:$:2", "1,234.50").contains("missing the $"));
        good("percent:1", "12.5%");
        assert!(bad("percent:1", "12.50%").contains("2 decimal places"));
        assert!(bad("percent:1", "12.5").contains("missing the %"));
        let mut no_sep = FormatRule::parse("decimal:2").unwrap();
        no_sep.thousands = false;
        assert!(
            check_value(&no_sep, "1,234.50", false)
                .unwrap()
                .0
                .contains("thousands")
        );
    }

    #[test]
    fn masks_regex_whitespace() {
        good("phone", "(555) 010-0199");
        assert!(bad("phone", "555-010-0199").contains("does not match"));
        good("mask:AA-####", "AB-1234");
        assert!(bad("mask:AA-####", "AB1234").contains("does not match"));
        good("regex:^[A-Z]{3}$", "ABC");
        assert!(bad("regex:^[A-Z]{3}$", "AB").contains("does not match"));
        assert!(bad("text", "12.70\u{00A0}").contains("non-breaking space at the end"));
        assert!(bad("text", "\u{200B}12.70").contains("zero-width"));
        assert!(bad("text", "Example  Alice").contains("double space"));
        assert!(bad("text", " 12.70").contains("starts with a space"));
        let r = FormatRule::parse("text").unwrap();
        assert!(
            check_value(&r, "12.70 ", true)
                .unwrap()
                .0
                .contains("ends with a space")
        );
        let mut ok = r.clone();
        ok.allow_whitespace = true;
        assert_eq!(check_value(&ok, " 12.70", false), None);
        assert!(FormatRule::parse("bogus").is_err());
        assert!(FormatRule::parse("regex:(").is_err());
    }

    #[test]
    fn column_consistency_and_masking() {
        let cells: Vec<Cell> = ["12.70", "3.50", "12.7", "100.00", ""]
            .iter()
            .enumerate()
            .map(|(i, v)| Cell::new(i + 1, *v))
            .collect();
        let rep = check_column("Amount", &FormatRule::parse("text").unwrap(), &cells);
        assert_eq!(rep.issues.len(), 1, "{}", rep.summary(9));
        assert_eq!(rep.issues[0].row, 3);
        assert_eq!(rep.issues[0].check, "inconsistent");
        let rep = check_column("Amount", &FormatRule::parse("decimal:2").unwrap(), &cells);
        assert_eq!(rep.issues.len(), 1);
        assert_eq!(rep.issues[0].check, "decimals");
        assert!(rep.summary(5).contains("row 3 \"12.7\""));

        let dob: Vec<Cell> = ["03/07/1990", "1990-03-08"]
            .iter()
            .enumerate()
            .map(|(i, v)| Cell::new(i + 1, *v))
            .collect();
        let mut r = FormatRule::parse("date:MM/DD/YYYY").unwrap();
        r.mask_values = true;
        let rep = check_column("DOB", &r, &dob);
        assert_eq!(rep.issues[0].value, "9999-99-99");
        assert!(!rep.summary(5).contains("1990"));
    }

    #[test]
    fn expected_values_tell_format_from_value() {
        assert_eq!(
            compare_values("12.70", "12.7"),
            Compare::SameNumberDifferentFormat
        );
        assert_eq!(compare_values("12.07", "12.7"), Compare::DifferentNumber);
        assert_eq!(
            compare_values("$1,200.00", "1200"),
            Compare::SameNumberDifferentFormat
        );
        assert_eq!(
            compare_values("(3.00)", "-3"),
            Compare::SameNumberDifferentFormat
        );
        assert_eq!(compare_values("Alice", "Alice "), Compare::Same);
        assert_eq!(compare_values("Alice", "Bob"), Compare::Different);
        let cells = vec![
            Cell::new(1, "12.70"),
            Cell::new(2, "12.07"),
            Cell::new(3, "9.00"),
        ];
        let want: Vec<String> = ["12.7", "12.7"].iter().map(|s| s.to_string()).collect();
        let rep = compare_column("Amount", &cells, &want, true);
        let checks: Vec<&str> = rep.issues.iter().map(|i| i.check.as_str()).collect();
        assert_eq!(checks, ["value", "extra"]);
        let rep = compare_column("Amount", &cells, &want, false);
        assert_eq!(rep.issues[0].check, "format");
    }

    #[test]
    fn shapes() {
        assert_eq!(shape("12/01/2025"), "99/99/9999");
        assert_eq!(shape("12-01-2025"), "99-99-9999");
        assert_eq!(shape("12.70"), "9+.99");
        assert_eq!(shape("1,234.70"), "9+.99");
        assert_eq!(shape("12.7"), "9+.9");
        assert_eq!(shape("AB-12"), "aa-99");
    }

    #[test]
    fn rules_files() {
        let r = Rules::from_json(
            r##"[{"table":"#t","column":"Amount","format":"decimal:2"},
                {"selector":".dob","format":"date:MM/DD/YYYY","mask_values":true,"severity":"high"},
                {"table":"#t","column":"Date","sorted":"desc"}]"##,
        )
        .unwrap();
        assert_eq!(r.rules.len(), 3);
        let rule = r.rules[1].rule().unwrap();
        assert!(rule.mask_values);
        assert_eq!(rule.severity, Severity::High);
        assert!(Rules::from_json(r#"[{"selector":"x","format":"nope"}]"#).is_err());
        let full = Rules::from_json(
            r#"{"rules":[{"selector":"x","rule":{"kind":"decimal","places":3}}]}"#,
        )
        .unwrap();
        assert_eq!(
            full.rules[0].rule().unwrap().kind,
            Kind::Decimal { places: 3 }
        );
    }
}
