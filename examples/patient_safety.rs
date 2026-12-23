//! The patient-safety checks in a real browser, against the fixture ward view.
//!
//! ```text
//! cargo run --example patient_safety [-- --exe PATH] [--verbose]
//! ```
//!
//! Runs every check twice: on `/ward?bugs=1`, where each must find its bugs, and on `/ward`,
//! where each must find nothing. Fails on the first check that does not.
//!
//! 1. Wrong patient: switch between three test patients (one at a time, then rapidly) and
//!    print after each switch.
//! 2. Printout: print the longest chart through the page's own Print button and check every
//!    page for the name, MRN and print time, whole rows and repeated headers.
//! 3. Times: in America/Chicago, for each edge case of 2026 (both clock changes, midnight, the
//!    next leap day, the year end) stop the fake clock 40 minutes after the edge, open the
//!    chart and check every "Given" and "Next due" time.
//! 4. Names: the awkward names through display, sorting, search and the printed list.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context as _, Result, bail, ensure};
use pneumatic::patient::names::{self, NameList, SearchOptions};
use pneumatic::patient::print::{self, PrintOptions, PrintRules};
use pneumatic::patient::switch::{self, Screen, SwitchBy, SwitchOptions};
use pneumatic::patient::times::{self, Order, TimeEvent, TimeRules};
use pneumatic::patient::{Patient, SafetyReport};
use pneumatic::{Driver, LaunchOptions, Tab, fixture};

#[tokio::main]
async fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let (mut exe, mut verbose) = (None::<PathBuf>, false);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--exe" => exe = Some(args.next().context("--exe PATH")?.into()),
            "--verbose" | "-v" => verbose = true,
            other => bail!("unknown argument {other}"),
        }
    }
    let (addr, _server) = fixture::serve("127.0.0.1:0").await?;
    let driver = Driver::launch(LaunchOptions {
        executable: exe,
        ..Default::default()
    })
    .await?;
    let mut failed = Vec::new();
    for bugs in [true, false] {
        let url = format!("http://{addr}/ward{}", if bugs { "?bugs=1" } else { "" });
        println!("\n== {url}");
        for (name, expect, report) in run(&driver, &url).await? {
            let ids: BTreeSet<&str> = report.findings.iter().map(|f| f.id.as_str()).collect();
            let ok = if bugs {
                expect.iter().all(|e| ids.contains(e))
            } else {
                report.ok()
            };
            println!(
                "{} {name}: {} finding(s) {:?}, {} checked",
                if ok { "ok  " } else { "FAIL" },
                report.findings.len(),
                ids,
                report.checked.len()
            );
            if verbose || !ok {
                print!("{}", report.summary(40));
            }
            if !ok {
                let missing: Vec<&&str> = expect.iter().filter(|e| !ids.contains(**e)).collect();
                failed.push(if bugs {
                    format!("{name} on the buggy page did not find {missing:?}")
                } else {
                    format!("{name} on the clean page reported {ids:?}")
                });
            }
        }
    }
    driver.close().await?;
    ensure!(failed.is_empty(), "{}", failed.join("\n"));
    println!("\nall patient-safety checks behaved");
    Ok(())
}

fn ward_patients() -> Vec<Patient> {
    fixture_ward()
        .iter()
        .map(|(n, m, _, marker)| Patient::new(*n, *m).markers(&[marker]))
        .collect()
}

fn fixture_ward() -> &'static [(&'static str, &'static str, &'static str, &'static str)] {
    &[
        ("Example, Alice", "MRN-1001", "1984-03-12", "Warfarin"),
        (
            "Sample, Bruno",
            "MRN-1002",
            "1979-11-02",
            "Insulin glargine",
        ),
        ("Demo, Chandra", "MRN-1003", "1991-07-25", "Levetiracetam"),
    ]
}

type Outcome = (&'static str, Vec<&'static str>, SafetyReport);

