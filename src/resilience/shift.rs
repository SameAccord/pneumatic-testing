//! A whole shift with the app open: one browser session for 12 hours or more, with the page's
//! clock sped up, watching what grows.
//!
//! This is not a load test. A load test asks how the server copes with many users; this asks
//! what happens to one nurse's screen that stays open from 19:00 to 07:00: does the tab's
//! memory climb, do DOM nodes or event listeners pile up, does the data keep refreshing, does
//! the live connection keep dropping, and do server-side Blazor circuits leak?
//!
//! ```json
//! "shift": {
//!   "hours": 12, "speed": 60, "sample_every": "15m",
//!   "actions": [ { "every": "20m", "click": "#refresh" }, { "every": "2h", "goto": "/board" } ],
//!   "limits": { "heap_growth_mb": 50, "dom_growth": 5000, "browser_growth_mb": 300 },
//!   "server": { "metrics_url": "http://web01.lab:9464/metrics",
//!               "metrics": ["aspnetcore_components_circuit_active_circuits"], "max_growth": { "aspnetcore_components_circuit_active_circuits": 1 } }
//! }
//! ```
//!
//! `speed: 60` runs the page's timers (polling, idle logout, clocks on screen) 60 times faster
//! with the fake clock ([`crate::clock`]): 12 hours in 12 minutes. **Only the page's time
//! moves.** The server's timers, its session and authentication timeouts, and the Blazor
//! circuit's own heartbeat (kept on real time so it does not drop) run at real speed. For
//! server-side growth (circuit memory, a cache that never empties, a token that expires after
//! 8 hours) run once with `speed: 1` overnight; the report says which kind of run it was.
//!
//! Readings: the probe (fresh / error shown / stale), the tab's JavaScript heap after a
//! garbage collection, DOM nodes, event listeners and documents (DevTools `Performance`
//! metrics), the browser's memory (all its processes), and optionally server metrics in
//! Prometheus text (`metrics_url`, such as OpenTelemetry's Prometheus exporter, which carries
//! ASP.NET Core's `aspnetcore.components.circuit.active` as
//! `aspnetcore_components_circuit_active_circuits`) and the memory of a server process on this
//! machine (`process`, such as `w3wp` when the app runs here).
//!
//! Growth is the slope of a straight line fitted through the readings after the first tenth
//! of the shift (start-up and the first data load are left out), times the length of the
//! shift: a single spike does not count as a leak, a steady climb does.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, bail};
use serde::{Deserialize, Serialize};

use super::probe::{Probe, State, Tracker};
use super::report::Outcome;
use super::{Drill, Reader, RunOptions};
use crate::dbcheck::{Dur, fmt_duration};
use crate::tab::Tab;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShiftSpec {
    /// Page time to cover (default 12).
    #[serde(default = "d_hours")]
    pub hours: f64,
    /// Page seconds per real second (default 60; 1 is real time, no fake clock).
    #[serde(default = "d_speed")]
    pub speed: f64,
    /// Where the page clock starts (`2026-12-16T19:00:00`, local to the page); default now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<String>,
    /// Page time between readings (default 15m).
    #[serde(default = "d_sample")]
    pub sample_every: Dur,
    /// Real time per clock step (default 1s).
    #[serde(default = "d_tick")]
    pub tick: Dur,
    /// What the user does now and then.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<ShiftAction>,
    #[serde(default)]
    pub limits: ShiftLimits,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<ServerWatch>,
    /// A probe for the shift only (default: the drill's).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probe: Option<Probe>,
}

fn d_hours() -> f64 {
    12.0
}
fn d_speed() -> f64 {
    60.0
}
fn d_sample() -> Dur {
    Dur(Duration::from_secs(15 * 60))
}
fn d_tick() -> Dur {
    Dur(Duration::from_secs(1))
}

/// Something the user does every `every` of page time: one of `click`, `goto`, `reload`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShiftAction {
    pub every: Dur,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub click: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goto: Option<String>,
    #[serde(default)]
    pub reload: bool,
}

