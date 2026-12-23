//! Free memory and CPU load on this machine, and how many test workers fit.
//!
//! Browsers are the biggest memory users in a test run, and a machine that runs short of
//! memory makes tests time out at random. [`plan_workers`] starts fewer workers when memory is
//! short, and [`wait_for_memory`] holds a new test back until enough is free again.
//!
//! ```no_run
//! use pneumatic::memory::{MemoryLimits, plan_workers, system_memory};
//! let limits = MemoryLimits::default(); // 1 GB kept free, 500 MB per worker
//! let plan = plan_workers(8, system_memory().available_mb, &limits);
//! println!("{}", plan.summary());
//! ```

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sysinfo::{CpuRefreshKind, MemoryRefreshKind, RefreshKind, System};

/// Memory of the machine, or of the container when it has a memory limit (cgroup).
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq)]
pub struct SystemMemory {
    pub total_mb: f64,
    pub available_mb: f64,
    /// true when the numbers come from a container (cgroup) limit
    pub limited: bool,
}

impl SystemMemory {
    pub fn used_percent(&self) -> f64 {
        if self.total_mb <= 0.0 {
            return 0.0;
        }
        ((self.total_mb - self.available_mb) / self.total_mb * 100.0).clamp(0.0, 100.0)
    }
}

const MB: f64 = 1024.0 * 1024.0;

/// Memory right now (zeros when the OS will not say). Takes well under a millisecond.
pub fn system_memory() -> SystemMemory {
    let Ok(mut s) = System::new_with_specifics(
        RefreshKind::nothing().with_memory(MemoryRefreshKind::nothing().with_ram()),
    ) else {
        return SystemMemory::default();
    };
    s.refresh_memory_specifics(MemoryRefreshKind::nothing().with_ram());
    let mut m = SystemMemory {
        total_mb: s.total_memory() as f64 / MB,
        available_mb: s.available_memory() as f64 / MB,
        limited: false,
    };
    if let Some(c) = s.cgroup_limits()
        && c.total_memory > 0
        && (c.total_memory as f64 / MB) < m.total_mb
    {
        m.total_mb = c.total_memory as f64 / MB;
        m.available_mb = m.available_mb.min(c.free_memory as f64 / MB);
        m.limited = true;
    }
    m
}

/// How busy all CPUs were, 0 to 100, measured over `window` (at least 200 ms, the shortest
/// window the OS counters allow). Blocks for that long; call it from a blocking thread.
/// `None` when the OS will not say.
pub fn cpu_busy_percent(window: Duration) -> Option<f32> {
    let mut s = System::new_with_specifics(
        RefreshKind::nothing().with_cpu(CpuRefreshKind::nothing().with_usage()),
    )
    .ok()?;
    s.refresh_cpu_usage();
    std::thread::sleep(window.max(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL));
    s.refresh_cpu_usage();
    let v = s.global_cpu_usage();
    v.is_finite().then_some(v.clamp(0.0, 100.0))
}

/// How much memory a worker needs and how much to keep free for everything else.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct MemoryLimits {
    /// Off: start the requested number of workers and never wait.
    pub enabled: bool,
    /// Memory to leave free for the system and the app under test, in MB.
    pub reserve_mb: f64,
    /// Memory one worker (its browser and its share of the runner) needs, in MB.
    pub per_worker_mb: f64,
    /// Longest a new test waits for memory before it starts anyway.
    #[serde(with = "secs")]
    pub max_wait: Duration,
    /// How often to look again while waiting.
    #[serde(with = "secs")]
    pub poll: Duration,
}

impl Default for MemoryLimits {
    fn default() -> Self {
        Self {
            enabled: true,
            reserve_mb: 1024.0,
            per_worker_mb: 500.0,
            max_wait: Duration::from_secs(120),
            poll: Duration::from_millis(500),
        }
    }
}

impl MemoryLimits {
    /// Defaults with any of `PNEUMATIC_MEMORY_AWARE` (`0`/`off` turns it off), `PNEUMATIC_MIN_FREE_MB`,
    /// `PNEUMATIC_WORKER_MB` and `PNEUMATIC_MEMORY_WAIT_S` applied.
    pub fn from_env() -> Self {
        let mut l = Self::default();
        let num = |k: &str| {
            std::env::var(k)
                .ok()
                .and_then(|v| v.trim().parse::<f64>().ok())
                .filter(|v| v.is_finite() && *v >= 0.0)
        };
        if let Ok(v) = std::env::var("PNEUMATIC_MEMORY_AWARE") {
            l.enabled = !matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "0" | "off" | "false" | "no"
            );
        }
        if let Some(v) = num("PNEUMATIC_MIN_FREE_MB") {
            l.reserve_mb = v;
        }
        if let Some(v) = num("PNEUMATIC_WORKER_MB") {
            l.per_worker_mb = v;
        }
        if let Some(v) = num("PNEUMATIC_MEMORY_WAIT_S") {
            l.max_wait = crate::dbcheck::secs(v);
        }
        l
    }

    /// True when another worker fits in `available_mb`.
    pub fn has_room(&self, available_mb: f64) -> bool {
        !self.enabled || available_mb >= self.reserve_mb + self.per_worker_mb
    }
}

