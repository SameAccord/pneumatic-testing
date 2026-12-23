//! Driver-side cost of tracing, without a browser: replays a synthetic run (N tests x M actions)
//! through the trace recorder and reports CPU time, peak memory and disk use.
//!
//! What it covers: everything pneumatic does with a trace step once Chromium has handed back
//! the screenshot and page outline (masking personal-data values in the outline, URLs and console,
//! matching network and console entries to steps, writing the JPEG, trace.json and the viewer).
//! What it does not cover: Chromium taking the screenshot and building the outline (one
//! `Page.captureScreenshot` and one small script per action). Measure that part with a browser:
//! `measure -- test_flow --trace on` against `--trace off` (both are examples here).
//!
//! cargo run --release --example trace_bench -- --mode on|off|retain-on-failure
//!     [--tests 200] [--steps 10] [--no-screenshots] [--shot-kb 60] [--out DIR]

use std::path::PathBuf;
use std::time::Instant;

use anyhow::{Context as _, Result, bail};
use pneumatic::observe::{ConsoleEntry, Observations, ResponseInfo};
use pneumatic::trace::{Recorder, StepInput, TraceMode, TraceOptions};

#[cfg(not(unix))]
fn usage() -> (f64, f64) {
    // CPU seconds and the current (not peak) working set in MB: sysinfo has no peak figure,
    // so on Windows the memory column reads low for runs that have already freed memory.
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
    let pid = Pid::from_u32(std::process::id());
    let Ok(mut sys) = System::new() else {
        return (0.0, 0.0);
    };
    sys.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[pid]),
        true,
        ProcessRefreshKind::nothing().with_memory().with_cpu(),
    );
    sys.process(pid).map_or((0.0, 0.0), |p| {
        (
            p.accumulated_cpu_time() as f64 / 1000.0,
            p.memory() as f64 / 1_048_576.0,
        )
    })
}

#[cfg(unix)]
fn usage() -> (f64, f64) {
    // user + system CPU seconds, peak RSS in MB
    let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut ru) };
    let cpu = ru.ru_utime.tv_sec as f64
        + ru.ru_utime.tv_usec as f64 / 1e6
        + ru.ru_stime.tv_sec as f64
        + ru.ru_stime.tv_usec as f64 / 1e6;
    (cpu, ru.ru_maxrss as f64 / 1024.0)
}

fn dir_size(p: &std::path::Path) -> u64 {
    let Ok(rd) = std::fs::read_dir(p) else {
        return 0;
    };
    rd.flatten()
        .map(|e| match e.metadata() {
            Ok(m) if m.is_dir() => dir_size(&e.path()),
            Ok(m) => m.len(),
            Err(_) => 0,
        })
        .sum()
}

/// A page outline like the fixture's record search (synthetic values only).
fn outline(step: usize) -> String {
    let mut s = String::from(
        "- link \"Sign out\" [ref=e1]\n- heading \"Record search\" [level=1]\n- textbox \"Record ID\" [ref=e2]: REC-0042\n- button \"Search\" [ref=e3]\n- text: \"Name: Example, Alice\"\n- text: \"DOB: 1984-03-12\"\n- text: \"Phone (555) 010-0199\"\n- table \"activity\":\n",
    );
    for i in 1..=390 {
        s.push_str(&format!(
            "  - row \"Item {i} {}\"\n",
            if (i + step).is_multiple_of(3) {
                "Clean"
            } else {
                "Open"
            }
        ));
    }
    s
}

#[tokio::main]
async fn main() -> Result<()> {
    let mut mode = TraceMode::On;
    let (mut tests, mut steps, mut shots, mut shot_kb) = (200usize, 10usize, true, 60usize);
    let mut out = PathBuf::from("target/trace_bench");
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--mode" => mode = TraceMode::parse(&it.next().context("--mode")?).context("mode")?,
            "--tests" => tests = it.next().context("--tests N")?.parse()?,
            "--steps" => steps = it.next().context("--steps N")?.parse()?,
            "--shot-kb" => shot_kb = it.next().context("--shot-kb N")?.parse()?,
            "--no-screenshots" => shots = false,
            "--out" => out = it.next().context("--out DIR")?.into(),
            other => bail!("unknown argument {other}"),
        }
    }
    let _ = std::fs::remove_dir_all(&out);
    std::fs::create_dir_all(&out)?;
    // incompressible bytes, like a JPEG
    let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
    let shot: Vec<u8> = (0..shot_kb * 1024)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect();

    let (cpu0, _) = usage();
    let t0 = Instant::now();
    let mut kept = 0;
    let mut clock = 1_800_000_000.0f64;
    for t in 0..tests {
        let mut obs = Observations::default();
        let mut rec = if mode.active_for(0) {
            Some(Recorder::new(
                TraceOptions {
                    mode,
                    dir: out.clone(),
                    name: format!("test-{t:04}"),
                    screenshots: shots,
                    snapshots: true,
                    quality: 50,
                },
                clock,
            )?)
        } else {
            None
        };
        for s in 0..steps {
            let start = clock;
            // what the page loaded during this action: a few requests and a console line
            for k in 0..5 {
                clock += 0.01;
                obs.responses.push(ResponseInfo {
                    request_id: format!("{t}.{s}.{k}"),
                    time: clock,
                    url: format!("http://127.0.0.1:8099/api/record?id=REC-004{k}&token=abc{s}"),
                    status: 200,
                    mime: "application/json".into(),
                    resource_type: "XHR".into(),
                    ..Default::default()
                });
            }
            obs.console.push(ConsoleEntry {
                time: clock,
                level: "log".into(),
                source: "console".into(),
                text: format!("render step {s} for REC-0042, DOB 1984-03-12"),
                url: String::new(),
            });
            clock += 0.2;
            if let Some(r) = rec.as_mut() {
                r.push(
                    StepInput {
                        action: "click".into(),
                        target: "#go".into(),
                        detail: String::new(),
                        start,
                        end: clock,
                        error: None,
                        url: "http://127.0.0.1:8099/app".into(),
                        screenshot: shots.then(|| shot.clone()),
                        snapshot: Some(outline(s)),
                    },
                    &obs,
                )?;
            }
        }
        if let Some(r) = rec
            && r.finish(Some(true), &obs, clock)?.is_some()
        {
            kept += 1;
        }
    }
    let wall = t0.elapsed().as_secs_f64();
    let (cpu1, peak) = usage();
    let disk = dir_size(&out) as f64 / 1_048_576.0;
    println!(
        "mode {mode:?}: {tests} tests x {steps} actions, screenshots {shots}: CPU {:.2} s ({:.2} ms per action), wall {wall:.2} s, peak RSS {peak:.1} MB, traces kept {kept}, disk {disk:.1} MB",
        cpu1 - cpu0,
        (cpu1 - cpu0) * 1000.0 / (tests * steps) as f64,
    );
    Ok(())
}