/// What the shift may not exceed. Growth is over the whole shift (see the module docs).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShiftLimits {
    /// JavaScript heap growth, MB (default 50)
    #[serde(default = "d_heap")]
    pub heap_growth_mb: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_heap_mb: Option<f64>,
    /// DOM node growth (default 5000)
    #[serde(default = "d_dom")]
    pub dom_growth: f64,
    /// event listener growth (default 2000)
    #[serde(default = "d_listeners")]
    pub listener_growth: f64,
    /// browser memory growth, all processes, MB (default 300)
    #[serde(default = "d_browser")]
    pub browser_growth_mb: f64,
    /// live-connection drops allowed (default: no limit, only reported)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_reconnects: Option<u32>,
    /// readings with stale data or a blank page and no error (default 0)
    #[serde(default)]
    pub max_silent: u32,
}

fn d_heap() -> f64 {
    50.0
}
fn d_dom() -> f64 {
    5000.0
}
fn d_listeners() -> f64 {
    2000.0
}
fn d_browser() -> f64 {
    300.0
}

impl Default for ShiftLimits {
    fn default() -> Self {
        Self {
            heap_growth_mb: d_heap(),
            max_heap_mb: None,
            dom_growth: d_dom(),
            listener_growth: d_listeners(),
            browser_growth_mb: d_browser(),
            max_reconnects: None,
            max_silent: 0,
        }
    }
}

/// Server-side readings.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerWatch {
    /// Prometheus text endpoint (http only)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metrics_url: Option<String>,
    /// metric names to read (summed over their labels)
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub metrics: Vec<String>,
    /// largest growth allowed per metric over the shift
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub max_growth: BTreeMap<String, f64>,
    /// a process on this machine to watch (`w3wp`, `dotnet`): memory summed over every
    /// process whose name starts with it
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process: Option<String>,
    /// largest growth allowed for that process, MB
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_growth_mb: Option<f64>,
}

impl ShiftSpec {
    pub fn validate(&self) -> Result<()> {
        if !(self.hours > 0.0 && self.hours <= 24.0 * 14.0) {
            bail!("shift.hours must be above 0 and at most two weeks");
        }
        if !(1.0..=3600.0).contains(&self.speed) {
            bail!("shift.speed must be between 1 (real time) and 3600");
        }
        if self.sample_every.0 < Duration::from_secs(1) || self.tick.0 < Duration::from_millis(100)
        {
            bail!("shift.sample_every must be at least 1s and shift.tick at least 100ms");
        }
        for a in &self.actions {
            let n = [a.click.is_some(), a.goto.is_some(), a.reload]
                .iter()
                .filter(|b| **b)
                .count();
            if n != 1 || a.every.0.is_zero() {
                bail!("a shift action needs `every` and exactly one of click, goto, reload");
            }
        }
        if let Some(s) = &self.server
            && let Some(u) = &s.metrics_url
            && !u.starts_with("http://")
        {
            bail!("shift.server.metrics_url must be http:// (got {u})");
        }
        if let Some(p) = &self.probe {
            p.validate()?;
        }
        Ok(())
    }

    pub fn real_duration(&self) -> Duration {
        Duration::from_secs_f64(self.hours * 3600.0 / self.speed)
    }
}

/// One reading during the shift.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ShiftSample {
    /// page hours since the start
    pub page_h: f64,
    pub real_s: f64,
    pub heap_mb: f64,
    pub dom_nodes: f64,
    pub listeners: f64,
    pub documents: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser_mb: Option<f64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub server: BTreeMap<String, f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_process_mb: Option<f64>,
    pub state: Option<State>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
    pub closes: u32,
}

/// One measure across the shift.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Trend {
    pub name: String,
    pub unit: String,
    pub first: f64,
    pub last: f64,
    pub max: f64,
    /// fitted growth over the shift
    pub growth: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShiftReport {
    pub outcome: Outcome,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failures: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    pub page_hours: f64,
    pub real_s: f64,
    /// page seconds per real second actually reached
    pub speed: f64,
    pub trends: Vec<Trend>,
    pub reconnects: u32,
    pub fresh: usize,
    pub flagged: usize,
    pub silent: usize,
    pub unknown: usize,
    pub samples: Vec<ShiftSample>,
}

