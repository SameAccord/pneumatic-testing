//! One small flow per demo site (`demo-sites/`), easy to hard, plus a few capability checks.
//! The memory baselines job runs this suite in each browser and records which flows pass, how
//! long they take and how much memory they use. Made-up data only.
//!
//! ```text
//! cargo run --release --example demo_server -- 127.0.0.1:8098 --wasm target/demo-wasm/wwwroot &
//! dotnet run -c Release --project demo-sites/l4-blazor-server --urls http://127.0.0.1:5101 &
//! PNEUMATIC_DEMO_BLAZOR_SERVER=http://127.0.0.1:5101 PNEUMATIC_DEMO_BLAZOR_WASM=1 \
//!   cargo run -p pneumatic-runner --example demo_sites -- --base-url http://127.0.0.1:8098
//! ```
//!
//! Blazor Server tests are skipped unless `PNEUMATIC_DEMO_BLAZOR_SERVER` is set, and Blazor
//! WebAssembly tests unless `PNEUMATIC_DEMO_BLAZOR_WASM` is set (the demo server must then
//! serve the published app with `--wasm`). Tags: `@l1` to `@l6`, `@blazor_server`,
//! `@blazor_wasm`, `@capability`.
//!
//! `PNEUMATIC_DEMO_SHOTS=DIR` saves a picture of each site at a telling point of its flow
//! (`DIR/l1-static-catalog.png`, `DIR/l4-blazor-server-grid.png`...), for the docs and for
//! looking at what a browser drew.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use pneumatic::{BlazorWait, ClickOptions, State, Tab};
use pneumatic_test::{Runner, TestContext, TextMatch, expect, tests};

/// Save a picture of the page as `PNEUMATIC_DEMO_SHOTS/NAME.png` when that is set.
async fn shot(page: &Tab, name: &str) -> Result<()> {
    let Some(dir) = std::env::var_os("PNEUMATIC_DEMO_SHOTS").filter(|d| !d.is_empty()) else {
        return Ok(());
    };
    let dir = std::path::PathBuf::from(dir);
    std::fs::create_dir_all(&dir)?;
    // let the last paint (fades, the toast) settle
    tokio::time::sleep(Duration::from_millis(300)).await;
    // a browser that can't take pictures (Lightpanda) still runs the flow
    match page.screenshot(false).await {
        Ok(png) => std::fs::write(dir.join(format!("{name}.png")), png)?,
        Err(e) => eprintln!("screenshot {name} skipped: {e:#}"),
    }
    Ok(())
}

// ------------------------------------------------------------------------------------------
// level 1: static HTML

async fn l1_links_and_form(t: TestContext) -> Result<()> {
    let page = t.goto("/l1-static/").await?;
    page.click("#to-catalog").await?;
    expect(&page, "#catalog tbody tr").to_have_count(5).await?;
    shot(&page, "l1-static-catalog").await?;
    page.click("#ask").await?;
    expect_url(&page, "contact.html?item=GS-210").await?;
    page.fill("#name", "Avery Example").await?;
    page.select_option("#topic", &["product"]).await?;
    page.fill("#message", "Is the watering can in stock?")
        .await?;
    page.set_checked("#copy", true).await?;
    shot(&page, "l1-static-form").await?;
    page.click("#send").await?;
    expect(&page, "#thanks")
        .to_have_text("Thanks, Avery Example")
        .await?;
    expect(&page, "#summary")
        .to_contain_text(TextMatch::contains("product"))
        .await?;
    expect(&page, "#copy")
        .to_have_text("A copy is on its way.")
        .await?;
    Ok(())
}

// ------------------------------------------------------------------------------------------
// level 2: dynamic JavaScript

async fn l2_delayed_list_modal_and_toast(t: TestContext) -> Result<()> {
    let page = t.goto("/l2-dynamic/").await?;
    // the list arrives 800 ms after the page
    expect(&page, "#status")
        .to_have_text("10 of 120 orders")
        .await?;
    page.click("#more").await?;
    expect(&page, "#orders tbody tr").to_have_count(20).await?;
    page.click("#orders tbody tr:nth-child(3) button.view")
        .await?;
    expect(&page, "#modal").to_be_visible().await?;
    expect(&page, "#modal-title")
        .to_have_text("Order ORD-1002")
        .await?;
    page.fill("#note", "Leave at the side door").await?;
    shot(&page, "l2-dynamic-modal").await?;
    page.click("#save-note").await?;
    expect(&page, "#modal").to_be_hidden().await?;
    expect(&page, "#toast")
        .to_contain_text(TextMatch::contains("Note saved"))
        .await?;
    page.click("#tab-history").await?;
    expect(&page, "#panel-history").to_be_visible().await?;
    expect(&page, "#panel-notes").to_be_hidden().await?;
    Ok(())
}

