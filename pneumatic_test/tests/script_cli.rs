//! The `pneumatic-script` command: reading scripts, explaining them, handing options to the
//! runner, and (with a browser) running the example scripts against the demo sites.

use std::path::PathBuf;
use std::process::{Command, Output};

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_pneumatic-script"))
}

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

fn temp(name: &str, body: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("pn-cli-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join(format!("{name}.pn"));
    std::fs::write(&f, body).unwrap();
    f
}

#[test]
fn check_reads_every_example() {
    let o = bin()
        .arg(root().join("test-scripts"))
        .arg("--check")
        .output()
        .unwrap();
    let t = text(&o);
    assert!(o.status.success(), "{t}");
    assert!(t.starts_with("OK: "), "{t}");
    assert!(t.contains("3 recipe(s), 2 data set(s)"), "{t}");
}

#[test]
fn check_lists_problems_with_their_lines() {
    let f = temp("bad", "Test: typo\n  Clik Save\n  Check the weather\n");
    let o = bin().arg(&f).arg("--check").output().unwrap();
    let t = text(&o);
    assert_eq!(o.status.code(), Some(1), "{t}");
    assert!(t.contains("2 problem(s) in the scripts"), "{t}");
    assert!(
        t.contains("bad.pn:2: I don't know how to \"Clik Save\". Did you mean \"Click ...\"?"),
        "{t}"
    );
    assert!(
        t.contains("bad.pn:3: I don't know how to check \"the weather\""),
        "{t}"
    );
}

#[test]
fn explain_shows_each_line() {
    let o = bin()
        .arg(root().join("test-scripts/ward/patients.pn"))
        .arg("--explain")
        .output()
        .unwrap();
    let t = text(&o);
    assert!(o.status.success(), "{t}");
    assert!(
        t.contains("Ward desk patients: Every patient's chart opens"),
        "{t}"
    );
    assert!(
        t.contains("once for each of the 5 rows of patients, as {patient}"),
        "{t}"
    );
    assert!(
        t.contains("pick a row of patients whose unit is \"Oncology\" as {patient}"),
        "{t}"
    );
    // a single file brings its folder's recipes, not its folder's tests
    assert!(!t.contains("Ward desk medications"), "{t}");
}

#[test]
fn runner_options_come_after_the_scripts() {
    let o = bin()
        .arg(root().join("test-scripts"))
        .args(["--list", "--tag", "smoke"])
        .output()
        .unwrap();
    let t = text(&o);
    assert!(o.status.success(), "{t}");
    assert!(t.contains("Order desk: Search finds one order"), "{t}");
    assert!(
        t.contains("Ward desk medications: A new medication order starts as pending"),
        "{t}"
    );
    assert!(
        !t.contains("An order needs a medication name"),
        "--tag smoke filters: {t}"
    );

    let o = bin()
        .arg(root().join("test-scripts"))
        .arg("--no-such-option")
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(2));
    assert!(text(&o).contains("unknown option --no-such-option"));
}

#[test]
fn usage() {
    let o = bin().output().unwrap();
    assert_eq!(o.status.code(), Some(2));
    assert!(text(&o).contains("pneumatic-script SCRIPT_OR_FOLDER..."));
    let o = bin().arg("--help").output().unwrap();
    assert!(o.status.success());
    let o = bin().arg("no/such/folder").arg("--check").output().unwrap();
    assert_eq!(o.status.code(), Some(1));
    assert!(text(&o).contains("no such file or folder"));
}

/// Every example script against the demo sites in a real browser. Needs Chrome or Edge:
/// `cargo test -p pneumatic-runner --test script_cli -- --ignored --nocapture`.
#[test]
#[ignore = "needs Chrome or Edge"]
fn examples_pass_in_a_real_browser() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let cfg = pneumatic::demo::DemoConfig::new(root().join("demo-sites"));
    let (addr, _server) = rt
        .block_on(pneumatic::demo::serve("127.0.0.1:0", cfg))
        .unwrap();
    let out = std::env::temp_dir().join(format!("pn-e2e-{}", std::process::id()));
    let o = bin()
        .arg(root().join("test-scripts"))
        .args([
            "--base-url",
            &format!("http://{addr}"),
            "--workers",
            "2",
            "--output",
        ])
        .arg(&out)
        .output()
        .unwrap();
    let t = text(&o);
    println!("{t}");
    assert!(o.status.success(), "{t}");
}

/// The file examples (Word, Excel, PDF, Markdown, JSON, HL7, XML, HTML) need no browser, so they run here for real: every letter,
/// census and form is made, and holds what the spreadsheet and the lab report say.
#[test]
fn office_examples_make_their_files_without_a_browser() {
    let src = root().join("test-scripts").join("office");
    let dir = std::env::temp_dir().join(format!("pn-office-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for e in std::fs::read_dir(&src).unwrap() {
        let p = e.unwrap().path();
        if p.is_file() {
            std::fs::copy(&p, dir.join(p.file_name().unwrap())).unwrap();
        }
    }
    let o = bin()
        .current_dir(&dir)
        .arg(&dir)
        .env("PNEUMATIC_CHROME", "/nonexistent/no-browser-needed")
        .output()
        .unwrap();
    let t = text(&o);
    assert!(o.status.success(), "{t}");
    assert!(t.contains("25 passed, 0 failed"), "{t}");
    let out = dir.join("out");
    let census = pneumatic::office::open(out.join("Discharges today.docx")).unwrap();
    let table = census.first_table().unwrap();
    assert_eq!(table.rows.len(), 4);
    assert_eq!(table.rows[3][0], "Test, Dana");
    let letter = pneumatic::office::open(out.join("Discharge summary - Test, Dana.docx")).unwrap();
    assert!(
        letter.contains("Date of birth: 01/09/1949"),
        "{}",
        letter.text
    );
    assert!(letter.contains("Lisinopril 10 mg daily"), "{}", letter.text);
    assert!(letter.placeholders.is_empty());
    let results = pneumatic::office::open(out.join("Lab results - Example, Alice.xlsx")).unwrap();
    assert_eq!(results.first_table().unwrap().rows[3][0], "Glucose");
    let form = pneumatic::office::open(out.join("Intake - Demo, Chandra.pdf")).unwrap();
    assert_eq!(form.value("mrn").as_deref(), Some("MRN-000103"));
    assert_eq!(form.value("medicines reviewed").as_deref(), Some("Yes"));
    let note = pneumatic::office::open(out.join("Results note - Example, Alice.md")).unwrap();
    assert_eq!(note.first_table().unwrap().rows[3][..2], ["Glucose", "162"]);
    let referral = out.join("Referral - Example, Alice.json");
    assert!(pneumatic::office::validate(&referral).unwrap().is_empty());
    let j: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&referral).unwrap()).unwrap();
    assert_eq!(j["referral"]["birthDate"], "1958-03-14");
    assert_eq!(j["referral"]["urgent"], false);
    let _ = std::fs::remove_dir_all(&dir);
}
