//! Run plain-English test scripts (`.pn` files): see `pneumatic_test::script` and
//! `docs/test-scripts.md`.
//!
//! ```text
//! pneumatic-script test-scripts/ward --base-url http://127.0.0.1:8098 --workers 2
//! pneumatic-script test-scripts --check      # read every script, report what is not understood
//! pneumatic-script test-scripts --explain    # what each test will do, line by line
//! ```
//!
//! Script files and folders come first; everything from the first option on is the runner's
//! (`--workers`, `--retries`, `--tag`, `--html`, `--base-url`...; see `--help`).

use std::path::PathBuf;
use std::sync::Arc;

use pneumatic_test::script::{self, Library};
use pneumatic_test::{Config, Runner};

const USAGE: &str = "pneumatic-script SCRIPT_OR_FOLDER... [--check | --explain] [runner options]

  --check     read the scripts and report every line that is not understood (no browser)
  --explain   print what each test will do, line by line, with recipes opened up (no browser)

Runner options (after the scripts): --base-url URL, --workers N, --retries N, --tag NAME,
--html FILE, --headed ... (pneumatic-script --help-runner lists them all).";

fn main() {
    std::process::exit(real_main());
}

fn real_main() -> i32 {
    let mut paths: Vec<PathBuf> = Vec::new();
    let mut check = false;
    let mut explain = false;
    let mut rest: Vec<String> = Vec::new();
    let mut in_rest = false;
    for a in std::env::args().skip(1) {
        match a.as_str() {
            "--check" => check = true,
            "--explain" => explain = true,
            "-h" | "--help" => {
                println!("{USAGE}");
                return 0;
            }
            "--help-runner" => rest.push("--help".into()),
            _ if in_rest || a.starts_with('-') => {
                in_rest = true;
                rest.push(a);
            }
            _ => paths.push(PathBuf::from(a)),
        }
    }
    if paths.is_empty() {
        eprintln!("{USAGE}");
        return 2;
    }
    let lib = match Library::load(&paths) {
        Ok(l) => Arc::new(l),
        Err(problems) => {
            eprintln!(
                "{} problem(s) in the scripts:\n{problems}",
                problems.0.len()
            );
            return 1;
        }
    };
    if check || explain {
        if explain {
            print!("{}", script::explain(&lib));
        }
        println!("OK: {}", script::summary(&lib));
        return 0;
    }
    let config = match Config::parse(&rest) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e:#}");
            return 2;
        }
    };
    let tests = script::tests_from(lib);
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("could not start the async runtime: {e}");
            return 2;
        }
    };
    match rt.block_on(Runner::new(tests).run(config)) {
        Ok(s) => s.exit_code(),
        Err(e) => {
            eprintln!("{e:#}");
            2
        }
    }
}
