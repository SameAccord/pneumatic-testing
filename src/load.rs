//! Load tests with simulated users: load, spike, stress, soak and breakpoint tests.
//!
//! A [`LoadTest`] runs scenarios (async closures) in many virtual users (VUs) at once. How much
//! load there is follows a [`Profile`]: a list of [`Stage`]s, each ramping linearly from the
//! previous stage's target to its own, like k6 stages.
//!
//! | Profile | Shape | Answers |
//! |---|---|---|
//! | [`Profile::load`] | ramp up, hold, ramp down | does it meet its targets at the expected load? |
//! | [`Profile::spike`] | steady baseline, sudden jump to a peak, back to baseline | does it survive a sudden rush (shift change, downtime start) and recover afterwards? |
//! | [`Profile::stress`] | a staircase of rising steps | where does it start to slow down or fail? |
//! | [`Profile::soak`] | steady load for hours | does it leak memory, connections or circuits over time? |
//! | [`Profile::breakpoint`] | one long ramp, stopped when a threshold breaks | how much can it take? |
//!
//! ## Two ways to count load
//!
//! - **Users** (the default, a *closed* model): the targets are user counts. Each user loops:
//!   run the scenario once (an *iteration*), pause for a random think time, run it again. When
//!   the app slows down, its users slow down with it and send less, as real people would.
//! - **Arrivals** ([`Profile::arrivals`], an *open* model): the targets are iterations started
//!   per second, however slow the app is, like k6's arrival-rate executors. A pool of up to
//!   `max_users` users runs them; when all are busy, an arrival is *dropped* and counted. This
//!   is how outside traffic behaves, and it shows queues building up instead of hiding them.
//!   Any profile shape works: `Profile::spike(5, 50).arrivals(200)` is 5 iterations a second,
//!   jumping to 50.
//!
//! ## Groups: API users and browser users together
//!
//! [`LoadTest::run_mix`] runs several [`Group`]s at once, each with its own scenario, kind of
//! user and (optionally) its own profile: say a few hundred cheap API users making the load
//! while a handful of real browser users measure what a person sees under it. Plain users are
//! async tasks (bring your own HTTP client); browser users each get an isolated browser context
//! and tab, spread over as many browsers as needed. For a Blazor Server app a browser user also
//! holds its own SignalR circuit. Browser users cost tens of MB each, so the run checks free
//! memory first. [`LoadTest::run`] and [`LoadTest::run_browsers`] are the one-group shortcuts.
//!
//! [`Vu::step`] times named steps; the report gives percentiles per step, and per stage
//! (baseline, spike, recovery...) and per second for whole iterations (one user's task, think
//! time excluded), group by group. A user's first iteration usually signs in, so it is left out
//! of the stage and per-second times (it still counts in the step table): otherwise every
//! arriving user would inflate the numbers.
//!
//! ```no_run
//! # async fn demo() -> anyhow::Result<()> {
//! use std::time::Duration;
//! use pneumatic::load::{Browsers, Group, LoadTest, Profile, Threshold};
//!
//! let base = "http://localhost:5000";
//! let test = LoadTest::new("shift change", base, Profile::spike(20, 200).arrivals(400))
//!     .threshold(Threshold::p95("browser/search", Duration::from_secs(2)))
//!     .threshold(Threshold::error_rate(0.01))
//!     .threshold(Threshold::dropped(0.0))
//!     .threshold(Threshold::recovers(1.5));
//! let report = test
//!     .run_mix(vec![
//!         // the load: arrivals of API calls, following the spike above
//!         Group::plain("api", |vu| async move {
//!             vu.step("search", async { /* your HTTP client here */ Ok(()) }).await
//!         }),
//!         // the yardstick: five real browsers looking up records all the time
//!         Group::browser("browser", Browsers::default(), move |vu| async move {
//!             let tab = vu.tab()?;
//!             vu.step("search", async {
//!                 tab.goto("http://localhost:5000/app").await?;
//!                 tab.fill("#record", "REC-0042").await?;
//!                 tab.click("#go").await?;
//!                 tab.text("#result .name").await
//!             })
//!             .await?;
//!             Ok(())
//!         })
//!         .profile(Profile::constant(5, Duration::from_secs(255))),
//!     ])
//!     .await?;
//! println!("{}", report.markdown());
//! report.write_html("target/load/shift-change.html")?;
//! # Ok(()) }
//! ```
//!
//! ## Several machines
//!
//! One machine runs a few thousand plain users, or a few dozen browser users. For more, split
//! the test into [`Shard`]s: every machine runs the same test with its own shard number and the
//! same start time, and saves its raw results ([`LoadTest::run_mix_raw`], [`LoadRun::write`]).
//! [`merge_files`] puts them back together into one report. Its percentiles are computed from
//! every machine's samples together, never averaged across machines (an average of p95s is not
//! a p95), and it has a row per machine, so an overloaded machine shows.
//!
//! Users are split as evenly as whole users allow (10 over 4 machines: 3, 3, 2, 2). Arrival
//! rates are split exactly, and `max_users` is split rounding up. User ids interleave (shard 2
//! of 4 has users 2, 6, 10...), so [`Vu::user_name`] stays unique across machines.
//!
//! ```no_run
//! # async fn demo(groups: Vec<pneumatic::load::Group>) -> anyhow::Result<()> {
//! use pneumatic::load::{LoadTest, Profile, Shard, merge_files, parse_start_time};
//!
//! // on each of 4 machines, with its own shard number:
//! let test = LoadTest::new("shift change", "https://app.test", Profile::spike(40, 400))
//!     .shard(Shard::parse("2/4")?)
//!     .start_at(parse_start_time("2026-12-16T19:30:00Z")?);
//! test.run_mix_raw(groups).await?.write("results/shard-2.json")?;
//!
//! // then anywhere, once the four files are together:
//! let report = merge_files(&[
//!     "results/shard-1.json", "results/shard-2.json",
//!     "results/shard-3.json", "results/shard-4.json",
//! ])?;
//! report.write_html("results/shift-change.html")?;
//! # Ok(()) }
//! ```
//!
//! The machines' clocks must agree, because each one follows the profile by its own clock from
//! the shared start. Domain-joined Windows machines sync with the domain controller; others need
//! NTP. A machine whose clock is 2 s off shifts its share of the load by 2 s. A machine that
//! starts late joins the profile where it is by then, and the report says how late it was. In a
//! breakpoint test each machine judges the thresholds on its own share and stops on its own; the
//! merged report uses the first stop and adds up every machine's load at that moment.
//!
//! **Test environments only.** A load test is meant to slow a server down. The target
//! address is checked with the same production guard as pneumatic-mcp ([`crate::guard`]): local
//! and test domains pass, hosts with a `prod`/`prd`/`production` label are refused, anything
//! else needs [`LoadTest::allow_origin`]. Never point one at a hospital's live system.
//!
//! **The test machine is part of the measurement.** When the machine running the users is
//! itself out of CPU, response times include its own delay. The run samples its CPU every
//! second and the report says when that happened.

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, Semaphore};
use tokio::task::JoinHandle;

use crate::driver::{Driver, LaunchOptions};
use crate::guard::{OriginPattern, OriginPolicy};
use crate::tab::Tab;

mod report;
mod run;

pub use report::*;
pub use run::*;

// ---------------------------------------------------------------------------------------------
// Profiles

/// One stage of a profile: over `duration`, move linearly from the previous stage's target
/// (0 at the start) to `target`. A zero duration jumps straight to `target`. The target is a
/// user count, or iterations per second for an arrivals profile.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Stage {
    /// Shown in the report; stages with the same name are reported together.
    pub name: String,
    #[serde(with = "secs")]
    pub duration: Duration,
    pub target: usize,
}

impl Stage {
    pub fn new(name: &str, duration: Duration, target: usize) -> Self {
        Self {
            name: name.to_string(),
            duration,
            target,
        }
    }
}

/// What kind of test a profile is; changes how the report judges it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Load,
    Spike,
    Stress,
    Soak,
    /// Ramp until a [`Threshold`] breaks; latency, error and drop thresholds become the stop
    /// condition and [`Threshold::capacity`] judges the result.
    Breakpoint,
    Custom,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Load => "load",
            Kind::Spike => "spike",
            Kind::Stress => "stress",
            Kind::Soak => "soak",
            Kind::Breakpoint => "breakpoint",
            Kind::Custom => "custom",
        }
    }
}

/// How a profile's targets are counted. See the module docs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "model", rename_all = "lowercase")]
pub enum Model {
    /// Targets are users, each looping with think time (closed model).
    #[default]
    Users,
    /// Targets are iterations started per second (open model), run by a pool of at most
    /// `max_users` users; arrivals that find every user busy are dropped.
    Arrivals { max_users: usize },
}

impl Model {
    /// `users` or `it/s`
    pub fn unit(self) -> &'static str {
        match self {
            Model::Users => "users",
            Model::Arrivals { .. } => "it/s",
        }
    }

    pub fn is_arrivals(self) -> bool {
        matches!(self, Model::Arrivals { .. })
    }
}

/// How the load changes over the test.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Profile {
    pub kind: Kind,
    #[serde(default)]
    pub model: Model,
    pub stages: Vec<Stage>,
}

/// Timing of a spike profile; see [`Profile::spike_shaped`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpikeShape {
    /// steady time at the base load before the spike (the reference for recovery)
    pub baseline: Duration,
    /// how fast the load arrives
    pub rise: Duration,
    /// how long the peak lasts
    pub hold: Duration,
    /// how fast it leaves
    pub fall: Duration,
    /// steady time at the base load after the spike
    pub recovery: Duration,
}

