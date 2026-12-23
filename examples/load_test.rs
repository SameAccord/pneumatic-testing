//! Simulated users against the local fixture app (synthetic data only): spike, load, stress,
//! soak and breakpoint tests, with browser users, plain API users, or both at once.
//!
//! cargo run --release --example load_test -- [--profile spike|load|stress|soak|breakpoint]
//!     [--mode browser|api|mix] [--arrivals] [--base N] [--peak N] [--max-users N]
//!     [--browsers N] [--scale F] [--url URL] [--allow PATTERN] [--capacity N] [--work MS]
//!     [--out DIR] [--headed] [--shard I/N --start-at TIME [--machine NAME]]
//! cargo run --release --example load_test -- --merge RUN.json... [--out DIR]
//! cargo run --release --example load_test -- --serve ADDR [--capacity N] [--work MS]
//!
//! Without `--url` it starts the fixture with a limited "server" (`--capacity` API calls at
//! once, `--work` ms each), so a spike visibly slows it down and the report shows whether it
//! recovers. `--scale 0.25` shortens every stage for a quick try-out.
//!
//! - `--mode browser`: each user is an isolated browser context that signs in once with its
//!   own test account (`load.user-001`, ...), then opens the search screen and looks up a
//!   record every iteration.
//! - `--mode api`: the same with plain HTTP (http:// only; for HTTPS use an HTTP client crate
//!   in your scenario).
//! - `--mode mix`: API users make the load (following the profile) while `--browsers` real
//!   browser users (default 3) search all the way through, measuring what a person sees.
//! - `--arrivals`: count the load as iterations started per second instead of users (an open
//!   model): `--base`/`--peak` become rates, run by at most `--max-users` users; arrivals that
//!   find every user busy are dropped.
//!
//! Writes `report.html`, `report.json`, `report.md` and `junit.xml` to `--out`
//! (default `target/load_test/<profile>-<mode>[-arrivals]`). Exits 1 when a threshold fails.
//!
//! Several machines: run the same command on each with its own `--shard 1/3`, `2/3`, `3/3`,
//! the same `--start-at 2026-12-16T19:30:00Z` and the same `--url`. Each writes `run.json`
//! (and a report of its own slice) to `--out`; copy the `run.json` files together and
//! `--merge` them for the report of the whole test. `--serve 0.0.0.0:8099` runs only the
//! fixture app, for the machines to share.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use anyhow::{Context as _, Result, bail};
use pneumatic::fixture::{self, FixtureConfig};
use pneumatic::load::{
    Browsers, Group, LoadReport, LoadTest, Profile, Shard, SpikeShape, Stage, Threshold, Vu,
    merge_files, parse_start_time,
};
use pneumatic::{State, Tab};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Browser,
    Api,
    Mix,
}

impl Mode {
    fn label(self) -> &'static str {
        match self {
            Mode::Browser => "browser",
            Mode::Api => "api",
            Mode::Mix => "mix",
        }
    }
}

struct Args {
    profile: String,
    mode: Mode,
    arrivals: bool,
    base: Option<usize>,
    peak: Option<usize>,
    max_users: Option<usize>,
    browsers: usize,
    scale: f64,
    url: Option<String>,
    allow: Vec<String>,
    capacity: Option<usize>,
    work: Option<u64>,
    out: Option<PathBuf>,
    headed: bool,
    shard: Shard,
    start_at: Option<SystemTime>,
    machine: Option<String>,
    merge: Vec<PathBuf>,
    serve: Option<String>,
}

const USAGE: &str = "load_test [--profile spike|load|stress|soak|breakpoint] \
    [--mode browser|api|mix] [--arrivals] [--base N] [--peak N] [--max-users N] [--browsers N] \
    [--scale F] [--url URL] [--allow PATTERN] [--capacity N] [--work MS] [--out DIR] [--headed] \
    [--shard I/N --start-at TIME [--machine NAME]]\n\
    load_test --merge RUN.json... [--out DIR]\n\
    load_test --serve ADDR [--capacity N] [--work MS]";

