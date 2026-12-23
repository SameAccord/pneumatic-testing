//! The SQL Server checks. Need the `mssql` feature; without it they report UNKNOWN and say so.
//!
//! - `sql`: one read-only query, with expectations on the row count, the first value and
//!   the time it took.
//! - `sql_proc`: an allowlisted stored procedure, run inside a transaction that is always
//!   rolled back (by default), checked for its return value, result sets and time.
//! - `sql_freshness`: "is the data current?": a timestamp from a SELECT must be no older
//!   than `max_age`, measured on the database server's clock.
//! - `sql_compare`: two single values (source system and downtime copy) must agree.
//!
//! The last three run on the engine in [`crate::dbcheck`], so they behave exactly like the
//! database checks in test suites. Only a single `SELECT` / `WITH ... SELECT` is accepted as
//! a query. Use a login that can only read (and run the listed procedures): the guards are
//! guard rails, the login's permissions are the real protection. Values from the database
//! are never copied into the report (they may be patient data); only counts, timings, ages
//! and numeric differences are.

use std::collections::BTreeMap;
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use serde_json::json;

use super::config::{Check, CheckKind, Config, RunOptions, SqlCheck, SqlSide};
use super::{Outcome, Problems};
use crate::dbcheck::{self, DbChecks};

/// Default `lock_timeout` for `sql_proc`.
const LOCK_TIMEOUT: Duration = Duration::from_secs(5);

/// Check a SQL check when the checks file is loaded: read-only queries, allowlisted
/// procedures, parameter names, result-set expectations, `warn_age` below `max_age`.
pub fn validate(c: &Check, run: &RunOptions) -> Result<()> {
    match &c.kind {
        CheckKind::Sql(s) => crate::sql::check_read_only(&s.query),
        CheckKind::SqlProc(p) => {
            if run.allow_procs.is_empty() {
                bail!(
                    "procedure {} is not allowed: list it under `run.allow_procs` to let checks run it",
                    p.proc
                );
            }
            validate_spec(c, run)
        }
        CheckKind::SqlFreshness(f) => {
            if let Some(w) = f.warn_age
                && w.0 >= f.max_age.0
            {
                bail!("warn_age must be less than max_age");
            }
            validate_spec(c, run)
        }
        CheckKind::SqlCompare(_) => validate_spec(c, run),
        _ => Ok(()),
    }
}

fn validate_spec(c: &Check, run: &RunOptions) -> Result<()> {
    let spec = spec(c, run, Duration::from_secs(30)).expect("a database check");
    // dbcheck names the check in its errors; the caller adds it again with the file context.
    spec.validate().map_err(|e| {
        anyhow!(
            "{}",
            format!("{e:#}").replace(&format!("check {:?}: ", c.name), "")
        )
    })
}

/// The [`crate::dbcheck`] spec for one monitor check, or `None` for kinds it does not run.
/// Connections are named `default`, `left` and `right`; the runner resolves them to the
/// check's connection strings.
fn spec(c: &Check, run: &RunOptions, limit: Duration) -> Option<DbChecks> {
    let name = c.name.clone();
    let side = |s: &SqlSide, conn: &str| dbcheck::Side {
        connection: Some(conn.into()),
        sql: s.query.clone(),
        params: s.params.clone(),
    };
    let (check, lock) = match &c.kind {
        CheckKind::SqlProc(p) => (
            dbcheck::Check::Proc(dbcheck::ProcCheck {
                name,
                connection: None,
                proc: p.proc.clone(),
                params: p.params.clone(),
                transaction: p.transaction,
                timeout: None,
                max_time: None,
                return_status: p.return_status,
                result_set_count: p.result_set_count,
                result_sets: p.result_sets.clone(),
            }),
            p.lock_timeout.map(|d| d.0),
        ),
        CheckKind::SqlFreshness(f) => (
            dbcheck::Check::Freshness(dbcheck::FreshnessCheck {
                name,
                connection: None,
                sql: f.query.clone(),
                params: f.params.clone(),
                max_age: dbcheck::Dur(f.max_age.0),
                timezone: f.timezone,
                timeout: None,
            }),
            None,
        ),
        CheckKind::SqlCompare(x) => (
            dbcheck::Check::Compare(dbcheck::CompareCheck {
                name,
                left: side(&x.left, "left"),
                right: side(&x.right, "right"),
                tolerance: x.tolerance,
                timeout: None,
            }),
            None,
        ),
        _ => return None,
    };
    // dbcheck maps connection names to environment variable names; the monitor resolves
    // them itself (see `connection`), so these names are only there to pass validation.
    let connections = BTreeMap::from([
        ("left".to_string(), dbcheck::DEFAULT_ENV.to_string()),
        ("right".to_string(), dbcheck::DEFAULT_ENV.to_string()),
    ]);
    Some(DbChecks {
        connections,
        allow_procs: run.allow_procs.clone(),
        defaults: dbcheck::Defaults {
            timeout: dbcheck::Dur(limit.max(Duration::from_millis(1))),
            lock_timeout: dbcheck::Dur(lock.unwrap_or(LOCK_TIMEOUT)),
            transaction: dbcheck::TxMode::Rollback,
        },
        checks: vec![check],
    })
}

