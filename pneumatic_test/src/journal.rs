//! Result journal: every finished test is written to `<output>/journal.jsonl` the moment it
//! finishes, so a run that dies (a reboot for Windows updates, the runner killed for memory, a
//! power cut) loses nothing it already ran. `--resume` reads the journal, keeps those results
//! and runs only the tests that had not finished; the reports at the end cover the whole run.
//!
//! One JSON object per line:
//!
//! - `{"type":"start", "run":..., "started_at":..., "pid":..., "tests":N}`: a run (or a
//!   resumed run) began;
//! - `{"type":"result", "result":{...TestResult...}, "cause":..., "findings":[...]}`: a test
//!   finished, after its retries.
//!
//! Each line is flushed to disk before the next test's result is counted. A line cut short
//! by a crash is ignored when the journal is read, and dropped when a resumed run rewrites
//! it. A run without `--resume` starts a new journal.

use std::collections::HashMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context as _, Result};
use pneumatic::report::TestResult;
use pneumatic::security::Finding;
use serde::{Deserialize, Serialize};

pub const FILE: &str = "journal.jsonl";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
// one entry per finished test, written at once: the size of a result does not matter here
#[allow(clippy::large_enum_variant)]
pub enum Entry {
    Start {
        run: String,
        started_at: String,
        pid: u32,
        /// tests this run (or resumed run) set out to run
        tests: usize,
        /// results kept from the interrupted run
        #[serde(default, skip_serializing_if = "is_zero")]
        resumed: usize,
    },
    Result {
        result: TestResult,
        /// timeout cause code, for the history
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cause: Option<String>,
        /// the last attempt's findings, for --sarif
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        findings: Vec<(String, Finding)>,
    },
    /// The run ended normally (every test ran, or the breaker or --max-failures stopped it)
    /// and counted these tests in the history and quarantine. A later --resume does not count
    /// them again; a run that crashed has no such line, so its resume counts its results.
    End { recorded: Vec<String> },
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// A finished test read back from a journal.
#[derive(Debug, Clone)]
pub struct Kept {
    pub result: TestResult,
    pub cause: Option<String>,
    pub findings: Vec<(String, Finding)>,
}

/// What an earlier run's journal holds.
#[derive(Debug, Default)]
pub struct Previous {
    /// every intact line, in order (rewritten into the resumed journal)
    pub entries: Vec<Entry>,
    /// finished tests by name (the last result of a name wins)
    pub results: HashMap<String, Kept>,
    /// lines that could not be read (the last one, cut short by a crash, usually)
    pub torn: usize,
    /// tests already counted in the history and quarantine (see [`Entry::End`])
    pub recorded: std::collections::HashSet<String>,
}

pub fn path(dir: &Path) -> PathBuf {
    dir.join(FILE)
}

/// Read the journal in `dir`; `None` when there is none.
pub fn read(dir: &Path) -> Result<Option<Previous>> {
    let p = path(dir);
    let text = match std::fs::read_to_string(&p) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("reading {}", p.display())),
    };
    Ok(Some(parse(&text)))
}

fn parse(text: &str) -> Previous {
    let mut prev = Previous::default();
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        match serde_json::from_str::<Entry>(line) {
            Ok(e) => {
                if let Entry::End { recorded } = &e {
                    prev.recorded.extend(recorded.iter().cloned());
                }
                if let Entry::Result {
                    result,
                    cause,
                    findings,
                } = &e
                {
                    prev.results.insert(
                        result.name.clone(),
                        Kept {
                            result: result.clone(),
                            cause: cause.clone(),
                            findings: findings.clone(),
                        },
                    );
                }
                prev.entries.push(e);
            }
            Err(_) => prev.torn += 1,
        }
    }
    prev
}

/// The journal of the run in progress.
pub struct Journal {
    path: PathBuf,
    file: Mutex<std::fs::File>,
    warned: AtomicBool,
}

