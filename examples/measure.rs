//! Run a command and sample its whole process tree every 100 ms. Prints peak memory split into
//! the driver side (the command itself, node, pneumatic binaries...) and the browser side
//! (Chrome, Edge and chrome-headless-shell processes), and the tree's CPU time.
//!
//! ```text
//! cargo build --release --example measure --example test_flow
//! target/release/examples/measure -- target/release/examples/test_flow --url http://127.0.0.1:8099/ --contexts 4
//! target/release/examples/measure -- python bench/python_flow.py --url http://127.0.0.1:8099/ --contexts 4
//! ```
//!
//! RSS double-counts memory that Chromium's processes share, so on Linux PSS (each shared page
//! split between the processes using it) is reported too; PSS is the fairer total. Elsewhere
//! only RSS ("working set" on Windows) is reported; `bench/compare.py` adds USS (private bytes).
//! CPU time is exact on Unix (the reaped tree's rusage); on Windows it is the sum of the last
//! value seen for each process, so up to 100 ms per process may be missed.

use std::collections::{BTreeMap, HashMap};
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

#[derive(Default, Clone, Copy)]
struct Mem {
    rss: f64,
    pss: f64,
}

impl Mem {
    fn add(&mut self, o: Mem) {
        self.rss += o.rss;
        self.pss += o.pss;
    }
    fn max(&mut self, o: Mem) {
        self.rss = self.rss.max(o.rss);
        self.pss = self.pss.max(o.pss);
    }
}

fn is_browser(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.contains("chrom") || n.contains("headless") || n.contains("msedge")
}

/// PSS in MB from /proc (Linux only; 0 elsewhere or when the process is gone).
fn pss_mb(pid: Pid) -> f64 {
    if !cfg!(target_os = "linux") {
        return 0.0;
    }
    let Ok(s) = std::fs::read_to_string(format!("/proc/{pid}/smaps_rollup")) else {
        return 0.0;
    };
    s.lines()
        .find_map(|l| l.strip_prefix("Pss:"))
        .and_then(|v| v.split_whitespace().next()?.parse::<f64>().ok())
        .map_or(0.0, |kb| kb / 1024.0)
}

/// `root` and every process below it.
fn tree(sys: &System, root: Pid) -> Vec<Pid> {
    let mut ids = vec![root];
    let mut i = 0;
    while i < ids.len() {
        let p = ids[i];
        for (cid, proc_) in sys.processes() {
            if proc_.parent() == Some(p) && !ids.contains(cid) {
                ids.push(*cid);
            }
        }
        i += 1;
    }
    ids.retain(|p| sys.process(*p).is_some());
    ids
}

/// User + system seconds of the children this process has waited for (Unix).
#[cfg(unix)]
fn children_cpu_s() -> Option<(f64, f64)> {
    let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: getrusage writes into the struct it is given
    if unsafe { libc::getrusage(libc::RUSAGE_CHILDREN, &mut ru) } != 0 {
        return None;
    }
    let s = |t: libc::timeval| t.tv_sec as f64 + t.tv_usec as f64 / 1e6;
    Some((s(ru.ru_utime), s(ru.ru_stime)))
}

#[cfg(not(unix))]
fn children_cpu_s() -> Option<(f64, f64)> {
    None
}

fn main() -> Result<()> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--") {
        args.remove(0);
    }
    if args.is_empty() || args[0] == "-h" || args[0] == "--help" {
        bail!("usage: measure -- COMMAND [ARGS...]");
    }
    let started = Instant::now();
    let mut child = Command::new(&args[0])
        .args(&args[1..])
        .spawn()
        .with_context(|| format!("starting {}", args[0]))?;
    let root = Pid::from_u32(child.id());
    let mut sys = System::new().context("reading the process table")?;
    let kind = ProcessRefreshKind::nothing().with_memory().with_cpu();

    let mut peak: HashMap<&str, Mem> = HashMap::new();
    let mut by_name: BTreeMap<String, Mem> = BTreeMap::new();
    let mut cpu_by_pid: HashMap<Pid, u64> = HashMap::new();
    let mut peak_procs = 0;
    let status = loop {
        if let Some(st) = child.try_wait()? {
            break st;
        }
        sys.refresh_processes_specifics(ProcessesToUpdate::All, true, kind);
        let ids = tree(&sys, root);
        let (mut driver, mut browser) = (Mem::default(), Mem::default());
        let mut names: HashMap<String, Mem> = HashMap::new();
        for pid in &ids {
            let Some(p) = sys.process(*pid) else { continue };
            let name = p.name().to_string_lossy().into_owned();
            let m = Mem {
                rss: p.memory() as f64 / 1024.0 / 1024.0,
                pss: pss_mb(*pid),
            };
            cpu_by_pid.insert(*pid, p.accumulated_cpu_time());
            (if is_browser(&name) {
                &mut browser
            } else {
                &mut driver
            })
            .add(m);
            names.entry(name).or_default().add(m);
        }
        for (n, m) in names {
            by_name.entry(n).or_default().max(m);
        }
        let mut total = driver;
        total.add(browser);
        for (k, v) in [("driver", driver), ("browser", browser), ("total", total)] {
            peak.entry(k).or_default().max(v);
        }
        peak_procs = peak_procs.max(ids.len());
        std::thread::sleep(Duration::from_millis(100));
    };

    let code = status.code().unwrap_or(1);
    println!(
        "\n--- peak memory ({:.1}s, exit {code}, up to {peak_procs} processes)",
        started.elapsed().as_secs_f64()
    );
    match children_cpu_s() {
        Some((u, s)) => println!(
            "CPU time (whole process tree): user {u:.2}s + sys {s:.2}s = {:.2}s",
            u + s
        ),
        None => println!(
            "CPU time (whole process tree, sampled): {:.2}s",
            cpu_by_pid.values().sum::<u64>() as f64 / 1000.0
        ),
    }
    let linux = cfg!(target_os = "linux");
    let col = |m: Mem| {
        if linux {
            format!("{:8.1} {:8.1}", m.rss, m.pss)
        } else {
            format!("{:8.1}", m.rss)
        }
    };
    println!(
        "{:8} {:>8}{}",
        "",
        "RSS MB",
        if linux { "   PSS MB" } else { "" }
    );
    for k in ["driver", "browser", "total"] {
        println!("{k:8} {}", col(peak.get(k).copied().unwrap_or_default()));
    }
    println!("by process name (peak of each, summed over same-named processes):");
    let mut rows: Vec<_> = by_name.into_iter().collect();
    rows.sort_by(|a, b| b.1.rss.total_cmp(&a.1.rss));
    for (name, m) in rows {
        let short: String = name.chars().take(22).collect();
        println!("  {short:22} {}", col(m));
    }
    std::process::exit(code);
}
