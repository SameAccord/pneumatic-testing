//! pneumatic-watch: passive scans on other people's automation.
//!
//! ```text
//! pneumatic-watch --cdp http://127.0.0.1:9222 --out pneumatic-watch-report --fail-on high
//! pneumatic-watch --har session.har --out pneumatic-watch-report
//! ```
//!
//! With `--cdp` it attaches to a browser that a Playwright, Selenium, Cypress or Puppeteer suite
//! started with `--remote-debugging-port`, scans every page the suite visits, and exits when the
//! suite closes the browser (or on Ctrl+C). With `--har` it scans recorded traffic from any tool.
//! See docs/other-automation.md.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use pneumatic::sensitive::SensitiveOptions;
use pneumatic::watch::{self, WatchOptions, WatchReport};
use pneumatic::{Driver, LaunchOptions, ScanKind, har, recorded, scans};

const HELP: &str =
    "pneumatic-watch: run pneumatic's passive scans on another tool's browser or a HAR file.

Usage:
  pneumatic-watch --cdp http://127.0.0.1:9222 [options]   attach to a running browser
  pneumatic-watch --har FILE [--har FILE...] [options]    scan recorded traffic

Options:
  --out DIR            write pneumatic-watch.json, .md and .junit.xml here (default pneumatic-watch-report)
  --scans LIST         comma-separated: security, sensitive, overshare, leaks, persistence, a11y,
                       or all (default with --cdp: security,sensitive,leaks,overshare,persistence;
                       with --har: security,sensitive,leaks,persistence)
  --fail-on SEVERITY   exit 1 when a finding is at or above info, low, medium or high,
                       and 2 when no page was scanned at all
  --only PREFIX        only pages whose address starts with PREFIX (repeatable)
  --sensitive FILE     personal-data patterns (JSON, see README \"Sensitive data scan\")
  --wait SECONDS       with --cdp: how long to wait for the browser to appear (default 60)
  --quiet-ms MS        with --cdp: scan a page after this much network quiet (default 1500)
  --no-hold            with --cdp: do not pause new pages to record them from their start (a
                       page the suite navigates at once can then lose its first response)
  --no-print           do not print findings as they are found

Exit codes: 0 no findings over the gate, 1 findings over the gate, 2 could not run.
";

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("PNEUMATIC_LOG")
                .unwrap_or_else(|_| "pneumatic=info,pneumatic_watch=info".into()),
        )
        .with_writer(std::io::stderr)
        .init();
    match run().await {
        Ok(report) => {
            let bad = report.over_gate().len();
            eprintln!(
                "pneumatic-watch: {} page(s), {} finding(s){}",
                report.pages.len(),
                report.findings().count(),
                match report.fail_on {
                    Some(g) => format!(", {bad} at or above {}", g.label()),
                    None => String::new(),
                }
            );
            if report.fail_on.is_some() && report.pages.is_empty() {
                eprintln!("pneumatic-watch: no page was scanned, so --fail-on has nothing to pass");
                std::process::exit(2);
            }
            std::process::exit(if bad > 0 { 1 } else { 0 });
        }
        Err(e) => {
            eprintln!("pneumatic-watch: {e:#}");
            std::process::exit(2);
        }
    }
}

