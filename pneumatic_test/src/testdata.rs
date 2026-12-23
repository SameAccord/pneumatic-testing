//! Test data the tests create, and cleaning it up, also after a run that died.
//!
//! A test that creates a record (a patient, an order, a note) says so:
//!
//! ```no_run
//! # use pneumatic_test::TestContext;
//! # async fn create_patient(name: &str) -> anyhow::Result<String> { Ok("123".into()) }
//! async fn admits_a_patient(t: TestContext) -> anyhow::Result<()> {
//!     // `Test Patient r20261218-1652-1a2b-1`: names carry the run, so they are easy to find
//!     let name = t.unique("Test Patient");
//!     let id = create_patient(&name).await?;
//!     t.created("patient", &id);
//!     // ... the test ...
//!     Ok(())
//! }
//! ```
//!
//! and the suite says how to remove each kind, through the API or SQL:
//!
//! ```no_run
//! # use pneumatic_test::{Runner, tests};
//! # async fn admits_a_patient(t: pneumatic_test::TestContext) -> anyhow::Result<()> { Ok(()) }
//! # async fn delete_patient(id: &str) -> anyhow::Result<()> { Ok(()) }
//! Runner::new(tests![admits_a_patient])
//!     .cleanup("patient", |rec| Box::pin(async move { delete_patient(&rec.id).await }))
//!     .exit();
//! ```
//!
//! - Every record is written to a ledger (`.pneumatic_test/test-data.jsonl`, `--test-data
//!   FILE`) the moment the test reports it, with the run ID and the runner's process ID.
//! - After each attempt, the runner removes what that attempt created (newest first) and
//!   writes that down. A cleanup that fails is a note on the result; the record stays in the
//!   ledger.
//! - At the start of every run, the **sweeper** removes what earlier runs left: records whose
//!   runner process is gone (it crashed, was killed, or its cleanup failed). Records of a run
//!   still going on this machine are left alone.
//! - `--keep-data` keeps this run's records (to look at them after a failure); the next run's
//!   sweeper removes them.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};

pub const DEFAULT_LEDGER: &str = ".pneumatic_test/test-data.jsonl";

/// One record a test created.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    /// what it is (`patient`), which picks the cleanup
    pub kind: String,
    /// how the cleanup finds it
    pub id: String,
    pub test: String,
    pub run: String,
    pub pid: u32,
    /// Unix seconds
    pub at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Line {
    Created(Record),
    Removed { kind: String, id: String },
}

/// Removes one record (through the API, SQL...).
pub type CleanupFn =
    Arc<dyn Fn(Record) -> Pin<Box<dyn Future<Output = Result<()>> + Send>> + Send + Sync>;

