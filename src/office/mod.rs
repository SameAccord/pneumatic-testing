//! Word, Excel, CSV and PDF files: read what is in them, check it, fill templates, change
//! cells, and compare an exported file with what the app shows.
//!
//! Pure Rust, nothing from Microsoft Office or LibreOffice needed: a .docx or .xlsx is a zip of
//! XML parts, read and written here (behind the `office` feature, on by default). PDFs go
//! through [`crate::pdf`] (the `pdf` feature).
//!
//! ```no_run
//! use pneumatic::office::{self, Values};
//! # fn main() -> anyhow::Result<()> {
//! // one letter per row of a spreadsheet
//! let patients = office::open("patients.xlsx")?;
//! for row in patients.first_table()?.records() {
//!     let name = row.get("name").cloned().unwrap_or_default();
//!     office::fill_template("discharge-template.docx", &format!("out/{name}.docx"), &row, &[])?;
//! }
//! // values out of a PDF
//! let lab = office::open("lab-report.pdf")?;
//! let k = lab.value("Potassium");
//! # let _ = k; let _ = Values::new();
//! # Ok(()) }
//! ```
//!
//! Templates hold `{{name}}` placeholders, typed anywhere in the document (Word may split
//! them into pieces; they are joined back). Names match without regard to case or spacing:
//! `{{Patient Name}}` takes the value `patient name`. A table row holding `{{row.something}}`
//! placeholders is repeated once per data row.

pub mod csv;
pub mod docx;
pub mod hl7;
pub mod html;
pub mod json;
pub mod markdown;
pub(crate) mod pkg;
pub mod xlsx;
pub(crate) mod xml;
pub mod xmldoc;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json};

/// Values to fill in, by name. Keys are matched after [`key`].
pub type Values = BTreeMap<String, String>;

/// The form a name is matched in: lower case, spaces trimmed and single, `_` as a space.
pub fn key(s: &str) -> String {
    // most labels are already in this form (cell refs aside): no work beyond a copy
    let b = s.as_bytes();
    if !b.is_empty()
        && b[0] != b' '
        && b[b.len() - 1] != b' '
        && !s.contains("  ")
        && !s.contains(" .")
        && !s.contains(". ")
        && b.iter().all(|&c| {
            c.is_ascii()
                && !c.is_ascii_uppercase()
                && c != b'_'
                && (c == b' ' || !c.is_ascii_whitespace())
        })
    {
        return s.to_string();
    }
    s.replace('_', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
        .replace(" .", ".")
        .replace(". ", ".")
}

/// Values with every key in its [`key`] form.
pub fn values<K: AsRef<str>, V: Into<String>>(pairs: impl IntoIterator<Item = (K, V)>) -> Values {
    pairs
        .into_iter()
        .map(|(k, v)| (key(k.as_ref()), v.into()))
        .collect()
}

/// The `{{...}}` placeholders in a text: (start byte, end byte, key).
pub fn placeholders(text: &str) -> Vec<(usize, usize, String)> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(i) = text[from..].find("{{") {
        let open = from + i;
        let Some(j) = text[open + 2..].find("}}") else {
            break;
        };
        let inner = &text[open + 2..open + 2 + j];
        if inner.contains('{') || inner.len() > 120 || inner.trim().is_empty() {
            from = open + 2;
            continue;
        }
        let end = open + 2 + j + 2;
        out.push((open, end, key(inner)));
        from = end;
    }
    out
}

/// A cell as a JSON value: a plain number (`12`, `-0.5`, `0.9`) as a number, everything else as
/// text, including numbers that are really codes (`007`, `+1 555`, `1E5`, `12,000`).
fn json_value(v: &str) -> Json {
    let t = v.trim();
    let digits = t.strip_prefix('-').unwrap_or(t);
    let (int, frac) = digits.split_once('.').unwrap_or((digits, ""));
    let plain = !int.is_empty()
        && int.bytes().all(|b| b.is_ascii_digit())
        && frac.bytes().all(|b| b.is_ascii_digit())
        && !(digits.contains('.') && frac.is_empty())
        && !(int.len() > 1 && int.starts_with('0'));
    if plain {
        if frac.is_empty()
            && let Ok(n) = t.parse::<i64>()
        {
            return Json::Number(n.into());
        }
        if let Some(n) = t.parse::<f64>().ok().and_then(serde_json::Number::from_f64) {
            return Json::Number(n);
        }
    }
    Json::String(v.to_string())
}

/// A data row's value name as its `{{row.x}}` placeholder: `name` and `row.name` both give
/// `row.name`.
pub(crate) fn row_key(k: &str) -> String {
    let k = key(k);
    if k.starts_with("row.") {
        k
    } else {
        format!("row.{k}")
    }
}

