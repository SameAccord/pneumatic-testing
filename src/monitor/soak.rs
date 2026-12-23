//! `pneumatic-monitor soak`: run the real pneumatic-monitor on a schedule for days and watch
//! what each run leaves behind on the server.
//!
//! On a hospital server the scheduled task starts a fresh process every few minutes, for
//! months. A slow leak inside one run cannot pile up, but what runs leave behind can: browser
//! processes that outlive their run, throwaway profile folders in the temp folder, disk used,
//! runs that take a little longer each day. A soak run starts `pneumatic-monitor run` the way
//! the task does, again and again, and after each run records:
//!
//! - the run: exit code, status, how long it took, the process's peak memory and handle count,
//!   the browser's peak memory from the report;
//! - what is left: browser processes whose run has ended, orphaned profile folders, the size
//!   of pneumatic's folders in the temp folder;
//! - the machine: free disk space (temp folder's drive) and available memory.
//!
//! Every sample is a line in a CSV file. At the end (or on Ctrl+C) a summary gives a verdict:
//! **FAIL** when a browser process or profile folder outlived its run, **WARN** when a
//! measure grows over time (more than 20% a week by a least-squares fit) or runs ended
//! UNKNOWN, otherwise **PASS**. See docs/monitor.md "Soak test before a site goes live".

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// What a soak run does.
#[derive(Debug, Clone)]
pub struct SoakOptions {
    /// The pneumatic-monitor binary to run (the installed one, ideally).
    pub exe: PathBuf,
    /// The site's checks file.
    pub checks: PathBuf,
    /// Time between the starts of two runs (as the scheduled task's interval).
    pub every: Duration,
    /// Stop after this long...
    pub duration: Option<Duration>,
    /// ...or after this many runs.
    pub iterations: Option<u64>,
    /// The CSV file (one line per run; appended to).
    pub csv: PathBuf,
}

/// One run and what it left behind.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Sample {
    /// Seconds since the Unix epoch, when the run started.
    pub at: u64,
    pub iteration: u64,
    /// The run's exit code (0 OK .. 3 UNKNOWN); -1 when it had to be killed.
    pub exit_code: i32,
    pub status: String,
    pub run_ms: u64,
    pub peak_mb: f64,
    /// Peak open handles of the pneumatic-monitor process (Windows; 0 elsewhere).
    pub peak_handles: u32,
    /// The highest `peak_mb` of the run's browser checks.
    pub browser_peak_mb: f64,
    /// Browser processes still running after their run ended.
    pub leftover_browsers: usize,
    pub leftover_mb: f64,
    /// Profile folders in the temp folder whose run has ended.
    pub orphan_profiles: usize,
    /// Size of pneumatic's folders and files in the temp folder.
    pub temp_mb: f64,
    pub free_disk_mb: f64,
    pub available_memory_mb: f64,
}

const CSV_HEADER: &str = "at,iteration,exit_code,status,run_ms,peak_mb,peak_handles,browser_peak_mb,leftover_browsers,leftover_mb,orphan_profiles,temp_mb,free_disk_mb,available_memory_mb";

impl Sample {
    fn csv(&self) -> String {
        format!(
            "{},{},{},{},{},{:.1},{},{:.1},{},{:.1},{},{:.1},{:.0},{:.0}",
            self.at,
            self.iteration,
            self.exit_code,
            self.status,
            self.run_ms,
            self.peak_mb,
            self.peak_handles,
            self.browser_peak_mb,
            self.leftover_browsers,
            self.leftover_mb,
            self.orphan_profiles,
            self.temp_mb,
            self.free_disk_mb,
            self.available_memory_mb
        )
    }
}