/// Least-squares slope of y over x.
pub fn slope(points: &[(f64, f64)]) -> f64 {
    let n = points.len() as f64;
    if n < 2.0 {
        return 0.0;
    }
    let mx = points.iter().map(|p| p.0).sum::<f64>() / n;
    let my = points.iter().map(|p| p.1).sum::<f64>() / n;
    let sxx: f64 = points.iter().map(|p| (p.0 - mx).powi(2)).sum();
    if sxx == 0.0 {
        return 0.0;
    }
    points.iter().map(|p| (p.0 - mx) * (p.1 - my)).sum::<f64>() / sxx
}

/// The trend of one measure over the readings after the warm-up (the first tenth of the
/// shift, at least one reading).
pub fn trend(
    name: &str,
    unit: &str,
    samples: &[ShiftSample],
    get: impl Fn(&ShiftSample) -> Option<f64>,
    limit: Option<f64>,
) -> Option<Trend> {
    let all: Vec<(f64, f64)> = samples
        .iter()
        .filter_map(|s| get(s).map(|v| (s.page_h, v)))
        .collect();
    if all.len() < 2 {
        return None;
    }
    let end = all.last().unwrap().0;
    let warm = (end * 0.1).max(all[0].0);
    let mut pts: Vec<(f64, f64)> = all.iter().copied().filter(|p| p.0 > warm).collect();
    if pts.len() < 2 {
        pts = all[1..].to_vec();
    }
    let span = pts.last().unwrap().0 - pts[0].0;
    let growth = if pts.len() >= 2 {
        slope(&pts) * span
    } else {
        0.0
    };
    Some(Trend {
        name: name.to_string(),
        unit: unit.to_string(),
        first: pts[0].1,
        last: all.last().unwrap().1,
        max: all.iter().map(|p| p.1).fold(f64::MIN, f64::max),
        growth: (growth * 10.0).round() / 10.0,
        limit,
    })
}

/// Sum each wanted metric over its labels in Prometheus text.
pub fn prometheus_values(text: &str, wanted: &[String]) -> BTreeMap<String, f64> {
    let mut out = BTreeMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let name_end = line.find(['{', ' ']).unwrap_or(line.len());
        let name = &line[..name_end];
        if !wanted.iter().any(|w| w == name) {
            continue;
        }
        let rest = match line[name_end..].strip_prefix('{') {
            Some(r) => r.split_once('}').map(|x| x.1).unwrap_or(""),
            None => &line[name_end..],
        };
        if let Some(v) = rest
            .split_whitespace()
            .next()
            .and_then(|v| v.parse::<f64>().ok())
        {
            *out.entry(name.to_string()).or_insert(0.0) += v;
        }
    }
    out
}

/// Plain HTTP GET of a small text resource.
async fn http_get(url: &str) -> Result<String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let u = url::Url::parse(url)?;
    let host = u.host_str().ok_or_else(|| anyhow!("no host in {url}"))?;
    let port = u.port_or_known_default().unwrap_or(80);
    let mut path = u.path().to_string();
    if let Some(q) = u.query() {
        path = format!("{path}?{q}");
    }
    let mut s = tokio::net::TcpStream::connect((host.trim_matches(['[', ']']), port)).await?;
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: {host}:{port}\r\nAccept: text/plain\r\nConnection: close\r\n\r\n"
    );
    s.write_all(req.as_bytes()).await?;
    let mut buf = Vec::new();
    s.take(8 * 1024 * 1024).read_to_end(&mut buf).await?;
    let split = buf.windows(4).position(|w| w == b"\r\n\r\n");
    let (head, body) = split.map_or((&buf[..], &[][..]), |i| (&buf[..i], &buf[i + 4..]));
    let head = String::from_utf8_lossy(head);
    let status = head.split_whitespace().nth(1).unwrap_or("");
    if status != "200" {
        bail!("{url}: HTTP {status}");
    }
    if head.lines().any(|l| {
        l.to_ascii_lowercase()
            .starts_with("transfer-encoding: chunked")
    }) {
        return Ok(dechunk(body));
    }
    Ok(String::from_utf8_lossy(body).into_owned())
}