/// What a fill did.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FillReport {
    /// names that were filled (each once)
    pub filled: Vec<String>,
    /// placeholders with no value (left in the document as they were)
    pub missing: Vec<String>,
    /// table rows added from data rows
    pub rows_added: usize,
    /// PDF form fields that got no value (left as they were; a form's fields are optional)
    #[serde(default)]
    pub left_empty: Vec<String>,
}

impl FillReport {
    fn note(list: &mut Vec<String>, k: &str) {
        if !list.iter().any(|x| x == k) {
            list.push(k.to_string());
        }
    }
    /// Fails, naming them, when placeholders had no value.
    pub fn require_all(&self) -> Result<()> {
        if self.missing.is_empty() {
            return Ok(());
        }
        bail!(
            "no value for {}: give a value with that name, or take the placeholder out of the template",
            self.missing
                .iter()
                .map(|m| format!("{{{{{m}}}}}"))
                .collect::<Vec<_>>()
                .join(", ")
        )
    }
}

/// Fill the placeholders of one text.
pub(crate) fn fill_text(text: &str, values: &Values, report: &mut FillReport) -> String {
    let mut out = String::new();
    let mut last = 0;
    for (a, b, k) in placeholders(text) {
        out.push_str(&text[last..a]);
        match values.get(&k) {
            Some(v) => {
                out.push_str(v);
                FillReport::note(&mut report.filled, &k);
            }
            None => {
                out.push_str(&text[a..b]);
                FillReport::note(&mut report.missing, &k);
            }
        }
        last = b;
    }
    out.push_str(&text[last..]);
    out
}

/// A table: from a sheet, a CSV file, a Word table or a PDF.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Table {
    pub name: String,
    pub headers: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

impl Table {
    /// A column by header (any case and spacing; exact, then contains), or by number from 1.
    pub fn column_index(&self, header: &str) -> Option<usize> {
        if let Ok(n) = header.trim().parse::<usize>() {
            return (n >= 1 && n <= self.headers.len()).then(|| n - 1);
        }
        let want = key(header.trim_matches('"'));
        self.headers
            .iter()
            .position(|h| key(h) == want)
            .or_else(|| self.headers.iter().position(|h| key(h).contains(&want)))
    }
    /// Each row as values by header (in [`key`] form).
    pub fn records(&self) -> Vec<Values> {
        self.rows
            .iter()
            .map(|r| {
                self.headers
                    .iter()
                    .enumerate()
                    .filter(|(_, h)| !h.trim().is_empty())
                    .map(|(i, h)| (key(h), r.get(i).cloned().unwrap_or_default()))
                    .collect()
            })
            .collect()
    }
    /// Rows as JSON objects keyed by header, numbers as numbers: the expected rows for
    /// [`crate::grid::compare_grid`].
    pub fn json_rows(&self) -> Vec<Map<String, Json>> {
        self.rows
            .iter()
            .map(|r| {
                self.headers
                    .iter()
                    .enumerate()
                    .filter(|(_, h)| !h.trim().is_empty())
                    .map(|(i, h)| {
                        let v = r.get(i).cloned().unwrap_or_default();
                        let j = json_value(&v);
                        (h.trim().to_string(), j)
                    })
                    .collect()
            })
            .collect()
    }
}

/// What a reader found: (text, tables, labelled values, what the file is beyond its kind).
pub type Parsed = (String, Vec<Table>, Vec<(String, String)>, Option<String>);

/// What kind of file a path is, from its extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Word,
    Excel,
    Csv,
    Pdf,
    Text,
    Markdown,
    /// JSON, FHIR resources included
    Json,
    /// HL7 version 2 messages
    Hl7,
    /// XML, C-CDA documents included
    Xml,
    Html,
}