impl Default for SpikeShape {
    fn default() -> Self {
        Self {
            baseline: Duration::from_secs(60),
            rise: Duration::from_secs(5),
            hold: Duration::from_secs(60),
            fall: Duration::from_secs(5),
            recovery: Duration::from_secs(90),
        }
    }
}

impl SpikeShape {
    /// Every part scaled by `f` (e.g. 0.25 for a quick try-out run).
    pub fn scaled(self, f: f64) -> Self {
        let s = |d: Duration| d.mul_f64(f.max(0.0));
        Self {
            baseline: s(self.baseline),
            rise: s(self.rise),
            hold: s(self.hold),
            fall: s(self.fall),
            recovery: s(self.recovery),
        }
    }
}

impl Profile {
    fn of(kind: Kind, stages: Vec<Stage>) -> Self {
        Self {
            kind,
            model: Model::Users,
            stages,
        }
    }

    /// A fixed number of users from the first second.
    pub fn constant(users: usize, duration: Duration) -> Self {
        Self::of(
            Kind::Load,
            vec![
                Stage::new("start", Duration::ZERO, users),
                Stage::new("steady", duration, users),
            ],
        )
    }

    /// A fixed arrival rate (`per_second` iterations started every second) from the first
    /// second, run by at most `max_users` users.
    pub fn arrival_rate(per_second: usize, duration: Duration, max_users: usize) -> Self {
        Self::constant(per_second, duration).arrivals(max_users)
    }

    /// A classic load test: ramp up to `users`, hold, ramp down.
    pub fn load(users: usize, ramp_up: Duration, hold: Duration, ramp_down: Duration) -> Self {
        Self::of(
            Kind::Load,
            vec![
                Stage::new("ramp-up", ramp_up, users),
                Stage::new("steady", hold, users),
                Stage::new("ramp-down", ramp_down, 0),
            ],
        )
    }

    /// `base` users, a sudden jump to `peak`, then back to `base`, with the default timing
    /// (1 min baseline, 5 s rise, 1 min peak, 5 s fall, 1.5 min recovery).
    pub fn spike(base: usize, peak: usize) -> Self {
        Self::spike_shaped(base, peak, SpikeShape::default())
    }

    /// A spike with your own timing. The stages are named `baseline`, `rise`, `peak`, `fall`
    /// and `recovery`; [`Threshold::recovers`] compares `recovery` with `baseline`.
    pub fn spike_shaped(base: usize, peak: usize, s: SpikeShape) -> Self {
        Self::of(
            Kind::Spike,
            vec![
                Stage::new("baseline", Duration::ZERO, base),
                Stage::new("baseline", s.baseline, base),
                Stage::new("rise", s.rise, peak),
                Stage::new("peak", s.hold, peak),
                Stage::new("fall", s.fall, base),
                Stage::new("recovery", s.recovery, base),
            ],
        )
    }

    /// A staircase: `start`, then `steps` more steps of `step` each, every step held for
    /// `hold` (reached over a short ramp of a tenth of `hold`).
    pub fn stress(start: usize, step: usize, steps: usize, hold: Duration) -> Self {
        let ramp = hold / 10;
        let mut stages = Vec::new();
        for i in 0..=steps {
            let load = start + i * step;
            let name = format!("step {}", i + 1);
            stages.push(Stage::new(&name, ramp, load));
            stages.push(Stage::new(&name, hold.saturating_sub(ramp), load));
        }
        stages.push(Stage::new("ramp-down", ramp, 0));
        Self::of(Kind::Stress, stages)
    }

    /// Steady `users` for a long time (after a one-minute ramp), to find slow leaks.
    pub fn soak(users: usize, duration: Duration) -> Self {
        let ramp = Duration::from_secs(60).min(duration / 10);
        Self::of(
            Kind::Soak,
            vec![
                Stage::new("ramp-up", ramp, users),
                Stage::new("steady", duration.saturating_sub(ramp), users),
            ],
        )
    }

    /// One ramp from 0 to `max` over `duration`. Pair it with latency, error-rate or drop
    /// thresholds: the run stops when one breaks and reports how much load it took.
    pub fn breakpoint(max: usize, duration: Duration) -> Self {
        Self::of(Kind::Breakpoint, vec![Stage::new("ramp", duration, max)])
    }

    pub fn custom(stages: Vec<Stage>) -> Self {
        Self::of(Kind::Custom, stages)
    }

    /// The same shape, counted as arrivals: every target becomes iterations started per
    /// second, run by a pool of at most `max_users` users. See the module docs.
    pub fn arrivals(mut self, max_users: usize) -> Self {
        self.model = Model::Arrivals {
            max_users: max_users.max(1),
        };
        self
    }

    pub fn duration(&self) -> Duration {
        self.stages.iter().map(|s| s.duration).sum()
    }

    /// Highest target: users, or iterations per second for arrivals.
    pub fn peak(&self) -> usize {
        self.stages.iter().map(|s| s.target).max().unwrap_or(0)
    }

    /// Most users this profile can run at once.
    pub fn max_users(&self) -> usize {
        match self.model {
            Model::Users => self.peak(),
            Model::Arrivals { max_users } => max_users,
        }
    }

    /// The exact (unrounded) target at `t`, and the index of the stage `t` falls in.
    pub fn level_at(&self, t: Duration) -> (f64, usize) {
        let mut start = Duration::ZERO;
        let mut prev = 0usize;
        for (i, s) in self.stages.iter().enumerate() {
            let end = start + s.duration;
            if t < end {
                let f = (t - start).as_secs_f64() / s.duration.as_secs_f64();
                let v = prev as f64 + (s.target as f64 - prev as f64) * f;
                return (v.max(0.0), i);
            }
            start = end;
            prev = s.target;
        }
        (prev as f64, self.stages.len().saturating_sub(1))
    }

    /// Target at `t`, rounded, and the index of the stage `t` falls in.
    pub fn target_at(&self, t: Duration) -> (usize, usize) {
        let (v, i) = self.level_at(t);
        (v.round() as usize, i)
    }

    /// Start and end of every stage, in seconds from the start.
    pub(crate) fn spans(&self) -> Vec<(f64, f64)> {
        let mut t = 0.0;
        self.stages
            .iter()
            .map(|s| {
                let a = t;
                t += s.duration.as_secs_f64();
                (a, t)
            })
            .collect()
    }

    /// One line per stage, for logs: `0:00-1:00  baseline  5 users`.
    pub fn describe(&self) -> String {
        let unit = self.model.unit();
        let mut out = String::new();
        let mut prev = 0;
        for ((a, b), s) in self.spans().iter().zip(&self.stages) {
            if s.duration.is_zero() {
                prev = s.target;
                continue;
            }
            let load = if prev == s.target {
                format!("{} {unit}", s.target)
            } else {
                format!("{prev} -> {} {unit}", s.target)
            };
            out.push_str(&format!(
                "  {}-{}  {:<12} {load}\n",
                clock(*a),
                clock(*b),
                s.name
            ));
            prev = s.target;
        }
        if let Model::Arrivals { max_users } = self.model {
            out.push_str(&format!("  (at most {max_users} users at once)\n"));
        }
        out
    }
}

pub(crate) fn clock(s: f64) -> String {
    let s = s.max(0.0).round() as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

// ---------------------------------------------------------------------------------------------
// Thresholds

/// A pass/fail rule for the run. Rules with a `group` look at that [`Group`] only; without
/// one they look at all groups together.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Threshold {
    /// The `percentile` (0-100) of a step's response times stays at or under `max`.
    /// `step` is a step name (in any group) or `group/step`; `None` means every step.
    Latency {
        step: Option<String>,
        percentile: f64,
        #[serde(with = "secs")]
        max: Duration,
    },
    /// At most this share (0-1) of iterations fail.
    ErrorRate { max: f64, group: Option<String> },
    /// Arrivals: at most this share (0-1) of planned iterations are dropped because every
    /// user was busy.
    Dropped { max: f64, group: Option<String> },
    /// After a spike, the `recovery` stage's p95 iteration time is at most `factor` times the
    /// `baseline` stage's, and its error rate is no more than one point above the baseline's.
    /// Without a group, every group with both stages must recover.
    Recovery { factor: f64, group: Option<String> },
    /// Breakpoint tests: the stop condition did not trigger below `min` (users, or iterations
    /// per second for arrivals). Without a group, the first group counts.
    Capacity { min: usize, group: Option<String> },
}

impl Threshold {
    pub fn p95(step: &str, max: Duration) -> Self {
        Self::percentile(step, 95.0, max)
    }

    pub fn p99(step: &str, max: Duration) -> Self {
        Self::percentile(step, 99.0, max)
    }

    pub fn percentile(step: &str, percentile: f64, max: Duration) -> Self {
        Self::Latency {
            step: Some(step.to_string()),
            percentile,
            max,
        }
    }

    /// p95 of all steps together.
    pub fn p95_all(max: Duration) -> Self {
        Self::Latency {
            step: None,
            percentile: 95.0,
            max,
        }
    }

    pub fn error_rate(max: f64) -> Self {
        Self::ErrorRate { max, group: None }
    }

    pub fn error_rate_in(group: &str, max: f64) -> Self {
        Self::ErrorRate {
            max,
            group: Some(group.to_string()),
        }
    }

    pub fn dropped(max: f64) -> Self {
        Self::Dropped { max, group: None }
    }

    pub fn dropped_in(group: &str, max: f64) -> Self {
        Self::Dropped {
            max,
            group: Some(group.to_string()),
        }
    }

    pub fn recovers(factor: f64) -> Self {
        Self::Recovery {
            factor,
            group: None,
        }
    }

    pub fn recovers_in(group: &str, factor: f64) -> Self {
        Self::Recovery {
            factor,
            group: Some(group.to_string()),
        }
    }

    pub fn capacity(min: usize) -> Self {
        Self::Capacity { min, group: None }
    }

