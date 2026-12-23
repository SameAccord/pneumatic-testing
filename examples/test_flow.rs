//! A typical test, end to end, against the local fixture app (synthetic data only):
//! sign in, search a record, wait through the loading overlay, compare the name with the
//! expected value (from SQL Server when `PNEUMATIC_MSSQL` is set and built with `--features mssql`,
//! otherwise the fixture's table), scrape the activity table, save a screenshot and PDF, run the
//! passive scans (security, accessibility, sensitive data, API over-sharing, leaky errors, page
//! inventory), then close and check no Chromium process is left.
//!
//! cargo run --release --example test_flow -- [--url URL] [--contexts N] [--block-images]
//!     [--memory-saver] [--no-sandbox] [--out DIR] [--loops N]
//!     [--trace on|off|retain-on-failure|on-first-retry] [--save-state FILE] [--state FILE]
//!     [--blazor] [--watchdog] [--junit FILE] [--html FILE]
//!
//! `--blazor` adds the fixture's prerendered Blazor page: actions wait for the SignalR circuit,
//! and the elements are found with role and label locators. `--watchdog` records memory and
//! CPU of the driver and the Chromium tree per loop and cleans up browsers left by dead runs.
//! `--junit` / `--html` write test reports (JUnit XML for Azure DevOps, a page with trace links).
//!
//! `--save-state` writes the signed-in cookies and storage after the first flow; `--state`
//! starts every context from such a file and skips the sign-in. These files hold live session
//! tokens: keep them out of git.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use pneumatic::report::{TestResult, TestRun};
use pneumatic::storage_state::StorageState;
use pneumatic::trace::{TraceMode, TraceOptions};
use pneumatic::watchdog::{self, Watchdog};
use pneumatic::{
    A11yOptions, BlazorWait, Driver, LaunchOptions, Severity, Tab, by_label, by_role, fixture,
};

struct Args {
    url: Option<String>,
    contexts: usize,
    loops: usize,
    out: PathBuf,
    launch: LaunchOptions,
    trace: TraceMode,
    save_state: Option<PathBuf>,
    state: Option<PathBuf>,
    blazor: bool,
    watchdog: bool,
    junit: Option<PathBuf>,
    html: Option<PathBuf>,
}

fn args() -> Result<Args> {
    let mut a = Args {
        url: None,
        contexts: 1,
        loops: 1,
        out: PathBuf::from("target/test_flow"),
        launch: LaunchOptions::default(),
        trace: TraceMode::Off,
        save_state: None,
        state: None,
        blazor: false,
        watchdog: false,
        junit: None,
        html: None,
    };
    let mut it = std::env::args().skip(1);
    while let Some(x) = it.next() {
        match x.as_str() {
            "--url" => a.url = it.next(),
            "--contexts" => a.contexts = it.next().context("--contexts N")?.parse()?,
            "--loops" => a.loops = it.next().context("--loops N")?.parse()?,
            "--out" => a.out = it.next().context("--out DIR")?.into(),
            "--block-images" => {
                a.launch.block.images = true;
                a.launch.block.fonts = true;
            }
            "--memory-saver" => a.launch.memory_saver = true,
            "--no-sandbox" => a.launch.no_sandbox = true,
            "--headed" => a.launch.headless = false,
            "--trace" => {
                let m = it.next().context("--trace MODE")?;
                a.trace = TraceMode::parse(&m)
                    .context("--trace on|off|retain-on-failure|on-first-retry")?;
            }
            "--save-state" => a.save_state = Some(it.next().context("--save-state FILE")?.into()),
            "--state" => a.state = Some(it.next().context("--state FILE")?.into()),
            "--blazor" => a.blazor = true,
            "--watchdog" => a.watchdog = true,
            "--junit" => a.junit = Some(it.next().context("--junit FILE")?.into()),
            "--html" => a.html = Some(it.next().context("--html FILE")?.into()),
            other => bail!("unknown argument {other}"),
        }
    }
    Ok(a)
}

/// Expected record name: SQL Server when configured, else the fixture table.
async fn expected_name(id: &str) -> Result<String> {
    #[cfg(feature = "mssql")]
    if std::env::var("PNEUMATIC_MSSQL").is_ok_and(|v| !v.trim().is_empty()) {
        let sql = std::env::var("PNEUMATIC_EXPECT_SQL")
            .unwrap_or_else(|_| "SELECT name FROM dbo.Records WHERE id = @P1".into());
        let mut db = pneumatic::sql::Sql::from_env("PNEUMATIC_MSSQL").await?;
        return db.scalar_string(&sql, &[id]).await;
    }
    fixture::RECORDS
        .iter()
        .find(|p| p.0 == id)
        .map(|p| p.1.to_string())
        .context("unknown record id")
}