impl Kind {
    pub fn of(path: &Path) -> Result<Kind> {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        Ok(match ext.as_str() {
            "docx" | "docm" | "dotx" | "dotm" => Kind::Word,
            "xlsx" | "xlsm" | "xltx" | "xltm" => Kind::Excel,
            "csv" | "tsv" => Kind::Csv,
            "pdf" => Kind::Pdf,
            "txt" | "text" | "log" => Kind::Text,
            "md" | "markdown" => Kind::Markdown,
            "json" | "fhir" => Kind::Json,
            "hl7" | "er7" => Kind::Hl7,
            "xml" | "cda" => Kind::Xml,
            "html" | "htm" | "xhtml" => Kind::Html,
            "doc" | "xls" => bail!(
                "{} is an old Office file (before 2007): open it in Word or Excel and save it as .{}x",
                path.display(),
                ext
            ),
            _ => bail!(
                "{}: not a file type this reads (Word .docx, Excel .xlsx, .csv, .pdf, .md, .json, .hl7, .xml, .html or .txt)",
                path.display()
            ),
        })
    }
    pub fn name(&self) -> &'static str {
        match self {
            Kind::Word => "Word document",
            Kind::Excel => "Excel workbook",
            Kind::Csv => "CSV file",
            Kind::Pdf => "PDF",
            Kind::Text => "text file",
            Kind::Markdown => "Markdown file",
            Kind::Json => "JSON file",
            Kind::Hl7 => "HL7 message",
            Kind::Xml => "XML file",
            Kind::Html => "HTML page",
        }
    }

    /// The kind from the extension, then from the content: a .txt file holding an HL7
    /// message (starts with `MSH|`) is an HL7 message.
    pub fn sniff(path: &Path, bytes: &[u8]) -> Result<Kind> {
        let k = Kind::of(path)?;
        let head = String::from_utf8_lossy(&bytes[..bytes.len().min(8)]);
        let head = head.trim_start_matches('\u{feff}');
        if k == Kind::Text
            && head.starts_with("MSH")
            && head.chars().nth(3).is_some_and(|c| !c.is_alphanumeric())
        {
            return Ok(Kind::Hl7);
        }
        Ok(k)
    }
}

/// What a file holds, the same way for every kind.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Content {
    pub path: PathBuf,
    pub kind: Option<Kind>,
    /// what it is beyond its kind: `FHIR Bundle`, `HL7 v2 ORU^R01 message`, `C-CDA document:
    /// Discharge Summary`
    pub detail: Option<String>,
    /// all the text, in reading order (a sheet's rows as tab-separated lines)
    pub text: String,
    /// sheets, Word tables, the PDF's tables, or the CSV file
    pub tables: Vec<Table>,
    /// labelled values: PDF form fields and "Label: value" lines, Word "Label: value" lines
    /// and two-column table rows, Excel label cells with the value beside them
    pub values: Vec<(String, String)>,
    /// PDF pages (None for other kinds)
    pub pages: Option<u32>,
    /// sheet names (Excel)
    pub sheets: Vec<String>,
    /// `{{...}}` placeholders still in it (Word and Excel)
    pub placeholders: Vec<String>,
    /// things the reader could not do well (scanned PDF pages, unknown fonts)
    pub warnings: Vec<String>,
}

impl Content {
    /// The value for a label (any case; exact first, then a label that starts with it). For
    /// Excel, also a cell like `B2` on the first sheet.
    pub fn value(&self, label: &str) -> Option<String> {
        let want = key(label.trim_end_matches(':'));
        if let Some((_, v)) = self.values.iter().find(|(k, _)| key(k) == want) {
            return Some(v.clone());
        }
        if let Some((_, v)) = self.values.iter().find(|(k, _)| key(k).starts_with(&want)) {
            return Some(v.clone());
        }
        None
    }
    /// The text contains `needle`, ignoring case and spacing.
    pub fn contains(&self, needle: &str) -> bool {
        let n = needle
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
        let t = self
            .text
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
        t.contains(&n)
    }
    /// The first table (the first sheet, the CSV file, the first Word or PDF table).
    pub fn first_table(&self) -> Result<&Table> {
        self.tables
            .first()
            .with_context(|| format!("{} has no table", self.path.display()))
    }
    /// A table by name (sheet name, `Table 2`) or number from 1; empty for the first.
    pub fn table(&self, which: &str) -> Result<&Table> {
        let w = which.trim().trim_matches('"');
        if w.is_empty() {
            return self.first_table();
        }
        if let Some(t) = self.tables.iter().find(|t| key(&t.name) == key(w)) {
            return Ok(t);
        }
        if let Ok(n) = w.parse::<usize>()
            && n >= 1
            && n <= self.tables.len()
        {
            return Ok(&self.tables[n - 1]);
        }
        bail!(
            "{} has no table called {w:?} (it has: {})",
            self.path.display(),
            self.tables
                .iter()
                .map(|t| t.name.clone())
                .collect::<Vec<_>>()
                .join(", ")
        )
    }
    /// Values to fill a template with, prefixed (`lab.potassium`): every labelled value, and
    /// for Excel every filled cell of the first sheet (`lab.b2`).
    pub fn as_values(&self, prefix: &str) -> Values {
        let p = if prefix.is_empty() {
            String::new()
        } else {
            format!("{}.", key(prefix))
        };
        let mut v = Values::new();
        for (k, val) in &self.values {
            v.entry(format!("{p}{}", key(k.trim_end_matches(':'))))
                .or_insert_with(|| val.clone());
        }
        v
    }
    /// A short description: kind, pages or sheets, tables, values.
    pub fn summary(&self) -> String {
        let kind = match &self.detail {
            Some(d) => d.clone(),
            None => self.kind.map(|k| k.name()).unwrap_or("file").to_string(),
        };
        let mut s = format!("{}: {kind}", self.path.display());
        if let Some(p) = self.pages {
            s.push_str(&format!(", {p} page(s)"));
        }
        if !self.sheets.is_empty() {
            s.push_str(&format!(", sheets: {}", self.sheets.join(", ")));
        }
        s.push_str(&format!(
            ", {} table(s), {} labelled value(s)",
            self.tables.len(),
            self.values.len()
        ));
        if !self.placeholders.is_empty() {
            s.push_str(&format!(
                ", {} placeholder(s) not filled",
                self.placeholders.len()
            ));
        }
        s
    }
}