async fn run(driver: &Driver, url: &str) -> Result<Vec<Outcome>> {
    let mut out = Vec::new();
    let patients = ward_patients();

    // 1. wrong patient
    let tab = driver.new_tab().await?;
    tab.goto(url).await?;
    let mut o = SwitchOptions::new(
        Screen::new("#banner")
            .region("medications", "#meds tbody")
            .id_attr("data-patient-id"),
        SwitchBy::Click("#patients tr[data-mrn='{mrn}']".into()),
    );
    o.print = true;
    o.print_button = Some("#print".into());
    out.push((
        "wrong patient",
        vec!["switch.mixed", "switch.wrong-patient", "print.missing-name"],
        switch::check(&tab, &patients, &o).await?,
    ));
    tab.close().await?;

    // 2. printout
    let tab = driver.new_tab().await?;
    tab.goto(url).await?;
    open(&tab, "MRN-1001").await?;
    let grid = tab.read_grid("#meds", None).await?;
    let pdf_bytes = print::print_via(&tab, "#print", &PrintOptions::default()).await?;
    save(url, "chart", &pdf_bytes)?;
    let pdf = pneumatic::pdf::read(&pdf_bytes)?;
    let mut rules = PrintRules::for_patient(patients[0].clone());
    rules.others = patients[1..].to_vec();
    rules.rows = print::rows_from_grid(&grid);
    rules.headers = grid.headers.clone();
    let mut r = print::check(&pdf, &rules);
    ensure!(
        pdf.pages >= 2,
        "the chart printed on {} page(s); the per-page rules need more",
        pdf.pages
    );
    r.checked.push(format!("{} pages", pdf.pages));
    out.push((
        "printout",
        vec![
            "print.missing-name",
            "print.missing-mrn",
            "print.missing-time",
            "print.headers-missing",
        ],
        r,
    ));
    tab.close().await?;

    // 3. clock changes, midnight, leap day, year end
    let tab = driver.new_tab().await?;
    tab.set_timezone("America/Chicago").await?;
    tab.goto(url).await?;
    let cases = times::edge_cases(&tab, 2026).await?;
    ensure!(
        cases.len() == 5,
        "expected 5 edge cases in Chicago, got {cases:?}"
    );
    let meds_ago: Vec<(String, i64)> = {
        // the fixture gives doses 10, 40, 70... minutes before now; read the order back
        // from the API so the example does not repeat the fixture's list
        let v = tab
            .eval("fetch('/api/ward/meds?mrn=MRN-1001').then(r => r.json())")
            .await?;
        v.as_array()
            .context("meds")?
            .iter()
            .map(|m| {
                (
                    m["drug"].as_str().unwrap_or("").to_string(),
                    m["ago"].as_i64().unwrap_or(0),
                    m["every"].as_i64().unwrap_or(0),
                )
            })
            .map(|(d, a, e)| (format!("{d}|{e}"), a))
            .collect()
    };
    let mut all = SafetyReport::new("times");
    for case in &cases {
        case.start(&tab).await?;
        tab.clock()
            .fast_forward(Duration::from_millis(
                (case.edge_ms - case.start_ms) as u64 + 40 * 60_000,
            ))
            .await?;
        tab.goto(url).await?;
        let now = tab.clock().state().await?.context("clock")?.time_ms;
        open(&tab, "MRN-1001").await?;
        let mut given = Vec::new();
        let mut due = Vec::new();
        for (key, ago) in &meds_ago {
            let (drug, every) = key.split_once('|').unwrap();
            let at = now - ago * 60_000;
            given.push(TimeEvent::new(drug, at));
            due.push(TimeEvent::new(drug, at + every.parse::<i64>()? * 3_600_000));
        }
        let shown_given = times::read_shown(&tab, "#meds", "Drug", "Given").await?;
        let shown_due = times::read_shown(&tab, "#meds", "Drug", "Next due").await?;
        let mut r = times::check(
            &tab,
            &given,
            &shown_given,
            &TimeRules::new("MM/DD/YYYY HH:mm").order(Order::Desc),
        )
        .await?;
        r.merge(times::check(&tab, &due, &shown_due, &TimeRules::new("MM/DD/YYYY HH:mm")).await?);
        for f in &mut r.findings {
            f.evidence = format!("[{}] {}", case.id, f.evidence);
        }
        all.merge(r);
    }
    out.push((
        "times",
        vec!["times.wrong", "times.ambiguous", "times.order"],
        all,
    ));
    tab.close().await?;

    // 4. awkward names
    let tab = driver.new_tab().await?;
    tab.goto(url).await?;
    let awkward = names::awkward_patients();
    let mut r = names::check_display(
        &tab,
        &awkward,
        &NameList::new("#patients tbody tr", ".name", ".mrn"),
    )
    .await?;
    r.merge(names::check_sorted(&tab, "#patients tbody .name", "en-US", false).await?);
    r.merge(
        names::check_search(
            &tab,
            &awkward,
            &SearchOptions {
                field: "#search".into(),
                live: true,
                results: "#patients tbody".into(),
                wait_ms: 1500,
                ..SearchOptions::default()
            },
        )
        .await?,
    );
    tab.fill("#search", "").await?;
    let list_pdf = print::print_via(&tab, "#print-list", &PrintOptions::default()).await?;
    save(url, "list", &list_pdf)?;
    let pdf = pneumatic::pdf::read(&list_pdf)?;
    r.merge(names::check_print(&pdf, &awkward));
    out.push((
        "names",
        vec![
            "names.escaped",
            "names.encoding",
            "names.sort",
            "names.search",
            "names.clipped",
            "names.bidi",
        ],
        r,
    ));
    tab.close().await?;
    Ok(out)
}

/// Keep a printout for a look when `PATIENT_SAFETY_PDFS` names a folder.
fn save(url: &str, what: &str, bytes: &[u8]) -> Result<()> {
    if let Some(dir) = std::env::var_os("PATIENT_SAFETY_PDFS") {
        let dir = PathBuf::from(dir);
        std::fs::create_dir_all(&dir)?;
        let kind = if url.contains("bugs=1") {
            "bugs"
        } else {
            "clean"
        };
        std::fs::write(dir.join(format!("{what}-{kind}.pdf")), bytes)?;
    }
    Ok(())
}

/// Open a patient and wait for their medications.
async fn open(tab: &Tab, mrn: &str) -> Result<()> {
    tab.click(&format!("#patients tr[data-mrn='{mrn}']"))
        .await?;
    tab.wait_for_function(&format!(
        "document.querySelectorAll(\"#meds tbody tr[data-patient-id='{mrn}']\").length > 0"
    ))
    .await?;
    Ok(())
}
