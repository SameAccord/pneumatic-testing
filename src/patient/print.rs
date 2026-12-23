//! Printouts: print in print mode (the page's `@media print` styles, as on paper) and check
//! every page on its own. A downtime printout is read page by page, often after the pages
//! were separated, so each page must say whose it is and when it was printed.
//!
//! Per page:
//! - `print.missing-name` / `print.missing-mrn` (high): the patient's name or medical record
//!   number is not on the page.
//! - `print.other-patient` (high): another test patient's name, MRN or marker is on the page.
//! - `print.missing-time` (medium): no print time on the page (or not the expected one).
//! - `print.page-numbers` (low): "Page n of m" is on some pages only, or counts wrong.
//! - `print.blank-page` (low): a page with no text at all.
//!
//! Table rows, when [`PrintRules::rows`] lists them (read them from the screen with
//! [`crate::tab::Tab::read_grid`] and [`rows_from_grid`]):
//! - `print.row-split` (high): a row starts at the bottom of one page and ends at the top of
//!   the next; a dose and its time can end up on different sheets.
//! - `print.row-missing` (high): a row on screen is not on the printout at all.
//! - `print.headers-missing` (medium): a page with table rows has no column headers (set
//!   `thead { display: table-header-group }` and they repeat).
//!
//! Print mode: [`print_pdf`] prints the current page the way the browser prints it (print
//! media, page size, `@page` rules). [`print_via`] clicks the application's own Print button
//! first and catches its `window.print()`, so the print view and its `beforeprint` handlers
//! are what gets checked, not the screen.

use std::collections::BTreeSet;
use std::time::Duration;

use anyhow::{Result, bail};
use chromiumoxide::cdp::browser_protocol::page::PrintToPdfParams;
use regex::Regex;
use serde::{Deserialize, Serialize};

use super::{Patient, SafetyReport, clip, has_mrn, has_name, mentions, norm};
use crate::grid::GridData;
use crate::pdf::Pdf;
use crate::security::Severity;
use crate::tab::Tab;

/// Paper and layout for [`print_pdf`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PrintOptions {
    /// `letter` (8.5 x 11 in) or `a4`
    pub paper: String,
    pub landscape: bool,
    /// 0.1 to 2
    pub scale: f64,
    /// Margins in inches (top, right, bottom, left).
    pub margins: [f64; 4],
    /// Chrome's own header and footer (date, title, address, page numbers). Off by default:
    /// the application's printout must carry the patient on every page itself.
    pub browser_header_footer: bool,
    /// Use the page's `@page { size }` when it sets one.
    pub css_page_size: bool,
}

impl Default for PrintOptions {
    fn default() -> Self {
        Self {
            paper: "letter".into(),
            landscape: false,
            scale: 1.0,
            margins: [0.4, 0.4, 0.4, 0.4],
            browser_header_footer: false,
            css_page_size: true,
        }
    }
}

/// Print the current page to PDF in print mode.
pub async fn print_pdf(tab: &Tab, o: &PrintOptions) -> Result<Vec<u8>> {
    let (w, h) = match o.paper.to_ascii_lowercase().as_str() {
        "a4" => (8.27, 11.69),
        "legal" => (8.5, 14.0),
        "letter" | "" => (8.5, 11.0),
        other => bail!("paper `{other}`: use letter, legal or a4"),
    };
    let p = PrintToPdfParams {
        landscape: Some(o.landscape),
        display_header_footer: Some(o.browser_header_footer),
        print_background: Some(true),
        scale: Some(o.scale),
        paper_width: Some(w),
        paper_height: Some(h),
        margin_top: Some(o.margins[0]),
        margin_right: Some(o.margins[1]),
        margin_bottom: Some(o.margins[2]),
        margin_left: Some(o.margins[3]),
        prefer_css_page_size: Some(o.css_page_size),
        ..Default::default()
    };
    Ok(tab.page().pdf(p).await?)
}