/// A run ID: `r20261218-165242-1a2b` (UTC time and the process ID).
pub fn new_run_id() -> String {
    let t = pneumatic::report::TestRun::new("").timestamp; // 2026-12-18T16:52:42
    let compact: String = t.chars().filter(|c| c.is_ascii_digit()).collect();
    let (date, time) = compact.split_at(8.min(compact.len()));
    format!("r{date}-{time}-{:x}", std::process::id())
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// The ledger of the run in progress.
pub struct Ledger {
    path: PathBuf,
    run_id: String,
    counter: AtomicU64,
    file: Mutex<Option<std::fs::File>>,
}

impl Ledger {
    pub fn new(path: PathBuf, run_id: String) -> Self {
        Self {
            path,
            run_id,
            counter: AtomicU64::new(0),
            file: Mutex::new(None),
        }
    }

    pub fn run_id(&self) -> &str {
        &self.run_id
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// `prefix r20261218-165242-1a2b-7`: unique in this run, and tells whose record it is.
    pub fn unique(&self, prefix: &str) -> String {
        let n = self.counter.fetch_add(1, Ordering::SeqCst) + 1;
        if prefix.is_empty() {
            format!("{}-{n}", self.run_id)
        } else {
            format!("{prefix} {}-{n}", self.run_id)
        }
    }

    /// Write down a record a test created; returns it.
    pub fn created(&self, test: &str, kind: &str, id: &str) -> Result<Record> {
        let r = Record {
            kind: kind.to_string(),
            id: id.to_string(),
            test: test.to_string(),
            run: self.run_id.clone(),
            pid: std::process::id(),
            at: now(),
        };
        self.append(&Line::Created(r.clone()))?;
        Ok(r)
    }

    /// Write down that a record is gone.
    pub fn removed(&self, r: &Record) -> Result<()> {
        self.append(&Line::Removed {
            kind: r.kind.clone(),
            id: r.id.clone(),
        })
    }

    fn append(&self, line: &Line) -> Result<()> {
        let mut f = self
            .file
            .lock()
            .map_err(|_| anyhow::anyhow!("ledger lock"))?;
        if f.is_none() {
            if let Some(d) = self.path.parent()
                && !d.as_os_str().is_empty()
            {
                std::fs::create_dir_all(d)?;
            }
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .read(true)
                .append(true)
                .open(&self.path)
                .with_context(|| format!("opening {}", self.path.display()))?;
            // a line a crash cut short must not swallow the next one
            if ends_without_newline(&mut file)? {
                file.write_all(b"\n")?;
            }
            *f = Some(file);
        }
        let file = f.as_mut().expect("opened");
        writeln!(file, "{}", serde_json::to_string(line)?)?;
        file.flush()?;
        file.sync_data()?;
        Ok(())
    }
}

fn ends_without_newline(f: &mut std::fs::File) -> std::io::Result<bool> {
    use std::io::{Read as _, Seek as _, SeekFrom};
    let len = f.metadata()?.len();
    if len == 0 {
        return Ok(false);
    }
    f.seek(SeekFrom::End(-1))?;
    let mut last = [0u8; 1];
    f.read_exact(&mut last)?;
    Ok(last[0] != b'\n')
}

/// Records in the ledger at `path` that were created and not removed, oldest first.
pub fn live(path: &Path) -> Result<Vec<Record>> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let mut recs: Vec<Record> = Vec::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        // a line cut short by a crash is skipped
        match serde_json::from_str::<Line>(line) {
            Ok(Line::Created(r)) => recs.push(r),
            Ok(Line::Removed { kind, id }) => {
                if let Some(i) = recs.iter().rposition(|r| r.kind == kind && r.id == id) {
                    recs.remove(i);
                }
            }
            Err(_) => {}
        }
    }
    Ok(recs)
}

/// Remove `recs` (newest first) with the cleanups by kind. Returns a line for each record that
/// could not be removed; records of a kind with no cleanup are left as they are.
pub async fn remove(
    recs: &[Record],
    cleanups: &HashMap<String, CleanupFn>,
    ledger: &Ledger,
) -> Vec<String> {
    let mut problems = Vec::new();
    for r in recs.iter().rev() {
        let Some(f) = cleanups.get(&r.kind) else {
            continue;
        };
        match f(r.clone()).await {
            Ok(()) => {
                if let Err(e) = ledger.removed(r) {
                    problems.push(format!(
                        "test data: {} {} removed, but the ledger could not say so: {e:#}",
                        r.kind, r.id
                    ));
                }
            }
            Err(e) => problems.push(format!(
                "test data: removing {} {} failed: {e:#}; the next run's sweeper tries again",
                r.kind, r.id
            )),
        }
    }
    problems
}

/// What the sweeper did at the start of a run.
#[derive(Debug, Default)]
pub struct Swept {
    pub removed: usize,
    pub failed: Vec<String>,
    /// records of a kind no `Runner::cleanup` removes
    pub no_cleanup: HashSet<String>,
    pub no_cleanup_records: usize,
    /// records of runs still going on this machine
    pub running: usize,
}

