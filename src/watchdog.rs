//! Resource watchdog: per-test memory and CPU of the driver and its Chromium process tree, and
//! cleanup of Chromium processes that earlier runs left behind.
//!
//! The usual cause of "the test server ran out of memory" alerts in browser suites is not one
//! test but browsers that never exit: a runner killed by a timeout leaves Chromium and its
//! helpers alive, and each one holds 100+ MB. [`cleanup_leftovers`] finds browsers started by
//! pneumatic (their profile folder is named `pneumatic-<owner pid>-<time>`) whose owner
//! process is gone, and kills them. It never touches a Chrome it did not start, or one whose
//! runner is still alive.
//!
//! ```no_run
//! # async fn demo(driver: &pneumatic::Driver) -> anyhow::Result<()> {
//! use pneumatic::watchdog::Watchdog;
//! let wd = Watchdog::start(driver.chrome_pid(), std::time::Duration::from_millis(250))?;
//! wd.begin("login works");
//! // ... run the test ...
//! let usage = wd.end();
//! println!("peak {} MB", usage.peak_total_mb);
//! # Ok(()) }
//! ```
//!
//! Memory is each process's resident set (working set on Windows) summed over the tree.
//! Chromium processes share some pages, so the sum overstates the real total a little; it is
//! the same number Task Manager and most monitoring tools add up.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
use tokio::task::JoinHandle;

const MB: f64 = 1024.0 * 1024.0;

/// One sample of the driver and its browser.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Usage {
    /// Resident memory of this process (the test runner / driver).
    pub driver_mb: f64,
    /// Resident memory summed over the browser and all its descendants.
    pub browser_mb: f64,
    pub total_mb: f64,
    pub browser_processes: usize,
    /// CPU time used so far (user + system), seconds.
    pub driver_cpu_s: f64,
    pub browser_cpu_s: f64,
}

/// What one test used, from [`Watchdog::begin`] to [`Watchdog::end`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TestUsage {
    pub name: String,
    pub duration_s: f64,
    pub peak_driver_mb: f64,
    pub peak_browser_mb: f64,
    pub peak_total_mb: f64,
    pub peak_browser_processes: usize,
    /// CPU seconds used during the test.
    pub driver_cpu_s: f64,
    pub browser_cpu_s: f64,
    /// Memory at the end of the test, to spot growth across a run.
    pub end_total_mb: f64,
    pub samples: u32,
}

impl TestUsage {
    pub fn summary(&self) -> String {
        format!(
            "peak {:.0} MB (driver {:.1} MB, browser {:.0} MB in {} processes), CPU {:.2} s browser + {:.2} s driver, {:.1} s",
            self.peak_total_mb,
            self.peak_driver_mb,
            self.peak_browser_mb,
            self.peak_browser_processes,
            self.browser_cpu_s,
            self.driver_cpu_s,
            self.duration_s
        )
    }
}

struct Sampler {
    sys: System,
    me: Pid,
    browser: Option<Pid>,
}

impl Sampler {
    fn new(browser: Option<u32>) -> Result<Self> {
        let sys = System::new().map_err(|e| anyhow!("process info unavailable: {e}"))?;
        Ok(Self {
            sys,
            me: Pid::from_u32(std::process::id()),
            browser: browser.map(Pid::from_u32),
        })
    }

    fn sample(&mut self) -> Usage {
        self.sys.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing().with_memory().with_cpu(),
        );
        let procs = self.sys.processes();
        let mut u = Usage::default();
        if let Some(p) = procs.get(&self.me) {
            u.driver_mb = p.memory() as f64 / MB;
            u.driver_cpu_s = p.accumulated_cpu_time() as f64 / 1000.0;
        }
        if let Some(root) = self.browser {
            for pid in descendants(procs, root) {
                if let Some(p) = procs.get(&pid) {
                    u.browser_mb += p.memory() as f64 / MB;
                    u.browser_cpu_s += p.accumulated_cpu_time() as f64 / 1000.0;
                    u.browser_processes += 1;
                }
            }
        }
        u.total_mb = u.driver_mb + u.browser_mb;
        u
    }
}

