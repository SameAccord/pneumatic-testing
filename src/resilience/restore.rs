//! Restore drill: prove the backups really work by restoring one.
//!
//! ```json
//! "restore": {
//!   "connection": "admin",
//!   "source_database": "Downtime",
//!   "target_database": "Downtime_restore_drill",
//!   "max_backup_age": "26h",
//!   "db_checks": "db_checks.json",
//!   "point_app": { "run": ["powershell", "-File", "point-app.ps1", "{database}"],
//!                  "restore": ["powershell", "-File", "point-app.ps1", "Downtime"], "settle": "30s" }
//! }
//! ```
//!
//! Steps, each timed and reported:
//!
//! 1. **Backup.** The latest full backup of `source_database` that msdb knows (or
//!    `backup_files`), its date, and whether it is older than `max_backup_age`.
//! 2. **Verify.** `RESTORE VERIFYONLY` (with `CHECKSUM` when the backup has checksums).
//! 3. **Restore** into `target_database`, a scratch name that must end in `_restore_drill`, with every
//!    file moved next to the server's default data and log folders (or `data_path` /
//!    `log_path`). The time it takes is the restore part of your recovery time.
//! 4. **CHECKDB** on the copy.
//! 5. **Data checks.** A database checks file ([`crate::dbcheck`]) run against the copy: its
//!    connections are pointed at `target_database` (except those in `keep_connections`, such
//!    as a `source` to compare with).
//! 6. **The app on the copy.** `point_app.run` (with `{database}` replaced) repoints a test
//!    instance of the app, the drill's page is opened and must show data without an error,
//!    then `point_app.restore` puts it back, whatever happened.
//! 7. **Cleanup.** The copy is dropped, unless `keep` is set.
//!
//! The login needs `dbcreator` (or `CREATE ANY DATABASE`), read access to msdb and to the
//! backup files from the SQL Server service account. Run it against a test or standby server:
//! a restore reads the whole backup and writes the whole database.

use std::fmt::Write as _;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

use super::report::Outcome;
use super::sqlops;
use super::{Drill, RunOptions};
use crate::dbcheck::{Dur, fmt_duration};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RestoreSpec {
    /// connection name (default `default`)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection: Option<String>,
    pub source_database: String,
    pub target_database: String,
    /// Backup files (striped backups have several). Default: the latest full backup in msdb.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub backup_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_backup_age: Option<Dur>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_path: Option<String>,
    #[serde(default = "yes")]
    pub verify_first: bool,
    #[serde(default = "yes")]
    pub checkdb: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub db_checks: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keep_connections: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub point_app: Option<PointApp>,
    /// Restore over an existing drill copy of the same name.
    #[serde(default)]
    pub replace_existing: bool,
    /// Keep the copy afterwards.
    #[serde(default)]
    pub keep: bool,
    /// How long the restore and CHECKDB may each take (default 2h).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<Dur>,
}

fn yes() -> bool {
    true
}

/// Commands that point a test instance of the app at the copy and back.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PointApp {
    pub run: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub restore: Vec<String>,
    /// wait after `run` before opening the page (default 15s)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settle: Option<Dur>,
}

impl RestoreSpec {
    pub fn validate(&self) -> Result<()> {
        sqlops::check_restore_target(&self.target_database, &self.source_database)?;
        sqlops::quote_name(&self.source_database)?;
        if let Some(p) = &self.point_app
            && p.run.is_empty()
        {
            bail!("restore.point_app.run is empty");
        }
        if let Some(f) = &self.db_checks
            && !f.exists()
        {
            tracing::warn!("restore.db_checks {} does not exist (yet)", f.display());
        }
        Ok(())
    }
}