/// Click the application's Print button, wait for its `window.print()` (caught, so no dialog
/// opens) and print what the page shows then.
pub async fn print_via(tab: &Tab, button: &str, o: &PrintOptions) -> Result<Vec<u8>> {
    tab.eval(
        "(() => { window.__pneumaticPrints = 0; \
         window.print = () => { window.__pneumaticPrints++; }; return true; })()",
    )
    .await?;
    tab.click(button).await?;
    let deadline = std::time::Instant::now() + tab.timeout();
    loop {
        if tab.eval("window.__pneumaticPrints || 0").await?.as_u64() > Some(0) {
            break;
        }
        if std::time::Instant::now() >= deadline {
            bail!(
                "`{button}` did not call window.print() within {:?}",
                tab.timeout()
            );
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    print_pdf(tab, o).await
}

/// The print time each page must carry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PrintTime {
    /// A regular expression a print time matches. The default takes a date and a time
    /// (`12/16/2026 14:05`, `2026-12-16 2:05 PM`, `16.12.2026, 14:05`).
    pub pattern: String,
    /// The exact print time, when the test knows it (with the fake clock it does):
    /// `12/16/2026 14:05`. Whitespace and case are ignored.
    pub expect: Option<String>,
}

pub const PRINT_TIME_PATTERN: &str =
    r"\b\d{1,4}[/.-]\d{1,2}[/.-]\d{1,4}[,\sT]+\d{1,2}:\d{2}(?::\d{2})?(?:\s*[AaPp][Mm])?";

impl Default for PrintTime {
    fn default() -> Self {
        Self {
            pattern: PRINT_TIME_PATTERN.into(),
            expect: None,
        }
    }
}

/// What every page of a printout must have.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PrintRules {
    pub patient: Patient,
    /// Other test patients, none of whom may appear.
    pub others: Vec<Patient>,
    /// Require the name on every page (default true).
    pub name: bool,
    /// Require the MRN on every page (default true).
    pub mrn: bool,
    /// Require a print time on every page (default: any date and time).
    pub print_time: Option<PrintTime>,
    /// Table rows that must each be on one page, whole (cells as on screen).
    pub rows: Vec<Vec<String>>,
    /// Column headers every page with table rows must repeat.
    pub headers: Vec<String>,
}

impl PrintRules {
    pub fn for_patient(patient: Patient) -> Self {
        Self {
            patient,
            name: true,
            mrn: true,
            print_time: Some(PrintTime::default()),
            ..Self::default()
        }
    }
}

/// Table rows read from the screen, for [`PrintRules::rows`] (headers go in
/// [`PrintRules::headers`]).
pub fn rows_from_grid(g: &GridData) -> Vec<Vec<String>> {
    g.rows.iter().map(|r| r.cells.clone()).collect()
}

fn pages_text(pdf: &Pdf) -> Vec<Vec<String>> {
    let mut pages = vec![Vec::new(); pdf.pages as usize];
    for l in pdf.lines() {
        if let Some(p) = pages.get_mut(l.page.saturating_sub(1) as usize) {
            p.push(l.text());
        }
    }
    pages
}

fn page_list(pages: &[u32], total: usize) -> String {
    let list = pages
        .iter()
        .map(|p| p.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    if pages.len() == 1 {
        format!("page {list} of {total}")
    } else {
        format!("pages {list} of {total}")
    }
}

fn words(s: &str) -> Vec<String> {
    norm(s)
        .split(|c: char| c.is_whitespace())
        .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()).to_string())
        .filter(|w| !w.is_empty())
        .collect()
}