    pub fn capacity_in(group: &str, min: usize) -> Self {
        Self::Capacity {
            min,
            group: Some(group.to_string()),
        }
    }

    pub fn label(&self) -> String {
        let of = |g: &Option<String>| g.as_ref().map(|g| format!(" ({g})")).unwrap_or_default();
        match self {
            Threshold::Latency {
                step,
                percentile,
                max,
            } => format!(
                "p{} {} <= {} ms",
                fmt_pct(*percentile),
                step.as_deref().unwrap_or("all steps"),
                max.as_millis()
            ),
            Threshold::ErrorRate { max, group } => {
                format!("errors <= {}%{}", fmt_num(max * 100.0), of(group))
            }
            Threshold::Dropped { max, group } => {
                format!("dropped <= {}%{}", fmt_num(max * 100.0), of(group))
            }
            Threshold::Recovery { factor, group } => {
                format!(
                    "recovery p95 <= {}x baseline{}",
                    fmt_num(*factor),
                    of(group)
                )
            }
            Threshold::Capacity { min, group } => format!("holds >= {min}{}", of(group)),
        }
    }

    /// Checked while the run goes (breakpoint tests and `abort_on_fail`).
    fn is_live(&self) -> bool {
        matches!(
            self,
            Threshold::Latency { .. } | Threshold::ErrorRate { .. } | Threshold::Dropped { .. }
        )
    }
}

/// Does `spec` (`step` or `group/step`) name this step?
pub(crate) fn step_matches(spec: &str, group: &str, step: &str) -> bool {
    spec == step
        || spec
            .strip_prefix(group)
            .and_then(|r| r.strip_prefix('/'))
            .is_some_and(|r| r == step)
}

fn fmt_pct(p: f64) -> String {
    if p.fract() == 0.0 {
        format!("{p:.0}")
    } else {
        format!("{p}")
    }
}

pub(crate) fn fmt_num(v: f64) -> String {
    let s = format!("{v:.2}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

// ---------------------------------------------------------------------------------------------
// Recording

/// `Sample::step` of a whole iteration.
pub(crate) const ITERATION: u16 = u16::MAX;

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(from = "SampleRow", into = "SampleRow")]
pub(crate) struct Sample {
    /// start of the step, ms from the run start
    pub t_ms: u32,
    pub ms: f32,
    pub group: u8,
    /// index into `Recorded::steps`, or [`ITERATION`]
    pub step: u16,
    pub ok: bool,
    /// a user's first iteration (usually signs in)
    pub first: bool,
}

/// A sample as it is saved: a short array instead of an object.
#[derive(Serialize, Deserialize)]
struct SampleRow(u32, f32, u8, u16, bool, bool);

impl From<SampleRow> for Sample {
    fn from(r: SampleRow) -> Self {
        Sample {
            t_ms: r.0,
            ms: r.1,
            group: r.2,
            step: r.3,
            ok: r.4,
            first: r.5,
        }
    }
}

impl From<Sample> for SampleRow {
    fn from(s: Sample) -> Self {
        SampleRow(s.t_ms, s.ms, s.group, s.step, s.ok, s.first)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct ErrorAgg {
    pub count: usize,
    pub first_ms: u32,
    pub first_vu: usize,
    pub group: u8,
}

/// One controller snapshot per group per second.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub(crate) struct Tick {
    pub t: u32,
    pub group: u8,
    pub target: usize,
    /// users running (users model) or busy with an iteration (arrivals)
    pub active: usize,
    /// users alive
    pub pool: usize,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub(crate) struct HostSample {
    /// index into `LoadRun::machines`
    #[serde(default)]
    pub machine: u8,
    pub t: u32,
    pub cpu: Option<f32>,
    pub available_mb: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct Recorded {
    pub groups: Vec<String>,
    /// (group, step name)
    pub steps: Vec<(u8, String)>,
    pub samples: Vec<Sample>,
    /// arrivals that found every user busy: (ms from start, group)
    pub drops: Vec<(u32, u8)>,
    pub errors: HashMap<String, ErrorAgg>,
    pub ticks: Vec<Tick>,
    pub host: Vec<HostSample>,
    /// browser context + tab creation times (ms) and failures
    pub setup_ms: Vec<f32>,
    pub setup_failed: usize,
    pub interrupted: usize,
}

pub(crate) struct Recorder {
    start: Instant,
    inner: Mutex<Recorded>,
}

impl Recorder {
    fn new(start: Instant, groups: Vec<String>) -> Self {
        Self {
            start,
            inner: Mutex::new(Recorded {
                groups,
                ..Default::default()
            }),
        }
    }

    fn ms_since_start(&self, at: Instant) -> u32 {
        at.saturating_duration_since(self.start).as_millis() as u32
    }

    /// `step: None` records a whole iteration.
    fn sample(
        &self,
        group: u8,
        step: Option<&str>,
        began: Instant,
        took: Duration,
        ok: bool,
        first: bool,
    ) {
        let t_ms = self.ms_since_start(began);
        let mut r = self.inner.lock().expect("load recorder");
        let idx = match step {
            None => ITERATION,
            Some(name) => match r.steps.iter().position(|(g, s)| *g == group && s == name) {
                Some(i) => i as u16,
                None => {
                    r.steps.push((group, name.to_string()));
                    (r.steps.len() - 1) as u16
                }
            },
        };
        r.samples.push(Sample {
            t_ms,
            ms: took.as_secs_f32() * 1000.0,
            group,
            step: idx,
            ok,
            first,
        });
    }

    fn error(&self, group: u8, step: &str, vu: usize, at: Instant, e: &anyhow::Error) {
        let mut msg = format!("{e:#}");
        if let Some(i) = msg.find('\n') {
            msg.truncate(i);
        }
        if msg.chars().count() > 240 {
            msg = msg.chars().take(240).collect::<String>() + "...";
        }
        // error text can echo page content: mask personal data before it is kept
        let msg = crate::sensitive::Scanner::default_ref().mask_text(&msg);
        let t = self.ms_since_start(at);
        let mut r = self.inner.lock().expect("load recorder");
        let key = if r.groups.len() > 1 {
            format!("{}/{step}: {msg}", r.groups[group as usize])
        } else {
            format!("{step}: {msg}")
        };
        let e = r.errors.entry(key).or_insert(ErrorAgg {
            count: 0,
            first_ms: t,
            first_vu: vu,
            group,
        });
        e.count += 1;
    }

    fn with<T>(&self, f: impl FnOnce(&mut Recorded) -> T) -> T {
        f(&mut self.inner.lock().expect("load recorder"))
    }
}

// ---------------------------------------------------------------------------------------------
// Virtual users

/// One simulated user, handed to the scenario for every iteration. Cheap to clone.
#[derive(Clone)]
pub struct Vu {
    id: usize,
    iteration: u64,
    group: u8,
    group_name: Arc<str>,
    tab: Option<Arc<Tab>>,
    rec: Arc<Recorder>,
    step_failed: Arc<AtomicBool>,
}

impl Vu {
    /// 1-based user number, stable for the user's whole life and unique across groups.
    pub fn id(&self) -> usize {
        self.id
    }

    /// 1-based iteration number of this user (1 on its first run of the scenario).
    pub fn iteration(&self) -> u64 {
        self.iteration
    }

    /// Name of the user's [`Group`].
    pub fn group(&self) -> &str {
        &self.group_name
    }

    /// A per-user name such as `load.user-007`, to sign each user in with its own test
    /// account (`format!("{prefix}-{id:03}")`; ids are unique across groups).
    pub fn user_name(&self, prefix: &str) -> String {
        format!("{prefix}-{:03}", self.id)
    }

    /// This user's browser tab (browser groups only). The tab lives in the user's own browser
    /// context, so cookies and storage carry over between its iterations: sign in on the
    /// first iteration, then reuse the session.
    pub fn tab(&self) -> Result<&Tab> {
        self.tab.as_deref().ok_or_else(|| {
            anyhow!(
                "users of group `{}` have no browser: use Group::browser or LoadTest::run_browsers",
                self.group_name
            )
        })
    }

    /// Run and time a named step. The time and the outcome go into the report; an error is
    /// returned unchanged so `?` ends the iteration.
    pub async fn step<T>(&self, name: &str, fut: impl Future<Output = Result<T>>) -> Result<T> {
        let began = Instant::now();
        let r = fut.await;
        self.rec.sample(
            self.group,
            Some(name),
            began,
            began.elapsed(),
            r.is_ok(),
            false,
        );
        if let Err(e) = &r {
            self.step_failed.store(true, Ordering::Relaxed);
            self.rec.error(self.group, name, self.id, began, e);
        }
        r
    }
}

/// Browser users: how to launch the browsers and how many users share one.
#[derive(Debug, Clone)]
pub struct Browsers {
    pub launch: LaunchOptions,
    /// Users (isolated contexts) per browser process. More browsers spread the renderer
    /// work over more processes; fewer save memory. Default 20.
    pub users_per_browser: usize,
    /// Memory one user is expected to need (MB), for the up-front check. Default 60.
    pub mb_per_user: f64,
    /// Memory one browser process needs before any user (MB). Default 250.
    pub mb_per_browser: f64,
    /// Memory to keep free for the system and the app under test (MB). Default 1024.
    pub keep_free_mb: f64,
    /// Start even when the memory check says it will not fit.
    pub skip_memory_check: bool,
}

impl Default for Browsers {
    fn default() -> Self {
        let mut launch = LaunchOptions::default();
        // a load test cares about the app's responses, not the pictures
        launch.block.images = true;
        launch.block.fonts = true;
        launch.block.media = true;
        Self {
            launch,
            users_per_browser: 20,
            mb_per_user: 60.0,
            mb_per_browser: 250.0,
            keep_free_mb: 1024.0,
            skip_memory_check: false,
        }
    }
}

impl Browsers {
    pub fn browsers_for(&self, users: usize) -> usize {
        users.div_ceil(self.users_per_browser.max(1))
    }

    /// Memory the peak of `users` is expected to need (MB).
    pub fn estimate_mb(&self, users: usize) -> f64 {
        self.browsers_for(users) as f64 * self.mb_per_browser + users as f64 * self.mb_per_user
    }
}

type BoxFuture = Pin<Box<dyn Future<Output = Result<()>> + Send>>;
type Scenario = Arc<dyn Fn(Vu) -> BoxFuture + Send + Sync>;

fn erase<F, Fut>(f: F) -> Scenario
where
    F: Fn(Vu) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<()>> + Send + 'static,
{
    Arc::new(move |vu| Box::pin(f(vu)))
}

/// A set of users with one scenario, for [`LoadTest::run_mix`].
pub struct Group {
    pub name: String,
    /// The group's own profile; `None` follows the test's.
    pub profile: Option<Profile>,
    /// The group's own think time; `None` uses the test's. Not used for arrivals.
    pub think: Option<(Duration, Duration)>,
    /// `Some` for browser users.
    pub browsers: Option<Browsers>,
    scenario: Scenario,
}

impl fmt::Debug for Group {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Group")
            .field("name", &self.name)
            .field("profile", &self.profile)
            .field("think", &self.think)
            .field("browsers", &self.browsers.is_some())
            .finish()
    }
}

impl Group {
    /// Plain users: each runs `scenario` in its own task, with no browser. Use this for API
    /// calls (bring your own HTTP client) or to drive anything else.
    pub fn plain<F, Fut>(name: &str, scenario: F) -> Self
    where
        F: Fn(Vu) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        Self {
            name: name.to_string(),
            profile: None,
            think: None,
            browsers: None,
            scenario: erase(scenario),
        }
    }

    /// Browser users: each gets its own isolated browser context and tab ([`Vu::tab`]).
    pub fn browser<F, Fut>(name: &str, browsers: Browsers, scenario: F) -> Self
    where
        F: Fn(Vu) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        Self {
            browsers: Some(browsers),
            ..Self::plain(name, scenario)
        }
    }

    pub fn profile(mut self, p: Profile) -> Self {
        self.profile = Some(p);
        self
    }

    pub fn think(mut self, min: Duration, max: Duration) -> Self {
        self.think = Some((min, max.max(min)));
        self
    }
}

struct BrowserPool {
    opts: Browsers,
    /// (browser, users on it)
    slots: tokio::sync::Mutex<Vec<(Arc<Driver>, usize)>>,
}

impl BrowserPool {
    /// A browser with room for one more user, launching one when all are full.
    async fn acquire(&self) -> Result<(Arc<Driver>, usize)> {
        let mut slots = self.slots.lock().await;
        let per = self.opts.users_per_browser.max(1);
        if let Some((i, s)) = slots
            .iter_mut()
            .enumerate()
            .filter(|(_, s)| s.1 < per)
            .min_by_key(|(_, s)| s.1)
        {
            s.1 += 1;
            return Ok((s.0.clone(), i));
        }
        let d = Driver::launch(self.opts.launch.clone())
            .await
            .context("launching a browser for load-test users")?;
        slots.push((Arc::new(d), 1));
        Ok((
            slots.last().expect("just pushed").0.clone(),
            slots.len() - 1,
        ))
    }

    async fn release(&self, i: usize) {
        if let Some(s) = self.slots.lock().await.get_mut(i) {
            s.1 = s.1.saturating_sub(1);
        }
    }

    async fn count(&self) -> usize {
        self.slots.lock().await.len()
    }

    async fn close(&self) {
        let slots = std::mem::take(&mut *self.slots.lock().await);
        for (d, _) in slots {
            match Arc::try_unwrap(d) {
                Ok(d) => {
                    let _ = d.close().await;
                }
                // still shared by a task that did not stop: Drop kills the process tree
                Err(d) => drop(d),
            }
        }
    }
}

struct VuHandle {
    id: usize,
    stop: Arc<AtomicBool>,
    wake: Arc<Notify>,
    task: JoinHandle<()>,
}

impl VuHandle {
    fn tell_stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        self.wake.notify_one();
    }
}