/// "Label: value" lines.
/// A text file's bytes as text: UTF-8 (a byte-order mark dropped), UTF-16 with or without its
/// mark (Excel's "Unicode Text" export), else Windows-1252, the code page older Windows programs
/// and Excel's plain CSV save in (it covers Latin-1). Never fails: every byte means something
/// in Windows-1252.
pub fn decode_text(bytes: &[u8]) -> std::borrow::Cow<'_, str> {
    use std::borrow::Cow;
    let utf16 = |b: &[u8], le: bool| -> Cow<'_, str> {
        let units: Vec<u16> = b
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| {
                if le {
                    u16::from_le_bytes([c[0], c[1]])
                } else {
                    u16::from_be_bytes([c[0], c[1]])
                }
            })
            .collect();
        Cow::Owned(String::from_utf16_lossy(&units))
    };
    if let Some(b) = bytes.strip_prefix(b"\xEF\xBB\xBF") {
        return String::from_utf8_lossy(b);
    }
    if let Some(b) = bytes.strip_prefix(b"\xFF\xFE") {
        return utf16(b, true);
    }
    if let Some(b) = bytes.strip_prefix(b"\xFE\xFF") {
        return utf16(b, false);
    }
    // UTF-16 with no mark: mostly ASCII letters, each with a zero byte beside it
    let head = &bytes[..bytes.len().min(400) & !1];
    if head.len() >= 4 {
        let zeros = |odd: usize| {
            head.iter()
                .skip(odd)
                .step_by(2)
                .filter(|&&b| b == 0)
                .count()
        };
        let half = head.len() / 2;
        if zeros(1) * 10 >= half * 7 && zeros(0) == 0 {
            return utf16(bytes, true);
        }
        if zeros(0) * 10 >= half * 7 && zeros(1) == 0 {
            return utf16(bytes, false);
        }
    }
    if let Ok(t) = std::str::from_utf8(bytes) {
        return Cow::Borrowed(t);
    }
    // Windows-1252: Latin-1, with printable characters in 0x80..0x9F
    const HIGH: [char; 32] = [
        '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8D}', 'Ž',
        '\u{8F}', '\u{90}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9D}',
        'ž', 'Ÿ',
    ];
    Cow::Owned(
        bytes
            .iter()
            .map(|&b| match b {
                0x80..=0x9F => HIGH[(b - 0x80) as usize],
                b => b as char,
            })
            .collect(),
    )
}

/// Labels already in a list of values, by [`key`]: adding checks in constant time, so a sheet
/// or document with tens of thousands of labels reads in linear time.
pub(crate) struct Labels(std::collections::HashSet<String>);

impl Labels {
    pub(crate) fn of(values: &[(String, String)]) -> Labels {
        Labels(values.iter().map(|(k, _)| key(k)).collect())
    }
    /// Add a value unless its label is there already; whether it was added.
    pub(crate) fn add(&mut self, out: &mut Vec<(String, String)>, k: &str, v: &str) -> bool {
        if self.0.insert(key(k)) {
            out.push((k.to_string(), v.to_string()));
            true
        } else {
            false
        }
    }
}

/// Two-cell rows of tables as (label, value), each label once.
pub(crate) fn label_rows(tables: &[Table], out: &mut Vec<(String, String)>) {
    let mut seen = Labels::of(out);
    for t in tables {
        for r in std::iter::once(&t.headers).chain(&t.rows) {
            if r.len() == 2 {
                let l = r[0].trim().trim_end_matches(':').trim();
                let v = r[1].trim();
                if !l.is_empty() && !v.is_empty() && l.chars().count() <= 40 {
                    seen.add(out, l, v);
                }
            }
        }
    }
}