/// Works on bytes: a chunk may end in the middle of a character.
fn dechunk(body: &[u8]) -> String {
    let mut out = Vec::new();
    let mut rest = body;
    while let Some(end) = rest.windows(2).position(|w| w == b"\r\n") {
        let size = String::from_utf8_lossy(&rest[..end]);
        let n = usize::from_str_radix(size.split(';').next().unwrap_or("").trim(), 16).unwrap_or(0);
        let after = &rest[end + 2..];
        let Some(chunk) = after.get(..n).filter(|c| !c.is_empty()) else {
            break;
        };
        out.extend_from_slice(chunk);
        rest = &after[n..];
        rest = rest.strip_prefix(b"\r\n").unwrap_or(rest);
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// DevTools performance metrics after a garbage collection: heap MB, DOM nodes, listeners,
/// documents.
async fn page_metrics(tab: &Tab) -> Result<(f64, f64, f64, f64)> {
    use chromiumoxide::cdp::browser_protocol::performance::GetMetricsParams;
    use chromiumoxide::cdp::js_protocol::heap_profiler::CollectGarbageParams;
    let _ = tab.page().execute(CollectGarbageParams::default()).await;
    let m = tab.page().execute(GetMetricsParams::default()).await?;
    let get = |n: &str| {
        m.result
            .metrics
            .iter()
            .find(|x| x.name == n)
            .map_or(0.0, |x| x.value)
    };
    Ok((
        get("JSHeapUsedSize") / 1_048_576.0,
        get("Nodes"),
        get("JSEventListeners"),
        get("Documents"),
    ))
}

/// Memory of every process on this machine whose name starts with `prefix`, MB.
fn process_mb(prefix: &str) -> Option<f64> {
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System};
    let mut sys = System::new().ok()?;
    sys.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing().with_memory(),
    );
    let p = prefix.to_ascii_lowercase();
    let mut total = 0u64;
    let mut found = false;
    for proc_ in sys.processes().values() {
        if proc_
            .name()
            .to_string_lossy()
            .to_ascii_lowercase()
            .starts_with(&p)
        {
            total += proc_.memory();
            found = true;
        }
    }
    found.then(|| total as f64 / 1_048_576.0)
}

/// Run the shift in its own browser session.
pub async fn run(drill: &Drill, spec: &ShiftSpec, opts: &RunOptions) -> Result<ShiftReport> {
    spec.validate()?;
    let (driver, tab) = super::open_session(drill, opts).await?;
    let r = run_in(drill, spec, &driver, &tab).await;
    let _ = driver.close().await;
    r
}