fn args() -> Result<Args> {
    let mut a = Args {
        profile: "spike".into(),
        mode: Mode::Browser,
        arrivals: false,
        base: None,
        peak: None,
        max_users: None,
        browsers: 3,
        scale: 0.5,
        url: None,
        allow: Vec::new(),
        capacity: None,
        work: None,
        out: None,
        headed: false,
        shard: Shard::default(),
        start_at: None,
        machine: None,
        merge: Vec::new(),
        serve: None,
    };
    let mut it = std::env::args().skip(1).peekable();
    while let Some(x) = it.next() {
        let mut val = || it.next().with_context(|| format!("{x} needs a value"));
        match x.as_str() {
            "--profile" => a.profile = val()?,
            "--mode" => {
                a.mode = match val()?.as_str() {
                    "browser" => Mode::Browser,
                    "api" => Mode::Api,
                    "mix" => Mode::Mix,
                    m => bail!("--mode browser|api|mix, not {m}"),
                }
            }
            "--arrivals" => a.arrivals = true,
            "--base" => a.base = Some(val()?.parse()?),
            "--peak" => a.peak = Some(val()?.parse()?),
            "--max-users" => a.max_users = Some(val()?.parse()?),
            "--browsers" => a.browsers = val()?.parse()?,
            "--scale" => a.scale = val()?.parse()?,
            "--url" => a.url = Some(val()?),
            "--allow" => a.allow.push(val()?),
            "--capacity" => a.capacity = Some(val()?.parse()?),
            "--work" => a.work = Some(val()?.parse()?),
            "--out" => a.out = Some(val()?.into()),
            "--headed" => a.headed = true,
            "--shard" => a.shard = Shard::parse(&val()?)?,
            "--start-at" => a.start_at = Some(parse_start_time(&val()?)?),
            "--machine" => a.machine = Some(val()?),
            "--merge" => {
                a.merge.push(val()?.into());
                // every following argument that is not a flag is another run file
                while let Some(f) = it.peek().filter(|f| !f.starts_with("--")) {
                    a.merge.push(f.into());
                    it.next();
                }
            }
            "--serve" => a.serve = Some(val()?),
            "-h" | "--help" => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            _ => bail!("unknown argument {x} (try --help)"),
        }
    }
    if !a.shard.is_whole() && a.start_at.is_none() {
        bail!("--shard needs --start-at: every machine must start at the same time");
    }
    Ok(a)
}

fn secs(s: f64, scale: f64) -> Duration {
    Duration::from_secs_f64(s * scale)
}