fn label_lines(text: &str, out: &mut Vec<(String, String)>) {
    let mut seen = Labels::of(out);
    for line in text.lines() {
        if let Some((l, v)) = line.split_once(':') {
            let l = l.trim();
            let v = v.trim();
            if !l.is_empty()
                && !v.is_empty()
                && l.chars().count() <= 40
                && l.split_whitespace().count() <= 5
                && !l.contains("http")
            {
                seen.add(out, l, v);
            }
        }
    }
}

/// Read a file of any kind this knows.
pub fn open(path: impl AsRef<Path>) -> Result<Content> {
    let path = path.as_ref();
    Kind::of(path)?;
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let kind = Kind::sniff(path, &bytes)?;
    read_bytes(path, kind, &bytes).with_context(|| format!("reading {}", path.display()))
}

/// Read a file's bytes as the given kind; `path` only names it.
pub fn read_bytes(path: &Path, kind: Kind, bytes: &[u8]) -> Result<Content> {
    let mut c = Content {
        path: path.to_path_buf(),
        kind: Some(kind),
        ..Default::default()
    };
    let name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("file")
        .to_string();
    match kind {
        Kind::Word => {
            let d = docx::Document::read(bytes)?;
            c.text = d.text();
            c.tables = d.tables();
            c.values = d.values();
            c.placeholders = d.placeholders();
        }
        Kind::Excel => {
            let wb = xlsx::Workbook::read(bytes)?;
            c.sheets = wb.sheet_names();
            let mut text = String::new();
            for name in &c.sheets {
                let s = wb.sheet(name)?;
                let t = s.table();
                // every cell, row by row: also what sits outside the sheet's table (a title
                // above it, notes below a blank row)
                let mut row = None;
                for (&(r, _), cell) in &s.cells {
                    let v = cell.text();
                    if v.is_empty() {
                        continue;
                    }
                    match row {
                        Some(x) if x == r => text.push('\t'),
                        Some(_) => text.push('\n'),
                        None => {}
                    }
                    row = Some(r);
                    text.push_str(&v);
                }
                if row.is_some() {
                    text.push('\n');
                }
                // labels (the first sheet's first, then the others'), and every cell by its
                // ref: `B2` on the first sheet, `Notes!B2` on another
                let first = c.tables.is_empty();
                let mut seen = Labels::of(&c.values);
                for (k, v) in s.labels() {
                    seen.add(&mut c.values, &k, &v);
                }
                // refs are unique already: no need to check them against each other
                c.values.reserve(s.cells.len());
                for ((r, col), cell) in &s.cells {
                    let at = xlsx::cell_ref(*r, *col);
                    let at = if first { at } else { format!("{name}!{at}") };
                    c.values.push((at, cell.text()));
                }
                c.tables.push(t);
            }
            c.text = text;
            // from the cells already read (not a second pass over every sheet)
            for (_, _, k) in placeholders(&c.text) {
                if !c.placeholders.contains(&k) {
                    c.placeholders.push(k);
                }
            }
        }
        Kind::Csv => {
            let text = decode_text(bytes).into_owned();
            c.tables = vec![csv::table(&text, &name)?];
            c.text = text;
        }
        Kind::Text => {
            c.text = decode_text(bytes).into_owned();
            label_lines(&c.text.clone(), &mut c.values);
            c.placeholders = placeholders(&c.text).into_iter().map(|p| p.2).collect();
        }
        Kind::Pdf => read_pdf(&mut c, bytes)?,
        Kind::Markdown => {
            let t = decode_text(bytes).into_owned();
            c.text = markdown::plain(&t);
            c.tables = markdown::tables(&t);
            c.values = markdown::values(&t);
            c.placeholders = markdown::placeholders(&t);
        }
        Kind::Json => {
            let t = decode_text(bytes).into_owned();
            let (text, tables, values, detail) = json::read(&t)?;
            (c.text, c.tables, c.values, c.detail) = (text, tables, values, detail);
            c.placeholders = placeholders(&t).into_iter().map(|p| p.2).collect();
        }
        Kind::Hl7 => {
            let t = decode_text(bytes).into_owned();
            let (text, tables, values, detail) = hl7::read(&t);
            (c.text, c.tables, c.values, c.detail) = (text, tables, values, detail);
            c.placeholders = placeholders(&t).into_iter().map(|p| p.2).collect();
        }
        Kind::Xml => {
            let (text, tables, values, detail) = xmldoc::read(bytes)?;
            (c.text, c.tables, c.values, c.detail) = (text, tables, values, detail);
            c.placeholders = placeholders(&decode_text(bytes))
                .into_iter()
                .map(|p| p.2)
                .collect();
        }
        Kind::Html => {
            let t = decode_text(bytes).into_owned();
            c.text = html::text(&t);
            c.tables = html::tables(&t);
            c.values = html::values(&t);
            c.placeholders = placeholders(&t).into_iter().map(|p| p.2).collect();
        }
    }
    Ok(c)
}