async fn run() -> Result<WatchReport> {
    let mut cdp: Option<String> = None;
    let mut hars: Vec<PathBuf> = Vec::new();
    let mut out = PathBuf::from("pneumatic-watch-report");
    let mut scan_list: Option<String> = None;
    let mut fail_on = None;
    let mut only = Vec::new();
    let mut sensitive: Option<PathBuf> = None;
    let mut wait = Duration::from_secs(60);
    let mut quiet = Duration::from_millis(1500);
    let mut print = true;
    let mut hold = true;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let mut val = |n: &str| args.next().ok_or_else(|| anyhow!("{n} needs a value"));
        match a.as_str() {
            "--cdp" => cdp = Some(val("--cdp")?),
            "--har" => hars.push(PathBuf::from(val("--har")?)),
            "--out" => out = PathBuf::from(val("--out")?),
            "--scans" => scan_list = Some(val("--scans")?),
            "--fail-on" => fail_on = scans::parse_gate(&val("--fail-on")?)?,
            "--only" => only.push(val("--only")?),
            "--sensitive" => sensitive = Some(PathBuf::from(val("--sensitive")?)),
            "--wait" => wait = pneumatic::dbcheck::secs(val("--wait")?.parse().context("--wait")?),
            "--quiet-ms" => {
                quiet = Duration::from_millis(val("--quiet-ms")?.parse().context("--quiet-ms")?)
            }
            "--no-print" => print = false,
            "--no-hold" => hold = false,
            "-h" | "--help" => {
                print!("{HELP}");
                std::process::exit(0);
            }
            other if other.ends_with(".har") && !other.starts_with('-') => {
                hars.push(PathBuf::from(other))
            }
            other => bail!("unknown option {other}\n\n{HELP}"),
        }
    }
    let mut scan_opts = pneumatic::ScanOptions::default();
    if let Some(p) = &sensitive {
        scan_opts.sensitive = SensitiveOptions::from_file(p)?;
        pneumatic::sensitive::set_global(&scan_opts.sensitive)?;
    }

    match (cdp, hars.is_empty()) {
        (Some(_), false) => bail!("give --cdp or --har, not both"),
        (None, true) => bail!("give --cdp URL or --har FILE\n\n{HELP}"),
        (None, false) => {
            let kinds = match &scan_list {
                Some(s) => ScanKind::parse_list(s)?,
                None => recorded::SUPPORTED.to_vec(),
            };
            let mut pages = Vec::new();
            for h in &hars {
                pages.extend(har::load(h)?);
            }
            let source = format!(
                "har {}",
                hars.iter()
                    .map(|h| h.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            let mut report =
                watch::report_for_recorded(&source, &pages, &kinds, &scan_opts, fail_on);
            report
                .pages
                .retain(|p| only.is_empty() || only.iter().any(|o| p.url.starts_with(o.as_str())));
            if print {
                for f in report.findings() {
                    println!("{}", f.line());
                }
            }
            report.write(&out)?;
            eprintln!("pneumatic-watch: report in {}", out.display());
            Ok(report)
        }
        (Some(url), true) => {
            let kinds = match &scan_list {
                Some(s) => ScanKind::parse_list(s)?,
                None => watch::DEFAULT_SCANS.to_vec(),
            };
            let opts = LaunchOptions {
                // never change the watched pages
                blazor_hook: false,
                ..Default::default()
            };
            let start = Instant::now();
            let driver = loop {
                match Driver::connect(&url, opts.clone()).await {
                    Ok(d) => break d,
                    Err(e) if start.elapsed() < wait => {
                        tracing::debug!("waiting for {url}: {e}");
                        tokio::time::sleep(Duration::from_millis(500)).await;
                    }
                    Err(e) => {
                        return Err(anyhow!(
                            "no browser at {url} after {}s: {e}. Start the browser with --remote-debugging-port.",
                            wait.as_secs()
                        ));
                    }
                }
            };
            eprintln!(
                "pneumatic-watch: attached to {url}; writing to {} (Ctrl+C to stop)",
                out.display()
            );
            let wopts = WatchOptions {
                scans: kinds,
                scan_opts,
                quiet,
                out_dir: Some(out.clone()),
                print,
                fail_on,
                url_prefixes: only,
                hold_new_pages: hold,
                ..Default::default()
            };
            let stop = async {
                let _ = tokio::signal::ctrl_c().await;
            };
            let report = watch::watch(&driver, &format!("cdp {url}"), wopts, stop).await?;
            let _ = driver.close().await;
            eprintln!("pneumatic-watch: report in {}", out.display());
            Ok(report)
        }
    }
}
