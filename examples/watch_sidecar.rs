//! The sidecar in a real browser: one driver plays "someone else's suite", a second one attaches
//! over CDP and watches (what `pneumatic-watch --cdp` does). The suite visits the fixture's pages,
//! opens and closes a tab, and closes the browser; the watcher must report the issues on those
//! pages, judge the tab that closed too soon from its traffic, notice the browser going away,
//! and leave the suite's pages working.
//!
//! cargo run --example watch_sidecar -- [--no-sandbox] [--out DIR]

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use pneumatic::watch::{self, WatchOptions};
use pneumatic::{Driver, LaunchOptions, Severity, fixture};

#[tokio::main]
async fn main() -> Result<()> {
    let mut no_sandbox = false;
    let mut out = PathBuf::from("target/watch_sidecar");
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--no-sandbox" => no_sandbox = true,
            "--out" => out = PathBuf::from(args.next().context("--out DIR")?),
            other => bail!("unknown option {other}"),
        }
    }
    let _ = std::fs::remove_dir_all(&out);
    let (addr, _server) = fixture::serve("127.0.0.1:0").await?;
    let base = format!("http://{addr}");

    // "their" browser
    let suite = Driver::launch(LaunchOptions {
        no_sandbox,
        ..Default::default()
    })
    .await?;
    // the sidecar
    let watcher = Driver::connect(
        suite.ws_url(),
        LaunchOptions {
            blazor_hook: false,
            ..Default::default()
        },
    )
    .await?;
    let opts = WatchOptions {
        out_dir: Some(out.clone()),
        print: true,
        quiet: Duration::from_millis(700),
        fail_on: Some(Severity::Medium),
        ..Default::default()
    };
    let watching = tokio::spawn(async move {
        // no stop signal: the watch ends when the suite closes its browser
        let r = watch::watch(&watcher, "cdp example", opts, std::future::pending()).await;
        let _ = watcher.close().await;
        r
    });

    let tab = suite.new_tab().await?;
    tab.goto(&format!("{base}/")).await?;
    tokio::time::sleep(Duration::from_millis(2500)).await;
    tab.goto(&format!("{base}/error")).await?;
    tokio::time::sleep(Duration::from_millis(2500)).await;
    tab.goto(&format!("{base}/network")).await?;
    // the suite keeps working while it is watched
    let title = tab.title().await?;
    ensure!(!title.is_empty(), "the watched page lost its title");
    let pneumatic_global = tab.eval("typeof window.__pneumatic").await?;
    println!("suite page title {title:?}; window.__pneumatic is {pneumatic_global}");
    tokio::time::sleep(Duration::from_millis(2500)).await;

    // a tab that closes before the watcher can scan it: judged from its traffic
    let quick = suite.new_tab().await?;
    quick.goto(&format!("{base}/error?quick=1")).await?;
    quick.close().await?;
    tokio::time::sleep(Duration::from_millis(1200)).await;

    suite.close().await?;
    let report = tokio::time::timeout(Duration::from_secs(20), watching)
        .await
        .context("the watcher did not notice the browser closing")??
        .context("watch")?;

    println!(
        "\n{} page(s), {} finding(s), {} live scan(s) ({} cut short), {} judged offline",
        report.pages.len(),
        report.findings().count(),
        report.scan_runs,
        report.scan_errors,
        report.offline_pages
    );
    for p in &report.pages {
        println!("  {} : {} finding(s)", p.url, p.findings.len());
    }
    let has = |path: &str, id: &str| {
        report.pages.iter().any(|p| {
            p.url.starts_with(&format!("{base}{path}"))
                && p.findings
                    .iter()
                    .any(|f| format!("{}/{}", f.scan.name(), f.finding.id).starts_with(id))
        })
    };
    ensure!(
        has("/", "security/header.csp_missing"),
        "no CSP finding on the login page"
    );
    ensure!(has("/error", "leaks/"), "no leak finding on the error page");
    ensure!(
        report.scan_runs >= 3,
        "expected a live scan per page, got {}",
        report.scan_runs
    );
    ensure!(
        report.offline_pages >= 1,
        "the quickly closed tab was not judged from its traffic"
    );
    ensure!(
        !report.over_gate().is_empty(),
        "the gate should catch the missing CSP"
    );
    for f in [
        "pneumatic-watch.json",
        "pneumatic-watch.md",
        "pneumatic-watch.junit.xml",
    ] {
        ensure!(out.join(f).exists(), "{f} not written");
    }
    let json = std::fs::read_to_string(out.join("pneumatic-watch.json"))?;
    ensure!(
        !json.contains("123-45-6789"),
        "an unmasked value reached the report"
    );
    println!("ok: report in {}", out.display());
    Ok(())
}