/// Shared by an arrivals group's controller and its users.
#[derive(Clone)]
struct ArrivalShared {
    /// one permit per arrival waiting for a user
    work: Arc<Semaphore>,
    /// users waiting for work
    waiting: Arc<AtomicUsize>,
    /// users still setting up (they will wait for work next)
    starting: Arc<AtomicUsize>,
    /// users running an iteration
    busy: Arc<AtomicUsize>,
}

impl ArrivalShared {
    fn new() -> Self {
        Self {
            work: Arc::new(Semaphore::new(0)),
            waiting: Arc::default(),
            starting: Arc::default(),
            busy: Arc::default(),
        }
    }

    /// Users that will take the next arrival without a new one being started.
    fn free(&self) -> isize {
        (self.waiting.load(Ordering::SeqCst) + self.starting.load(Ordering::SeqCst)) as isize
            - self.work.available_permits() as isize
    }
}

/// What a user task needs, cloned into it.
#[derive(Clone)]
struct VuEnv {
    group: u8,
    group_name: Arc<str>,
    rec: Arc<Recorder>,
    scenario: Scenario,
    pool: Option<Arc<BrowserPool>>,
    think: (Duration, Duration),
    timeout: Duration,
    arrivals: Option<ArrivalShared>,
}

/// A group while the test runs.
struct GroupRun {
    env: VuEnv,
    profile: Profile,
    users: Vec<VuHandle>,
    stopping: Vec<VuHandle>,
    /// arrivals planned so far (the integral of the rate) and dispatched
    due: f64,
    dispatched: u64,
    /// most load seen while every live threshold still held
    last_good: usize,
    last_tick: Option<u32>,
}

impl GroupRun {
    fn load_now(&self, target: usize) -> usize {
        match self.profile.model {
            Model::Users => self.users.len(),
            Model::Arrivals { .. } => target,
        }
    }

    fn active(&self) -> usize {
        match &self.env.arrivals {
            None => self.users.len(),
            Some(a) => a.busy.load(Ordering::Relaxed),
        }
    }
}

/// Small xorshift for think times; no need for a crypto-grade generator here.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    fn unit(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
}

async fn vu_main(env: VuEnv, id: usize, stop: Arc<AtomicBool>, wake: Arc<Notify>) {
    // browser users: own context and tab, created when the user arrives
    let mut browser = None;
    let mut tab = None;
    if let Some(pool) = &env.pool {
        let began = Instant::now();
        let made = async {
            let (driver, slot) = pool.acquire().await?;
            let made = async {
                let ctx = driver.new_context().await?;
                match driver.new_tab_in(&ctx).await {
                    Ok(t) => Ok((ctx, t)),
                    Err(e) => {
                        let _ = driver.close_context(ctx).await;
                        Err(e)
                    }
                }
            }
            .await;
            match made {
                Ok((ctx, t)) => Ok((driver, slot, ctx, t)),
                Err(e) => {
                    pool.release(slot).await;
                    Err(e)
                }
            }
        }
        .await;
        match made {
            Ok((driver, slot, ctx, t)) => {
                let ms = began.elapsed().as_secs_f32() * 1000.0;
                env.rec.with(|r| r.setup_ms.push(ms));
                browser = Some((driver, slot, ctx));
                tab = Some(Arc::new(t));
            }
            Err(e) => {
                env.rec.with(|r| r.setup_failed += 1);
                env.rec.error(env.group, "(browser setup)", id, began, &e);
                if let Some(a) = &env.arrivals {
                    a.starting.fetch_sub(1, Ordering::SeqCst);
                }
                // back off so a failing launch does not spin
                tokio::time::sleep(Duration::from_secs(1)).await;
                return;
            }
        }
    }
    if let Some(a) = &env.arrivals {
        // ready: count as waiting before leaving `starting`, so the user is never missed
        a.waiting.fetch_add(1, Ordering::SeqCst);
        a.starting.fetch_sub(1, Ordering::SeqCst);
    }

    let mut rng = Rng::new(id as u64 ^ (env.rec.start.elapsed().as_nanos() as u64));
    let step_failed = Arc::new(AtomicBool::new(false));
    let (think_min, think_max) = env.think;
    let mut iteration = 0u64;
    loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        if let Some(a) = &env.arrivals {
            let got = tokio::select! {
                p = a.work.acquire() => match p {
                    Ok(p) => {
                        p.forget();
                        true
                    }
                    // closed at the end of the test
                    Err(_) => false,
                },
                _ = wake.notified() => false,
            };
            a.waiting.fetch_sub(1, Ordering::SeqCst);
            if !got {
                break;
            }
            a.busy.fetch_add(1, Ordering::SeqCst);
        }

        iteration += 1;
        step_failed.store(false, Ordering::Relaxed);
        let vu = Vu {
            id,
            iteration,
            group: env.group,
            group_name: env.group_name.clone(),
            tab: tab.clone(),
            rec: env.rec.clone(),
            step_failed: step_failed.clone(),
        };
        let began = Instant::now();
        let r = match tokio::time::timeout(env.timeout, (env.scenario)(vu)).await {
            Ok(r) => r,
            Err(_) => Err(anyhow!(
                "iteration took longer than {} s and was cancelled",
                env.timeout.as_secs()
            )),
        };
        env.rec.sample(
            env.group,
            None,
            began,
            began.elapsed(),
            r.is_ok(),
            iteration == 1,
        );
        if let Err(e) = &r
            && !step_failed.load(Ordering::Relaxed)
        {
            env.rec.error(env.group, "iteration", id, began, e);
        }

        if let Some(a) = &env.arrivals {
            // arrivals: no think time, the schedule paces the work
            a.busy.fetch_sub(1, Ordering::SeqCst);
            if stop.load(Ordering::Relaxed) {
                break;
            }
            a.waiting.fetch_add(1, Ordering::SeqCst);
            continue;
        }
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let span = think_max.saturating_sub(think_min).as_secs_f64();
        let pause = think_min + Duration::from_secs_f64(span * rng.unit());
        tokio::select! {
            _ = tokio::time::sleep(pause) => {}
            _ = wake.notified() => {}
        }
    }

    if let Some((driver, slot, ctx)) = browser {
        drop(tab);
        let _ = driver.close_context(ctx).await;
        if let Some(pool) = &env.pool {
            pool.release(slot).await;
        }
    }
}