async fn l2_shadow_dom_and_iframe(t: TestContext) -> Result<()> {
    let page = t.goto("/l2-dynamic/").await?;
    // plain selectors reach into the open shadow root of <demo-counter>
    page.click(r#"role=button[name="Increase"]"#).await?;
    page.click(r#"role=button[name="Increase"]"#).await?;
    page.click(r#"role=button[name="Decrease"]"#).await?;
    expect(&page, "#value").to_have_text("1").await?;
    page.fill("#frame >> enter-frame >> #code", "spring10")
        .await?;
    page.click("#frame >> enter-frame >> #apply").await?;
    expect(&page, "#frame >> enter-frame >> #msg")
        .to_have_text("Applied")
        .await?;
    expect(&page, "#coupon").to_have_text("SPRING10").await?;
    shot(&page, "l2-dynamic-shadow-and-frame").await?;
    Ok(())
}

// ------------------------------------------------------------------------------------------
// level 3: single-page app

async fn spa_sign_in(t: &TestContext) -> Result<Arc<Tab>> {
    let page = t.goto("/l3-spa/").await?;
    page.fill("#user", "demo").await?;
    page.fill("#pass", "demo-pass").await?;
    page.click("#signin").await?;
    expect_url(&page, "/l3-spa/orders").await?;
    expect(&page, "#orders tbody tr").to_have_count(25).await?;
    Ok(page)
}

async fn l3_spa_sign_in_list_edit(t: TestContext) -> Result<()> {
    let page = spa_sign_in(&t).await?;
    shot(&page, "l3-spa-orders").await?;
    page.fill("#search", "maple").await?;
    expect(&page, "#orders tbody tr").to_have_count(3).await?;
    page.click(r#"a[href="/l3-spa/orders/ORD-1002"]"#).await?;
    expect_url(&page, "/l3-spa/orders/ORD-1002").await?;
    expect(&page, "#order-id").to_have_text("ORD-1002").await?;
    page.click("#edit").await?;
    page.fill("#qty-input", "150").await?;
    page.click("#save").await?;
    expect(&page, "#edit-error")
        .to_contain_text(TextMatch::contains("1 to 99"))
        .await?;
    shot(&page, "l3-spa-edit-error").await?;
    page.fill("#qty-input", "7").await?;
    page.fill("#note-input", "Ring twice").await?;
    page.click("#save").await?;
    expect(&page, "#qty").to_have_text("7").await?;
    expect(&page, "#note").to_have_text("Ring twice").await?;
    // the browser's Back button walks the app's own history
    page.back().await?;
    expect_url(&page, "/l3-spa/orders/ORD-1002/edit").await?;
    page.click("#nav-orders").await?;
    // the summary module loads on demand (dynamic import)
    page.click("#summary").await?;
    expect(&page, "#summary-out")
        .to_contain_text(TextMatch::contains("25 orders"))
        .await?;
    Ok(())
}

async fn l3_spa_deep_link_and_not_found(t: TestContext) -> Result<()> {
    // a deep link before signing in lands on the sign-in page
    let page = t.goto("/l3-spa/orders/ORD-1001").await?;
    expect(&page, "#signin").to_be_visible().await?;
    page.fill("#user", "demo").await?;
    page.fill("#pass", "wrong").await?;
    page.click("#signin").await?;
    expect(&page, "#signin-error")
        .to_have_text("Wrong user name or password")
        .await?;
    spa_sign_in(&t).await?;
    let page = t.goto("/l3-spa/no-such-page").await?;
    expect(&page, "#not-found").to_be_visible().await?;
    Ok(())
}

// ------------------------------------------------------------------------------------------
// level 4: Blazor Server and Blazor WebAssembly

fn blazor_server_url() -> Option<String> {
    std::env::var("PNEUMATIC_DEMO_BLAZOR_SERVER")
        .ok()
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
}

async fn blazor_server_sign_in(t: &TestContext) -> Result<Arc<Tab>> {
    let base = blazor_server_url().context("PNEUMATIC_DEMO_BLAZOR_SERVER is not set")?;
    let page = t.goto(&format!("{base}/")).await?;
    // the page is prerendered: clicks before the circuit is up do nothing
    page.wait_for_blazor(&BlazorWait::default()).await?;
    page.fill("#username", "demo").await?;
    page.fill("#password", "demo-pass").await?;
    page.click("#signin").await?;
    expect(&page, "#orders").to_be_visible().await?;
    Ok(page)
}

async fn blazor_server_grid(t: TestContext) -> Result<()> {
    let page = blazor_server_sign_in(&t).await?;
    expect(&page, "#page-label")
        .to_have_text("Page 1 of 10")
        .await?;
    shot(&page, "l4-blazor-server-grid").await?;
    page.click("#next").await?;
    expect(&page, "#page-label")
        .to_have_text("Page 2 of 10")
        .await?;
    page.fill("#filter", "Maple").await?;
    expect(&page, "#match-count")
        .to_have_text("20 orders")
        .await?;
    expect(&page, "#page-label")
        .to_have_text("Page 1 of 1")
        .await?;
    page.click("#sort-total").await?;
    page.click("#orders tbody tr:first-child").await?;
    expect(&page, "#detail-modal").to_be_visible().await?;
    expect(&page, "#detail-body")
        .to_contain_text(TextMatch::contains("Maple Books"))
        .await?;
    shot(&page, "l4-blazor-server-detail").await?;
    page.click("#close-detail").await?;
    expect(&page, "#detail-modal").to_be_hidden().await?;
    Ok(())
}

async fn blazor_server_wizard(t: TestContext) -> Result<()> {
    let page = blazor_server_sign_in(&t).await?;
    page.click("#nav-wizard").await?;
    expect(&page, "#step-label")
        .to_have_text("Step 1 of 3")
        .await?;
    page.click("#next1").await?;
    expect(&page, "#step1-error")
        .to_have_text("Enter a contact name")
        .await?;
    page.fill("#req-name", "Avery Example").await?;
    page.click("#next1").await?;
    page.click("#svc-pickup").await?;
    page.select_option("#when", &["Wednesday"]).await?;
    page.click("#next2").await?;
    expect(&page, "#review-name")
        .to_have_text("Avery Example")
        .await?;
    expect(&page, "#review-service")
        .to_have_text("Pickup")
        .await?;
    expect(&page, "#review-day")
        .to_have_text("Wednesday")
        .await?;
    shot(&page, "l4-blazor-server-wizard-review").await?;
    page.click("#submit").await?;
    expect(&page, "#done")
        .to_contain_text(TextMatch::contains("submitted"))
        .await?;
    Ok(())
}

async fn blazor_wasm_sign_in_and_orders(t: TestContext) -> Result<()> {
    let page = t.goto("/l4-blazor-wasm/").await?;
    // the .NET runtime downloads and starts in the page first
    page.wait_for_blazor(&BlazorWait::webassembly()).await?;
    expect(&page, "#username").to_be_visible().await?;
    page.fill("#username", "demo").await?;
    page.fill("#password", "demo-pass").await?;
    page.click("#signin").await?;
    expect(&page, "#page-label")
        .to_have_text("Page 1 of 4")
        .await?;
    shot(&page, "l4-blazor-wasm-orders").await?;
    page.fill("#filter", "Cedar").await?;
    expect(&page, "#orders tbody tr").to_have_count(8).await?;
    page.click("#orders tbody tr:first-child").await?;
    expect(&page, "#detail-title")
        .to_have_text("ORD-4001")
        .await?;
    page.click("#close-detail").await?;
    expect(&page, "#detail-modal").to_be_hidden().await?;
    Ok(())
}

// ------------------------------------------------------------------------------------------
// level 5: canvas and WebGL (no DOM controls: coordinates and the keyboard only)

/// The canvas' top-left corner in the viewport.
async fn origin(page: &Tab, selector: &str) -> Result<(f64, f64)> {
    let v = page
        .eval(&format!(
            "(() => {{ const r = document.querySelector({}).getBoundingClientRect(); return [r.left, r.top]; }})()",
            serde_json::to_string(selector)?
        ))
        .await?;
    let x = v[0].as_f64().context("canvas left")?;
    let y = v[1].as_f64().context("canvas top")?;
    Ok((x, y))
}

async fn click_in(page: &Tab, at: (f64, f64), x: f64, y: f64) -> Result<()> {
    page.mouse_click(at.0 + x, at.1 + y, &ClickOptions::default())
        .await
}

async fn type_keys(page: &Tab, text: &str) -> Result<()> {
    for ch in text.chars() {
        page.press(&ch.to_string()).await?;
    }
    Ok(())
}

async fn l5_canvas_sign_in_by_coordinates(t: TestContext) -> Result<()> {
    let page = t.goto("/l5-canvas/").await?;
    expect_url(&page, "#screen=signin").await?;
    shot(&page, "l5-canvas-sign-in").await?;
    let at = origin(&page, "#app").await?;
    click_in(&page, at, 60.0, 108.0).await?; // user name field
    type_keys(&page, "demo").await?;
    page.press("Tab").await?; // to the password field
    type_keys(&page, "demo-pass").await?;
    click_in(&page, at, 100.0, 240.0).await?; // Sign in
    expect_url(&page, "#screen=orders").await?;
    shot(&page, "l5-canvas-orders").await?;
    click_in(&page, at, 300.0, 70.0 + 36.0 * 2.0 + 18.0).await?; // third row
    expect_url(&page, "#screen=detail&order=ORD-2002").await?;
    let shot = page.element_screenshot("#app").await?;
    ensure!(
        shot.starts_with(b"\x89PNG") && shot.len() > 1000,
        "the canvas screenshot is empty"
    );
    click_in(&page, at, 60.0, 358.0).await?; // Back
    expect_url(&page, "#screen=orders").await?;
    Ok(())
}

async fn l5_webgl_tiles(t: TestContext) -> Result<()> {
    let page = t.goto("/l5-canvas/webgl.html").await?;
    let gl = page.eval("window.demoWebgl").await?;
    if gl.as_str() != Some("ok") {
        bail!(
            "WebGL is not available in this browser ({gl}); browsers started without a GPU \
             or software renderer (the --low-memory profile, some headless builds) have none"
        );
    }
    let at = origin(&page, "#gl").await?;
    click_in(&page, at, 150.0, 150.0).await?; // row 1, column 1
    expect_url(&page, "#tile=5").await?;
    click_in(&page, at, 350.0, 350.0).await?;
    expect_url(&page, "#tile=15").await?;
    shot(&page, "l5-webgl-tiles").await?;
    Ok(())
}

// ------------------------------------------------------------------------------------------
// level 6: heavy page

async fn l6_heavy_grid(t: TestContext) -> Result<()> {
    let rows: usize = std::env::var("PNEUMATIC_DEMO_ROWS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(5000);
    let page = t.goto(&format!("/l6-heavy/?rows={rows}")).await?;
    expect(&page, "#status")
        .to_have_text(format!("{rows} of {rows} rows"))
        .await?;
    page.fill("#filter", "east dock").await?;
    page.wait_for_function(&format!("window.demoRows > 0 && window.demoRows < {rows}"))
        .await?;
    page.click(r#"th[data-key="qty"]"#).await?;
    let sorted = page
        .eval(
            "(() => { const q = [...document.querySelectorAll('#grid tbody tr')].slice(0, 50)\
             .map(r => Number(r.cells[4].textContent)); return q.every((v, i) => i === 0 || q[i - 1] <= v); })()",
        )
        .await?;
    ensure!(
        sorted == serde_json::json!(true),
        "the Qty column did not sort"
    );
    shot(&page, "l6-heavy-grid").await?;
    Ok(())
}

// ------------------------------------------------------------------------------------------
// capabilities a driver relies on (useful when trying a new browser)

async fn cap_screenshot(t: TestContext) -> Result<()> {
    let page = t.goto("/l1-static/").await?;
    let png = page.screenshot(false).await?;
    ensure!(
        png.starts_with(b"\x89PNG") && png.len() > 1000,
        "screenshot is not a PNG"
    );
    Ok(())
}

async fn cap_request_interception(t: TestContext) -> Result<()> {
    let page = t.page().await?;
    page.route(
        pneumatic::route::Route::new("re:/api/items")?.fulfill_json(
            200,
            &serde_json::json!({ "items": [{ "id": "ORD-9", "customer": "Stub Shop", "qty": 1, "total": 1.0 }], "total": 1 }),
        ),
    )
    .await?;
    page.goto(&t.url("/l2-dynamic/")).await?;
    expect(&page, "#status")
        .to_have_text("1 of 1 orders")
        .await?;
    expect(&page, "#orders tbody td")
        .to_have_texts(["ORD-9", "Stub Shop", "$1.00", "View"])
        .await?;
    Ok(())
}

async fn cap_second_page_shares_the_context(t: TestContext) -> Result<()> {
    // each test gets its own browser context; a second page of the same test shares its
    // cookies (cap_fresh_context_has_no_cookies checks the other side)
    let page = t.goto("/l1-static/").await?;
    page.eval("document.cookie = 'demo_pref=compact; path=/'")
        .await?;
    let other = t.new_page().await?;
    other.goto(&t.url("/l1-static/catalog.html")).await?;
    let seen = other.eval("document.cookie").await?;
    ensure!(
        seen.as_str().unwrap_or("").contains("demo_pref=compact"),
        "a second page of the same context did not see the cookie: {seen}"
    );
    Ok(())
}

async fn cap_fresh_context_has_no_cookies(t: TestContext) -> Result<()> {
    // runs after cap_second_page_shares_the_context with one worker: its cookie must not be
    // here, because each test starts in a new browser context
    let page = t.goto("/l1-static/").await?;
    let seen = page.eval("document.cookie").await?;
    ensure!(
        !seen.as_str().unwrap_or("").contains("demo_pref"),
        "a cookie from another test's context leaked in: {seen}"
    );
    Ok(())
}

async fn cap_wait_for_hidden_element(t: TestContext) -> Result<()> {
    let page = t.goto("/l2-dynamic/").await?;
    page.wait_for("#panel-history", State::Hidden).await?;
    let err = page
        .wait_for_within(
            "#no-such-element",
            State::Attached,
            Duration::from_millis(400),
        )
        .await;
    ensure!(err.is_err(), "a missing element was found");
    Ok(())
}

// ------------------------------------------------------------------------------------------

async fn expect_url(page: &Tab, part: &str) -> Result<()> {
    pneumatic_test::expect_page(page)
        .to_have_url(TextMatch::contains(part))
        .await
}

fn main() {
    let mut list = tests![
        l1_links_and_form @l1,
        l2_delayed_list_modal_and_toast @l2,
        l2_shadow_dom_and_iframe @l2,
        l3_spa_sign_in_list_edit @l3,
        l3_spa_deep_link_and_not_found @l3,
        blazor_server_grid @l4 @blazor_server,
        blazor_server_wizard @l4 @blazor_server,
        blazor_wasm_sign_in_and_orders @l4 @blazor_wasm,
        l5_canvas_sign_in_by_coordinates @l5,
        l5_webgl_tiles @l5 @webgl,
        l6_heavy_grid @l6 @heavy,
        cap_screenshot @capability,
        cap_request_interception @capability,
        cap_second_page_shares_the_context @capability,
        cap_fresh_context_has_no_cookies @capability,
        cap_wait_for_hidden_element @capability,
    ];
    let server = blazor_server_url().is_some();
    let wasm = std::env::var_os("PNEUMATIC_DEMO_BLAZOR_WASM").is_some();
    for t in &mut list {
        if t.tags.iter().any(|g| g == "blazor_server") && !server {
            *t = t
                .clone()
                .skip("set PNEUMATIC_DEMO_BLAZOR_SERVER to the running Blazor Server demo's URL");
        }
        if t.tags.iter().any(|g| g == "blazor_wasm") && !wasm {
            *t = t.clone().skip(
                "publish the Blazor WebAssembly demo, serve it with --wasm and set \
                 PNEUMATIC_DEMO_BLAZOR_WASM=1",
            );
        }
    }
    Runner::new(list).exit()
}
