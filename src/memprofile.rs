//! Memory profile of a test run: every process the runner started (browsers and their
//! helpers), sampled in the background, with the peak, a per-process-kind breakdown, a
//! timeline, and a window per test.
//!
//! [`crate::watchdog`] follows one browser for one test. This follows the whole run: every
//! descendant of this process, so it sees all browsers of a pool, browsers that were replaced
//! part way, and channels that run as a separate server (Lightpanda). Processes are grouped by
//! what they are: `browser`, `renderer`, `gpu`, `utility:network`, `zygote`, `crashpad`,
//! `lightpanda`, `firefox:content` and so on, read from their command line.
//!
//! ```no_run
//! use pneumatic::memprofile::MemProfiler;
//! let prof = MemProfiler::start(std::time::Duration::from_millis(250))?;
//! let t = prof.begin("sign in");
//! // ... run the test ...
//! let test = prof.end(t);
//! println!("{} peaked at {:.0} MB", test.name, test.peak_total_mb);
//! let report = prof.finish();
//! std::fs::write("memory.md", report.to_markdown())?;
//! # Ok::<(), anyhow::Error>(())
//! ```
//!
//! Memory is each process's resident set (working set on Windows) summed over the processes,
//! the number Task Manager and most monitoring tools add up. Browser processes share pages, so
//! the sum overstates the real cost a little; on Linux the profile also sums PSS (shared pages
//! split between the processes that share them), which is the fairer number.
//!
//! When several tests run at once on a shared browser, a test's window sees the whole tree,
//! not its own share: [`TestMemory::peak_concurrent`] says how many tests were running.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

use crate::watchdog::TestUsage;

const MB: f64 = 1024.0 * 1024.0;
/// Timeline points kept; past this the timeline keeps every second point.
const MAX_TIMELINE: usize = 4000;

/// One sample of the run.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct MemSample {
    /// Seconds since the profile started.
    pub t_s: f64,
    /// This process (the runner and driver).
    pub runner_mb: f64,
    /// Every process the runner started, summed.
    pub children_mb: f64,
    pub total_mb: f64,
    /// PSS of the same processes (Linux only, `None` elsewhere).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_pss_mb: Option<f64>,
    pub processes: usize,
    /// MB per process kind.
    pub by_kind: BTreeMap<String, f64>,
    /// Process count per kind.
    pub count_by_kind: BTreeMap<String, usize>,
    /// Tests running when the sample was taken.
    pub running_tests: usize,
}

/// What one test saw, from [`MemProfiler::begin`] to [`MemProfiler::end`].
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct TestMemory {
    pub name: String,
    pub start_s: f64,
    pub end_s: f64,
    pub peak_total_mb: f64,
    pub peak_children_mb: f64,
    pub peak_runner_mb: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peak_pss_mb: Option<f64>,
    pub peak_processes: usize,
    /// The most tests running at once during this test (1 = it ran alone).
    pub peak_concurrent: usize,
    pub end_total_mb: f64,
    pub samples: u32,
}

impl TestMemory {
    /// The same numbers in the shape test results carry.
    pub fn to_usage(&self) -> TestUsage {
        TestUsage {
            name: self.name.clone(),
            duration_s: (self.end_s - self.start_s).max(0.0),
            peak_driver_mb: self.peak_runner_mb,
            peak_browser_mb: self.peak_children_mb,
            peak_total_mb: self.peak_total_mb,
            peak_browser_processes: self.peak_processes,
            driver_cpu_s: 0.0,
            browser_cpu_s: 0.0,
            end_total_mb: self.end_total_mb,
            samples: self.samples,
        }
    }
}

/// The peak of one browser (a top-level process the runner started) and its helpers.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct BrowserPeak {
    pub pid: u32,
    /// The executable's name (`chrome`, `msedge`, `chrome-headless-shell`, `lightpanda`).
    pub name: String,
    pub peak_mb: f64,
    pub peak_processes: usize,
    pub first_s: f64,
    pub last_s: f64,
}

/// The whole run.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MemoryReport {
    pub interval_ms: u64,
    pub duration_s: f64,
    pub samples: u32,
    /// The sample with the highest total.
    pub peak: MemSample,
    /// The highest each kind reached on its own (not at the same moment).
    pub peak_by_kind: BTreeMap<String, f64>,
    /// Average total over the samples.
    pub mean_total_mb: f64,
    pub browsers: Vec<BrowserPeak>,
    pub tests: Vec<TestMemory>,
    pub timeline: Vec<MemSample>,
}

