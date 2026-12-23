//! The baseline drill's suite: tests written for Order desk 1.0 (`demo-sites/baseline/v1.0`),
//! recorded on 1.0 and then run unchanged on 1.1, where twelve written-down changes wait
//! (`demo-sites/baseline/CHANGES.md`). `scripts/order-desk-drill.sh` (or `.ps1`) runs both
//! passes and scores how each change was caught; `docs/demo-sites.md` explains the drill.
//!
//! `PNEUMATIC_ORDER_DESK=record` (the 1.0 pass) saves what the orders table shows;
//! `compare` (the 1.1 pass) checks the table against that record. `PNEUMATIC_ORDER_DESK_DIR`
//! is where the record and its comparison go (default `.pneumatic/order-desk`), in `grid/`.
//! Visual baselines go where `PNEUMATIC_SNAPSHOT_DIR` says. Tag: `@baseline`. Made-up data.

use std::path::PathBuf;

use anyhow::{Context, Result, bail, ensure};
use pneumatic::changecheck::{grid_options, grid_record};
use pneumatic::visual::assert_element_screenshot;
use pneumatic::{ScreenshotOptions, Tab};
use pneumatic_test::{Runner, TestContext, TextMatch, expect, tests};

fn drill_dir() -> PathBuf {
    std::env::var_os("PNEUMATIC_ORDER_DESK_DIR")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(".pneumatic/order-desk"))
}

fn mode() -> String {
    std::env::var("PNEUMATIC_ORDER_DESK").unwrap_or_else(|_| "record".into())
}

async fn order_desk_search(t: TestContext) -> Result<()> {
    let page = t.goto("/order-desk/").await?;
    page.fill("#search", "Riley").await?;
    page.click("#search-btn").await?;
    expect(&page, "#shown").to_have_text("1 order").await?;
    expect(&page, "#orders tbody tr:not([hidden])")
        .to_have_count(1)
        .await?;
    Ok(())
}

async fn order_desk_navigation(t: TestContext) -> Result<()> {
    let page = t.goto("/order-desk/").await?;
    page.click("#nav-reports").await?;
    expect_url(&page, "reports.html").await?;
    page.click("#nav-new").await?;
    expect_url(&page, "new.html").await?;
    page.click("#nav-orders").await?;
    expect_url(&page, "index.html").await?;
    Ok(())
}

async fn order_desk_new_order(t: TestContext) -> Result<()> {
    let page = t.goto("/order-desk/").await?;
    page.click("#nav-new").await?;
    page.fill("label=Customer", "Avery Stone").await?;
    page.select_option("#item", &["Cable kit"]).await?;
    page.fill("#qty", "2").await?;
    page.click("#save-order").await?;
    expect(&page, "#done-message")
        .to_contain_text(TextMatch::contains("saved for Avery Stone"))
        .await?;
    Ok(())
}

async fn order_desk_open_order(t: TestContext) -> Result<()> {
    let page = t.goto("/order-desk/").await?;
    page.click(r#"#orders a[href="order.html?id=ORD-1002"]"#)
        .await?;
    expect(&page, "#order-id").to_have_text("ORD-1002").await?;
    page.click("#back").await?;
    expect(&page, "#orders").to_be_visible().await?;
    Ok(())
}

async fn order_desk_export(t: TestContext) -> Result<()> {
    let page = t.goto("/order-desk/").await?;
    // count the files the page hands to the browser to save
    page.eval(
        "(() => { window.__exported = []; const o = URL.createObjectURL; \
         URL.createObjectURL = b => { b.text().then(x => window.__exported.push(x)); return o(b); }; })()",
    )
    .await?;
    page.click("#export").await?;
    page.wait_for_function("window.__exported.length === 1")
        .await?;
    let csv = page.eval("window.__exported[0]").await?;
    let csv = csv.as_str().unwrap_or("");
    ensure!(
        csv.starts_with("Order,Customer,Item,Qty,Total") && csv.contains("ORD-1006"),
        "the export is not the orders table"
    );
    Ok(())
}

/// A masked picture of one part of the page, against the 1.0 baseline.
async fn look(page: &Tab, selector: &str, name: &str, mask: &[&str]) -> Result<()> {
    let opts = ScreenshotOptions {
        mask: mask.iter().map(|m| m.to_string()).collect(),
        ..Default::default()
    };
    if let Err(e) = assert_element_screenshot(page, selector, name, &opts).await {
        bail!("visual check {name} failed: {e:#}");
    }
    Ok(())
}

async fn order_desk_look_masthead(t: TestContext) -> Result<()> {
    let page = t.goto("/order-desk/").await?;
    look(&page, "[data-testid=masthead]", "order-desk-masthead", &[]).await
}

async fn order_desk_look_summary(t: TestContext) -> Result<()> {
    let page = t.goto("/order-desk/").await?;
    // the time changes every run: masked so it never fails the check
    look(
        &page,
        "[data-testid=summary]",
        "order-desk-summary",
        &["#updated"],
    )
    .await
}

async fn order_desk_table_data(t: TestContext) -> Result<()> {
    let page = t.goto("/order-desk/").await?;
    let shown = page.read_grid("#orders", None).await?;
    let dir = drill_dir().join("grid");
    std::fs::create_dir_all(&dir)?;
    let record = dir.join("orders.json");
    match mode().as_str() {
        "record" => {
            std::fs::write(&record, serde_json::to_string_pretty(&grid_record(&shown))?)?;
            t.annotate(&format!("recorded {} rows", shown.rows.len()));
            Ok(())
        }
        "compare" => {
            let text = std::fs::read_to_string(&record).with_context(|| {
                format!("no record at {}: run the 1.0 pass first", record.display())
            })?;
            let expected: Vec<serde_json::Map<String, serde_json::Value>> =
                serde_json::from_str(&text)?;
            let report = pneumatic::grid::compare_grid(
                "orders",
                &shown,
                &expected,
                &grid_options(&["Order"]),
            )?;
            std::fs::write(
                dir.join("orders-report.json"),
                serde_json::to_string_pretty(&report)?,
            )?;
            ensure!(
                report.ok()
                    && report.unmatched_page_columns.is_empty()
                    && report.unmatched_expected_columns.is_empty(),
                "the orders table differs from the record:\n{}",
                report.summary(20)
            );
            Ok(())
        }
        other => bail!("PNEUMATIC_ORDER_DESK is {other:?}: use record or compare"),
    }
}

async fn expect_url(page: &Tab, part: &str) -> Result<()> {
    pneumatic_test::expect_page(page)
        .to_have_url(TextMatch::contains(part))
        .await
}

fn main() {
    Runner::new(tests![
        order_desk_search @baseline,
        order_desk_navigation @baseline,
        order_desk_new_order @baseline,
        order_desk_open_order @baseline,
        order_desk_export @baseline,
        order_desk_look_masthead @baseline @visual,
        order_desk_look_summary @baseline @visual,
        order_desk_table_data @baseline @data,
    ])
    .exit()
}
