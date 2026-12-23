//! Flaky quarantine: a test that keeps passing only on a retry is parked, so its failures are
//! reported but no longer fail the run, until it is fixed or released.
//!
//! The list lives in `.pneumatic/quarantine.json` (`--quarantine-file PATH`), in the repo, so
//! a parked test is a reviewable change like any other. With `--quarantine` the runner:
//!
//! - parks a test that passed only on a retry in this run, or that the history calls flaky
//!   (see [`crate::history`]), with the reason;
//! - still runs every parked test: a failure shows as "quarantined" (JUnit `<skipped>` with
//!   the reason and the failure in `system-out`, a purple row in the HTML report) and does not
//!   count against the exit code or `--max-failures`;
//! - releases a parked test after `--quarantine-release-after` clean first-try passes in a row
//!   (10 by default), and at once when the history says it is broken (it failed the last runs
//!   on every attempt: that is a real failure, not flakiness, and must fail the run again).
//!
//! Nothing is parked silently: every change is printed at the end of the run and kept in the
//! file with its date and reason. `--release-quarantine NAME` (or `all`) and
//! `--quarantine-add NAME` change the list by hand; the MCP tool `test_quarantine` does the
//! same. A test that fails outright, with no retry passing and no flaky history, is never
//! parked.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};

use crate::history::{History, Stability, unix_now};

pub const DEFAULT_FILE: &str = ".pneumatic/quarantine.json";
/// Clean first-try passes in a row that release a parked test.
pub const DEFAULT_RELEASE_AFTER: u32 = 10;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    /// seconds since the epoch
    pub since: u64,
    pub reason: String,
    /// `auto` (the runner parked it) or `manual`
    #[serde(default = "auto")]
    pub added_by: String,
    /// first-try passes in a row since it was parked
    #[serde(default)]
    pub clean_passes: u32,
    /// failures reported as quarantined so far
    #[serde(default)]
    pub parked_failures: u32,
}

fn auto() -> String {
    "auto".into()
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Quarantine {
    #[serde(default = "version")]
    pub version: u32,
    #[serde(default)]
    pub tests: BTreeMap<String, Entry>,
}

fn version() -> u32 {
    1
}

/// One test's outcome in this run, as the quarantine needs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunKind {
    /// passed on the first attempt
    Clean,
    /// passed on a retry
    Flaky,
    Failed,
    Skipped,
}