async fn one_flow(tab: &Tab, base: &str, id: &str, signed_in: bool) -> Result<usize> {
    if signed_in {
        // saved login state: go straight to the app
        tab.goto(&format!("{}/app", base.trim_end_matches('/')))
            .await?;
    } else {
        tab.goto(base).await?;
        // the login form renders ~500 ms after load, like a Blazor component
        tab.fill("#username", "qa.user").await?;
        tab.fill("#password", "fixture-password").await?;
        tab.click("#signin").await?;
    }
    // a "Please wait..." overlay covers the page; click waits until the button is uncovered
    tab.fill("#record", id).await?;
    tab.click("#go").await?;
    let shown = tab.text("#result .name").await?;
    let want = expected_name(id).await?;
    if shown != want {
        bail!("{id}: page shows {shown:?}, expected {want:?}");
    }
    let rows = tab
        .evaluate("document.querySelectorAll('#activity tbody tr').length")
        .await?
        .as_u64()
        .unwrap_or(0) as usize;
    Ok(rows)
}

/// The prerendered Blazor page: the form shows at once but ignores clicks until the circuit
/// is up. Without the Blazor wait the first click is lost and the result never appears.
async fn blazor_flow(tab: &Tab, base: &str, id: &str) -> Result<()> {
    tab.goto(&format!("{}/blazor?delay=800", base.trim_end_matches('/')))
        .await?;
    // from here on, every action waits for window.Blazor + a connected circuit
    tab.set_blazor_wait(Some(BlazorWait::default()));
    tab.fill(&by_label("Record number"), id).await?;
    tab.click(&by_role("button").name("Search").to_string())
        .await?;
    tab.wait_for("#result span", pneumatic::State::Attached)
        .await?;
    tab.set_blazor_wait(None);
    let shown = tab.text("role=status").await?;
    let want = expected_name(id).await?;
    if !shown.contains(&want) {
        bail!("{id} on the Blazor page: shows {shown:?}, expected {want:?}");
    }
    Ok(())
}

/// `path` relative to the report's folder when it is inside it, so the links survive copying
/// the results folder (Azure DevOps artifacts).
fn link(report: Option<&std::path::Path>, path: &std::path::Path) -> String {
    let base = report
        .and_then(|r| r.parent())
        .and_then(|d| std::fs::canonicalize(d).ok());
    let full = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    match base.and_then(|b| full.strip_prefix(&b).ok().map(|p| p.to_path_buf())) {
        Some(rel) => rel.display().to_string().replace('\\', "/"),
        None => full.display().to_string(),
    }
}