/// Run the shift on a tab that already shows the app.
pub async fn run_in(
    drill: &Drill,
    spec: &ShiftSpec,
    driver: &crate::Driver,
    tab: &Tab,
) -> Result<ShiftReport> {
    use chromiumoxide::cdp::browser_protocol::performance::EnableParams;
    tab.page()
        .execute(EnableParams::default())
        .await
        .context("Performance.enable")?;
    let probe = spec.probe.as_ref().unwrap_or(&drill.probe);
    let reader = Reader::new(drill, probe, tab)?;
    let base = url::Url::parse(&drill.app)?;
    let start_path = tab
        .url()
        .await
        .ok()
        .and_then(|u| url::Url::parse(&u).ok())
        .map(|u| u.path().to_string());

    let fake = spec.speed > 1.0;
    if fake {
        let time = match &spec.start {
            Some(t) => crate::clock::ClockTime::Text(t.clone()),
            None => std::time::SystemTime::now().into(),
        };
        tab.clock()
            .install(&crate::clock::ClockOptions::paused_at(time))
            .await
            .context("installing the fake clock")?;
    }

    let total = Duration::from_secs_f64(spec.hours * 3600.0);
    let step = Duration::from_secs_f64(spec.tick.0.as_secs_f64() * spec.speed);
    let real_start = Instant::now();
    let mut page = Duration::ZERO;
    let mut next_sample = Duration::ZERO;
    let mut next_action: Vec<Duration> = spec.actions.iter().map(|a| a.every.0).collect();
    let mut tracker = Tracker::default();
    let mut samples = Vec::new();
    let mut notes = Vec::new();
    let mut readings = Vec::new();

    loop {
        if super::stop_requested() {
            anyhow::bail!("the drill was asked to stop");
        }
        if page >= next_sample || page >= total {
            let s = reader.sample(real_start, &mut tracker).await;
            let mut row = ShiftSample {
                page_h: (page.as_secs_f64() / 3600.0 * 1000.0).round() / 1000.0,
                real_s: (real_start.elapsed().as_secs_f64() * 10.0).round() / 10.0,
                state: Some(s.state),
                closes: s.blazor.map_or(0, |b| b.closes),
                note: if s.state == State::Fresh {
                    String::new()
                } else {
                    super::report::describe_sample(&s)
                },
                ..ShiftSample::default()
            };
            match page_metrics(tab).await {
                Ok((h, n, l, d)) => {
                    row.heap_mb = (h * 10.0).round() / 10.0;
                    row.dom_nodes = n;
                    row.listeners = l;
                    row.documents = d;
                }
                Err(e) => row.note = format!("metrics: {e}"),
            }
            if let Ok(u) = crate::watchdog::usage_now(driver.chrome_pid()) {
                row.browser_mb = Some((u.browser_mb * 10.0).round() / 10.0);
            }
            if let Some(sv) = &spec.server {
                if let Some(url) = &sv.metrics_url {
                    match tokio::time::timeout(Duration::from_secs(10), http_get(url)).await {
                        Ok(Ok(t)) => row.server = prometheus_values(&t, &sv.metrics),
                        Ok(Err(e)) => row.note = format!("server metrics: {e}"),
                        Err(_) => row.note = "server metrics: timed out".into(),
                    }
                }
                if let Some(p) = &sv.process {
                    row.server_process_mb = process_mb(p).map(|m| (m * 10.0).round() / 10.0);
                }
            }
            tracing::info!(
                "shift {:.2} h: {:?}, heap {} MB, {} nodes",
                row.page_h,
                s.state,
                row.heap_mb,
                row.dom_nodes
            );
            readings.push(s);
            samples.push(row);
            next_sample += spec.sample_every.0;
        }
        if page >= total {
            break;
        }

        for (i, a) in spec.actions.iter().enumerate() {
            if page >= next_action[i] {
                next_action[i] += a.every.0;
                let r = if let Some(sel) = &a.click {
                    tokio::time::timeout(reader.limit, tab.click(sel))
                        .await
                        .map_err(|_| anyhow!("timed out"))
                        .and_then(|r| r)
                } else if let Some(u) = &a.goto {
                    match base.join(u) {
                        Ok(u) => tokio::time::timeout(reader.limit, tab.goto(u.as_str()))
                            .await
                            .map_err(|_| anyhow!("timed out"))
                            .and_then(|r| r),
                        Err(e) => Err(e.into()),
                    }
                } else {
                    tokio::time::timeout(reader.limit, tab.reload())
                        .await
                        .map_err(|_| anyhow!("timed out"))
                        .and_then(|r| r)
                };
                if let Err(e) = r
                    && notes.len() < 20
                {
                    notes.push(format!(
                        "at {:.2} h a scheduled action failed: {e}",
                        page.as_secs_f64() / 3600.0
                    ));
                }
            }
        }

        // never step past the next reading or action, so none is skipped when a step is
        // longer than `sample_every`
        let next_event = next_action
            .iter()
            .copied()
            .chain([next_sample, total])
            .filter(|t| *t > page)
            .min()
            .unwrap_or(total);
        let this = step.min(next_event - page);
        if fake {
            let t = Instant::now();
            tab.clock()
                .run_for(this)
                .await
                .context("moving the page clock")?;
            // keep roughly to `speed`: a shorter step gets a shorter real pause, and run_for
            // may itself take a while on a busy page
            let share = spec.tick.0.mul_f64(this.as_secs_f64() / step.as_secs_f64());
            tokio::time::sleep(share.saturating_sub(t.elapsed())).await;
        } else {
            tokio::time::sleep(this).await;
        }
        page += this;
    }

    let real_s = real_start.elapsed().as_secs_f64();
    if let (Some(start), Ok(now)) = (&start_path, tab.url().await)
        && let Ok(u) = url::Url::parse(&now)
        && u.path() != start
    {
        notes.push(format!(
            "the page ended the shift at {} (it started at {start}): signed out?",
            u.path()
        ));
    }
    if fake {
        notes.push(format!(
            "page time ran {:.0}x faster than real time; server-side timers, sessions and memory only saw {} of real time (run with speed 1 for those)",
            spec.speed,
            fmt_duration(Duration::from_secs_f64(real_s))
        ));
    }
    Ok(judge(spec, samples, &readings, notes, real_s))
}

