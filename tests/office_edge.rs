//! Reads edge-case files made by independent libraries (`scripts/make-edge-files.py`: openpyxl,
//! xlsxwriter, python-docx, reportlab, pypdf, LibreOffice) and checks each against what the
//! script says it holds. Skipped unless PNEUMATIC_EDGE_DIR names the folder the script wrote:
//!
//! ```text
//! python3 scripts/make-edge-files.py /tmp/edge
//! PNEUMATIC_EDGE_DIR=/tmp/edge cargo test --release --test office_edge -- --nocapture
//! ```
//!
//! Every file is read in its own `catch_unwind` and timed; every problem is listed before the
//! test fails, so one run shows them all.

#![cfg(feature = "office")]

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::time::Instant;

use pneumatic::office::{self, Values};
use serde_json::Value;

fn strs(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| {
            a.iter()
                .map(|x| {
                    x.as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| x.to_string())
                })
                .collect()
        })
        .unwrap_or_default()
}

fn check_file(dir: &Path, name: &str, want: &Value, problems: &mut Vec<String>) {
    let p = dir.join(name);
    let mut bad = |m: String| problems.push(format!("{name}: {m}"));
    let start = Instant::now();
    let got = catch_unwind(AssertUnwindSafe(|| office::open(&p)));
    let took = start.elapsed();
    let got = match got {
        Ok(g) => g,
        Err(_) => {
            bad("PANICKED while reading".into());
            return;
        }
    };
    let wants_error = want.get("error").and_then(Value::as_bool).unwrap_or(false);
    let c = match got {
        Err(e) => {
            println!(
                "{name:28} {:>7.1} ms  error: {e:#}",
                took.as_secs_f64() * 1e3
            );
            let msg = format!("{e:#}");
            for a in strs(&want["absent"]) {
                if msg.contains(&a) {
                    bad(format!("the error message shows {a:?}"));
                }
            }
            if !wants_error {
                bad(format!("did not read: {e:#}"));
            }
            return;
        }
        Ok(c) => c,
    };
    println!(
        "{name:28} {:>7.1} ms  {} | {} tables, {} values, {} placeholders, {} warnings{}",
        took.as_secs_f64() * 1e3,
        c.detail
            .clone()
            .unwrap_or_else(|| format!("{:?}", c.kind.unwrap())),
        c.tables.len(),
        c.values.len(),
        c.placeholders.len(),
        c.warnings.len(),
        if c.warnings.is_empty() {
            String::new()
        } else {
            format!(" ({})", c.warnings.join("; "))
        }
    );
    if wants_error {
        bad("read, but should have been refused".into());
    }
    for s in strs(&want["contains"]) {
        if !c.contains(&s) {
            bad(format!("text does not hold {s:?}"));
        }
    }
    for s in strs(&want["absent"]) {
        if c.text.contains(&s) || c.values.iter().any(|(_, v)| v.contains(&s)) {
            bad(format!("holds {s:?}, which it should not"));
        }
    }
    if let Some(n) = want.get("pages").and_then(Value::as_u64)
        && c.pages != Some(n as u32)
    {
        bad(format!("pages {:?}, expected {n}", c.pages));
    }
    if want.get("sheets").is_some() && c.sheets != strs(&want["sheets"]) {
        bad(format!(
            "sheets {:?}, expected {:?}",
            c.sheets,
            strs(&want["sheets"])
        ));
    }
    if want.get("headers").is_some()
        || want.get("rows").is_some()
        || want.get("first_row").is_some()
    {
        match c.tables.first() {
            None => {
                if want.get("rows").and_then(Value::as_u64).unwrap_or(1) != 0 {
                    bad("no table".into())
                }
            }
            Some(t) => {
                if want.get("headers").is_some() && t.headers != strs(&want["headers"]) {
                    bad(format!(
                        "headers {:?}, expected {:?}",
                        t.headers,
                        strs(&want["headers"])
                    ));
                }
                if let Some(n) = want.get("rows").and_then(Value::as_u64)
                    && t.rows.len() as u64 != n
                {
                    bad(format!("{} rows, expected {n}", t.rows.len()));
                }
                if want.get("first_row").is_some() {
                    let fr = strs(&want["first_row"]);
                    match t.rows.first() {
                        Some(r) if *r == fr => {}
                        r => bad(format!("first row {r:?}, expected {fr:?}")),
                    }
                }
            }
        }
    }
    if let Some(vals) = want.get("values").and_then(Value::as_object) {
        for (k, v) in vals {
            let v = v.as_str().unwrap_or_default();
            match c.value(k) {
                Some(g) if g == v => {}
                g => bad(format!("value {k:?} is {g:?}, expected {v:?}")),
            }
        }
    }
    if let Some(cells) = want.get("cells").and_then(Value::as_object) {
        for (k, v) in cells {
            let v = v.as_str().unwrap_or_default();
            match c.value(k) {
                Some(g) if g == v => {}
                g => bad(format!("cell for {k:?} shows {g:?}, Excel shows {v:?}")),
            }
        }
    }
    for ph in strs(&want["placeholders"]) {
        if !c.placeholders.contains(&ph) {
            bad(format!(
                "placeholder {ph:?} not found in {:?}",
                c.placeholders
            ));
        }
    }
    for t in strs(&want["absent_tables"]) {
        if c.tables.iter().any(|x| {
            x.headers
                .iter()
                .chain(x.rows.iter().flatten())
                .any(|h| h.contains(&t))
        }) {
            bad(format!("a table holds {t:?}, which is not a table"));
        }
    }
    if let Some(fields) = want.get("fields") {
        #[cfg(feature = "pdf")]
        {
            let bytes = std::fs::read(&p).unwrap();
            let got: Vec<String> = pneumatic::pdf::form_field_kinds(&bytes)
                .unwrap_or_default()
                .into_iter()
                .map(|f| f.0)
                .collect();
            for f in strs(fields) {
                if !got.contains(&f) {
                    bad(format!("form field {f:?} not found in {got:?}"));
                }
            }
        }
        let _ = fields;
    }
    if let Some(fill) = want.get("fill").and_then(Value::as_object) {
        let values: Values = office::values(
            fill.iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_string())),
        );
        let rows: Vec<Values> = want
            .get("rows")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .map(|r| {
                        office::values(r.as_object().unwrap().iter().map(|(k, v)| {
                            (
                                format!("row.{k}"),
                                v.as_str().unwrap_or_default().to_string(),
                            )
                        }))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let out = dir.join("filled").join(name);
        let r = catch_unwind(AssertUnwindSafe(|| {
            office::fill_template(&p, &out, &values, &rows)
        }));
        match r {
            Err(_) => bad("PANICKED while filling".into()),
            Ok(Err(e)) => bad(format!("fill failed: {e:#}")),
            Ok(Ok(report)) => match office::open(&out) {
                Err(e) => bad(format!("the filled file does not read back: {e:#}")),
                Ok(back) => {
                    for (k, v) in &values {
                        let shown = v.replace('\n', " ");
                        if !back.contains(v) && !back.contains(&shown) {
                            // a PDF check box or choice shows the value its field allows
                            if back.value(k).is_none() {
                                bad(format!("{k:?} = {v:?} is not in the filled file"));
                            }
                        }
                    }
                    for r in &rows {
                        for v in r.values() {
                            if !back.contains(v) {
                                bad(format!("row value {v:?} is not in the filled file"));
                            }
                        }
                    }
                    if !back.placeholders.is_empty() {
                        bad(format!(
                            "placeholders left after the fill: {:?} (report {report:?})",
                            back.placeholders
                        ));
                    }
                    println!("{:28}            filled: {}", "", report.filled.join(", "));
                }
            },
        }
    }
}

