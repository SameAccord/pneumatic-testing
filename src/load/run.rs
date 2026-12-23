//! Runs across several machines: shards, raw run files and the merge. See the
//! "Several machines" section of the `load` module docs.

use std::collections::BTreeMap;
use std::io::{BufReader, BufWriter};
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};

use super::{
    Break, ErrorAgg, GroupLoad, ITERATION, Kind, LoadReport, Model, Profile, Recorded, Threshold,
    Tick, report,
};

/// Version of the raw file format.
pub const RUN_FORMAT: u32 = 1;

/// Which slice of the load this machine runs: shard `index` (1-based) of `count`.
///
/// Users are split as evenly as whole users allow (10 users over 4 machines: 3, 3, 2, 2);
/// arrival rates are split exactly (150/s over 4: 37.5/s each); `max_users` is split
/// rounding up. User ids interleave (shard 2 of 4 has users 2, 6, 10...), so
/// `vu.user_name(...)` stays unique across machines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shard {
    pub index: usize,
    pub count: usize,
}

impl Default for Shard {
    fn default() -> Self {
        Self { index: 1, count: 1 }
    }
}

impl Shard {
    pub fn new(index: usize, count: usize) -> Result<Self> {
        if count == 0 || index == 0 || index > count {
            bail!("shard {index} of {count}: the index runs from 1 to the count");
        }
        Ok(Self { index, count })
    }

    /// `2/4` or `2-of-4`.
    pub fn parse(s: &str) -> Result<Self> {
        let (i, n) = s
            .split_once('/')
            .or_else(|| s.split_once("-of-"))
            .with_context(|| format!("shard `{s}`: expected INDEX/COUNT, like 2/4"))?;
        Self::new(
            i.trim().parse().context("shard index")?,
            n.trim().parse().context("shard count")?,
        )
    }

    pub fn is_whole(&self) -> bool {
        self.count == 1
    }

    /// This shard's part of a profile level (users, or iterations per second).
    pub fn level(&self, level: f64, model: Model) -> f64 {
        match model {
            Model::Users => {
                let total = level.round().max(0.0) as usize;
                let extra = usize::from(self.index - 1 < total % self.count);
                (total / self.count + extra) as f64
            }
            Model::Arrivals { .. } => level / self.count as f64,
        }
    }

    /// This shard's part of a user limit, rounded up.
    pub fn max_users(&self, users: usize) -> usize {
        users.div_ceil(self.count).max(1)
    }

    /// Global id of this shard's `local`-th user (1-based).
    pub fn user_id(&self, local: usize) -> usize {
        (local - 1) * self.count + self.index
    }
}

impl std::fmt::Display for Shard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "shard {} of {}", self.index, self.count)
    }
}

/// A group as it was planned (the whole test's profile, not one shard's part).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RunGroup {
    pub name: String,
    pub profile: Profile,
    pub browser: bool,
}

/// A machine that ran (part of) the test.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Machine {
    pub name: String,
    /// 1-based shard index
    pub shard: usize,
    /// how long after the shared start time it actually started
    pub late_ms: u64,
    pub browsers: usize,
    pub duration_s: f64,
}

/// Raw results of a run: one machine's shard, or several merged. Write it with
/// [`LoadRun::write`], merge with [`LoadRun::merge`], and turn it into a report with
/// [`LoadRun::report`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoadRun {
    pub format: u32,
    pub name: String,
    pub target: String,
    pub kind: Kind,
    pub thresholds: Vec<Threshold>,
    /// how many shards the test was split into
    pub shards: usize,
    pub groups: Vec<RunGroup>,
    /// the shared start (unix ms); every sample's time counts from it
    pub started_ms: u64,
    pub duration_s: f64,
    pub machines: Vec<Machine>,
    pub broke: Option<Break>,
    pub(crate) data: Recorded,
}

