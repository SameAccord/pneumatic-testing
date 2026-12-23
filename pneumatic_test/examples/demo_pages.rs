//! Flows for the demo pages that cover the kinds of things a test suite meets: pop-ups and
//! modals, heavy data checked against its source, charts checked against their numbers,
//! drag and drop and widgets, downloads, forms, pop-up windows, accessibility, layouts,
//! languages, frames and shadow DOM, sessions, slow and failing requests, offline and live
//! updates. `docs/demo-coverage.md` maps each kind of thing to its page and flow. Made-up
//! data only.
//!
//! ```text
//! cargo run --release --example demo_server -- 127.0.0.1:8098 &
//! cargo run -p pneumatic-runner --example demo_pages -- --base-url http://127.0.0.1:8098
//! ```
//!
//! Tags: `@modals`, `@data`, `@graphics`, `@files`, `@forms`, `@ux`, `@live`. These are kept
//! apart from `demo_sites` so the memory baselines of that suite stay comparable.

use std::time::Duration;

use anyhow::{Context, Result, ensure};
use pneumatic::grid::GridCompareOptions;
use pneumatic::{DialogAnswer, DragOptions, Tab};
use pneumatic_test::{Runner, TestContext, TextMatch, expect, tests};
use serde_json::{Map, Value};

async fn json(page: &Tab, path: &str) -> Result<Value> {
    page.eval(&format!(
        "fetch({}).then(r => r.json())",
        serde_json::to_string(path)?
    ))
    .await
    .with_context(|| format!("fetching {path}"))
}

// ------------------------------------------------------------------------------------------
// pop-ups and modals

async fn modals_cookie_banner_then_late_popup(t: TestContext) -> Result<()> {
    let page = t.goto("/modals/?late=600").await?;
    // the banner covers the page: nothing behind it is usable until it is answered
    expect(&page, "#cookie").to_be_visible().await?;
    page.click("#cookie-reject").await?;
    expect(&page, "#result")
        .to_have_text("cookies: rejected")
        .await?;
    // a newsletter pops up a little later, over whatever the test is doing
    expect(&page, "#late").to_contain_class("open").await?;
    page.click("#late-close").await?;
    expect(&page, "#late").to_be_hidden().await?;
    Ok(())
}

async fn modals_stacked_and_escape(t: TestContext) -> Result<()> {
    let page = t.goto("/modals/?late=600000").await?;
    page.click("#cookie-accept").await?;
    page.click("#open-first").await?;
    page.fill("#note", "Leave at the side door").await?;
    page.click("#first-discount").await?;
    page.fill("#code", "WRONG").await?;
    page.click("#second-apply").await?;
    expect(&page, "#code-error").to_be_visible().await?;
    page.fill("#code", "spring10").await?;
    page.click("#second-apply").await?;
    expect(&page, "#second").to_be_hidden().await?;
    expect(&page, "#note")
        .to_have_value("Leave at the side door (10% off)")
        .await?;
    // Escape closes only the top layer
    page.click("#first-discount").await?;
    page.press("Escape").await?;
    expect(&page, "#second").to_be_hidden().await?;
    expect(&page, "#first").to_be_visible().await?;
    page.click("#first-save").await?;
    expect(&page, "#saved")
        .to_have_text("Leave at the side door (10% off)")
        .await?;
    expect(&page, "#toast-count").to_have_text("2").await?;
    Ok(())
}

async fn modals_native_dialogs_drawer_and_menu(t: TestContext) -> Result<()> {
    let page = t.goto("/modals/?late=600000").await?;
    page.click("#cookie-accept").await?;
    page.click("#open-dialog").await?;
    page.click("#details-more").await?;
    expect(&page, "#shipping").to_be_visible().await?;
    page.click("#shipping-close").await?;
    page.click("#details-close").await?;
    expect(&page, "#details").to_be_hidden().await?;
    page.click("#open-drawer").await?;
    page.set_checked("#only-open", true).await?;
    page.click("#drawer-close").await?;
    expect(&page, "#toasts")
        .to_contain_text(TextMatch::contains("Showing open orders"))
        .await?;
    page.click("#menu-button").await?;
    expect(&page, "#menu-button")
        .to_have_attribute("aria-expanded", "true")
        .await?;
    page.click("#menu-archive").await?;
    expect(&page, "#menu").to_be_hidden().await?;
    page.hover("#help", None).await?;
    Ok(())
}