/// `root` and everything below it.
fn descendants(procs: &HashMap<Pid, sysinfo::Process>, root: Pid) -> Vec<Pid> {
    if !procs.contains_key(&root) {
        return Vec::new();
    }
    let mut kids: HashMap<Pid, Vec<Pid>> = HashMap::new();
    for (pid, p) in procs {
        // On Linux sysinfo lists each thread as a "process" too, with its owner as parent and
        // the owner's memory: counting those would add the same memory once per thread.
        if p.thread_kind().is_some() {
            continue;
        }
        if let Some(parent) = p.parent() {
            kids.entry(parent).or_default().push(*pid);
        }
    }
    let mut out = vec![root];
    let mut seen: HashSet<Pid> = HashSet::from([root]);
    let mut i = 0;
    while i < out.len() {
        if let Some(ks) = kids.get(&out[i]) {
            for k in ks {
                if seen.insert(*k) {
                    out.push(*k);
                }
            }
        }
        i += 1;
    }
    out
}

#[derive(Default)]
struct Window {
    name: String,
    start: Option<Instant>,
    first: Option<Usage>,
    last: Usage,
    peak: TestUsage,
}

impl Window {
    fn add(&mut self, u: &Usage) {
        if self.first.is_none() {
            self.first = Some(u.clone());
        }
        let p = &mut self.peak;
        p.peak_driver_mb = p.peak_driver_mb.max(u.driver_mb);
        p.peak_browser_mb = p.peak_browser_mb.max(u.browser_mb);
        p.peak_total_mb = p.peak_total_mb.max(u.total_mb);
        p.peak_browser_processes = p.peak_browser_processes.max(u.browser_processes);
        p.samples += 1;
        self.last = u.clone();
    }
}

struct Shared {
    sampler: Sampler,
    window: Window,
}

/// Samples in the background while tests run. Dropping it stops the sampling.
pub struct Watchdog {
    shared: Arc<Mutex<Shared>>,
    task: JoinHandle<()>,
    interval: Duration,
}

impl Watchdog {
    /// Watch this process and the browser with pid `browser` (from `Driver::chrome_pid`;
    /// `None` watches only this process). `interval` 250 ms is plenty for tests that take
    /// seconds; each sample costs well under a millisecond of CPU on a quiet machine.
    pub fn start(browser: Option<u32>, interval: Duration) -> Result<Self> {
        let sampler = Sampler::new(browser)?;
        let shared = Arc::new(Mutex::new(Shared {
            sampler,
            window: Window::default(),
        }));
        let s = shared.clone();
        let interval = interval.max(Duration::from_millis(20));
        let task = tokio::spawn(async move {
            let mut tick = tokio::time::interval(interval);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                let mut g = s.lock().unwrap();
                let u = g.sampler.sample();
                g.window.add(&u);
            }
        });
        Ok(Self {
            shared,
            task,
            interval,
        })
    }

    pub fn interval(&self) -> Duration {
        self.interval
    }

    /// Start a new test window (ends the previous one without returning it).
    pub fn begin(&self, name: &str) {
        let mut g = self.shared.lock().unwrap();
        let u = g.sampler.sample();
        g.window = Window {
            name: name.to_string(),
            start: Some(Instant::now()),
            ..Default::default()
        };
        g.window.add(&u);
    }

    /// End the current test window and return what it used.
    pub fn end(&self) -> TestUsage {
        let mut g = self.shared.lock().unwrap();
        let u = g.sampler.sample();
        g.window.add(&u);
        let w = std::mem::take(&mut g.window);
        let first = w.first.unwrap_or_default();
        let mut t = w.peak;
        t.name = w.name;
        t.duration_s = w.start.map(|s| s.elapsed().as_secs_f64()).unwrap_or(0.0);
        // A browser restarted mid-test resets its counters; never report negative time.
        t.driver_cpu_s = (w.last.driver_cpu_s - first.driver_cpu_s).max(0.0);
        t.browser_cpu_s = (w.last.browser_cpu_s - first.browser_cpu_s).max(0.0);
        t.end_total_mb = w.last.total_mb;
        t
    }

    /// Sample right now, outside any window.
    pub fn snapshot(&self) -> Usage {
        self.shared.lock().unwrap().sampler.sample()
    }

    /// Point the watchdog at a new browser (after a relaunch).
    pub fn set_browser(&self, browser: Option<u32>) {
        self.shared.lock().unwrap().sampler.browser = browser.map(Pid::from_u32);
    }
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// One sample without a running watchdog.
pub fn usage_now(browser: Option<u32>) -> Result<Usage> {
    Ok(Sampler::new(browser)?.sample())
}