fn spawn_vu(env: &VuEnv, id: usize) -> VuHandle {
    let stop = Arc::new(AtomicBool::new(false));
    let wake = Arc::new(Notify::new());
    if let Some(a) = &env.arrivals {
        a.starting.fetch_add(1, Ordering::SeqCst);
    }
    let task = tokio::spawn(vu_main(env.clone(), id, stop.clone(), wake.clone()));
    VuHandle {
        id,
        stop,
        wake,
        task,
    }
}

// ---------------------------------------------------------------------------------------------
// The test

/// A load test: a profile, think times, thresholds and the target. See the module docs.
#[derive(Debug, Clone)]
pub struct LoadTest {
    pub name: String,
    /// Base address of the app under test; checked against `policy` before anything runs.
    pub target: String,
    /// The load over time; groups without their own profile follow it.
    pub profile: Profile,
    /// Random pause between a user's iterations, uniformly between the two (default 1-3 s).
    /// Not used for arrivals.
    pub think: (Duration, Duration),
    pub thresholds: Vec<Threshold>,
    /// Stop as soon as a latency, error-rate or drop threshold breaks over the last `window`.
    /// Always on for breakpoint profiles.
    pub abort_on_fail: bool,
    /// Sliding window for live threshold checks (default 10 s).
    pub window: Duration,
    /// Fewest samples in the window before a live check counts (default 20).
    pub min_samples: usize,
    /// An iteration that takes longer is cancelled and counted as failed (default 2 min).
    pub iteration_timeout: Duration,
    /// At the end, how long running iterations may take to finish (default 30 s).
    pub graceful_stop: Duration,
    /// Print a progress line every this often (None: quiet). Default 5 s.
    pub progress: Option<Duration>,
    pub policy: OriginPolicy,
    /// The slice of the load this machine runs (default: all of it). See [`Shard`].
    pub shard: Shard,
    /// A start time shared by every machine of a sharded run; the run waits for it.
    pub start_at: Option<SystemTime>,
    /// This machine's name in the report (default: the host name).
    pub machine: String,
}

impl LoadTest {
    pub fn new(name: &str, target: &str, profile: Profile) -> Self {
        Self {
            name: name.to_string(),
            target: target.to_string(),
            profile,
            think: (Duration::from_secs(1), Duration::from_secs(3)),
            thresholds: Vec::new(),
            abort_on_fail: false,
            window: Duration::from_secs(10),
            min_samples: 20,
            iteration_timeout: Duration::from_secs(120),
            graceful_stop: Duration::from_secs(30),
            progress: Some(Duration::from_secs(5)),
            policy: OriginPolicy::default(),
            shard: Shard::default(),
            start_at: None,
            machine: machine_name(),
        }
    }

    pub fn think(mut self, min: Duration, max: Duration) -> Self {
        self.think = (min, max.max(min));
        self
    }

    pub fn threshold(mut self, t: Threshold) -> Self {
        self.thresholds.push(t);
        self
    }

    pub fn abort_on_fail(mut self, on: bool) -> Self {
        self.abort_on_fail = on;
        self
    }

    pub fn iteration_timeout(mut self, t: Duration) -> Self {
        self.iteration_timeout = t;
        self
    }

    pub fn quiet(mut self) -> Self {
        self.progress = None;
        self
    }

    /// Run only this machine's slice of the load; see [`Shard`] and "Several machines" in the
    /// module docs. Save the result with [`LoadTest::run_mix_raw`] and [`LoadRun::write`], then
    /// merge.
    pub fn shard(mut self, shard: Shard) -> Self {
        self.shard = shard;
        self
    }

    /// Start at this wall-clock time (give every machine the same one). A machine that is
    /// late joins the profile where it is by then.
    pub fn start_at(mut self, at: SystemTime) -> Self {
        self.start_at = Some(at);
        self
    }

    /// Allow a test environment that is not on the default list, e.g.
    /// `*.staging.example.org` or `https://downtime-test.example.org`.
    pub fn allow_origin(mut self, pattern: &str) -> Result<Self> {
        self.policy.allow.push(OriginPattern::parse(pattern)?);
        Ok(self)
    }

    /// Refuse to start when the target is not a test environment.
    pub fn check_target(&self) -> Result<()> {
        self.policy.check(&self.target).map_err(|why| {
            let why = why.replacen("pneumatic-mcp refuses", "refusing", 1);
            anyhow!(
                "load test `{}` will not run against {}: {why}. Load tests are for development \
                 and test environments only; allow one with LoadTest::allow_origin",
                self.name,
                self.target
            )
        })
    }

