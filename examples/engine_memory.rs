//! What each browser engine costs for one synthetic check: the same flow as a pneumatic-monitor
//! browser check (sign in, search, read the result, then the Blazor page) against the fixture
//! app, with the peak memory of the browser's whole process tree sampled every 50 ms.
//!
//! ```text
//! cargo run --release --example engine_memory -- [--runs 3] [--only shell,shell-single,firefox]
//! ```
//!
//! Engines: `shell` (chrome-headless-shell, memory_saver, as pneumatic-monitor runs it),
//! `shell-single` (the same with `single_process`), `chrome` and `chrome-single` (installed
//! Chrome), `msedge` and `msedge-single`, `firefox` (memory_saver profile). Missing browsers
//! are skipped. Results go to stdout as a Markdown table.

use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use pneumatic::firefox::{Firefox, find_firefox};
use pneumatic::watchdog::{TestUsage, Watchdog};
use pneumatic::{BlazorWait, BlockOptions, Channel, Driver, LaunchOptions, State};

const ALL: [&str; 7] = [
    "shell",
    "shell-single",
    "chrome",
    "chrome-single",
    "msedge",
    "msedge-single",
    "firefox",
];

struct Run {
    usage: TestUsage,
    launch_ms: u128,
    flow_ms: u128,
}

fn opts(single: bool, channel: Option<Channel>) -> LaunchOptions {
    LaunchOptions {
        channel,
        headless: true,
        timeout: Duration::from_secs(15),
        memory_saver: true,
        single_process: single,
        block: BlockOptions {
            images: true,
            fonts: true,
            media: true,
            stylesheets: false,
        },
        ..Default::default()
    }
}

macro_rules! flow {
    ($tab:expr, $base:expr) => {{
        let tab = $tab;
        tab.goto(&$base).await?;
        tab.fill("#username", "qa.user").await?;
        tab.fill("#password", "fixture-password").await?;
        tab.click("#signin").await?;
        tab.fill("#record", "REC-0042").await?;
        tab.click("#go").await?;
        let name = tab.text("#result .name").await?;
        anyhow::ensure!(name == "Example, Alice", "page shows {name:?}");
        tab.goto(&format!("{}/blazor?delay=300", $base)).await?;
        tab.wait_for_blazor(&BlazorWait::default()).await?;
        tab.fill("#record", "REC-0043").await?;
        tab.click("#go").await?;
        tab.wait_for("#result span", State::Attached).await?;
    }};
}

async fn chromium(single: bool, channel: Channel, base: &str) -> Result<Run> {
    let t0 = Instant::now();
    let d = Driver::launch(opts(single, Some(channel))).await?;
    let wd = Watchdog::start(d.chrome_pid(), Duration::from_millis(50))?;
    wd.begin("flow");
    let launch_ms = t0.elapsed().as_millis();
    let t1 = Instant::now();
    let r = async {
        let ctx = d.new_context().await?;
        let tab = d.new_tab_in(&ctx).await?;
        flow!(&tab, base);
        anyhow::Ok(())
    }
    .await;
    let flow_ms = t1.elapsed().as_millis();
    let usage = wd.end();
    d.close().await?;
    r?;
    Ok(Run {
        usage,
        launch_ms,
        flow_ms,
    })
}

async fn firefox(base: &str) -> Result<Run> {
    let t0 = Instant::now();
    let ff = Firefox::launch(opts(false, None)).await?;
    let wd = Watchdog::start(ff.pid(), Duration::from_millis(50))?;
    wd.begin("flow");
    let launch_ms = t0.elapsed().as_millis();
    let t1 = Instant::now();
    let r = async {
        let ctx = ff.new_context().await?;
        let tab = ff.new_tab_in(&ctx).await?;
        flow!(&tab, base);
        anyhow::Ok(())
    }
    .await;
    let flow_ms = t1.elapsed().as_millis();
    let usage = wd.end();
    ff.close().await?;
    r?;
    Ok(Run {
        usage,
        launch_ms,
        flow_ms,
    })
}

fn available(engine: &str) -> bool {
    let ch = |c: Channel| pneumatic::channel::resolve(None, Some(c), true).is_ok();
    match engine {
        "shell" | "shell-single" => ch(Channel::HeadlessShell),
        "chrome" | "chrome-single" => ch(Channel::Chrome),
        "msedge" | "msedge-single" => ch(Channel::Msedge),
        "firefox" => find_firefox().is_some(),
        _ => false,
    }
}

async fn one(engine: &str, base: &str) -> Result<Run> {
    let single = engine.ends_with("-single");
    match engine.trim_end_matches("-single") {
        "shell" => chromium(single, Channel::HeadlessShell, base).await,
        "chrome" => chromium(single, Channel::Chrome, base).await,
        "msedge" => chromium(single, Channel::Msedge, base).await,
        "firefox" => firefox(base).await,
        e => anyhow::bail!("unknown engine {e}"),
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let mut runs = 3usize;
    let mut only: Vec<String> = ALL.iter().map(|s| s.to_string()).collect();
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--runs" => runs = args.next().context("--runs N")?.parse()?,
            "--only" => {
                only = args
                    .next()
                    .context("--only a,b")?
                    .split(',')
                    .map(String::from)
                    .collect()
            }
            o => anyhow::bail!("unknown option {o}"),
        }
    }
    let (addr, _task) = pneumatic::fixture::serve("127.0.0.1:0").await?;
    let base = format!("http://{addr}");
    println!("| Engine | Runs | Peak memory (MB) | Peak processes | Start (ms) | Flow (ms) |");
    println!("|---|---|---|---|---|---|");
    for e in &only {
        if !available(e) {
            eprintln!("{e}: not installed, skipped");
            continue;
        }
        // one warm-up run (first start reads the binary from disk), not counted
        if let Err(err) = one(e, &base).await {
            eprintln!("{e}: {err:#}");
            continue;
        }
        let mut done = Vec::new();
        for _ in 0..runs {
            match one(e, &base).await {
                Ok(r) => done.push(r),
                Err(err) => eprintln!("{e}: {err:#}"),
            }
        }
        if done.is_empty() {
            continue;
        }
        let med = |mut v: Vec<f64>| {
            v.sort_by(|a, b| a.total_cmp(b));
            v[v.len() / 2]
        };
        let mem = med(done.iter().map(|r| r.usage.peak_browser_mb).collect());
        let lo = done
            .iter()
            .map(|r| r.usage.peak_browser_mb)
            .fold(f64::MAX, f64::min);
        let hi = done
            .iter()
            .map(|r| r.usage.peak_browser_mb)
            .fold(0.0, f64::max);
        let procs = done
            .iter()
            .map(|r| r.usage.peak_browser_processes)
            .max()
            .unwrap_or(0);
        let start = med(done.iter().map(|r| r.launch_ms as f64).collect());
        let flow = med(done.iter().map(|r| r.flow_ms as f64).collect());
        println!(
            "| {e} | {} | {mem:.0} ({lo:.0}-{hi:.0}) | {procs} | {start:.0} | {flow:.0} |",
            done.len()
        );
    }
    Ok(())
}
