//! pneumatic-monitor: config-driven synthetic checks for servers, built for monitoring (Zabbix,
//! or anything that reads Nagios-style exit codes or JSON).
//!
//! One run reads a checks file, runs every check with a time limit, prints one report and
//! exits with the worst status: 0 OK, 1 WARNING, 2 CRITICAL, 3 UNKNOWN. Most checks need no
//! browser at all (the `http` engine: status, text, timing, TLS certificate, security
//! headers, the Blazor hub); `browser` checks start Chrome or Edge headless only for the
//! length of the check and leave nothing running.
//!
//! ```no_run
//! # async fn demo() -> anyhow::Result<()> {
//! let cfg = pneumatic::monitor::Config::load("checks.yaml".as_ref())?;
//! let report = pneumatic::monitor::run(&cfg, &Default::default()).await;
//! println!("{}", report.to_text());
//! std::process::exit(report.status);
//! # }
//! ```
//!
//! See `docs/monitor.md` for the checks file reference and the Zabbix set-up.

pub mod browser;
pub mod config;
pub mod eventlog;
pub mod http;
pub mod install;
pub mod lock;
pub mod soak;
pub mod sql;
pub mod tls;
pub mod winsec;
pub use crate::zabbix;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use config::{Check, CheckKind, Config, Dur, OnFail};

/// Nagios / Zabbix-style status. The numbers are the exit codes and the values Zabbix sees.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Status {
    Ok,
    Warning,
    Critical,
    /// The check could not run (bad config, missing variable, run timed out, ...).
    Unknown,
}

impl Status {
    pub fn code(self) -> i32 {
        match self {
            Status::Ok => 0,
            Status::Warning => 1,
            Status::Critical => 2,
            Status::Unknown => 3,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Status::Ok => "OK",
            Status::Warning => "WARNING",
            Status::Critical => "CRITICAL",
            Status::Unknown => "UNKNOWN",
        }
    }
    /// How bad, for picking the overall status: CRITICAL > UNKNOWN > WARNING > OK.
    fn rank(self) -> u8 {
        match self {
            Status::Ok => 0,
            Status::Warning => 1,
            Status::Unknown => 2,
            Status::Critical => 3,
        }
    }
    pub fn worst(self, other: Status) -> Status {
        if other.rank() > self.rank() {
            other
        } else {
            self
        }
    }
}

/// What one check found.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckResult {
    pub name: String,
    pub kind: String,
    /// 0 OK, 1 WARNING, 2 CRITICAL, 3 UNKNOWN (what Zabbix items read)
    pub status: i32,
    pub status_text: Status,
    /// One line for an operator: what was checked and what was wrong. Masked.
    pub message: String,
    pub duration_ms: u64,
    /// Check-specific facts (HTTP status, bytes, days left, findings, memory used, ...). Masked.
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub details: Value,
}

/// What a check implementation returns; the runner adds name, kind and timing.
#[derive(Debug, Clone)]
pub struct Outcome {
    pub status: Status,
    pub message: String,
    pub details: Value,
}

impl Outcome {
    pub fn ok(msg: impl Into<String>) -> Self {
        Self::new(Status::Ok, msg)
    }
    pub fn new(status: Status, msg: impl Into<String>) -> Self {
        Self {
            status,
            message: msg.into(),
            details: Value::Null,
        }
    }
    pub fn with(mut self, details: Value) -> Self {
        self.details = details;
        self
    }
}

/// Collects the problems one check finds, then picks its status and message.
#[derive(Debug, Default)]
pub(crate) struct Problems {
    crit: Vec<String>,
    warn: Vec<String>,
}