    /// Run with plain users only (one group named `users`). See [`Group::plain`].
    pub async fn run<F, Fut>(&self, scenario: F) -> Result<LoadReport>
    where
        F: Fn(Vu) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        self.run_mix(vec![Group::plain("users", scenario)]).await
    }

    /// Run with browser users only (one group named `users`). See [`Group::browser`].
    pub async fn run_browsers<F, Fut>(&self, browsers: Browsers, scenario: F) -> Result<LoadReport>
    where
        F: Fn(Vu) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        self.run_mix(vec![Group::browser("users", browsers, scenario)])
            .await
    }

    /// Run several groups of users at once; see the module docs. Browser groups launch
    /// their browsers on demand and close them at the end, after a check that their peaks fit
    /// in free memory together.
    pub async fn run_mix(&self, groups: Vec<Group>) -> Result<LoadReport> {
        Ok(self.run_mix_raw(groups).await?.report())
    }

    /// Like [`LoadTest::run_mix`], but returns the raw results: write them with
    /// [`LoadRun::write`] to merge with other machines' shards later.
    pub async fn run_mix_raw(&self, groups: Vec<Group>) -> Result<LoadRun> {
        self.check_target()?;
        if groups.is_empty() {
            bail!("load test `{}` has no groups of users", self.name);
        }
        if groups.len() > u8::MAX as usize {
            bail!("load test `{}`: at most 255 groups", self.name);
        }
        for (i, g) in groups.iter().enumerate() {
            if g.name.is_empty() || g.name.contains('/') {
                bail!("group name `{}` must be non-empty and have no `/`", g.name);
            }
            if groups[..i].iter().any(|o| o.name == g.name) {
                bail!("two groups are named `{}`", g.name);
            }
            let p = g.profile.as_ref().unwrap_or(&self.profile);
            if p.stages.is_empty() || p.duration().is_zero() {
                bail!("group `{}`: the profile has no duration", g.name);
            }
        }

        // all browser groups together must fit in memory
        let (mut need, mut browsers_needed) = (0.0, 0);
        let mut keep_free: f64 = 0.0;
        let mut check = false;
        for g in &groups {
            if let Some(b) = &g.browsers {
                let users = self
                    .shard
                    .max_users(g.profile.as_ref().unwrap_or(&self.profile).max_users());
                need += b.estimate_mb(users);
                browsers_needed += b.browsers_for(users);
                keep_free = keep_free.max(b.keep_free_mb);
                check |= !b.skip_memory_check;
            }
        }
        if check {
            let free = crate::memory::system_memory().available_mb - keep_free;
            if need > free {
                bail!(
                    "the browser users need about {:.1} GB at their peak ({browsers_needed} \
                     browsers) but only {:.1} GB is free after keeping {keep_free:.0} MB spare. \
                     Lower the peak, use plain (API) users for the bulk of the load, spread the \
                     users over several machines, or set Browsers::skip_memory_check",
                    need / 1024.0,
                    free.max(0.0) / 1024.0,
                );
            }
        }

        // a shared start: wait for it, or count from it when this machine is late
        let (started_at, start, late) = match self.start_at {
            None => (SystemTime::now(), Instant::now(), Duration::ZERO),
            Some(at) => {
                let total = groups
                    .iter()
                    .map(|g| g.profile.as_ref().unwrap_or(&self.profile).duration())
                    .max()
                    .unwrap_or_default();
                if let Ok(wait) = at.duration_since(SystemTime::now()) {
                    if self.progress.is_some() {
                        eprintln!(
                            "{}: waiting {} for the shared start at {} UTC",
                            self.shard,
                            clock(wait.as_secs_f64()),
                            report::utc_seconds(at)
                        );
                    }
                    tokio::time::sleep(wait).await;
                }
                let late = SystemTime::now().duration_since(at).unwrap_or_default();
                if late >= total {
                    bail!(
                        "the shared start was {} ago and the test only lasts {}: give a later \
                         start time",
                        clock(late.as_secs_f64()),
                        clock(total.as_secs_f64())
                    );
                }
                if late > Duration::from_secs(1) && self.progress.is_some() {
                    eprintln!(
                        "{}: {:.1} s late for the shared start; joining where the profile is now",
                        self.shard,
                        late.as_secs_f64()
                    );
                }
                let now = Instant::now();
                (at, now.checked_sub(late).unwrap_or(now), late)
            }
        };
        let rec = Arc::new(Recorder::new(
            start,
            groups.iter().map(|g| g.name.clone()).collect(),
        ));
        let mut runs: Vec<GroupRun> = groups
            .into_iter()
            .enumerate()
            .map(|(i, g)| {
                let profile = g.profile.unwrap_or_else(|| self.profile.clone());
                GroupRun {
                    env: VuEnv {
                        group: i as u8,
                        group_name: Arc::from(g.name.as_str()),
                        rec: rec.clone(),
                        scenario: g.scenario,
                        pool: g.browsers.map(|opts| {
                            Arc::new(BrowserPool {
                                opts,
                                slots: tokio::sync::Mutex::new(Vec::new()),
                            })
                        }),
                        think: g.think.unwrap_or(self.think),
                        timeout: self.iteration_timeout,
                        arrivals: profile.model.is_arrivals().then(ArrivalShared::new),
                    },
                    profile,
                    users: Vec::new(),
                    stopping: Vec::new(),
                    due: 0.0,
                    dispatched: 0,
                    last_good: 0,
                    last_tick: None,
                }
            })
            .collect();

        let r = self.execute(&mut runs, rec.clone(), start).await;
        let took = start.elapsed();
        let mut browsers = 0;
        for g in &runs {
            if let Some(p) = &g.env.pool {
                browsers += p.count().await;
                p.close().await;
            }
        }
        let broke = r?;
        let data = rec.with(std::mem::take);
        Ok(LoadRun {
            format: RUN_FORMAT,
            name: self.name.clone(),
            target: self.target.clone(),
            kind: self.profile.kind,
            thresholds: self.thresholds.clone(),
            shards: self.shard.count,
            groups: runs
                .iter()
                .map(|g| RunGroup {
                    name: g.env.group_name.to_string(),
                    profile: g.profile.clone(),
                    browser: g.env.pool.is_some(),
                })
                .collect(),
            started_ms: started_at
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0),
            duration_s: took.as_secs_f64(),
            machines: vec![Machine {
                name: self.machine.clone(),
                shard: self.shard.index,
                late_ms: late.as_millis() as u64,
                browsers,
                duration_s: took.as_secs_f64(),
            }],
            broke,
            data,
        })
    }

    async fn execute(
        &self,
        runs: &mut [GroupRun],
        rec: Arc<Recorder>,
        start: Instant,
    ) -> Result<Option<Break>> {
        let breakpoint = runs.iter().any(|g| g.profile.kind == Kind::Breakpoint);
        let live: Vec<Threshold> = self
            .thresholds
            .iter()
            .filter(|t| t.is_live())
            .cloned()
            .collect();
        if breakpoint && live.is_empty() {
            bail!(
                "a breakpoint test needs a latency, error-rate or drop threshold to know when to stop"
            );
        }
        let abort_on_fail = self.abort_on_fail || breakpoint;
        let total = runs
            .iter()
            .map(|g| g.profile.duration())
            .max()
            .unwrap_or_default();

        if self.progress.is_some() {
            eprintln!(
                "load test `{}` ({}){}:",
                self.name,
                clock(total.as_secs_f64()),
                if self.shard.is_whole() {
                    String::new()
                } else {
                    format!(
                        ", {} on {}: 1/{} of the load below",
                        self.shard, self.machine, self.shard.count
                    )
                }
            );
            for g in runs.iter() {
                let name = if runs.len() > 1 {
                    format!("`{}`: ", g.env.group_name)
                } else {
                    String::new()
                };
                eprintln!(
                    "  {name}{} {}, peak {} {}\n{}",
                    if g.env.pool.is_some() {
                        "browser users,"
                    } else {
                        "plain users,"
                    },
                    g.profile.kind.label(),
                    g.profile.peak(),
                    g.profile.model.unit(),
                    g.profile.describe().trim_end()
                );
            }
        }

        // the machine running the users: CPU and free memory once a second
        let host_stop = Arc::new(AtomicBool::new(false));
        let host_thread = {
            let stop = host_stop.clone();
            let rec = rec.clone();
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let cpu = crate::memory::cpu_busy_percent(Duration::from_secs(1));
                    let mem = crate::memory::system_memory().available_mb;
                    let t = start.elapsed().as_secs() as u32;
                    rec.with(|r| {
                        r.host.push(HostSample {
                            machine: 0,
                            t,
                            cpu,
                            available_mb: mem,
                        })
                    });
                }
            })
        };

        let mut next_id = 1usize;
        let mut last_progress = Instant::now();
        let mut last_check = Instant::now();
        let mut prev_t = Duration::ZERO;
        let mut broke: Option<Break> = None;

        loop {
            let t = start.elapsed();
            if t >= total {
                break;
            }
            let dt = t.saturating_sub(prev_t).as_secs_f64();
            prev_t = t;

            for g in runs.iter_mut() {
                let ended = t >= g.profile.duration();
                let (whole, _) = g.profile.level_at(t);
                let level = self.shard.level(whole, g.profile.model);
                let target = if ended { 0 } else { level.round() as usize };
                match (g.env.arrivals.clone(), g.profile.model) {
                    (Some(a), Model::Arrivals { max_users }) => {
                        let max_users = self.shard.max_users(max_users);
                        g.users.retain(|h| !h.task.is_finished());
                        if !ended {
                            g.due += level * dt;
                        }
                        while (g.dispatched as f64) < g.due.floor() {
                            g.dispatched += 1;
                            if a.free() > 0 {
                                a.work.add_permits(1);
                            } else if g.users.len() < max_users {
                                g.users.push(spawn_vu(&g.env, self.shard.user_id(next_id)));
                                next_id += 1;
                                a.work.add_permits(1);
                            } else {
                                // every user is busy: the arrival is lost, as a real visitor
                                // who finds no free line is
                                let ms = rec.ms_since_start(Instant::now());
                                rec.with(|r| r.drops.push((ms, g.env.group)));
                            }
                        }
                    }
                    _ => {
                        // grow: new users start right away (that is the point of a spike)
                        while g.users.len() < target {
                            g.users.push(spawn_vu(&g.env, self.shard.user_id(next_id)));
                            next_id += 1;
                        }
                        // shrink: the newest users finish their iteration and leave
                        while g.users.len() > target {
                            let h = g.users.pop().expect("len > target >= 0");
                            h.tell_stop();
                            g.stopping.push(h);
                        }
                        // a user whose task ended on its own (setup failed) is replaced
                        g.users.retain(|h| !h.task.is_finished());
                    }
                }
                g.stopping.retain(|h| !h.task.is_finished());

                let sec = t.as_secs() as u32;
                if g.last_tick != Some(sec) {
                    g.last_tick = Some(sec);
                    let tick = Tick {
                        t: sec,
                        group: g.env.group,
                        // the whole test's plan, so merged shards add up to it
                        target: if ended { 0 } else { whole.round() as usize },
                        active: g.active(),
                        pool: g.users.len(),
                    };
                    rec.with(|r| r.ticks.push(tick));
                }
            }

            if abort_on_fail && last_check.elapsed() >= Duration::from_secs(1) {
                last_check = Instant::now();
                match self.live_check(&rec, t, &live) {
                    Some(reason) => {
                        let (_, stage) = runs[0].profile.level_at(t);
                        broke = Some(Break {
                            at_s: t.as_secs_f64(),
                            stage: runs[0].profile.stages[stage].name.clone(),
                            reason,
                            loads: runs
                                .iter()
                                .map(|g| GroupLoad {
                                    group: g.env.group_name.to_string(),
                                    unit: g.profile.model.unit().to_string(),
                                    at_break: g.load_now(
                                        self.shard
                                            .level(g.profile.level_at(t).0, g.profile.model)
                                            .round()
                                            as usize,
                                    ),
                                    last_good: g.last_good,
                                })
                                .collect(),
                        });
                        if self.progress.is_some() {
                            eprintln!(
                                "[{}] stopping: {}",
                                clock(t.as_secs_f64()),
                                broke.as_ref().map(|b| b.reason.as_str()).unwrap_or("")
                            );
                        }
                        break;
                    }
                    None => {
                        for g in runs.iter_mut() {
                            let share = self.shard.level(g.profile.level_at(t).0, g.profile.model);
                            let now = g.load_now(share.round() as usize);
                            g.last_good = g.last_good.max(now);
                        }
                    }
                }
            }

            if let Some(every) = self.progress
                && last_progress.elapsed() >= every
            {
                last_progress = Instant::now();
                eprintln!("{}", self.progress_line(&rec, t, runs));
            }

            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        // wind down: every user finishes its iteration, then the stragglers are cut off
        let mut all: Vec<VuHandle> = Vec::new();
        for g in runs.iter_mut() {
            if let Some(a) = &g.env.arrivals {
                a.work.close();
            }
            for h in g.users.iter().chain(&g.stopping) {
                h.tell_stop();
            }
            all.append(&mut g.users);
            all.append(&mut g.stopping);
        }
        let deadline = Instant::now() + self.graceful_stop;
        while all.iter().any(|h| !h.task.is_finished()) && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let mut interrupted = 0;
        for h in all {
            if !h.task.is_finished() {
                interrupted += 1;
                tracing::debug!("load test: user {} cut off at the end", h.id);
                h.task.abort();
            }
            let _ = h.task.await;
        }
        rec.with(|r| r.interrupted = interrupted);
        host_stop.store(true, Ordering::Relaxed);
        let _ = tokio::task::spawn_blocking(move || host_thread.join()).await;
        Ok(broke)
    }

    /// The first live threshold that fails over the last `window`, in words.
    fn live_check(&self, rec: &Recorder, now: Duration, live: &[Threshold]) -> Option<String> {
        let from = now.saturating_sub(self.window).as_millis() as u32;
        // None: the rule names a group that does not exist (nothing to check)
        let group_of = |r: &Recorded, name: &Option<String>| -> Option<Option<u8>> {
            match name {
                None => Some(None),
                Some(n) => r.groups.iter().position(|g| g == n).map(|i| Some(i as u8)),
            }
        };
        rec.with(|r| {
            let recent: Vec<&Sample> = r
                .samples
                .iter()
                .rev()
                .take_while(|s| s.t_ms >= from)
                .collect();
            for t in live {
                match t {
                    Threshold::Latency {
                        step,
                        percentile,
                        max,
                    } => {
                        let mut v: Vec<f64> = recent
                            .iter()
                            .filter(|s| s.step != ITERATION)
                            .filter(|s| match step {
                                Some(spec) => {
                                    let (g, name) = &r.steps[s.step as usize];
                                    step_matches(spec, &r.groups[*g as usize], name)
                                }
                                None => true,
                            })
                            .map(|s| s.ms as f64)
                            .collect();
                        if v.len() < self.min_samples {
                            continue;
                        }
                        let p = percentile_of(&mut v, *percentile);
                        if p > max.as_secs_f64() * 1000.0 {
                            return Some(format!(
                                "{} broke: {:.0} ms over the last {} s",
                                t.label(),
                                p,
                                self.window.as_secs()
                            ));
                        }
                    }
                    Threshold::ErrorRate { max, group } => {
                        let Some(g) = group_of(r, group) else {
                            continue;
                        };
                        let its: Vec<&&Sample> = recent
                            .iter()
                            .filter(|s| s.step == ITERATION && g.is_none_or(|g| s.group == g))
                            .collect();
                        if its.len() < self.min_samples {
                            continue;
                        }
                        let failed = its.iter().filter(|s| !s.ok).count();
                        let rate = failed as f64 / its.len() as f64;
                        if rate > *max {
                            return Some(format!(
                                "{} broke: {}% of iterations failed over the last {} s",
                                t.label(),
                                fmt_num(rate * 100.0),
                                self.window.as_secs()
                            ));
                        }
                    }
                    Threshold::Dropped { max, group } => {
                        let Some(g) = group_of(r, group) else {
                            continue;
                        };
                        let dropped = r
                            .drops
                            .iter()
                            .rev()
                            .take_while(|(t, _)| *t >= from)
                            .filter(|(_, dg)| g.is_none_or(|g| *dg == g))
                            .count();
                        let started = recent
                            .iter()
                            .filter(|s| s.step == ITERATION && g.is_none_or(|g| s.group == g))
                            .count();
                        let planned = dropped + started;
                        if planned < self.min_samples {
                            continue;
                        }
                        let share = dropped as f64 / planned as f64;
                        if share > *max {
                            return Some(format!(
                                "{} broke: {}% of arrivals dropped over the last {} s",
                                t.label(),
                                fmt_num(share * 100.0),
                                self.window.as_secs()
                            ));
                        }
                    }
                    _ => {}
                }
            }
            None
        })
    }

    fn progress_line(&self, rec: &Recorder, t: Duration, runs: &[GroupRun]) -> String {
        // iterations that finished in the last 5 s (an iteration can take up to the timeout)
        let from = t.saturating_sub(Duration::from_secs(5)).as_millis() as u32;
        let horizon = from.saturating_sub(self.iteration_timeout.as_millis() as u32);
        let mut parts = Vec::new();
        for g in runs {
            let (its, failed, mut lat, dropped) = rec.with(|r| {
                let mut its = 0;
                let mut failed = 0;
                let mut lat = Vec::new();
                for s in r.samples.iter().rev().take_while(|s| s.t_ms >= horizon) {
                    if s.step == ITERATION && s.group == g.env.group && s.t_ms + s.ms as u32 >= from
                    {
                        its += 1;
                        if !s.ok {
                            failed += 1;
                        }
                        if !s.first {
                            lat.push(s.ms as f64);
                        }
                    }
                }
                let dropped = r
                    .drops
                    .iter()
                    .rev()
                    .take_while(|(t, _)| *t >= from)
                    .filter(|(_, dg)| *dg == g.env.group)
                    .count();
                (its, failed, lat, dropped)
            });
            let p95 = if lat.is_empty() {
                "-".to_string()
            } else {
                format!("{:.0} ms", percentile_of(&mut lat, 95.0))
            };
            let (whole, stage) = g.profile.level_at(t);
            let target = self.shard.level(whole, g.profile.model).round() as usize;
            let load = match g.profile.model {
                Model::Users => format!("users {}/{target}", g.users.len()),
                Model::Arrivals { .. } => {
                    format!("plan {target}/s  busy {}/{}", g.active(), g.users.len())
                }
            };
            let name = if runs.len() > 1 {
                format!("{} ", g.env.group_name)
            } else {
                String::new()
            };
            let stage = g
                .profile
                .stages
                .get(stage)
                .map(|s| s.name.as_str())
                .unwrap_or("");
            parts.push(format!(
                "{name}{stage:<10} {load}  {:.1} it/s  iteration p95 {p95}  failed {failed}{}",
                its as f64 / 5.0,
                if dropped > 0 {
                    format!("  dropped {dropped}")
                } else {
                    String::new()
                }
            ));
        }
        format!("[{}] {}", clock(t.as_secs_f64()), parts.join("  |  "))
    }
}