impl LoadRun {
    /// The report for this run. For a single shard of several, it covers that machine's part
    /// only and says so.
    pub fn report(&self) -> LoadReport {
        report::build(self)
    }

    /// Shards present, in order.
    pub fn covered(&self) -> Vec<usize> {
        let mut v: Vec<usize> = self.machines.iter().map(|m| m.shard).collect();
        v.sort_unstable();
        v.dedup();
        v
    }

    /// Shards missing from this run (none for a complete or single-machine run).
    pub fn missing(&self) -> Vec<usize> {
        let have = self.covered();
        (1..=self.shards).filter(|s| !have.contains(s)).collect()
    }

    /// Save as JSON (about 25 bytes per sample).
    pub fn write(&self, path: impl AsRef<Path>) -> Result<()> {
        let path = path.as_ref();
        if let Some(dir) = path.parent()
            && !dir.as_os_str().is_empty()
        {
            std::fs::create_dir_all(dir)?;
        }
        let f =
            std::fs::File::create(path).with_context(|| format!("writing {}", path.display()))?;
        serde_json::to_writer(BufWriter::new(f), self)?;
        Ok(())
    }

    pub fn read(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let f = std::fs::File::open(path).with_context(|| format!("reading {}", path.display()))?;
        let run: Self = serde_json::from_reader(BufReader::new(f))
            .with_context(|| format!("{} is not a load-test run file", path.display()))?;
        if run.format != RUN_FORMAT {
            bail!(
                "{} has run format {}, this build reads {RUN_FORMAT}",
                path.display(),
                run.format
            );
        }
        Ok(run)
    }