/// The highest browser `peak_mb` in a run's JSON report.
pub fn browser_peak(report: &Value) -> f64 {
    report["checks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c["details"]["peak_mb"].as_f64())
        .fold(0.0, f64::max)
}

const MB: f64 = 1024.0 * 1024.0;

/// Size in bytes of pneumatic's folders and files in the temp folder (profiles, locks,
/// state files).
fn temp_bytes(dir: &Path) -> u64 {
    fn size(p: &Path, depth: u32) -> u64 {
        let Ok(m) = std::fs::symlink_metadata(p) else {
            return 0;
        };
        if m.is_file() {
            return m.len();
        }
        if !m.is_dir() || depth > 12 {
            return 0;
        }
        std::fs::read_dir(p)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| size(&e.path(), depth + 1))
            .sum()
    }
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("pneumatic-"))
        .map(|e| size(&e.path(), 0))
        .sum()
}

/// Open handles of a process (Windows).
#[cfg(windows)]
fn handle_count(pid: u32) -> Option<u32> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        GetProcessHandleCount, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    // SAFETY: plain Win32 calls on a handle we open and close here
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return None;
        }
        let mut n = 0u32;
        let ok = GetProcessHandleCount(h, &mut n);
        CloseHandle(h);
        (ok != 0).then_some(n)
    }
}

#[cfg(not(windows))]
fn handle_count(_pid: u32) -> Option<u32> {
    None
}

fn process_mb(sys: &mut sysinfo::System, pid: u32) -> f64 {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate};
    let p = Pid::from_u32(pid);
    sys.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[p]),
        true,
        ProcessRefreshKind::nothing().with_memory(),
    );
    sys.process(p)
        .map(|x| x.memory() as f64 / MB)
        .unwrap_or(0.0)
}

/// Leftovers that were there before the soak started (an earlier crash, a developer's test
/// run): not counted against it.
#[derive(Debug, Clone, Default)]
pub struct Baseline {
    pids: std::collections::HashSet<u32>,
    profiles: std::collections::HashSet<String>,
}

impl Baseline {
    pub fn now() -> Result<Self> {
        let r = crate::watchdog::cleanup_leftovers(true)?;
        Ok(Self {
            pids: r.processes.iter().map(|p| p.pid).collect(),
            profiles: r.profiles_removed.into_iter().collect(),
        })
    }
    pub fn len(&self) -> (usize, usize) {
        (self.pids.len(), self.profiles.len())
    }
}

