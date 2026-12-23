//! Entry points for fuzzing the parsers that read input pneumatic does not control: HTTP
//! requests to `pneumatic-webdriver` and their capabilities, HAR files, Selenium IDE projects and
//! Playwright scripts for `--convert`, selectors and URL patterns (some written by an AI client
//! through pneumatic-mcp), format rules and the text they check (read off the page), and
//! `pneumatic-monitor`'s YAML.
//!
//! Each function takes raw bytes and must never panic, whatever they are; some also check a
//! property of the result. `fuzz/` runs them under cargo-fuzz (nightly), and
//! `tests/fuzz_smoke.rs` runs them on a seed corpus and mutations of it on stable, as part of
//! `cargo test`. Not a stable API.

#![doc(hidden)]

use std::sync::OnceLock;

fn text(data: &[u8]) -> &str {
    // invalid UTF-8 is cut at the first bad byte: the parsers take &str
    match std::str::from_utf8(data) {
        Ok(s) => s,
        Err(e) => std::str::from_utf8(&data[..e.valid_up_to()]).unwrap_or_default(),
    }
}

/// Split one input into a few strings for functions that take more than one.
fn parts(data: &[u8], n: usize) -> Vec<&str> {
    let t = text(data);
    let mut v: Vec<&str> = t.splitn(n, '\u{1}').collect();
    v.resize(n, "");
    v
}

fn runtime() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime")
    })
}

/// A raw HTTP request as `pneumatic-webdriver` reads it off the socket, then routed and checked
/// against the loopback rule.
pub fn webdriver_request(data: &[u8]) {
    use crate::webdriver::{http, route};
    let mut r: &[u8] = data;
    let parsed = runtime().block_on(http::read_request(&mut r, false));
    if let Ok(Some(req)) = parsed {
        assert!(req.body.len() <= data.len(), "body longer than the request");
        let _ = http::allowed(&req, true);
        let _ = route::route(&req.method, &req.path);
        if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&req.body) {
            let _ = crate::webdriver::caps::match_capabilities(&v, &Default::default());
        }
    }
}

/// A WebDriver path, routed like a request line's target; percent-decoding never grows text.
pub fn webdriver_route(data: &[u8]) {
    let [method, path] = parts(data, 2)[..] else {
        return;
    };
    let _ = crate::webdriver::route::route(method, path);
    let decoded = crate::webdriver::route::percent_decode(path);
    // `%XX` becomes one byte, and a bad sequence one U+FFFD (3 bytes) for at least 3 in
    assert!(
        decoded.len() <= path.len(),
        "{path:?} decoded to the longer {decoded:?}"
    );
}

/// New-session capabilities, as JSON.
pub fn webdriver_capabilities(data: &[u8]) {
    if let Ok(v) = serde_json::from_slice::<serde_json::Value>(data) {
        let _ = crate::webdriver::caps::match_capabilities(&v, &Default::default());
        let forced = crate::webdriver::caps::ServerDefaults {
            force_headless: true,
            ..Default::default()
        };
        let _ = crate::webdriver::caps::match_capabilities(&v, &forced);
    }
}

/// A HAR file for `pneumatic-watch --har`, and the cookie and time fields inside one.
pub fn har(data: &[u8]) {
    let t = text(data);
    let _ = crate::har::parse(t);
    let _ = crate::har::parse_set_cookie(t, "example.test");
    let _ = crate::har::parse_time(t);
}

/// `pneumatic-codegen --convert`: a Selenium IDE project or a Playwright script, then the Rust
/// test written from it.
pub fn codegen_convert(data: &[u8]) {
    let t = text(data);
    let mut all = Vec::new();
    if let Ok(c) = crate::codegen::convert::convert_side(t) {
        all.push(c);
    }
    all.push(crate::codegen::convert::convert_playwright(t, "fuzz"));
    for c in &all {
        let _ = c.todos();
        let tests: Vec<crate::codegen::TestSteps> = c
            .tests
            .iter()
            .map(|t| crate::codegen::TestSteps {
                name: &t.name,
                start_url: &t.start_url,
                steps: &t.steps,
            })
            .collect();
        // names must differ, as the converter makes them
        let mut names: Vec<&str> = tests.iter().map(|t| t.name).collect();
        names.sort_unstable();
        names.dedup();
        if names.len() == tests.len() {
            let _ = crate::codegen::generate_suite(&tests, c.base_url.as_deref());
        }
    }
}

/// Selectors and the patterns that go with them: frame chains, `ocr=` parts, URL routes and
/// allowed-origin lists.
pub fn selector(data: &[u8]) {
    let [sel, url] = parts(data, 2)[..] else {
        return;
    };
    // (a part may still hold `>>` inside quotes: `text="a >> b"` is one part)
    let chain = crate::frames::split_chain(sel);
    assert!(chain.len() <= sel.len() + 1);
    let _ = crate::ocr::OcrSelector::parse(sel);
    if let Ok(p) = crate::route::UrlPattern::parse(sel) {
        let _ = p.matches(url);
    }
    if let Ok(list) = crate::guard::parse_list(sel) {
        for o in &list {
            // what it prints parses back
            let again = crate::guard::OriginPattern::parse(&o.to_string());
            assert!(again.is_ok(), "{o} does not parse back");
        }
    }
    let _ = crate::guard::OriginPattern::parse(url);
}