/// What is wrong with a file of a kind that has rules (JSON and FHIR, HL7 v2, XML and C-CDA);
/// for the others, whether it reads at all. Empty when it is fine.
pub fn validate(path: impl AsRef<Path>) -> Result<Vec<String>> {
    let path = path.as_ref();
    Kind::of(path)?;
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    Ok(match Kind::sniff(path, &bytes)? {
        Kind::Json => json::validate(&decode_text(&bytes)),
        Kind::Hl7 => hl7::validate(&decode_text(&bytes)),
        Kind::Xml => xmldoc::validate(&bytes),
        k => match read_bytes(path, k, &bytes) {
            Ok(_) => Vec::new(),
            Err(e) => vec![format!("{e:#}")],
        },
    })
}

#[cfg(feature = "pdf")]
fn read_pdf(c: &mut Content, bytes: &[u8]) -> Result<()> {
    let pdf = crate::pdf::read(bytes)?;
    c.pages = Some(pdf.pages);
    c.text = pdf.text();
    for (k, v) in crate::pdf::form_fields(bytes).unwrap_or_default() {
        if !v.is_empty() {
            c.values.push((k, v));
        }
    }
    let mut seen = Labels::of(&c.values);
    for p in pdf.pairs() {
        seen.add(&mut c.values, &p.label, &p.value);
    }
    c.tables = pdf
        .tables()
        .into_iter()
        .enumerate()
        .map(|(i, t)| Table {
            name: format!("Table {}", i + 1),
            headers: t.headers,
            rows: t.rows,
        })
        .collect();
    let scanned = pdf.looks_scanned();
    if !scanned.is_empty() {
        match crate::pdfimages::ocr_pages(bytes, &scanned) {
            Ok((texts, problems)) => {
                let read: Vec<u32> = texts.iter().map(|t| t.0).collect();
                for (_, t) in &texts {
                    c.text.push('\n');
                    c.text.push_str(t);
                }
                // "Label: value" lines the OCR read
                let ocr_text: String = texts
                    .iter()
                    .map(|t| t.1.as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                label_lines(&ocr_text, &mut c.values);
                if !read.is_empty() {
                    c.warnings.push(format!(
                        "page(s) {read:?} are scans, read by OCR: check names, dates and numbers against the paper"
                    ));
                }
                c.warnings.extend(problems);
            }
            Err(e) => c.warnings.push(format!(
                "page(s) {scanned:?} have no text (scanned?) and were not read: {e:#}"
            )),
        }
    }
    c.warnings.extend(pdf.warnings.iter().cloned());
    Ok(())
}

#[cfg(not(feature = "pdf"))]
fn read_pdf(_: &mut Content, _: &[u8]) -> Result<()> {
    bail!("this build has no PDF support (the `pdf` feature)")
}

/// Write a file, making its folder first.
pub fn write_file(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(dir) = path.parent()
        && !dir.as_os_str().is_empty()
    {
        std::fs::create_dir_all(dir).with_context(|| format!("making {}", dir.display()))?;
    }
    std::fs::write(path, bytes).with_context(|| format!("writing {}", path.display()))
}

/// A file name made safe from a value (`Example, Alice` stays; `a/b:c?` loses `/`, `:`, `?`).
pub fn safe_file_name(s: &str) -> String {
    let t: String = s
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    let t = t.trim().trim_end_matches('.').to_string();
    if t.is_empty() { "_".into() } else { t }
}

/// Fill a template (Word, Excel, or a PDF form) and save the result. `rows` repeat a Word
/// table row that holds `{{row.x}}` placeholders. Fails, naming them, when a placeholder has
/// no value; the output is not written then. The template itself is never changed.
pub fn fill_template(
    template: impl AsRef<Path>,
    output: impl AsRef<Path>,
    values: &Values,
    rows: &[Values],
) -> Result<FillReport> {
    let (t, o) = (template.as_ref(), output.as_ref());
    if same_file(t, o) {
        bail!(
            "the output {} is the template itself: save the filled copy under another name",
            o.display()
        );
    }
    let bytes =
        std::fs::read(t).with_context(|| format!("reading the template {}", t.display()))?;
    let (out, report) = fill_bytes(Kind::of(t)?, &bytes, values, rows)
        .with_context(|| format!("filling {}", t.display()))?;
    report.require_all()?;
    write_file(o, &out)?;
    Ok(report)
}

/// Fill a template's bytes; returns the new file and what was filled.
pub fn fill_bytes(
    kind: Kind,
    bytes: &[u8],
    values: &Values,
    rows: &[Values],
) -> Result<(Vec<u8>, FillReport)> {
    match kind {
        Kind::Word => {
            let mut d = docx::Document::read(bytes)?;
            let r = d.fill(values, rows)?;
            Ok((d.to_bytes()?, r))
        }
        Kind::Excel => {
            let mut wb = xlsx::Workbook::read(bytes)?;
            let r = wb.fill(values)?;
            Ok((wb.to_bytes()?, r))
        }
        Kind::Markdown => {
            let (t, r) = markdown::fill(&decode_text(bytes), values, rows);
            Ok((t.into_bytes(), r))
        }
        k if !rows.is_empty() => bail!(
            "a table row per data row works in Word and Markdown templates, not in a {}",
            k.name()
        ),
        Kind::Text | Kind::Csv => {
            let mut r = FillReport::default();
            let t = fill_text(&decode_text(bytes), values, &mut r);
            Ok((t.into_bytes(), r))
        }
        Kind::Json => {
            let (t, r) = json::fill(&decode_text(bytes), values)?;
            Ok((t.into_bytes(), r))
        }
        Kind::Hl7 => {
            let (t, r) = hl7::fill(&decode_text(bytes), values);
            Ok((t.into_bytes(), r))
        }
        Kind::Xml => {
            let (t, r) = xmldoc::fill(&decode_text(bytes), values)?;
            Ok((declare_utf8(t).into_bytes(), r))
        }
        Kind::Html => {
            let (t, r) = html::fill(&decode_text(bytes), values);
            Ok((declare_utf8(t).into_bytes(), r))
        }
        Kind::Pdf => pdf_fill(bytes, values),
    }
}

/// A filled file is written as UTF-8 whatever the template was in, so its XML declaration or
/// HTML `charset` must say UTF-8 too (a template saved as Latin-1 would otherwise be misread).
fn declare_utf8(mut t: String) -> String {
    let head_end = t.len().min(2048);
    let lower = t[..t.floor_char_boundary(head_end)].to_ascii_lowercase();
    let mut fix = |name: &str, start: usize| {
        if let Some(i) = lower[start..].find(name) {
            let at = start + i + name.len();
            let rest = &lower[at..];
            let skip = rest.len() - rest.trim_start_matches(['=', ' ', '"', '\'']).len();
            let len = rest[skip..]
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
                .unwrap_or(rest.len() - skip);
            if len > 0 && &rest[skip..skip + len] != "utf-8" {
                t.replace_range(at + skip..at + skip + len, "UTF-8");
            }
        }
    };
    if lower.trim_start_matches('\u{feff}').starts_with("<?xml") {
        let end = lower.find("?>").unwrap_or(0);
        if lower[..end].contains("encoding") {
            fix("encoding", 0);
        }
    } else if let Some(m) = lower.find("<meta") {
        fix("charset", m);
    }
    t
}

#[cfg(feature = "pdf")]
fn pdf_fill(bytes: &[u8], values: &Values) -> Result<(Vec<u8>, FillReport)> {
    let (out, filled, left) = crate::pdf::fill_form_fields(bytes, values)?;
    if filled.is_empty() {
        bail!(
            "no value matches any of the form's fields ({}): give values with those names",
            left.join(", ")
        );
    }
    Ok((
        out,
        FillReport {
            filled,
            left_empty: left,
            ..Default::default()
        },
    ))
}
#[cfg(not(feature = "pdf"))]
fn pdf_fill(_: &[u8], _: &Values) -> Result<(Vec<u8>, FillReport)> {
    bail!("this build has no PDF support (the `pdf` feature)")
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(x), Ok(y)) => x == y,
        _ => a == b,
    }
}

