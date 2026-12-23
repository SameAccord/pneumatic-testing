//! The steps of `bench/compare_flow.py`, from Rust, writing the same JSON, so pneumatic's Rust
//! API can be compared with Python Playwright on the same browser.
//!
//! ```text
//! cargo run --release --example bench_flow -- --url http://127.0.0.1:8099/ --exe PATH \
//!     [--actions 50] [--contexts 4] [--loops 2] [--concurrent] [--json out.json]
//! ```
//!
//! `--concurrent` runs each loop's flows at once (one context each, one browser), which the
//! Rust API allows and a sync Python script does not; without it they run one at a time, as in
//! the Python script.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Instant;

use anyhow::{Context as _, Result, bail, ensure};
use pneumatic::{Driver, LaunchOptions, State, Tab, fixture};
use serde_json::json;

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

async fn flow(tab: &Tab, base: &str, id: &str, want: &str) -> Result<()> {
    tab.goto(base).await?;
    tab.fill("#username", "qa.user").await?;
    tab.fill("#password", "fixture-password").await?;
    tab.click("#signin").await?;
    tab.fill("#record", id).await?;
    tab.click("#go").await?;
    let shown = tab.text("#result .name").await?;
    if shown != want {
        bail!("{id}: page shows {shown:?}, expected {want:?}");
    }
    tab.evaluate("document.querySelectorAll('#activity tbody tr').length")
        .await?;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let (mut url, mut exe, mut json_out) = (None, None, None::<PathBuf>);
    let (mut actions, mut contexts, mut loops, mut concurrent) = (50usize, 4usize, 2usize, false);
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--url" => url = it.next(),
            "--exe" => exe = it.next().map(PathBuf::from),
            "--json" => json_out = it.next().map(PathBuf::from),
            "--actions" => actions = it.next().context("--actions N")?.parse()?,
            "--contexts" => contexts = it.next().context("--contexts N")?.parse()?,
            "--loops" => loops = it.next().context("--loops N")?.parse()?,
            "--concurrent" => concurrent = true,
            other => bail!("unknown argument {other}"),
        }
    }
    let url = url.context("--url URL")?;
    let base = if url.ends_with('/') {
        url
    } else {
        format!("{url}/")
    };
    let bench = format!("{base}bench");
    let mut startup = BTreeMap::new();
    startup.insert("import", 0.0);
    startup.insert("start_driver", 0.0);

    let t = Instant::now();
    let driver = Driver::launch(LaunchOptions {
        executable: exe.clone(),
        ..Default::default()
    })
    .await?;
    startup.insert("launch_browser", ms(t));
    let t = Instant::now();
    let ctx = driver.new_context().await?;
    let tab = driver.new_tab_in(&ctx).await?;
    startup.insert("new_context_and_page", ms(t));
    let t = Instant::now();
    tab.goto(&bench).await?;
    tab.wait_for("#rows tbody tr", State::Visible).await?;
    startup.insert("first_page", ms(t));
    let total: f64 = startup.values().sum();
    startup.insert("total", total);

    let mut acts: BTreeMap<&str, Vec<f64>> = BTreeMap::new();
    macro_rules! timed {
        ($name:expr, $e:expr) => {{
            let s = Instant::now();
            let r = $e.await?;
            acts.entry($name).or_default().push(ms(s));
            r
        }};
    }
    let table_js = "[...document.querySelectorAll('#rows tbody tr')].map(r => r.innerText)";
    for i in 0..actions {
        let name = format!("Name {i}");
        timed!("goto", tab.goto(&bench));
        timed!("fill", tab.fill("#name", &name));
        timed!("click", tab.click("#inc"));
        let got = timed!("text_content", tab.text("#count"));
        ensure!(got == "1", "click did not register: count is {got:?}");
        ensure!(timed!("input_value", tab.input_value("#name")) == name);
        ensure!(timed!("is_visible", tab.is_visible("#inc")));
        ensure!(timed!("evaluate", tab.evaluate("1 + 1")) == json!(2));
        let rows = timed!("table_read_50_rows", tab.evaluate(table_js));
        ensure!(rows.as_array().map_or(0, Vec::len) == 50);
        if i % 5 == 0 {
            timed!("screenshot", tab.screenshot(false));
        }
    }
    drop(tab);
    driver.close_context(ctx).await?;

    let mut flows = Vec::new();
    for _ in 0..loops {
        let mut jobs = Vec::new();
        for i in 0..contexts {
            let (id, name, _) = fixture::RECORDS[i % fixture::RECORDS.len()];
            let (driver, base) = (&driver, base.clone());
            jobs.push(async move {
                let s = Instant::now();
                let ctx = driver.new_context().await?;
                let tab = driver.new_tab_in(&ctx).await?;
                flow(&tab, &base, id, name).await?;
                drop(tab);
                driver.close_context(ctx).await?;
                anyhow::Ok(s.elapsed().as_secs_f64())
            });
        }
        if concurrent {
            for r in futures::future::join_all(jobs).await {
                flows.push(r?);
            }
        } else {
            for j in jobs {
                flows.push(j.await?);
            }
        }
    }

    let t = Instant::now();
    driver.close().await?;
    startup.insert("shutdown", ms(t));
    let driver_name = if concurrent {
        "rust-concurrent"
    } else {
        "rust"
    };
    let out = json!({
        "driver": driver_name,
        "exe": exe,
        "startup_ms": startup,
        "actions_ms": acts,
        "flows_s": flows,
    });
    let text = serde_json::to_string_pretty(&out)?;
    match json_out {
        Some(p) => std::fs::write(p, text)?,
        None => println!("{text}"),
    }
    Ok(())
}