/// Pass or fail the shift from its readings.
pub fn judge(
    spec: &ShiftSpec,
    samples: Vec<ShiftSample>,
    readings: &[super::probe::Sample],
    notes: Vec<String>,
    real_s: f64,
) -> ShiftReport {
    let l = &spec.limits;
    let mut trends = Vec::new();
    let mut failures = Vec::new();
    let mut check = |t: Option<Trend>, fail_on_growth: bool| {
        if let Some(t) = t {
            if fail_on_growth
                && let Some(lim) = t.limit
                && t.growth > lim
            {
                failures.push(format!(
                    "{} grew by {:.1} {} over the shift (limit {lim})",
                    t.name, t.growth, t.unit
                ));
            }
            trends.push(t);
        }
    };
    check(
        trend(
            "JS heap",
            "MB",
            &samples,
            |s| Some(s.heap_mb),
            Some(l.heap_growth_mb),
        ),
        true,
    );
    check(
        trend(
            "DOM nodes",
            "nodes",
            &samples,
            |s| Some(s.dom_nodes),
            Some(l.dom_growth),
        ),
        true,
    );
    check(
        trend(
            "event listeners",
            "listeners",
            &samples,
            |s| Some(s.listeners),
            Some(l.listener_growth),
        ),
        true,
    );
    check(
        trend(
            "browser memory",
            "MB",
            &samples,
            |s| s.browser_mb,
            Some(l.browser_growth_mb),
        ),
        true,
    );
    if let Some(sv) = &spec.server {
        for m in &sv.metrics {
            check(
                trend(
                    m,
                    "",
                    &samples,
                    |s| s.server.get(m).copied(),
                    sv.max_growth.get(m).copied(),
                ),
                true,
            );
        }
        if let Some(p) = &sv.process {
            check(
                trend(
                    &format!("{p} memory"),
                    "MB",
                    &samples,
                    |s| s.server_process_mb,
                    sv.process_growth_mb,
                ),
                true,
            );
        }
    }
    if let Some(max) = l.max_heap_mb
        && let Some(peak) = samples.iter().map(|s| s.heap_mb).reduce(f64::max)
        && peak > max
    {
        failures.push(format!("JS heap reached {peak:.1} MB (limit {max})"));
    }

    let count = |st: State| readings.iter().filter(|s| s.state == st).count();
    let (fresh, flagged, unknown) = (
        count(State::Fresh),
        count(State::Flagged),
        count(State::Unknown),
    );
    let silent = readings
        .iter()
        .filter(|s| s.state.is_silent_problem())
        .count();
    if silent > l.max_silent as usize {
        let first = readings
            .iter()
            .zip(&samples)
            .find(|(s, _)| s.state.is_silent_problem());
        failures.push(format!(
            "{silent} reading(s) showed stale data or a blank page with no error{}",
            first
                .map(|(s, row)| format!(
                    " (first at {:.2} h: {})",
                    row.page_h,
                    super::report::describe_sample(s)
                ))
                .unwrap_or_default()
        ));
    }
    if let Some(last) = readings.last()
        && last.state != State::Fresh
    {
        failures.push(format!(
            "the shift ended with the page not fresh: {}",
            super::report::describe_sample(last)
        ));
    }
    let reconnects = match (samples.first(), samples.last()) {
        (Some(a), Some(b)) => b.closes.saturating_sub(a.closes),
        _ => 0,
    };
    if let Some(m) = l.max_reconnects
        && reconnects > m
    {
        failures.push(format!(
            "the live connection dropped {reconnects} time(s) (limit {m})"
        ));
    }

    let page_hours = samples.last().map_or(0.0, |s| s.page_h);
    let outcome = if failures.is_empty() {
        Outcome::Passed
    } else {
        Outcome::Failed
    };
    let summary = if let Some(f) = failures.first() {
        f.clone()
    } else {
        let heap = trends
            .iter()
            .find(|t| t.name == "JS heap")
            .map(|t| format!(", JS heap {:+.1} MB", t.growth))
            .unwrap_or_default();
        format!(
            "{page_hours:.1} h of page time held up: {fresh} fresh reading(s), {flagged} with an error shown{heap}"
        )
    };
    ShiftReport {
        outcome,
        summary,
        failures,
        notes,
        page_hours,
        real_s: (real_s * 10.0).round() / 10.0,
        speed: if real_s > 0.0 {
            ((page_hours * 3600.0 / real_s) * 10.0).round() / 10.0
        } else {
            0.0
        },
        trends,
        reconnects,
        fresh,
        flagged,
        silent,
        unknown,
        samples,
    }
}