impl Quarantine {
    /// Read the list; a missing file is an empty list.
    pub fn load(path: &Path) -> Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(s) if s.trim().is_empty() => Ok(Self::default()),
            Ok(s) => {
                serde_json::from_str(&s).with_context(|| format!("reading {}", path.display()))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    /// Write the list (atomically: a temp file renamed over it).
    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(d) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(d)?;
        }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(self)? + "\n")?;
        std::fs::rename(&tmp, path).with_context(|| format!("writing {}", path.display()))
    }

    /// Why `test` is parked, for its result, or `None`.
    pub fn reason(&self, test: &str) -> Option<String> {
        self.tests.get(test).map(|e| {
            format!(
                "known flaky, parked since {} ({}): {}",
                day(e.since),
                e.added_by,
                e.reason
            )
        })
    }

    /// Park `test` by hand. Returns false when it was already parked.
    pub fn add(&mut self, test: &str, reason: &str) -> bool {
        if self.tests.contains_key(test) {
            return false;
        }
        self.tests.insert(
            test.to_string(),
            Entry {
                since: unix_now(),
                reason: if reason.trim().is_empty() {
                    "parked by hand".into()
                } else {
                    reason.trim().to_string()
                },
                added_by: "manual".into(),
                clean_passes: 0,
                parked_failures: 0,
            },
        );
        true
    }

    /// Release tests by name (`all` releases every one). Returns the names released and the
    /// names that were not parked.
    pub fn release(&mut self, names: &[String]) -> (Vec<String>, Vec<String>) {
        let mut done = Vec::new();
        let mut unknown = Vec::new();
        for n in names {
            if n == "all" {
                done.extend(std::mem::take(&mut self.tests).into_keys());
            } else if self.tests.remove(n).is_some() {
                done.push(n.clone());
            } else {
                unknown.push(n.clone());
            }
        }
        (done, unknown)
    }

    /// Update the list after a run: park new flaky tests, count clean passes, release the
    /// fixed and the broken. Returns one line per change, for the console.
    pub fn update(
        &mut self,
        run: &[(String, RunKind, Option<String>)],
        history: Option<&History>,
        release_after: u32,
    ) -> Vec<String> {
        let mut lines = Vec::new();
        let now = unix_now();
        for (name, kind, first_failure) in run {
            let stats = history.and_then(|h| h.stats(name));
            match self.tests.get_mut(name) {
                Some(e) => {
                    match kind {
                        RunKind::Clean => e.clean_passes += 1,
                        RunKind::Flaky => e.clean_passes = 0,
                        RunKind::Failed => {
                            e.clean_passes = 0;
                            e.parked_failures += 1;
                        }
                        RunKind::Skipped => {}
                    }
                    if let Some(s) = &stats
                        && s.stability == Stability::Broken
                    {
                        self.tests.remove(name);
                        lines.push(format!(
                            "released from quarantine: {name}: failed the last {} runs on \
                             every attempt, which is a real failure, not flakiness",
                            s.failing_streak
                        ));
                        continue;
                    }
                    if release_after > 0 && e.clean_passes >= release_after {
                        let n = e.clean_passes;
                        self.tests.remove(name);
                        lines.push(format!(
                            "released from quarantine: {name}: {n} clean passes in a row"
                        ));
                    }
                }
                None => {
                    let reason = match (kind, &stats) {
                        (RunKind::Flaky, _) => Some(match first_failure {
                            Some(f) if !f.is_empty() => {
                                format!("passed only on a retry; first failure: {f}")
                            }
                            _ => "passed only on a retry".to_string(),
                        }),
                        (RunKind::Clean | RunKind::Failed, Some(s))
                            if s.stability == Stability::Flaky =>
                        {
                            Some(format!("history: {}", s.line()))
                        }
                        _ => None,
                    };
                    if let Some(reason) = reason {
                        lines.push(format!("quarantined: {name}: {reason}"));
                        self.tests.insert(
                            name.clone(),
                            Entry {
                                since: now,
                                reason,
                                added_by: "auto".into(),
                                clean_passes: 0,
                                parked_failures: u32::from(*kind == RunKind::Failed),
                            },
                        );
                    }
                }
            }
        }
        lines
    }

    /// The list as Markdown, for reports and the MCP tool.
    pub fn markdown(&self) -> String {
        if self.tests.is_empty() {
            return "No tests are quarantined.\n".into();
        }
        let mut s = String::from(
            "| Test | Since | By | Clean passes | Parked failures | Reason |\n|---|---|---|---|---|---|\n",
        );
        for (n, e) in &self.tests {
            s.push_str(&format!(
                "| {} | {} | {} | {} | {} | {} |\n",
                cell(n),
                day(e.since),
                e.added_by,
                e.clean_passes,
                e.parked_failures,
                cell(&e.reason)
            ));
        }
        s
    }
}

fn cell(s: &str) -> String {
    s.replace('|', "\\|").replace('\n', " ")
}

/// `2026-12-17` from seconds since the epoch (UTC).
pub fn day(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    // civil-from-days (Howard Hinnant)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    format!("{:04}-{m:02}-{d:02}", if m <= 2 { y + 1 } else { y })
}