/// Run pneumatic-monitor once, the way the scheduled task does, and sample what it left.
pub fn run_once(o: &SoakOptions, iteration: u64, baseline: &Baseline) -> Result<Sample> {
    let at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let t = Instant::now();
    let mut child = Command::new(&o.exe)
        .arg("run")
        .arg(&o.checks)
        .args(["--format", "json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("starting {}", o.exe.display()))?;
    let pid = child.id();
    // read stdout on a thread so a large report cannot block the child
    let mut out = child.stdout.take().expect("piped");
    let (tx, text) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut s = String::new();
        let _ = std::io::Read::read_to_string(&mut out, &mut s);
        let _ = tx.send(s);
    });
    let mut sys = sysinfo::System::new().map_err(|e| anyhow::anyhow!("process info: {e}"))?;
    let mut peak_mb: f64 = 0.0;
    let mut peak_handles: u32 = 0;
    let mut killed = false;
    let exit_code = loop {
        if let Some(st) = child.try_wait()? {
            break st.code().unwrap_or(-1);
        }
        peak_mb = peak_mb.max(process_mb(&mut sys, pid));
        if let Some(h) = handle_count(pid) {
            peak_handles = peak_handles.max(h);
        }
        if t.elapsed() > o.every {
            // a run must never outlast its interval: the task would overlap
            // with its browser: killing only the monitor would leave one running on the server
            crate::driver::kill_tree(pid);
            let _ = child.kill();
            let _ = child.wait();
            killed = true;
            break -1;
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    let run_ms = t.elapsed().as_millis() as u64;
    // A run that crashed leaves its browser holding the other end of stdout, so the read would
    // never end: wait briefly and count it as no report.
    let text = text
        .recv_timeout(Duration::from_secs(5))
        .unwrap_or_default();
    let report: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    let status = report["status_text"]
        .as_str()
        .map(str::to_string)
        .unwrap_or_else(|| {
            if killed {
                "KILLED".into()
            } else {
                "NO_REPORT".into()
            }
        });
    // give a closing browser a moment to finish exiting before counting leftovers
    std::thread::sleep(Duration::from_secs(2));
    let mut left = crate::watchdog::cleanup_leftovers(true)?;
    left.processes.retain(|p| !baseline.pids.contains(&p.pid));
    left.memory_freed_mb = left.processes.iter().map(|p| p.memory_mb).sum();
    left.profiles_removed
        .retain(|p| !baseline.profiles.contains(p));
    let temp = std::env::temp_dir();
    let mut mem = sysinfo::System::new().map_err(|e| anyhow::anyhow!("memory info: {e}"))?;
    mem.refresh_memory();
    Ok(Sample {
        at,
        iteration,
        exit_code,
        status,
        run_ms,
        peak_mb,
        peak_handles,
        browser_peak_mb: browser_peak(&report),
        leftover_browsers: left.processes.len(),
        leftover_mb: left.memory_freed_mb,
        orphan_profiles: left.profiles_removed.len(),
        temp_mb: temp_bytes(&temp) as f64 / MB,
        free_disk_mb: crate::doctor::free_space(&temp).unwrap_or(0) as f64 / MB,
        available_memory_mb: mem.available_memory() as f64 / MB,
    })
}

/// How one measure moved over the soak.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Trend {
    pub measure: String,
    pub first: f64,
    pub last: f64,
    pub median: f64,
    pub max: f64,
    /// Least-squares slope, in the measure's unit per day.
    pub per_day: f64,
    /// `per_day * 7` as a share of the median (0.2 = 20% a week).
    pub weekly_growth: f64,
}

/// The verdict of a soak run.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Summary {
    pub verdict: String,
    pub reasons: Vec<String>,
    pub runs: usize,
    pub hours: f64,
    pub statuses: std::collections::BTreeMap<String, usize>,
    pub max_leftover_browsers: usize,
    pub max_orphan_profiles: usize,
    pub trends: Vec<Trend>,
}

impl Summary {
    /// 0 PASS, 1 WARN, 2 FAIL.
    pub fn exit_code(&self) -> u8 {
        match self.verdict.as_str() {
            "PASS" => 0,
            "WARN" => 1,
            _ => 2,
        }
    }

    pub fn to_text(&self) -> String {
        let mut s = format!(
            "soak {}: {} run(s) over {:.1} h\n",
            self.verdict, self.runs, self.hours
        );
        for r in &self.reasons {
            s.push_str(&format!("  - {r}\n"));
        }
        let st: Vec<String> = self
            .statuses
            .iter()
            .map(|(k, v)| format!("{v} {k}"))
            .collect();
        s.push_str(&format!("  statuses: {}\n", st.join(", ")));
        s.push_str(&format!(
            "  {:<20} {:>10} {:>10} {:>10} {:>10} {:>12}\n",
            "measure", "first", "last", "median", "max", "a week"
        ));
        // a slope over a few minutes, stretched to a week, means nothing
        let judged = self.runs >= MIN_RUNS_FOR_TRENDS && self.hours >= 1.0;
        for t in &self.trends {
            let week = if judged {
                format!("{:+.1}%", t.weekly_growth * 100.0)
            } else {
                "-".into()
            };
            s.push_str(&format!(
                "  {:<20} {:>10.1} {:>10.1} {:>10.1} {:>10.1} {:>12}\n",
                t.measure, t.first, t.last, t.median, t.max, week
            ));
        }
        s
    }
}

fn median(v: &[f64]) -> f64 {
    let mut s: Vec<f64> = v.to_vec();
    s.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    if s.is_empty() {
        0.0
    } else if s.len() % 2 == 1 {
        s[s.len() / 2]
    } else {
        (s[s.len() / 2 - 1] + s[s.len() / 2]) / 2.0
    }
}