#[test]
fn edge_files_read_as_their_makers_wrote_them() {
    let Some(dir) = std::env::var_os("PNEUMATIC_EDGE_DIR") else {
        eprintln!("PNEUMATIC_EDGE_DIR is not set: run scripts/make-edge-files.py first");
        return;
    };
    let dir = Path::new(&dir);
    let expected: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("expected.json")).unwrap()).unwrap();
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let mut problems = Vec::new();
    for (name, want) in expected.as_object().unwrap() {
        if !dir.join(name).exists() {
            problems.push(format!("{name}: the script did not make it"));
            continue;
        }
        check_file(dir, name, want, &mut problems);
    }
    std::panic::set_hook(hook);
    if !problems.is_empty() {
        panic!(
            "{} problem(s):\n  {}",
            problems.len(),
            problems.join("\n  ")
        );
    }
}

/// Fills an HL7 message, a FHIR Patient and a C-CDA document with values that hold every
/// character those formats escape, and writes them to PNEUMATIC_EDGE_DIR/validate/ for the
/// official checkers (HAPI's HL7 v2 parser and FHIR validator; see
/// `scripts/validate-healthcare-files.sh`). Each must also read back with the same values.
#[test]
fn filled_healthcare_files_for_the_official_validators() {
    let Some(dir) = std::env::var_os("PNEUMATIC_EDGE_DIR") else {
        return;
    };
    let out = Path::new(&dir).join("validate");
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let tricky = "O'Brien | Ñúñez ^ & ~ \\ <Jr> \"Bo\"";
    let values = office::values([
        ("patient name", tricky),
        ("family", tricky),
        ("given", "Zoë"),
        ("mrn", "MRN-000101"),
        ("birth date", "1958-03-14"),
        ("urgent", "true"),
    ]);
    let templates: &[(&str, &str)] = &[
        (
            "patient-template.hl7",
            "MSH|^~\\&|LAB|HOSP|EHR|HOSP|20261222073000||ADT^A08^ADT_A01|MSG0001|P|2.5.1\r\
             EVN|A08|20261222073000\r\
             PID|1||{{mrn}}^^^HOSP^MR||{{family}}^{{given}}||19580314|F\r\
             PV1|1|I|4W^412^1\r",
        ),
        (
            "patient-template.json",
            r#"{"resourceType":"Patient","id":"p1","identifier":[{"system":"http://hospital.example.org/mrn","value":"{{mrn}}"}],"active":{{urgent}},"name":[{"family":"{{family}}","given":["{{given}}"]}],"gender":"female","birthDate":"{{birth date}}"}"#,
        ),
    ];
    for (name, t) in templates {
        let p = out.join(name);
        office::write_file(&p, t.as_bytes()).unwrap();
        let filled = out.join(name.replace("-template", ""));
        office::fill_template(&p, &filled, &values, &[]).unwrap();
        std::fs::remove_file(&p).unwrap();
        let back = office::open(&filled).unwrap();
        assert!(office::validate(&filled).unwrap().is_empty(), "{name}");
        assert!(back.contains(tricky), "{name}: {}", back.text);
    }
    // the C-CDA sample, with a tricky name put in
    let cda = std::fs::read_to_string(root.join("test-scripts/office/discharge-summary.xml"))
        .unwrap()
        .replacen("<family>Example</family>", "<family>{{family}}</family>", 1);
    let p = out.join("discharge-template.xml");
    office::write_file(&p, cda.as_bytes()).unwrap();
    let filled = out.join("discharge-summary.xml");
    office::fill_template(&p, &filled, &values, &[]).unwrap();
    std::fs::remove_file(&p).unwrap();
    assert!(office::open(&filled).unwrap().contains(tricky));
    assert!(office::validate(&filled).unwrap().is_empty());
    for f in ["lab-result.hl7", "patient-bundle.json"] {
        std::fs::copy(root.join("test-scripts/office").join(f), out.join(f)).unwrap();
    }
}

