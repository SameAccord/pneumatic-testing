//! pneumatic-codegen's recorder in a real browser, on the fixture's `/drag-upload` page: a pointer
//! drag in a sortable list, an HTML5 drag and drop, a slider drag, an upload of two files and
//! an upload through a button that opens a hidden file input. The recorder sees the driver's
//! input exactly as it would a person's (the browser marks it trusted). The steps it records
//! are checked, then replayed on a fresh page the way the generated code does it, and the page
//! must end in the same state.
//!
//! Skipped (with a note) when no Chrome or Edge is installed.

use std::path::{Path, PathBuf};
use std::time::Duration;

use chromiumoxide::cdp::browser_protocol::page::SetInterceptFileChooserDialogParams;
use chromiumoxide::cdp::js_protocol::runtime::{AddBindingParams, EventBindingCalled};
use futures::StreamExt;
use pneumatic::codegen::{self, Action};
use pneumatic::{Driver, LaunchOptions, Tab};

const STEP_WAIT: Duration = Duration::from_millis(300);

async fn state(tab: &Tab) -> String {
    tab.eval("document.getElementById('state').textContent")
        .await
        .unwrap()
        .as_str()
        .unwrap_or_default()
        .to_string()
}

/// One step as the generated Rust test runs it (`upload_file` joins the uploads folder).
async fn play(tab: &Tab, a: &Action, uploads: &Path) {
    let sel = a.selector.as_deref().unwrap_or_default();
    let opts = Default::default();
    match a.action.as_str() {
        "drag" => tab
            .drag_to(sel, a.value.as_deref().unwrap(), &opts)
            .await
            .unwrap(),
        "drag_by" => {
            let n = |i: usize| a.values[i].parse::<f64>().unwrap();
            tab.drag_by(sel, n(0), n(1), &opts).await.unwrap()
        }
        "upload" => {
            let files: Vec<PathBuf> = a.values.iter().map(|v| uploads.join(v)).collect();
            tab.set_input_files(sel, &files).await.unwrap()
        }
        "click" => tab.click(sel).await.unwrap(),
        other => panic!("unexpected step {other}"),
    }
    tokio::time::sleep(STEP_WAIT).await;
}