impl Journal {
    /// Start the journal in `dir`: `keep` (an interrupted run's intact lines, or nothing for
    /// a new run) then `start`, written to a temporary file and moved into place, so a torn
    /// line of the old journal never sits before new ones.
    pub fn start(dir: &Path, keep: &[Entry], start: &Entry) -> Result<Journal> {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        let p = path(dir);
        let tmp = dir.join(format!("{FILE}.tmp"));
        {
            let mut f = std::fs::File::create(&tmp)
                .with_context(|| format!("creating {}", tmp.display()))?;
            for e in keep.iter().chain(std::iter::once(start)) {
                writeln!(f, "{}", serde_json::to_string(e)?)?;
            }
            f.sync_all()?;
        }
        std::fs::rename(&tmp, &p).with_context(|| format!("writing {}", p.display()))?;
        let file = std::fs::OpenOptions::new()
            .append(true)
            .open(&p)
            .with_context(|| format!("opening {}", p.display()))?;
        Ok(Journal {
            path: p,
            file: Mutex::new(file),
            warned: AtomicBool::new(false),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Append one entry and flush it to disk. A write that fails is reported once (the run
    /// goes on; only `--resume` needs the journal).
    pub fn record(&self, e: &Entry) {
        let res = (|| -> Result<()> {
            let line = serde_json::to_string(e)?;
            let mut f = self
                .file
                .lock()
                .map_err(|_| anyhow::anyhow!("journal lock"))?;
            f.write_all(line.as_bytes())?;
            f.write_all(b"\n")?;
            f.flush()?;
            f.sync_data()?;
            Ok(())
        })();
        if let Err(err) = res
            && !self.warned.swap(true, Ordering::SeqCst)
        {
            eprintln!(
                "warning: writing the result journal {}: {err:#}; --resume will rerun the \
                 tests it misses",
                self.path.display()
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(tag: &str) -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("pneumatic-journal-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn start(n: usize) -> Entry {
        Entry::Start {
            run: "suite".into(),
            started_at: "2026-12-18T10:00:00".into(),
            pid: 1,
            tests: n,
            resumed: 0,
        }
    }

    fn result(r: TestResult) -> Entry {
        Entry::Result {
            result: r,
            cause: None,
            findings: Vec::new(),
        }
    }

    #[test]
    fn results_survive_and_a_torn_line_is_dropped_on_resume() {
        let d = dir("torn");
        assert!(read(&d).unwrap().is_none());
        let j = Journal::start(&d, &[], &start(3)).unwrap();
        j.record(&result(TestResult::passed("a", 1.0)));
        j.record(&result(
            TestResult::failed("b", 2.0, "boom\nsecond line").with_note("n"),
        ));
        drop(j);
        // a crash in the middle of the third line
        std::fs::OpenOptions::new()
            .append(true)
            .open(path(&d))
            .unwrap()
            .write_all(br#"{"type":"result","result":{"name":"c""#)
            .unwrap();
        let prev = read(&d).unwrap().unwrap();
        assert_eq!(prev.torn, 1);
        assert_eq!(prev.results.len(), 2);
        assert_eq!(prev.results["b"].result.message, "boom\nsecond line");
        assert_eq!(prev.entries.len(), 3, "start and two results");

        // resuming rewrites the intact lines, then appends
        let j = Journal::start(&d, &prev.entries, &start(1)).unwrap();
        j.record(&result(TestResult::passed("c", 1.0)));
        drop(j);
        let again = read(&d).unwrap().unwrap();
        assert_eq!(again.torn, 0);
        assert_eq!(again.results.len(), 3);
        assert_eq!(again.entries.len(), 5);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_new_run_starts_a_new_journal() {
        let d = dir("new");
        let j = Journal::start(&d, &[], &start(1)).unwrap();
        j.record(&result(TestResult::passed("a", 1.0)));
        drop(j);
        Journal::start(&d, &[], &start(1)).unwrap();
        let prev = read(&d).unwrap().unwrap();
        assert!(prev.results.is_empty());
        assert_eq!(prev.entries.len(), 1);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_last_result_of_a_name_wins() {
        let text = [
            serde_json::to_string(&start(1)).unwrap(),
            serde_json::to_string(&result(TestResult::failed("a", 1.0, "x"))).unwrap(),
            serde_json::to_string(&result(TestResult::passed("a", 1.0))).unwrap(),
        ]
        .join("\n");
        let p = parse(&text);
        assert_eq!(
            p.results["a"].result.outcome,
            pneumatic::report::Outcome::Passed
        );
    }
}