#[cfg(target_os = "linux")]
fn peak_rss_mb() -> f64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("VmHWM:"))
                .map(str::to_string)
        })
        .and_then(|l| {
            l.split_whitespace()
                .nth(1)
                .and_then(|k| k.parse::<f64>().ok())
        })
        .map(|kb| kb / 1024.0)
        .unwrap_or(0.0)
}
#[cfg(not(target_os = "linux"))]
fn peak_rss_mb() -> f64 {
    0.0
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("PNEUMATIC_LOG")
                // chromiumoxide warns on every protocol event newer than its generated types
                // (Edge sends many); harmless, so only its errors show by default
                .unwrap_or_else(|_| "warn,chromiumoxide::handler=error".into()),
        )
        .init();
    let a = args()?;
    let (base, _server) = match &a.url {
        Some(u) => (u.clone(), None),
        None => {
            let (addr, task) = fixture::serve("127.0.0.1:0").await?;
            (format!("http://{addr}/"), Some(task))
        }
    };
    std::fs::create_dir_all(&a.out)?;
    let state = a.state.as_deref().map(StorageState::load).transpose()?;
    let started = Instant::now();
    // For an app that is Blazor on every page, set `LaunchOptions::blazor` instead.
    let driver = Driver::launch(a.launch.clone()).await?;
    let pid = driver.chrome_pid();
    let wd = if a.watchdog {
        Some(Watchdog::start(pid, Duration::from_millis(250))?)
    } else {
        None
    };
    let mut run = TestRun::new("pneumatic fixture flow");
    run.property("base_url", &base);
    run.property("contexts", &a.contexts.to_string());
    let mut failures = 0usize;
    println!(
        "Chromium pid {pid:?}, {} context(s), {} loop(s), {base}",
        a.contexts, a.loops
    );

    for lp in 0..a.loops {
        if let Some(w) = &wd {
            w.begin(&format!("loop {lp}"));
        }
        // one isolated context per simulated test, all in one browser process
        let mut jobs = Vec::new();
        for i in 0..a.contexts {
            let ctx = driver.new_context().await?;
            let tab = driver.new_tab_in(&ctx).await?;
            if let Some(st) = &state {
                tab.set_storage_state(st).await?;
            }
            if a.trace.active_for(0) {
                tab.start_trace(TraceOptions {
                    mode: a.trace,
                    dir: a.out.join("traces"),
                    name: format!("loop{lp}-context{i}"),
                    ..Default::default()
                })?;
            }
            let id = fixture::RECORDS[i % fixture::RECORDS.len()].0;
            let base = base.clone();
            let signed_in = state.is_some();
            let blazor = a.blazor;
            jobs.push(async move {
                let t0 = Instant::now();
                let mut r = one_flow(&tab, &base, id, signed_in).await;
                if blazor && r.is_ok() {
                    r = blazor_flow(&tab, &base, id).await.map(|_| r.unwrap_or(0));
                }
                (i, ctx, tab, r, t0.elapsed())
            });
        }
        let results = futures::future::join_all(jobs).await;
        // contexts share one browser, so a loop's usage is shared by its tests
        let usage = wd.as_ref().map(|w| w.end());
        if let Some(u) = &usage {
            println!("loop {lp} resources: {}", u.summary());
        }
        for (i, ctx, tab, r, took) in results {
            match &r {
                Ok(rows) => {
                    println!("loop {lp} context {i}: pass in {took:.2?}, activity rows {rows}")
                }
                Err(e) => println!("loop {lp} context {i}: FAIL in {took:.2?}: {e:#}"),
            }
            if let Some(u) = &usage {
                tab.trace_meta("resources", &u.summary());
            }
            let trace = tab.stop_trace(Some(r.is_ok()))?;
            if let Some(dir) = &trace {
                println!("trace: {}", dir.join("index.html").display());
            }
            let name = format!("loop {lp} context {i}");
            let secs = took.as_secs_f64();
            let mut tr = match &r {
                Ok(_) => TestResult::passed(&name, secs),
                Err(e) => TestResult::failed(&name, secs, &format!("{e:#}")),
            };
            tr = tr.with_classname("fixture.flow");
            if let Some(dir) = &trace {
                let report = a.html.as_deref().or(a.junit.as_deref());
                tr = tr.with_trace(&link(report, &dir.join("index.html")));
            }
            if let Some(u) = &usage {
                tr = tr.with_usage(u.clone());
            }
            run.add(tr);
            if lp == 0
                && i == 0
                && let Some(path) = &a.save_state
            {
                let st = tab.storage_state().await?;
                st.save(path)?;
                println!(
                    "login state saved to {} (live session tokens: keep out of git)",
                    path.display()
                );
            }
            if lp == 0 && i == 0 {
                std::fs::write(a.out.join("search.png"), tab.screenshot(true).await?)?;
                std::fs::write(a.out.join("search.pdf"), tab.pdf().await?)?;
                let sec = tab.security_scan().await?;
                std::fs::write(a.out.join("security.md"), sec.to_markdown())?;
                println!(
                    "security: {} findings, {} medium or high",
                    sec.findings.len(),
                    sec.at_least(Severity::Medium).len()
                );
                let ax = tab.accessibility_scan(&A11yOptions::wcag21aa()).await?;
                std::fs::write(a.out.join("accessibility.md"), ax.to_markdown())?;
                println!("accessibility: {} violation rule(s)", ax.violations.len());
                let (pii, hits) = pneumatic::sensitive::scan(&tab, &Default::default()).await?;
                std::fs::write(a.out.join("sensitive.md"), pii.to_markdown())?;
                println!("sensitive data: {} masked hit(s)", hits.len());
                let over = pneumatic::overshare::check(&tab, 50).await?;
                std::fs::write(a.out.join("overshare.md"), over.to_markdown())?;
                println!(
                    "api over-sharing: {} finding(s)",
                    over.report.findings.len()
                );
                let leaks = pneumatic::leaks::scan(&tab, 50).await?;
                std::fs::write(a.out.join("leaks.md"), leaks.to_markdown())?;
                println!("leaky errors: {} finding(s)", leaks.findings.len());
                let mut inv = pneumatic::inventory::capture(&tab).await?;
                inv.mask(pneumatic::sensitive::Scanner::default_ref());
                inv.save(&a.out.join("inventory.json"))?;
                println!("inventory: {} labelled value(s)", inv.values().len());
            }
            drop(tab);
            driver.close_context(ctx).await?;
            if r.is_err() {
                failures += 1;
            }
        }
    }

    drop(wd);
    driver.close().await?;
    if a.watchdog {
        let c = watchdog::cleanup_leftovers(false)?;
        println!("cleanup: {}", c.summary());
    }
    if let Some(p) = &a.junit {
        run.write_junit(p)?;
        println!("JUnit: {}", p.display());
    }
    if let Some(p) = &a.html {
        run.write_html(p)?;
        println!("HTML report: {}", p.display());
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    if let Some(pid) = pid {
        #[cfg(target_os = "linux")]
        if std::path::Path::new(&format!("/proc/{pid}")).exists() {
            bail!("Chromium {pid} is still running after close");
        }
        let _ = pid;
    }
    println!(
        "done in {:.2?}; driver peak RSS {:.1} MB (Chromium not included); reports in {}",
        started.elapsed(),
        peak_rss_mb(),
        a.out.display()
    );
    if failures > 0 {
        bail!("{failures} test(s) failed");
    }
    Ok(())
}