#[tokio::main]
async fn main() -> Result<()> {
    let a = args()?;
    if !a.merge.is_empty() {
        let report = merge_files(&a.merge)?;
        let out = a
            .out
            .clone()
            .unwrap_or_else(|| PathBuf::from("target/load_test/merged"));
        return finish(&report, &out);
    }
    if let Some(addr) = &a.serve {
        // only the app under test, for several machines to share
        let cfg = FixtureConfig {
            capacity: Some(a.capacity.unwrap_or(4)),
            work: Duration::from_millis(a.work.unwrap_or(40)),
            ..Default::default()
        };
        let (addr, _task) = fixture::serve_with(addr, cfg).await?;
        println!("fixture app on http://{addr} (Ctrl-C to stop)");
        tokio::signal::ctrl_c().await?;
        return Ok(());
    }
    // the group that follows the profile: browsers in browser mode, API users otherwise
    let main_is_browser = a.mode == Mode::Browser;

    // the app under test: the fixture with a deliberately small "server", unless --url
    let (base_url, _fixture) = match &a.url {
        Some(u) => (u.trim_end_matches('/').to_string(), None),
        None => {
            let cfg = FixtureConfig {
                // browser users make few calls each, so the fixture needs to be smaller
                capacity: Some(a.capacity.unwrap_or(if main_is_browser { 1 } else { 4 })),
                work: Duration::from_millis(a.work.unwrap_or(if main_is_browser {
                    120
                } else {
                    40
                })),
                ..Default::default()
            };
            let (addr, task) = fixture::serve_with("127.0.0.1:0", cfg).await?;
            (format!("http://{addr}"), Some(task))
        }
    };

    // users, or iterations per second with --arrivals
    let (base, peak, max_users) = match (main_is_browser, a.arrivals) {
        (true, false) => (3, 24, 0),
        (true, true) => (1, 6, 30),
        (false, false) => (10, 150, 0),
        (false, true) => (20, 150, 300),
    };
    let base = a.base.unwrap_or(base);
    let peak = a.peak.unwrap_or(peak);
    let max_users = a.max_users.unwrap_or(max_users);
    let sc = a.scale;
    let mut profile = match a.profile.as_str() {
        "spike" => Profile::spike_shaped(base, peak, SpikeShape::default().scaled(sc)),
        "load" => Profile::load(peak, secs(60.0, sc), secs(120.0, sc), secs(30.0, sc)),
        "stress" => {
            let steps = 4;
            let step = (peak.saturating_sub(base) / steps).max(1);
            Profile::stress(base, step, steps, secs(60.0, sc))
        }
        "soak" => Profile::soak(base.max(peak / 3), secs(1800.0, sc)),
        "breakpoint" => Profile::breakpoint(peak * 2, secs(240.0, sc)),
        p => bail!("--profile spike|load|stress|soak|breakpoint, not {p}"),
    };
    if a.arrivals {
        profile = profile.arrivals(max_users);
    }

    let mut test = LoadTest::new(
        &format!("record search ({}, {})", a.profile, a.mode.label()),
        &base_url,
        profile.clone(),
    );
    for p in &a.allow {
        test = test.allow_origin(p)?;
    }
    test = test.shard(a.shard);
    if let Some(at) = a.start_at {
        test = test.start_at(at);
    }
    if let Some(m) = &a.machine {
        test.machine = m.clone();
    }
    test = if main_is_browser {
        test.think(Duration::from_millis(500), Duration::from_millis(1500))
    } else {
        test.think(Duration::from_millis(200), Duration::from_millis(600))
    };

    // what "fast enough" means for the search
    let browser_p95 = Duration::from_millis(2500);
    let api_p95 = Duration::from_millis(400);
    test = match a.mode {
        Mode::Browser => test.threshold(Threshold::p95("search", browser_p95)),
        Mode::Api => test.threshold(Threshold::p95("search", api_p95)),
        Mode::Mix => test
            .threshold(Threshold::p95("browser/search", browser_p95))
            .threshold(Threshold::p95("api/search", api_p95)),
    };
    if a.profile == "breakpoint" {
        test = test.threshold(Threshold::capacity(base));
        if a.arrivals {
            test = test.threshold(Threshold::dropped(0.05));
        }
    } else {
        test = test.threshold(Threshold::error_rate(0.01));
        if a.arrivals {
            test = test.threshold(Threshold::dropped(0.01));
        }
    }
    if a.profile == "spike" {
        test = test.threshold(Threshold::recovers(1.5));
    }

    let mut browsers = Browsers::default();
    browsers.launch.headless = !a.headed;
    browsers.users_per_browser = 12;
    let sessions: Sessions = Arc::default();
    let browser_group = |name: &str| {
        let base_url: Arc<str> = Arc::from(base_url.as_str());
        Group::browser(name, browsers.clone(), move |vu| {
            browser_iteration(vu, base_url.clone())
        })
    };
    let api_group = |name: &str| -> Result<Group> {
        let addr: Arc<str> = Arc::from(
            base_url
                .strip_prefix("http://")
                .context("API users speak plain http:// only")?,
        );
        let sessions = sessions.clone();
        Ok(Group::plain(name, move |vu| {
            api_iteration(vu, addr.clone(), sessions.clone())
        }))
    };
    let groups = match a.mode {
        Mode::Browser => vec![browser_group("users")],
        Mode::Api => vec![api_group("users")?],
        Mode::Mix => {
            // a steady handful of browsers over the same stages, so the report shows what a
            // person saw in the baseline, at the peak and in recovery
            let steady = Profile::custom(
                profile
                    .stages
                    .iter()
                    .map(|s| Stage::new(&s.name, s.duration, a.browsers))
                    .collect(),
            );
            vec![
                api_group("api")?,
                browser_group("browser")
                    .profile(steady)
                    .think(Duration::from_millis(500), Duration::from_millis(1500)),
            ]
        }
    };
    let run = test.run_mix_raw(groups).await?;

    let out = a.out.unwrap_or_else(|| {
        let mut p = PathBuf::from(format!(
            "target/load_test/{}-{}{}",
            a.profile,
            a.mode.label(),
            if a.arrivals { "-arrivals" } else { "" }
        ));
        if !a.shard.is_whole() {
            p.push(format!("shard-{}", a.shard.index));
        }
        p
    });
    run.write(out.join("run.json"))?;
    if !a.shard.is_whole() {
        println!(
            "raw results for the merge: {}",
            out.join("run.json").display()
        );
    }
    finish(&run.report(), &out)
}