mod secs {
    use serde::{Deserialize, Deserializer, Serializer};
    use std::time::Duration;
    pub fn serialize<S: Serializer>(d: &Duration, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_f64(d.as_secs_f64())
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Duration, D::Error> {
        let v = f64::deserialize(d)?;
        // NaN, infinite or negative: no wait
        Ok(if v.is_finite() {
            crate::dbcheck::secs(v)
        } else {
            Duration::ZERO
        })
    }
}

/// How many workers to start.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct WorkerPlan {
    pub requested: usize,
    pub workers: usize,
    pub available_mb: f64,
    /// why fewer workers than requested, when that is the case
    pub reason: Option<String>,
}

impl WorkerPlan {
    pub fn summary(&self) -> String {
        match &self.reason {
            Some(r) => format!("{} of {} workers: {r}", self.workers, self.requested),
            None => format!(
                "{} workers ({:.0} MB free)",
                self.workers, self.available_mb
            ),
        }
    }
}

/// Workers that fit in `available_mb`: what is left after `reserve_mb`, divided by
/// `per_worker_mb`, between 1 and `requested`. Always at least one, so a run never stalls.
pub fn plan_workers(requested: usize, available_mb: f64, limits: &MemoryLimits) -> WorkerPlan {
    let requested = requested.max(1);
    let mut plan = WorkerPlan {
        requested,
        workers: requested,
        available_mb,
        reason: None,
    };
    if !limits.enabled || limits.per_worker_mb <= 0.0 {
        return plan;
    }
    let spare = available_mb - limits.reserve_mb;
    let fits = if spare <= 0.0 {
        0
    } else {
        (spare / limits.per_worker_mb).floor() as usize
    };
    if fits < requested {
        plan.workers = fits.max(1);
        plan.reason = Some(format!(
            "{available_mb:.0} MB free, {:.0} MB kept free, {:.0} MB per worker",
            limits.reserve_mb, limits.per_worker_mb
        ));
    }
    plan
}

/// What a wait for memory came to.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct MemoryWait {
    pub waited_s: f64,
    pub available_mb: f64,
    /// true when `max_wait` ran out and the test started anyway
    pub gave_up: bool,
}

impl MemoryWait {
    pub fn waited(&self) -> bool {
        self.gave_up || self.waited_s > 0.0
    }
    pub fn summary(&self) -> String {
        if self.gave_up {
            format!(
                "waited {:.1}s for memory, started anyway with {:.0} MB free",
                self.waited_s, self.available_mb
            )
        } else {
            format!(
                "waited {:.1}s for memory ({:.0} MB free)",
                self.waited_s, self.available_mb
            )
        }
    }
}

/// Wait until another worker fits, reading free memory with `available` (use
/// `|| system_memory().available_mb`). Returns at once when it already fits or the limits are
/// off, and after `max_wait` at the latest.
pub async fn wait_for_memory(
    limits: &MemoryLimits,
    mut available: impl FnMut() -> f64,
) -> MemoryWait {
    let start = Instant::now();
    let mut slept = false;
    loop {
        let mb = available();
        if limits.has_room(mb) {
            return MemoryWait {
                // no pause at all reads as 0, so `waited()` is false
                waited_s: if slept {
                    start.elapsed().as_secs_f64()
                } else {
                    0.0
                },
                available_mb: mb,
                gave_up: false,
            };
        }
        if start.elapsed() >= limits.max_wait {
            return MemoryWait {
                waited_s: start.elapsed().as_secs_f64(),
                available_mb: mb,
                gave_up: true,
            };
        }
        tokio::time::sleep(limits.poll.max(Duration::from_millis(10))).await;
        slept = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits() -> MemoryLimits {
        MemoryLimits {
            reserve_mb: 1000.0,
            per_worker_mb: 500.0,
            max_wait: Duration::from_millis(200),
            poll: Duration::from_millis(10),
            ..Default::default()
        }
    }

    #[test]
    fn plenty_of_memory_keeps_the_request() {
        let p = plan_workers(4, 16000.0, &limits());
        assert_eq!(p.workers, 4);
        assert!(p.reason.is_none());
    }

    #[test]
    fn short_memory_starts_fewer() {
        // 3200 - 1000 = 2200 spare, 4 workers of 500 fit
        let p = plan_workers(8, 3200.0, &limits());
        assert_eq!(p.workers, 4);
        assert!(p.reason.as_deref().unwrap().contains("3200 MB free"));
        assert!(p.summary().starts_with("4 of 8 workers"));
    }

    #[test]
    fn never_fewer_than_one() {
        assert_eq!(plan_workers(8, 200.0, &limits()).workers, 1);
        assert_eq!(plan_workers(0, 99999.0, &limits()).workers, 1);
    }

    #[test]
    fn off_means_as_requested() {
        let l = MemoryLimits {
            enabled: false,
            ..limits()
        };
        assert_eq!(plan_workers(6, 10.0, &l).workers, 6);
        assert!(l.has_room(0.0));
    }

    #[tokio::test]
    async fn waits_until_memory_frees_up() {
        let mut reads = [800.0, 900.0, 2000.0].into_iter();
        let w = wait_for_memory(&limits(), || reads.next().unwrap_or(2000.0)).await;
        assert!(!w.gave_up);
        assert!(w.waited());
        assert_eq!(w.available_mb, 2000.0);
    }

    #[tokio::test]
    async fn gives_up_after_max_wait() {
        let w = wait_for_memory(&limits(), || 100.0).await;
        assert!(w.gave_up);
        assert!(w.summary().contains("started anyway"));
    }

    #[test]
    fn reads_this_machine() {
        let m = system_memory();
        assert!(m.total_mb > 0.0);
        assert!(m.available_mb >= 0.0 && m.available_mb <= m.total_mb + 1.0);
    }
}
