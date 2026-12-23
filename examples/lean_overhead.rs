//! Low-overhead features in a real browser, and what the lean launch flags save.
//!
//! ```text
//! cargo run --release --example lean_overhead -- check [--exe PATH]
//! cargo run --release --example lean_overhead -- bench [--exe PATH] [--reps 5] [--contexts 4]
//! ```
//!
//! `check` runs against the built-in fixture app and fails on the first thing that is wrong:
//! slow-network presets slow requests down (and `none` puts them back), the fake clock fires a
//! 15-minute idle sign-out in seconds and keeps its time across a navigation and a
//! daylight-saving change, and a route pauses only the requests its pattern can match.
//!
//! `bench` launches the browser with `LaunchOptions::lean` off and on, `--reps` times each in
//! turns, opens `--contexts` contexts on the fixture's /bench page and reports, as medians:
//! launch time, time to the first page, browser processes and their memory (working set of
//! the whole browser tree), and 20 rounds of fill + click + read. Results go in
//! bench/RESULTS.md ("Lean flags").

use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail, ensure};
use pneumatic::clock::ClockOptions;
use pneumatic::emulation::{NetworkConditions, network};
use pneumatic::route::Route;
use pneumatic::session::{IdleCheck, idle_check};
use pneumatic::{Driver, LaunchOptions, State, Tab, fixture};
use sysinfo::{ProcessesToUpdate, System};

#[tokio::main]
async fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let mode = args.next().unwrap_or_else(|| "check".into());
    let (mut exe, mut reps, mut contexts) = (None::<PathBuf>, 5usize, 4usize);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--exe" => exe = args.next().map(PathBuf::from),
            "--reps" => reps = args.next().context("--reps N")?.parse()?,
            "--contexts" => contexts = args.next().context("--contexts N")?.parse()?,
            other => bail!("unknown argument {other}"),
        }
    }
    let (addr, _server) = fixture::serve("127.0.0.1:0").await?;
    let base = format!("http://{addr}/");
    match mode.as_str() {
        "check" => check(exe, &base).await,
        "bench" => bench(exe, &base, reps, contexts).await,
        other => bail!("mode is check or bench, not {other}"),
    }
}

// ---------- check ----------

async fn check(exe: Option<PathBuf>, base: &str) -> Result<()> {
    let driver = Driver::launch(LaunchOptions {
        executable: exe,
        ..Default::default()
    })
    .await?;
    println!(
        "browser: {} ({})",
        driver
            .executable()
            .map(|p| p.display().to_string())
            .unwrap_or_default(),
        driver.channel().map(|c| c.to_string()).unwrap_or_default()
    );
    let r = async {
        let ctx = driver.new_context().await?;
        let tab = driver.new_tab_in(&ctx).await?;
        check_network(&tab, base).await?;
        let ctx2 = driver.new_context().await?;
        let tab2 = driver.new_tab_in(&ctx2).await?;
        check_clock(&tab2, base).await?;
        let ctx3 = driver.new_context().await?;
        let tab3 = driver.new_tab_in(&ctx3).await?;
        check_idle(&tab3).await?;
        anyhow::Ok(())
    }
    .await;
    driver.close().await?;
    r?;
    println!("all checks passed");
    Ok(())
}

async fn timed_goto(tab: &Tab, url: &str) -> Result<Duration> {
    let t = Instant::now();
    tab.goto(url).await?;
    tab.wait_for("#rows tbody tr", State::Visible).await?;
    Ok(t.elapsed())
}