    /// Put the shards of one test back together. Every run must come from the same test (same
    /// name, target, groups, profiles and shard count) and the same shared start time; a shard
    /// may not appear twice. Missing shards are allowed: the report says which.
    pub fn merge(runs: Vec<LoadRun>) -> Result<LoadRun> {
        let Some(first) = runs.first() else {
            bail!("nothing to merge");
        };
        if runs.len() == 1 {
            return Ok(runs.into_iter().next().expect("one run"));
        }
        let (name, target, shards) = (first.name.clone(), first.target.clone(), first.shards);
        let groups = first.groups.clone();
        let started_ms = first.started_ms;
        let mut seen: Vec<(usize, String)> = Vec::new();
        for r in &runs {
            if r.name != name || r.target != target {
                bail!(
                    "these runs are from different tests: `{}` against {} and `{}` against {}",
                    name,
                    target,
                    r.name,
                    r.target
                );
            }
            if r.shards != shards {
                bail!(
                    "`{name}` was split into {shards} shards in one run and {} in another",
                    r.shards
                );
            }
            if r.groups != groups {
                bail!("`{name}`: the runs have different groups or profiles");
            }
            if r.started_ms.abs_diff(started_ms) > 2000 {
                bail!(
                    "`{name}`: the shards had different start times ({} and {} UTC); give \
                     every machine the same start time",
                    super::report::utc(started_ms / 1000),
                    super::report::utc(r.started_ms / 1000)
                );
            }
            for m in &r.machines {
                if let Some((_, other)) = seen.iter().find(|(s, _)| *s == m.shard) {
                    bail!(
                        "shard {} of `{name}` appears twice (from {other} and {}): each \
                         machine needs its own shard number",
                        m.shard,
                        m.name
                    );
                }
                seen.push((m.shard, m.name.clone()));
            }
        }

        let mut data = Recorded {
            groups: first.data.groups.clone(),
            ..Default::default()
        };
        let mut ticks: BTreeMap<(u32, u8), (usize, usize)> = BTreeMap::new();
        let mut machines: Vec<Machine> = Vec::new();
        let mut thresholds = first.thresholds.clone();
        let kind = first.kind;
        let mut duration_s: f64 = 0.0;
        let mut breaks: Vec<(Break, String)> = Vec::new();
        for r in runs {
            let offset = machines.len() as u8;
            let machine_name = r
                .machines
                .first()
                .map(|m| m.name.clone())
                .unwrap_or_default();
            // the same step can have a different index on every machine
            let map: Vec<u16> = r
                .data
                .steps
                .iter()
                .map(|st| match data.steps.iter().position(|x| x == st) {
                    Some(i) => i as u16,
                    None => {
                        data.steps.push(st.clone());
                        (data.steps.len() - 1) as u16
                    }
                })
                .collect();
            data.samples.extend(r.data.samples.into_iter().map(|mut s| {
                if s.step != ITERATION {
                    s.step = map[s.step as usize];
                }
                s
            }));
            data.drops.extend(r.data.drops);
            for (k, e) in r.data.errors {
                let m = data.errors.entry(k).or_insert(ErrorAgg {
                    count: 0,
                    first_ms: u32::MAX,
                    first_vu: e.first_vu,
                    group: e.group,
                });
                m.count += e.count;
                if e.first_ms < m.first_ms {
                    m.first_ms = e.first_ms;
                    m.first_vu = e.first_vu;
                }
            }
            for k in r.data.ticks {
                let e = ticks.entry((k.t, k.group)).or_default();
                e.0 += k.active;
                e.1 += k.pool;
            }
            data.host.extend(r.data.host.into_iter().map(|mut h| {
                h.machine += offset;
                h
            }));
            data.setup_ms.extend(r.data.setup_ms);
            data.setup_failed += r.data.setup_failed;
            data.interrupted += r.data.interrupted;
            machines.extend(r.machines);
            duration_s = duration_s.max(r.duration_s);
            if let Some(b) = r.broke {
                breaks.push((b, machine_name));
            }
            for t in r.thresholds {
                if !thresholds.contains(&t) {
                    thresholds.push(t);
                }
            }
        }
        machines.sort_by_key(|m| m.shard);
        data.samples.sort_by_key(|s| s.t_ms);
        data.drops.sort_unstable();
        // the merged plan is the whole profile again, not one shard's part
        data.ticks = ticks
            .into_iter()
            .map(|((t, g), (active, pool))| Tick {
                t,
                group: g,
                target: groups[g as usize]
                    .profile
                    .target_at(Duration::from_secs(t as u64))
                    .0,
                active,
                pool,
            })
            .collect();

        // every machine checks the thresholds on its own share; the first to stop counts,
        // with the load of every machine that stopped added up
        breaks.sort_by(|a, b| a.0.at_s.total_cmp(&b.0.at_s));
        let broke = breaks.first().map(|(b, who)| Break {
            at_s: b.at_s,
            stage: b.stage.clone(),
            reason: format!("{} (seen first on {who})", b.reason),
            loads: b
                .loads
                .iter()
                .enumerate()
                .map(|(i, l)| GroupLoad {
                    group: l.group.clone(),
                    unit: l.unit.clone(),
                    at_break: breaks
                        .iter()
                        .filter_map(|(x, _)| x.loads.get(i))
                        .map(|x| x.at_break)
                        .sum(),
                    last_good: breaks
                        .iter()
                        .filter_map(|(x, _)| x.loads.get(i))
                        .map(|x| x.last_good)
                        .sum(),
                })
                .collect(),
        });

        Ok(LoadRun {
            format: RUN_FORMAT,
            name,
            target,
            kind,
            thresholds,
            shards,
            groups,
            started_ms,
            duration_s,
            machines,
            broke,
            data,
        })
    }
}

/// Read the shards' run files, merge them and build the report.
pub fn merge_files(paths: &[impl AsRef<Path>]) -> Result<LoadReport> {
    let runs = paths
        .iter()
        .map(LoadRun::read)
        .collect::<Result<Vec<_>>>()?;
    Ok(LoadRun::merge(runs)?.report())
}

