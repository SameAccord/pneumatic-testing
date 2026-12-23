//! Flaky test history: every run appends each test's outcome to a small JSON file, and the
//! runner reads it back to say which tests are flaky, which are broken and which got slower.
//!
//! One run can only say "passed on retry". History says "passed on retry 4 times in the last
//! 30 runs, and flipped between pass and fail 6 times": that is what tells a flaky test
//! (fix or quarantine it) from a real regression (fix the app).
//!
//! - File: `--history PATH` (default `.pneumatic_test/history.json`; `--history none` turns it
//!   off). Keep it between CI runs with your CI's cache, or point it at a shared folder. Shards
//!   writing the same file are merged: the file is re-read and written under a lock file.
//! - Each test keeps its last `--history-keep` runs (default 50); stats use the last
//!   `HISTORY_WINDOW` (30).
//! - Stored per run: time, outcome, attempts, duration, the timeout cause if any, the commit
//!   (from `PNEUMATIC_COMMIT`, `GITHUB_SHA`, `BUILD_SOURCEVERSION`, `CI_COMMIT_SHA` or
//!   `GIT_COMMIT`) and the browser. No messages, so no test data ends up in it.
//!
//! Classification (skipped runs are ignored):
//!
//! | Label | Rule |
//! |---|---|
//! | `new` | fewer than 3 runs |
//! | `broken` | the last 3 runs all failed |
//! | `flaky` | passed on retry at least twice, or a flake score of 10 % or more |
//! | `stable` | otherwise |
//!
//! The flake score is (runs that passed only on retry + half the pass/fail flips between
//! consecutive runs) / runs. A fail and a pass on the same commit count as a flip whatever the
//! order, which is the clearest sign of flakiness there is.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// Runs the stats look at.
pub const HISTORY_WINDOW: usize = 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RunOutcome {
    Passed,
    /// passed on a retry
    Flaky,
    Failed,
    Skipped,
}

/// One test, one run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunRecord {
    /// seconds since the epoch
    pub at: u64,
    pub outcome: RunOutcome,
    #[serde(default)]
    pub attempts: u32,
    #[serde(default)]
    pub duration_s: f64,
    /// timeout cause code, when it timed out
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct History {
    #[serde(default = "version")]
    pub version: u32,
    #[serde(default)]
    pub tests: BTreeMap<String, Vec<RunRecord>>,
}

fn version() -> u32 {
    1
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Stability {
    New,
    Stable,
    Flaky,
    Broken,
}

impl Stability {
    pub fn label(self) -> &'static str {
        match self {
            Stability::New => "new",
            Stability::Stable => "stable",
            Stability::Flaky => "flaky",
            Stability::Broken => "broken",
        }
    }
}

/// What the history says about one test.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TestStats {
    pub name: String,
    pub runs: usize,
    pub passed: usize,
    pub flaky: usize,
    pub failed: usize,
    /// pass/fail changes between consecutive runs
    pub flips: usize,
    pub flake_score: f64,
    pub stability: Stability,
    /// failures in a row, counting back from the latest run
    pub failing_streak: usize,
    pub median_duration_s: Option<f64>,
    /// most common timeout cause, with how many times it was seen
    pub top_cause: Option<(String, usize)>,
}

impl TestStats {
    /// `flaky: 4 of the last 30 runs passed only on retry, 6 pass/fail flips (score 23 %)`
    pub fn line(&self) -> String {
        let mut s = format!("{}: ", self.stability.label());
        match self.stability {
            Stability::New => s.push_str(&format!("{} run(s) so far", self.runs)),
            Stability::Broken => s.push_str(&format!(
                "failed the last {} run(s) in a row ({} of {} failed)",
                self.failing_streak, self.failed, self.runs
            )),
            _ => s.push_str(&format!(
                "{} of the last {} run(s) passed only on retry, {} failed, {} pass/fail flip(s) (score {:.0} %)",
                self.flaky,
                self.runs,
                self.failed,
                self.flips,
                self.flake_score * 100.0
            )),
        }
        if let Some((c, n)) = &self.top_cause {
            s.push_str(&format!("; timeouts mostly {c} ({n}x)"));
        }
        s
    }
}