/// The connection string for a check: its own, else `defaults.connection`, else `PNEUMATIC_MSSQL`.
pub fn connection(cfg: &Config, own: Option<&str>) -> Result<String> {
    let non_empty = |s: &&str| !s.trim().is_empty();
    if let Some(c) = own
        .filter(non_empty)
        .or(cfg.defaults.connection.as_deref().filter(non_empty))
    {
        return Ok(c.to_string());
    }
    match std::env::var(dbcheck::DEFAULT_ENV) {
        Ok(v) if !v.trim().is_empty() => Ok(v),
        _ => bail!(
            "no `connection` in the check or in `defaults`, and PNEUMATIC_MSSQL is not set \
             (write connection: ${{cred:NAME}}, ${{env:NAME}} or ${{file:PATH}})"
        ),
    }
}

/// Turn a dbcheck verdict into the monitor's status: a failed expectation or an error is
/// CRITICAL (or WARNING with `on_fail: warning`); slow queries and `warn_age` are WARNING.
#[cfg_attr(not(feature = "mssql"), allow(dead_code))]
fn outcome(c: &Check, r: dbcheck::CheckResult) -> Outcome {
    let mut p = Problems::default();
    match r.status {
        dbcheck::Status::Pass => {}
        dbcheck::Status::Fail if !r.problems.is_empty() => {
            for x in &r.problems {
                p.fail(x.clone());
            }
        }
        dbcheck::Status::Fail | dbcheck::Status::Error => p.fail(r.message.clone()),
    }
    let (warn_ms, max_ms, warn_age) = match &c.kind {
        CheckKind::SqlProc(x) => (x.warn_ms, x.max_ms, None),
        CheckKind::SqlFreshness(x) => (x.warn_ms, x.max_ms, x.warn_age),
        CheckKind::SqlCompare(x) => (x.warn_ms, x.max_ms, None),
        _ => (None, None, None),
    };
    if r.status != dbcheck::Status::Error {
        p.timing(r.elapsed_ms, warn_ms, max_ms);
    }
    if r.status == dbcheck::Status::Pass
        && let (Some(w), Some(age)) = (warn_age, r.value)
        && age > w.0.as_secs_f64()
    {
        p.warn(format!(
            "{}; warning above {}",
            r.message,
            dbcheck::fmt_duration(w.0)
        ));
    }
    let mut details = json!({ "elapsed_ms": r.elapsed_ms });
    if let Some(v) = r.value {
        // The number worth graphing: rows (proc), age in seconds (freshness), right minus
        // left (compare).
        details["value"] = json!(v);
        details["unit"] = json!(r.unit.as_deref().unwrap_or(""));
    }
    if r.problems.len() > 1 {
        details["problems"] = json!(r.problems);
    }
    let (status, message) = p.finish(c.on_fail, r.message);
    Outcome::new(status, message).with(details)
}

#[cfg(not(feature = "mssql"))]
const NO_MSSQL: &str = "this pneumatic-monitor was built without SQL Server support; rebuild with --features monitor,mssql";

#[cfg(not(feature = "mssql"))]
pub async fn check(_cfg: &Config, _c: &Check, _s: &SqlCheck, _limit: Duration) -> Result<Outcome> {
    Ok(Outcome::new(super::Status::Unknown, NO_MSSQL))
}

/// Run a `sql_proc`, `sql_freshness` or `sql_compare` check.
#[cfg(not(feature = "mssql"))]
pub async fn check_db(_cfg: &Config, _c: &Check, _limit: Duration) -> Result<Outcome> {
    Ok(Outcome::new(super::Status::Unknown, NO_MSSQL))
}