/// Format rules (`date:MM/DD/YYYY`, `currency:$:2`, `regex:...`) and the page text they check,
/// plus the number, date and duration readers the data checks use.
pub fn data_formats(data: &[u8]) {
    let [spec, value] = parts(data, 2)[..] else {
        return;
    };
    if let Ok(rule) = crate::format::FormatRule::parse(spec) {
        let _ = crate::format::check_value(&rule, value, false);
        let _ = crate::format::check_value(&rule, value, true);
    }
    let _ = crate::format::parse_date_parts(spec, value);
    let _ = crate::format::parse_number(value);
    let _ = crate::dbcheck::parse_duration(value);
    let _ = crate::dbcheck::parse_timestamp(value);
    let _ = crate::dbcheck::parse_proc_name(value);
    let _ = crate::format::Rules::from_json(value);
}

/// `pneumatic-monitor`'s checks file, as YAML and as JSON.
#[cfg(feature = "monitor")]
pub fn monitor_config(data: &[u8]) {
    let t = text(data);
    // never read secret values while fuzzing
    let mode = crate::monitor::config::SecretMode::Check;
    let _ = crate::monitor::config::Config::parse_with(t, false, mode);
    let _ = crate::monitor::config::Config::parse_with(t, true, mode);
}

/// Values the office fill targets put in: every character the formats escape.
#[cfg(feature = "office")]
fn office_values() -> crate::office::Values {
    crate::office::values([
        ("name", "Exámple, Zoë <&> \"q\" 'a' |^~\\& \u{1F600}"),
        ("mrn", "007"),
        ("date", "2026-12-22"),
        ("row.a", "1"),
        ("row.b", "{{name}}"),
    ])
}

/// The text formats (CSV, plain text, Markdown, JSON and FHIR, HL7 v2, XML and C-CDA, HTML):
/// the first byte picks the kind. Read, check, fill, then read the filled file again. A JSON or
/// XML template that reads before the fill still reads after it.
#[cfg(feature = "office")]
pub fn office_text(data: &[u8]) {
    use crate::office::{self, Kind, hl7, json, xmldoc};
    let Some((&k, rest)) = data.split_first() else {
        return;
    };
    let kinds = [
        Kind::Csv,
        Kind::Text,
        Kind::Markdown,
        Kind::Json,
        Kind::Hl7,
        Kind::Xml,
        Kind::Html,
    ];
    let kind = kinds[k as usize % kinds.len()];
    let p = std::path::Path::new("fuzz");
    let before = office::read_bytes(p, kind, rest);
    if let Ok(c) = &before {
        let _ = c.summary();
        let _ = c.as_values("x");
        for t in &c.tables {
            let _ = t.records();
            let _ = t.json_rows();
        }
    }
    let t = String::from_utf8_lossy(rest);
    match kind {
        Kind::Json => drop(json::validate(&t)),
        Kind::Hl7 => drop(hl7::validate(&t)),
        Kind::Xml => drop(xmldoc::validate(rest)),
        _ => {}
    }
    let v = office_values();
    if let Ok((out, report)) = office::fill_bytes(kind, rest, &v, &[]) {
        let after = office::read_bytes(p, kind, &out);
        if matches!(kind, Kind::Json | Kind::Xml)
            && before.is_ok()
            && !report.filled.is_empty()
            && let Err(e) = after
        {
            panic!(
                "a {} template read before the fill and not after: {e:#}",
                kind.name()
            );
        }
        if kind == Kind::Json
            && serde_json::from_str::<serde_json::Value>(&t).is_ok()
            && serde_json::from_slice::<serde_json::Value>(&out).is_err()
        {
            panic!("filling valid JSON made invalid JSON");
        }
    }
    let _ = office::fill_bytes(kind, rest, &v, std::slice::from_ref(&v));
}

/// A Word document whose `word/document.xml` is the input (put in a real package): read every
/// way, fill, replace, write, and read what was written.
#[cfg(feature = "office")]
pub fn office_docx(data: &[u8]) {
    use crate::office::{docx, pkg::Package};
    static BASE: OnceLock<Vec<u8>> = OnceLock::new();
    let base = BASE.get_or_init(|| {
        docx::write_table("t", &["a".into()], &[vec!["b".into()]]).expect("a base document")
    });
    let mut p = Package::read(base).expect("the base package");
    p.set("word/document.xml", data.to_vec());
    let Ok(bytes) = p.to_bytes() else { return };
    let Ok(mut d) = docx::Document::read(&bytes) else {
        return;
    };
    let _ = (
        d.text(),
        d.tables(),
        d.values(),
        d.placeholders(),
        d.paragraphs(),
    );
    let v = office_values();
    let _ = d.fill(&v, &[v.clone(), v.clone()]);
    let _ = d.replace("a", "b&<c>");
    let out = d.to_bytes().expect("writing a document that was read");
    let back = docx::Document::read(&out)
        .unwrap_or_else(|e| panic!("a written document does not read back: {e:#}"));
    let _ = (back.text(), back.tables());
}

