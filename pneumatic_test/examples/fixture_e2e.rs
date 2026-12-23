//! End-to-end tests against the local fixture app (synthetic data only), run by the pneumatic_test
//! runner. CI runs them with the Chrome that GitHub's Ubuntu runners ship:
//!
//! ```text
//! cargo run --release --example fixture_server -- 127.0.0.1:8099 &
//! cargo run -p pneumatic-runner --example fixture_e2e -- --base-url http://127.0.0.1:8099 --no-sandbox
//! ```

use anyhow::Result;
use std::sync::Arc;
use std::time::Duration;

use pneumatic::grid::GridCompareOptions;
use pneumatic::{
    BlazorWait, ColorScheme, DialogAnswer, DragOptions, Emulation, Geolocation, State,
};
use pneumatic_test::{TestContext, TextMatch, expect};

async fn sign_in(t: &TestContext) -> Result<std::sync::Arc<pneumatic::Tab>> {
    let page = t.goto("/").await?;
    page.fill("#username", "tester").await?;
    page.click("#signin").await?;
    expect(&page, "#record").to_be_visible().await?;
    Ok(page)
}

async fn sign_in_and_search(t: TestContext) -> Result<()> {
    let page = sign_in(&t).await?;
    page.fill("#record", "REC-0042").await?;
    page.click("#go").await?;
    expect(&page, "#result .name")
        .to_have_text("Example, Alice")
        .await?;
    expect(&page, "#activity tbody tr")
        .to_have_count(500)
        .await?;
    Ok(())
}

async fn unknown_record_shows_not_found(t: TestContext) -> Result<()> {
    let page = sign_in(&t).await?;
    page.fill("#record", "REC-9999").await?;
    page.click("#go").await?;
    expect(&page, "#result")
        .to_contain_text(TextMatch::contains("Not found"))
        .await?;
    Ok(())
}

