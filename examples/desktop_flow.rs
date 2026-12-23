//! Drive a Blazor Hybrid desktop app (WebView2) end to end: launch, sign in, search, check a
//! table's formats, open a second window, run the scans, detect a crash, and check that
//! nothing is left running. Windows only.
//!
//! ```text
//! dotnet build fixtures/blazor-hybrid -c Release
//! cargo run --release --example desktop_flow -- fixtures/blazor-hybrid/bin/Release/net10.0-windows/PneumaticHybridFixture.exe
//! ```
//!
//! Point it at your own app with `--page` (text in the window's URL or title) and change the
//! selectors; the fixture's screen is described in `fixtures/blazor-hybrid/README.md`.

use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use pneumatic::desktop::{AppOptions, DesktopApp};
use pneumatic::sensitive::SensitiveOptions;
use pneumatic::watchdog::{Watchdog, cleanup_leftovers};
use pneumatic::{A11yOptions, BlazorWait, Impact, by_role, expect, expect_column};

#[tokio::main]
async fn main() -> Result<()> {
    // warnings (for example "app runs without a job object") go to stderr; PNEUMATIC_LOG=debug for more
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("PNEUMATIC_LOG")
                .unwrap_or_else(|_| "warn".into()),
        )
        .init();
    let mut args = std::env::args().skip(1);
    let mut exe = None;
    let mut page = None;
    let mut keep_profile = false;
    while let Some(a) = args.next() {
        match a.as_str() {
            "--page" => page = args.next(),
            "--no-isolate" => keep_profile = true,
            "-h" | "--help" => {
                println!("desktop_flow APP.exe [--page TEXT] [--no-isolate]");
                return Ok(());
            }
            other => exe = Some(other.to_string()),
        }
    }
    let exe = exe.context("give the path to the app's .exe")?;

    let mut opts = AppOptions::new(&exe);
    opts.page = page;
    opts.isolate = !keep_profile;
    opts.launch.timeout = Duration::from_secs(15);
    // Blazor Hybrid: wait for window.Blazor before every action, fail fast on the error banner
    opts.launch.blazor = Some(BlazorWait::hybrid());

    let t0 = Instant::now();
    let app = DesktopApp::launch(opts).await?;
    let profile = app.process().user_data_dir().map(|p| p.to_path_buf());
    println!(
        "launched pid {} (DevTools port {}) in {} ms",
        app.pid(),
        app.process().port(),
        t0.elapsed().as_millis()
    );
    let wd = Watchdog::start(Some(app.pid()), Duration::from_millis(250))?;
    wd.begin("desktop flow");

    let result = flow(&app).await;
    let usage = wd.end();
    println!("resources: {}", usage.summary());

    let status = app.close().await?;
    println!("closed (exited by itself: {})", status.is_some());
    if let Some(dir) = profile {
        if dir.exists() {
            bail!("throwaway profile was not deleted: {}", dir.display());
        }
        println!("PASS throwaway WebView2 profile deleted");
    }
    let left = cleanup_leftovers(true)?;
    if !left.processes.is_empty() {
        bail!("processes left behind: {:?}", left.processes);
    }
    println!("PASS nothing left running");
    result?;

    crash_is_reported(&exe).await?;
    println!("all desktop checks passed");
    Ok(())
}

async fn flow(app: &DesktopApp) -> Result<()> {
    let t = Instant::now();
    let ms = || format!("{:>6} ms", t.elapsed().as_millis());
    let tab = app.main_tab().await?;
    println!(
        "main window: \"{}\" {}",
        tab.title().await?,
        tab.url().await?
    );
    tab.wait_for_blazor(&BlazorWait::hybrid()).await?;
    println!("{} PASS Blazor is ready", ms());

    tab.fill("#username", "qa.user").await?;
    tab.click("#signin").await?;
    expect(&tab, "#whoami")
        .to_have_text("Signed in as qa.user")
        .await?;
    tab.fill(
        &pneumatic::by_label("Record number").to_string(),
        "REC-0042",
    )
    .await?;
    // the search shows a loading overlay first: the click and expect wait it out
    tab.click(&by_role("button").name("Search").to_string())
        .await?;
    expect(&tab, "#result .name")
        .to_have_text("Example, Alice")
        .await?;
    println!("{} PASS sign in and search", ms());

    expect_column(&tab, "#recent", "Last visit")
        .to_match_format("date:MM/DD/YYYY")
        .await?;
    expect_column(&tab, "#recent", "Last visit")
        .to_be_sorted("desc date:MM/DD/YYYY")
        .await?;
    expect_column(&tab, "#recent", "Amount")
        .to_match_format("currency:$:2")
        .await?;
    println!("{} PASS table formats and sort order", ms());

    // a second window with its own WebView
    tab.click("#details").await?;
    // matched by the page's <title>, not the window caption
    let details = app
        .wait_for_window("Record details", Duration::from_secs(15))
        .await?;
    expect(&details, "#details .dob")
        .to_have_text("1984-03-12")
        .await?;
    println!(
        "{} PASS second window ({} windows open)",
        ms(),
        app.windows().await?.len()
    );

    let (report, _) = pneumatic::sensitive::scan(&tab, &SensitiveOptions::default()).await?;
    println!(
        "{} sensitive-data scan: {} finding(s) (values on screen are info)",
        ms(),
        report.findings.len()
    );
    let a11y = tab.accessibility_scan(&A11yOptions::wcag21aa()).await?;
    println!(
        "accessibility: {} violation(s), {} to review",
        a11y.violations.len(),
        a11y.incomplete.len()
    );
    a11y.assert_below(Impact::Critical)?;
    println!("{} PASS no critical accessibility violations", ms());
    Ok(())
}

/// A crash shows up as "no longer running (exit code 3)", not as a selector timeout.
async fn crash_is_reported(exe: &str) -> Result<()> {
    let mut opts = AppOptions::new(exe);
    opts.launch.blazor = Some(BlazorWait::hybrid());
    let app = DesktopApp::launch(opts).await?;
    let tab = app.main_tab().await?;
    tab.fill("#username", "qa.user").await?;
    tab.click("#signin").await?;
    // the click itself may fail: the process ends while the click is being answered
    let _ = tab.click("#crash").await;
    let start = Instant::now();
    while app.exit_status().is_none() && start.elapsed() < Duration::from_secs(10) {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let err = app
        .ensure_running()
        .err()
        .context("the app should have exited")?;
    if !err.to_string().contains("exit code 3") {
        bail!("unexpected crash report: {err}");
    }
    println!("PASS crash reported: {err}");
    app.close().await?;
    Ok(())
}