impl MemoryReport {
    /// A short table for a job summary or a terminal.
    pub fn to_markdown(&self) -> String {
        let mut s = String::new();
        s.push_str("# Memory\n\n");
        s.push_str(&format!(
            "Peak {:.0} MB ({}{} processes) at {:.1} s; mean {:.0} MB over {:.1} s ({} samples, every {} ms).\n\n",
            self.peak.total_mb,
            match self.peak.total_pss_mb {
                Some(p) => format!("PSS {p:.0} MB, "),
                None => String::new(),
            },
            self.peak.processes,
            self.peak.t_s,
            self.mean_total_mb,
            self.duration_s,
            self.samples,
            self.interval_ms
        ));
        s.push_str(
            "| At the peak | MB | Processes | Highest on its own (MB) |\n|---|---:|---:|---:|\n",
        );
        s.push_str(&format!("| runner | {:.0} | 1 | |\n", self.peak.runner_mb));
        for (k, mb) in &self.peak.by_kind {
            s.push_str(&format!(
                "| {k} | {mb:.0} | {} | {:.0} |\n",
                self.peak.count_by_kind.get(k).copied().unwrap_or(0),
                self.peak_by_kind.get(k).copied().unwrap_or(*mb)
            ));
        }
        if !self.browsers.is_empty() {
            s.push_str("\n| Browser | Peak MB | Processes | Lived (s) |\n|---|---:|---:|---:|\n");
            for b in &self.browsers {
                s.push_str(&format!(
                    "| {} ({}) | {:.0} | {} | {:.1} |\n",
                    b.name,
                    b.pid,
                    b.peak_mb,
                    b.peak_processes,
                    (b.last_s - b.first_s).max(0.0)
                ));
            }
        }
        if !self.tests.is_empty() {
            s.push_str(
                "\n| Test | Peak MB | Processes | Tests at once | Seconds |\n|---|---:|---:|---:|---:|\n",
            );
            for t in &self.tests {
                s.push_str(&format!(
                    "| {} | {:.0} | {} | {} | {:.1} |\n",
                    t.name.replace('|', "\\|"),
                    t.peak_total_mb,
                    t.peak_processes,
                    t.peak_concurrent,
                    (t.end_s - t.start_s).max(0.0)
                ));
            }
        }
        s
    }
}

/// What a process is, from its name and command line.
pub fn classify(name: &str, cmd: &[String]) -> String {
    let lname = name.to_ascii_lowercase();
    if lname.contains("lightpanda") {
        return "lightpanda".into();
    }
    if let Some(t) = flag_value(cmd, "--type=") {
        let kind = match t {
            "gpu-process" => "gpu".to_string(),
            "crashpad-handler" => "crashpad".to_string(),
            "utility" => match flag_value(cmd, "--utility-sub-type=") {
                // network.mojom.NetworkService -> utility:network
                Some(sub) => format!(
                    "utility:{}",
                    sub.split('.').next().unwrap_or(sub).to_ascii_lowercase()
                ),
                None => "utility".to_string(),
            },
            other => other.to_string(),
        };
        return kind;
    }
    if lname.contains("crashpad") {
        return "crashpad".into();
    }
    if lname.contains("firefox") || lname.contains("geckodriver") {
        return if cmd.iter().any(|a| a == "-contentproc") {
            match cmd.last().map(String::as_str) {
                Some(k @ ("tab" | "gpu" | "rdd" | "socket" | "utility" | "forkserver")) => {
                    format!("firefox:{k}")
                }
                _ => "firefox:content".into(),
            }
        } else {
            "firefox".into()
        };
    }
    if lname.contains("webkit") || lname.contains("safari") {
        return "webkit".into();
    }
    if [
        "chrome",
        "msedge",
        "chromium",
        "headless_shell",
        "headless-shell",
    ]
    .iter()
    .any(|n| lname.contains(n))
    {
        return "browser".into();
    }
    "other".into()
}

fn flag_value<'a>(cmd: &'a [String], prefix: &str) -> Option<&'a str> {
    cmd.iter().find_map(|a| a.strip_prefix(prefix))
}

/// PSS of one process in MB (Linux; `None` elsewhere or when it can't be read).
fn pss_mb(pid: u32) -> Option<f64> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let text = std::fs::read_to_string(format!("/proc/{pid}/smaps_rollup")).ok()?;
    parse_pss_kb(&text).map(|kb| kb as f64 / 1024.0)
}

