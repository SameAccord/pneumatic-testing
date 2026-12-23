//! pneumatic-codegen's check toolbar in a real browser, on the fixture's sign-in page: a text
//! check (and a "contains" one typed into the editor), a field's value, a visible button and
//! the title, all picked with the mouse the way a person does it. Picking must not press the
//! page's button, the toolbar's own clicks and keys must not become steps, and the checks it
//! records must pass when replayed on a fresh page.
//!
//! Skipped (with a note) when no Chrome or Edge is installed.

use std::time::Duration;

use chromiumoxide::cdp::js_protocol::runtime::{AddBindingParams, EventBindingCalled};
use futures::StreamExt;
use pneumatic::codegen::{self, Action};
use pneumatic::{ClickOptions, Driver, LaunchOptions, Tab, expect, expect_page};

const STEP_WAIT: Duration = Duration::from_millis(250);

/// The middle of an element of the toolbar (a button by its label), or of the page.
async fn centre(tab: &Tab, js_element: &str) -> (f64, f64) {
    let v = tab
        .eval(&format!(
            "(() => {{ const r = ({js_element}).getBoundingClientRect(); return [r.x + r.width / 2, r.y + r.height / 2]; }})()"
        ))
        .await
        .unwrap();
    (v[0].as_f64().unwrap(), v[1].as_f64().unwrap())
}

async fn click_at(tab: &Tab, js_element: &str) {
    let (x, y) = centre(tab, js_element).await;
    tab.mouse_move(x, y, 3).await.unwrap();
    tab.mouse_click(x, y, &ClickOptions::default())
        .await
        .unwrap();
    tokio::time::sleep(STEP_WAIT).await;
}

fn toolbar(label: &str) -> String {
    format!(
        "Array.from(window.__pneumaticRecorder.ui().querySelectorAll('button')).find(b => b.textContent === {label:?})"
    )
}

fn page_el(css: &str) -> String {
    format!("document.querySelector({css:?})")
}

#[tokio::test]
async fn checks_are_picked_with_the_mouse_and_pass_on_replay() {
    if pneumatic::driver::find_chrome().is_none() {
        eprintln!("no Chrome or Edge found: skipping the browser checks");
        return;
    }
    let (addr, _task) = pneumatic::fixture::serve("127.0.0.1:0").await.unwrap();
    let url = format!("http://{addr}/");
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
    tab.goto(&url).await.unwrap();
    tab.fill("#username", "qa.user").await.unwrap();
    tokio::time::sleep(STEP_WAIT).await;

    // Text on the heading, added as it is
    click_at(&tab, &toolbar("Text")).await;
    click_at(&tab, &page_el("h1")).await;
    click_at(&tab, &toolbar("Add check")).await;
    // Value of the user field
    click_at(&tab, &toolbar("Value")).await;
    click_at(&tab, &page_el("#username")).await;
    // Visible on the sign-in button: picking it must not sign in
    click_at(&tab, &toolbar("Visible")).await;
    click_at(&tab, &page_el("#signin")).await;
    // Text again, typed down to a part of it in the editor, Enter adds it
    click_at(&tab, &toolbar("Text")).await;
    click_at(&tab, &page_el("h1")).await;
    for k in ["S", "i", "g", "n", "Enter"] {
        tab.press(k).await.unwrap();
    }
    tokio::time::sleep(STEP_WAIT).await;
    // picking, then cancelled with Escape: nothing added, the key is no step
    click_at(&tab, &toolbar("Visible")).await;
    tab.press("Escape").await.unwrap();
    click_at(&tab, &toolbar("Title")).await;
    // the toolbar can move out of the way
    click_at(&tab, &toolbar("\u{21c5}")).await;

    // the sign-in click would have navigated away (after 300 ms)
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(
        tab.eval("location.pathname").await.unwrap().as_str(),
        Some("/"),
        "picking pressed the page's button"
    );

    let mut raw = Vec::new();
    while let Ok(Some(ev)) = tokio::time::timeout(Duration::from_millis(500), events.next()).await {
        if ev.name == "__pneumaticRecord" {
            raw.push(serde_json::from_str::<Action>(&ev.payload).unwrap());
        }
    }
    let steps = codegen::coalesce(&raw);
    let got: Vec<(&str, &str, &str)> = steps
        .iter()
        .map(|a| {
            (
                a.action.as_str(),
                a.selector.as_deref().unwrap_or_default(),
                a.value.as_deref().unwrap_or_default(),
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            ("fill", "role=textbox[name=\"User\"]", "qa.user"),
            // a text check's selector does not name the text it checks
            ("expect_text", "#app > h1", "Sign in"),
            ("expect_value", "role=textbox[name=\"User\"]", "qa.user"),
            ("expect_visible", "role=button[name=\"Sign in\"]", ""),
            ("expect_contains", "#app > h1", "Sign"),
            ("expect_title", "", "Fixture Records"),
        ],
        "{raw:#?}"
    );

    let code = codegen::generate(&url, &steps, "sign in checks");
    assert!(
        code.contains("use pneumatic_test::{TestContext, expect};"),
        "{code}"
    );
    assert!(
        code.contains(".to_contain_text(\"Sign\").await?;"),
        "{code}"
    );
    assert!(!code.contains("add assertions"), "{code}");

    // replay on a fresh page, without the recorder: every check passes
    let replay = driver.new_tab().await.unwrap();
    replay.goto(&url).await.unwrap();
    for a in &steps {
        let sel = a.selector.as_deref().unwrap_or_default();
        let v = a.value.as_deref().unwrap_or_default();
        match a.action.as_str() {
            "fill" => replay.fill(sel, v).await.unwrap(),
            "expect_text" => expect(&replay, sel).to_have_text(v).await.unwrap(),
            "expect_contains" => expect(&replay, sel).to_contain_text(v).await.unwrap(),
            "expect_value" => expect(&replay, sel).to_have_value(v).await.unwrap(),
            "expect_visible" => expect(&replay, sel).to_be_visible().await.unwrap(),
            "expect_title" => expect_page(&replay).to_have_title(v).await.unwrap(),
            other => panic!("unexpected step {other}"),
        }
    }
    let _ = driver.close().await;
}