impl ShiftReport {
    pub fn markdown(&self) -> String {
        let mut m = String::new();
        let _ = writeln!(m, "## A whole shift\n");
        let _ = writeln!(
            m,
            "**{}**: {}  \n{:.1} h of page time in {} ({:.0}x). Readings: {} fresh, {} error shown, {} stale or blank with no error, {} no answer. Live connection drops: {}.\n",
            self.outcome.label(),
            self.summary,
            self.page_hours,
            fmt_duration(Duration::from_secs_f64(self.real_s)),
            self.speed,
            self.fresh,
            self.flagged,
            self.silent,
            self.unknown,
            self.reconnects
        );
        if !self.trends.is_empty() {
            let _ = writeln!(
                m,
                "| Measure | Start | End | Peak | Growth over the shift | Limit |"
            );
            let _ = writeln!(m, "|---|---:|---:|---:|---:|---:|");
            for t in &self.trends {
                let _ = writeln!(
                    m,
                    "| {} | {:.1} | {:.1} | {:.1} | {:+.1} {} | {} |",
                    t.name,
                    t.first,
                    t.last,
                    t.max,
                    t.growth,
                    t.unit,
                    t.limit
                        .map(|l| format!("{l}"))
                        .unwrap_or_else(|| "-".into())
                );
            }
            m.push('\n');
        }
        for f in self.failures.iter().skip(1) {
            let _ = writeln!(m, "- also: {f}");
        }
        for n in &self.notes {
            let _ = writeln!(m, "- {n}");
        }
        let odd: Vec<&ShiftSample> = self.samples.iter().filter(|s| !s.note.is_empty()).collect();
        if !odd.is_empty() {
            let _ = writeln!(m, "\nReadings that were not fresh:\n");
            for s in odd.iter().take(20) {
                let _ = writeln!(m, "- {:.2} h: {}", s.page_h, s.note);
            }
            if odd.len() > 20 {
                let _ = writeln!(m, "- ... and {} more (see shift.csv)", odd.len() - 20);
            }
        }
        m
    }