fn finish(report: &LoadReport, out: &std::path::Path) -> Result<()> {
    report.write_html(out.join("report.html"))?;
    report.write_json(out.join("report.json"))?;
    report.write_markdown(out.join("report.md"))?;
    report.write_junit(out.join("junit.xml"))?;
    println!("{}", report.markdown());
    println!("report: {}", out.join("report.html").display());
    if !report.passed() {
        std::process::exit(1);
    }
    Ok(())
}

/// Each API user's session cookie, by user id.
type Sessions = Arc<Mutex<HashMap<usize, String>>>;

fn record_for(n: usize) -> (&'static str, &'static str) {
    let r = fixture::RECORDS[n % fixture::RECORDS.len()];
    (r.0, r.1)
}

/// A browser user: sign in on the first iteration, then open the app and search a record.
async fn browser_iteration(vu: Vu, base_url: Arc<str>) -> Result<()> {
    let tab = vu.tab()?;
    if vu.iteration() == 1 {
        let user = vu.user_name("load.user");
        vu.step("sign in", sign_in(tab, &base_url, &user)).await?;
    }
    vu.step("open app", async {
        tab.goto(&format!("{base_url}/app")).await?;
        tab.wait_for("#record", State::Visible).await?;
        Ok(())
    })
    .await?;
    let (id, want) = record_for(vu.id() + vu.iteration() as usize);
    vu.step("search", async {
        // the overlay covers the button for a moment: click waits for it
        tab.fill("#record", id).await?;
        tab.click("#go").await?;
        let shown = tab.text("#result .name").await?;
        if shown != want {
            bail!("{id}: page shows {shown:?}, expected {want:?}");
        }
        Ok(())
    })
    .await
}

async fn sign_in(tab: &Tab, base: &str, user: &str) -> Result<()> {
    tab.goto(base).await?;
    // the form renders late, like a Blazor component; fill waits for it
    tab.fill("#username", user).await?;
    tab.fill("#password", "fixture-password").await?;
    tab.click("#signin").await?;
    tab.wait_for("#record", State::Visible).await?;
    Ok(())
}

/// An API user: the same flow as plain HTTP calls.
async fn api_iteration(vu: Vu, addr: Arc<str>, sessions: Sessions) -> Result<()> {
    let known = sessions.lock().unwrap().get(&vu.id()).cloned();
    let sid = match known {
        Some(s) => s,
        None => {
            let user = vu.user_name("load.user");
            let body = format!("username={user}");
            let r = vu
                .step("sign in", http(&addr, "POST", "/api/login", "", &body))
                .await?;
            let sid = r
                .head
                .split("sid=")
                .nth(1)
                .and_then(|s| s.split(';').next())
                .context("no session cookie from /api/login")?
                .to_string();
            sessions.lock().unwrap().insert(vu.id(), sid.clone());
            sid
        }
    };
    vu.step("open app", async {
        let r = http(&addr, "GET", "/app", &sid, "").await?;
        if r.status != 200 {
            bail!("/app answered {}", r.status);
        }
        Ok(())
    })
    .await?;
    let (id, want) = record_for(vu.id() + vu.iteration() as usize);
    vu.step("search", async {
        let r = http(&addr, "GET", &format!("/api/record?id={id}"), &sid, "").await?;
        if r.status != 200 || !r.body.contains(want) {
            bail!("/api/record?id={id} answered {}", r.status);
        }
        Ok(())
    })
    .await
}

struct Http {
    status: u16,
    head: String,
    body: String,
}

/// Just enough HTTP/1.1 for the fixture (it closes every connection).
async fn http(addr: &str, method: &str, path: &str, sid: &str, body: &str) -> Result<Http> {
    let mut s = tokio::net::TcpStream::connect(addr).await?;
    let cookie = if sid.is_empty() {
        String::new()
    } else {
        format!("Cookie: sid={sid}\r\n")
    };
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\n{cookie}Content-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    s.write_all(req.as_bytes()).await?;
    let mut buf = Vec::new();
    s.read_to_end(&mut buf).await?;
    let text = String::from_utf8_lossy(&buf);
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    Ok(Http {
        status,
        head: head.to_string(),
        body: body.to_string(),
    })
}