impl History {
    /// Load, or an empty history when the file does not exist yet. A file that cannot be read
    /// as history is an error (rather than silently starting over and losing it).
    pub fn load(path: &Path) -> Result<History> {
        match std::fs::read_to_string(path) {
            Ok(s) if s.trim().is_empty() => Ok(History::default()),
            Ok(s) => serde_json::from_str(&s)
                .with_context(|| format!("reading test history {}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(History::default()),
            Err(e) => Err(e).with_context(|| format!("reading test history {}", path.display())),
        }
    }

    pub fn record(&mut self, name: &str, r: RunRecord, keep: usize) {
        let v = self.tests.entry(name.to_string()).or_default();
        v.push(r);
        if v.len() > keep.max(1) {
            let drop = v.len() - keep.max(1);
            v.drain(..drop);
        }
    }

    pub fn stats(&self, name: &str) -> Option<TestStats> {
        self.tests.get(name).map(|runs| stats(name, runs))
    }

    /// Tests that are flaky or broken, worst first.
    pub fn unstable(&self) -> Vec<TestStats> {
        let mut v: Vec<TestStats> = self
            .tests
            .iter()
            .map(|(n, r)| stats(n, r))
            .filter(|s| matches!(s.stability, Stability::Flaky | Stability::Broken))
            .collect();
        v.sort_by(|a, b| {
            (b.stability == Stability::Broken)
                .cmp(&(a.stability == Stability::Broken))
                .then(b.flake_score.total_cmp(&a.flake_score))
                .then(a.name.cmp(&b.name))
        });
        v
    }

    /// Re-read the file, add this run's records, and write it back atomically under a lock
    /// file, so shards and parallel jobs on the same file do not lose each other's runs.
    pub fn append_and_save(
        path: &Path,
        new: &[(String, RunRecord)],
        keep: usize,
    ) -> Result<History> {
        if let Some(d) = path.parent()
            && !d.as_os_str().is_empty()
        {
            std::fs::create_dir_all(d)?;
        }
        let _lock = FileLock::acquire(&path.with_extension("lock"), Duration::from_secs(10))?;
        let mut h = History::load(path)?;
        h.version = version();
        for (name, r) in new {
            h.record(name, r.clone(), keep);
        }
        let tmp = path.with_extension(format!("tmp{}", std::process::id()));
        std::fs::write(&tmp, serde_json::to_string_pretty(&h)?)?;
        std::fs::rename(&tmp, path)
            .with_context(|| format!("writing test history {}", path.display()))?;
        Ok(h)
    }

    /// Markdown table of the unstable tests, for CI summaries.
    pub fn markdown(&self) -> String {
        let bad = self.unstable();
        let mut s = String::from("# Flaky and broken tests\n\n");
        if bad.is_empty() {
            s.push_str("None: every test with history is stable.\n");
            return s;
        }
        s.push_str("| Test | Status | Runs | Passed on retry | Failed | Flips | Score | Timeouts mostly |\n");
        s.push_str("|---|---|---|---|---|---|---|---|\n");
        for t in bad {
            s.push_str(&format!(
                "| `{}` | {} | {} | {} | {} | {} | {:.0} % | {} |\n",
                t.name,
                t.stability.label(),
                t.runs,
                t.flaky,
                t.failed,
                t.flips,
                t.flake_score * 100.0,
                t.top_cause
                    .as_ref()
                    .map(|(c, n)| format!("{c} ({n}x)"))
                    .unwrap_or_default()
            ));
        }
        s
    }
}

/// A test the flake gate stopped: too many of its runs failed or passed only on a retry.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GateMiss {
    pub name: String,
    /// runs looked at (skipped ones left out)
    pub runs: usize,
    /// runs that passed only on a retry
    pub flaky: usize,
    pub failed: usize,
    /// (flaky + failed) / runs
    pub rate: f64,
}

impl History {
    /// The tests whose share of runs that failed or passed only on a retry is above
    /// `max_rate` (0.0: any such run), worst first. Every stored run counts, not only the
    /// last [`HISTORY_WINDOW`], so a nightly job can repeat a suite many times and gate on the
    /// whole lot. Tests with fewer than `min_runs` runs are left out.
    pub fn flake_gate(&self, max_rate: f64, min_runs: usize) -> Vec<GateMiss> {
        let mut v: Vec<GateMiss> = self
            .tests
            .iter()
            .filter_map(|(name, all)| {
                let runs: Vec<&RunRecord> = all
                    .iter()
                    .filter(|r| r.outcome != RunOutcome::Skipped)
                    .collect();
                if runs.is_empty() || runs.len() < min_runs {
                    return None;
                }
                let flaky = runs
                    .iter()
                    .filter(|r| r.outcome == RunOutcome::Flaky)
                    .count();
                let failed = runs
                    .iter()
                    .filter(|r| r.outcome == RunOutcome::Failed)
                    .count();
                let rate = (flaky + failed) as f64 / runs.len() as f64;
                (rate > max_rate).then(|| GateMiss {
                    name: name.clone(),
                    runs: runs.len(),
                    flaky,
                    failed,
                    rate,
                })
            })
            .collect();
        v.sort_by(|a, b| b.rate.total_cmp(&a.rate).then(a.name.cmp(&b.name)));
        v
    }