/// Run a `sql_proc`, `sql_freshness` or `sql_compare` check.
#[cfg(feature = "mssql")]
pub async fn check_db(cfg: &Config, c: &Check, limit: Duration) -> Result<Outcome> {
    let spec = spec(c, &cfg.run, limit).ok_or_else(|| anyhow!("not a database check"))?;
    let own = |side: &str| -> Option<String> {
        match (&c.kind, side) {
            (CheckKind::SqlProc(p), _) => p.connection.clone(),
            (CheckKind::SqlFreshness(f), _) => f.connection.clone(),
            (CheckKind::SqlCompare(x), "left") => x.left.connection.clone(),
            (CheckKind::SqlCompare(x), _) => x.right.connection.clone(),
            _ => None,
        }
    };
    let resolve = |name: &str| connection(cfg, own(name).as_deref());
    let report = dbcheck::run_with(&spec, resolve).await;
    let r = report
        .results
        .into_iter()
        .next()
        .ok_or_else(|| anyhow!("the check produced no result"))?;
    Ok(outcome(c, r))
}

#[cfg(feature = "mssql")]
pub async fn check(cfg: &Config, c: &Check, s: &SqlCheck, limit: Duration) -> Result<Outcome> {
    use anyhow::Context;
    use std::time::Instant;

    crate::sql::check_read_only(&s.query)?;
    let conn = connection(cfg, s.connection.as_deref())?;
    let t = Instant::now();
    let mut db = tokio::time::timeout(limit, crate::sql::Sql::connect(&conn))
        .await
        .map_err(|_| anyhow!("no connection to SQL Server within {} s", limit.as_secs()))?
        .context("connecting to SQL Server")?;
    let connect_ms = t.elapsed().as_millis() as u64;
    let params: Vec<&str> = s.params.iter().map(String::as_str).collect();
    let q = Instant::now();
    let rows = db
        .query_read_only(&s.query, &params)
        .await
        .map_err(|e| anyhow!("{}", crate::sql::without_values(&format!("{e:#}"))))?;
    let query_ms = q.elapsed().as_millis() as u64;

    let e = &s.expect;
    let mut p = Problems::default();
    let n = rows.len() as u64;
    if let Some(min) = e.min_rows
        && n < min
    {
        p.fail(format!("{n} row(s), expected at least {min}"));
    }
    if let Some(max) = e.max_rows
        && n > max
    {
        p.fail(format!("{n} row(s), expected at most {max}"));
    }
    let first: Option<&serde_json::Value> = rows.first().and_then(|r| r.values().next());
    let first_text = first.map(crate::sql::json_text);
    if e.scalar_min.is_some() || e.scalar_max.is_some() {
        match first_text
            .as_deref()
            .and_then(|t| t.trim().parse::<f64>().ok())
        {
            None => p.fail("the first value is not a number"),
            Some(v) => {
                if let Some(min) = e.scalar_min
                    && v < min
                {
                    p.fail(format!("value {v} is below {min}"));
                }
                if let Some(max) = e.scalar_max
                    && v > max
                {
                    p.fail(format!("value {v} is above {max}"));
                }
            }
        }
    }
    if let Some(want) = &e.scalar_equals
        && first_text.as_deref() != Some(want.as_str())
    {
        p.fail(match first_text {
            Some(_) => format!("the first value is not {want:?} (it is not shown)"),
            None => format!("no rows, expected the first value to be {want:?}"),
        });
    }
    p.timing(query_ms, e.warn_ms, e.max_ms);
    let (status, message) = p.finish(
        c.on_fail,
        format!("{n} row(s) in {query_ms} ms (connect {connect_ms} ms)"),
    );
    // Values are not copied into the report: they may be patient data.
    Ok(Outcome::new(status, message).with(json!({
        "rows": n,
        "connect_ms": connect_ms,
        "query_ms": query_ms,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::monitor::Status;

    fn cfg(yaml: &str) -> Result<Config> {
        Config::parse(yaml, false)
    }

    #[test]
    fn procedures_must_be_allowlisted() {
        let e = cfg("checks:\n  - {name: p, kind: sql_proc, proc: dbo.usp_Census}\n").unwrap_err();
        let msg = format!("{e:#}");
        assert!(
            msg.contains("run.allow_procs") && msg.contains("check `p`"),
            "{msg}"
        );

        let e = cfg(
            "run: {allow_procs: [dbo.usp_Other]}\nchecks:\n  - {name: p, kind: sql_proc, proc: usp_Census}\n",
        )
        .unwrap_err();
        assert!(format!("{e:#}").contains("not in allow_procs"), "{e:#}");

        // a bare name means dbo, and names ignore case and brackets
        cfg("run: {allow_procs: [dbo.usp_Census]}\nchecks:\n  - {name: p, kind: sql_proc, proc: \"[DBO].[usp_census]\", params: {\"@Unit\": ICU}}\n")
            .unwrap();
    }

    #[test]
    fn queries_must_only_read() {
        for kind in [
            "{name: q, kind: sql, query: \"DELETE FROM dbo.Patients\"}",
            "{name: q, kind: sql_freshness, max_age: 15m, query: \"UPDATE dbo.SyncLog SET x = 1\"}",
            "{name: q, kind: sql_compare, left: {query: \"SELECT 1\"}, right: {query: \"EXEC dbo.x\"}}",
        ] {
            let e = cfg(&format!("checks:\n  - {kind}\n")).unwrap_err();
            assert!(format!("{e:#}").contains("check `q`"), "{e:#}");
        }
    }

    #[test]
    fn freshness_ages_are_checked() {
        let e = cfg(
            "checks:\n  - {name: f, kind: sql_freshness, query: \"SELECT 1\", max_age: 10m, warn_age: 15m}\n",
        )
        .unwrap_err();
        assert!(format!("{e:#}").contains("warn_age must be less than max_age"));
        let c = cfg(
            "checks:\n  - {name: f, kind: freshness, query: \"SELECT MAX(At) FROM dbo.SyncLog\", max_age: 15m, warn_age: 10m, timezone: server}\n",
        )
        .unwrap();
        assert_eq!(c.checks[0].kind.name(), "sql_freshness");
    }

    #[test]
    fn bad_result_set_types_are_reported() {
        let e = cfg(
            "run: {allow_procs: [dbo.p]}\nchecks:\n  - {name: p, kind: sql_proc, proc: dbo.p, result_sets: [{columns: [\"Id:integerish\"]}]}\n",
        )
        .unwrap_err();
        assert!(format!("{e:#}").contains("unknown type"), "{e:#}");
    }

    fn result(
        status: dbcheck::Status,
        value: Option<f64>,
        problems: &[&str],
    ) -> dbcheck::CheckResult {
        dbcheck::CheckResult {
            name: "x".into(),
            kind: "freshness".into(),
            status,
            elapsed_ms: 40,
            value,
            unit: Some("s".into()),
            message: problems
                .first()
                .map_or(
                    "last update 2026-12-16 10:00:00, 12m ago (limit 15m)",
                    |p| *p,
                )
                .into(),
            problems: problems.iter().map(|p| p.to_string()).collect(),
        }
    }

    #[test]
    fn verdicts_map_to_statuses() {
        let c = cfg(
            "checks:\n  - {name: f, kind: sql_freshness, query: \"SELECT 1\", max_age: 15m, warn_age: 10m}\n  - {name: g, kind: sql_freshness, query: \"SELECT 1\", max_age: 15m, on_fail: warning}\n",
        )
        .unwrap();
        let (f, g) = (&c.checks[0], &c.checks[1]);

        // 12 minutes old: past warn_age, within max_age
        let o = outcome(f, result(dbcheck::Status::Pass, Some(720.0), &[]));
        assert_eq!(o.status, Status::Warning);
        assert!(o.message.contains("warning above 10m"), "{}", o.message);
        assert_eq!(o.details["value"], json!(720.0));

        // 5 minutes old: OK
        let o = outcome(f, result(dbcheck::Status::Pass, Some(300.0), &[]));
        assert_eq!(o.status, Status::Ok);

        // stale: CRITICAL, or WARNING with on_fail: warning
        let stale = ["last update 2026-12-13 10:00:00 is 3d old, limit 15m"];
        assert_eq!(
            outcome(f, result(dbcheck::Status::Fail, None, &stale)).status,
            Status::Critical
        );
        assert_eq!(
            outcome(g, result(dbcheck::Status::Fail, None, &stale)).status,
            Status::Warning
        );

        // could not run (no connection): CRITICAL, with the reason
        let o = outcome(
            f,
            result(
                dbcheck::Status::Error,
                None,
                &["connecting (default): refused"],
            ),
        );
        assert_eq!(o.status, Status::Critical);
        assert!(o.message.contains("refused"));
    }

    #[test]
    fn connection_order() {
        let c = cfg("defaults: {connection: \"Server=a\"}\nchecks: []\n").unwrap();
        assert_eq!(connection(&c, Some("Server=b")).unwrap(), "Server=b");
        assert_eq!(connection(&c, None).unwrap(), "Server=a");
        assert_eq!(connection(&c, Some("  ")).unwrap(), "Server=a");
    }
}