impl Swept {
    pub fn lines(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.removed > 0 || !self.failed.is_empty() {
            out.push(format!(
                "test data: removed {} record(s) earlier runs left behind{}",
                self.removed,
                if self.failed.is_empty() {
                    String::new()
                } else {
                    format!(", {} could not be removed", self.failed.len())
                }
            ));
        }
        out.extend(self.failed.iter().cloned());
        if self.no_cleanup_records > 0 {
            let mut kinds: Vec<&String> = self.no_cleanup.iter().collect();
            kinds.sort();
            out.push(format!(
                "test data: {} record(s) of kind {} have no cleanup (Runner::cleanup); they stay",
                self.no_cleanup_records,
                kinds
                    .iter()
                    .map(|k| k.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        out
    }
}

/// Remove what runs that are no longer going left in the ledger. Each removal is written down,
/// so the ledger stays the truth if this run dies too.
pub async fn sweep(ledger: &Ledger, cleanups: &HashMap<String, CleanupFn>) -> Result<Swept> {
    let mut s = Swept::default();
    let me = std::process::id();
    let mut orphans = Vec::new();
    for r in live(ledger.path())? {
        if r.pid == me || pneumatic::watchdog::process_alive(r.pid) {
            s.running += 1;
        } else if cleanups.contains_key(&r.kind) {
            orphans.push(r);
        } else {
            s.no_cleanup_records += 1;
            s.no_cleanup.insert(r.kind.clone());
        }
    }
    let total = orphans.len();
    s.failed = remove(&orphans, cleanups, ledger).await;
    s.removed = total - s.failed.len();
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pneumatic-data-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    /// A cleanup that records what it removed and fails for ids starting with `bad`.
    fn recorder(log: Arc<Mutex<Vec<String>>>) -> CleanupFn {
        Arc::new(move |r: Record| {
            let log = log.clone();
            Box::pin(async move {
                if r.id.starts_with("bad") {
                    anyhow::bail!("HTTP 409 from DELETE /api/patients/{}", r.id);
                }
                log.lock().unwrap().push(format!("{}:{}", r.kind, r.id));
                Ok(())
            })
        })
    }

    #[test]
    fn run_ids_and_unique_names() {
        let id = new_run_id();
        assert!(id.starts_with('r') && id.len() > 16, "{id}");
        let l = Ledger::new(PathBuf::from("unused"), "r1".into());
        assert_eq!(l.unique("Test Patient"), "Test Patient r1-1");
        assert_eq!(l.unique(""), "r1-2");
    }

    #[tokio::test]
    async fn an_attempt_removes_what_it_created_newest_first() {
        let d = dir("attempt");
        let l = Ledger::new(d.join("ledger.jsonl"), "r1".into());
        let log = Arc::new(Mutex::new(Vec::new()));
        let cleanups: HashMap<String, CleanupFn> =
            [("patient".to_string(), recorder(log.clone()))].into();
        let a = l.created("t", "patient", "1").unwrap();
        let b = l.created("t", "patient", "2").unwrap();
        let c = l.created("t", "order", "9").unwrap(); // no cleanup for orders
        let bad = l.created("t", "patient", "bad-3").unwrap();
        let problems = remove(&[a, b, c, bad], &cleanups, &l).await;
        assert_eq!(*log.lock().unwrap(), ["patient:2", "patient:1"]);
        assert_eq!(problems.len(), 1);
        assert!(problems[0].contains("HTTP 409"), "{problems:?}");
        let left: Vec<String> = live(l.path()).unwrap().into_iter().map(|r| r.id).collect();
        assert_eq!(left, ["9", "bad-3"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test]
    async fn the_sweeper_removes_what_dead_runs_left() {
        let d = dir("sweep");
        let path = d.join("ledger.jsonl");
        std::fs::create_dir_all(&d).unwrap();
        // a dead run (no such process), this run, and a torn last line
        let dead = Record {
            kind: "patient".into(),
            id: "41".into(),
            test: "admits".into(),
            run: "r0".into(),
            pid: u32::MAX - 7,
            at: 1,
        };
        let other_kind = Record {
            kind: "order".into(),
            id: "7".into(),
            ..dead.clone()
        };
        let mine = Record {
            id: "42".into(),
            pid: std::process::id(),
            ..dead.clone()
        };
        let text = [
            serde_json::to_string(&Line::Created(dead.clone())).unwrap(),
            serde_json::to_string(&Line::Created(other_kind)).unwrap(),
            serde_json::to_string(&Line::Created(mine)).unwrap(),
            r#"{"op":"created","kind":"pat"#.to_string(),
        ]
        .join("\n");
        // the crash cut the last line short: no newline after it
        std::fs::write(&path, text).unwrap();
        let l = Ledger::new(path.clone(), "r2".into());
        let log = Arc::new(Mutex::new(Vec::new()));
        let cleanups: HashMap<String, CleanupFn> =
            [("patient".to_string(), recorder(log.clone()))].into();
        let s = sweep(&l, &cleanups).await.unwrap();
        assert_eq!(*log.lock().unwrap(), ["patient:41"]);
        assert_eq!((s.removed, s.running, s.no_cleanup_records), (1, 1, 1));
        let lines = s.lines();
        assert!(lines[0].contains("removed 1 record(s)"), "{lines:?}");
        assert!(lines[1].contains("kind order have no cleanup"), "{lines:?}");
        // swept once: the next sweep finds nothing to remove
        let s = sweep(&l, &cleanups).await.unwrap();
        assert_eq!(s.removed, 0);
        let _ = std::fs::remove_dir_all(&d);
    }
}