/// This machine's name, for the report.
pub fn machine_name() -> String {
    sysinfo::System::host_name()
        .ok()
        .or_else(|| std::env::var("COMPUTERNAME").ok())
        .or_else(|| std::env::var("HOSTNAME").ok())
        .unwrap_or_else(|| "this machine".to_string())
}

/// A shared start time: unix seconds (`1797450600`) or UTC (`2026-12-16T19:30:00Z`, seconds
/// optional).
pub fn parse_start_time(s: &str) -> Result<SystemTime> {
    let s = s.trim();
    if let Ok(secs) = s.parse::<u64>() {
        return Ok(UNIX_EPOCH + Duration::from_secs(secs));
    }
    let bad = || format!("start time `{s}`: give unix seconds or UTC like 2026-12-16T19:30:00Z");
    let body = s
        .strip_suffix('Z')
        .or_else(|| s.strip_suffix('z'))
        .with_context(bad)?;
    let (date, time) = body.split_once(['T', 't', ' ']).with_context(bad)?;
    let d: Vec<i64> = date
        .split('-')
        .map(|p| p.parse())
        .collect::<Result<_, _>>()
        .ok()
        .with_context(bad)?;
    let t: Vec<i64> = time
        .split(':')
        .map(|p| p.parse())
        .collect::<Result<_, _>>()
        .ok()
        .with_context(bad)?;
    let ([y, m, day], [hh, mm, ss @ ..]) = (d.as_slice(), t.as_slice()) else {
        bail!(bad());
    };
    let ss = ss.first().copied().unwrap_or(0);
    if !(1..=12).contains(m)
        || !(1..=31).contains(day)
        || !(0..24).contains(hh)
        || !(0..60).contains(mm)
        || !(0..61).contains(&ss)
        || t.len() > 3
    {
        bail!(bad());
    }
    let days = days_from_civil(*y, *m, *day);
    let secs = days * 86400 + hh * 3600 + mm * 60 + ss;
    if secs < 0 {
        bail!(bad());
    }
    Ok(UNIX_EPOCH + Duration::from_secs(secs as u64))
}

/// Days since 1970-01-01 (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shards_split_the_load() {
        let s: Vec<Shard> = (1..=4).map(|i| Shard::new(i, 4).unwrap()).collect();
        let users: Vec<f64> = s.iter().map(|x| x.level(10.0, Model::Users)).collect();
        assert_eq!(users, [3.0, 3.0, 2.0, 2.0]);
        let rate: f64 = s
            .iter()
            .map(|x| x.level(150.0, Model::Arrivals { max_users: 1 }))
            .sum();
        assert!((rate - 150.0).abs() < 1e-9);
        assert_eq!(s[0].max_users(10), 3);
        // ids interleave, so they never collide
        let mut ids: Vec<usize> = s
            .iter()
            .flat_map(|x| (1..=5).map(|l| x.user_id(l)))
            .collect();
        ids.sort_unstable();
        assert_eq!(ids, (1..=20).collect::<Vec<_>>());
        assert_eq!(Shard::parse("2/4").unwrap(), s[1]);
        assert_eq!(Shard::parse("3-of-4").unwrap(), s[2]);
        assert!(Shard::parse("5/4").is_err());
        assert!(Shard::parse("0/4").is_err());
    }

    #[test]
    fn start_times() {
        let t = parse_start_time("2026-12-16T19:30:00Z").unwrap();
        assert_eq!(
            t.duration_since(UNIX_EPOCH).unwrap().as_secs(),
            1_797_379_200 + 19 * 3600 + 30 * 60
        );
        assert_eq!(parse_start_time("2026-12-16T19:30Z").unwrap(), t);
        assert_eq!(parse_start_time("1797449400").unwrap(), t);
        assert!(
            parse_start_time("2026-12-16T19:30:00").is_err(),
            "local time is ambiguous"
        );
        assert!(parse_start_time("tomorrow").is_err());
    }
}