/// One step of the restore drill.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RestoreStep {
    pub name: String,
    pub ok: bool,
    pub detail: String,
    pub seconds: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RestoreReport {
    pub outcome: Outcome,
    pub summary: String,
    pub source: String,
    pub target: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub backup_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_finished: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_age_s: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restore_s: Option<f64>,
    pub steps: Vec<RestoreStep>,
    pub duration_s: f64,
}

impl RestoreReport {
    fn new(spec: &RestoreSpec) -> Self {
        Self {
            outcome: Outcome::Passed,
            summary: String::new(),
            source: spec.source_database.clone(),
            target: spec.target_database.clone(),
            backup_files: Vec::new(),
            backup_finished: None,
            backup_age_s: None,
            restore_s: None,
            steps: Vec::new(),
            duration_s: 0.0,
        }
    }

    fn not_run(spec: &RestoreSpec, outcome: Outcome, why: &str) -> Self {
        let mut r = Self::new(spec);
        r.outcome = outcome;
        r.summary = why.to_string();
        r
    }

    #[cfg_attr(not(any(feature = "mssql", test)), allow(dead_code))]
    fn step(&mut self, name: &str, ok: bool, detail: impl Into<String>, t: std::time::Instant) {
        self.steps.push(RestoreStep {
            name: name.into(),
            ok,
            detail: detail.into(),
            seconds: (t.elapsed().as_secs_f64() * 10.0).round() / 10.0,
        });
    }

    /// Settle the outcome from the steps.
    #[cfg_attr(not(any(feature = "mssql", test)), allow(dead_code))]
    fn finish(&mut self, started: std::time::Instant) {
        self.duration_s = (started.elapsed().as_secs_f64() * 10.0).round() / 10.0;
        if let Some(bad) = self.steps.iter().find(|s| !s.ok) {
            self.outcome = Outcome::Failed;
            self.summary = format!("{}: {}", bad.name, bad.detail);
        } else if self.summary.is_empty() {
            self.summary = format!(
                "backup{} restored in {} and checked",
                self.backup_age_s
                    .map(|a| format!(
                        " from {} ago",
                        fmt_duration(Duration::from_secs(a.max(0) as u64))
                    ))
                    .unwrap_or_default(),
                self.restore_s
                    .map(|s| fmt_duration(Duration::from_secs_f64(s)))
                    .unwrap_or_else(|| "?".into())
            );
        }
    }

    pub fn markdown(&self) -> String {
        let mut m = String::new();
        let _ = writeln!(m, "## Restore drill\n");
        let _ = writeln!(
            m,
            "**{}**: {}  \n{} restored into {}{}\n",
            self.outcome.label(),
            self.summary,
            self.source,
            self.target,
            self.backup_finished
                .as_ref()
                .map(|f| format!(" from the backup finished {f}"))
                .unwrap_or_default()
        );
        if !self.steps.is_empty() {
            let _ = writeln!(m, "| Step | Result | Took | Detail |");
            let _ = writeln!(m, "|---|---|---:|---|");
            for s in &self.steps {
                let _ = writeln!(
                    m,
                    "| {} | {} | {} | {} |",
                    s.name,
                    if s.ok { "ok" } else { "FAILED" },
                    fmt_duration(Duration::from_secs_f64(s.seconds)),
                    s.detail.replace('|', "\\|").replace('\n', " ")
                );
            }
        }
        m
    }
}

/// `{database}` in each argument becomes the copy's name.
pub fn fill_placeholders(cmd: &[String], database: &str) -> Vec<String> {
    cmd.iter()
        .map(|a| a.replace("{database}", database))
        .collect()
}

