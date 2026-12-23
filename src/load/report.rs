//! What a load test measured: per step, and per group per stage and per second, judged by the
//! thresholds.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::{
    Break, HostSample, ITERATION, Kind, LoadRun, Model, Profile, Recorded, Sample, Stage,
    Threshold, clock, fmt_num, percentile_of, step_matches,
};
use crate::report::{TestResult, TestRun};

/// CPU at or above this share means the machine running the users was the bottleneck.
const CPU_BUSY: f32 = 90.0;

/// Free memory below this means the machine running the users was short of memory.
const LOW_MEMORY_MB: f64 = 500.0;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoadReport {
    pub name: String,
    pub target: String,
    /// Kind of the test's own profile.
    pub kind: Kind,
    /// Some group ran a breakpoint profile: the run was meant to stop.
    pub breakpoint: bool,
    /// Unix seconds
    pub started: u64,
    pub duration_s: f64,
    pub planned_s: f64,
    pub groups: Vec<GroupReport>,
    /// All groups together.
    pub totals: Totals,
    /// Every named step of every group, then each group's whole iteration.
    pub steps: Vec<StepStats>,
    /// Distinct errors, most frequent first (personal data masked).
    pub errors: Vec<ErrorCount>,
    pub thresholds: Vec<ThresholdResult>,
    pub broke_at: Option<Break>,
    /// All machines that ran users, together (the worst CPU, the lowest free memory).
    pub generator: Generator,
    /// How many shards the test was split into (1: one machine ran it all).
    pub shards: usize,
    /// Each machine that ran a shard.
    pub machines: Vec<MachineStats>,
    /// Shards with no results in this report.
    pub missing_shards: Vec<usize>,
    pub notes: Vec<String>,
}

/// One machine of a (possibly sharded) run.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MachineStats {
    pub name: String,
    pub shard: usize,
    /// how long after the shared start it began
    pub late_ms: u64,
    pub browsers: usize,
    pub cpu_max: Option<f32>,
    pub cpu_busy_s: usize,
    pub min_available_mb: Option<f64>,
}

