//! Turn one run's results (`--json`) and memory report (`memory.json`) into a Markdown
//! summary: which flows passed in this browser, how long they took and the memory they saw.
//! The demo-sites workflow writes it into the job summary.
//!
//! cargo run --example memory_table -- --title chrome --results test-results/results.json
//!     --memory test-results/memory.json

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use pneumatic::memprofile::MemoryReport;
use pneumatic::report::{Outcome, TestRun};

fn main() -> Result<()> {
    let mut title = String::from("Run");
    let mut results: Option<PathBuf> = None;
    let mut memory: Option<PathBuf> = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--title" => title = args.next().context("--title needs a value")?,
            "--results" => results = args.next().map(PathBuf::from),
            "--memory" => memory = args.next().map(PathBuf::from),
            other => bail!("unknown argument {other}"),
        }
    }
    let run: Option<TestRun> = match &results {
        Some(p) if p.is_file() => Some(serde_json::from_slice(&std::fs::read(p)?)?),
        _ => None,
    };
    let mem: Option<MemoryReport> = match &memory {
        Some(p) if p.is_file() => Some(serde_json::from_slice(&std::fs::read(p)?)?),
        _ => None,
    };
    print!("{}", render(&title, run.as_ref(), mem.as_ref()));
    Ok(())
}

fn render(title: &str, run: Option<&TestRun>, mem: Option<&MemoryReport>) -> String {
    let mut s = format!("## {title}\n\n");
    match run {
        None => s.push_str("No results: the run did not finish.\n\n"),
        Some(run) => {
            let count = |o: Outcome| run.results.iter().filter(|r| r.outcome == o).count();
            s.push_str(&format!(
                "{} passed, {} failed, {} errors, {} skipped.\n\n",
                count(Outcome::Passed),
                count(Outcome::Failed),
                count(Outcome::Error),
                count(Outcome::Skipped)
            ));
            s.push_str("| Flow | Result | Seconds | Peak MB | Why |\n|---|---|---:|---:|---|\n");
            for r in &run.results {
                let why: String = r
                    .message
                    .lines()
                    .next()
                    .unwrap_or("")
                    .chars()
                    .take(120)
                    .collect();
                s.push_str(&format!(
                    "| {} | {} | {:.1} | {} | {} |\n",
                    r.name.replace('|', "\\|"),
                    r.outcome.label(),
                    r.duration_s,
                    r.usage
                        .as_ref()
                        .map(|u| format!("{:.0}", u.peak_total_mb))
                        .unwrap_or_default(),
                    why.replace('|', "\\|")
                ));
            }
            s.push('\n');
        }
    }
    if let Some(m) = mem {
        // the memory report's own tables, one heading level down
        s.push_str(&m.to_markdown().replacen("# Memory", "### Memory", 1));
    }
    s
}
