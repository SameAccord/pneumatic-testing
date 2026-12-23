//! PDF checks: read the text of a PDF with positions, find label/value pairs and simple tables,
//! compare them with the web page they came from, and run the format, sort and personal-data
//! checks on the PDF too. Also looks at the document properties (Author, Creator, Producer,
//! Title...) for personal data or internal details.
//!
//! Pure Rust (lopdf); behind the `pdf` feature, which is on by default.
//!
//! What it can and cannot read:
//!
//! - Text drawn with standard fonts, WinAnsi/MacRoman/Standard encodings, `Differences`
//!   arrays and fonts that carry a `ToUnicode` map (most PDFs from browsers, report tools and
//!   office suites). Fonts with neither (some embedded subset fonts) come out as wrong
//!   characters; the reader then notes it in `warnings`.
//! - Scanned PDFs are pictures of text: there is no text to read and OCR is out of scope.
//!   [`Pdf::looks_scanned`] says when a page has no text.
//! - Tables are found from positions: lines with two or more separate cells, starting at a
//!   header line. Merged cells, cells that wrap onto two lines and tables drawn as pictures are
//!   not understood. Word widths are estimated where the font has no width table, so two cells
//!   very close together can read as one.
//! - Password-protected PDFs are tried with an empty password only.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, bail};
use lopdf::content::Content;
use lopdf::{Dictionary, Document, Encoding, Object};
use serde::{Deserialize, Serialize};

use crate::format::{Cell, ColumnReport, Rules};
use crate::inventory::{Inventory, norm_label};
use crate::security::{Finding, Severity};
use crate::sensitive::Scanner;
use crate::sorting::SortReport;

pub use crate::pdfform::{fill_form as fill_form_fields, form_field_kinds, form_fields};

/// One run of text as drawn.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextItem {
    pub page: u32,
    /// left edge, points from the left of the page
    pub x: f64,
    /// baseline, points from the bottom of the page
    pub y: f64,
    /// estimated width in points
    pub w: f64,
    pub size: f64,
    pub text: String,
}

/// A line of text: cells left to right.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Line {
    pub page: u32,
    pub y: f64,
    pub cells: Vec<TextItem>,
}