    /// Every reading, for a spreadsheet chart.
    pub fn csv(&self) -> String {
        let mut keys: Vec<&String> = self.samples.iter().flat_map(|s| s.server.keys()).collect();
        keys.sort();
        keys.dedup();
        let mut out = String::from(
            "page_h,real_s,state,heap_mb,dom_nodes,listeners,documents,browser_mb,server_process_mb,closes",
        );
        for k in &keys {
            out.push(',');
            out.push_str(k);
        }
        out.push('\n');
        for s in &self.samples {
            let opt = |v: Option<f64>| v.map(|x| x.to_string()).unwrap_or_default();
            let _ = write!(
                out,
                "{},{},{},{},{},{},{},{},{},{}",
                s.page_h,
                s.real_s,
                s.state
                    .map(|x| format!("{x:?}").to_lowercase())
                    .unwrap_or_default(),
                s.heap_mb,
                s.dom_nodes,
                s.listeners,
                s.documents,
                opt(s.browser_mb),
                opt(s.server_process_mb),
                s.closes
            );
            for k in &keys {
                out.push(',');
                out.push_str(&opt(s.server.get(*k).copied()));
            }
            out.push('\n');
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resilience::probe::Sample;

    fn row(h: f64, heap: f64, nodes: f64) -> ShiftSample {
        ShiftSample {
            page_h: h,
            heap_mb: heap,
            dom_nodes: nodes,
            listeners: 100.0,
            browser_mb: Some(400.0),
            state: Some(State::Fresh),
            ..ShiftSample::default()
        }
    }

    fn reading(state: State) -> Sample {
        Sample {
            t_ms: 0,
            state,
            shown: None,
            reasons: vec![],
            as_of_age_s: None,
            blazor: None,
        }
    }

    fn spec() -> ShiftSpec {
        serde_json::from_value(serde_json::json!({ "hours": 12 })).unwrap()
    }

    #[test]
    fn slopes_and_trends() {
        assert_eq!(slope(&[(0.0, 1.0), (1.0, 3.0), (2.0, 5.0)]), 2.0);
        assert_eq!(slope(&[(1.0, 1.0)]), 0.0);
        // a start-up jump is warm-up, not a leak
        let flat: Vec<ShiftSample> = (0..=12)
            .map(|h| row(h as f64, if h == 0 { 5.0 } else { 20.0 }, 800.0))
            .collect();
        let t = trend("JS heap", "MB", &flat, |s| Some(s.heap_mb), Some(50.0)).unwrap();
        assert_eq!(t.growth, 0.0);
        assert_eq!(t.max, 20.0);
        // a steady climb of 10 MB an hour: the first tenth (to 1.2 h) is warm-up, so the
        // fitted line covers hours 2..12
        let leak: Vec<ShiftSample> = (0..=12)
            .map(|h| row(h as f64, 20.0 + 10.0 * h as f64, 800.0 + 1000.0 * h as f64))
            .collect();
        let t = trend("JS heap", "MB", &leak, |s| Some(s.heap_mb), Some(50.0)).unwrap();
        assert!((t.growth - 100.0).abs() < 0.5, "{}", t.growth);
    }

    #[test]
    fn judging_a_shift() {
        let flat: Vec<ShiftSample> = (0..=12).map(|h| row(h as f64, 20.0, 800.0)).collect();
        let rd: Vec<Sample> = flat.iter().map(|_| reading(State::Fresh)).collect();
        let r = judge(&spec(), flat.clone(), &rd, vec![], 720.0);
        assert_eq!(r.outcome, Outcome::Passed, "{:?}", r.failures);
        assert_eq!(r.speed, 60.0);
        assert!(r.markdown().contains("| JS heap |"));
        assert!(r.csv().lines().count() == 14);

        let leak: Vec<ShiftSample> = (0..=12)
            .map(|h| row(h as f64, 20.0 + 10.0 * h as f64, 800.0 + 1000.0 * h as f64))
            .collect();
        let r = judge(&spec(), leak, &rd, vec![], 720.0);
        assert_eq!(r.outcome, Outcome::Failed);
        assert!(r.failures.iter().any(|f| f.starts_with("JS heap grew")));
        assert!(r.failures.iter().any(|f| f.starts_with("DOM nodes grew")));

        let mut rd2 = rd.clone();
        rd2[5] = reading(State::Stale);
        let r = judge(&spec(), flat.clone(), &rd2, vec![], 720.0);
        assert!(r.failures[0].contains("stale data"), "{:?}", r.failures);
        let mut rd3 = rd.clone();
        *rd3.last_mut().unwrap() = reading(State::Flagged);
        let r = judge(&spec(), flat, &rd3, vec![], 720.0);
        assert!(r.failures[0].contains("ended with the page not fresh"));
    }

    #[test]
    fn prometheus_text() {
        let t = "# HELP x\n# TYPE aspnetcore_components_circuit_active_circuits gauge\n\
aspnetcore_components_circuit_active_circuits{instance=\"a\"} 3\n\
aspnetcore_components_circuit_active_circuits{instance=\"b\"} 2 1700000000\n\
process_working_set_bytes 1.5e8\nother 9\n";
        let v = prometheus_values(
            t,
            &[
                "aspnetcore_components_circuit_active_circuits".into(),
                "process_working_set_bytes".into(),
            ],
        );
        assert_eq!(v["aspnetcore_components_circuit_active_circuits"], 5.0);
        assert_eq!(v["process_working_set_bytes"], 1.5e8);
        assert!(!v.contains_key("other"));
        assert_eq!(
            dechunk(b"5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n"),
            "hello world"
        );
    }

    #[test]
    fn validation() {
        spec().validate().unwrap();
        assert_eq!(spec().real_duration(), Duration::from_secs(720));
        let bad: ShiftSpec = serde_json::from_value(serde_json::json!({ "speed": 0.5 })).unwrap();
        assert!(bad.validate().is_err());
        let bad: ShiftSpec = serde_json::from_value(serde_json::json!({
            "actions": [ { "every": "10m", "click": "#a", "reload": true } ]
        }))
        .unwrap();
        assert!(bad.validate().is_err());
    }
}