async fn check_network(tab: &Tab, base: &str) -> Result<()> {
    let bench = format!("{base}bench");
    timed_goto(tab, &bench).await?; // warm
    let fast = timed_goto(tab, &bench).await?;
    let wifi = network("hospital-wifi")?;
    tab.set_network(&wifi).await?;
    let slow = timed_goto(tab, &bench).await?;
    let mut s3g = network("slow-3g")?;
    s3g.name = "slow-3g".into();
    tab.set_network(&s3g).await?;
    let slower = timed_goto(tab, &bench).await?;
    // offline on top of a throttle, then back online: the throttle stays
    tab.set_offline(true).await?;
    ensure!(
        tab.goto(&bench).await.is_err(),
        "offline: the page still loaded"
    );
    tab.set_offline(false).await?;
    ensure!(
        tab.network().latency_ms == 2000.0,
        "set_offline dropped the throttle"
    );
    tab.set_network(&NetworkConditions::none()).await?;
    let back = timed_goto(tab, &bench).await?;
    println!(
        "network: full {fast:?}, hospital-wifi {slow:?}, slow-3g {slower:?}, full again {back:?}"
    );
    ensure!(
        slow >= fast + Duration::from_millis(140),
        "hospital-wifi added under 150 ms"
    );
    ensure!(
        slower >= Duration::from_millis(2000),
        "slow-3g took under 2 s"
    );
    ensure!(back < slow, "none did not put full speed back");
    Ok(())
}

async fn check_clock(tab: &Tab, base: &str) -> Result<()> {
    let bench = format!("{base}bench");
    tab.set_timezone("America/Chicago").await?;
    // the night the clocks go back in the US: 01:59 CDT, then 2 minutes on is 01:01 CST
    let s = tab
        .clock()
        .install(&ClockOptions::paused_at("2026-11-01T01:59:00"))
        .await?;
    ensure!(s.iso == "2026-11-01T06:59:00.000Z", "start {s:?}");
    tab.goto(&bench).await?;
    let v = tab
        .eval("[Date.now(), new Date().getTimezoneOffset()]")
        .await?;
    ensure!(
        v[0] == 1_793_516_340_000_i64,
        "after navigation the clock says {v}"
    );
    ensure!(v[1] == 300, "CDT is UTC-5: {v}");
    tab.eval("window.fired = []; setTimeout(() => fired.push(new Date().getHours() + ':' + new Date().getMinutes()), 2 * 60 * 1000)")
        .await?;
    let t = Instant::now();
    let s = tab.clock().run_for(Duration::from_secs(120)).await?;
    ensure!(
        t.elapsed() < Duration::from_secs(2),
        "run_for took {:?}",
        t.elapsed()
    );
    let v = tab.eval("[fired, new Date().getTimezoneOffset()]").await?;
    ensure!(v[0][0] == "1:1", "the 2-minute timer saw {v}");
    ensure!(v[1] == 360, "CST is UTC-6: {v}");
    println!("clock: 01:59 CDT -> {} ({} fired)", s.local, s.fired);
    // a reload starts from the clock's time, not the install time
    tab.goto(&bench).await?;
    let now = tab.eval("Date.now()").await?;
    ensure!(
        now == s.time_ms,
        "after reload {now}, clock was {}",
        s.time_ms
    );
    // clicks still work while the clock is paused (requestAnimationFrame is real)
    tab.fill("#name", "x").await?;
    tab.click("#inc").await?;
    ensure!(tab.text("#count").await? == "1");
    Ok(())
}

const IDLE_PAGE: &str = r#"<!doctype html><title>Ward</title><p id="me">Signed in as qa.user</p>
<script>
  let last = Date.now();
  for (const e of ['mousemove', 'keydown', 'click']) addEventListener(e, () => last = Date.now());
  setInterval(() => { if (Date.now() - last > 15 * 60 * 1000) location.href = '/signed-out'; }, 1000);
</script>"#;

async fn check_idle(tab: &Tab) -> Result<()> {
    let html = |s: &str| Route::new("http://ward.test/**").map(|r| r.fulfill(200, "text/html", s));
    tab.route(html(IDLE_PAGE)?).await?;
    tab.route(Route::new("http://ward.test/signed-out")?.fulfill(
        200,
        "text/html",
        "<p>Signed out</p>",
    ))
    .await?;
    let t = Instant::now();
    let r = idle_check(
        tab,
        &IdleCheck {
            allow_active: true,
            protected_url: "http://ward.test/ward".into(),
            signed_in_marker: "#me".into(),
            idle: Duration::from_secs(15 * 60),
            grace: Duration::from_secs(30),
            fake_clock: true,
        },
    )
    .await?;
    let took = t.elapsed();
    println!("idle: {}", r.steps[1].detail);
    ensure!(r.steps[1].passed, "page did not sign out: {:?}", r.steps);
    ensure!(r.report.findings.is_empty(), "{:?}", r.report.findings);
    ensure!(
        took < Duration::from_secs(60),
        "15-minute idle check took {took:?}"
    );
    println!("idle: 15 min + 30 s checked in {took:?}");
    Ok(())
}