fn parse_pss_kb(text: &str) -> Option<u64> {
    text.lines().find_map(|l| {
        let rest = l.strip_prefix("Pss:")?;
        rest.split_whitespace().next()?.parse().ok()
    })
}

#[derive(Debug, Clone)]
struct Proc {
    pid: u32,
    parent: Option<u32>,
    name: String,
    kind: String,
    mb: f64,
}

/// Fold one moment's processes into a sample and the per-browser totals. `roots` are the
/// runner's direct children; each one's tree is one browser.
fn fold(
    t_s: f64,
    me: u32,
    runner_mb: f64,
    procs: &[Proc],
    pss: Option<f64>,
    running_tests: usize,
) -> (MemSample, Vec<(u32, String, f64, usize)>) {
    let mut s = MemSample {
        t_s,
        runner_mb,
        total_pss_mb: pss,
        running_tests,
        ..Default::default()
    };
    for p in procs {
        s.children_mb += p.mb;
        s.processes += 1;
        *s.by_kind.entry(p.kind.clone()).or_default() += p.mb;
        *s.count_by_kind.entry(p.kind.clone()).or_default() += 1;
    }
    s.total_mb = s.runner_mb + s.children_mb;
    // browsers: each direct child of the runner with everything under it
    let parent_of: HashMap<u32, Option<u32>> = procs.iter().map(|p| (p.pid, p.parent)).collect();
    let mut roots: BTreeMap<u32, (String, f64, usize)> = BTreeMap::new();
    for p in procs {
        let mut cur = p.pid;
        let mut guard = 0;
        while let Some(Some(parent)) = parent_of.get(&cur) {
            if *parent == me || guard > 64 {
                break;
            }
            cur = *parent;
            guard += 1;
        }
        let name = procs
            .iter()
            .find(|q| q.pid == cur)
            .map(|q| q.name.clone())
            .unwrap_or_default();
        let e = roots.entry(cur).or_insert((name, 0.0, 0));
        e.1 += p.mb;
        e.2 += 1;
    }
    let browsers = roots
        .into_iter()
        .map(|(pid, (name, mb, n))| (pid, name, mb, n))
        .collect();
    (s, browsers)
}

#[derive(Default)]
struct Window {
    tm: TestMemory,
}

#[derive(Default)]
struct State {
    samples: u32,
    sum_total: f64,
    peak: MemSample,
    peak_by_kind: BTreeMap<String, f64>,
    timeline: Vec<MemSample>,
    browsers: BTreeMap<u32, BrowserPeak>,
    open: HashMap<u64, Window>,
    next_id: u64,
    done: Vec<TestMemory>,
    last: MemSample,
}

impl State {
    fn add(&mut self, s: MemSample, browsers: Vec<(u32, String, f64, usize)>) {
        self.samples += 1;
        self.sum_total += s.total_mb;
        if s.total_mb >= self.peak.total_mb {
            self.peak = s.clone();
        }
        for (k, mb) in &s.by_kind {
            let e = self.peak_by_kind.entry(k.clone()).or_default();
            *e = e.max(*mb);
        }
        for (pid, name, mb, n) in browsers {
            let b = self.browsers.entry(pid).or_insert_with(|| BrowserPeak {
                pid,
                name: name.clone(),
                first_s: s.t_s,
                ..Default::default()
            });
            b.peak_mb = b.peak_mb.max(mb);
            b.peak_processes = b.peak_processes.max(n);
            b.last_s = s.t_s;
        }
        let running = self.open.len();
        for w in self.open.values_mut() {
            let tm = &mut w.tm;
            tm.peak_total_mb = tm.peak_total_mb.max(s.total_mb);
            tm.peak_children_mb = tm.peak_children_mb.max(s.children_mb);
            tm.peak_runner_mb = tm.peak_runner_mb.max(s.runner_mb);
            if let Some(p) = s.total_pss_mb {
                tm.peak_pss_mb = Some(tm.peak_pss_mb.unwrap_or(0.0).max(p));
            }
            tm.peak_processes = tm.peak_processes.max(s.processes);
            tm.peak_concurrent = tm.peak_concurrent.max(running);
            tm.end_total_mb = s.total_mb;
            tm.samples += 1;
        }
        if self.timeline.len() >= MAX_TIMELINE {
            let mut keep = false;
            self.timeline.retain(|_| {
                keep = !keep;
                keep
            });
        }
        self.timeline.push(s.clone());
        self.last = s;
    }
}