/// Check a printout page by page; see the module notes.
pub fn check(pdf: &Pdf, rules: &PrintRules) -> SafetyReport {
    let mut r = SafetyReport::new("print");
    let pages = pages_text(pdf);
    let total = pages.len();
    let p = &rules.patient;
    r.checked
        .push(format!("{} page(s) printed for {}", total, p.label()));
    let (mut no_name, mut no_mrn, mut no_time, mut blank) = (vec![], vec![], vec![], vec![]);
    let mut others: Vec<String> = Vec::new();
    let time_re = rules
        .print_time
        .as_ref()
        .map(|t| Regex::new(&t.pattern).map_err(|e| e.to_string()));
    if let Some(Err(e)) = &time_re {
        r.add(
            "print.bad-rule",
            Severity::Low,
            "print time pattern does not compile",
            e.clone(),
            rules.print_time.as_ref().unwrap().pattern.clone(),
            "",
        );
    }
    let mut numbered = Vec::new();
    let mut numbers_wrong = Vec::new();
    let num_re = Regex::new(r"(?i)\bpage\s+(\d+)\s*(?:of|/)\s*(\d+)\b").unwrap();
    for (i, lines) in pages.iter().enumerate() {
        let n = i as u32 + 1;
        let text = lines.join("\n");
        if text.trim().is_empty() {
            blank.push(n);
            continue;
        }
        if rules.name && !has_name(&text, p) {
            no_name.push(n);
        }
        if rules.mrn && !has_mrn(&text, p) {
            no_mrn.push(n);
        }
        if let (Some(t), Some(Ok(re))) = (&rules.print_time, &time_re) {
            let ok = match &t.expect {
                Some(e) => norm(&text).contains(&norm(e)),
                None => re.is_match(&text),
            };
            if !ok {
                no_time.push(n);
            }
        }
        for m in mentions(&text, &rules.others) {
            others.push(format!(
                "page {n}: {} ({})",
                rules.others[m.patient].label(),
                m.what
            ));
        }
        if let Some(c) = num_re.captures(&text) {
            numbered.push(n);
            let (a, b) = (c[1].parse::<usize>(), c[2].parse::<usize>());
            if a != Ok(n as usize) || b != Ok(total) {
                numbers_wrong.push(format!("page {n} says \"{}\"", &c[0]));
            }
        }
    }
    let content_pages = total - blank.len();
    if !no_name.is_empty() {
        r.add(
            "print.missing-name",
            Severity::High,
            "patient name missing from printed page(s)",
            "Every printed page must carry the patient's name: pages get separated.",
            format!("{} lack \"{}\"", page_list(&no_name, total), p.name),
            "",
        );
    }
    if !no_mrn.is_empty() {
        r.add(
            "print.missing-mrn",
            Severity::High,
            "medical record number missing from printed page(s)",
            "Every printed page must carry the medical record number: two patients can share \
             a name.",
            format!("{} lack {}", page_list(&no_mrn, total), p.mrn),
            "",
        );
    }
    if !others.is_empty() {
        r.add(
            "print.other-patient",
            Severity::High,
            format!("another patient on {}'s printout", p.name),
            "A printout for one patient must not carry another patient's details.",
            others.join("; "),
            "",
        );
    }
    if !no_time.is_empty() {
        let want = rules
            .print_time
            .as_ref()
            .and_then(|t| t.expect.clone())
            .map(|e| format!("\"{e}\""))
            .unwrap_or_else(|| "a date and time".into());
        r.add(
            "print.missing-time",
            Severity::Medium,
            "print time missing from printed page(s)",
            "Every printed page must say when it was printed, so a reader knows how old the \
             information is.",
            format!("{} lack {want}", page_list(&no_time, total)),
            "",
        );
    }
    if !numbered.is_empty() && (numbered.len() < content_pages || !numbers_wrong.is_empty()) {
        let missing: Vec<u32> = (1..=total as u32)
            .filter(|n| !numbered.contains(n) && !blank.contains(n))
            .collect();
        let mut ev = numbers_wrong;
        if !missing.is_empty() {
            ev.push(format!(
                "no \"Page n of m\" on {}",
                page_list(&missing, total)
            ));
        }
        r.add(
            "print.page-numbers",
            Severity::Low,
            "page numbers incomplete or wrong",
            "\"Page n of m\" tells a reader a sheet is missing; it must be right on every page.",
            ev.join("; "),
            "",
        );
    }
    if !blank.is_empty() {
        r.add(
            "print.blank-page",
            Severity::Low,
            "blank printed page(s)",
            "A page with no text wastes paper in a downtime and may be a page whose content \
             was lost.",
            page_list(&blank, total),
            "",
        );
    }
    check_rows(&pages, rules, &mut r);
    r
}