/// Load of one group when a breakpoint (or `abort_on_fail`) run stopped.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GroupLoad {
    pub group: String,
    /// `users` or `it/s`
    pub unit: String,
    pub at_break: usize,
    /// most load seen while every live threshold still held
    pub last_good: usize,
}

/// Where a breakpoint (or `abort_on_fail`) run stopped.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Break {
    pub at_s: f64,
    /// stage of the first group
    pub stage: String,
    pub reason: String,
    pub loads: Vec<GroupLoad>,
}

/// Nearest-rank percentile; sorts `v`.
pub(crate) fn percentile_of(v: &mut [f64], p: f64) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    let rank = ((p / 100.0) * v.len() as f64).ceil() as usize;
    v[rank.clamp(1, v.len()) - 1]
}

mod secs {
    use serde::{Deserialize, Deserializer, Serializer};
    use std::time::Duration;

    pub fn serialize<S: Serializer>(d: &Duration, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_f64(d.as_secs_f64())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Duration, D::Error> {
        Ok(crate::dbcheck::secs(f64::deserialize(d)?))
    }
}

impl LoadReport {
    pub fn write_json(&self, path: impl AsRef<Path>) -> Result<()> {
        write_file(
            path.as_ref(),
            serde_json::to_string_pretty(self)?.as_bytes(),
        )
    }

    pub fn write_html(&self, path: impl AsRef<Path>) -> Result<()> {
        write_file(path.as_ref(), self.html().as_bytes())
    }

    pub fn write_markdown(&self, path: impl AsRef<Path>) -> Result<()> {
        write_file(path.as_ref(), self.markdown().as_bytes())
    }