impl Line {
    pub fn text(&self) -> String {
        self.cells
            .iter()
            .map(|c| c.text.as_str())
            .collect::<Vec<_>>()
            .join("  ")
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PdfPair {
    pub page: u32,
    pub label: String,
    pub value: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PdfTable {
    pub page: u32,
    pub headers: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

impl PdfTable {
    /// Index of a header (case-insensitive; exact, then contains).
    pub fn column_index(&self, header: &str) -> Option<usize> {
        if let Ok(n) = header.trim().parse::<usize>() {
            return (n >= 1 && n <= self.headers.len()).then(|| n - 1);
        }
        let want = norm_label(header.trim_matches('"'));
        self.headers
            .iter()
            .position(|h| norm_label(h) == want)
            .or_else(|| {
                self.headers
                    .iter()
                    .position(|h| norm_label(h).contains(&want))
            })
    }
    /// A column as cells (rows numbered from 1), for the format and sort checks.
    pub fn column(&self, header: &str) -> Option<Vec<Cell>> {
        let i = self.column_index(header)?;
        Some(
            self.rows
                .iter()
                .enumerate()
                .map(|(r, row)| Cell {
                    row: r + 1,
                    raw: row.get(i).cloned().unwrap_or_default(),
                    loc: format!(
                        "page {} table row {} column {}",
                        self.page,
                        r + 1,
                        self.headers[i]
                    ),
                    field: false,
                })
                .collect(),
        )
    }
}

/// The readable content of a PDF.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Pdf {
    pub pages: u32,
    pub items: Vec<TextItem>,
    /// document properties: Title, Author, Subject, Keywords, Creator, Producer, dates
    pub info: BTreeMap<String, String>,
    pub encrypted: bool,
    pub warnings: Vec<String>,
}

// ---------------------------------------------------------------------------------------------
// reading

type M = [f64; 6];
/// Most one page's drawing commands may unpack to. A few KB in the file can claim far more.
const MAX_PAGE_CONTENT: usize = 256 * 1024 * 1024;

const ID: M = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

fn mul(a: &M, b: &M) -> M {
    [
        a[0] * b[0] + a[1] * b[2],
        a[0] * b[1] + a[1] * b[3],
        a[2] * b[0] + a[3] * b[2],
        a[2] * b[1] + a[3] * b[3],
        a[4] * b[0] + a[5] * b[2] + b[4],
        a[4] * b[1] + a[5] * b[3] + b[5],
    ]
}

fn num(o: &Object) -> f64 {
    match o {
        Object::Integer(i) => *i as f64,
        Object::Real(r) => *r,
        _ => 0.0,
    }
}

struct FontInfo<'a> {
    enc: Option<Encoding<'a>>,
    first: i64,
    widths: Vec<f64>,
    two_byte: bool,
}

fn font_info<'a>(doc: &'a Document, d: &'a Dictionary) -> FontInfo<'a> {
    let enc = d.get_font_encoding(doc).ok();
    let first = d.get(b"FirstChar").map(num).unwrap_or(0.0) as i64;
    let widths = d
        .get_deref(b"Widths", doc)
        .ok()
        .and_then(|w| w.as_array().ok())
        .map(|a| {
            a.iter()
                .map(|o| doc.dereference(o).map(|(_, o)| num(o)).unwrap_or(0.0))
                .collect()
        })
        .unwrap_or_default();
    let two_byte =
        d.get(b"Subtype").ok().and_then(|s| s.as_name().ok()) == Some(b"Type0".as_slice());
    FontInfo {
        enc,
        first,
        widths,
        two_byte,
    }
}

#[derive(Clone)]
struct State {
    ctm: M,
    font: Vec<u8>,
    size: f64,
    leading: f64,
    char_sp: f64,
    word_sp: f64,
    hscale: f64,
    rise: f64,
}

/// Read a PDF from bytes.
pub fn read(bytes: &[u8]) -> Result<Pdf> {
    if !bytes.starts_with(b"%PDF")
        && !bytes[..bytes.len().min(1024)]
            .windows(4)
            .any(|w| w == b"%PDF")
    {
        bail!("not a PDF (no %PDF header)");
    }
    let mut doc = Document::load_mem(bytes).context("reading the PDF")?;
    let encrypted = doc.is_encrypted();
    if encrypted && doc.decrypt("").is_err() {
        bail!("the PDF is password-protected");
    }
    let mut pdf = Pdf {
        encrypted,
        ..Default::default()
    };
    pdf.info = info(&doc);
    let pages = doc.get_pages();
    pdf.pages = pages.len() as u32;
    let mut undecoded = BTreeSet::new();
    for (&page_no, &page_id) in &pages {
        let fonts = doc.get_page_fonts(page_id).unwrap_or_default();
        let finfo: BTreeMap<Vec<u8>, FontInfo> = fonts
            .iter()
            .map(|(k, d)| (k.clone(), font_info(&doc, d)))
            .collect();
        let data = match doc.get_page_content_with_limit(page_id, MAX_PAGE_CONTENT) {
            Ok(d) => d,
            Err(e) => {
                pdf.warnings.push(format!(
                    "page {page_no}: could not unpack its content ({e})"
                ));
                continue;
            }
        };
        let content = match Content::decode(&data) {
            Ok(c) => c,
            Err(e) => {
                pdf.warnings
                    .push(format!("page {page_no}: could not read its content ({e})"));
                continue;
            }
        };
        let mut st = State {
            ctm: ID,
            font: Vec::new(),
            size: 12.0,
            leading: 0.0,
            char_sp: 0.0,
            word_sp: 0.0,
            hscale: 1.0,
            rise: 0.0,
        };
        let mut stack: Vec<State> = Vec::new();
        let (mut tm, mut tlm) = (ID, ID);
        let mut pending_space = false;
        for op in &content.operations {
            let a = &op.operands;
            let f = |i: usize| a.get(i).map(num).unwrap_or(0.0);
            match op.operator.as_str() {
                "q" => stack.push(st.clone()),
                "Q" => {
                    if let Some(s) = stack.pop() {
                        st = s;
                    }
                }
                "cm" => st.ctm = mul(&[f(0), f(1), f(2), f(3), f(4), f(5)], &st.ctm),
                "BT" => {
                    tm = ID;
                    tlm = ID;
                }
                "Tf" => {
                    st.font = a
                        .first()
                        .and_then(|o| o.as_name().ok())
                        .unwrap_or_default()
                        .to_vec();
                    st.size = f(1);
                }
                "TL" => st.leading = f(0),
                "Tc" => st.char_sp = f(0),
                "Tw" => st.word_sp = f(0),
                "Tz" => st.hscale = f(0) / 100.0,
                "Ts" => st.rise = f(0),
                "Td" | "TD" => {
                    if op.operator == "TD" {
                        st.leading = -f(1);
                    }
                    tlm = mul(&[1.0, 0.0, 0.0, 1.0, f(0), f(1)], &tlm);
                    tm = tlm;
                    pending_space = false;
                }
                "Tm" => {
                    tlm = [f(0), f(1), f(2), f(3), f(4), f(5)];
                    tm = tlm;
                    pending_space = false;
                }
                "T*" => {
                    tlm = mul(&[1.0, 0.0, 0.0, 1.0, 0.0, -st.leading], &tlm);
                    tm = tlm;
                }
                "Tj" | "'" | "\"" | "TJ" => {
                    if op.operator == "'" || op.operator == "\"" {
                        if op.operator == "\"" {
                            st.word_sp = f(0);
                            st.char_sp = f(1);
                        }
                        tlm = mul(&[1.0, 0.0, 0.0, 1.0, 0.0, -st.leading], &tlm);
                        tm = tlm;
                    }
                    let parts: Vec<&Object> = match op.operator.as_str() {
                        "TJ" => a
                            .first()
                            .and_then(|o| o.as_array().ok())
                            .map(|v| v.iter().collect())
                            .unwrap_or_default(),
                        "\"" => a.get(2).into_iter().collect(),
                        _ => a.first().into_iter().collect(),
                    };
                    let fi = finfo.get(&st.font);
                    for p in parts {
                        match p {
                            Object::String(bytes, _) => {
                                let text = match fi.and_then(|fi| fi.enc.as_ref()) {
                                    Some(enc) => enc.bytes_to_string(bytes).unwrap_or_else(|_| {
                                        undecoded
                                            .insert(String::from_utf8_lossy(&st.font).into_owned());
                                        bytes.iter().map(|b| *b as char).collect()
                                    }),
                                    None => {
                                        undecoded
                                            .insert(String::from_utf8_lossy(&st.font).into_owned());
                                        bytes.iter().map(|b| *b as char).collect()
                                    }
                                };
                                // advance in text space
                                let mut tx = 0.0;
                                match fi {
                                    Some(fi) if !fi.widths.is_empty() && !fi.two_byte => {
                                        for b in bytes.iter() {
                                            let w = fi
                                                .widths
                                                .get((*b as i64).saturating_sub(fi.first).max(0)
                                                    as usize)
                                                .copied()
                                                .unwrap_or(500.0);
                                            tx += (w / 1000.0 * st.size
                                                + st.char_sp
                                                + if *b == 32 { st.word_sp } else { 0.0 })
                                                * st.hscale;
                                        }
                                    }
                                    _ => {
                                        for ch in text.chars() {
                                            tx += (0.5 * st.size
                                                + st.char_sp
                                                + if ch == ' ' { st.word_sp } else { 0.0 })
                                                * st.hscale;
                                        }
                                    }
                                }
                                let trm = mul(
                                    &[st.size * st.hscale, 0.0, 0.0, st.size, 0.0, st.rise],
                                    &mul(&tm, &st.ctm),
                                );
                                let m = mul(&tm, &st.ctm);
                                let size = (trm[2] * trm[2] + trm[3] * trm[3]).sqrt();
                                let w = tx * (m[0] * m[0] + m[1] * m[1]).sqrt();
                                let mut text = text;
                                if pending_space && !text.starts_with(' ') {
                                    text.insert(0, ' ');
                                }
                                pending_space = false;
                                if !text.is_empty() {
                                    pdf.items.push(TextItem {
                                        page: page_no,
                                        x: trm[4],
                                        y: trm[5],
                                        w,
                                        size: if size > 0.0 { size } else { st.size },
                                        text,
                                    });
                                }
                                tm = mul(&[1.0, 0.0, 0.0, 1.0, tx, 0.0], &tm);
                            }
                            other => {
                                let n = num(other);
                                let tx = -n / 1000.0 * st.size * st.hscale;
                                tm = mul(&[1.0, 0.0, 0.0, 1.0, tx, 0.0], &tm);
                                // a big negative kern is how many writers put a space
                                if n < -200.0 {
                                    pending_space = true;
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
    if !undecoded.is_empty() {
        pdf.warnings.push(format!(
            "fonts without a readable encoding ({}): their text may come out as wrong characters",
            undecoded.into_iter().collect::<Vec<_>>().join(", ")
        ));
    }
    if pdf.pages > 0 && pdf.items.is_empty() {
        pdf.warnings
            .push("no text found: the PDF may be scanned pictures (OCR is not supported)".into());
    }
    Ok(pdf)
}

/// Read a PDF file.
pub fn read_file(path: &std::path::Path) -> Result<Pdf> {
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    read(&bytes).with_context(|| path.display().to_string())
}

fn info(doc: &Document) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Ok(obj) = doc.trailer.get(b"Info") else {
        return out;
    };
    let Ok((_, obj)) = doc.dereference(obj) else {
        return out;
    };
    let Ok(d) = obj.as_dict() else { return out };
    for (k, v) in d.iter() {
        let v = doc.dereference(v).map(|(_, o)| o).unwrap_or(v);
        if let Ok(s) = lopdf::decode_text_string(v) {
            let s = s.trim().to_string();
            if !s.is_empty() {
                out.insert(String::from_utf8_lossy(k).into_owned(), s);
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------
// structure

impl Pdf {
    /// Lines of text, top to bottom per page; runs close together are joined into one cell.
    pub fn lines(&self) -> Vec<Line> {
        let mut items = self.items.clone();
        items.sort_by(|a, b| {
            a.page
                .cmp(&b.page)
                .then(b.y.total_cmp(&a.y))
                .then(a.x.total_cmp(&b.x))
        });
        let mut lines: Vec<Line> = Vec::new();
        for it in items {
            let tol = (it.size * 0.4).max(1.0);
            match lines.last_mut() {
                Some(l) if l.page == it.page && (l.y - it.y).abs() <= tol => l.cells.push(it),
                _ => lines.push(Line {
                    page: it.page,
                    y: it.y,
                    cells: vec![it],
                }),
            }
        }
        for l in &mut lines {
            l.cells.sort_by(|a, b| a.x.total_cmp(&b.x));
            let mut merged: Vec<TextItem> = Vec::new();
            for c in l.cells.drain(..) {
                match merged.last_mut() {
                    Some(p) => {
                        let gap = c.x - (p.x + p.w);
                        let size = p.size.max(c.size);
                        if gap < size * 0.12 {
                            p.text.push_str(&c.text);
                            p.w = (c.x + c.w) - p.x;
                        } else if gap < size * 1.2 {
                            if !p.text.ends_with(' ') && !c.text.starts_with(' ') {
                                p.text.push(' ');
                            }
                            p.text.push_str(&c.text);
                            p.w = (c.x + c.w) - p.x;
                        } else {
                            merged.push(c);
                        }
                    }
                    None => merged.push(c),
                }
            }
            // runs that only held spaces were glue
            merged.retain(|c| !c.text.trim().is_empty() || c.text.chars().any(|ch| ch != ' '));
            l.cells = merged;
        }
        lines.retain(|l| !l.cells.is_empty());
        lines
    }

    /// All text, one line per line, cells separated by two spaces.
    pub fn text(&self) -> String {
        let mut s = String::new();
        let mut page = 0;
        for l in self.lines() {
            if l.page != page && page != 0 {
                s.push('\u{c}');
            }
            page = l.page;
            s.push_str(&l.text());
            s.push('\n');
        }
        s
    }

    /// Pages with no text at all (scanned pictures, or blank).
    pub fn looks_scanned(&self) -> Vec<u32> {
        let with: BTreeSet<u32> = self.items.iter().map(|i| i.page).collect();
        (1..=self.pages).filter(|p| !with.contains(p)).collect()
    }

    /// Label/value pairs: a cell ending in `:` followed by another cell on the line, or a cell
    /// like `Label: value`. Cells inside tables are not pairs.
    pub fn pairs(&self) -> Vec<PdfPair> {
        let lines = self.lines();
        let in_table = self.table_lines(&lines);
        let mut out = Vec::new();
        for (i, l) in lines.iter().enumerate() {
            if in_table.contains(&i) {
                continue;
            }
            let mut j = 0;
            while j < l.cells.len() {
                let t = l.cells[j].text.trim();
                if let Some(label) = t.strip_suffix(':')
                    && j + 1 < l.cells.len()
                    && !label.is_empty()
                {
                    out.push(PdfPair {
                        page: l.page,
                        label: label.trim().to_string(),
                        value: l.cells[j + 1].text.clone(),
                    });
                    j += 2;
                    continue;
                }
                if let Some((label, value)) = t.split_once(": ")
                    && !label.is_empty()
                    && label.len() <= 60
                {
                    // keep the value exactly as drawn after ": "
                    let raw = &l.cells[j].text;
                    let start = raw.find(": ").map(|p| p + 2).unwrap_or(0);
                    out.push(PdfPair {
                        page: l.page,
                        label: label.trim().to_string(),
                        value: raw[start..].to_string(),
                    });
                    let _ = value;
                }
                j += 1;
            }
        }
        out
    }

    /// Value of a label (first match; labels compare ignoring case and punctuation).
    pub fn value(&self, label: &str) -> Option<String> {
        let want = norm_label(label);
        let pairs = self.pairs();
        pairs
            .iter()
            .find(|p| norm_label(&p.label) == want)
            .or_else(|| pairs.iter().find(|p| norm_label(&p.label).contains(&want)))
            .map(|p| p.value.clone())
    }

    fn table_lines(&self, lines: &[Line]) -> BTreeSet<usize> {
        self.find_tables(lines)
            .into_iter()
            .flat_map(|(_, idx)| idx)
            .collect()
    }

    fn find_tables(&self, lines: &[Line]) -> Vec<(PdfTable, Vec<usize>)> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < lines.len() {
            let h = &lines[i];
            // a header: 2+ cells, none of them a "Label:" cell
            if h.cells.len() < 2 || h.cells.iter().any(|c| c.text.trim().ends_with(':')) {
                i += 1;
                continue;
            }
            let cols: Vec<(f64, f64)> = h.cells.iter().map(|c| (c.x, c.x + c.w)).collect();
            let mut rows = Vec::new();
            let mut idx = vec![i];
            let mut prev_y = h.y;
            let mut gap = None::<f64>;
            let mut j = i + 1;
            while j < lines.len() {
                let l = &lines[j];
                let dy = prev_y - l.y;
                if l.page != h.page
                    || l.cells.len() < 2
                    || l.cells.len() > cols.len()
                    || l.cells.iter().any(|c| c.text.trim().ends_with(':'))
                {
                    break;
                }
                if let Some(g) = gap
                    && dy > g * 1.8
                {
                    break;
                }
                gap.get_or_insert(dy);
                let mut row = vec![String::new(); cols.len()];
                let mut ok = true;
                for c in &l.cells {
                    let (cx0, cx1) = (c.x, c.x + c.w);
                    let best = cols
                        .iter()
                        .enumerate()
                        .map(|(k, (x0, x1))| {
                            let ov = cx1.min(*x1) - cx0.max(*x0);
                            let dist = ((cx0 + cx1) / 2.0 - (x0 + x1) / 2.0).abs();
                            (k, ov, dist)
                        })
                        .max_by(|a, b| a.1.total_cmp(&b.1).then(b.2.total_cmp(&a.2)))
                        .map(|t| t.0);
                    match best {
                        Some(k) if row[k].is_empty() => row[k] = c.text.clone(),
                        _ => ok = false,
                    }
                }
                if !ok {
                    break;
                }
                rows.push(row);
                idx.push(j);
                prev_y = l.y;
                j += 1;
            }
            if rows.is_empty() {
                i += 1;
                continue;
            }
            out.push((
                PdfTable {
                    page: h.page,
                    headers: h.cells.iter().map(|c| c.text.trim().to_string()).collect(),
                    rows,
                },
                idx,
            ));
            i = j;
        }
        out
    }

    /// Simple tables: a header line of 2+ cells and the lines under it with cells that line up.
    pub fn tables(&self) -> Vec<PdfTable> {
        self.find_tables(&self.lines())
            .into_iter()
            .map(|(t, _)| t)
            .collect()
    }

    /// A table column by header (the first table that has it).
    pub fn column(&self, header: &str) -> Option<Vec<Cell>> {
        self.tables().iter().find_map(|t| t.column(header))
    }

    /// Does the text contain this (whitespace collapsed, case-insensitive)?
    pub fn contains_text(&self, needle: &str) -> bool {
        let norm = |s: &str| {
            s.split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_lowercase()
        };
        let hay = norm(&self.text().replace("  ", " "));
        hay.contains(&norm(needle))
    }
}

// ---------------------------------------------------------------------------------------------
// compare with the page

fn yes() -> bool {
    true
}

/// How to compare PDF values with page values.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompareOptions {
    /// case-insensitive; default true
    #[serde(default = "yes")]
    pub ignore_case: bool,
    /// collapse runs of spaces and trim; default true
    #[serde(default = "yes")]
    pub collapse_whitespace: bool,
    /// `12.7` equals `12.70` and `$1,200.00` equals `1200`; default false, so a format
    /// difference between the PDF and the page is reported (as a format difference)
    #[serde(default)]
    pub numbers_by_value: bool,
    /// `2025-03-07` equals `03/07/2025`; default false
    #[serde(default)]
    pub dates_by_value: bool,
    /// labels or table headers to skip
    #[serde(default)]
    pub ignore: Vec<String>,
    /// labels on the page but not in the PDF (and the other way) count as differences
    #[serde(default)]
    pub strict: bool,
}

impl Default for CompareOptions {
    fn default() -> Self {
        Self {
            ignore_case: true,
            collapse_whitespace: true,
            numbers_by_value: false,
            dates_by_value: false,
            ignore: Vec::new(),
            strict: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PdfDiff {
    /// `value`, `format`, `missing-in-pdf`, `missing-on-page`, `row-count`
    pub kind: String,
    /// label, or `table Amount row 3`
    pub at: String,
    pub page_value: Option<String>,
    pub pdf_value: Option<String>,
    /// PDF page number
    pub pdf_page: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PdfCompare {
    pub matched: usize,
    pub diffs: Vec<PdfDiff>,
    /// labels found on one side only (differences only with `strict`)
    pub only_on_page: Vec<String>,
    pub only_in_pdf: Vec<String>,
    pub tables_compared: usize,
}

impl PdfCompare {
    pub fn ok(&self) -> bool {
        self.diffs.is_empty()
    }
    pub fn summary(&self, max: usize) -> String {
        let mut s = format!(
            "PDF vs page: {} matched, {} difference{}",
            self.matched,
            self.diffs.len(),
            if self.diffs.len() == 1 { "" } else { "s" }
        );
        for d in self.diffs.iter().take(max) {
            let what = match d.kind.as_str() {
                "format" => "same value, written differently",
                "value" => "different value",
                "missing-in-pdf" => "not in the PDF",
                "missing-on-page" => "not on the page",
                "row-count" => "different number of rows",
                _ => "",
            };
            s.push_str(&format!(
                "\n  {}: {what} (page {:?}, PDF {:?}{})",
                d.at,
                d.page_value.as_deref().unwrap_or("-"),
                d.pdf_value.as_deref().unwrap_or("-"),
                d.pdf_page
                    .map(|p| format!(" on PDF page {p}"))
                    .unwrap_or_default()
            ));
        }
        if self.diffs.len() > max {
            s.push_str(&format!("\n  ... and {} more", self.diffs.len() - max));
        }
        s
    }
}

fn norm(o: &CompareOptions, s: &str) -> String {
    let s = if o.collapse_whitespace {
        s.split(|c: char| c.is_whitespace() || c == '\u{200b}')
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    } else {
        s.to_string()
    };
    if o.ignore_case { s.to_lowercase() } else { s }
}

const DATE_FORMATS: [&str; 6] = [
    "MM/DD/YYYY",
    "M/D/YYYY",
    "YYYY-MM-DD",
    "MM-DD-YYYY",
    "DD-MMM-YYYY",
    "MMM D, YYYY",
];

fn as_date(s: &str) -> Option<(i64, u32, u32)> {
    DATE_FORMATS
        .iter()
        .find_map(|f| crate::format::parse_date_parts(f, s).map(|(y, m, d, ..)| (y, m, d)))
}

/// `None` when equal; else `format` (same value written differently) or `value`.
fn differ(o: &CompareOptions, page: &str, pdf: &str) -> Option<&'static str> {
    let (a, b) = (norm(o, page), norm(o, pdf));
    if a == b {
        return None;
    }
    if let (Some(x), Some(y)) = (as_date(&a), as_date(&b)) {
        return if x == y {
            if o.dates_by_value {
                None
            } else {
                Some("format")
            }
        } else {
            Some("value")
        };
    }
    match crate::format::compare_values(&a, &b) {
        crate::format::Compare::Same => None,
        crate::format::Compare::SameNumberDifferentFormat if o.numbers_by_value => None,
        crate::format::Compare::SameNumberDifferentFormat => Some("format"),
        _ => {
            // only whitespace inside differs and whitespace is not collapsed: still a format issue
            let squash = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>();
            if squash(&a) == squash(&b) {
                Some("format")
            } else {
                Some("value")
            }
        }
    }
}

/// Compare a PDF with a page inventory: label/value pairs by label, and each PDF table with the
/// page table whose headers match best (rows by position, cells by header).
pub fn compare_with_page(pdf: &Pdf, page: &Inventory, o: &CompareOptions) -> PdfCompare {
    let skip: BTreeSet<String> = o.ignore.iter().map(|s| norm_label(s)).collect();
    let mut out = PdfCompare::default();
    let page_vals: Vec<(String, String, String)> = page
        .values()
        .into_iter()
        .map(|(k, v)| (norm_label(&k), k, v))
        .filter(|(n, ..)| !skip.contains(n))
        .collect();
    let pdf_pairs: Vec<PdfPair> = pdf
        .pairs()
        .into_iter()
        .filter(|p| !skip.contains(&norm_label(&p.label)))
        .collect();
    let mut used_page = BTreeSet::new();
    for p in &pdf_pairs {
        let n = norm_label(&p.label);
        let found = page_vals
            .iter()
            .enumerate()
            .find(|(i, (k, ..))| *k == n && !used_page.contains(i))
            .or_else(|| {
                page_vals.iter().enumerate().find(|(i, (k, ..))| {
                    !used_page.contains(i)
                        && k.len() >= 3
                        && n.len() >= 3
                        && (k.contains(&n) || n.contains(k.as_str()))
                })
            });
        match found {
            Some((i, (_, label, v))) => {
                used_page.insert(i);
                match differ(o, v, &p.value) {
                    None => out.matched += 1,
                    Some(kind) => out.diffs.push(PdfDiff {
                        kind: kind.into(),
                        at: label.clone(),
                        page_value: Some(v.clone()),
                        pdf_value: Some(p.value.clone()),
                        pdf_page: Some(p.page),
                    }),
                }
            }
            None => out.only_in_pdf.push(p.label.clone()),
        }
    }
    for (i, (_, label, _)) in page_vals.iter().enumerate() {
        if !used_page.contains(&i) {
            out.only_on_page.push(label.clone());
        }
    }
    if o.strict {
        for l in &out.only_in_pdf {
            out.diffs.push(PdfDiff {
                kind: "missing-on-page".into(),
                at: l.clone(),
                page_value: None,
                pdf_value: pdf_pairs
                    .iter()
                    .find(|p| &p.label == l)
                    .map(|p| p.value.clone()),
                pdf_page: pdf_pairs.iter().find(|p| &p.label == l).map(|p| p.page),
            });
        }
        for l in &out.only_on_page {
            out.diffs.push(PdfDiff {
                kind: "missing-in-pdf".into(),
                at: l.clone(),
                page_value: page_vals
                    .iter()
                    .find(|(_, k, _)| k == l)
                    .map(|(.., v)| v.clone()),
                pdf_value: None,
                pdf_page: None,
            });
        }
    }
    // tables
    let mut used_tables = BTreeSet::new();
    for t in pdf.tables() {
        let theads: Vec<String> = t.headers.iter().map(|h| norm_label(h)).collect();
        let best = page
            .tables
            .iter()
            .enumerate()
            .filter(|(i, _)| !used_tables.contains(i))
            .map(|(i, pt)| {
                (
                    i,
                    pt.headers
                        .iter()
                        .filter(|h| theads.contains(&norm_label(h)))
                        .count(),
                )
            })
            .max_by_key(|(_, n)| *n)
            .filter(|(_, n)| *n >= 1);
        let Some((pi, _)) = best else { continue };
        used_tables.insert(pi);
        out.tables_compared += 1;
        let pt = &page.tables[pi];
        if pt.rows.len() != t.rows.len() {
            out.diffs.push(PdfDiff {
                kind: "row-count".into(),
                at: format!("table {}", t.headers.join(" | ")),
                page_value: Some(pt.rows.len().to_string()),
                pdf_value: Some(t.rows.len().to_string()),
                pdf_page: Some(t.page),
            });
        }
        for (ci, h) in t.headers.iter().enumerate() {
            let nh = norm_label(h);
            if skip.contains(&nh) {
                continue;
            }
            let Some(pci) = pt.headers.iter().position(|x| norm_label(x) == nh) else {
                continue;
            };
            for (r, row) in t.rows.iter().enumerate() {
                let Some(prow) = pt.rows.get(r) else { break };
                let (pv, dv) = (
                    prow.get(pci).map(String::as_str).unwrap_or(""),
                    row.get(ci).map(String::as_str).unwrap_or(""),
                );
                match differ(o, pv, dv) {
                    None => out.matched += 1,
                    Some(kind) => out.diffs.push(PdfDiff {
                        kind: kind.into(),
                        at: format!("table column {h} row {}", r + 1),
                        page_value: Some(pv.to_string()),
                        pdf_value: Some(dv.to_string()),
                        pdf_page: Some(t.page),
                    }),
                }
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------
// scans

/// Personal data in the PDF text, masked, with page and line.
pub fn sensitive_findings(pdf: &Pdf, scanner: &Scanner, name: &str) -> Vec<Finding> {
    let mut out = Vec::new();
    for (i, l) in pdf.lines().iter().enumerate() {
        let text = l.text();
        for (pattern, masked, sev) in scanner.find(&text, "") {
            out.push(Finding {
                id: format!("pdf.sensitive.{pattern}"),
                severity: sev,
                title: format!("{pattern} in the PDF"),
                detail: "Personal data printed in the PDF. Expected if the document is meant to show it; check it is needed and that the download is protected.".into(),
                evidence: format!("{masked} on page {} line {}", l.page, i + 1),
                url: name.into(),
            });
        }
    }
    out
}

fn internal_detail(v: &str) -> Option<&'static str> {
    let l = v.to_ascii_lowercase();
    if v.contains(":\\")
        || v.starts_with("\\\\")
        || l.contains("/home/")
        || l.contains("/users/")
        || l.contains("c:/")
    {
        Some("a file path")
    } else if l.contains(".local")
        || l.contains(".internal")
        || l.contains(".corp")
        || l.contains(".lan")
    {
        Some("an internal host name")
    } else {
        None
    }
}

/// Document properties: personal data, a person's name in Author, file paths or internal
/// host names, and software versions in Creator/Producer.
pub fn metadata_findings(pdf: &Pdf, scanner: &Scanner, name: &str) -> Vec<Finding> {
    let mut out = Vec::new();
    for (k, v) in &pdf.info {
        if matches!(k.as_str(), "CreationDate" | "ModDate" | "Trapped") {
            continue;
        }
        let hits = scanner.find(v, k);
        if !hits.is_empty() {
            out.push(Finding {
                id: "pdf.meta.sensitive".into(),
                severity: Severity::High,
                title: format!("Personal data in the PDF's {k} property"),
                detail: "Document properties travel with the file and show in viewers and search indexes. Set them from neutral text.".into(),
                evidence: hits.iter().map(|(n, m, _)| format!("{n} {m}")).collect::<Vec<_>>().join(", "),
                url: name.into(),
            });
            continue;
        }
        if let Some(what) = internal_detail(v) {
            out.push(Finding {
                id: "pdf.meta.internal".into(),
                severity: Severity::Low,
                title: format!("The PDF's {k} property holds {what}"),
                detail: "Internal paths and host names in document properties tell readers about the systems that made the file.".into(),
                evidence: format!("{k}: {}", crate::sensitive::mask_by_key(v)),
                url: name.into(),
            });
            continue;
        }
        if k == "Author" {
            out.push(Finding {
                id: "pdf.meta.author".into(),
                severity: Severity::Info,
                title: "The PDF names an author".into(),
                detail: "Generated documents often carry the account or person that produced them. Check it is meant to be there.".into(),
                evidence: format!("Author: {}", crate::sensitive::mask_by_key(v)),
                url: name.into(),
            });
        }
        if matches!(k.as_str(), "Creator" | "Producer")
            && v.chars().any(|c| c.is_ascii_digit())
            && v.contains('.')
        {
            out.push(Finding {
                id: "pdf.meta.software".into(),
                severity: Severity::Info,
                title: format!("The PDF's {k} names software and its version"),
                detail: "Version numbers help an attacker look up known problems. Usually low risk; remove if policy asks.".into(),
                evidence: format!("{k}: {v}"),
                url: name.into(),
            });
        }
    }
    out
}

/// Run a rules file (format and sort rules with `column` or `label` targets) on the PDF.
pub fn check_rules(pdf: &Pdf, rules: &Rules) -> Result<(Vec<ColumnReport>, Vec<SortReport>)> {
    let tables = pdf.tables();
    let mut formats = Vec::new();
    let mut sorts = Vec::new();
    for spec in &rules.rules {
        let rule = spec.rule()?;
        let (name, cells) = if let Some(col) = &spec.target.column {
            match tables.iter().find_map(|t| t.column(col)) {
                Some(c) => (format!("PDF column {col}"), c),
                None => {
                    formats.push(ColumnReport {
                        name: format!("PDF column {col}"),
                        rule: rule.describe(),
                        checked: 0,
                        issues: vec![crate::format::Issue {
                            row: 0,
                            loc: String::new(),
                            value: String::new(),
                            problem: "no table in the PDF has this column".into(),
                            check: "missing".into(),
                        }],
                    });
                    continue;
                }
            }
        } else if let Some(label) = &spec.target.label {
            let want = norm_label(label);
            let cells: Vec<Cell> = pdf
                .pairs()
                .into_iter()
                .filter(|p| norm_label(&p.label) == want)
                .enumerate()
                .map(|(i, p)| Cell {
                    row: i + 1,
                    raw: p.value,
                    loc: format!("page {} {}", p.page, p.label),
                    field: false,
                })
                .collect();
            (format!("PDF {label}"), cells)
        } else {
            continue;
        };
        if spec.format.is_some() || spec.rule.is_some() {
            formats.push(crate::format::check_column(&name, &rule, &cells));
        }
        if let Some(s) = &spec.sorted {
            sorts.push(crate::sorting::check_sorted(&name, s, &cells));
        }
    }
    Ok((formats, sorts))
}

// ---------------------------------------------------------------------------------------------

// ---------------------------------------------------------------------------------------------
// one-call views for the MCP server

/// What a PDF holds, in one serializable value.
#[derive(Debug, Clone, Serialize)]
pub struct PdfSummary {
    pub pages: u32,
    pub encrypted: bool,
    pub info: BTreeMap<String, String>,
    pub warnings: Vec<String>,
    /// pages with no text at all (likely scanned; reading them needs OCR)
    pub scanned_pages: Vec<u32>,
    pub text: String,
    pub pairs: Vec<PdfPair>,
    pub tables: Vec<PdfTable>,
}

impl Pdf {
    pub fn summarize(&self) -> PdfSummary {
        PdfSummary {
            pages: self.pages,
            encrypted: self.encrypted,
            info: self.info.clone(),
            warnings: self.warnings.clone(),
            scanned_pages: self.looks_scanned(),
            text: self.text(),
            pairs: self.pairs(),
            tables: self.tables(),
        }
    }
}

/// Personal data in the text, leaky metadata, and (with `rules`) format and sort checks.
#[derive(Debug, Clone, Default, Serialize)]
pub struct PdfScan {
    pub findings: Vec<Finding>,
    pub formats: Vec<ColumnReport>,
    pub sorts: Vec<SortReport>,
}

/// Run every PDF check. `name` labels the findings (the file name or address).
pub fn scan(pdf: &Pdf, scanner: &Scanner, name: &str, rules: Option<&Rules>) -> Result<PdfScan> {
    let mut out = PdfScan {
        findings: sensitive_findings(pdf, scanner, name),
        ..Default::default()
    };
    out.findings.extend(metadata_findings(pdf, scanner, name));
    if let Some(r) = rules {
        let (formats, sorts) = check_rules(pdf, r)?;
        out.findings
            .extend(crate::format::rule_findings(r, &formats, &sorts, name));
        out.formats = formats;
        out.sorts = sorts;
    }
    Ok(out)
}

/// Build small PDFs for tests and fixtures (Helvetica, WinAnsi, one content stream per page).
pub mod testing {
    use std::fmt::Write;

    /// Text at a position: (x, y from the bottom, font size, text).
    pub type Run = (f64, f64, f64, String);

    #[derive(Debug, Clone, Default)]
    pub struct Spec {
        pub pages: Vec<Vec<Run>>,
        /// document properties (Title, Author, Producer...)
        pub info: Vec<(String, String)>,
    }

    fn esc(s: &str) -> String {
        let mut out = String::new();
        for c in s.chars() {
            match c {
                '(' | ')' | '\\' => {
                    out.push('\\');
                    out.push(c);
                }
                c if (c as u32) < 128 => out.push(c),
                c if (c as u32) < 256 => {
                    let _ = write!(out, "\\{:03o}", c as u32);
                }
                _ => out.push('?'),
            }
        }
        out
    }

    /// The PDF bytes.
    pub fn build(spec: &Spec) -> Vec<u8> {
        let mut objs: Vec<String> = Vec::new();
        let n_pages = spec.pages.len().max(1);
        // 1 catalog, 2 pages, 3 font, 4 info, then page + content per page
        objs.push("<< /Type /Catalog /Pages 2 0 R >>".into());
        let kids: Vec<String> = (0..n_pages).map(|i| format!("{} 0 R", 5 + i * 2)).collect();
        objs.push(format!(
            "<< /Type /Pages /Kids [{}] /Count {n_pages} >>",
            kids.join(" ")
        ));
        objs.push(
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
                .into(),
        );
        let info: Vec<String> = spec
            .info
            .iter()
            .map(|(k, v)| format!("/{k} ({})", esc(v)))
            .collect();
        objs.push(format!("<< {} >>", info.join(" ")));
        for i in 0..n_pages {
            let runs = spec.pages.get(i).cloned().unwrap_or_default();
            let mut content = String::new();
            for (x, y, size, text) in runs {
                let _ = writeln!(
                    content,
                    "BT /F1 {size} Tf {x} {y} Td ({}) Tj ET",
                    esc(&text)
                );
            }
            objs.push(format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> /Contents {} 0 R >>",
                6 + i * 2
            ));
            objs.push(format!(
                "<< /Length {} >>\nstream\n{content}endstream",
                content.len()
            ));
        }
        let mut out = b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n".to_vec();
        let mut offsets = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
            // content streams may hold latin-1 escapes only, so plain bytes are fine
            out.extend_from_slice(o.as_bytes());
            out.extend_from_slice(b"\nendobj\n");
        }
        let xref = out.len();
        let mut x = format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1);
        for off in offsets {
            let _ = writeln!(x, "{off:010} 00000 n ");
        }
        let _ = write!(
            x,
            "trailer\n<< /Size {} /Root 1 0 R /Info 4 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objs.len() + 1
        );
        out.extend_from_slice(x.as_bytes());
        out
    }

    /// A one-page report: a title, `Label: value` lines, then a table with a header row.
    pub fn report(
        title: &str,
        pairs: &[(&str, &str)],
        headers: &[&str],
        rows: &[Vec<String>],
        info: &[(&str, &str)],
    ) -> Vec<u8> {
        let mut runs: Vec<Run> = vec![(72.0, 740.0, 16.0, title.to_string())];
        let mut y = 710.0;
        for (l, v) in pairs {
            runs.push((72.0, y, 11.0, format!("{l}:")));
            runs.push((220.0, y, 11.0, v.to_string()));
            y -= 18.0;
        }
        y -= 14.0;
        let col_x = |i: usize| 72.0 + i as f64 * 130.0;
        for (i, h) in headers.iter().enumerate() {
            runs.push((col_x(i), y, 11.0, h.to_string()));
        }
        for row in rows {
            y -= 16.0;
            for (i, v) in row.iter().enumerate() {
                if !v.is_empty() {
                    runs.push((col_x(i), y, 10.0, v.clone()));
                }
            }
        }
        build(&Spec {
            pages: vec![runs],
            info: info
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inventory::{Pair, Table};

    fn rows(r: &[&[&str]]) -> Vec<Vec<String>> {
        r.iter()
            .map(|row| row.iter().map(|s| s.to_string()).collect())
            .collect()
    }

    fn sample(amount2: &str, date2: &str, info: &[(&str, &str)]) -> Pdf {
        let bytes = testing::report(
            "Statement",
            &[
                ("Name", "Example, Alice"),
                ("Account", "AC-1042"),
                ("Statement date", "03/07/2025"),
            ],
            &["Date", "Description", "Amount"],
            &rows(&[
                &["03/01/2025", "Opening (balance)", "100.00"],
                &[date2, "Refund", amount2],
                &["03/05/2025", "Fee", "3.50"],
            ]),
            info,
        );
        read(&bytes).unwrap()
    }

    fn page() -> Inventory {
        Inventory {
            pairs: vec![
                Pair {
                    label: "Name".into(),
                    value: "Example, Alice".into(),
                },
                Pair {
                    label: "Account".into(),
                    value: "AC-1042".into(),
                },
                Pair {
                    label: "Statement date".into(),
                    value: "03/07/2025".into(),
                },
            ],
            tables: vec![Table {
                name: "activity".into(),
                headers: vec!["Date".into(), "Description".into(), "Amount".into()],
                rows: rows(&[
                    &["03/01/2025", "Opening (balance)", "100.00"],
                    &["03/02/2025", "Refund", "12.70"],
                    &["03/05/2025", "Fee", "3.50"],
                ]),
                row_count: 3,
            }],
            ..Default::default()
        }
    }

    #[test]
    fn reads_text_pairs_and_tables() {
        let pdf = sample(
            "12.70",
            "03/02/2025",
            &[("Title", "Statement"), ("Producer", "pneumatic test")],
        );
        assert_eq!(pdf.pages, 1);
        assert!(pdf.warnings.is_empty(), "{:?}", pdf.warnings);
        assert!(pdf.contains_text("Opening (balance)"));
        assert_eq!(pdf.value("account").as_deref(), Some("AC-1042"));
        let t = pdf.tables();
        assert_eq!(t.len(), 1, "{}", pdf.text());
        assert_eq!(t[0].headers, ["Date", "Description", "Amount"]);
        assert_eq!(t[0].rows[1], ["03/02/2025", "Refund", "12.70"]);
        assert_eq!(pdf.info.get("Title").map(String::as_str), Some("Statement"));
        let pairs = pdf.pairs();
        assert_eq!(pairs.len(), 3, "{pairs:?}");
    }

    #[test]
    fn matching_pdf_has_no_diffs() {
        let pdf = sample("12.70", "03/02/2025", &[]);
        let c = compare_with_page(&pdf, &page(), &CompareOptions::default());
        assert!(c.ok(), "{}", c.summary(10));
        assert_eq!(c.tables_compared, 1);
        assert_eq!(c.matched, 3 + 9);
    }

    #[test]
    fn mismatching_pdf_reports_format_and_value() {
        let pdf = sample("12.7", "03-02-2025", &[]);
        let c = compare_with_page(&pdf, &page(), &CompareOptions::default());
        let kinds: Vec<(&str, &str)> = c
            .diffs
            .iter()
            .map(|d| (d.kind.as_str(), d.at.as_str()))
            .collect();
        assert_eq!(
            kinds,
            [
                ("format", "table column Date row 2"),
                ("format", "table column Amount row 2")
            ],
            "{}",
            c.summary(10)
        );
        let lenient = CompareOptions {
            numbers_by_value: true,
            dates_by_value: true,
            ..Default::default()
        };
        assert!(compare_with_page(&pdf, &page(), &lenient).ok());
        let pdf = sample("12.07", "03/02/2025", &[]);
        let c = compare_with_page(&pdf, &page(), &lenient);
        assert_eq!(c.diffs[0].kind, "value");
        assert!(c.summary(5).contains("different value"));
    }

    #[test]
    fn rules_and_scans_on_the_pdf() {
        let pdf = sample(
            "12.7",
            "03-02-2025",
            &[
                ("Author", "C:\\Users\\jdoe\\reports"),
                ("Title", "SSN 123-45-6789"),
                ("Producer", "ReportTool 4.2.1"),
            ],
        );
        let rules = Rules::from_json(r#"[{"column":"Amount","format":"decimal:2"},{"column":"Date","format":"date:MM/DD/YYYY","sorted":"asc date"},{"label":"Statement date","format":"date:MM/DD/YYYY"}]"#).unwrap();
        let (f, s) = check_rules(&pdf, &rules).unwrap();
        assert_eq!(f[0].issues.len(), 1);
        assert_eq!(f[0].issues[0].check, "decimals");
        assert_eq!(f[1].issues[0].check, "separator");
        assert!(f[2].ok());
        assert_eq!(s.len(), 1);
        let meta = metadata_findings(&pdf, Scanner::default_ref(), "statement.pdf");
        let ids: Vec<&str> = meta.iter().map(|f| f.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "pdf.meta.internal",
                "pdf.meta.software",
                "pdf.meta.sensitive"
            ],
            "{meta:#?}"
        );
        assert!(!format!("{meta:?}").contains("123-45-6789"));
        assert!(!format!("{meta:?}").contains("jdoe"));
        let clean = sample("12.70", "03/02/2025", &[("Title", "Statement")]);
        assert!(metadata_findings(&clean, Scanner::default_ref(), "x").is_empty());
        assert!(sensitive_findings(&clean, Scanner::default_ref(), "x").is_empty());
        let bytes = testing::report("x", &[("Phone", "(555) 010-0199")], &[], &[], &[]);
        let f = sensitive_findings(&read(&bytes).unwrap(), Scanner::default_ref(), "x");
        assert_eq!(f.len(), 1);
        assert!(!f[0].evidence.contains("010-0199"));
    }

    #[test]
    fn odd_input() {
        assert!(read(b"hello").is_err());
        let blank = testing::build(&testing::Spec {
            pages: vec![vec![]],
            info: vec![],
        });
        let pdf = read(&blank).unwrap();
        assert_eq!(pdf.looks_scanned(), vec![1]);
        assert!(pdf.warnings[0].contains("scanned"));
        let nb = testing::report("x", &[("Amount", "12.70\u{a0}")], &[], &[], &[]);
        let pdf = read(&nb).unwrap();
        // the WinAnsi table reads a non-breaking space as a plain space; still caught
        let v = pdf.value("Amount").unwrap();
        assert_eq!(v, "12.70 ");
        let r = crate::format::FormatRule::parse("decimal:2").unwrap();
        assert!(
            crate::format::check_value(&r, &v, false)
                .unwrap()
                .0
                .contains("ends with a space")
        );
    }
}