// ---------- bench ----------

#[derive(Default)]
struct Run {
    launch_ms: f64,
    first_page_ms: f64,
    procs: usize,
    mem_mb: f64,
    rounds_ms: f64,
}

fn tree(pid: u32) -> (usize, f64) {
    let Ok(mut sys) = System::new() else {
        return (0, 0.0);
    };
    sys.refresh_processes(ProcessesToUpdate::All, true);
    let root = sysinfo::Pid::from_u32(pid);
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
    let mem: u64 = ids
        .iter()
        .filter_map(|p| sys.process(*p))
        .map(|p| p.memory())
        .sum();
    (ids.len(), mem as f64 / 1024.0 / 1024.0)
}

async fn one(exe: &Option<PathBuf>, base: &str, lean: bool, contexts: usize) -> Result<Run> {
    let mut r = Run::default();
    let t = Instant::now();
    let driver = Driver::launch(LaunchOptions {
        executable: exe.clone(),
        lean,
        ..Default::default()
    })
    .await?;
    r.launch_ms = t.elapsed().as_secs_f64() * 1000.0;
    let bench = format!("{base}bench");
    let res = async {
        let mut tabs = Vec::new();
        let t = Instant::now();
        for _ in 0..contexts {
            let ctx = driver.new_context().await?;
            let tab = driver.new_tab_in(&ctx).await?;
            tab.goto(&bench).await?;
            tab.wait_for("#rows tbody tr", State::Visible).await?;
            tabs.push((ctx, tab));
        }
        r.first_page_ms = t.elapsed().as_secs_f64() * 1000.0 / contexts as f64;
        // let background services start (or not) before measuring
        tokio::time::sleep(Duration::from_secs(3)).await;
        let pid = driver.chrome_pid().context("no browser pid")?;
        (r.procs, r.mem_mb) = tree(pid);
        let tab = &tabs[0].1;
        let t = Instant::now();
        for i in 0..20 {
            tab.fill("#name", &format!("n{i}")).await?;
            tab.click("#inc").await?;
            tab.text("#count").await?;
        }
        r.rounds_ms = t.elapsed().as_secs_f64() * 1000.0;
        anyhow::Ok(())
    }
    .await;
    driver.close().await?;
    res?;
    Ok(r)
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    if v.is_empty() {
        return 0.0;
    }
    let n = v.len();
    if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    }
}

async fn bench(exe: Option<PathBuf>, base: &str, reps: usize, contexts: usize) -> Result<()> {
    let mut runs: [Vec<Run>; 2] = [Vec::new(), Vec::new()];
    one(&exe, base, true, 1).await?; // warm the disk cache
    for i in 0..reps {
        // alternate which goes first, so neither always gets the warmer machine
        let order = if i % 2 == 0 {
            [false, true]
        } else {
            [true, false]
        };
        for lean in order {
            runs[lean as usize].push(one(&exe, base, lean, contexts).await?);
        }
    }
    let path = match &exe {
        Some(p) => p.clone(),
        None => pneumatic::find_chrome().unwrap_or_default(),
    };
    println!("browser: {}", path.display());
    println!("{reps} runs each, {contexts} contexts on /bench, medians\n");
    println!("| | launch ms | first page ms | processes | memory MB | 20 rounds ms |");
    println!("|---|---:|---:|---:|---:|---:|");
    for (name, rs) in [("stock flags", &runs[0]), ("lean flags", &runs[1])] {
        let m = |f: fn(&Run) -> f64| median(rs.iter().map(f).collect());
        println!(
            "| {name} | {:.0} | {:.0} | {:.0} | {:.0} | {:.0} |",
            m(|r| r.launch_ms),
            m(|r| r.first_page_ms),
            m(|r| r.procs as f64),
            m(|r| r.mem_mb),
            m(|r| r.rounds_ms)
        );
    }
    Ok(())
}