/// Where the time goes reading a big workbook: `PNEUMATIC_PROFILE_XLSX=/path/big.xlsx`.
#[test]
fn profile_a_big_workbook() {
    let Some(p) = std::env::var_os("PNEUMATIC_PROFILE_XLSX") else {
        return;
    };
    use pneumatic::office::xlsx::Workbook;
    let bytes = std::fs::read(&p).unwrap();
    let t = Instant::now();
    let wb = Workbook::read(&bytes).unwrap();
    println!("Workbook::read  {:?}", t.elapsed());
    let t = Instant::now();
    let s = wb.sheet("").unwrap();
    println!(
        "sheet()         {:?} ({} cells)",
        t.elapsed(),
        s.cells.len()
    );
    let t = Instant::now();
    let tb = s.table();
    println!("table()         {:?} ({} rows)", t.elapsed(), tb.rows.len());
    let t = Instant::now();
    let l = s.labels();
    println!("labels()        {:?} ({})", t.elapsed(), l.len());
    let t = Instant::now();
    let txt: usize = s.cells.values().map(|c| c.text().len()).sum();
    println!("cell texts      {:?} ({txt} bytes)", t.elapsed());
    let t = Instant::now();
    let c = office::open(&p).unwrap();
    println!(
        "office::open    {:?} ({} values)",
        t.elapsed(),
        c.values.len()
    );
    let t = Instant::now();
    let c2 = c.clone();
    println!("clone           {:?}", t.elapsed());
    drop(c2);
}

/// The files the demo site's downloads page offers (the ones `test-scripts/office-browser`
/// saves in a browser) read the same here: 12 orders in the PDF, the CSV and the workbook, with
/// the columns the page's report table has.
#[test]
fn the_demo_sites_downloads_read_as_the_page_shows_them() {
    use pneumatic::demo::{file, report_rows};
    let n = report_rows().len();
    assert_eq!(n, 12);
    for (name, kind) in [
        ("report.pdf", office::Kind::Pdf),
        ("orders.csv", office::Kind::Csv),
        ("orders.xlsx", office::Kind::Excel),
    ] {
        let f = file(name).unwrap();
        let c = office::read_bytes(Path::new(name), kind, &f.bytes).unwrap();
        let t = c.first_table().unwrap_or_else(|e| panic!("{name}: {e:#}"));
        assert_eq!(t.rows.len(), n, "{name}: {t:?}");
        for h in ["Order", "Customer", "Region", "Amount"] {
            assert!(
                t.column_index(h).is_some(),
                "{name}: no {h} column in {:?}",
                t.headers
            );
        }
    }
    let letter = file("letter.docx").unwrap();
    let c =
        office::read_bytes(Path::new("letter.docx"), office::Kind::Word, &letter.bytes).unwrap();
    assert!(c.contains("Order confirmation"), "{}", c.text);
}