/// Change cells of a workbook (`B2` -> value) on a sheet (`""` for the first), saving to
/// `output` (the same path to change it in place).
pub fn set_cells(
    path: impl AsRef<Path>,
    sheet: &str,
    cells: &[(String, String)],
    output: impl AsRef<Path>,
) -> Result<()> {
    let p = path.as_ref();
    let mut wb = xlsx::Workbook::open(p)?;
    for (at, v) in cells {
        wb.set_cell(sheet, at, v)
            .with_context(|| format!("setting {at} in {}", p.display()))?;
    }
    wb.save(output.as_ref())
}

/// Replace text in a Word document (every place, also where Word split the words into pieces),
/// saving to `output`. Returns how many places changed; fails when there were none.
pub fn replace_in_document(
    path: impl AsRef<Path>,
    find: &str,
    with: &str,
    output: impl AsRef<Path>,
) -> Result<usize> {
    let p = path.as_ref();
    match Kind::of(p)? {
        Kind::Word => {}
        k => bail!(
            "replacing text works on Word documents; {} is a {}",
            p.display(),
            k.name()
        ),
    }
    let bytes = std::fs::read(p).with_context(|| format!("reading {}", p.display()))?;
    let mut d = docx::Document::read(&bytes)?;
    let n = d.replace(find, with)?;
    if n == 0 {
        bail!("{:?} is not in {}", find, p.display());
    }
    write_file(output.as_ref(), &d.to_bytes()?)?;
    Ok(n)
}