struct Sampler {
    sys: System,
    me: Pid,
    pss: bool,
    cache: HashMap<u32, (String, String)>,
}

impl Sampler {
    fn new() -> Result<Self> {
        let sys = System::new().map_err(|e| anyhow!("process info unavailable: {e}"))?;
        Ok(Self {
            sys,
            me: Pid::from_u32(std::process::id()),
            pss: cfg!(target_os = "linux"),
            cache: HashMap::new(),
        })
    }

    /// (runner MB, the runner's descendants, their PSS sum)
    fn read(&mut self) -> (f64, Vec<Proc>, Option<f64>) {
        self.sys.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing()
                .with_memory()
                .with_cmd(UpdateKind::OnlyIfNotSet),
        );
        let procs = self.sys.processes();
        let runner_mb = procs
            .get(&self.me)
            .map(|p| p.memory() as f64 / MB)
            .unwrap_or(0.0);
        let tree = descendants(procs, self.me);
        let mut out = Vec::new();
        let mut pss_sum = 0.0;
        let mut pss_ok = self.pss && !tree.is_empty();
        let mut live = HashSet::new();
        for pid in tree.into_iter().filter(|p| *p != self.me) {
            let Some(p) = procs.get(&pid) else { continue };
            let id = pid.as_u32();
            live.insert(id);
            let (name, kind) = self
                .cache
                .entry(id)
                .or_insert_with(|| {
                    let name = p.name().to_string_lossy().to_string();
                    let cmd: Vec<String> = p
                        .cmd()
                        .iter()
                        .map(|a| a.to_string_lossy().to_string())
                        .collect();
                    let kind = classify(&name, &cmd);
                    (name, kind)
                })
                .clone();
            if pss_ok {
                match pss_mb(id) {
                    Some(v) => pss_sum += v,
                    None => pss_ok = false,
                }
            }
            out.push(Proc {
                pid: id,
                parent: p.parent().map(|x| x.as_u32()),
                name,
                kind,
                mb: p.memory() as f64 / MB,
            });
        }
        self.cache.retain(|k, _| live.contains(k));
        let pss = if pss_ok && !out.is_empty() {
            Some(pss_sum + pss_mb(self.me.as_u32()).unwrap_or(runner_mb))
        } else {
            None
        };
        (runner_mb, out, pss)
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

/// Samples the run in a background thread until [`MemProfiler::finish`] (or drop).
pub struct MemProfiler {
    state: Arc<Mutex<State>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    started: Instant,
    interval: Duration,
}

/// A test's window, from [`MemProfiler::begin`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TestWindow(u64);

impl MemProfiler {
    /// Start sampling every `interval` (250 ms is a good default; at least 20 ms).
    pub fn start(interval: Duration) -> Result<Self> {
        let interval = interval.max(Duration::from_millis(20));
        let mut sampler = Sampler::new()?;
        let state = Arc::new(Mutex::new(State::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let started = Instant::now();
        let me = std::process::id();
        let (st, sp) = (state.clone(), stop.clone());
        let thread = std::thread::Builder::new()
            .name("pneumatic-memprofile".into())
            .spawn(move || {
                loop {
                    let (runner_mb, procs, pss) = sampler.read();
                    let t_s = started.elapsed().as_secs_f64();
                    if let Ok(mut s) = st.lock() {
                        let running = s.open.len();
                        let (sample, browsers) = fold(t_s, me, runner_mb, &procs, pss, running);
                        s.add(sample, browsers);
                    }
                    // sleep in short steps so finish() returns quickly
                    let mut left = interval;
                    while !left.is_zero() {
                        if sp.load(Ordering::SeqCst) {
                            return;
                        }
                        let step = left.min(Duration::from_millis(20));
                        std::thread::sleep(step);
                        left -= step;
                    }
                    if sp.load(Ordering::SeqCst) {
                        return;
                    }
                }
            })
            .map_err(|e| anyhow!("starting the memory sampler: {e}"))?;
        Ok(Self {
            state,
            stop,
            thread: Some(thread),
            started,
            interval,
        })
    }

    /// Open a window for one test. Windows may overlap (parallel workers).
    pub fn begin(&self, name: &str) -> TestWindow {
        let t = self.started.elapsed().as_secs_f64();
        let Ok(mut s) = self.state.lock() else {
            return TestWindow(u64::MAX);
        };
        let id = s.next_id;
        s.next_id += 1;
        let last = s.last.clone();
        let running = s.open.len() + 1;
        s.open.insert(
            id,
            Window {
                tm: TestMemory {
                    name: name.to_string(),
                    start_s: t,
                    // the latest sample counts, so a very short test still has numbers
                    peak_total_mb: last.total_mb,
                    peak_children_mb: last.children_mb,
                    peak_runner_mb: last.runner_mb,
                    peak_pss_mb: last.total_pss_mb,
                    peak_processes: last.processes,
                    peak_concurrent: running,
                    end_total_mb: last.total_mb,
                    ..Default::default()
                },
            },
        );
        for w in s.open.values_mut() {
            w.tm.peak_concurrent = w.tm.peak_concurrent.max(running);
        }
        TestWindow(id)
    }

    /// Close a test's window and return what it saw.
    pub fn end(&self, w: TestWindow) -> TestMemory {
        let t = self.started.elapsed().as_secs_f64();
        let Ok(mut s) = self.state.lock() else {
            return TestMemory::default();
        };
        let mut tm = s.open.remove(&w.0).map(|w| w.tm).unwrap_or_default();
        tm.end_s = t;
        s.done.push(tm.clone());
        tm
    }

    /// The latest sample.
    pub fn current(&self) -> MemSample {
        self.state
            .lock()
            .map(|s| s.last.clone())
            .unwrap_or_default()
    }

    /// Stop sampling and return the report.
    pub fn finish(mut self) -> MemoryReport {
        self.stop_thread();
        let duration_s = self.started.elapsed().as_secs_f64();
        let Ok(mut s) = self.state.lock() else {
            return MemoryReport::default();
        };
        let open: Vec<TestMemory> = s
            .open
            .drain()
            .map(|(_, mut w)| {
                w.tm.end_s = duration_s;
                w.tm
            })
            .collect();
        s.done.extend(open);
        let mut tests = std::mem::take(&mut s.done);
        tests.sort_by(|a, b| a.start_s.total_cmp(&b.start_s));
        MemoryReport {
            interval_ms: self.interval.as_millis() as u64,
            duration_s,
            samples: s.samples,
            mean_total_mb: if s.samples > 0 {
                s.sum_total / s.samples as f64
            } else {
                0.0
            },
            peak: s.peak.clone(),
            peak_by_kind: s.peak_by_kind.clone(),
            browsers: s.browsers.values().cloned().collect(),
            tests,
            timeline: std::mem::take(&mut s.timeline),
        }
    }

    fn stop_thread(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for MemProfiler {
    fn drop(&mut self) {
        self.stop_thread();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmd(args: &[&str]) -> Vec<String> {
        args.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn classifies_browser_processes() {
        assert_eq!(
            classify("chrome", &cmd(&["chrome", "--headless"])),
            "browser"
        );
        assert_eq!(
            classify("chrome", &cmd(&["chrome", "--type=renderer"])),
            "renderer"
        );
        assert_eq!(
            classify("msedge.exe", &cmd(&["msedge", "--type=gpu-process"])),
            "gpu"
        );
        assert_eq!(
            classify(
                "chrome",
                &cmd(&[
                    "chrome",
                    "--type=utility",
                    "--utility-sub-type=network.mojom.NetworkService"
                ])
            ),
            "utility:network"
        );
        assert_eq!(
            classify(
                "chrome_crashpad_handler",
                &cmd(&["chrome_crashpad_handler"])
            ),
            "crashpad"
        );
        assert_eq!(
            classify("chrome-headless-shell", &cmd(&["chrome-headless-shell"])),
            "browser"
        );
        assert_eq!(
            classify("lightpanda", &cmd(&["lightpanda", "serve"])),
            "lightpanda"
        );
        assert_eq!(
            classify("firefox", &cmd(&["firefox", "-contentproc", "tab"])),
            "firefox:tab"
        );
        assert_eq!(classify("firefox", &cmd(&["firefox"])), "firefox");
        assert_eq!(classify("sh", &cmd(&["sh"])), "other");
    }

    #[test]
    fn reads_pss_from_smaps_rollup() {
        let text = "00400000-7ffd [rollup]\nRss:              120000 kB\nPss:               80512 kB\nPss_Anon: 1 kB\n";
        assert_eq!(parse_pss_kb(text), Some(80512));
        assert_eq!(parse_pss_kb("Rss: 1 kB"), None);
    }

    fn p(pid: u32, parent: u32, name: &str, kind: &str, mb: f64) -> Proc {
        Proc {
            pid,
            parent: Some(parent),
            name: name.into(),
            kind: kind.into(),
            mb,
        }
    }

    #[test]
    fn folds_kinds_and_browsers() {
        // runner 1 started two browsers (10 and 20), each with helpers
        let procs = vec![
            p(10, 1, "chrome", "browser", 100.0),
            p(11, 10, "chrome", "renderer", 50.0),
            p(12, 10, "chrome", "renderer", 30.0),
            p(13, 10, "chrome", "gpu", 20.0),
            p(20, 1, "lightpanda", "lightpanda", 40.0),
        ];
        let (s, browsers) = fold(1.0, 1, 10.0, &procs, None, 2);
        assert_eq!(s.total_mb, 250.0);
        assert_eq!(s.children_mb, 240.0);
        assert_eq!(s.processes, 5);
        assert_eq!(s.by_kind["renderer"], 80.0);
        assert_eq!(s.count_by_kind["renderer"], 2);
        assert_eq!(s.running_tests, 2);
        assert_eq!(browsers.len(), 2);
        assert_eq!(browsers[0], (10, "chrome".to_string(), 200.0, 4));
        assert_eq!(browsers[1], (20, "lightpanda".to_string(), 40.0, 1));
    }

    #[test]
    fn test_windows_take_the_peak_and_count_overlap() {
        let mut st = State::default();
        let sample = |t: f64, mb: f64| MemSample {
            t_s: t,
            total_mb: mb,
            children_mb: mb - 10.0,
            runner_mb: 10.0,
            processes: 3,
            by_kind: BTreeMap::from([("renderer".to_string(), mb - 10.0)]),
            ..Default::default()
        };
        st.open.insert(1, Window::default());
        st.add(sample(0.0, 100.0), vec![]);
        st.open.insert(2, Window::default());
        st.add(sample(0.5, 300.0), vec![(9, "chrome".into(), 290.0, 3)]);
        let a = st.open.remove(&1).unwrap().tm;
        st.add(sample(1.0, 150.0), vec![(9, "chrome".into(), 140.0, 3)]);
        let b = st.open.remove(&2).unwrap().tm;
        assert_eq!(a.peak_total_mb, 300.0);
        assert_eq!(a.peak_concurrent, 2);
        assert_eq!(a.samples, 2);
        assert_eq!(b.peak_total_mb, 300.0);
        assert_eq!(b.end_total_mb, 150.0);
        assert_eq!(st.peak.total_mb, 300.0);
        assert_eq!(st.peak_by_kind["renderer"], 290.0);
        assert_eq!(st.browsers[&9].peak_mb, 290.0);
        assert_eq!(st.browsers[&9].last_s, 1.0);
    }

    #[test]
    fn timeline_is_bounded() {
        let mut st = State::default();
        for i in 0..(MAX_TIMELINE + 10) {
            st.add(
                MemSample {
                    t_s: i as f64,
                    total_mb: 1.0,
                    ..Default::default()
                },
                vec![],
            );
        }
        assert!(st.timeline.len() <= MAX_TIMELINE);
        assert_eq!(st.samples as usize, MAX_TIMELINE + 10);
    }

    #[test]
    fn samples_its_own_children() {
        let prof = MemProfiler::start(Duration::from_millis(20)).unwrap();
        let w = prof.begin("child");
        #[cfg(unix)]
        let mut child = std::process::Command::new("sleep")
            .arg("2")
            .spawn()
            .unwrap();
        #[cfg(windows)]
        let mut child = std::process::Command::new("cmd")
            .args(["/C", "ping -n 3 127.0.0.1 >NUL"])
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_millis(400));
        let t = prof.end(w);
        let _ = child.kill();
        let _ = child.wait();
        let r = prof.finish();
        assert!(r.samples >= 3, "{} samples", r.samples);
        assert!(t.peak_runner_mb > 0.0);
        assert!(t.peak_processes >= 1, "child not seen: {t:?}");
        assert!(r.browsers.iter().any(|b| b.pid == child.id()));
        assert!(r.to_markdown().contains("| child |"));
        // threads are not processes: every pid listed is its own thread group leader
        #[cfg(target_os = "linux")]
        for b in &r.browsers {
            if let Ok(status) = std::fs::read_to_string(format!("/proc/{}/status", b.pid)) {
                let tgid = status
                    .lines()
                    .find_map(|l| l.strip_prefix("Tgid:"))
                    .map(|v| v.trim().parse::<u32>().unwrap());
                assert_eq!(tgid, Some(b.pid), "{} is a thread, not a process", b.pid);
            }
        }
    }
}