async fn blazor_search_waits_for_the_circuit(t: TestContext) -> Result<()> {
    sign_in(&t).await?;
    let page = t.goto("/blazor?delay=1500").await?;
    page.wait_for_blazor(&BlazorWait::default()).await?;
    page.fill(r#"label="Record number""#, "REC-0042").await?;
    page.click(r#"role=button[name="Search"]"#).await?;
    expect(&page, "#result")
        .to_contain_text(TextMatch::contains("Example, Alice"))
        .await?;
    Ok(())
}

async fn hardened_login_page(t: TestContext) -> Result<()> {
    // with `--scans security`, the runner scans this page after the test and fails it on a
    // finding at or above `--fail-on`
    let page = t.goto("/secure").await?;
    expect(&page, "#signin").to_be_visible().await?;
    Ok(())
}

async fn double_and_right_click(t: TestContext) -> Result<()> {
    let page = t.goto("/mouse").await?;
    page.dblclick("#dbl").await?;
    expect(&page, "#dbl").to_have_text("Double-clicked").await?;
    page.right_click("#right").await?;
    expect(&page, "#ctx").to_be_visible().await?;
    // every event came from the browser's input pipeline, not a synthetic dispatch
    expect(&page, "#log")
        .to_contain_text(TextMatch::contains("right:mousedown:2"))
        .await?;
    expect(&page, "#log")
        .not()
        .to_contain_text(TextMatch::contains("untrusted"))
        .await?;
    Ok(())
}

async fn hover_opens_the_menu(t: TestContext) -> Result<()> {
    let page = t.goto("/mouse").await?;
    page.hover("#hovermenu", None).await?;
    page.click("#menuitem").await?;
    expect(&page, "#log")
        .to_contain_text(TextMatch::contains("menu:click"))
        .await?;
    Ok(())
}

async fn drag_and_drop(t: TestContext) -> Result<()> {
    let page = t.goto("/mouse").await?;
    page.drag_to("#card", "#done", &DragOptions::default())
        .await?;
    expect(&page, "#done #card").to_be_visible().await?;
    expect(&page, "#log")
        .to_contain_text(TextMatch::contains("done:drop:card"))
        .await?;
    // a pointer-driven slider moves by an offset
    page.drag_by("#thumb", 120.0, 0.0, &DragOptions::default())
        .await?;
    expect(&page, "#value").to_have_text("120").await?;
    Ok(())
}

async fn frames_and_shadow_dom(t: TestContext) -> Result<()> {
    let page = t.goto("/frames").await?;
    page.fill("#editor >> enter-frame >> #name", "Sample")
        .await?;
    page.click("#editor >> enter-frame >> #save").await?;
    expect(&page, "#editor >> enter-frame >> #out")
        .to_have_text("Saved Sample")
        .await?;
    // a frame inside a frame
    let deep = "#editor >> enter-frame >> iframe.preview >> enter-frame >> #deep";
    page.click(deep).await?;
    expect(&page, deep).to_have_text("Deep clicked").await?;

    // plain selectors reach into open shadow roots
    let page = t.goto("/shadow").await?;
    page.fill("#who", "Sample").await?;
    page.click(r#"role=button[name="Say hello"]"#).await?;
    expect(&page, "#greet")
        .to_have_text("Hello, Sample")
        .await?;
    Ok(())
}

// `#pay` comes from the other loopback name (another site: its own process in Chrome) and
// `#receipt` inside it from the first origin again; the page script can't see into either
async fn frames_from_another_origin(t: TestContext) -> Result<()> {
    let page = t.goto("/frames/cross").await?;
    let pay = |s: &str| format!("#pay >> enter-frame >> {s}");
    page.fill(&pay("#card"), "4242 4242").await?;
    page.click(&pay("role=button[name=Pay]")).await?;
    expect(&page, &pay("#status"))
        .to_have_text("Paid with 4242 4242")
        .await?;
    let receipt = |s: &str| pay(&format!("#receipt >> enter-frame >> {s}"));
    page.fill(&receipt("#email"), "a@example.test").await?;
    page.click(&receipt("#print")).await?;
    expect(&page, &receipt("#printed"))
        .to_have_text("Printed for a@example.test")
        .await?;
    Ok(())
}

async fn upload_files(t: TestContext) -> Result<()> {
    // synthetic files in a folder of our own
    let dir = std::env::temp_dir().join(format!("pneumatic-upload-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let a = dir.join("sample-a.csv");
    let b = dir.join("sample-b.txt");
    std::fs::write(&a, "id,name\n1,Sample\n")?;
    std::fs::write(&b, "synthetic")?;

    let page = t.goto("/upload").await?;
    page.set_input_files("#one", std::slice::from_ref(&a))
        .await?;
    expect(&page, "#files")
        .to_have_text("one:sample-a.csv:17")
        .await?;
    // a hidden input with `multiple`, the usual styled upload button
    page.set_input_files("#many", &[a.clone(), b.clone()])
        .await?;
    expect(&page, "#files li").to_have_count(2).await?;
    expect(&page, "#files")
        .to_contain_text(TextMatch::contains("many:sample-b.txt:9"))
        .await?;
    // a missing file is refused before the page sees anything
    assert!(
        page.set_input_files("#one", &[dir.join("missing.csv")])
            .await
            .is_err()
    );
    std::fs::remove_dir_all(&dir).ok();
    Ok(())
}

async fn dialogs(t: TestContext) -> Result<()> {
    let page = t.goto("/dialogs").await?;
    let (_, d) = page
        .expect_dialog(DialogAnswer::accept_with("Ada"), page.click("#prompt"))
        .await?;
    assert_eq!(
        (d.kind.as_str(), d.message.as_str()),
        ("prompt", "Your name?")
    );
    expect(&page, "#result").to_have_text("prompt:Ada").await?;

    page.answer_next_dialog(DialogAnswer::dismiss());
    page.click("#confirm").await?;
    expect(&page, "#result")
        .to_have_text("confirm:false")
        .await?;

    // with no answer queued, an alert is dismissed and the page carries on
    page.click("#alert").await?;
    expect(&page, "#result").to_have_text("alert done").await?;
    assert!(page.dialogs().len() >= 3);
    Ok(())
}

async fn popups(t: TestContext) -> Result<()> {
    let driver = t.driver().await?;
    let page = t.goto("/popup").await?;
    let (_, child) = driver.expect_popup(&page, page.click("#link")).await?;
    expect(&child, "#via").to_have_text("link").await?;
    let (_, child2) = driver.expect_popup(&page, page.click("#open")).await?;
    expect(&child2, "#via").to_have_text("open").await?;
    assert!(page.windows_opened().len() >= 2);
    driver.close_page(&child.target_id()).await?;
    driver.close_page(&child2.target_id()).await?;
    Ok(())
}

async fn network_waits(t: TestContext) -> Result<()> {
    let page = t.goto("/network").await?;
    // the page fetches 300 ms after the click
    page.click("#load").await?;
    let r = page
        .wait_for_response("**/api/items", Duration::from_secs(5))
        .await?;
    assert_eq!(r.status, 200);
    expect(&page, "#out").to_have_text("loaded 2").await?;

    let (_, req) = page
        .expect_request("**/api/items", page.click("#add"))
        .await?;
    assert_eq!(req.method, "POST");
    expect(&page, "#out").to_have_text("added 201").await?;
    Ok(())
}

async fn device_settings(t: TestContext) -> Result<()> {
    let driver = t.driver().await?;
    let page = t.page().await?;
    let mut e = Emulation::device("Pixel 7")?;
    e.timezone = Some("Asia/Tokyo".into());
    e.locale = Some("de-DE".into());
    e.color_scheme = Some(ColorScheme::Dark);
    e.geolocation = Some(Geolocation::new(35.68, 139.76)?);
    page.emulate(&e).await?;
    let url = t.url("/device");
    let origin = url.split("/device").next().unwrap_or(&url).to_string();
    driver
        .grant_permissions_for(&page, &["geolocation"], &origin)
        .await?;
    page.goto(&url).await?;
    for part in [
        r#""width":412"#,
        r#""touch":5"#,
        r#""timezone":"Asia/Tokyo""#,
        r#""language":"de-DE""#,
        r#""dark":true"#,
        "Android",
    ] {
        expect(&page, "#info")
            .to_contain_text(TextMatch::contains(part))
            .await?;
    }
    page.click("#where").await?;
    expect(&page, "#geo").to_have_text("35.680,139.760").await?;

    page.hover("#scroller", None).await?;
    page.mouse_wheel(0.0, 300.0).await?;
    expect(&page, "#wheel").to_have_text("300").await?;

    page.set_offline(true).await?;
    expect(&page, "#net").to_have_text("offline").await?;
    page.set_offline(false).await?;
    expect(&page, "#net").to_have_text("online").await?;
    Ok(())
}

async fn escape_count(page: &pneumatic::Tab, t: &TestContext) -> Result<String> {
    page.goto(&t.url("/escape/count")).await?;
    page.text("body").await
}

async fn gate_stops_requests_before_they_leave(t: TestContext) -> Result<()> {
    // the page is served from 127.0.0.1 and tries to reach localhost (another host) by fetch,
    // image, form post, link and redirect; the fixture counts every request that arrives
    let page = t.page().await?;
    page.goto(&t.url("/escape/reset")).await?;
    if !t.url("/").contains("127.0.0.1") {
        anyhow::bail!("run this test with --base-url http://127.0.0.1:PORT");
    }
    page.set_request_gate(Some(Arc::new(|url: &str| {
        if url.contains("://localhost") {
            Err("localhost is not allowed".to_string())
        } else {
            Ok(())
        }
    })))
    .await?;
    let escape = t.url("/escape");
    page.goto(&escape).await?;
    page.click("#fetch").await?;
    expect(&page, "#out").to_have_text("fetch refused").await?;
    page.click("#img").await?;
    // these three navigate to a refused URL, so the click itself may report the failure
    for button in ["#post", "#nav", "#redirect"] {
        page.goto(&escape).await?;
        page.click(button).await.ok();
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    let refused = page.take_refused_requests();
    assert!(refused.len() >= 4, "refused: {refused:?}");
    let count = escape_count(&page, &t).await?;
    assert!(count.contains(r#""count":0"#), "requests got out: {count}");

    // the control: with the gate off the same fetch arrives, so the zero above means something
    page.set_request_gate(None).await?;
    page.goto(&escape).await?;
    page.click("#fetch").await?;
    expect(&page, "#out").to_have_text("fetch sent").await?;
    let count = escape_count(&page, &t).await?;
    assert!(
        count.contains(r#""count":1"#),
        "control fetch missing: {count}"
    );
    Ok(())
}

fn expected_orders() -> Vec<serde_json::Map<String, serde_json::Value>> {
    // what a read-only query would return for the page's orders (synthetic data)
    let rows = serde_json::json!([
        {"OrderId": 1001, "Customer": "Sample, Ada", "Total": "1200.00", "Placed": "2024-01-05"},
        {"OrderId": 1002, "Customer": "Sample, Bo", "Total": 12.7, "Placed": "2024-02-10 00:00:00"},
        {"OrderId": 1003, "Customer": "Sample, Cy", "Total": 3, "Placed": "2024-03-01"},
    ]);
    rows.as_array()
        .unwrap()
        .iter()
        .map(|r| r.as_object().unwrap().clone())
        .collect()
}

async fn grid_matches_database_rows(t: TestContext) -> Result<()> {
    let page = t.goto("/grid").await?;
    let opts = GridCompareOptions {
        key: vec!["Order #".into()],
        columns: [("Order #".to_string(), "OrderId".to_string())].into(),
        ignore: vec!["Actions".into()],
        formats: [
            ("Placed".to_string(), "date:MM/DD/YYYY".to_string()),
            ("Total".to_string(), "currency:$:2".to_string()),
        ]
        .into(),
        ..Default::default()
    };
    let grid = page.read_grid("#orders", None).await?;
    assert_eq!(grid.rows.len(), 3, "the footer row is not a data row");
    let r = page
        .compare_grid("#orders", &expected_orders(), &opts)
        .await?;
    assert!(r.ok(), "{}", r.summary(10));
    // one value differs in the database: reported with the row and column, value masked
    let mut changed = expected_orders();
    changed[1].insert("Total".into(), serde_json::json!("12.07"));
    changed.pop();
    let r = page.compare_grid("#orders", &changed, &opts).await?;
    assert_eq!(r.counts.get("value"), Some(&1), "{}", r.summary(10));
    assert_eq!(r.counts.get("extra_row"), Some(&1), "{}", r.summary(10));
    let text = serde_json::to_string(&r)?;
    assert!(!text.contains("12.07"), "unmasked value in {text}");
    Ok(())
}

async fn timeouts_say_why(t: TestContext) -> Result<()> {
    let page = t.goto("/grid").await?;
    let err = page
        .wait_for_within("#never", State::Visible, Duration::from_millis(800))
        .await
        .expect_err("#never is hidden");
    let d = pneumatic::diagnosis_of(&err).expect("a timeout carries its likely cause");
    assert!(d.kinds().contains("element_hidden"), "{}", d.details());
    assert!(format!("{err:#}").contains("Likely cause"), "{err:#}");
    let err = page
        .wait_for_within(
            "#no-such-thing",
            State::Attached,
            Duration::from_millis(500),
        )
        .await
        .expect_err("nothing matches");
    let d = pneumatic::diagnosis_of(&err).expect("cause");
    assert!(d.kinds().contains("element_missing"), "{}", d.details());
    assert!(page.last_timeout().is_some());
    Ok(())
}

pneumatic_test::main!(
    sign_in_and_search @smoke,
    unknown_record_shows_not_found,
    blazor_search_waits_for_the_circuit @blazor,
    hardened_login_page @security,
    double_and_right_click @mouse,
    hover_opens_the_menu @mouse,
    drag_and_drop @mouse,
    frames_and_shadow_dom @frames,
    frames_from_another_origin @frames,
    upload_files @upload,
    dialogs @dialogs,
    popups @popups,
    network_waits @network,
    device_settings @device,
    gate_stops_requests_before_they_leave @security,
    grid_matches_database_rows @data,
    timeouts_say_why @timeouts,
);