/// Save a table as a new file: .xlsx, .csv, or .docx (a document holding the table).
pub fn save_table(table: &Table, output: impl AsRef<Path>) -> Result<()> {
    let o = output.as_ref();
    let bytes = match Kind::of(o)? {
        Kind::Excel => xlsx::write_table(&table.name, &table.headers, &table.rows)?,
        Kind::Csv => {
            // Excel reads a CSV with no byte-order mark as Windows-1252: accents in names
            // would come out wrong, so a file with any is marked as UTF-8
            let t = csv::write(&table.headers, &table.rows);
            if t.is_ascii() {
                t.into_bytes()
            } else {
                [&b"\xEF\xBB\xBF"[..], t.as_bytes()].concat()
            }
        }
        Kind::Word => docx::write_table(&table.name, &table.headers, &table.rows)?,
        Kind::Markdown => {
            markdown::write_table(&table.name, &table.headers, &table.rows).into_bytes()
        }
        Kind::Html => html::write_table(&table.name, &table.headers, &table.rows).into_bytes(),
        Kind::Json => {
            // written by hand so the columns keep the table's order
            let mut out = String::from("[");
            for (n, r) in table.rows.iter().enumerate() {
                out.push_str(if n == 0 { "\n  {" } else { ",\n  {" });
                let mut first = true;
                for (i, h) in table.headers.iter().enumerate() {
                    if h.trim().is_empty() {
                        continue;
                    }
                    let v = json_value(r.get(i).map(String::as_str).unwrap_or(""));
                    out.push_str(if first { "\n    " } else { ",\n    " });
                    first = false;
                    out.push_str(&serde_json::to_string(h.trim())?);
                    out.push_str(": ");
                    out.push_str(&serde_json::to_string(&v)?);
                }
                out.push_str("\n  }");
            }
            out.push_str(if table.rows.is_empty() {
                "]\n"
            } else {
                "\n]\n"
            });
            out.into_bytes()
        }
        k => bail!(
            "a table can be saved as .xlsx, .csv, .docx, .md, .html or .json, not as a {}",
            k.name()
        ),
    };
    write_file(o, &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholders_and_keys() {
        let p = placeholders("Dear {{ Patient  Name }}, {x} {{}} {{lab.K}} {{a{b}} end");
        let keys: Vec<&str> = p.iter().map(|x| x.2.as_str()).collect();
        assert_eq!(keys, vec!["patient name", "lab.k"]);
        assert_eq!(key("Date_of birth"), "date of birth");
        let mut r = FillReport::default();
        let v = values([("Patient Name", "Example, Alice")]);
        assert_eq!(
            fill_text("Dear {{patient name}} {{nope}}", &v, &mut r),
            "Dear Example, Alice {{nope}}"
        );
        assert_eq!(r.missing, vec!["nope"]);
        assert!(
            r.require_all()
                .unwrap_err()
                .to_string()
                .contains("{{nope}}")
        );
        assert_eq!(
            safe_file_name("Example, Alice / 3:00?"),
            "Example, Alice _ 3_00_"
        );
    }

    #[test]
    fn tables_as_values_and_json() {
        let t = Table {
            name: "p".into(),
            headers: vec!["Name".into(), "MRN".into(), "Dose".into()],
            rows: vec![vec!["Alice".into(), "007".into(), "12.50".into()]],
        };
        assert_eq!(t.records()[0]["mrn"], "007");
        let j = &t.json_rows()[0];
        assert_eq!(j["MRN"], Json::String("007".into()));
        assert_eq!(j["Dose"].as_f64(), Some(12.5));
        assert_eq!(json_value("0.9"), Json::from(0.9));
        assert_eq!(json_value("412"), Json::from(412));
        assert_eq!(json_value("-3"), Json::from(-3));
        for code in [
            "007", "1E5", "12,000", "+1", "1.", ".5", "NaN", "inf", "1 2", "",
        ] {
            assert_eq!(json_value(code), Json::from(code), "{code:?} stays text");
        }
        assert_eq!(t.column_index("dose"), Some(2));
        assert!(
            Kind::of(Path::new("a.xls"))
                .unwrap_err()
                .to_string()
                .contains("old Office")
        );
        assert_eq!(Kind::of(Path::new("A.DOCX")).unwrap(), Kind::Word);
    }
}