/// The default file, or the one given.
pub fn path(given: Option<&PathBuf>) -> PathBuf {
    given
        .cloned()
        .unwrap_or_else(|| PathBuf::from(DEFAULT_FILE))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::{RunOutcome, RunRecord};

    fn rec(o: RunOutcome, at: u64) -> RunRecord {
        RunRecord {
            at,
            outcome: o,
            attempts: 1,
            duration_s: 1.0,
            cause: None,
            commit: None,
            browser: None,
        }
    }

    #[test]
    fn day_formats() {
        assert_eq!(day(0), "1970-01-01");
        assert_eq!(day(1_797_465_600), "2026-12-17");
    }

    #[test]
    fn flaky_run_parks_and_clean_passes_release() {
        let mut q = Quarantine::default();
        let lines = q.update(
            &[
                ("a".into(), RunKind::Flaky, Some("timeout on #go".into())),
                ("b".into(), RunKind::Failed, None),
                ("c".into(), RunKind::Clean, None),
            ],
            None,
            3,
        );
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].contains("quarantined: a"));
        assert!(q.reason("a").unwrap().contains("timeout on #go"));
        assert!(
            q.reason("b").is_none(),
            "an outright failure is never parked"
        );
        for _ in 0..2 {
            assert!(
                q.update(&[("a".into(), RunKind::Clean, None)], None, 3)
                    .is_empty()
            );
        }
        let l = q.update(&[("a".into(), RunKind::Clean, None)], None, 3);
        assert!(l[0].contains("3 clean passes"), "{l:?}");
        assert!(q.tests.is_empty());
    }

    #[test]
    fn a_retry_resets_the_streak_and_broken_is_released() {
        let mut q = Quarantine::default();
        q.add("a", "");
        q.update(&[("a".into(), RunKind::Clean, None)], None, 3);
        q.update(&[("a".into(), RunKind::Flaky, None)], None, 3);
        assert_eq!(q.tests["a"].clean_passes, 0);
        q.update(&[("a".into(), RunKind::Failed, None)], None, 3);
        assert_eq!(q.tests["a"].parked_failures, 1);

        let mut h = History::default();
        for i in 0..3 {
            h.record("a", rec(RunOutcome::Failed, 100 + i), 30);
        }
        let l = q.update(&[("a".into(), RunKind::Failed, None)], Some(&h), 3);
        assert!(l[0].contains("real failure"), "{l:?}");
        assert!(q.reason("a").is_none());
    }

    #[test]
    fn history_flaky_parks_and_manual_release() {
        let mut h = History::default();
        for (i, o) in [
            RunOutcome::Passed,
            RunOutcome::Flaky,
            RunOutcome::Passed,
            RunOutcome::Flaky,
            RunOutcome::Passed,
        ]
        .into_iter()
        .enumerate()
        {
            h.record("t", rec(o, 100 + i as u64), 30);
        }
        let mut q = Quarantine::default();
        let l = q.update(&[("t".into(), RunKind::Clean, None)], Some(&h), 10);
        assert!(l[0].contains("history:"), "{l:?}");
        assert!(q.add("u", "waits on a slow service"));
        assert!(!q.add("u", "again"));
        let (done, unknown) = q.release(&["u".into(), "nope".into()]);
        assert_eq!(
            (done, unknown),
            (vec!["u".to_string()], vec!["nope".to_string()])
        );
        let (done, _) = q.release(&["all".into()]);
        assert_eq!(done, vec!["t".to_string()]);
    }

    #[test]
    fn save_and_load() {
        let d = std::env::temp_dir().join(format!("pnz-quarantine-{}", std::process::id()));
        let p = d.join("q.json");
        assert_eq!(Quarantine::load(&p).unwrap(), Quarantine::default());
        let mut q = Quarantine::default();
        q.add("x", "slow | service");
        q.save(&p).unwrap();
        let back = Quarantine::load(&p).unwrap();
        assert_eq!(back, q);
        assert!(back.markdown().contains("slow \\| service"));
        let _ = std::fs::remove_dir_all(&d);
    }
}