    /// Markdown for [`History::flake_gate`]: every test with its runs, and the ones over the
    /// limit marked.
    pub fn gate_markdown(&self, max_rate: f64, min_runs: usize) -> String {
        let misses = self.flake_gate(max_rate, min_runs);
        let runs: usize = self.tests.values().map(Vec::len).max().unwrap_or(0);
        let mut s = format!(
            "# Flake gate\n\n{} test(s), up to {runs} run(s) each, limit {:.1} % of runs failed or \
             passed only on retry.\n\n",
            self.tests.len(),
            max_rate * 100.0
        );
        if misses.is_empty() {
            s.push_str("Every test is within the limit.\n");
            return s;
        }
        s.push_str("| Test | Runs | Passed on retry | Failed | Rate |\n|---|---|---|---|---|\n");
        for m in &misses {
            s.push_str(&format!(
                "| `{}` | {} | {} | {} | {:.1} % |\n",
                m.name,
                m.runs,
                m.flaky,
                m.failed,
                m.rate * 100.0
            ));
        }
        s
    }
}

fn stats(name: &str, all: &[RunRecord]) -> TestStats {
    let runs: Vec<&RunRecord> = all
        .iter()
        .filter(|r| r.outcome != RunOutcome::Skipped)
        .collect();
    let runs = &runs[runs.len().saturating_sub(HISTORY_WINDOW)..];
    let count = |o: RunOutcome| runs.iter().filter(|r| r.outcome == o).count();
    let (passed, flaky, failed) = (
        count(RunOutcome::Passed),
        count(RunOutcome::Flaky),
        count(RunOutcome::Failed),
    );
    let ok = |r: &RunRecord| r.outcome != RunOutcome::Failed;
    let mut flips = runs.windows(2).filter(|w| ok(w[0]) != ok(w[1])).count();
    // the same commit both passing and failing: flaky whatever the order
    let mut by_commit: BTreeMap<&str, (bool, bool)> = BTreeMap::new();
    for r in runs {
        if let Some(c) = r.commit.as_deref() {
            let e = by_commit.entry(c).or_default();
            if ok(r) {
                e.0 = true;
            } else {
                e.1 = true;
            }
        }
    }
    let same_commit = by_commit.values().filter(|(p, f)| *p && *f).count();
    flips = flips.max(same_commit);
    let n = runs.len();
    let failing_streak = runs.iter().rev().take_while(|r| !ok(r)).count();
    let flake_score = if n == 0 {
        0.0
    } else {
        (flaky as f64 + flips as f64 / 2.0) / n as f64
    };
    let stability = if failing_streak >= 3 {
        Stability::Broken
    } else if n < 3 {
        Stability::New
    } else if flaky >= 2 || flake_score >= 0.10 {
        Stability::Flaky
    } else {
        Stability::Stable
    };
    let mut d: Vec<f64> = runs
        .iter()
        .filter(|r| ok(r) && r.duration_s > 0.0)
        .map(|r| r.duration_s)
        .collect();
    d.sort_by(f64::total_cmp);
    let median_duration_s = (!d.is_empty()).then(|| d[d.len() / 2]);
    let mut causes: BTreeMap<&str, usize> = BTreeMap::new();
    for r in runs {
        if let Some(c) = r.cause.as_deref() {
            *causes.entry(c).or_default() += 1;
        }
    }
    let top_cause = causes
        .into_iter()
        .max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(a.0)))
        .map(|(c, n)| (c.to_string(), n));
    TestStats {
        name: name.to_string(),
        runs: n,
        passed,
        flaky,
        failed,
        flips,
        flake_score,
        stability,
        failing_streak,
        median_duration_s,
        top_cause,
    }
}