/// An Excel workbook whose first sheet, shared strings and styles are the input (split on
/// `\u{1}`): read, format, change cells, fill, write, and read what was written.
#[cfg(feature = "office")]
pub fn office_xlsx(data: &[u8]) {
    use crate::office::{pkg::Package, xlsx};
    static BASE: OnceLock<Vec<u8>> = OnceLock::new();
    let base = BASE.get_or_init(|| {
        xlsx::write_table("Sheet1", &["a".into()], &[vec!["b".into()]]).expect("a base workbook")
    });
    let [sheet, strings, styles] = parts(data, 3)[..] else {
        return;
    };
    let mut p = Package::read(base).expect("the base package");
    p.set("xl/worksheets/sheet1.xml", sheet.as_bytes().to_vec());
    if !strings.is_empty() {
        p.set("xl/sharedStrings.xml", strings.as_bytes().to_vec());
    }
    if !styles.is_empty() {
        p.set("xl/styles.xml", styles.as_bytes().to_vec());
    }
    let Ok(bytes) = p.to_bytes() else { return };
    let Ok(mut wb) = xlsx::Workbook::read(&bytes) else {
        return;
    };
    let _ = wb.tables();
    let _ = wb.placeholders();
    if let Ok(s) = wb.sheet("") {
        let _ = (s.table(), s.size(), s.find("a"), s.value_of("a"));
        for c in s.cells.values() {
            let _ = c.text();
        }
    }
    for (at, v) in [
        ("B2", "x"),
        ("A1", "12.5"),
        ("C3", "12/22/2026"),
        ("XFD20", "=1+1"),
        ("ZZZZ9", "x"),
    ] {
        let _ = wb.set_cell("", at, v);
    }
    let _ = wb.fill(&office_values());
    let out = wb.to_bytes().expect("writing a workbook that was read");
    let back = xlsx::Workbook::read(&out)
        .unwrap_or_else(|e| panic!("a written workbook does not read back: {e:#}"));
    let _ = back.tables();
}

/// Number formats and dates as Excel shows them: a format code, then a number.
#[cfg(feature = "office")]
pub fn office_number_format(data: &[u8]) {
    use crate::office::xlsx;
    let [code, n] = parts(data, 2)[..] else {
        return;
    };
    let n: f64 = n
        .trim()
        .parse()
        .unwrap_or(f64::from(code.len() as u32) * 1234.5678);
    for x in [
        n,
        -n,
        n / 1e9,
        n * 1e12,
        0.0,
        f64::NAN,
        f64::INFINITY,
        1e308,
    ] {
        let _ = xlsx::format_number(x, code);
        let _ = xlsx::format_date(x, code);
        let _ = xlsx::is_date_format(code);
        let _ = xlsx::number_text(x);
        let _ = xlsx::date_text(x);
    }
    let _ = xlsx::parse_date(code);
    let _ = xlsx::parse_ref(code);
}

/// A PDF: read as a document, its form fields, filled, and its page pictures.
#[cfg(all(feature = "office", feature = "pdf"))]
pub fn office_pdf(data: &[u8]) {
    let p = std::path::Path::new("fuzz.pdf");
    let _ = crate::office::read_bytes(p, crate::office::Kind::Pdf, data);
    let _ = crate::pdf::form_field_kinds(data);
    if let Ok((out, _, _)) = crate::pdf::fill_form_fields(data, &office_values()) {
        let _ = crate::pdf::form_fields(&out);
    }
    let _ = crate::pdfimages::page_pictures(data, &[1, 2]);
}

/// A Word or Excel file as raw bytes (the zip itself).
#[cfg(feature = "office")]
pub fn office_package(data: &[u8]) {
    use crate::office::{Kind, read_bytes};
    let p = std::path::Path::new("fuzz");
    let _ = read_bytes(p, Kind::Word, data);
    let _ = read_bytes(p, Kind::Excel, data);
}

/// A fuzz target: raw bytes in, a panic on a bug.
pub type Target = fn(&[u8]);

/// Every target, by name.
pub const TARGETS: &[(&str, Target)] = &[
    ("webdriver_request", webdriver_request),
    ("webdriver_route", webdriver_route),
    ("webdriver_capabilities", webdriver_capabilities),
    ("har", har),
    ("codegen_convert", codegen_convert),
    ("selector", selector),
    ("data_formats", data_formats),
    #[cfg(feature = "monitor")]
    ("monitor_config", monitor_config),
    #[cfg(feature = "office")]
    ("office_text", office_text),
    #[cfg(feature = "office")]
    ("office_docx", office_docx),
    #[cfg(feature = "office")]
    ("office_xlsx", office_xlsx),
    #[cfg(feature = "office")]
    ("office_number_format", office_number_format),
    #[cfg(all(feature = "office", feature = "pdf"))]
    ("office_pdf", office_pdf),
    #[cfg(feature = "office")]
    ("office_package", office_package),
];