/// Is process `pid` still running? `true` when process information is unavailable (so a
/// caller does not throw away a browser it cannot check).
pub fn process_alive(pid: u32) -> bool {
    let Ok(mut sys) = System::new() else {
        return true;
    };
    let pid = Pid::from_u32(pid);
    sys.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[pid]),
        true,
        ProcessRefreshKind::nothing(),
    );
    sys.process(pid).is_some()
}

/// The process names in `root`'s tree, `root` first, with a count for repeats (for example
/// `["App.exe", "msedgewebview2.exe x6"]`): for messages about an app that did not start what
/// it should have. Empty when process information is unavailable.
/// The command line of each process in `root`'s tree whose name starts with `name_prefix`
/// (case ignored), root first. Empty when process information is unavailable.
pub fn process_tree_cmdlines(root: u32, name_prefix: &str) -> Vec<Vec<String>> {
    let Ok(mut sys) = System::new() else {
        return Vec::new();
    };
    sys.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always),
    );
    let procs = sys.processes();
    let prefix = name_prefix.to_ascii_lowercase();
    descendants(procs, Pid::from_u32(root))
        .into_iter()
        .filter_map(|pid| procs.get(&pid))
        .filter(|p| p.thread_kind().is_none())
        .filter(|p| {
            p.name()
                .to_string_lossy()
                .to_ascii_lowercase()
                .starts_with(&prefix)
        })
        .map(|p| {
            p.cmd()
                .iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect()
        })
        .collect()
}

pub fn process_tree_names(root: u32) -> Vec<String> {
    let Ok(mut sys) = System::new() else {
        return Vec::new();
    };
    sys.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());
    let procs = sys.processes();
    let mut counts: Vec<(String, usize)> = Vec::new();
    for pid in descendants(procs, Pid::from_u32(root)) {
        let Some(p) = procs.get(&pid) else { continue };
        // Linux lists a process's threads as entries of their own
        if p.thread_kind().is_some() {
            continue;
        }
        let name = p.name().to_string_lossy().into_owned();
        match counts.iter_mut().find(|(n, _)| *n == name) {
            Some(c) => c.1 += 1,
            None => counts.push((name, 1)),
        }
    }
    counts
        .into_iter()
        .map(|(n, c)| if c > 1 { format!("{n} x{c}") } else { n })
        .collect()
}

// ---------- leftover cleanup ----------

/// A process or folder [`cleanup_leftovers`] found.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Leftover {
    pub pid: u32,
    pub name: String,
    pub memory_mb: f64,
    /// pid of the runner that started it (from the profile folder name)
    pub owner_pid: u32,
    pub profile: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CleanupReport {
    /// Processes killed (or that would be, with `dry_run`).
    pub processes: Vec<Leftover>,
    pub memory_freed_mb: f64,
    /// Orphaned profile folders removed (or that would be).
    pub profiles_removed: Vec<String>,
    pub dry_run: bool,
}

impl CleanupReport {
    pub fn summary(&self) -> String {
        let verb = if self.dry_run { "would kill" } else { "killed" };
        format!(
            "{verb} {} leftover browser process(es) ({:.0} MB), {} {} orphaned profile folder(s)",
            self.processes.len(),
            self.memory_freed_mb,
            if self.dry_run {
                "would remove"
            } else {
                "removed"
            },
            self.profiles_removed.len()
        )
    }
}

