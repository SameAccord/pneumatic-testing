//! `pneumatic-flake-gate`: read a test history file and fail when any test failed or passed
//! only on a retry in more than the allowed share of its runs. For a nightly job that repeats a
//! suite many times with `--history` (see `.github/workflows/nightly.yml`).
//!
//! ```text
//! pneumatic-flake-gate --history test-results/history.json [--max-rate 0] [--min-runs 1]
//!                      [--summary FILE]
//! ```
//!
//! Exit codes: 0 every test within the limit, 1 some test over it, 2 bad arguments or no
//! history to judge.

use std::path::PathBuf;

use pneumatic_test::history::History;

const USAGE: &str =
    "usage: pneumatic-flake-gate --history FILE [--max-rate R] [--min-runs N] [--summary FILE]
  --history FILE   the history file the runner wrote (--history on the runner)
  --max-rate R     share of runs (0 to 1) that may fail or pass only on retry; default 0
  --min-runs N     leave out tests with fewer runs; default 1
  --summary FILE   append the result as Markdown (e.g. $GITHUB_STEP_SUMMARY)";

fn main() {
    std::process::exit(match run() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("pneumatic-flake-gate: {e:#}\n{USAGE}");
            2
        }
    });
}

fn run() -> anyhow::Result<i32> {
    let mut history: Option<PathBuf> = None;
    let mut max_rate = 0.0f64;
    let mut min_runs = 1usize;
    let mut summary: Option<PathBuf> = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let mut value = || {
            args.next()
                .ok_or_else(|| anyhow::anyhow!("{a} needs a value"))
        };
        match a.as_str() {
            "--history" => history = Some(value()?.into()),
            "--max-rate" => {
                max_rate = value()?.parse()?;
                anyhow::ensure!((0.0..=1.0).contains(&max_rate), "--max-rate is 0 to 1");
            }
            "--min-runs" => min_runs = value()?.parse()?,
            "--summary" => summary = Some(value()?.into()),
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(0);
            }
            other => anyhow::bail!("unknown option {other}"),
        }
    }
    let path = history.ok_or_else(|| anyhow::anyhow!("--history is required"))?;
    let h = History::load(&path)?;
    anyhow::ensure!(
        !h.tests.is_empty(),
        "no test runs in {} (did the suite run with --history?)",
        path.display()
    );
    let md = h.gate_markdown(max_rate, min_runs);
    print!("{md}");
    if let Some(s) = summary {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&s)?;
        writeln!(f, "{md}")?;
    }
    Ok(i32::from(!h.flake_gate(max_rate, min_runs).is_empty()))
}