#[tokio::test]
async fn drags_and_uploads_are_recorded_and_replay_the_same() {
    if pneumatic::driver::find_chrome().is_none() {
        eprintln!("no Chrome or Edge found: skipping the browser checks");
        return;
    }
    let (addr, _task) = pneumatic::fixture::serve("127.0.0.1:0").await.unwrap();
    let url = format!("http://{addr}/drag-upload");
    let uploads =
        std::env::temp_dir().join(format!("pneumatic-rec-uploads-{}", std::process::id()));
    std::fs::create_dir_all(&uploads).unwrap();
    for (name, body) in [
        ("notes.txt", "synthetic"),
        ("rows.csv", "a,b\n1,2\n"),
        ("scan.png", "x"),
    ] {
        std::fs::write(uploads.join(name), body).unwrap();
    }
    let driver = Driver::launch(LaunchOptions {
        timeout: Duration::from_secs(15),
        no_sandbox: std::env::var_os("CI").is_some() && cfg!(target_os = "linux"),
        headless: std::env::var_os("PNEUMATIC_TEST_HEADED").is_none(),
        ..LaunchOptions::default()
    })
    .await
    .unwrap();

    // record, as pneumatic-codegen sets it up
    let tab = driver.new_tab().await.unwrap();
    let page = tab.page().clone();
    let mut events = page.event_listener::<EventBindingCalled>().await.unwrap();
    page.execute(AddBindingParams::new("__pneumaticRecord"))
        .await
        .unwrap();
    page.evaluate_on_new_document(pneumatic::tab::pneumatic_js())
        .await
        .unwrap();
    page.evaluate_on_new_document(codegen::RECORDER_JS)
        .await
        .unwrap();
    // a person picks files in the chooser the button opens; here the chooser is held instead
    page.execute(SetInterceptFileChooserDialogParams::new(true))
        .await
        .unwrap();
    tab.goto(&url).await.unwrap();
    let opts = Default::default();
    tab.drag_to("#list li:nth-child(1)", "#list li:nth-child(3)", &opts)
        .await
        .unwrap();
    tokio::time::sleep(STEP_WAIT).await;
    tab.drag_to("#task", "#lane-done", &opts).await.unwrap();
    tokio::time::sleep(STEP_WAIT).await;
    tab.drag_by("#knob", 60.0, 0.0, &opts).await.unwrap();
    tokio::time::sleep(STEP_WAIT).await;
    // a press that hardly moves is a click
    tab.drag_by("#list li:nth-child(4)", 2.0, 1.0, &opts)
        .await
        .unwrap();
    tokio::time::sleep(STEP_WAIT).await;
    tab.set_input_files(
        "#attachments",
        &[uploads.join("notes.txt"), uploads.join("rows.csv")],
    )
    .await
    .unwrap();
    tokio::time::sleep(STEP_WAIT).await;
    tab.click("#attach-scan").await.unwrap();
    tokio::time::sleep(STEP_WAIT).await;
    tab.set_input_files("#scan", &[uploads.join("scan.png")])
        .await
        .unwrap();
    tokio::time::sleep(STEP_WAIT).await;
    let recorded_state = state(&tab).await;

    let mut raw = Vec::new();
    while let Ok(Some(ev)) = tokio::time::timeout(Duration::from_millis(500), events.next()).await {
        if ev.name == "__pneumaticRecord" {
            let mut a: Action = serde_json::from_str(&ev.payload).unwrap();
            if a.action == "upload" {
                codegen::upload_from(&mut a, codegen::UPLOAD_DIR);
            }
            raw.push(a);
        }
    }
    let steps = codegen::coalesce(&raw);
    // (action, selector, what: drop target, offset or file names)
    let got: Vec<(&str, &str, String)> = steps
        .iter()
        .map(|a| {
            let what = match a.action.as_str() {
                "upload" | "drag_by" => a.values.join(","),
                _ => a.value.clone().unwrap_or_default(),
            };
            (
                a.action.as_str(),
                a.selector.as_deref().unwrap_or_default(),
                what,
            )
        })
        .collect();
    let names: Vec<(&str, &str)> = got.iter().map(|g| (g.0, g.2.as_str())).collect();
    // no stray clicks: not after the sortable drag, not the button that opened the chooser
    assert_eq!(
        names,
        [
            ("drag", "testid=\"item-gamma\""),
            ("drag", "testid=\"lane-done\""),
            ("drag_by", "60,0"),
            ("click", ""),
            ("upload", "notes.txt,rows.csv"),
            ("upload", "scan.png"),
        ],
        "{raw:#?}"
    );
    let sels: Vec<&str> = got.iter().map(|g| g.1).collect();
    assert_eq!(
        sels[..4],
        [
            "testid=\"item-alpha\"",
            "text=\"Sample task\"",
            "role=slider[name=\"Volume\"]",
            "testid=\"item-delta\"",
        ]
    );
    // the file inputs get stable selectors too (a label, an aria-label), not CSS paths
    for s in &sels[4..] {
        assert!(!s.contains(">") && !s.contains("nth"), "{s}");
    }
    assert_eq!(steps[4].value.as_deref(), Some(codegen::UPLOAD_DIR));
    assert!(
        recorded_state.contains("order=Beta,Gamma,Alpha,Delta")
            && recorded_state.contains("task=lane-done")
            && recorded_state.contains("volume=60")
            && recorded_state.contains("attachments=notes.txt:9,rows.csv:8")
            && recorded_state.contains("scan=scan.png:1"),
        "{recorded_state}"
    );

    // the generated test writes every step (no `unsupported` lines, the uploads folder declared)
    let code = codegen::generate(&url, &steps, "drag upload");
    assert!(!code.contains("unsupported"), "{code}");
    assert!(code.contains("UPLOAD_DIR"), "{code}");
    assert!(!code.contains("Attach scan"), "{code}");

    // replay on a fresh page, without the recorder
    let replay = driver.new_tab().await.unwrap();
    replay.goto(&url).await.unwrap();
    for a in &steps {
        play(&replay, a, &uploads).await;
    }
    assert_eq!(state(&replay).await, recorded_state);
    let _ = driver.close().await;
    let _ = std::fs::remove_dir_all(&uploads);
}