/// "took 12.3 s, usually 3.1 s" when a passing test is more than twice its usual time (and
/// at least 2 s slower), from the history before this run.
pub fn slowdown(before: Option<&TestStats>, duration_s: f64) -> Option<String> {
    let usual = before?.median_duration_s?;
    (before?.runs >= 3 && duration_s > usual * 2.0 && duration_s - usual >= 2.0)
        .then(|| format!("slower than usual: took {duration_s:.1} s, usually {usual:.1} s"))
}

/// The commit under test, from the usual CI variables.
pub fn commit_from_env() -> Option<String> {
    [
        "PNEUMATIC_COMMIT",
        "GITHUB_SHA",
        "BUILD_SOURCEVERSION",
        "CI_COMMIT_SHA",
        "GIT_COMMIT",
    ]
    .iter()
    .find_map(|k| std::env::var(k).ok().filter(|v| !v.trim().is_empty()))
    .map(|v| v.trim().chars().take(40).collect())
}

pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// A lock file held while the history is rewritten. A lock older than a minute is from a
/// run that died and is taken over.
struct FileLock(PathBuf);

impl FileLock {
    fn acquire(path: &Path, wait: Duration) -> Result<FileLock> {
        let start = Instant::now();
        loop {
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(path)
            {
                Ok(_) => return Ok(FileLock(path.to_path_buf())),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    let stale = std::fs::metadata(path)
                        .and_then(|m| m.modified())
                        .ok()
                        .and_then(|t| t.elapsed().ok())
                        .is_some_and(|age| age > Duration::from_secs(60));
                    if stale {
                        let _ = std::fs::remove_file(path);
                        continue;
                    }
                    if start.elapsed() > wait {
                        anyhow::bail!(
                            "test history is locked by another run ({}); delete it if no run is writing",
                            path.display()
                        );
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(e) => {
                    return Err(e).with_context(|| format!("locking {}", path.display()));
                }
            }
        }
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flake_gate_counts_every_run() {
        use RunOutcome::*;
        let mut h = History::default();
        let rec = |o| RunRecord {
            at: 0,
            outcome: o,
            attempts: 1,
            duration_s: 1.0,
            cause: None,
            commit: None,
            browser: None,
        };
        // 40 runs: one pass on retry, far back beyond the stats window
        h.record("one_retry", rec(Flaky), 100);
        for _ in 0..39 {
            h.record("one_retry", rec(Passed), 100);
        }
        for o in [Passed, Failed, Passed, Skipped] {
            h.record("one_fail", rec(o), 100);
        }
        for _ in 0..5 {
            h.record("steady", rec(Passed), 100);
        }
        h.record("too_new", rec(Failed), 100);

        let strict = h.flake_gate(0.0, 2);
        let names: Vec<&str> = strict.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["one_fail", "one_retry"]);
        assert_eq!((strict[0].runs, strict[0].failed), (3, 1));
        assert!((strict[1].rate - 1.0 / 40.0).abs() < 1e-9);
        // a 5 % limit lets the one retry in 40 through
        let loose = h.flake_gate(0.05, 2);
        assert_eq!(loose.len(), 1);
        assert!(h.gate_markdown(0.05, 2).contains("`one_fail`"));
        assert!(h.flake_gate(0.0, 1).iter().any(|m| m.name == "too_new"));
        assert!(
            History::default()
                .gate_markdown(0.0, 1)
                .contains("within the limit")
        );
    }

    fn rec(o: RunOutcome) -> RunRecord {
        RunRecord {
            at: 1,
            outcome: o,
            attempts: 1,
            duration_s: 1.0,
            cause: None,
            commit: None,
            browser: None,
        }
    }
    fn hist(name: &str, outcomes: &[RunOutcome]) -> History {
        let mut h = History::default();
        for o in outcomes {
            h.record(name, rec(*o), 50);
        }
        h
    }
    use RunOutcome::*;

    #[test]
    fn classifies() {
        let s = |o: &[RunOutcome]| hist("t", o).stats("t").unwrap();
        assert_eq!(s(&[Passed, Passed]).stability, Stability::New);
        assert_eq!(s(&[Passed; 10]).stability, Stability::Stable);
        assert_eq!(
            s(&[Passed, Flaky, Passed, Passed, Flaky, Passed]).stability,
            Stability::Flaky
        );
        let f = s(&[
            Passed, Failed, Passed, Failed, Passed, Passed, Passed, Passed,
        ]);
        assert_eq!(f.flips, 4);
        assert_eq!(f.stability, Stability::Flaky);
        let b = s(&[Passed, Passed, Failed, Failed, Failed]);
        assert_eq!(b.stability, Stability::Broken);
        assert_eq!(b.failing_streak, 3);
        assert!(b.line().contains("failed the last 3 run(s)"));
        // one old failure in 20 runs is not flaky
        let mut o = vec![Passed; 20];
        o[3] = Failed;
        assert_eq!(s(&o).stability, Stability::Stable);
        // skips are ignored
        assert_eq!(s(&[Skipped; 5]).runs, 0);
    }

    #[test]
    fn same_commit_pass_and_fail_is_a_flip() {
        let mut h = History::default();
        for (o, c) in [
            (Failed, "abc"),
            (Passed, "abc"),
            (Passed, "def"),
            (Passed, "def"),
        ] {
            h.record(
                "t",
                RunRecord {
                    commit: Some(c.into()),
                    ..rec(o)
                },
                50,
            );
        }
        let st = h.stats("t").unwrap();
        assert_eq!(st.flips, 1);
        assert_eq!(st.stability, Stability::Flaky);
    }

    #[test]
    fn keeps_a_bounded_window_and_top_cause() {
        let mut h = History::default();
        for i in 0..80 {
            h.record(
                "t",
                RunRecord {
                    cause: (i % 2 == 0).then(|| "slow-request".to_string()),
                    ..rec(Passed)
                },
                50,
            );
        }
        assert_eq!(h.tests["t"].len(), 50);
        let st = h.stats("t").unwrap();
        assert_eq!(st.runs, HISTORY_WINDOW);
        assert_eq!(st.top_cause, Some(("slow-request".into(), 15)));
    }

    #[test]
    fn slowdowns() {
        let st = hist("t", &[Passed; 5]).stats("t").unwrap();
        assert!(slowdown(Some(&st), 1.5).is_none());
        assert!(slowdown(Some(&st), 2.5).is_none(), "under 2 s slower");
        assert!(slowdown(Some(&st), 4.0).unwrap().contains("usually 1.0 s"));
        assert!(slowdown(None, 40.0).is_none());
    }

    #[test]
    fn saves_merges_and_locks() {
        let dir = std::env::temp_dir().join(format!("pneumatic_hist_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let p = dir.join("history.json");
        History::append_and_save(&p, &[("a".into(), rec(Passed))], 50).unwrap();
        // a second job writes its own run: both are kept
        let h = History::append_and_save(
            &p,
            &[("a".into(), rec(Failed)), ("b".into(), rec(Passed))],
            50,
        )
        .unwrap();
        assert_eq!(h.tests["a"].len(), 2);
        assert_eq!(History::load(&p).unwrap().tests.len(), 2);
        assert!(!p.with_extension("lock").exists(), "lock released");
        // a stale lock from a dead run is taken over
        std::fs::write(p.with_extension("lock"), "").unwrap();
        let old = SystemTime::now() - Duration::from_secs(120);
        let f = std::fs::File::options()
            .write(true)
            .open(p.with_extension("lock"))
            .unwrap();
        f.set_modified(old).unwrap();
        drop(f);
        History::append_and_save(&p, &[("a".into(), rec(Passed))], 50).unwrap();
        // a broken file is an error, not a silent reset
        std::fs::write(&p, "{not json").unwrap();
        assert!(History::load(&p).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn markdown_lists_unstable_tests() {
        let mut h = hist("flaky_one", &[Passed, Flaky, Flaky, Passed]);
        for o in [Failed, Failed, Failed] {
            h.record("broken_one", rec(o), 50);
        }
        h.record("fine", rec(Passed), 50);
        let md = h.markdown();
        let broken_at = md.find("broken_one").unwrap();
        let flaky_at = md.find("flaky_one").unwrap();
        assert!(broken_at < flaky_at, "broken first");
        assert!(!md.contains("`fine`"));
    }
}