/// The owner pid in a pneumatic profile path (`.../pneumatic-<pid>-<time>`).
pub fn profile_owner(path: &str) -> Option<(u32, String)> {
    let i = path.find("pneumatic-")?;
    let rest = &path[i + "pneumatic-".len()..];
    let mut parts = rest.splitn(2, '-');
    let pid = parts.next()?.parse::<u32>().ok()?;
    let tail = parts.next()?;
    let stamp: String = tail.chars().take_while(|c| c.is_ascii_digit()).collect();
    if stamp.is_empty() {
        return None;
    }
    Some((pid, format!("pneumatic-{pid}-{stamp}")))
}

/// Kill Chromium processes left by pneumatic runs that are no longer alive, and remove
/// their profile folders from the temp dir. Browsers of live runners (this one included) are
/// left alone. With `dry_run`, only report.
pub fn cleanup_leftovers(dry_run: bool) -> Result<CleanupReport> {
    let mut sys = System::new().map_err(|e| anyhow!("process info unavailable: {e}"))?;
    sys.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing()
            .with_memory()
            .with_cmd(UpdateKind::Always)
            .with_environ(UpdateKind::Always),
    );
    let procs = sys.processes();
    let alive = |pid: u32| procs.contains_key(&Pid::from_u32(pid));
    let me = std::process::id();
    let mut report = CleanupReport {
        dry_run,
        ..Default::default()
    };
    let mut live_profiles: HashSet<String> = HashSet::new();
    for (pid, p) in procs {
        if pid.as_u32() == me {
            continue;
        }
        // browsers name their profile on the command line; a desktop app started by
        // crate::desktop has it in its environment (WEBVIEW2_USER_DATA_FOLDER)
        let Some(profile) = p
            .cmd()
            .iter()
            .find_map(|a| {
                let a = a.to_string_lossy();
                a.strip_prefix("--user-data-dir=")
                    .map(|v| v.trim_matches('"').to_string())
            })
            .or_else(|| {
                // Firefox (crate::firefox) marks every one of its processes with
                // PNEUMATIC_PROFILE, since it names the profile in two arguments and its
                // child processes not at all
                p.environ().iter().find_map(|e| {
                    let e = e.to_string_lossy();
                    e.strip_prefix("WEBVIEW2_USER_DATA_FOLDER=")
                        .or_else(|| e.strip_prefix("PNEUMATIC_PROFILE="))
                        .map(String::from)
                })
            })
        else {
            continue;
        };
        let Some((owner, folder)) = profile_owner(&profile) else {
            continue;
        };
        if owner == me || alive(owner) {
            live_profiles.insert(folder);
            continue;
        }
        let mb = p.memory() as f64 / MB;
        report.memory_freed_mb += mb;
        report.processes.push(Leftover {
            pid: pid.as_u32(),
            name: p.name().to_string_lossy().into_owned(),
            memory_mb: mb,
            owner_pid: owner,
            profile,
        });
        if !dry_run {
            p.kill();
        }
    }
    // profile folders whose runner is gone and no process uses them any more
    if let Ok(rd) = std::fs::read_dir(std::env::temp_dir()) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let Some((owner, folder)) = profile_owner(&name) else {
                continue;
            };
            if folder != name || owner == me || alive(owner) || live_profiles.contains(&folder) {
                continue;
            }
            if !e.path().is_dir() {
                continue;
            }
            if dry_run || remove_dir(&e.path()) {
                report.profiles_removed.push(e.path().display().to_string());
            }
        }
    }
    report.processes.sort_by_key(|l| l.pid);
    report.profiles_removed.sort();
    Ok(report)
}