/// One group of users.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupReport {
    pub name: String,
    pub browser: bool,
    pub kind: Kind,
    pub model: Model,
    /// `users` or `it/s`: what the targets count
    pub unit: String,
    pub stages: Vec<Stage>,
    /// highest planned target
    pub peak_target: usize,
    /// most users running (users model) or busy (arrivals) at once
    pub peak_active: usize,
    /// most users alive at once
    pub peak_pool: usize,
    pub totals: Totals,
    /// arrivals that found every user busy
    pub dropped: usize,
    /// Stages with the same name merged, in order.
    pub phases: Vec<PhaseStats>,
    pub timeline: Vec<Second>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Totals {
    pub iterations: usize,
    pub failed: usize,
    pub error_rate: f64,
    pub per_s: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StepStats {
    pub group: String,
    pub name: String,
    pub count: usize,
    pub failed: usize,
    pub min_ms: f64,
    pub avg_ms: f64,
    pub p50_ms: f64,
    pub p90_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub max_ms: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PhaseStats {
    pub name: String,
    pub start_s: f64,
    pub end_s: f64,
    /// highest target in the phase (users, or it/s for arrivals)
    pub load: usize,
    pub reached: bool,
    pub iterations: usize,
    pub failed: usize,
    pub error_rate: f64,
    pub per_s: f64,
    pub dropped: usize,
    /// time of the iterations started in the phase (the user's whole task), users' first
    /// iterations left out
    pub p50_ms: Option<f64>,
    pub p95_ms: Option<f64>,
    pub p99_ms: Option<f64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Second {
    pub t: u32,
    /// planned users, or planned iterations per second for arrivals
    pub target: usize,
    /// users running (users model) or busy (arrivals)
    pub active: usize,
    /// users alive
    pub pool: usize,
    /// iterations that started in this second and finished
    pub iterations: usize,
    pub failed: usize,
    pub dropped: usize,
    /// p95 time of the iterations started in this second
    pub p95_ms: Option<f64>,
    /// CPU of the machine running the users
    pub cpu: Option<f32>,
    pub available_mb: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ErrorCount {
    pub group: String,
    /// `step: message` (`group/step: message` with several groups)
    pub message: String,
    pub count: usize,
    pub first_at_s: f64,
    pub first_vu: usize,
    pub stage: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Passed,
    Failed,
    /// The run has nothing to judge it on (e.g. recovery without a spike profile).
    NotApplicable,
    /// Breakpoint tests: the rule decided when to stop, it is not judged.
    StopCondition,
}

impl Verdict {
    fn ok(self) -> bool {
        self != Verdict::Failed
    }

    fn label(self) -> &'static str {
        match self {
            Verdict::Passed => "passed",
            Verdict::Failed => "failed",
            Verdict::NotApplicable => "n/a",
            Verdict::StopCondition => "stop rule",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Verdict::Passed => "✓",
            Verdict::Failed => "✗",
            Verdict::NotApplicable => "–",
            Verdict::StopCondition => "■",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThresholdResult {
    pub rule: Threshold,
    pub label: String,
    pub verdict: Verdict,
    pub observed: String,
}

/// The machine that ran the users.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Generator {
    pub browsers: usize,
    pub setup_p95_ms: Option<f64>,
    pub setup_failed: usize,
    pub cpu_max: Option<f32>,
    /// seconds with CPU at or above 90 %
    pub cpu_busy_s: usize,
    pub min_available_mb: Option<f64>,
    /// users still mid-iteration when the graceful stop ran out
    pub interrupted: usize,
}

fn stats(group: &str, name: &str, v: &mut [f64], failed: usize) -> StepStats {
    if v.is_empty() {
        return StepStats {
            group: group.to_string(),
            name: name.to_string(),
            failed,
            ..Default::default()
        };
    }
    let sum: f64 = v.iter().sum();
    let n = v.len();
    StepStats {
        group: group.to_string(),
        name: name.to_string(),
        count: n,
        failed,
        avg_ms: sum / n as f64,
        p50_ms: percentile_of(v, 50.0),
        p90_ms: percentile_of(v, 90.0),
        p95_ms: percentile_of(v, 95.0),
        p99_ms: percentile_of(v, 99.0),
        // sorted by the percentile calls
        min_ms: v[0],
        max_ms: v[n - 1],
    }
}

fn ratio(a: usize, b: usize) -> f64 {
    if b == 0 { 0.0 } else { a as f64 / b as f64 }
}

fn totals(iterations: usize, failed: usize, duration_s: f64) -> Totals {
    Totals {
        iterations,
        failed,
        error_rate: ratio(failed, iterations),
        per_s: if duration_s > 0.0 {
            iterations as f64 / duration_s
        } else {
            0.0
        },
    }
}

/// Stage index for a time, by a profile's spans.
fn stage_of(spans: &[(f64, f64)], t_ms: u32) -> usize {
    let t = t_ms as f64 / 1000.0;
    spans
        .iter()
        .position(|(a, b)| t >= *a && t < *b)
        .unwrap_or(spans.len().saturating_sub(1))
}

pub(super) fn build(run: &LoadRun) -> LoadReport {
    let data = &run.data;
    let groups: Vec<(Profile, bool)> = run
        .groups
        .iter()
        .map(|g| (g.profile.clone(), g.browser))
        .collect();
    let duration_s = run.duration_s;

    // steps: named ones in order of first use, then each group's whole iteration
    let mut by_step: Vec<(Vec<f64>, usize)> = vec![(Vec::new(), 0); data.steps.len()];
    let mut by_iter: Vec<(Vec<f64>, usize)> = vec![(Vec::new(), 0); groups.len()];
    for s in &data.samples {
        let e = if s.step == ITERATION {
            &mut by_iter[s.group as usize]
        } else {
            &mut by_step[s.step as usize]
        };
        e.0.push(s.ms as f64);
        if !s.ok {
            e.1 += 1;
        }
    }
    let mut steps: Vec<StepStats> = Vec::new();
    for (g, (iter, group)) in by_iter.iter_mut().zip(&data.groups).enumerate() {
        for (i, (sg, name)) in data.steps.iter().enumerate() {
            if *sg as usize == g {
                let failed = by_step[i].1;
                steps.push(stats(group, name, &mut by_step[i].0, failed));
            }
        }
        let failed = iter.1;
        steps.push(stats(group, "(whole iteration)", &mut iter.0, failed));
    }

    // per second, the busiest machine: the one whose own delay shows in the times
    let mut host: HashMap<u32, HostSample> = HashMap::new();
    for h in &data.host {
        let e = host.entry(h.t).or_insert(*h);
        e.cpu = match (e.cpu, h.cpu) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        e.available_mb = e.available_mb.min(h.available_mb);
    }
    let group_reports: Vec<GroupReport> = groups
        .iter()
        .enumerate()
        .map(|(i, (profile, browser))| {
            group_report(
                i as u8,
                &data.groups[i],
                profile,
                *browser,
                data,
                &host,
                duration_s,
            )
        })
        .collect();

    let iterations: usize = group_reports.iter().map(|g| g.totals.iterations).sum();
    let failed: usize = group_reports.iter().map(|g| g.totals.failed).sum();

    let mut errors: Vec<ErrorCount> = data
        .errors
        .iter()
        .map(|(m, e)| {
            let spans = groups[e.group as usize].0.spans();
            ErrorCount {
                group: data.groups[e.group as usize].clone(),
                message: m.clone(),
                count: e.count,
                first_at_s: e.first_ms as f64 / 1000.0,
                first_vu: e.first_vu,
                stage: groups[e.group as usize].0.stages[stage_of(&spans, e.first_ms)]
                    .name
                    .clone(),
            }
        })
        .collect();
    errors.sort_by(|a, b| {
        b.count
            .cmp(&a.count)
            .then(a.first_at_s.total_cmp(&b.first_at_s))
    });

    let machines: Vec<MachineStats> = run
        .machines
        .iter()
        .enumerate()
        .map(|(i, m)| {
            let mine = || data.host.iter().filter(move |h| h.machine as usize == i);
            let cpus: Vec<f32> = mine().filter_map(|h| h.cpu).collect();
            MachineStats {
                name: m.name.clone(),
                shard: m.shard,
                late_ms: m.late_ms,
                browsers: m.browsers,
                cpu_max: cpus.iter().copied().reduce(f32::max),
                cpu_busy_s: cpus.iter().filter(|&&c| c >= CPU_BUSY).count(),
                min_available_mb: mine().map(|h| h.available_mb).reduce(f64::min),
            }
        })
        .collect();
    let mut setup: Vec<f64> = data.setup_ms.iter().map(|&m| m as f64).collect();
    let generator = Generator {
        browsers: machines.iter().map(|m| m.browsers).sum(),
        setup_p95_ms: (!setup.is_empty()).then(|| percentile_of(&mut setup, 95.0)),
        setup_failed: data.setup_failed,
        cpu_max: machines.iter().filter_map(|m| m.cpu_max).reduce(f32::max),
        cpu_busy_s: machines.iter().map(|m| m.cpu_busy_s).max().unwrap_or(0),
        min_available_mb: machines
            .iter()
            .filter_map(|m| m.min_available_mb)
            .reduce(f64::min),
        interrupted: data.interrupted,
    };

    let mut report = LoadReport {
        name: run.name.clone(),
        target: run.target.clone(),
        kind: run.kind,
        breakpoint: groups.iter().any(|(p, _)| p.kind == Kind::Breakpoint),
        started: run.started_ms / 1000,
        duration_s,
        planned_s: groups
            .iter()
            .map(|(p, _)| p.duration().as_secs_f64())
            .fold(0.0, f64::max),
        groups: group_reports,
        totals: totals(iterations, failed, duration_s),
        steps,
        errors,
        thresholds: Vec::new(),
        broke_at: run.broke.clone(),
        generator,
        shards: run.shards,
        machines,
        missing_shards: run.missing(),
        notes: Vec::new(),
    };
    report.thresholds = run
        .thresholds
        .iter()
        .map(|t| judge(&report, t, data))
        .collect();
    report.notes = notes(&report);
    report
}

fn group_report(
    g: u8,
    name: &str,
    profile: &Profile,
    browser: bool,
    data: &Recorded,
    host: &HashMap<u32, super::HostSample>,
    duration_s: f64,
) -> GroupReport {
    let samples: Vec<&Sample> = data.samples.iter().filter(|s| s.group == g).collect();
    let drops: Vec<u32> = data
        .drops
        .iter()
        .filter(|(_, dg)| *dg == g)
        .map(|(t, _)| *t)
        .collect();
    // stages and seconds are judged by whole iterations: how long one user's task took.
    // First iterations usually sign in; leave them out unless there is nothing else.
    let skip_first = samples.iter().any(|s| s.step == ITERATION && !s.first);
    let is_latency = |s: &Sample| s.step == ITERATION && !(skip_first && s.first);

    let its: Vec<&&Sample> = samples.iter().filter(|s| s.step == ITERATION).collect();
    let failed = its.iter().filter(|s| !s.ok).count();

    // phases: stages merged by name
    let spans = profile.spans();
    let mut phase_of_stage = Vec::new();
    let mut phase_names: Vec<String> = Vec::new();
    for s in &profile.stages {
        let i = match phase_names.iter().position(|n| *n == s.name) {
            Some(i) => i,
            None => {
                phase_names.push(s.name.clone());
                phase_names.len() - 1
            }
        };
        phase_of_stage.push(i);
    }
    #[derive(Default)]
    struct Acc {
        lat: Vec<f64>,
        its: usize,
        failed: usize,
        dropped: usize,
    }
    let mut acc: Vec<Acc> = phase_names.iter().map(|_| Acc::default()).collect();
    for s in &samples {
        let p = phase_of_stage[stage_of(&spans, s.t_ms)];
        if s.step == ITERATION {
            acc[p].its += 1;
            if !s.ok {
                acc[p].failed += 1;
            }
        }
        if is_latency(s) {
            acc[p].lat.push(s.ms as f64);
        }
    }
    for &t in &drops {
        acc[phase_of_stage[stage_of(&spans, t)]].dropped += 1;
    }
    let phases: Vec<PhaseStats> = phase_names
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let mine: Vec<usize> = (0..spans.len())
                .filter(|&k| phase_of_stage[k] == i && spans[k].1 > spans[k].0)
                .collect();
            let start_s = mine.iter().map(|&k| spans[k].0).fold(f64::MAX, f64::min);
            let end_s = mine.iter().map(|&k| spans[k].1).fold(0.0, f64::max);
            let ran: f64 = mine
                .iter()
                .map(|&k| (spans[k].1.min(duration_s) - spans[k].0).max(0.0))
                .sum();
            let load = profile
                .stages
                .iter()
                .zip(&phase_of_stage)
                .filter(|(_, p)| **p == i)
                .map(|(s, _)| s.target)
                .max()
                .unwrap_or(0);
            let a = &mut acc[i];
            let some = !a.lat.is_empty();
            PhaseStats {
                name: name.clone(),
                start_s: if mine.is_empty() { 0.0 } else { start_s },
                end_s,
                load,
                reached: !mine.is_empty() && start_s < duration_s,
                iterations: a.its,
                failed: a.failed,
                error_rate: ratio(a.failed, a.its),
                per_s: if ran > 0.0 { a.its as f64 / ran } else { 0.0 },
                dropped: a.dropped,
                p50_ms: some.then(|| percentile_of(&mut a.lat, 50.0)),
                p95_ms: some.then(|| percentile_of(&mut a.lat, 95.0)),
                p99_ms: some.then(|| percentile_of(&mut a.lat, 99.0)),
            }
        })
        .filter(|p| p.end_s > p.start_s)
        .collect();

    // one row per second
    let secs = duration_s.ceil() as usize;
    let mut timeline: Vec<Second> = (0..secs)
        .map(|t| Second {
            t: t as u32,
            ..Default::default()
        })
        .collect();
    let mut lat_per_sec: Vec<Vec<f64>> = vec![Vec::new(); secs];
    for s in &samples {
        let t = (s.t_ms / 1000) as usize;
        if t >= secs {
            continue;
        }
        if s.step == ITERATION {
            timeline[t].iterations += 1;
            if !s.ok {
                timeline[t].failed += 1;
            }
        }
        if is_latency(s) {
            lat_per_sec[t].push(s.ms as f64);
        }
    }
    for &d in &drops {
        if let Some(row) = timeline.get_mut((d / 1000) as usize) {
            row.dropped += 1;
        }
    }
    let ticks: HashMap<u32, _> = data
        .ticks
        .iter()
        .filter(|k| k.group == g)
        .map(|k| (k.t, *k))
        .collect();
    let mut last = (0, 0, 0);
    for (row, lat) in timeline.iter_mut().zip(lat_per_sec.iter_mut()) {
        if let Some(k) = ticks.get(&row.t) {
            last = (k.target, k.active, k.pool);
        }
        (row.target, row.active, row.pool) = last;
        if !lat.is_empty() {
            row.p95_ms = Some(percentile_of(lat, 95.0));
        }
        if let Some(h) = host.get(&row.t) {
            row.cpu = h.cpu;
            row.available_mb = Some(h.available_mb);
        }
    }

    GroupReport {
        name: name.to_string(),
        browser,
        kind: profile.kind,
        model: profile.model,
        unit: profile.model.unit().to_string(),
        stages: profile.stages.clone(),
        peak_target: profile.peak(),
        peak_active: ticks.values().map(|k| k.active).max().unwrap_or(0),
        peak_pool: ticks.values().map(|k| k.pool).max().unwrap_or(0),
        totals: totals(its.len(), failed, duration_s),
        dropped: drops.len(),
        phases,
        timeline,
    }
}

fn judge(r: &LoadReport, t: &Threshold, data: &Recorded) -> ThresholdResult {
    let stop_rule = |ok: bool| match (r.breakpoint, ok) {
        (true, _) => Verdict::StopCondition,
        (false, true) => Verdict::Passed,
        (false, false) => Verdict::Failed,
    };
    let unknown = |g: &str| {
        (
            Verdict::Failed,
            format!(
                "there is no group `{g}` (groups: {})",
                r.groups
                    .iter()
                    .map(|g| g.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        )
    };
    let find = |g: &Option<String>| -> Result<Vec<&GroupReport>, String> {
        match g {
            None => Ok(r.groups.iter().collect()),
            Some(n) => r
                .groups
                .iter()
                .find(|x| x.name == *n)
                .map(|x| vec![x])
                .ok_or_else(|| n.clone()),
        }
    };

    let (verdict, observed) = match t {
        Threshold::Latency {
            step,
            percentile,
            max,
        } => {
            let has_steps = data.samples.iter().any(|s| s.step != ITERATION);
            let mut v: Vec<f64> = data
                .samples
                .iter()
                .filter(|s| match step {
                    Some(spec) => {
                        s.step != ITERATION && {
                            let (g, name) = &data.steps[s.step as usize];
                            step_matches(spec, &data.groups[*g as usize], name)
                        }
                    }
                    None if has_steps => s.step != ITERATION,
                    None => s.step == ITERATION,
                })
                .map(|s| s.ms as f64)
                .collect();
            if v.is_empty() {
                let seen: Vec<String> = data
                    .steps
                    .iter()
                    .map(|(g, s)| {
                        if r.groups.len() > 1 {
                            format!("{}/{s}", data.groups[*g as usize])
                        } else {
                            s.clone()
                        }
                    })
                    .collect();
                (
                    Verdict::Failed,
                    format!(
                        "no samples for step `{}` (steps seen: {})",
                        step.as_deref().unwrap_or("*"),
                        seen.join(", ")
                    ),
                )
            } else {
                let p = percentile_of(&mut v, *percentile);
                (
                    stop_rule(p <= max.as_secs_f64() * 1000.0),
                    format!("{:.0} ms over the whole run", p),
                )
            }
        }
        Threshold::ErrorRate { max, group } => match find(group) {
            Err(g) => unknown(&g),
            Ok(gs) => {
                let its: usize = gs.iter().map(|g| g.totals.iterations).sum();
                let failed: usize = gs.iter().map(|g| g.totals.failed).sum();
                let rate = ratio(failed, its);
                (
                    stop_rule(rate <= *max),
                    format!("{}% ({failed} of {its} iterations)", fmt_num(rate * 100.0)),
                )
            }
        },
        Threshold::Dropped { max, group } => match find(group) {
            Err(g) => unknown(&g),
            Ok(gs) => {
                let gs: Vec<_> = gs.into_iter().filter(|g| g.model.is_arrivals()).collect();
                if gs.is_empty() {
                    (
                        Verdict::NotApplicable,
                        "only arrivals profiles drop iterations".to_string(),
                    )
                } else {
                    let dropped: usize = gs.iter().map(|g| g.dropped).sum();
                    let planned: usize =
                        dropped + gs.iter().map(|g| g.totals.iterations).sum::<usize>();
                    let share = ratio(dropped, planned);
                    (
                        stop_rule(share <= *max),
                        format!(
                            "{}% ({dropped} of {planned} planned iterations)",
                            fmt_num(share * 100.0)
                        ),
                    )
                }
            }
        },
        Threshold::Recovery { factor, group } => match find(group) {
            Err(g) => unknown(&g),
            Ok(gs) => {
                let mut checked = Vec::new();
                for g in gs {
                    let base = g.phases.iter().find(|p| p.name == "baseline");
                    let rec = g.phases.iter().find(|p| p.name == "recovery");
                    let (Some(b), Some(rec)) = (base, rec) else {
                        continue;
                    };
                    let who = if r.groups.len() > 1 {
                        format!("{}: ", g.name)
                    } else {
                        String::new()
                    };
                    checked.push(match (b.p95_ms, rec.p95_ms) {
                        _ if !rec.reached => (
                            false,
                            format!("{who}the run stopped before the recovery stage"),
                        ),
                        (Some(bp), Some(rp)) => {
                            let x = if bp > 0.0 { rp / bp } else { 1.0 };
                            let errors_ok = rec.error_rate <= b.error_rate + 0.01;
                            let mut obs = format!(
                                "{who}recovery p95 {:.0} ms vs baseline {:.0} ms ({}x)",
                                rp,
                                bp,
                                fmt_num(x)
                            );
                            if !errors_ok {
                                let _ = write!(
                                    obs,
                                    "; errors {}% vs {}%",
                                    fmt_num(rec.error_rate * 100.0),
                                    fmt_num(b.error_rate * 100.0)
                                );
                            }
                            (x <= *factor && errors_ok, obs)
                        }
                        (None, _) => (false, format!("{who}no samples in the baseline stage")),
                        (_, None) => (false, format!("{who}no samples in the recovery stage")),
                    });
                }
                if checked.is_empty() {
                    (
                        Verdict::NotApplicable,
                        "needs `baseline` and `recovery` stages (a spike profile)".to_string(),
                    )
                } else {
                    let ok = checked.iter().all(|c| c.0);
                    (
                        if ok { Verdict::Passed } else { Verdict::Failed },
                        checked
                            .into_iter()
                            .map(|c| c.1)
                            .collect::<Vec<_>>()
                            .join("; "),
                    )
                }
            }
        },
        Threshold::Capacity { min, group } => {
            let idx = match group {
                None => Some(0),
                Some(n) => r.groups.iter().position(|g| g.name == *n),
            };
            match idx {
                None => unknown(group.as_deref().unwrap_or("")),
                Some(i) => {
                    let g = &r.groups[i];
                    let unit = &g.unit;
                    let (held, how) = match r.broke_at.as_ref().and_then(|b| b.loads.get(i)) {
                        Some(l) => (
                            l.last_good,
                            format!("held {} {unit}, broke at {}", l.last_good, l.at_break),
                        ),
                        None => {
                            let held = if g.model.is_arrivals() {
                                g.timeline.iter().map(|s| s.target).max().unwrap_or(0)
                            } else {
                                g.peak_active
                            };
                            (held, format!("held all {held} {unit} without breaking"))
                        }
                    };
                    (
                        if held >= *min {
                            Verdict::Passed
                        } else {
                            Verdict::Failed
                        },
                        how,
                    )
                }
            }
        }
    };
    ThresholdResult {
        rule: t.clone(),
        label: t.label(),
        verdict,
        observed,
    }
}

fn notes(r: &LoadReport) -> Vec<String> {
    let mut n = Vec::new();
    if r.totals.iterations == 0 {
        n.push("No iteration finished: nothing was measured.".to_string());
    }
    for g in &r.groups {
        if g.dropped == 0 {
            continue;
        }
        let planned = g.dropped + g.totals.iterations;
        let who = if r.groups.len() > 1 {
            format!("{}: ", g.name)
        } else {
            String::new()
        };
        n.push(format!(
            "{who}{} of {planned} planned iterations ({}%) were dropped because all {} users \
             were busy. The app could not keep up with the arrival rate (or the pool is too \
             small: raise max_users).",
            g.dropped,
            fmt_num(ratio(g.dropped, planned) * 100.0),
            g.peak_pool
        ));
    }
    if r.shards > 1 && r.machines.len() == 1 && r.missing_shards.len() + 1 == r.shards {
        n.push(format!(
            "This report covers shard {} of {} only, about 1/{} of the load: merge every \
             shard's run file for the whole test.",
            r.machines[0].shard, r.shards, r.shards
        ));
    } else if !r.missing_shards.is_empty() {
        n.push(format!(
            "Shard{} {} of {} {} missing: the load shown is only part of what was planned.",
            if r.missing_shards.len() > 1 { "s" } else { "" },
            r.missing_shards
                .iter()
                .map(|s| s.to_string())
                .collect::<Vec<_>>()
                .join(", "),
            r.shards,
            if r.missing_shards.len() > 1 {
                "are"
            } else {
                "is"
            }
        ));
    }
    let late: Vec<String> = r
        .machines
        .iter()
        .filter(|m| m.late_ms > 1000)
        .map(|m| format!("{} ({:.1} s)", m.name, m.late_ms as f64 / 1000.0))
        .collect();
    if !late.is_empty() {
        n.push(format!(
            "Started late, so missed the start of the profile: {}. Start the machines well \
             before the shared start time.",
            late.join(", ")
        ));
    }
    if r.machines.len() > 1 {
        let busy: Vec<String> = r
            .machines
            .iter()
            .filter(|m| m.cpu_busy_s > 0)
            .map(|m| {
                format!(
                    "{} ({} s, max {:.0}%)",
                    m.name,
                    m.cpu_busy_s,
                    m.cpu_max.unwrap_or(0.0)
                )
            })
            .collect();
        if !busy.is_empty() {
            n.push(format!(
                "Machines at {}%+ CPU: {}. Response times measured there in those seconds \
                 include their own delay: give them fewer users.",
                CPU_BUSY,
                busy.join(", ")
            ));
        }
    } else if r.generator.cpu_busy_s > 0 {
        n.push(format!(
            "The machine running the users was at {}%+ CPU for {} s (max {:.0}%). Response \
             times in those seconds include its own delay: run fewer users per machine, or \
             spread them over several (shards).",
            CPU_BUSY,
            r.generator.cpu_busy_s,
            r.generator.cpu_max.unwrap_or(0.0)
        ));
    }
    let short: Vec<String> = r
        .machines
        .iter()
        .filter_map(|m| {
            let low = m.min_available_mb.filter(|&mb| mb < LOW_MEMORY_MB)?;
            Some(if r.machines.len() > 1 {
                format!("{} on {}", mem(low), m.name)
            } else {
                mem(low)
            })
        })
        .collect();
    if !short.is_empty() {
        n.push(format!(
            "Free memory fell to {}: the machine running the users was swapping or close to \
             it, which slows its users down. Run fewer users per machine.",
            short.join(", ")
        ));
    }
    if r.generator.setup_failed > 0 {
        n.push(format!(
            "{} browser users could not start (see errors); they were retried.",
            r.generator.setup_failed
        ));
    }
    if r.generator.interrupted > 0 {
        n.push(format!(
            "{} users were still mid-iteration at the end and were cut off (not counted).",
            r.generator.interrupted
        ));
    }
    let loads = |b: &Break| {
        b.loads
            .iter()
            .map(|l| {
                let who = if b.loads.len() > 1 {
                    format!("{}: ", l.group)
                } else {
                    String::new()
                };
                format!(
                    "{who}broke at {} {}, highest load that held {} {}",
                    l.at_break, l.unit, l.last_good, l.unit
                )
            })
            .collect::<Vec<_>>()
            .join("; ")
    };
    match &r.broke_at {
        Some(b) if r.breakpoint => n.push(format!(
            "Stopped after {}: {}. {}.",
            clock(b.at_s),
            b.reason,
            loads(b)
        )),
        Some(b) => n.push(format!(
            "Stopped early after {}: {}.",
            clock(b.at_s),
            b.reason
        )),
        None if r.breakpoint => n.push(
            "Never broke: it held the full ramp. Raise the maximum to find the limit.".to_string(),
        ),
        None => {}
    }
    n
}

impl GroupReport {
    /// `plain users, spike, peak 200 it/s (at most 400 users)`
    fn describe(&self) -> String {
        let pool = match self.model {
            Model::Arrivals { max_users } => format!(" (at most {max_users} users)"),
            Model::Users => String::new(),
        };
        format!(
            "{} users, {}, peak {} {}{pool}",
            if self.browser { "browser" } else { "plain" },
            self.kind.label(),
            self.peak_target,
            self.unit
        )
    }

    fn summary(&self) -> String {
        let mut s = format!(
            "{} iterations ({:.1}/s), {}% failed",
            self.totals.iterations,
            self.totals.per_s,
            fmt_num(self.totals.error_rate * 100.0)
        );
        if self.model.is_arrivals() {
            let _ = write!(
                s,
                ", {} dropped, up to {} of {} users busy",
                self.dropped, self.peak_active, self.peak_pool
            );
        } else {
            let _ = write!(s, ", up to {} users", self.peak_active);
        }
        s
    }
}

impl LoadReport {
    /// Every threshold held, something was measured, and the run was not stopped early
    /// (a breakpoint test is meant to stop).
    pub fn passed(&self) -> bool {
        self.totals.iterations > 0
            && self.thresholds.iter().all(|t| t.verdict.ok())
            && (self.broke_at.is_none() || self.breakpoint)
    }

    fn multi(&self) -> bool {
        self.groups.len() > 1
    }

    fn step_name(&self, s: &StepStats) -> String {
        if self.multi() {
            format!("{}/{}", s.group, s.name)
        } else {
            s.name.clone()
        }
    }

    fn headline(&self) -> String {
        let h = self.headline_body();
        match self.machines.len() {
            0 | 1 => h,
            n => format!("{h}; from {n} machines"),
        }
    }

    fn headline_body(&self) -> String {
        if self.multi() {
            format!(
                "{} groups against {}: {} iterations in {} ({:.1}/s), {}% failed",
                self.groups.len(),
                self.target,
                self.totals.iterations,
                clock(self.duration_s),
                self.totals.per_s,
                fmt_num(self.totals.error_rate * 100.0)
            )
        } else {
            let g = &self.groups[0];
            format!(
                "{} test against {}: {}; {}",
                g.kind.label(),
                self.target,
                g.describe(),
                g.summary()
            )
        }
    }

    /// A summary for a terminal, a pull request or a wiki page.
    pub fn markdown(&self) -> String {
        let mut s = String::new();
        let verdict = if self.passed() { "PASSED" } else { "FAILED" };
        let _ = writeln!(s, "## Load test: {} - {verdict}\n", self.name);
        let _ = writeln!(s, "{}.\n", self.headline());
        if self.multi() {
            for g in &self.groups {
                let _ = writeln!(s, "- **{}**: {}; {}", g.name, g.describe(), g.summary());
            }
            s.push('\n');
        }
        if !self.thresholds.is_empty() {
            let _ = writeln!(s, "| Threshold | Result | Observed |\n|---|---|---|");
            for t in &self.thresholds {
                let _ = writeln!(
                    s,
                    "| {} | {} {} | {} |",
                    t.label,
                    t.verdict.icon(),
                    t.verdict.label(),
                    t.observed
                );
            }
            s.push('\n');
        }
        for g in &self.groups {
            if self.multi() {
                let _ = writeln!(s, "### {}\n", g.name);
            }
            let arr = g.model.is_arrivals();
            let _ = writeln!(
                s,
                "| Stage | Time | {} | Iterations | Per s | Failed |{} p50 | p95 | p99 |\n|---|---|---:|---:|---:|---:|{}---:|---:|---:|",
                if arr { "Planned it/s" } else { "Users" },
                if arr { " Dropped |" } else { "" },
                if arr { "---:|" } else { "" },
            );
            for p in &g.phases {
                let _ = writeln!(
                    s,
                    "| {} | {}-{} | {} | {} | {:.1} | {}% |{} {} | {} | {} |",
                    p.name,
                    clock(p.start_s),
                    clock(p.end_s),
                    p.load,
                    if p.reached {
                        p.iterations.to_string()
                    } else {
                        "not reached".into()
                    },
                    p.per_s,
                    fmt_num(p.error_rate * 100.0),
                    if arr {
                        format!(" {} |", p.dropped)
                    } else {
                        String::new()
                    },
                    ms(p.p50_ms),
                    ms(p.p95_ms),
                    ms(p.p99_ms)
                );
            }
            s.push('\n');
        }
        let _ = writeln!(
            s,
            "Stage times are whole iterations (ms), without each user's first iteration (sign-in)."
        );
        let _ = writeln!(
            s,
            "\n| Step | Count | Failed | Avg | p50 | p90 | p95 | p99 | Max |\n|---|---:|---:|---:|---:|---:|---:|---:|---:|"
        );
        for st in &self.steps {
            let _ = writeln!(
                s,
                "| {} | {} | {} | {:.0} | {:.0} | {:.0} | {:.0} | {:.0} | {:.0} |",
                self.step_name(st),
                st.count,
                st.failed,
                st.avg_ms,
                st.p50_ms,
                st.p90_ms,
                st.p95_ms,
                st.p99_ms,
                st.max_ms
            );
        }
        if !self.errors.is_empty() {
            let _ = writeln!(s, "\nErrors:\n");
            for e in self.errors.iter().take(10) {
                let _ = writeln!(
                    s,
                    "- {} x {} (first at {} in `{}`, user {})",
                    e.count,
                    e.message,
                    clock(e.first_at_s),
                    e.stage,
                    e.first_vu
                );
            }
            if self.errors.len() > 10 {
                let _ = writeln!(s, "- ... {} more kinds", self.errors.len() - 10);
            }
        }
        if self.machines.len() > 1 {
            let _ = writeln!(
                s,
                "\n| Machine | Shard | Started late | Browsers | CPU max | s at {CPU_BUSY}%+ | Lowest free memory |\n|---|---:|---:|---:|---:|---:|---:|"
            );
            for m in &self.machines {
                let _ = writeln!(
                    s,
                    "| {} | {} | {} | {} | {} | {} | {} |",
                    m.name,
                    m.shard,
                    late(m.late_ms),
                    m.browsers,
                    m.cpu_max.map(|c| format!("{c:.0}%")).unwrap_or("-".into()),
                    m.cpu_busy_s,
                    m.min_available_mb.map(mem).unwrap_or("-".into()),
                );
            }
        }
        if !self.notes.is_empty() {
            s.push('\n');
            for n in &self.notes {
                let _ = writeln!(s, "> {n}");
            }
        }
        s
    }

    /// One test case per threshold (or one for the run when there are none), for JUnit.
    pub fn test_run(&self) -> TestRun {
        let mut run = TestRun::new(&format!("load: {}", self.name));
        run.property("kind", self.kind.label());
        run.property("target", &self.target);
        run.property("iterations", &self.totals.iterations.to_string());
        for g in &self.groups {
            run.property(&format!("group.{}", g.name), &g.describe());
        }
        let class = format!("load.{}", self.kind.label());
        if self.thresholds.is_empty() {
            let r = if self.totals.iterations > 0 {
                TestResult::passed("completed", self.duration_s)
            } else {
                TestResult::failed("completed", self.duration_s, "no iteration finished")
            };
            run.add(r.with_classname(&class));
        }
        for t in &self.thresholds {
            let r = match t.verdict {
                Verdict::Failed => TestResult::failed(&t.label, self.duration_s, &t.observed),
                Verdict::NotApplicable => TestResult::skipped(&t.label, &t.observed),
                _ => TestResult::passed(&t.label, self.duration_s).with_note(&t.observed),
            };
            run.add(r.with_classname(&class));
        }
        if let Some(b) = &self.broke_at
            && !self.breakpoint
        {
            run.add(TestResult::failed("ran to the end", b.at_s, &b.reason).with_classname(&class));
        }
        run
    }

    /// A self-contained page: verdict, each group's load / iteration time / throughput over
    /// time, and the tables.
    pub fn html(&self) -> String {
        let mut h = String::new();
        let passed = self.passed();
        let _ = write!(
            h,
            r#"<!doctype html><html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>Load test: {name}</title>
<style>{CSS}</style></head><body><main class="viz-root">
<header><h1>Load test: {name}</h1>
<p class="verdict {vclass}"><span aria-hidden="true">{vicon}</span> {vtext}</p>
<p class="sub">{headline}. Started {started} UTC.</p></header>"#,
            name = esc(&self.name),
            vclass = if passed { "good" } else { "critical" },
            vicon = if passed { "✓" } else { "✗" },
            vtext = if passed { "Passed" } else { "Failed" },
            headline = esc(&self.headline()),
            started = utc(self.started),
        );

        if !self.notes.is_empty() {
            h.push_str(r#"<section class="notes">"#);
            for n in &self.notes {
                let _ = write!(h, "<p>{}</p>", esc(n));
            }
            h.push_str("</section>");
        }

        if !self.thresholds.is_empty() {
            h.push_str("<h2>Thresholds</h2><table><thead><tr><th>Rule</th><th>Result</th><th>Observed</th></tr></thead><tbody>");
            for t in &self.thresholds {
                let class = match t.verdict {
                    Verdict::Passed => "good",
                    Verdict::Failed => "critical",
                    _ => "muted",
                };
                let _ = write!(
                    h,
                    r#"<tr><td>{}</td><td class="{class}"><span aria-hidden="true">{}</span> {}</td><td>{}</td></tr>"#,
                    esc(&t.label),
                    t.verdict.icon(),
                    t.verdict.label(),
                    esc(&t.observed)
                );
            }
            h.push_str("</tbody></table>");
        }

        for (i, g) in self.groups.iter().enumerate() {
            if self.multi() {
                let _ = write!(
                    h,
                    r#"<h2>Group: {}</h2><p class="sub">{}; {}.</p>"#,
                    esc(&g.name),
                    esc(&g.describe()),
                    esc(&g.summary())
                );
            } else {
                h.push_str("<h2>Over time</h2>");
            }
            h.push_str(&self.charts(g, i));
            h.push_str(&phase_table(g));
        }

        h.push_str("<h2>Steps</h2><table><thead><tr><th>Step</th><th class=n>Count</th><th class=n>Failed</th><th class=n>Avg</th><th class=n>p50</th><th class=n>p90</th><th class=n>p95</th><th class=n>p99</th><th class=n>Max</th></tr></thead><tbody>");
        for s in &self.steps {
            let _ = write!(
                h,
                "<tr><td>{}</td><td class=n>{}</td><td class=n>{}</td><td class=n>{:.0}</td><td class=n>{:.0}</td><td class=n>{:.0}</td><td class=n>{:.0}</td><td class=n>{:.0}</td><td class=n>{:.0}</td></tr>",
                esc(&self.step_name(s)),
                s.count,
                s.failed,
                s.avg_ms,
                s.p50_ms,
                s.p90_ms,
                s.p95_ms,
                s.p99_ms,
                s.max_ms
            );
        }
        h.push_str("</tbody></table><p class=sub>Times in milliseconds.</p>");

        if !self.errors.is_empty() {
            h.push_str("<h2>Errors</h2><table><thead><tr><th class=n>Count</th><th>Error</th><th>First seen</th></tr></thead><tbody>");
            for e in self.errors.iter().take(50) {
                let _ = write!(
                    h,
                    "<tr><td class=n>{}</td><td><code>{}</code></td><td>{} in {}, user {}</td></tr>",
                    e.count,
                    esc(&e.message),
                    clock(e.first_at_s),
                    esc(&e.stage),
                    e.first_vu
                );
            }
            h.push_str("</tbody></table>");
        }

        let g = &self.generator;
        let _ = write!(
            h,
            "<h2>Test machine{}</h2><p class=sub>{}CPU max {}, {} s at {}%+. Lowest free memory {}.{}</p>",
            if self.machines.len() > 1 { "s" } else { "" },
            if g.browsers > 0 {
                format!(
                    "{} browsers, user start-up p95 {}. ",
                    g.browsers,
                    g.setup_p95_ms
                        .map(|m| format!("{m:.0} ms"))
                        .unwrap_or("-".into())
                )
            } else {
                String::new()
            },
            g.cpu_max.map(|c| format!("{c:.0}%")).unwrap_or("-".into()),
            g.cpu_busy_s,
            CPU_BUSY,
            g.min_available_mb.map(mem).unwrap_or("-".into()),
            if g.interrupted > 0 {
                format!(" {} users cut off at the end.", g.interrupted)
            } else {
                String::new()
            }
        );
        if self.machines.len() > 1 {
            let _ = write!(
                h,
                "<table><thead><tr><th>Machine</th><th class=n>Shard</th><th class=n>Started late</th><th class=n>Browsers</th><th class=n>CPU max</th><th class=n>s at {CPU_BUSY}%+</th><th class=n>Lowest free memory</th></tr></thead><tbody>"
            );
            for m in &self.machines {
                let _ = write!(
                    h,
                    "<tr><td>{}</td><td class=n>{}</td><td class=n>{}</td><td class=n>{}</td><td class=n>{}</td><td class=n>{}</td><td class=n>{}</td></tr>",
                    esc(&m.name),
                    m.shard,
                    late(m.late_ms),
                    m.browsers,
                    m.cpu_max.map(|c| format!("{c:.0}%")).unwrap_or("-".into()),
                    m.cpu_busy_s,
                    m.min_available_mb.map(mem).unwrap_or("-".into()),
                );
            }
            h.push_str("</tbody></table>");
        }

        for g in &self.groups {
            let arr = g.model.is_arrivals();
            let _ = write!(
                h,
                "<details><summary>Every second{} (table)</summary><table><thead><tr><th class=n>Time</th><th class=n>{}</th><th class=n>{}</th>{}<th class=n>Iterations</th><th class=n>Failed</th>{}<th class=n>p95 ms</th><th class=n>CPU %</th></tr></thead><tbody>",
                if self.multi() {
                    format!(": {}", esc(&g.name))
                } else {
                    String::new()
                },
                if arr { "Planned it/s" } else { "Planned users" },
                if arr { "Busy" } else { "Users" },
                if arr { "<th class=n>Users</th>" } else { "" },
                if arr { "<th class=n>Dropped</th>" } else { "" },
            );
            for s in &g.timeline {
                let _ = write!(
                    h,
                    "<tr><td class=n>{}</td><td class=n>{}</td><td class=n>{}</td>{}<td class=n>{}</td><td class=n>{}</td>{}<td class=n>{}</td><td class=n>{}</td></tr>",
                    clock(s.t as f64),
                    s.target,
                    s.active,
                    if arr {
                        format!("<td class=n>{}</td>", s.pool)
                    } else {
                        String::new()
                    },
                    s.iterations,
                    s.failed,
                    if arr {
                        format!("<td class=n>{}</td>", s.dropped)
                    } else {
                        String::new()
                    },
                    ms(s.p95_ms),
                    s.cpu.map(|c| format!("{c:.0}")).unwrap_or("-".into())
                );
            }
            h.push_str("</tbody></table></details>");
        }
        let _ = write!(
            h,
            "<div id=\"tip\" role=\"status\" hidden></div></main><script>{JS}</script></body></html>"
        );
        h
    }

    /// The charts of one group, sharing the run's time axis (one y-scale each). Users:
    /// users, iteration time, iterations per second. Arrivals: arrivals per second,
    /// iteration time, busy users, iterations per second.
    fn charts(&self, g: &GroupReport, idx: usize) -> String {
        let c = Canvas {
            dur: self.duration_s.max(1.0),
        };
        let tl = &g.timeline;
        let arr = g.model.is_arrivals();
        let bands = c.bands(&g.stages);
        let labels = c.stage_labels(&g.stages);
        let mut out = format!(r#"<div class="charts" data-group="{idx}">"#);

        // 1. the load: users, or arrivals per second
        let planned: Vec<(f64, Option<f64>)> = tl
            .iter()
            .map(|s| (s.t as f64, Some(s.target as f64)))
            .collect();
        if arr {
            let started: Vec<(f64, Option<f64>)> = tl
                .iter()
                .map(|s| (s.t as f64, Some(s.iterations as f64)))
                .collect();
            let ymax = nice_max(
                tl.iter()
                    .map(|s| s.target.max(s.iterations).max(s.dropped))
                    .max()
                    .unwrap_or(1)
                    .max(1) as f64,
            );
            let mut body = c.y_axis(ymax, "");
            let _ = write!(
                body,
                r#"<path class="line target" d="{}"/><path class="line s1" d="{}"/>{}"#,
                c.path(&planned, ymax),
                c.path(&started, ymax),
                c.bars(tl.iter().map(|s| (s.t, s.dropped)), ymax, "warning")
            );
            out.push_str(&c.chart(
                "Arrivals per second",
                r#"<span class="key"><i class="sw s1"></i>Started</span><span class="key"><i class="sw target"></i>Planned</span><span class="key"><i class="sw bar warning"></i>Dropped</span>"#,
                &body,
                &bands,
                &labels,
            ));
        } else {
            let running: Vec<(f64, Option<f64>)> = tl
                .iter()
                .map(|s| (s.t as f64, Some(s.active as f64)))
                .collect();
            let ymax = nice_max(g.peak_target.max(g.peak_active).max(1) as f64);
            let body = format!(
                r#"{}<path class="line target" d="{}"/><path class="line s1" d="{}"/>"#,
                c.y_axis(ymax, ""),
                c.path(&planned, ymax),
                c.path(&running, ymax)
            );
            out.push_str(&c.chart(
                "Users",
                r#"<span class="key"><i class="sw s1"></i>Running</span><span class="key"><i class="sw target"></i>Planned</span>"#,
                &body,
                &bands,
                &labels,
            ));
        }

        // 2. iteration time
        let pmax = nice_max(tl.iter().filter_map(|s| s.p95_ms).fold(1.0, f64::max));
        let p95: Vec<(f64, Option<f64>)> = tl.iter().map(|s| (s.t as f64, s.p95_ms)).collect();
        let mut body = c.y_axis(pmax, " ms");
        let _ = write!(
            body,
            r#"<path class="line s2" d="{}"/>{}"#,
            c.path(&p95, pmax),
            c.dots(&p95, pmax)
        );
        out.push_str(&c.chart(
            "Iteration time, p95 per second",
            r#"<span class="key muted">one user's whole task, without think time</span>"#,
            &body,
            &bands,
            &labels,
        ));

        // 3. arrivals only: how many users were busy
        if arr {
            let busy: Vec<(f64, Option<f64>)> = tl
                .iter()
                .map(|s| (s.t as f64, Some(s.active as f64)))
                .collect();
            let pool: Vec<(f64, Option<f64>)> = tl
                .iter()
                .map(|s| (s.t as f64, Some(s.pool as f64)))
                .collect();
            let max_users = match g.model {
                Model::Arrivals { max_users } => max_users,
                Model::Users => 0,
            };
            let ymax = nice_max(g.peak_pool.max(1) as f64);
            let mut body = c.y_axis(ymax, "");
            let _ = write!(
                body,
                r#"<path class="line target" d="{}"/><path class="line s3" d="{}"/>"#,
                c.path(&pool, ymax),
                c.path(&busy, ymax)
            );
            out.push_str(&c.chart(
                &format!("Users busy (at most {max_users})"),
                r#"<span class="key"><i class="sw s3"></i>Busy</span><span class="key"><i class="sw target"></i>Started so far</span>"#,
                &body,
                &bands,
                &labels,
            ));
        }

        // 4. throughput and failures
        let imax = nice_max(tl.iter().map(|s| s.iterations).max().unwrap_or(1).max(1) as f64);
        let ok: Vec<(f64, Option<f64>)> = tl
            .iter()
            .map(|s| (s.t as f64, Some((s.iterations - s.failed) as f64)))
            .collect();
        let mut body = c.y_axis(imax, "");
        let _ = write!(
            body,
            r#"<path class="line s1" d="{}"/>{}"#,
            c.path(&ok, imax),
            c.bars(tl.iter().map(|s| (s.t, s.failed)), imax, "critical")
        );
        out.push_str(&c.chart(
            "Iterations per second",
            r#"<span class="key"><i class="sw s1"></i>Succeeded</span><span class="key"><i class="sw bar critical"></i>Failed</span>"#,
            &body,
            &bands,
            &labels,
        ));

        // data for the hover tooltip
        let rows: Vec<String> = tl
            .iter()
            .map(|s| {
                format!(
                    "[{},{},{},{},{},{},{},{},{}]",
                    s.t,
                    s.target,
                    s.active,
                    s.pool,
                    s.iterations,
                    s.failed,
                    s.dropped,
                    s.p95_ms.map(|m| format!("{m:.0}")).unwrap_or("null".into()),
                    s.cpu.map(|c| format!("{c:.0}")).unwrap_or("null".into())
                )
            })
            .collect();
        let spans: Vec<String> = {
            let mut t = 0.0;
            g.stages
                .iter()
                .map(|s| {
                    let a = t;
                    t += s.duration.as_secs_f64();
                    format!(
                        "[{a},{t},{}]",
                        // inside a <script> block, which `</script>` would end
                        serde_json::to_string(&s.name)
                            .unwrap_or_default()
                            .replace('<', "\\u003c")
                    )
                })
                .collect()
        };
        let _ = write!(
            out,
            r#"<script type="application/json">{{"arrivals":{arr},"dur":{},"rows":[{}],"spans":[{}]}}</script></div>"#,
            c.dur,
            rows.join(","),
            spans.join(",")
        );
        out
    }
}

fn phase_table(g: &GroupReport) -> String {
    let arr = g.model.is_arrivals();
    let mut h = format!(
        "<table><thead><tr><th>Stage</th><th>Time</th><th class=n>{}</th><th class=n>Iterations</th><th class=n>Per s</th><th class=n>Failed</th>{}<th class=n>p50 ms</th><th class=n>p95 ms</th><th class=n>p99 ms</th></tr></thead><tbody>",
        if arr { "Planned it/s" } else { "Users" },
        if arr { "<th class=n>Dropped</th>" } else { "" }
    );
    for p in &g.phases {
        let _ = write!(
            h,
            "<tr><td>{}</td><td>{}–{}</td><td class=n>{}</td><td class=n>{}</td><td class=n>{:.1}</td><td class=n>{}%</td>{}<td class=n>{}</td><td class=n>{}</td><td class=n>{}</td></tr>",
            esc(&p.name),
            clock(p.start_s),
            clock(p.end_s),
            p.load,
            if p.reached {
                p.iterations.to_string()
            } else {
                "not reached".into()
            },
            p.per_s,
            fmt_num(p.error_rate * 100.0),
            if arr {
                format!("<td class=n>{}</td>", p.dropped)
            } else {
                String::new()
            },
            ms(p.p50_ms),
            ms(p.p95_ms),
            ms(p.p99_ms)
        );
    }
    h.push_str("</tbody></table><p class=sub>Stage times are whole iterations in milliseconds, without each user's first iteration (sign-in).</p>");
    h
}

const W: f64 = 960.0;
const H: f64 = 150.0;
const ML: f64 = 56.0;
const MR: f64 = 16.0;
const MT: f64 = 12.0;
const MB: f64 = 22.0;
const PW: f64 = W - ML - MR;
const PH: f64 = H - MT - MB;

/// Geometry shared by every chart of the report.
struct Canvas {
    dur: f64,
}

impl Canvas {
    fn x(&self, t: f64) -> f64 {
        ML + t / self.dur * PW
    }

    fn y(&self, v: f64, ymax: f64) -> f64 {
        MT + PH - (v / ymax).min(1.0) * PH
    }

    fn bands(&self, stages: &[Stage]) -> String {
        let mut out = String::new();
        let (mut t0, mut k) = (0.0, 0);
        for s in stages {
            let t1 = t0 + s.duration.as_secs_f64();
            if t1 > t0 && t0 < self.dur {
                let (a, b) = (self.x(t0), self.x(t1.min(self.dur)));
                if k % 2 == 1 {
                    let _ = write!(
                        out,
                        r#"<rect class="band" x="{a:.1}" y="{MT}" width="{:.1}" height="{PH}"/>"#,
                        b - a
                    );
                }
                k += 1;
            }
            t0 = t1;
        }
        out
    }

    fn stage_labels(&self, stages: &[Stage]) -> String {
        let mut out = String::new();
        let mut t0 = 0.0;
        let mut last = "";
        for s in stages {
            let t1 = t0 + s.duration.as_secs_f64();
            if t1 > t0
                && t0 < self.dur
                && s.name != last
                && self.x(t1.min(self.dur)) - self.x(t0) > 44.0
            {
                let _ = write!(
                    out,
                    r#"<text class="stage" x="{:.1}" y="{:.1}">{}</text>"#,
                    self.x(t0) + 4.0,
                    MT + 11.0,
                    esc(&s.name)
                );
            }
            if t1 > t0 {
                last = &s.name;
            }
            t0 = t1;
        }
        out
    }

    fn path(&self, vals: &[(f64, Option<f64>)], ymax: f64) -> String {
        let mut d = String::new();
        let mut pen = false;
        for (t, v) in vals {
            match v {
                Some(v) => {
                    let _ = write!(
                        d,
                        "{}{:.1},{:.1}",
                        if pen { "L" } else { "M" },
                        self.x(*t),
                        self.y(*v, ymax)
                    );
                    pen = true;
                }
                None => pen = false,
            }
        }
        d
    }

    /// A dot per value, so a lone second between gaps still shows.
    fn dots(&self, vals: &[(f64, Option<f64>)], ymax: f64) -> String {
        let mut out = String::new();
        for (t, v) in vals {
            if let Some(v) = v {
                let _ = write!(
                    out,
                    r#"<circle class="dot s2" cx="{:.1}" cy="{:.1}" r="1.6"/>"#,
                    self.x(*t),
                    self.y(*v, ymax)
                );
            }
        }
        out
    }

    fn bars(&self, vals: impl Iterator<Item = (u32, usize)>, ymax: f64, class: &str) -> String {
        let bw = (PW / self.dur).clamp(1.0, 6.0);
        let mut out = String::new();
        for (t, v) in vals.filter(|(_, v)| *v > 0) {
            let hgt = (v as f64 / ymax).min(1.0) * PH;
            let _ = write!(
                out,
                r#"<rect class="bar {class}" x="{:.1}" y="{:.1}" width="{bw:.1}" height="{hgt:.1}" rx="1"/>"#,
                self.x(t as f64) - bw / 2.0,
                MT + PH - hgt
            );
        }
        out
    }

    fn y_axis(&self, ymax: f64, unit: &str) -> String {
        let mut s = String::new();
        for f in [0.5, 1.0] {
            let y = MT + PH - f * PH;
            let _ = write!(
                s,
                r#"<line class="grid" x1="{ML}" x2="{:.1}" y1="{y:.1}" y2="{y:.1}"/><text class="tick" x="{:.1}" y="{:.1}" text-anchor="end">{}{unit}</text>"#,
                W - MR,
                ML - 6.0,
                y + 4.0,
                fmt_num(ymax * f)
            );
        }
        let _ = write!(
            s,
            r#"<text class="tick" x="{:.1}" y="{:.1}" text-anchor="end">0</text>"#,
            ML - 6.0,
            MT + PH + 4.0
        );
        s
    }

    fn x_axis(&self) -> String {
        let mut s = String::new();
        let step = nice_step(self.dur / 6.0);
        let mut t = 0.0;
        while t <= self.dur + 0.01 {
            let _ = write!(
                s,
                r#"<text class="tick" x="{:.1}" y="{:.1}" text-anchor="middle">{}</text>"#,
                self.x(t),
                H - 6.0,
                clock(t)
            );
            t += step;
        }
        let _ = write!(
            s,
            r#"<line class="axis" x1="{ML}" x2="{:.1}" y1="{:.1}" y2="{:.1}"/>"#,
            W - MR,
            MT + PH,
            MT + PH
        );
        s
    }

    fn chart(&self, title: &str, legend: &str, body: &str, bands: &str, labels: &str) -> String {
        format!(
            r#"<figure><figcaption><span class="title">{title}</span>{legend}</figcaption>
<svg viewBox="0 0 {W} {H}" role="img" aria-label="{title}">{bands}{body}{}{labels}
<line class="cross" x1="0" x2="0" y1="{MT}" y2="{:.1}" visibility="hidden"/>
<rect class="hit" x="{ML}" y="0" width="{PW}" height="{H}"/></svg></figure>"#,
            self.x_axis(),
            MT + PH
        )
    }
}

fn ms(v: Option<f64>) -> String {
    v.map(|m| format!("{m:.0}")).unwrap_or_else(|| "-".into())
}

/// 1, 2, 2.5 or 5 times a power of ten, at least `v`.
fn nice_max(v: f64) -> f64 {
    if v <= 0.0 {
        return 1.0;
    }
    let p = 10f64.powf(v.log10().floor());
    for m in [1.0, 2.0, 2.5, 5.0, 10.0] {
        if m * p >= v {
            return m * p;
        }
    }
    10.0 * p
}

/// A round step for time ticks, in seconds.
fn nice_step(v: f64) -> f64 {
    for s in [
        5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0, 900.0, 1800.0, 3600.0, 7200.0,
    ] {
        if s >= v {
            return s;
        }
    }
    14400.0
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Free memory, in MB when it is small.
fn mem(mb: f64) -> String {
    if mb < 1024.0 {
        format!("{mb:.0} MB")
    } else {
        format!("{:.1} GB", mb / 1024.0)
    }
}

fn late(ms: u64) -> String {
    if ms < 100 {
        "-".into()
    } else {
        format!("{:.1} s", ms as f64 / 1000.0)
    }
}

pub(super) fn utc_seconds(t: SystemTime) -> String {
    utc(t
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0))
}

/// `2026-12-16 14:03` from unix seconds (UTC), without a date crate.
pub(super) fn utc(secs: u64) -> String {
    let days = (secs / 86400) as i64;
    let rem = secs % 86400;
    // civil from days (Howard Hinnant)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y}-{m:02}-{d:02} {:02}:{:02}", rem / 3600, rem / 60 % 60)
}

/// Hover: one crosshair across a group's charts and a tooltip with that second's numbers.
const JS: &str = r#"(function(){
const W=960, ML=56, PW=888, tip=document.getElementById('tip');
function clock(s){s=Math.round(s);return Math.floor(s/60)+':'+String(s%60).padStart(2,'0');}
document.querySelectorAll('.charts').forEach(box=>{
  const d=JSON.parse(box.querySelector('script[type="application/json"]').textContent);
  const svgs=[...box.querySelectorAll('svg')];
  function hide(){tip.hidden=true;svgs.forEach(s=>s.querySelector('.cross').setAttribute('visibility','hidden'));}
  function show(ev,svg){
    const r=svg.getBoundingClientRect(), vx=(ev.clientX-r.left)*W/r.width;
    const t=Math.max(0,Math.min(d.rows.length-1,Math.round((vx-ML)/PW*d.dur)));
    const row=d.rows[t]; if(!row) return hide();
    const cx=ML+row[0]/d.dur*PW;
    svgs.forEach(s=>{const l=s.querySelector('.cross');l.setAttribute('x1',cx);l.setAttribute('x2',cx);l.setAttribute('visibility','visible');});
    const st=d.spans.find(s=>row[0]>=s[0]&&row[0]<s[1]);
    let html='<b>'+clock(row[0])+'</b> '+(st?st[2].replace(/[&<>]/g,c=>'&#'+c.charCodeAt(0)+';'):'');
    html+=d.arrivals
      ? '<br>Planned '+row[1]+'/s, started '+row[4]+(row[6]?', dropped '+row[6]:'')+'<br>Users busy '+row[2]+' of '+row[3]
      : '<br>Users '+row[2]+' of '+row[1]+'<br>Iterations '+row[4];
    if(row[5]) html+=' ('+row[5]+' failed)';
    html+='<br>p95 '+(row[7]==null?'–':row[7]+' ms');
    if(row[8]!=null) html+='<br>Test machine CPU '+row[8]+'%';
    tip.innerHTML=html; tip.hidden=false;
    let left=ev.pageX+14; if(left+200>document.documentElement.clientWidth) left=ev.pageX-214;
    tip.style.left=left+'px'; tip.style.top=(ev.pageY+10)+'px';
  }
  svgs.forEach(svg=>{const hit=svg.querySelector('.hit');
    hit.addEventListener('mousemove',ev=>show(ev,svg)); hit.addEventListener('mouseleave',hide);});
});
})();"#;

const CSS: &str = r#"
.viz-root{color-scheme:light;--surface-1:#ffffff;--surface-2:#f6f6f6;--text-primary:#191919;--text-secondary:#666666;
--grid:#e7e7e7;--axis:#c2c2c2;--band:#f3f3f3;--series-1:#257de0;--series-2:#f47230;--series-3:#00b894;
--good:#0aac23;--warning:#fbb315;--critical:#dc3c3d;}
@media (prefers-color-scheme:dark){:root:where(:not([data-theme="light"])) .viz-root{color-scheme:dark;--surface-1:#191919;
--surface-2:#222222;--text-primary:#efefef;--text-secondary:#9c9c9c;--grid:#303030;--axis:#474747;--band:#202020;
--series-1:#338ced;--series-2:#e76624;--series-3:#00a888;}}
:root[data-theme="dark"] .viz-root{color-scheme:dark;--surface-1:#191919;--surface-2:#222222;--text-primary:#efefef;
--text-secondary:#9c9c9c;--grid:#303030;--axis:#474747;--band:#202020;--series-1:#338ced;--series-2:#e76624;--series-3:#00a888;}
html,body{margin:0;background:#fff}
@media (prefers-color-scheme:dark){html,body{background:#191919}}
.viz-root{background:var(--surface-1);color:var(--text-primary);font:14px/1.45 system-ui,-apple-system,"Segoe UI",sans-serif;
max-width:1000px;margin:0 auto;padding:24px 20px 48px}
h1{font-size:22px;margin:0 0 6px}h2{font-size:16px;margin:28px 0 8px}
.sub,.muted{color:var(--text-secondary)}.sub{margin:4px 0}
.verdict{display:inline-block;font-weight:600;margin:4px 0}
.good{color:var(--good)}.critical{color:var(--critical)}
.notes{background:var(--surface-2);border-radius:8px;padding:4px 14px;margin-top:14px}
table{border-collapse:collapse;width:100%;font-variant-numeric:tabular-nums;margin-top:8px}
th,td{text-align:left;padding:5px 8px;border-bottom:1px solid var(--grid)}th{color:var(--text-secondary);font-weight:500}
.n{text-align:right}code{font-size:12px;word-break:break-word}
details{margin-top:16px}summary{cursor:pointer;color:var(--text-secondary)}
.charts{position:relative}figure{margin:0 0 6px}
figcaption{display:flex;gap:16px;align-items:center;font-size:13px;margin-bottom:2px}
.title{font-weight:600}.key{color:var(--text-secondary);display:inline-flex;align-items:center;gap:6px}
.sw{display:inline-block;width:16px;height:0;border-top:2px solid}
.sw.s1{border-color:var(--series-1)}.sw.s3{border-color:var(--series-3)}
.sw.target{border-top:2px dashed var(--text-secondary)}
.sw.bar{width:8px;height:10px;border:0;border-radius:2px}.sw.bar.critical{background:var(--critical)}.sw.bar.warning{background:var(--warning)}
svg{width:100%;height:auto;display:block;overflow:visible}
.band{fill:var(--band)}.grid{stroke:var(--grid);stroke-width:1}.axis{stroke:var(--axis);stroke-width:1}
.tick{fill:var(--text-secondary);font-size:11px}.stage{fill:var(--text-secondary);font-size:11px}
.line{fill:none;stroke-width:2;stroke-linejoin:round;stroke-linecap:round}
.line.s1{stroke:var(--series-1)}.line.s2{stroke:var(--series-2)}.line.s3{stroke:var(--series-3)}
.line.target{stroke:var(--text-secondary);stroke-dasharray:5 4;stroke-width:1.5}
.dot.s2{fill:var(--series-2)}.bar.critical{fill:var(--critical)}.bar.warning{fill:var(--warning)}
.cross{stroke:var(--text-secondary);stroke-width:1;pointer-events:none}
.hit{fill:transparent;cursor:crosshair}
#tip{position:absolute;pointer-events:none;background:var(--surface-1);color:var(--text-primary);border:1px solid var(--axis);
border-radius:6px;padding:6px 9px;font-size:12px;line-height:1.5;box-shadow:0 2px 8px rgba(0,0,0,.12);min-width:150px}
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nice_numbers() {
        assert_eq!(nice_max(7.0), 10.0);
        assert_eq!(nice_max(12.0), 20.0);
        assert_eq!(nice_max(24.0), 25.0);
        assert_eq!(nice_max(380.0), 500.0);
        assert_eq!(nice_step(25.0), 30.0);
        assert_eq!(utc(0), "1970-01-01 00:00");
        assert_eq!(utc(1_797_379_200), "2026-12-16 00:00");
    }
}
