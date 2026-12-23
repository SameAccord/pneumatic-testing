//! Run a database checks file from the command line (feature `mssql`).
//!
//! ```text
//! cargo run --release --features mssql --example db_checks -- examples/db_checks.json \
//!     [--only REGEX] [--json results/db.json] [--junit results/db-junit.xml] [--html results/db.html]
//! ```
//!
//! Prints a Markdown table and exits 0 when every check passed, 1 when one failed and 2 when
//! one could not run (no connection, an SQL error, a timeout) or the file is invalid.
//! Connection strings come from the environment variables the file names (`PNEUMATIC_MSSQL` by
//! default). See `src/dbcheck.rs` for the file format.

use std::path::PathBuf;

use pneumatic::dbcheck::{self, DbChecks};
use pneumatic::report::TestRun;

#[tokio::main]
async fn main() {
    std::process::exit(match run().await {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e:#}");
            2
        }
    });
}

async fn run() -> anyhow::Result<i32> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("PNEUMATIC_LOG")
                .unwrap_or_else(|_| "warn".into()),
        )
        .with_writer(std::io::stderr)
        .init();

    let mut file = None;
    let (mut only, mut json, mut junit, mut html) = (None, None, None, None);
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let mut val = || {
            args.next()
                .ok_or_else(|| anyhow::anyhow!("{a} needs a value"))
        };
        match a.as_str() {
            "--only" => only = Some(val()?),
            "--json" => json = Some(PathBuf::from(val()?)),
            "--junit" => junit = Some(PathBuf::from(val()?)),
            "--html" => html = Some(PathBuf::from(val()?)),
            "-h" | "--help" => {
                println!(
                    "usage: db_checks FILE [--only REGEX] [--json FILE] [--junit FILE] [--html FILE]"
                );
                return Ok(0);
            }
            _ if file.is_none() && !a.starts_with('-') => file = Some(PathBuf::from(a)),
            _ => anyhow::bail!("unknown argument {a}"),
        }
    }
    let file = file.ok_or_else(|| anyhow::anyhow!("give a checks file (see --help)"))?;
    let mut spec = DbChecks::load(&file)?;
    if let Some(re) = only {
        spec = spec.filtered(&regex::Regex::new(&re)?);
    }

    let report = dbcheck::run(&spec).await;
    println!("{}", report.to_markdown());

    for path in [&json, &junit, &html].into_iter().flatten() {
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)?;
        }
    }
    if let Some(p) = &json {
        std::fs::write(p, report.to_json())?;
    }
    if junit.is_some() || html.is_some() {
        let mut run = TestRun::new("Database checks");
        report.add_to(&mut run, "db_checks");
        if let Some(p) = &junit {
            run.write_junit(p)?;
        }
        if let Some(p) = &html {
            run.write_html(p)?;
        }
    }
    Ok(report.exit_code())
}