async fn modals_alert_confirm_prompt(t: TestContext) -> Result<()> {
    let page = t.goto("/modals/?late=600000").await?;
    page.click("#cookie-accept").await?;
    let (_, d) = page
        .expect_dialog(DialogAnswer::accept(), page.click("#alert"))
        .await?;
    ensure!(d.kind == "alert" && d.message == "Saved for later", "{d:?}");
    expect(&page, "#result")
        .to_have_text("alert closed")
        .await?;
    page.expect_dialog(DialogAnswer::dismiss(), page.click("#confirm"))
        .await?;
    expect(&page, "#result")
        .to_have_text("kept the draft")
        .await?;
    page.expect_dialog(DialogAnswer::accept(), page.click("#confirm"))
        .await?;
    expect(&page, "#result")
        .to_have_text("draft deleted")
        .await?;
    page.expect_dialog(
        DialogAnswer::accept_with("Spring order"),
        page.click("#prompt"),
    )
    .await?;
    expect(&page, "#order-name")
        .to_have_text("Spring order")
        .await?;
    expect(&page, "#result").to_have_text("renamed").await?;
    Ok(())
}

// ------------------------------------------------------------------------------------------
// heavy data, checked against its source

async fn data_grid_matches_the_api(t: TestContext) -> Result<()> {
    let page = t.goto("/data/?size=50&sort=amount&dir=desc").await?;
    expect(&page, "#grid tbody tr").to_have_count(50).await?;
    // what the page shows, against what the server says the same query returns
    let api = json(&page, "/api/records?size=50&sort=amount&dir=desc").await?;
    let rows: Vec<Map<String, Value>> = serde_json::from_value(api["rows"].clone())?;
    let mut opts = GridCompareOptions {
        key: vec!["Order".into()],
        ..Default::default()
    };
    opts.columns.insert("Order".into(), "id".into());
    opts.columns.insert("Customer".into(), "name".into());
    let report = page.compare_grid("#grid", &rows, &opts).await?;
    std::fs::write(
        t.output_path("grid-report.json")?,
        serde_json::to_string_pretty(&report)?,
    )?;
    ensure!(
        report.ok() && report.matched_rows == 50,
        "{}",
        report.summary(10)
    );
    // the totals line agrees with the server's count and page sum
    expect(&page, "#summary")
        .to_contain_text(TextMatch::contains(format!(
            "of {} orders",
            fmt_thousands(api["matched"].as_u64().unwrap_or(0))
        )))
        .await?;
    expect(&page, "#page-total")
        .to_have_text(api["page_amount"].as_str().unwrap_or(""))
        .await?;
    // sorting is real, not just an arrow
    expect(&page, r#"th[data-key="amount"]"#)
        .to_have_attribute("aria-sort", "descending")
        .await?;
    Ok(())
}

fn fmt_thousands(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

async fn data_filter_page_and_deep_link(t: TestContext) -> Result<()> {
    let page = t.goto("/data/").await?;
    expect(&page, "#grid tbody tr").to_have_count(25).await?;
    page.select_option("#region", &["East"]).await?;
    page.select_option("#status", &["Open"]).await?;
    page.wait_for_function(
        "[...document.querySelectorAll('#grid tbody tr')].length > 0 && \
         [...document.querySelectorAll('#grid tbody tr')].every(r => r.cells[2].textContent === 'East' && r.cells[4].textContent === 'Open')",
    )
    .await?;
    page.click("#next").await?;
    expect(&page, "#page").to_have_value("2").await?;
    // the address carries the filters: a reload lands on the same rows
    let url = page.url().await?;
    ensure!(
        // the address counts pages from 0
        url.contains("region=East") && url.contains("page=1"),
        "the filters are not in the address: {url}"
    );
    let first = page
        .text("#grid tbody tr:first-child td:first-child")
        .await?;
    page.reload().await?;
    expect(&page, "#grid tbody tr:first-child td:first-child")
        .to_have_text(first)
        .await?;
    // a search with nothing to find says so
    page.fill("#search", "no such customer zz").await?;
    expect(&page, "#summary")
        .to_have_text("No orders match")
        .await?;
    Ok(())
}

async fn data_infinite_scroll(t: TestContext) -> Result<()> {
    let page = t.goto("/data/infinite.html").await?;
    page.wait_for_function("Number(document.getElementById('loaded').textContent) >= 50")
        .await?;
    let first: usize = page.text("#loaded").await?.trim().parse()?;
    for _ in 0..3 {
        page.eval("document.getElementById('sentinel').scrollIntoView()")
            .await?;
        tokio::time::sleep(Duration::from_millis(400)).await;
    }
    let loaded: usize = page.text("#loaded").await?.trim().parse()?;
    ensure!(loaded > first, "scrolling loaded no more rows ({loaded})");
    expect(&page, "#feed > *").to_have_count(loaded).await?;
    Ok(())
}

// ------------------------------------------------------------------------------------------
// graphics, checked against their numbers

async fn graphics_charts_match_their_data(t: TestContext) -> Result<()> {
    let page = t.goto("/graphics/").await?;
    page.wait_for_function("document.body.dataset.chartsReady === 'true'")
        .await?;
    let source = json(&page, "/api/sales").await?;
    // canvas: the page publishes what it drew; every bar's value and height must follow the data
    let chart = page.eval("window.__chart").await?;
    let months = source["months"].as_array().context("months")?;
    let mut problems = Vec::new();
    let mut max = 0.0f64;
    for s in source["series"].as_array().context("series")? {
        for v in s["values"].as_array().context("values")? {
            max = max.max(v.as_f64().unwrap_or(0.0));
        }
    }
    for s in source["series"].as_array().unwrap() {
        let name = s["name"].as_str().unwrap_or("");
        for (i, v) in s["values"].as_array().unwrap().iter().enumerate() {
            let month = months[i].as_str().unwrap_or("");
            let bar = chart["bars"].as_array().and_then(|b| {
                b.iter()
                    .find(|b| b["series"] == name && b["month"] == month)
            });
            match bar {
                None => problems.push(format!("no bar for {name} {month}")),
                Some(b) if b["value"] != *v => problems.push(format!(
                    "{name} {month}: bar says {}, data says {v}",
                    b["value"]
                )),
                Some(b) => {
                    // heights are proportional to the value
                    let h = b["h"].as_f64().unwrap_or(0.0);
                    let tallest = chart["bars"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .filter_map(|b| b["h"].as_f64())
                        .fold(0.0, f64::max);
                    let want = tallest * v.as_f64().unwrap_or(0.0) / max;
                    if (h - want).abs() > 1.5 {
                        problems.push(format!(
                            "{name} {month}: bar is {h:.1} px, expected {want:.1}"
                        ));
                    }
                }
            }
        }
    }
    // SVG: every point carries its value
    let points = page
        .eval(
            "[...document.querySelectorAll('#line circle')].map(c => [c.dataset.series, c.dataset.month, Number(c.dataset.value)])",
        )
        .await?;
    for p in points.as_array().context("points")? {
        let (name, month, value) = (&p[0], &p[1], &p[2]);
        let i = months.iter().position(|m| m == month);
        let want = source["series"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| &s["name"] == name)
            .and_then(|s| i.map(|i| s["values"][i].clone()));
        if want.as_ref() != Some(value) {
            problems.push(format!("line point {name} {month}: {value} vs {want:?}"));
        }
    }
    ensure!(problems.is_empty(), "{}", problems.join("\n"));
    // the summary figures are worked out from the same data
    let year: f64 = source["series"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|s| s["values"].as_array().unwrap().iter())
        .filter_map(Value::as_f64)
        .sum();
    expect(&page, "#year-total")
        .to_have_text(fmt_thousands(year as u64))
        .await?;
    page.hover("#line circle", None).await?;
    expect(&page, "#tip").to_be_visible().await?;
    Ok(())
}

async fn graphics_drag_drop_and_slider(t: TestContext) -> Result<()> {
    let page = t.goto("/graphics/board.html").await?;
    page.drag_to("#card-1", r#"[data-lane="done"]"#, &DragOptions::default())
        .await?;
    expect(&page, "#last-move")
        .to_contain_text(TextMatch::contains("Done"))
        .await?;
    expect(&page, r#"[data-lane="done"] #card-1"#)
        .to_be_attached()
        .await?;
    // put the list in order 1,2,3 by dragging the first item down twice
    expect(&page, "#order").to_have_text("3,1,2").await?;
    page.drag_to(
        "#sortable li:first-child",
        "#sortable li:last-child",
        &DragOptions::default(),
    )
    .await?;
    expect(&page, "#order").to_have_text("1,2,3").await?;
    let width = page
        .eval("document.getElementById('track').getBoundingClientRect().width")
        .await?
        .as_f64()
        .unwrap_or(300.0);
    page.drag_by("#knob", width, 0.0, &DragOptions::default())
        .await?;
    expect(&page, "#unlocked").to_be_visible().await?;
    Ok(())
}

async fn graphics_widgets(t: TestContext) -> Result<()> {
    let page = t.goto("/graphics/widgets.html").await?;
    page.click("#tab-summary").await?;
    page.press("ArrowRight").await?;
    expect(&page, "#panel-lines").to_be_visible().await?;
    page.click("#acc-2-btn").await?;
    expect(&page, "#acc-2").to_be_visible().await?;
    page.click("#notify").await?;
    expect(&page, "#notify")
        .to_have_attribute("aria-checked", "true")
        .await?;
    page.fill("#qty", "7").await?;
    expect(&page, "#qty-out").to_have_text("7").await?;
    page.fill("#ship-date", "2026-03-14").await?;
    expect(&page, "#ship-date")
        .to_have_value("2026-03-14")
        .await?;
    page.click(r#"#rating [aria-label="4 stars"]"#).await?;
    expect(&page, "#rating-out").to_have_text("4 of 5").await?;
    page.click("#slide-next").await?;
    expect(&page, "#slide-pos")
        .to_contain_text(TextMatch::contains("2 /"))
        .await?;
    page.fill("#city", "da").await?;
    page.click("#city-list li:first-child").await?;
    expect(&page, "#city-out").to_have_text("Dallas").await?;
    Ok(())
}

// ------------------------------------------------------------------------------------------
// downloads and uploads

async fn files_every_download_is_what_it_says(t: TestContext) -> Result<()> {
    let page = t.goto("/files/").await?;
    let manifest = json(&page, "/api/files").await?;
    let files = manifest["files"].as_array().context("files")?;
    expect(&page, "#downloads tbody tr")
        .to_have_count(files.len())
        .await?;
    let mut problems = Vec::new();
    for f in files {
        let url = f["url"].as_str().unwrap_or("");
        let name = url.rsplit('/').next().unwrap_or("");
        let id: String = name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' {
                    c
                } else {
                    '-'
                }
            })
            .collect();
        let got = page.link_bytes(&format!("#dl-{id}")).await?;
        let magic: &[(&str, &[u8])] = &[
            (".pdf", b"%PDF"),
            (".xlsx", b"PK"),
            (".docx", b"PK"),
            (".zip", b"PK"),
            (".png", b"\x89PNG"),
        ];
        if got.status != 200 {
            problems.push(format!("{name}: HTTP {}", got.status));
            continue;
        }
        if got.bytes.len() as u64 != f["size"].as_u64().unwrap_or(0) {
            problems.push(format!(
                "{name}: {} bytes, manifest says {}",
                got.bytes.len(),
                f["size"]
            ));
        }
        if !got
            .content_type
            .starts_with(f["type"].as_str().unwrap_or("?"))
        {
            problems.push(format!(
                "{name}: type {} vs {}",
                got.content_type, f["type"]
            ));
        }
        if let Some((_, m)) = magic.iter().find(|(ext, _)| name.ends_with(ext))
            && !got.bytes.starts_with(m)
        {
            problems.push(format!("{name}: not a real {name} file"));
        }
        if got.file_name() != f["save_as"].as_str().unwrap_or("") {
            problems.push(format!(
                "{name}: saves as {:?}, expected {}",
                got.file_name(),
                f["save_as"]
            ));
        }
    }
    // the CSV holds the same rows the manifest lists
    let csv = page.link_bytes("#dl-orders-csv").await?;
    let text = String::from_utf8_lossy(&csv.bytes);
    for r in manifest["rows"].as_array().context("rows")? {
        let order = r["Order"].as_str().unwrap_or("");
        if !text.contains(order) {
            problems.push(format!("orders.csv lacks {order}"));
        }
    }
    ensure!(problems.is_empty(), "{}", problems.join("\n"));
    Ok(())
}

async fn files_report_pdf_matches_the_page(t: TestContext) -> Result<()> {
    let page = t.goto("/files/report.html").await?;
    page.wait_for_function("document.body.dataset.ready === 'true'")
        .await?;
    let pdf = page.pdf_from_link("#report-pdf").await?;
    let text = pdf.text();
    let count = page.text("#order-count").await?;
    let total = page.text("#total").await?;
    ensure!(
        text.contains(&format!("Orders: {}", count.trim())),
        "the PDF's order count differs from the page ({count})"
    );
    ensure!(
        text.contains(&format!("Total: {}", total.trim())),
        "the PDF's total differs from the page ({total})"
    );
    Ok(())
}

async fn files_upload(t: TestContext) -> Result<()> {
    let page = t.goto("/files/").await?;
    let a = t.output_path("upload-a.txt")?;
    let b = t.output_path("upload-b.csv")?;
    std::fs::write(&a, "made-up note\n")?;
    std::fs::write(&b, "Order,Qty\nORD-1,2\n")?;
    page.set_input_files("#single", std::slice::from_ref(&a))
        .await?;
    page.set_input_files("#many", &[a, b]).await?;
    page.click(r#"#upload-form [type="submit"]"#).await?;
    expect(&page, "#uploaded tbody tr").to_have_count(3).await?;
    expect(&page, "#uploaded")
        .to_contain_text(TextMatch::contains("upload-b.csv"))
        .await?;
    Ok(())
}

// ------------------------------------------------------------------------------------------
// forms

async fn forms_validation_then_success(t: TestContext) -> Result<()> {
    let page = t.goto("/forms/").await?;
    page.click("#submit").await?;
    expect(&page, "#error-summary").to_be_visible().await?;
    expect(&page, "#username")
        .to_have_attribute("aria-invalid", "true")
        .await?;
    // the server's own checks: a taken name
    page.fill("#username", "taken").await?;
    page.fill("#email", "avery@example.com").await?;
    page.fill("#password", "correct horse 9").await?;
    page.fill("#confirm", "correct horse 9").await?;
    page.set_checked("#terms", true).await?;
    page.click("#submit").await?;
    expect(&page, "#username-error")
        .to_have_text("That user name is taken.")
        .await?;
    page.fill("#username", "avery").await?;
    page.click(r#"input[name="kind"][value="business"]"#)
        .await?;
    expect(&page, "#company-field").to_be_visible().await?;
    page.fill("#company", "Example Garden Co").await?;
    page.fill("#bio", "Grows tomatoes.").await?;
    expect(&page, "#bio-left").to_have_text("125").await?;
    page.click("#submit").await?;
    expect(&page, "#done").to_be_visible().await?;
    expect(&page, "#user-id").to_have_text("U-1001").await?;
    Ok(())
}

// ------------------------------------------------------------------------------------------
// windows, accessibility, layouts, languages, frames

async fn ux_popup_window(t: TestContext) -> Result<()> {
    let page = t.goto("/ux/popups.html").await?;
    let driver = t.driver().await?;
    let before = driver.page_ids().await?;
    page.click("#open-window").await?;
    let child = driver
        .wait_for_popup(&page, &before, Duration::from_secs(5))
        .await?;
    child.click("button[data-name]").await?;
    expect(&page, "#picked").not().to_have_text("").await?;
    Ok(())
}

async fn ux_keyboard_and_a11y(t: TestContext) -> Result<()> {
    let page = t.goto("/ux/a11y.html").await?;
    page.press("Tab").await?;
    expect(&page, "#skip").to_be_focused().await?;
    page.press("Control+k").await?;
    expect(&page, "#q").to_be_focused().await?;
    page.click("#open-trap").await?;
    // Tab stays inside the dialog
    for _ in 0..6 {
        page.press("Tab").await?;
    }
    let inside = page
        .eval("document.getElementById('trap').contains(document.activeElement)")
        .await?;
    ensure!(inside == Value::Bool(true), "focus left the dialog");
    page.click("#trap-save").await?;
    expect(&page, "#live")
        .to_have_text("Settings saved")
        .await?;
    // the page has four problems on purpose: the check must find them
    let report = pneumatic::a11y::scan(&page, &pneumatic::A11yOptions::wcag21aa()).await?;
    let found = serde_json::to_string(&report)?;
    for id in ["no-alt", "icon-only", "no-label"] {
        ensure!(found.contains(id), "the accessibility check missed #{id}");
    }
    Ok(())
}

async fn ux_responsive_layouts(t: TestContext) -> Result<()> {
    let page = t.goto("/ux/responsive.html").await?;
    for (w, layout, burger) in [
        (1200, "desktop", false),
        (800, "tablet", false),
        (390, "phone", true),
    ] {
        page.set_viewport(w, 800, 1.0, w < 600).await?;
        expect(&page, "#layout").to_have_text(layout).await?;
        if burger {
            expect(&page, "#burger").to_be_visible().await?;
            expect(&page, "#trends").to_be_hidden().await?;
        } else {
            expect(&page, "#burger").to_be_hidden().await?;
        }
    }
    page.clear_viewport().await?;
    Ok(())
}

async fn ux_languages_and_time_zones(t: TestContext) -> Result<()> {
    let page = t.goto("/ux/i18n.html?lang=de-DE&tz=Europe/Berlin").await?;
    expect(&page, "#amount")
        .to_contain_text(TextMatch::contains("€"))
        .await?;
    expect(&page, "#qty")
        .to_contain_text(TextMatch::contains("."))
        .await?;
    page.select_option("#lang", &["ar-EG"]).await?;
    expect(&page, "html")
        .to_have_attribute("dir", "rtl")
        .await?;
    page.select_option("#lang", &["en-US"]).await?;
    expect(&page, "html")
        .to_have_attribute("dir", "ltr")
        .await?;
    expect(&page, "#amount")
        .to_contain_text(TextMatch::contains("$"))
        .await?;
    Ok(())
}

async fn ux_frames_and_shadow_dom(t: TestContext) -> Result<()> {
    let page = t.goto("/ux/frames.html").await?;
    page.fill(
        "#outer >> enter-frame >> #inner >> enter-frame >> #gift",
        "Seeds",
    )
    .await?;
    page.click("#outer >> enter-frame >> #inner >> enter-frame >> #send")
        .await?;
    expect(&page, "#messages")
        .to_have_text("gift Seeds")
        .await?;
    // a frame that appears later, with no address
    page.wait_for_function("document.querySelector('#late-slot iframe')")
        .await?;
    page.fill("#late-slot iframe >> enter-frame >> #coupon", "SPRING10")
        .await?;
    page.click("#late-slot iframe >> enter-frame >> #apply")
        .await?;
    expect(&page, "#messages")
        .to_have_text("coupon SPRING10")
        .await?;
    // nested open shadow roots: plain selectors reach in
    page.click("#bump").await?;
    expect(&page, "#messages")
        .to_contain_text(TextMatch::contains("price"))
        .await?;
    Ok(())
}

// ------------------------------------------------------------------------------------------
// sessions, slow and failing requests, offline, live updates

async fn live_session_expires(t: TestContext) -> Result<()> {
    let page = t.goto("/live/").await?;
    page.fill("#user", "demo").await?;
    page.fill("#pass", "demo-pass").await?;
    page.fill("#ttl", "12").await?;
    page.click("#signin").await?;
    expect(&page, "#who").to_have_text("demo").await?;
    // the idle warning comes in the last 10 seconds
    expect(&page, "#idle")
        .timeout(Duration::from_secs(20))
        .to_be_visible()
        .await?;
    page.click("#extend").await?;
    expect(&page, "#session-message")
        .to_have_text("Session extended")
        .await?;
    page.click("#signout").await?;
    expect(&page, "#signin").to_be_visible().await?;
    Ok(())
}

async fn live_slow_flaky_and_failing_requests(t: TestContext) -> Result<()> {
    let page = t.goto("/live/").await?;
    page.click("#slow").await?;
    expect(&page, "#slow-out")
        .timeout(Duration::from_secs(15))
        .to_contain_text(TextMatch::contains("Report loaded in"))
        .await?;
    page.click("#flaky").await?;
    expect(&page, "#flaky-out")
        .to_have_text("Loaded on attempt 3")
        .await?;
    page.click("#fail").await?;
    expect(&page, "#fail-out")
        .to_contain_text(TextMatch::contains("(503)"))
        .await?;
    page.click("#link-500").await?;
    expect(&page, "#error-title").to_be_visible().await?;
    Ok(())
}

async fn live_offline_and_websocket(t: TestContext) -> Result<()> {
    let page = t.goto("/live/").await?;
    page.set_offline(true).await?;
    expect(&page, "#offline").to_be_visible().await?;
    page.click("#save-offline").await?;
    expect(&page, "#save-out")
        .to_have_text("Waiting to send 1 note(s)")
        .await?;
    page.set_offline(false).await?;
    expect(&page, "#save-out")
        .to_have_text("Sent 1 saved note(s)")
        .await?;
    page.click("#connect").await?;
    expect(&page, "#ws-status").to_have_text("open").await?;
    page.wait_for_function("Number(document.getElementById('tick-count').textContent) >= 3")
        .await?;
    page.fill("#say", "ping").await?;
    page.click("#send").await?;
    expect(&page, "#ticks")
        .to_contain_text(TextMatch::contains("pong"))
        .await?;
    page.click("#disconnect").await?;
    expect(&page, "#ws-status").to_have_text("closed").await?;
    Ok(())
}

fn main() {
    let list = tests![
        modals_cookie_banner_then_late_popup @modals,
        modals_stacked_and_escape @modals,
        modals_native_dialogs_drawer_and_menu @modals,
        modals_alert_confirm_prompt @modals,
        data_grid_matches_the_api @data,
        data_filter_page_and_deep_link @data,
        data_infinite_scroll @data,
        graphics_charts_match_their_data @graphics,
        graphics_drag_drop_and_slider @graphics,
        graphics_widgets @graphics,
        files_every_download_is_what_it_says @files,
        files_report_pdf_matches_the_page @files,
        files_upload @files,
        forms_validation_then_success @forms,
        ux_popup_window @ux,
        ux_keyboard_and_a11y @ux,
        ux_responsive_layouts @ux,
        ux_languages_and_time_zones @ux,
        ux_frames_and_shadow_dom @ux,
        live_session_expires @live,
        live_slow_flaky_and_failing_requests @live,
        live_offline_and_websocket @live,
    ];
    Runner::new(list).exit()
}