impl Problems {
    pub fn fail(&mut self, s: impl Into<String>) {
        self.crit.push(s.into());
    }
    pub fn warn(&mut self, s: impl Into<String>) {
        self.warn.push(s.into());
    }
    /// Time limits: over `max` fails, over `warn` warns.
    pub fn timing(&mut self, ms: u64, warn: Option<u64>, max: Option<u64>) {
        if let Some(m) = max
            && ms > m
        {
            self.fail(format!("took {ms} ms (limit {m} ms)"));
        } else if let Some(w) = warn
            && ms > w
        {
            self.warn(format!("took {ms} ms (warning above {w} ms)"));
        }
    }
    /// `on_fail: warning` turns failures into warnings.
    pub fn finish(self, on_fail: OnFail, ok_msg: String) -> (Status, String) {
        if !self.crit.is_empty() {
            let status = match on_fail {
                OnFail::Critical => Status::Critical,
                OnFail::Warning => Status::Warning,
            };
            let mut all = self.crit;
            all.extend(self.warn);
            (status, all.join("; "))
        } else if !self.warn.is_empty() {
            (Status::Warning, self.warn.join("; "))
        } else {
            (Status::Ok, ok_msg)
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Counts {
    pub ok: usize,
    pub warning: usize,
    pub critical: usize,
    pub unknown: usize,
}

/// One run: what Zabbix receives and what the text output shows.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunReport {
    pub tool: String,
    pub version: String,
    /// `name` from the checks file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub host: String,
    /// Seconds since the Unix epoch.
    pub started: u64,
    pub duration_ms: u64,
    pub status: i32,
    pub status_text: Status,
    pub counts: Counts,
    /// The checks file's format version (`version:`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checks_version: Option<u32>,
    /// Which revision of the checks file ran: the start of its SHA-1. Lets a central Zabbix
    /// see which sites run which file during a staged rollout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checks_hash: Option<String>,
    pub checks: Vec<CheckResult>,
}

impl RunReport {
    fn build(
        name: Option<String>,
        started: SystemTime,
        took: Duration,
        checks: Vec<CheckResult>,
    ) -> Self {
        let mut counts = Counts::default();
        let mut status = Status::Ok;
        for c in &checks {
            status = status.worst(c.status_text);
            match c.status_text {
                Status::Ok => counts.ok += 1,
                Status::Warning => counts.warning += 1,
                Status::Critical => counts.critical += 1,
                Status::Unknown => counts.unknown += 1,
            }
        }
        RunReport {
            tool: "pneumatic-monitor".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            name,
            host: hostname(),
            started: started
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0),
            duration_ms: took.as_millis() as u64,
            status: status.code(),
            status_text: status,
            counts,
            checks_version: None,
            checks_hash: None,
            checks,
        }
    }

    /// A report for a run that could not start (bad checks file, another run still going).
    pub fn failed(name: Option<String>, message: &str) -> Self {
        let mut r = Self::build(name, SystemTime::now(), Duration::ZERO, Vec::new());
        r.status = Status::Unknown.code();
        r.status_text = Status::Unknown;
        r.checks.push(CheckResult {
            name: "pneumatic-monitor".into(),
            kind: "run".into(),
            status: Status::Unknown.code(),
            status_text: Status::Unknown,
            message: mask_text(message),
            duration_ms: 0,
            details: Value::Null,
        });
        r.counts.unknown = 1;
        r
    }

    pub fn status(&self) -> Status {
        self.status_text
    }

    pub fn summary(&self) -> String {
        let c = &self.counts;
        let mut parts = Vec::new();
        for (n, l) in [
            (c.critical, "critical"),
            (c.unknown, "unknown"),
            (c.warning, "warning"),
            (c.ok, "ok"),
        ] {
            if n > 0 {
                parts.push(format!("{n} {l}"));
            }
        }
        if parts.is_empty() {
            "no checks".into()
        } else {
            parts.join(", ")
        }
    }

    /// For people: one line per check, worst first.
    pub fn to_text(&self) -> String {
        let mut s = format!(
            "pneumatic-monitor {}{}: {} ({}) in {:.1} s\n",
            self.status_text.label(),
            self.name
                .as_deref()
                .map(|n| format!(" [{n}]"))
                .unwrap_or_default(),
            self.host,
            self.summary(),
            self.duration_ms as f64 / 1000.0
        );
        let mut order: Vec<&CheckResult> = self.checks.iter().collect();
        order.sort_by_key(|c| std::cmp::Reverse(c.status_text.rank()));
        let w = order.iter().map(|c| c.name.len()).max().unwrap_or(4);
        for c in order {
            s.push_str(&format!(
                "  {:<8}  {:<w$}  {:>6} ms  {}\n",
                c.status_text.label(),
                c.name,
                c.duration_ms,
                c.message
            ));
        }
        s
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_else(|_| "{}".into())
    }
}

/// Options for one run, usually from the command line.
#[derive(Debug, Clone, Default)]
pub struct RunSettings {
    /// Only these checks (by name); empty: all enabled checks.
    pub only: Vec<String>,
    /// Overrides `run.timeout`.
    pub timeout: Option<Duration>,
}

/// Run the checks and return the report. Never panics on a check failure: every problem,
/// including a timeout, becomes a result.
pub async fn run(cfg: &Config, settings: &RunSettings) -> RunReport {
    let started = SystemTime::now();
    let t0 = Instant::now();
    let selected: Vec<&Check> = cfg
        .checks
        .iter()
        .filter(|c| {
            if settings.only.is_empty() {
                c.enabled
            } else {
                settings.only.iter().any(|n| n == &c.name)
            }
        })
        .collect();
    let unknown_names: Vec<&String> = settings
        .only
        .iter()
        .filter(|n| !cfg.checks.iter().any(|c| &&c.name == n))
        .collect();

    let slots: Arc<Mutex<Vec<Option<CheckResult>>>> =
        Arc::new(Mutex::new(vec![None; selected.len()]));
    let browser_gate = Arc::new(tokio::sync::Semaphore::new(1));
    let total = settings.timeout.unwrap_or(cfg.run.timeout.0);

    let work = futures::stream::iter(selected.iter().enumerate().map(|(i, c)| {
        let slots = slots.clone();
        let gate = browser_gate.clone();
        async move {
            let r = run_one(cfg, c, &gate).await;
            slots.lock().unwrap()[i] = Some(r);
        }
    }))
    .buffer_unordered(cfg.run.concurrency.max(1))
    .for_each(|_| async {});

    let timed_out = tokio::time::timeout(total, work).await.is_err();

    let filled = std::mem::take(&mut *slots.lock().unwrap());
    let mut results: Vec<CheckResult> = filled
        .into_iter()
        .zip(&selected)
        .map(|(r, c)| {
            r.unwrap_or_else(|| CheckResult {
                name: c.name.clone(),
                kind: c.kind.name().into(),
                status: Status::Unknown.code(),
                status_text: Status::Unknown,
                message: format!(
                    "not finished: the whole run hit its {} s limit (run.timeout)",
                    total.as_secs()
                ),
                duration_ms: 0,
                details: Value::Null,
            })
        })
        .collect();
    if timed_out {
        tracing::warn!("run timed out after {:?}", total);
    }
    for n in unknown_names {
        results.push(CheckResult {
            name: n.clone(),
            kind: "run".into(),
            status: Status::Unknown.code(),
            status_text: Status::Unknown,
            message: format!("no check named `{n}` in the checks file"),
            duration_ms: 0,
            details: Value::Null,
        });
    }
    let mut report = RunReport::build(cfg.name.clone(), started, t0.elapsed(), results);
    report.checks_version = Some(cfg.version);
    report.checks_hash = cfg.file_hash.clone();
    report
}

async fn run_one(cfg: &Config, c: &Check, browser_gate: &tokio::sync::Semaphore) -> CheckResult {
    // Browser checks run one at a time: a low-end server should never hold two Chromiums.
    let _permit = match &c.kind {
        CheckKind::Browser(_) => browser_gate.acquire().await.ok(),
        _ => None,
    };
    let limit = cfg.timeout_of(c);
    let t = Instant::now();
    let fut = async {
        match &c.kind {
            CheckKind::Http(h) => http::check_http(cfg, c, h).await,
            CheckKind::BlazorNegotiate(b) => http::check_blazor(cfg, c, b).await,
            CheckKind::Security(s) => http::check_security(cfg, c, s).await,
            CheckKind::Tls(x) => tls::check(c, x, limit).await,
            CheckKind::Browser(b) => browser::check(cfg, c, b).await,
            CheckKind::Sql(s) => sql::check(cfg, c, s, limit).await,
            CheckKind::SqlProc(_) | CheckKind::SqlFreshness(_) | CheckKind::SqlCompare(_) => {
                sql::check_db(cfg, c, limit).await
            }
        }
    };
    let outcome = match tokio::time::timeout(limit, fut).await {
        Ok(Ok(o)) => o,
        Ok(Err(e)) => Outcome::new(
            match c.on_fail {
                OnFail::Critical => Status::Critical,
                OnFail::Warning => Status::Warning,
            },
            format!("{e:#}"),
        ),
        Err(_) => Outcome::new(
            match c.on_fail {
                OnFail::Critical => Status::Critical,
                OnFail::Warning => Status::Warning,
            },
            format!("timed out after {} ms", limit.as_millis()),
        ),
    };
    let ms = t.elapsed().as_millis() as u64;
    let message = mask_text(&cfg.mask(&outcome.message));
    let details = mask_value(cfg, outcome.details);
    tracing::info!(check = %c.name, status = outcome.status.label(), ms, "{message}");
    CheckResult {
        name: c.name.clone(),
        kind: c.kind.name().into(),
        status: outcome.status.code(),
        status_text: outcome.status,
        message,
        duration_ms: ms,
        details,
    }
}

/// Mask personal-data-like values and secrets (tokens, connection strings) in text.
pub fn mask_text(s: &str) -> String {
    crate::leaks::mask_secrets(&crate::sensitive::Scanner::default_ref().mask_text(s))
}

fn mask_value(cfg: &Config, v: Value) -> Value {
    match v {
        Value::String(s) => Value::String(mask_text(&cfg.mask(&s))),
        Value::Array(a) => Value::Array(a.into_iter().map(|x| mask_value(cfg, x)).collect()),
        Value::Object(m) => Value::Object(
            m.into_iter()
                .map(|(k, x)| (k, mask_value(cfg, x)))
                .collect(),
        ),
        other => other,
    }
}

/// This machine's name, for reports.
pub fn hostname() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| sysinfo::System::host_name().ok())
        .unwrap_or_else(|| "unknown".into())
}

