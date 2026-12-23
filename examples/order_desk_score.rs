//! Score a baseline drill: read what the run on the new version left behind and say, for each
//! change in the written list, how it was caught or that it was missed (see
//! [`pneumatic::changecheck`]).
//!
//! ```text
//! cargo run --example order_desk_score -- demo-sites/baseline/changes.json OUTPUT_DIR \
//!     [--results results.json] [--grid-dir DIR] [--report drill-report.md]
//! ```
//!
//! Prints a Markdown table and writes it (default `OUTPUT_DIR/drill-report.md`, with
//! `drill-report.json` beside it). Exits 1 when a change was missed.

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use pneumatic::changecheck::{ChangeList, Inputs, score, to_markdown};

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut pos = Vec::new();
    let (mut results, mut grid_dir, mut report) = (None, None, None);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = || -> Result<PathBuf> {
            it.next()
                .map(PathBuf::from)
                .with_context(|| format!("{a} needs a value"))
        };
        match a.as_str() {
            "--results" => results = Some(val()?),
            "--grid-dir" => grid_dir = Some(val()?),
            "--report" => report = Some(val()?),
            "-h" | "--help" => {
                println!(
                    "order_desk_score CHANGES.json OUTPUT_DIR [--results FILE] [--grid-dir DIR] [--report FILE]"
                );
                return Ok(());
            }
            a if a.starts_with("--") => bail!("unknown option {a}"),
            a => pos.push(PathBuf::from(a)),
        }
    }
    let [changes, output] = pos.as_slice() else {
        bail!("give the change list and the run's output folder (--help)");
    };
    let list = ChangeList::load(changes)?;
    let inputs = Inputs::load(output, results.as_deref(), grid_dir.as_deref())?;
    let scores = score(&list, &inputs);
    let md = to_markdown(&list, &scores, &inputs);
    let report = report.unwrap_or_else(|| output.join("drill-report.md"));
    std::fs::write(&report, &md).with_context(|| format!("writing {}", report.display()))?;
    std::fs::write(
        report.with_extension("json"),
        serde_json::to_string_pretty(&scores)?,
    )?;
    println!("{md}");
    eprintln!("report: {}", report.display());
    if scores.iter().any(|s| s.missed()) {
        std::process::exit(1);
    }
    Ok(())
}
