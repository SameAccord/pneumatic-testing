//! Merge sharded pneumatic_test results into one report.
//!
//! pneumatic-merge-reports INPUT... [--html PATH] [--junit PATH] [--json PATH] [--name NAME] [--copy-assets]
//!
//! INPUT is a results file written with `--json`, or a folder searched for them. Without
//! `--html`, `--junit` or `--json`, writes `merged-report/report.html`. Exits 1 when the merged
//! run has failed tests, so a CI step can gate on it (`--no-fail` to always exit 0).

use std::path::PathBuf;

use anyhow::{Result, bail};
use pneumatic_test::merge::{MergeOptions, collect, merge};

const HELP: &str = "pneumatic-merge-reports INPUT... [--html PATH] [--junit PATH] [--json PATH] [--name NAME] [--copy-assets] [--no-fail]";

fn main() {
    match run() {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            eprintln!("{e:#}");
            std::process::exit(2);
        }
    }
}

fn run() -> Result<i32> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (mut html, mut junit, mut json, mut name) = (None, None, None, None);
    let (mut copy, mut no_fail) = (false, false);
    let mut inputs = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        let mut val = || -> Result<String> {
            i += 1;
            args.get(i)
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("{a} needs a value"))
        };
        match a {
            "-h" | "--help" => {
                println!("{HELP}");
                return Ok(0);
            }
            "--html" => html = Some(PathBuf::from(val()?)),
            "--junit" => junit = Some(PathBuf::from(val()?)),
            "--json" => json = Some(PathBuf::from(val()?)),
            "--name" => name = Some(val()?),
            "--copy-assets" => copy = true,
            "--no-fail" => no_fail = true,
            f if f.starts_with('-') => bail!("unknown option {f}\n{HELP}"),
            f => inputs.push(PathBuf::from(f)),
        }
        i += 1;
    }
    if inputs.is_empty() {
        bail!("no inputs\n{HELP}");
    }
    if html.is_none() && junit.is_none() && json.is_none() {
        html = Some(PathBuf::from("merged-report/report.html"));
    }
    let report_dir = html
        .as_ref()
        .or(json.as_ref())
        .or(junit.as_ref())
        .and_then(|p| p.parent().map(PathBuf::from))
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| PathBuf::from("."));
    let loaded = collect(&inputs)?;
    let files = loaded.len();
    let run = merge(
        loaded,
        &MergeOptions {
            name,
            report_dir,
            copy_assets: copy,
        },
    )?;
    if let Some(p) = &html {
        run.write_html(p)?;
    }
    if let Some(p) = &junit {
        run.write_junit(p)?;
    }
    if let Some(p) = &json {
        if let Some(d) = p.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(d)?;
        }
        std::fs::write(p, serde_json::to_string_pretty(&run)?)?;
    }
    let c = run.counts();
    println!(
        "merged {files} file(s): {} tests, {} passed, {} failed, {} skipped",
        c.tests,
        c.passed,
        c.failed + c.errors,
        c.skipped
    );
    if let Some(p) = &html {
        println!("report: {}", p.display());
    }
    // known issues and quarantined failures are reported but do not fail the run
    let failed = run.results.iter().any(|r| r.fails_run());
    Ok(if failed && !no_fail { 1 } else { 0 })
}