/// Run the restore drill. Never returns an error: every problem is a failed step.
pub async fn run(drill: &Drill, spec: &RestoreSpec, opts: &RunOptions) -> RestoreReport {
    if !opts.allow_disruptive {
        return RestoreReport::not_run(
            spec,
            Outcome::Skipped,
            "a restore writes a whole database: run with --allow-disruptive (test or standby servers only)",
        );
    }
    let conn_name = spec.connection.as_deref().unwrap_or("default");
    let conn = match drill.connection(conn_name) {
        Ok(c) => c,
        Err(e) => return RestoreReport::not_run(spec, Outcome::Error, &e.to_string()),
    };
    match sqlops::server_host(&conn) {
        Some(h) => {
            if let Err(e) = drill.check_target("SQL Server", &h) {
                return RestoreReport::not_run(spec, Outcome::Error, &e.to_string());
            }
        }
        None => {
            return RestoreReport::not_run(
                spec,
                Outcome::Error,
                &format!("no server in connection {conn_name:?}"),
            );
        }
    }
    #[cfg(feature = "mssql")]
    {
        exec::run(drill, spec, opts, &conn).await
    }
    #[cfg(not(feature = "mssql"))]
    {
        let _ = conn;
        RestoreReport::not_run(
            spec,
            Outcome::Error,
            "the restore drill needs SQL Server support: build with `--features mssql`",
        )
    }
}

#[cfg(feature = "mssql")]
mod exec {
    use super::*;
    use crate::sql::Sql;
    use std::time::Instant;

    pub(super) async fn run(
        drill: &Drill,
        spec: &RestoreSpec,
        opts: &RunOptions,
        conn: &str,
    ) -> RestoreReport {
        let started = Instant::now();
        let mut rep = RestoreReport::new(spec);
        let limit = spec.timeout.map_or(Duration::from_secs(2 * 3600), |d| d.0);
        let mut sql = match Sql::connect(&sqlops::with_database(conn, "master")).await {
            Ok(s) => s,
            Err(e) => {
                return RestoreReport::not_run(spec, Outcome::Error, &format!("{e:#}"));
            }
        };
        if let Err(e) = sqlops::refuse_production(&mut sql).await {
            return RestoreReport::not_run(spec, Outcome::Error, &format!("{e:#}"));
        }
        let mut created = false;
        let res = steps(
            drill,
            spec,
            opts,
            conn,
            &mut sql,
            &mut rep,
            &mut created,
            limit,
        )
        .await;
        if let Err(e) = res {
            let t = Instant::now();
            rep.step("stopped", false, format!("{e:#}"), t);
        }
        // cleanup, whatever happened, of a copy this drill made
        if created && !spec.keep {
            let t = Instant::now();
            // a restore this side gave up on goes on until its connection closes
            drop(sql);
            match drop_copy(spec, conn).await {
                Ok(()) => rep.step("cleanup", true, "copy dropped", t),
                Err(e) => rep.step(
                    "cleanup",
                    false,
                    format!(
                        "{} is still on the server, drop it by hand: {e:#}",
                        spec.target_database
                    ),
                    t,
                ),
            }
        }
        rep.finish(started);
        rep
    }