/// Where each expected row is, page by page.
fn check_rows(pages: &[Vec<String>], rules: &PrintRules, r: &mut SafetyReport) {
    if rules.rows.is_empty() {
        return;
    }
    r.checked
        .push(format!("{} table row(s) kept whole", rules.rows.len()));
    // PDF text runs can glue neighbouring cells together (`Warfarin5 mg`), so words are
    // looked for inside the lines with all spacing removed
    let squash = |s: &str| -> String { norm(s).chars().filter(|c| !c.is_whitespace()).collect() };
    let page_text: Vec<String> = pages
        .iter()
        .map(|ls| ls.iter().map(|l| squash(l)).collect())
        .collect();
    // A row is found by its distinctive words: those no other row has (a drug name, its
    // times). Words many rows share (a standard note, "mg") cannot say where a row is.
    let row_words: Vec<BTreeSet<String>> = rules
        .rows
        .iter()
        .map(|r| r.iter().flat_map(|c| words(c)).collect())
        .collect();
    let (mut split, mut missing) = (Vec::new(), Vec::new());
    let mut row_pages: BTreeSet<usize> = BTreeSet::new();
    for (k, row) in rules.rows.iter().enumerate() {
        if row_words[k].is_empty() {
            continue;
        }
        let mut own: Vec<String> = row_words[k]
            .iter()
            .filter(|w| w.chars().count() >= 3)
            .filter(|w| {
                row_words
                    .iter()
                    .enumerate()
                    .all(|(j, ws)| j == k || !ws.contains(*w))
            })
            .cloned()
            .collect();
        if own.is_empty() {
            // nothing distinctive: the whole first cell
            own = row
                .iter()
                .find(|c| !c.trim().is_empty())
                .map(|c| vec![squash(c)])
                .unwrap_or_default();
        }
        let label = clip(&row.join(" | "), 70);
        let on = |p: usize| -> Vec<&String> {
            own.iter()
                .filter(|w| page_text[p].contains(w.as_str()))
                .collect()
        };
        let Some(p) = (0..pages.len())
            .filter(|&p| !on(p).is_empty())
            .max_by_key(|&p| (on(p).len(), std::cmp::Reverse(p)))
        else {
            missing.push(label);
            continue;
        };
        row_pages.insert(p);
        let gone: Vec<&String> = own.iter().filter(|w| !on(p).contains(w)).collect();
        if gone.is_empty() {
            continue;
        }
        let other = [p.checked_sub(1), Some(p + 1)]
            .into_iter()
            .flatten()
            .filter(|&q| q < pages.len())
            .find(|&q| gone.iter().all(|w| page_text[q].contains(w.as_str())));
        match other {
            Some(q) => split.push(format!(
                "\"{label}\" is on pages {} and {}",
                p.min(q) + 1,
                p.max(q) + 1
            )),
            None => missing.push(format!(
                "{label} (not found: {})",
                gone.iter()
                    .map(|w| w.as_str())
                    .collect::<Vec<_>>()
                    .join(" ")
            )),
        }
    }
    if !split.is_empty() {
        r.add(
            "print.row-split",
            Severity::High,
            "table row cut across pages",
            "A row split over two sheets separates a value from what it belongs to (a dose \
             from its time). Keep rows whole: `tr { break-inside: avoid }`.",
            split.join("; "),
            "",
        );
    }
    if !missing.is_empty() {
        r.add(
            "print.row-missing",
            Severity::High,
            "table row missing from the printout",
            "A row shown on screen is not (whole) on paper.",
            missing.join("; "),
            "",
        );
    }
    if !rules.headers.is_empty() {
        let hs: Vec<String> = rules.headers.iter().map(|h| squash(h)).collect();
        let lacking: Vec<u32> = row_pages
            .iter()
            .filter(|&&pi| {
                !pages[pi].iter().any(|l| {
                    let s = squash(l);
                    hs.iter().all(|h| s.contains(h))
                })
            })
            .map(|pi| *pi as u32 + 1)
            .collect();
        if !lacking.is_empty() {
            r.add(
                "print.headers-missing",
                Severity::Medium,
                "column headers not repeated on printed page(s)",
                "A page of numbers without headers is open to misreading; repeat the header \
                 row (`thead { display: table-header-group }`).",
                format!(
                    "{} have rows but no \"{}\" header line",
                    page_list(&lacking, pages.len()),
                    rules.headers.join(" | ")
                ),
                "",
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pdf::testing::{Spec, build};

    fn alice() -> Patient {
        Patient::new("Example, Alice", "MRN-1001")
    }

    fn header(y: f64) -> Vec<(f64, f64, f64, String)> {
        vec![
            (72.0, y, 10.0, "Example, Alice".into()),
            (250.0, y, 10.0, "MRN-1001".into()),
            (400.0, y, 10.0, "Printed 12/16/2026 14:05".into()),
        ]
    }

    #[test]
    fn every_page_needs_the_patient() {
        let mut p1 = header(760.0);
        p1.push((72.0, 700.0, 10.0, "Page 1 of 2".into()));
        let p2 = vec![(72.0, 700.0, 10.0, "Page 2 of 2".into())];
        let pdf = crate::pdf::read(&build(&Spec {
            pages: vec![p1, p2],
            info: vec![],
        }))
        .unwrap();
        let r = check(&pdf, &PrintRules::for_patient(alice()));
        let ids: Vec<&str> = r.findings.iter().map(|f| f.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "print.missing-name",
                "print.missing-mrn",
                "print.missing-time"
            ],
            "{}",
            r.summary(9)
        );
        assert!(r.findings[0].evidence.starts_with("page 2 of 2"));
    }

    #[test]
    fn split_rows_and_repeated_headers() {
        let mut p1 = header(760.0);
        p1.push((72.0, 720.0, 10.0, "Drug".into()));
        p1.push((250.0, 720.0, 10.0, "Dose".into()));
        p1.push((72.0, 700.0, 10.0, "Warfarin".into()));
        p1.push((250.0, 700.0, 10.0, "5 mg".into()));
        p1.push((72.0, 60.0, 10.0, "Heparin".into()));
        p1.push((250.0, 60.0, 10.0, "5000".into()));
        let mut p2 = header(760.0);
        p2.push((250.0, 720.0, 10.0, "units".into()));
        let pdf = crate::pdf::read(&build(&Spec {
            pages: vec![p1, p2],
            info: vec![],
        }))
        .unwrap();
        let mut rules = PrintRules::for_patient(alice());
        rules.rows = vec![
            vec!["Warfarin".into(), "5 mg".into()],
            vec!["Heparin".into(), "5000 units".into()],
            vec!["Morphine".into(), "2 mg".into()],
        ];
        rules.headers = vec!["Drug".into(), "Dose".into()];
        let r = check(&pdf, &rules);
        assert!(r.with_id("print.row-split")[0].evidence.contains("Heparin"));
        assert!(
            r.with_id("print.row-missing")[0]
                .evidence
                .contains("Morphine")
        );
        assert!(
            r.with_id("print.headers-missing").is_empty(),
            "{}",
            r.summary(9)
        );
    }
}