/// Least-squares slope of `y` over `x`.
fn slope(x: &[f64], y: &[f64]) -> f64 {
    let n = x.len() as f64;
    if x.len() < 2 {
        return 0.0;
    }
    let mx = x.iter().sum::<f64>() / n;
    let my = y.iter().sum::<f64>() / n;
    let num: f64 = x.iter().zip(y).map(|(a, b)| (a - mx) * (b - my)).sum();
    let den: f64 = x.iter().map(|a| (a - mx).powi(2)).sum();
    if den == 0.0 { 0.0 } else { num / den }
}

/// Weekly growth above which a measure is reported as growing.
const GROWTH_LIMIT: f64 = 0.20;
/// Fewer runs than this, or a shorter soak, cannot show a trend worth reporting.
const MIN_RUNS_FOR_TRENDS: usize = 12;

/// Name, how to read it from a sample, and whether growth is judged.
type Measure = (&'static str, fn(&Sample) -> f64, bool);

/// Judge a soak from its samples.
pub fn summarize(samples: &[Sample]) -> Summary {
    let runs = samples.len();
    let t0 = samples.first().map(|s| s.at).unwrap_or(0);
    let days: Vec<f64> = samples
        .iter()
        .map(|s| s.at.saturating_sub(t0) as f64 / 86_400.0)
        .collect();
    let hours = days.last().copied().unwrap_or(0.0) * 24.0;
    let mut statuses = std::collections::BTreeMap::new();
    for s in samples {
        *statuses.entry(s.status.clone()).or_insert(0) += 1;
    }
    let mut reasons = Vec::new();
    let mut fail = false;
    let mut warn = false;

    let max_leftover_browsers = samples
        .iter()
        .map(|s| s.leftover_browsers)
        .max()
        .unwrap_or(0);
    let max_orphan_profiles = samples.iter().map(|s| s.orphan_profiles).max().unwrap_or(0);
    if max_leftover_browsers > 0 {
        fail = true;
        let n = samples.iter().filter(|s| s.leftover_browsers > 0).count();
        reasons.push(format!(
            "browser processes outlived their run after {n} of {runs} run(s) (up to {max_leftover_browsers} at once)"
        ));
    }
    if max_orphan_profiles > 0 {
        fail = true;
        let n = samples.iter().filter(|s| s.orphan_profiles > 0).count();
        reasons.push(format!(
            "profile folders were left in the temp folder after {n} of {runs} run(s) (up to {max_orphan_profiles})"
        ));
    }
    let killed = samples.iter().filter(|s| s.status == "KILLED").count();
    if killed > 0 {
        fail = true;
        reasons.push(format!(
            "{killed} run(s) outlasted the interval and were killed"
        ));
    }
    let crashed = samples.iter().filter(|s| s.status == "NO_REPORT").count();
    if crashed > 0 {
        fail = true;
        reasons.push(format!(
            "{crashed} run(s) ended without a report (the monitor crashed or could not start)"
        ));
    }
    let unknown = samples
        .iter()
        .filter(|s| s.exit_code == 3 && s.status != "NO_REPORT")
        .count();
    if unknown > 0 {
        warn = true;
        reasons.push(format!(
            "{unknown} run(s) ended UNKNOWN (a check could not run, or the run hit run.timeout)"
        ));
    }

    let measures: [Measure; 6] = [
        ("run_ms", |s| s.run_ms as f64, true),
        ("peak_mb", |s| s.peak_mb, true),
        ("peak_handles", |s| s.peak_handles as f64, true),
        ("browser_peak_mb", |s| s.browser_peak_mb, true),
        ("temp_mb", |s| s.temp_mb, true),
        ("free_disk_mb", |s| s.free_disk_mb, false),
    ];
    let mut trends = Vec::new();
    for (name, f, judged) in measures {
        let y: Vec<f64> = samples.iter().map(f).collect();
        if y.iter().all(|v| *v == 0.0) {
            continue;
        }
        let med = median(&y);
        let per_day = slope(&days, &y);
        let weekly_growth = if med.abs() > f64::EPSILON {
            per_day * 7.0 / med
        } else {
            0.0
        };
        let t = Trend {
            measure: name.into(),
            first: y[0],
            last: *y.last().unwrap_or(&0.0),
            median: med,
            max: y.iter().cloned().fold(f64::MIN, f64::max),
            per_day,
            weekly_growth,
        };
        // trends need enough runs and at least an hour of them to mean anything
        if judged && runs >= MIN_RUNS_FOR_TRENDS && hours >= 1.0 && weekly_growth > GROWTH_LIMIT {
            warn = true;
            reasons.push(format!(
                "{name} grows about {:.0}% a week (median {med:.1}, last {:.1})",
                weekly_growth * 100.0,
                t.last
            ));
        }
        trends.push(t);
    }
    if runs < MIN_RUNS_FOR_TRENDS || hours < 1.0 {
        reasons.push(format!(
            "too short to judge trends ({runs} run(s), {hours:.1} h): soak for days on the real server"
        ));
    }
    let verdict = if fail {
        "FAIL"
    } else if warn {
        "WARN"
    } else {
        "PASS"
    };
    Summary {
        verdict: verdict.into(),
        reasons,
        runs,
        hours,
        statuses,
        max_leftover_browsers,
        max_orphan_profiles,
        trends,
    }
}

/// Run the soak until `duration` or `iterations` is reached, or `stop` turns true; write the
/// CSV as it goes and return the samples.
pub fn run(
    o: &SoakOptions,
    baseline: &Baseline,
    stop: &std::sync::atomic::AtomicBool,
    mut progress: impl FnMut(&Sample),
) -> Result<Vec<Sample>> {
    use std::sync::atomic::Ordering;
    let new_file = !o.csv.exists();
    let mut csv = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&o.csv)
        .with_context(|| format!("opening {}", o.csv.display()))?;
    if new_file {
        writeln!(csv, "{CSV_HEADER}")?;
    }
    let start = Instant::now();
    let mut samples = Vec::new();
    let mut i = 0u64;
    loop {
        if stop.load(Ordering::SeqCst)
            || o.iterations.is_some_and(|n| i >= n)
            || o.duration.is_some_and(|d| start.elapsed() >= d)
        {
            break;
        }
        i += 1;
        let began = Instant::now();
        let s = run_once(o, i, baseline)?;
        writeln!(csv, "{}", s.csv())?;
        csv.flush()?;
        progress(&s);
        samples.push(s);
        // wait for the next start, waking often enough to notice Ctrl+C
        while began.elapsed() < o.every && !stop.load(Ordering::SeqCst) {
            if o.iterations.is_some_and(|n| i >= n)
                || o.duration.is_some_and(|d| start.elapsed() >= d)
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }
    Ok(samples)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(i: u64, minutes: u64) -> Sample {
        Sample {
            at: 1_000_000 + minutes * 60,
            iteration: i,
            exit_code: 0,
            status: "OK".into(),
            run_ms: 4000,
            peak_mb: 30.0,
            peak_handles: 200,
            browser_peak_mb: 120.0,
            temp_mb: 1.0,
            free_disk_mb: 50_000.0,
            available_memory_mb: 8000.0,
            ..Default::default()
        }
    }

    fn day_of_runs() -> Vec<Sample> {
        // a day at one run every 5 minutes
        (0..288).map(|i| sample(i + 1, i * 5)).collect()
    }

    #[test]
    fn a_steady_soak_passes() {
        let s = summarize(&day_of_runs());
        assert_eq!(s.verdict, "PASS", "{}", s.to_text());
        assert_eq!(s.exit_code(), 0);
        assert_eq!(s.statuses["OK"], 288);
        assert!((s.hours - 23.9).abs() < 0.1);
    }

    #[test]
    fn a_leftover_browser_fails() {
        let mut v = day_of_runs();
        v[100].leftover_browsers = 2;
        v[100].leftover_mb = 140.0;
        let s = summarize(&v);
        assert_eq!(s.verdict, "FAIL");
        assert!(
            s.reasons[0].contains("outlived their run after 1 of 288"),
            "{:?}",
            s.reasons
        );
        let mut v = day_of_runs();
        v[5].orphan_profiles = 1;
        assert_eq!(summarize(&v).verdict, "FAIL");
    }

    #[test]
    fn a_crashed_run_is_not_called_slow() {
        let mut v = day_of_runs();
        // Windows exit codes of a crash are negative (0xC00000FD, stack overflow)
        v[7].exit_code = -1_073_741_571;
        v[7].status = "NO_REPORT".into();
        let s = summarize(&v);
        assert_eq!(s.verdict, "FAIL");
        assert_eq!(s.reasons.len(), 1, "{:?}", s.reasons);
        assert!(s.reasons[0].contains("without a report"));
        v[7].status = "KILLED".into();
        assert!(summarize(&v).reasons[0].contains("outlasted the interval"));
    }

    #[test]
    fn a_short_soak_prints_no_weekly_trend() {
        let short: Vec<Sample> = (0..4).map(|i| sample(i + 1, i)).collect();
        assert!(!summarize(&short).to_text().contains('%'));
        assert!(summarize(&day_of_runs()).to_text().contains('%'));
    }

    #[test]
    fn growth_warns() {
        let mut v = day_of_runs();
        // run time creeping up 10% a day
        for (i, s) in v.iter_mut().enumerate() {
            s.run_ms = 4000 + (i as u64 * 400 / 288);
        }
        let s = summarize(&v);
        assert_eq!(s.verdict, "WARN", "{}", s.to_text());
        assert!(s.reasons.iter().any(|r| r.starts_with("run_ms grows")));
        // free disk shrinking is shown but not judged: other software uses the disk too
        let mut v = day_of_runs();
        for (i, s) in v.iter_mut().enumerate() {
            s.free_disk_mb = 50_000.0 - i as f64 * 50.0;
        }
        assert_eq!(summarize(&v).verdict, "PASS");
    }

    #[test]
    fn short_soaks_are_not_judged_on_trends() {
        let mut v: Vec<Sample> = (0..5).map(|i| sample(i + 1, i * 5)).collect();
        for (i, s) in v.iter_mut().enumerate() {
            s.run_ms = 1000 * (i as u64 + 1);
        }
        let s = summarize(&v);
        assert_eq!(s.verdict, "PASS");
        assert!(s.reasons.iter().any(|r| r.contains("too short")));
    }

    #[test]
    fn unknown_and_killed_runs() {
        let mut v = day_of_runs();
        v[3].exit_code = 3;
        v[3].status = "UNKNOWN".into();
        assert_eq!(summarize(&v).verdict, "WARN");
        v[4].exit_code = -1;
        v[4].status = "KILLED".into();
        assert_eq!(summarize(&v).verdict, "FAIL");
    }

    #[test]
    fn reads_the_browser_peak_and_writes_csv() {
        let r = serde_json::json!({"checks": [
            {"details": {"peak_mb": 115.2}},
            {"details": {"status": 200}},
            {"details": {"peak_mb": 201.0}},
        ]});
        assert_eq!(browser_peak(&r), 201.0);
        assert_eq!(browser_peak(&Value::Null), 0.0);
        let line = sample(1, 0).csv();
        assert_eq!(line.split(',').count(), CSV_HEADER.split(',').count());
        assert!(line.starts_with("1000000,1,0,OK,4000,30.0,200,120.0,0,"));
    }

    #[test]
    fn slope_and_median() {
        assert_eq!(slope(&[0.0, 1.0, 2.0], &[1.0, 3.0, 5.0]), 2.0);
        assert_eq!(slope(&[1.0], &[1.0]), 0.0);
        assert_eq!(median(&[3.0, 1.0, 2.0]), 2.0);
        assert_eq!(median(&[4.0, 1.0, 2.0, 3.0]), 2.5);
    }
}