    /// JUnit XML with one test case per threshold, for CI.
    pub fn write_junit(&self, path: impl AsRef<Path>) -> Result<()> {
        self.test_run().write_junit(path)
    }
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(dir) = path.parent()
        && !dir.as_os_str().is_empty()
    {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, bytes).with_context(|| format!("writing {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::FutureExt as _;

    #[test]
    fn stages_interpolate() {
        let p = Profile::load(
            10,
            Duration::from_secs(10),
            Duration::from_secs(10),
            Duration::from_secs(10),
        );
        assert_eq!(p.target_at(Duration::ZERO), (0, 0));
        assert_eq!(p.target_at(Duration::from_secs(5)), (5, 0));
        assert_eq!(p.target_at(Duration::from_secs(15)), (10, 1));
        assert_eq!(p.target_at(Duration::from_secs(25)), (5, 2));
        assert_eq!(p.duration(), Duration::from_secs(30));
        assert_eq!(p.peak(), 10);
    }

    #[test]
    fn spike_jumps_and_returns() {
        let p = Profile::spike(2, 20);
        // zero-length first stage: the baseline users are there from the first second
        assert_eq!(p.target_at(Duration::ZERO).0, 2);
        assert_eq!(p.target_at(Duration::from_secs(30)).0, 2);
        assert_eq!(p.target_at(Duration::from_secs(90)).0, 20);
        let end = p.duration() - Duration::from_secs(1);
        assert_eq!(p.target_at(end).0, 2);
        assert_eq!(p.stages[p.target_at(end).1].name, "recovery");
        assert!(p.describe().contains("2 -> 20 users"));
        let a = p.arrivals(50);
        assert!(a.describe().contains("2 -> 20 it/s"), "{}", a.describe());
        assert_eq!(a.max_users(), 50);
    }

    #[test]
    fn stress_is_a_staircase() {
        let p = Profile::stress(5, 5, 3, Duration::from_secs(60));
        assert_eq!(p.peak(), 20);
        assert_eq!(p.target_at(Duration::from_secs(30)).0, 5);
        assert_eq!(p.target_at(Duration::from_secs(90)).0, 10);
        assert_eq!(p.target_at(Duration::from_secs(210)).0, 20);
    }

    #[test]
    fn percentiles() {
        let mut v: Vec<f64> = (1..=100).map(f64::from).collect();
        assert_eq!(percentile_of(&mut v, 50.0), 50.0);
        assert_eq!(percentile_of(&mut v, 95.0), 95.0);
        assert_eq!(percentile_of(&mut v, 100.0), 100.0);
        assert_eq!(percentile_of(&mut [7.0], 99.0), 7.0);
    }

    #[test]
    fn step_specs() {
        assert!(step_matches("search", "api", "search"));
        assert!(step_matches("api/search", "api", "search"));
        assert!(!step_matches("browser/search", "api", "search"));
        assert!(!step_matches("apisearch", "api", "search"));
    }

    #[test]
    fn production_targets_are_refused() {
        let t = LoadTest::new(
            "x",
            "https://downtime-prod.example.org",
            Profile::spike(1, 2),
        );
        let e = t.check_target().unwrap_err().to_string();
        assert!(e.contains("production"), "{e}");
        assert!(
            LoadTest::new("x", "http://localhost:5000", Profile::spike(1, 2))
                .check_target()
                .is_ok()
        );
        let other = LoadTest::new("x", "https://app.staging.example.org", Profile::spike(1, 2));
        assert!(other.check_target().is_err());
        assert!(
            other
                .allow_origin("*.staging.example.org")
                .unwrap()
                .check_target()
                .is_ok()
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn shards_merge_into_one_report() {
        let ids = Arc::new(Mutex::new(std::collections::BTreeSet::new()));
        let at = SystemTime::now() + Duration::from_millis(300);
        let shard = |i: usize| {
            let ids = ids.clone();
            let mut t = LoadTest::new(
                "unit",
                "http://localhost",
                Profile::constant(5, Duration::from_secs(2)),
            )
            .think(Duration::from_millis(20), Duration::from_millis(40))
            .threshold(Threshold::p95("work", Duration::from_secs(1)))
            .shard(Shard::new(i, 2).unwrap())
            .start_at(at)
            .quiet();
            t.machine = format!("m{i}");
            async move {
                t.run_mix_raw(vec![Group::plain("users", move |vu| {
                    ids.lock().unwrap().insert(vu.id());
                    async move {
                        vu.step(
                            "work",
                            tokio::time::sleep(Duration::from_millis(10)).map(Ok),
                        )
                        .await
                    }
                })])
                .await
                .unwrap()
            }
        };
        let (a, b) = tokio::join!(shard(1), shard(2));
        // 5 users over 2 machines: 3 and 2, with ids that never collide
        assert_eq!(*ids.lock().unwrap(), (1..=5).collect());
        assert!(a.machines[0].late_ms < 1000, "{:?}", a.machines);

        let part = a.report();
        assert_eq!(part.groups[0].peak_active, 3);
        assert_eq!(part.missing_shards, vec![2]);
        assert!(
            part.notes.iter().any(|n| n.contains("shard 1 of 2 only")),
            "{:?}",
            part.notes
        );

        let dir = std::env::temp_dir().join(format!("pneumatic-load-merge-{}", std::process::id()));
        a.write(dir.join("a.json")).unwrap();
        b.write(dir.join("b.json")).unwrap();
        let whole = merge_files(&[dir.join("a.json"), dir.join("b.json")]).unwrap();
        let (ia, ib) = (a.data.samples.len(), b.data.samples.len());
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(whole.machines.len(), 2);
        assert!(whole.missing_shards.is_empty());
        assert_eq!(whole.groups[0].peak_active, 5, "{:?}", whole.groups[0]);
        assert_eq!(whole.groups[0].peak_target, 5);
        assert_eq!(
            whole.totals.iterations,
            a.report().totals.iterations + b.report().totals.iterations
        );
        let work = whole.steps.iter().find(|s| s.name == "work").unwrap();
        assert_eq!(work.count * 2, ia + ib, "named steps and iterations");
        assert!(whole.markdown().contains("from 2 machines"));
        assert!(whole.passed(), "{}", whole.markdown());
        assert!(whole.html().contains("<th>Machine</th>"));

        // a shard twice, or another test's shard, is refused
        let twice = LoadRun::merge(vec![a.clone(), a.clone()]).unwrap_err();
        assert!(twice.to_string().contains("appears twice"), "{twice}");
        let mut other = b.clone();
        other.name = "another test".into();
        assert!(LoadRun::merge(vec![a.clone(), other]).is_err());
        let mut early = b;
        early.started_ms -= 60_000;
        assert!(LoadRun::merge(vec![a, early]).is_err());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn plain_users_follow_the_profile() {
        let profile = Profile::custom(vec![
            Stage::new("start", Duration::ZERO, 3),
            Stage::new("steady", Duration::from_secs(2), 3),
            Stage::new("more", Duration::ZERO, 6),
            Stage::new("more", Duration::from_secs(2), 6),
        ]);
        let test = LoadTest::new("unit", "http://localhost", profile)
            .think(Duration::from_millis(20), Duration::from_millis(40))
            .threshold(Threshold::p95("work", Duration::from_secs(1)))
            .threshold(Threshold::error_rate(0.5))
            .quiet();
        let report = test
            .run(|vu| async move {
                vu.step("work", async {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    if vu.id() == 1 && vu.iteration() % 4 == 0 {
                        bail!("synthetic failure");
                    }
                    Ok(())
                })
                .await
            })
            .await
            .unwrap();
        let g = &report.groups[0];
        assert_eq!(g.peak_active, 6);
        assert!(report.totals.iterations > 50, "{:?}", report.totals);
        assert!(report.totals.failed > 0);
        assert_eq!(report.errors.len(), 1);
        assert!(
            report.errors[0]
                .message
                .starts_with("work: synthetic failure")
        );
        let work = report.steps.iter().find(|s| s.name == "work").unwrap();
        assert!(work.p95_ms >= 10.0 && work.p95_ms < 500.0, "{work:?}");
        assert_eq!(g.phases.len(), 2, "{:?}", g.phases);
        assert!(report.passed(), "{}", report.markdown());
        assert!(report.html().contains("<svg"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn arrivals_keep_their_pace() {
        let test = LoadTest::new(
            "arrivals",
            "http://localhost",
            Profile::arrival_rate(40, Duration::from_secs(3), 10),
        )
        .threshold(Threshold::dropped(0.0))
        .quiet();
        let report = test
            .run(|vu| async move {
                vu.step(
                    "call",
                    tokio::time::sleep(Duration::from_millis(20)).map(Ok),
                )
                .await
            })
            .await
            .unwrap();
        let g = &report.groups[0];
        // 40/s for 3 s, give or take the first and last tick
        assert!(
            (100..=125).contains(&report.totals.iterations),
            "{:?}",
            report.totals
        );
        assert_eq!(g.dropped, 0);
        // 40/s x 20 ms needs about one user; far fewer than the 10 allowed
        assert!(g.peak_pool <= 6, "{}", g.peak_pool);
        assert!(report.passed(), "{}", report.markdown());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn arrivals_drop_when_users_run_out() {
        // 50/s, each iteration 200 ms, at most 4 users: room for about 20/s
        let test = LoadTest::new(
            "drops",
            "http://localhost",
            Profile::arrival_rate(50, Duration::from_secs(2), 4),
        )
        .threshold(Threshold::dropped(0.05))
        .quiet();
        let report = test
            .run(|_vu| async move {
                tokio::time::sleep(Duration::from_millis(200)).await;
                Ok(())
            })
            .await
            .unwrap();
        let g = &report.groups[0];
        assert_eq!(g.peak_pool, 4);
        assert!(g.dropped > 40, "{} dropped", g.dropped);
        assert!(!report.passed());
        assert!(report.markdown().contains("dropped"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn groups_run_side_by_side() {
        let test = LoadTest::new(
            "mix",
            "http://localhost",
            Profile::constant(4, Duration::from_secs(2)),
        )
        .think(Duration::from_millis(10), Duration::from_millis(20))
        .threshold(Threshold::p95("slow/work", Duration::from_millis(500)))
        .threshold(Threshold::p95("fast/work", Duration::from_millis(5)))
        .quiet();
        let report = test
            .run_mix(vec![
                Group::plain("fast", |vu| async move {
                    vu.step("work", async { Ok(()) }).await
                }),
                Group::plain("slow", |vu| async move {
                    assert_eq!(vu.group(), "slow");
                    vu.step(
                        "work",
                        tokio::time::sleep(Duration::from_millis(50)).map(Ok),
                    )
                    .await
                })
                .profile(Profile::arrival_rate(10, Duration::from_secs(2), 5)),
            ])
            .await
            .unwrap();
        assert_eq!(report.groups.len(), 2);
        assert_eq!(report.groups[0].peak_active, 4);
        assert!(report.groups[1].model.is_arrivals());
        let slow = report
            .steps
            .iter()
            .find(|s| s.group == "slow" && s.name == "work")
            .unwrap();
        assert!(slow.p50_ms >= 45.0, "{slow:?}");
        assert!(
            report
                .thresholds
                .iter()
                .all(|t| t.verdict == Verdict::Passed),
            "{}",
            report.markdown()
        );
        assert!(report.markdown().contains("slow"));
        assert_eq!(report.html().matches(r#"class="charts""#).count(), 2);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn breakpoint_stops_when_latency_breaks() {
        // a shared resource that gets slower with every concurrent user
        let busy = Arc::new(AtomicUsize::new(0));
        let test = LoadTest::new(
            "bp",
            "http://localhost",
            Profile::breakpoint(40, Duration::from_secs(20)),
        )
        .think(Duration::from_millis(10), Duration::from_millis(20))
        .threshold(Threshold::p95("call", Duration::from_millis(60)))
        .threshold(Threshold::capacity(2))
        .quiet();
        let report = test
            .run(move |vu| {
                let busy = busy.clone();
                async move {
                    vu.step("call", async {
                        let n = busy.fetch_add(1, Ordering::SeqCst) + 1;
                        tokio::time::sleep(Duration::from_millis(5 * n as u64)).await;
                        busy.fetch_sub(1, Ordering::SeqCst);
                        Ok(())
                    })
                    .await
                }
            })
            .await
            .unwrap();
        let b = report.broke_at.as_ref().expect("should break");
        assert!(b.loads[0].at_break < 40, "{b:?}");
        assert!(report.duration_s < 19.0);
        assert!(report.passed(), "{}", report.markdown());
    }
}