fn remove_dir(p: &Path) -> bool {
    // a just-killed browser may still hold files for a moment
    for _ in 0..5 {
        if std::fs::remove_dir_all(p).is_ok() || !p.exists() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

/// Kill every process whose command line uses this profile folder. Works on every OS.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn kill_by_profile(dir: &Path) -> usize {
    let Ok(mut sys) = System::new() else {
        return 0;
    };
    sys.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always),
    );
    let needle = dir.display().to_string();
    let me = std::process::id();
    let mut n = 0;
    for (pid, p) in sys.processes() {
        if pid.as_u32() == me {
            continue;
        }
        if p.cmd()
            .iter()
            .any(|a| a.to_string_lossy().contains(&needle))
            && p.kill()
        {
            n += 1;
        }
    }
    n
}

/// Where pneumatic puts browser profiles (for docs and tools).
pub fn profile_root() -> PathBuf {
    std::env::temp_dir()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_tree_names_starts_with_the_root() {
        let names = process_tree_names(std::process::id());
        assert!(!names.is_empty(), "this test's own process is missing");
        let me = std::env::current_exe().unwrap();
        let stem = me.file_stem().unwrap().to_string_lossy().into_owned();
        // process names can be cut short (15 characters on Linux)
        let short: String = stem.chars().take(15).collect();
        assert!(names[0].starts_with(&short), "{names:?}");
        assert!(process_tree_names(u32::MAX - 7).is_empty());
    }

    #[test]
    fn process_tree_cmdlines_finds_this_process() {
        let me = std::env::current_exe().unwrap();
        let stem = me.file_stem().unwrap().to_string_lossy().into_owned();
        let short: String = stem.chars().take(15).collect();
        let cmds = process_tree_cmdlines(std::process::id(), &short.to_uppercase());
        assert!(!cmds.is_empty() && !cmds[0].is_empty(), "{cmds:?}");
        assert!(process_tree_cmdlines(std::process::id(), "no-such-process").is_empty());
    }

    #[test]
    fn process_alive_sees_this_process() {
        assert!(process_alive(std::process::id()));
        assert!(!process_alive(u32::MAX - 7));
    }

    #[test]
    fn parses_profile_owner() {
        assert_eq!(
            profile_owner("/tmp/pneumatic-4242-1700000000123456789"),
            Some((4242, "pneumatic-4242-1700000000123456789".into()))
        );
        assert_eq!(
            profile_owner(r"C:\Users\qa\AppData\Local\Temp\pneumatic-77-12\Default"),
            Some((77, "pneumatic-77-12".into()))
        );
        assert_eq!(profile_owner("/home/me/.config/google-chrome"), None);
        assert_eq!(profile_owner("/tmp/pneumatic-abc-1"), None);
    }

    #[tokio::test]
    async fn samples_this_process_and_a_child_tree() {
        #[cfg(unix)]
        let mut child = std::process::Command::new("sleep")
            .arg("5")
            .spawn()
            .unwrap();
        #[cfg(windows)]
        let mut child = std::process::Command::new("ping")
            .args(["-n", "6", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let wd = Watchdog::start(Some(child.id()), Duration::from_millis(20)).unwrap();
        wd.begin("t");
        let v: Vec<u8> = vec![1; 32 * 1024 * 1024];
        let mut x = 0u64;
        for i in 0..20_000_000u64 {
            x = x.wrapping_add(i ^ (v[(i as usize) % v.len()] as u64));
        }
        std::hint::black_box(x);
        tokio::time::sleep(Duration::from_millis(80)).await;
        let u = wd.end();
        assert_eq!(u.name, "t");
        assert!(u.peak_driver_mb > 20.0, "{u:?}");
        assert!(u.peak_browser_processes >= 1, "{u:?}");
        assert!(u.peak_browser_mb > 0.0, "{u:?}");
        assert!(u.samples >= 2);
        assert!(u.summary().contains("peak"));
        drop(v);
        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn cleanup_dry_run_spares_live_runners() {
        // a profile folder owned by this (live) process is never reported
        let dir = std::env::temp_dir().join(format!("pneumatic-{}-1", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let r = cleanup_leftovers(true).unwrap();
        assert!(r.dry_run);
        assert!(
            !r.profiles_removed
                .iter()
                .any(|p| p.contains(&format!("pneumatic-{}-1", std::process::id())))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