    /// Drop the copy on a connection of its own, trying again while the server is still busy
    /// with it.
    async fn drop_copy(spec: &RestoreSpec, conn: &str) -> Result<()> {
        let stmt = sqlops::drop_sql(&spec.target_database, &spec.source_database)?;
        let deadline = Instant::now() + Duration::from_secs(180);
        loop {
            let r = async {
                let mut sql = Sql::connect(&sqlops::with_database(conn, "master")).await?;
                sqlops::execute(&mut sql, &stmt, Duration::from_secs(600)).await
            }
            .await;
            if r.is_ok() || Instant::now() >= deadline {
                return r;
            }
            tokio::time::sleep(Duration::from_secs(10)).await;
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn steps(
        drill: &Drill,
        spec: &RestoreSpec,
        opts: &RunOptions,
        conn: &str,
        sql: &mut Sql,
        rep: &mut RestoreReport,
        created: &mut bool,
        limit: Duration,
    ) -> Result<()> {
        // 1. the backup
        let t = Instant::now();
        let mut checksums = false;
        let files = if spec.backup_files.is_empty() {
            let rows = sql
                .query_json(sqlops::LATEST_FULL_BACKUP, &[&spec.source_database])
                .await?;
            let Some(r) = rows.first() else {
                rep.step(
                    "backup",
                    false,
                    format!("msdb has no full backup of {}", spec.source_database),
                    t,
                );
                return Ok(());
            };
            let text = |k: &str| r.get(k).map(crate::sql::json_text).unwrap_or_default();
            rep.backup_finished = Some(text("finished"));
            rep.backup_age_s = r.get("age_s").and_then(|v| v.as_i64());
            checksums = matches!(text("checksums").as_str(), "true" | "1");
            text("files")
                .split('|')
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect::<Vec<_>>()
        } else {
            let files = spec.backup_files.clone();
            let head = sqlops::rows_text(sql, &sqlops::headeronly_sql(&files)?, limit).await?;
            if let Some(h) = head.first() {
                rep.backup_finished = h.get("BackupFinishDate").cloned();
                checksums = h
                    .get("HasBackupChecksums")
                    .is_some_and(|v| v == "true" || v == "1");
                if let Some(f) = &rep.backup_finished {
                    rep.backup_age_s = sql
                        .scalar_string(
                            "SELECT DATEDIFF(SECOND, CONVERT(datetime2, @P1), SYSDATETIME())",
                            &[f],
                        )
                        .await
                        .ok()
                        .and_then(|s| s.parse().ok());
                }
            }
            files
        };
        rep.backup_files = files.clone();
        let age_ok = match (spec.max_backup_age, rep.backup_age_s) {
            (Some(max), Some(age)) => age >= 0 && (age as u64) <= max.0.as_secs(),
            _ => true,
        };
        rep.step(
            "backup",
            age_ok && !files.is_empty(),
            format!(
                "{} file(s), finished {}{}{}",
                files.len(),
                rep.backup_finished.as_deref().unwrap_or("?"),
                rep.backup_age_s
                    .map(|a| format!(
                        " ({} ago)",
                        fmt_duration(Duration::from_secs(a.max(0) as u64))
                    ))
                    .unwrap_or_default(),
                match (age_ok, spec.max_backup_age) {
                    (false, Some(m)) => format!(", older than {}", fmt_duration(m.0)),
                    _ => String::new(),
                }
            ),
            t,
        );
        if files.is_empty() {
            return Ok(());
        }

        // 2. verify
        if spec.verify_first {
            let t = Instant::now();
            let stmt = sqlops::verifyonly_sql(&files, checksums)?;
            match sqlops::execute_unless_stopped(sql, &stmt, limit).await {
                Ok(()) => rep.step(
                    "verify",
                    true,
                    if checksums {
                        "RESTORE VERIFYONLY WITH CHECKSUM"
                    } else {
                        "RESTORE VERIFYONLY (the backup has no checksums)"
                    },
                    t,
                ),
                Err(e) => {
                    rep.step("verify", false, format!("{e:#}"), t);
                    return Ok(());
                }
            }
        }

        // 3. restore
        let t = Instant::now();
        let exists = !sql
            .scalar_string("SELECT DB_ID(@P1)", &[&spec.target_database])
            .await?
            .is_empty();
        if exists && !spec.replace_existing {
            rep.step(
                "restore",
                false,
                format!(
                    "{} already exists: drop it, or set replace_existing",
                    spec.target_database
                ),
                t,
            );
            return Ok(());
        }
        // the name alone does not make it ours to overwrite, and to drop afterwards
        if exists {
            let marked = sql
                .scalar_string(&sqlops::is_copy_sql(&spec.target_database)?, &[])
                .await;
            if !matches!(marked.as_deref(), Ok(n) if n != "0" && !n.is_empty()) {
                rep.step(
                    "restore",
                    false,
                    format!(
                        "{} exists and does not carry the mark a drill leaves on its copies: if it is an old copy, drop it by hand",
                        spec.target_database
                    ),
                    t,
                );
                return Ok(());
            }
        }
        let list = sqlops::rows_text(sql, &sqlops::filelist_sql(&files)?, limit).await?;
        let bfiles: Vec<sqlops::BackupFile> = list
            .iter()
            .map(|r| sqlops::BackupFile {
                logical_name: r.get("LogicalName").cloned().unwrap_or_default(),
                kind: r.get("Type").cloned().unwrap_or_default(),
                physical_name: r.get("PhysicalName").cloned().unwrap_or_default(),
            })
            .collect();
        let data_dir = match &spec.data_path {
            Some(p) => p.clone(),
            None => {
                sql.scalar_string(
                    "SELECT CAST(SERVERPROPERTY('InstanceDefaultDataPath') AS nvarchar(4000))",
                    &[],
                )
                .await?
            }
        };
        let log_dir = match &spec.log_path {
            Some(p) => p.clone(),
            None => {
                sql.scalar_string(
                    "SELECT CAST(SERVERPROPERTY('InstanceDefaultLogPath') AS nvarchar(4000))",
                    &[],
                )
                .await?
            }
        };
        let moves = sqlops::moves(&bfiles, &spec.target_database, &data_dir, &log_dir)?;
        let stmt = sqlops::restore_sql(&spec.target_database, &files, &moves, exists, checksums)?;
        *created = true; // from here on, a half-restored copy is ours to drop
        match sqlops::execute_unless_stopped(sql, &stmt, limit).await {
            Ok(()) => {
                let mark = sqlops::mark_copy_sql(&spec.target_database)?;
                if let Err(e) = sqlops::execute(sql, &mark, Duration::from_secs(30)).await {
                    tracing::warn!(
                        "could not mark {} as a drill's copy: {e:#}",
                        spec.target_database
                    );
                }
                let secs = t.elapsed().as_secs_f64();
                rep.restore_s = Some((secs * 10.0).round() / 10.0);
                rep.step(
                    "restore",
                    true,
                    format!("{} file(s) moved to {data_dir} / {log_dir}", moves.len()),
                    t,
                );
            }
            Err(e) => {
                rep.step("restore", false, format!("{e:#}"), t);
                return Ok(());
            }
        }

        // 4. CHECKDB
        if spec.checkdb {
            let t = Instant::now();
            let stmt = sqlops::checkdb_sql(&spec.target_database)?;
            match sqlops::execute_unless_stopped(sql, &stmt, limit).await {
                Ok(()) => rep.step("checkdb", true, "no consistency errors", t),
                Err(e) => rep.step("checkdb", false, format!("{e:#}"), t),
            }
        }

        if crate::resilience::stop_requested() {
            anyhow::bail!("the drill was asked to stop");
        }

        // 5. data checks on the copy
        if let Some(path) = &spec.db_checks {
            let t = Instant::now();
            match crate::dbcheck::DbChecks::load(path) {
                Ok(checks) => {
                    let target = spec.target_database.clone();
                    let keep = spec.keep_connections.clone();
                    let report = crate::dbcheck::run_with(&checks, |name| {
                        let var = checks
                            .connection_env(name)
                            .ok_or_else(|| anyhow::anyhow!("unknown connection {name:?}"))?;
                        let c =
                            std::env::var(var).map_err(|_| anyhow::anyhow!("{var} is not set"))?;
                        Ok(if keep.iter().any(|k| k == name) {
                            c
                        } else {
                            sqlops::with_database(&c, &target)
                        })
                    })
                    .await;
                    rep.step("data checks", report.passed(), report.summary(), t);
                }
                Err(e) => rep.step("data checks", false, format!("{e:#}"), t),
            }
        }

        // 6. the app on the copy
        if let Some(p) = &spec.point_app {
            let t = Instant::now();
            let run = fill_placeholders(&p.run, &spec.target_database);
            match super::super::fault::run_command(&run, Duration::from_secs(300)).await {
                Ok(()) => {
                    tokio::time::sleep(p.settle.map_or(Duration::from_secs(15), |d| d.0)).await;
                    let r = app_shows_data(drill, opts).await;
                    let (ok, detail) = match r {
                        Ok(d) => (true, d),
                        Err(e) => (false, format!("{e:#}")),
                    };
                    rep.step("app on the copy", ok, detail, t);
                }
                Err(e) => rep.step(
                    "app on the copy",
                    false,
                    format!("pointing the app: {e:#}"),
                    t,
                ),
            }
            if !p.restore.is_empty() {
                let t = Instant::now();
                let back = fill_placeholders(&p.restore, &spec.source_database);
                match super::super::fault::run_command(&back, Duration::from_secs(300)).await {
                    Ok(()) => rep.step("app pointed back", true, "", t),
                    Err(e) => rep.step("app pointed back", false, format!("{e:#}"), t),
                }
            }
        }
        let _ = conn;
        Ok(())
    }

    /// Open the drill's page and wait for data with no error. Old data is expected here (it
    /// is a backup), so only errors and a blank page count.
    async fn app_shows_data(drill: &Drill, opts: &RunOptions) -> Result<String> {
        let (driver, tab) = super::super::open_session(drill, opts).await?;
        let reader = super::super::Reader::new(drill, &drill.probe, &tab)?;
        let mut tracker = super::super::probe::Tracker::default();
        let start = Instant::now();
        let deadline = start + Duration::from_secs(90);
        let res = loop {
            let s = reader.sample(start, &mut tracker).await;
            if matches!(
                s.state,
                super::super::State::Fresh | super::super::State::Stale
            ) {
                break Ok(format!(
                    "the page showed data without an error after {}",
                    fmt_duration(start.elapsed())
                ));
            }
            let last = super::super::report::describe_sample(&s);
            if Instant::now() >= deadline {
                break Err(anyhow::anyhow!("the page did not show data: {last}"));
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        };
        let _ = driver.close().await;
        res
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_and_placeholders() {
        let s: RestoreSpec = serde_json::from_value(serde_json::json!({
            "source_database": "Downtime",
            "target_database": "Downtime_restore_drill",
            "max_backup_age": "26h",
            "point_app": { "run": ["pwsh", "-File", "point.ps1", "{database}"] }
        }))
        .unwrap();
        s.validate().unwrap();
        assert!(s.verify_first && s.checkdb && !s.keep);
        assert_eq!(
            fill_placeholders(&s.point_app.as_ref().unwrap().run, "Downtime_restore_drill")[3],
            "Downtime_restore_drill"
        );
        let bad: RestoreSpec = serde_json::from_value(serde_json::json!({
            "source_database": "Downtime", "target_database": "Downtime"
        }))
        .unwrap();
        assert!(bad.validate().is_err());
    }

    #[test]
    fn report_outcome_follows_the_steps() {
        let s: RestoreSpec = serde_json::from_value(serde_json::json!({
            "source_database": "D", "target_database": "D_restore_drill"
        }))
        .unwrap();
        let t = std::time::Instant::now();
        let mut r = RestoreReport::new(&s);
        r.backup_age_s = Some(3600);
        r.restore_s = Some(42.0);
        r.step("backup", true, "1 file(s)", t);
        r.step("restore", true, "", t);
        r.finish(t);
        assert_eq!(r.outcome, Outcome::Passed);
        assert!(
            r.summary.contains("from 1h ago restored in 42s"),
            "{}",
            r.summary
        );
        r.step("checkdb", false, "Msg 8939", t);
        r.summary.clear();
        r.finish(t);
        assert_eq!(r.outcome, Outcome::Failed);
        assert!(r.summary.starts_with("checkdb: Msg 8939"));
        assert!(r.markdown().contains("| checkdb | FAILED |"));
    }
}