/// Zabbix low-level discovery data for the checks: `[{"{#CHECK}": "...", "{#KIND}": "..."}]`.
pub fn discovery(cfg: &Config) -> Value {
    Value::Array(
        cfg.checks
            .iter()
            .filter(|c| c.enabled)
            .map(|c| {
                serde_json::json!({
                    "{#CHECK}": c.name,
                    "{#KIND}": c.kind.name(),
                    "{#DESCRIPTION}": c.description,
                })
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worst_status() {
        assert_eq!(Status::Ok.worst(Status::Warning), Status::Warning);
        assert_eq!(Status::Warning.worst(Status::Unknown), Status::Unknown);
        assert_eq!(Status::Unknown.worst(Status::Critical), Status::Critical);
        assert_eq!(Status::Critical.worst(Status::Ok), Status::Critical);
    }

    #[test]
    fn problems_pick_status() {
        let mut p = Problems::default();
        p.timing(900, Some(500), Some(2000));
        assert_eq!(p.finish(OnFail::Critical, "fine".into()).0, Status::Warning);
        let mut p = Problems::default();
        p.fail("status 500");
        assert_eq!(p.finish(OnFail::Warning, "fine".into()).0, Status::Warning);
        let mut p = Problems::default();
        p.fail("status 500");
        let (s, m) = p.finish(OnFail::Critical, "fine".into());
        assert_eq!((s, m.as_str()), (Status::Critical, "status 500"));
    }

    #[test]
    fn failed_report_is_unknown() {
        let r = RunReport::failed(None, "checks file missing");
        assert_eq!(r.status, 3);
        assert_eq!(r.checks.len(), 1);
        assert!(r.to_text().contains("UNKNOWN"));
    }
}
