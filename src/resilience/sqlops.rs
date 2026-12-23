//! SQL Server operations for the drills: ending the app's sessions, an Always On failover and
//! restoring a backup into a scratch database.
//!
//! The statements are built here as plain functions (unit tested, and always built); running
//! them needs the `mssql` feature. Names are checked and quoted, paths and filters are passed
//! as parameters or quoted literals, and nothing here ever forces a failover that could lose
//! data (`FORCE_FAILOVER_ALLOW_DATA_LOSS`) or restores over a database whose name does not say
//! it belongs to a drill.

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

/// `[name]`, with `]` doubled. Refuses empty names, names over 128 characters and control
/// characters.
pub fn quote_name(name: &str) -> Result<String> {
    if name.trim().is_empty() || name.chars().count() > 128 || name.chars().any(char::is_control) {
        bail!("{name:?} is not a usable SQL Server name");
    }
    Ok(format!("[{}]", name.replace(']', "]]")))
}

/// `N'text'`, with `'` doubled.
pub fn quote_literal(s: &str) -> String {
    format!("N'{}'", s.replace('\'', "''"))
}

/// Which sessions to end. At least one filter is required, so a drill can never end every
/// session on a server.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SessionFilter {
    /// `program_name` as the app sets it (`Application Name=` in its connection string)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database: Option<String>,
    /// the app server's machine name
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_name: Option<String>,
}

impl SessionFilter {
    pub fn describe(&self) -> String {
        let mut v = Vec::new();
        if let Some(p) = &self.program_name {
            v.push(format!("program {p:?}"));
        }
        if let Some(l) = &self.login {
            v.push(format!("login {l:?}"));
        }
        if let Some(d) = &self.database {
            v.push(format!("database {d:?}"));
        }
        if let Some(h) = &self.host_name {
            v.push(format!("host {h:?}"));
        }
        v.join(", ")
    }

    /// The query listing the sessions to end (never the drill's own) and its parameters.
    pub fn query(&self) -> Result<(String, Vec<String>)> {
        let mut sql = String::from(
            "SELECT session_id FROM sys.dm_exec_sessions WHERE is_user_process = 1 AND session_id <> @@SPID",
        );
        let mut params = Vec::new();
        for (col, v) in [
            ("program_name", &self.program_name),
            ("login_name", &self.login),
            ("DB_NAME(database_id)", &self.database),
            ("host_name", &self.host_name),
        ] {
            if let Some(v) = v {
                params.push(v.clone());
                sql.push_str(&format!(" AND {col} = @P{}", params.len()));
            }
        }
        if params.is_empty() {
            bail!(
                "sql_kill needs at least one of program_name, login, database or host_name: it never ends every session"
            );
        }
        Ok((sql, params))
    }
}

/// `KILL 57;KILL 58;` for the session ids found.
pub fn kill_batch(ids: &[i64]) -> String {
    ids.iter()
        .filter(|&&i| i > 50) // 1-50 are system sessions
        .map(|i| format!("KILL {i};"))
        .collect()
}

/// Run on the replica that is to become primary: its role, health and whether every database
/// is ready to fail over without data loss.
pub const FAILOVER_PREFLIGHT: &str = "SELECT ars.role_desc AS role, ars.synchronization_health_desc AS health, \
(SELECT COUNT(*) FROM sys.dm_hadr_database_replica_cluster_states drcs \
 WHERE drcs.replica_id = ars.replica_id AND drcs.is_failover_ready = 0) AS not_ready, \
CAST(SERVERPROPERTY('ServerName') AS nvarchar(256)) AS server \
FROM sys.dm_hadr_availability_replica_states ars \
JOIN sys.availability_groups ag ON ag.group_id = ars.group_id \
WHERE ars.is_local = 1 AND ag.name = @P1";

/// The group's primary replica, from any replica.
pub const PRIMARY_REPLICA: &str = "SELECT ags.primary_replica FROM sys.availability_groups ag \
JOIN sys.dm_hadr_availability_group_states ags ON ags.group_id = ag.group_id WHERE ag.name = @P1";

/// A planned failover, without data loss.
pub fn failover_sql(group: &str) -> Result<String> {
    Ok(format!(
        "ALTER AVAILABILITY GROUP {} FAILOVER;",
        quote_name(group)?
    ))
}

/// What the preflight query found.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Preflight {
    pub role: String,
    pub health: String,
    pub not_ready: i64,
    pub server: String,
}

impl Preflight {
    pub fn is_primary(&self) -> bool {
        self.role.eq_ignore_ascii_case("PRIMARY")
    }

    /// Why a planned failover to this replica must not start, if it must not.
    pub fn refusal(&self, group: &str) -> Option<String> {
        if self.role.is_empty() {
            return Some(format!(
                "this server is not a replica of availability group {group:?}"
            ));
        }
        if self.is_primary() {
            return Some(format!(
                "{} is already the primary of {group:?}: connect `connection` to the secondary that should take over",
                self.server
            ));
        }
        if !self.health.eq_ignore_ascii_case("HEALTHY") {
            return Some(format!("{} is {} for {group:?}", self.server, self.health));
        }
        if self.not_ready > 0 {
            return Some(format!(
                "{} database(s) on {} are not ready to fail over without data loss (not synchronous or not synchronized)",
                self.not_ready, self.server
            ));
        }
        None
    }
}

// ---------------------------------------------------------------------------------------------
// Restore
// ---------------------------------------------------------------------------------------------

/// A restore target must say it belongs to a drill, and must not be the source.
pub fn check_restore_target(target: &str, source: &str) -> Result<()> {
    quote_name(target)?;
    if target.eq_ignore_ascii_case(source) {
        bail!("the restore target must not be the source database {source:?}");
    }
    if !target.to_ascii_lowercase().ends_with("_restore_drill") {
        bail!(
            "the restore target {target:?} must end in `_restore_drill` (such as {source}_restore_drill), so a drill can never restore over or drop a real database"
        );
    }
    Ok(())
}

/// The latest full backup of `@P1` that msdb knows of, with its file(s).
pub const LATEST_FULL_BACKUP: &str = "SELECT TOP (1) bs.backup_set_id, bs.backup_finish_date, \
CONVERT(nvarchar(33), bs.backup_finish_date, 126) AS finished, \
DATEDIFF(SECOND, bs.backup_finish_date, GETDATE()) AS age_s, \
CAST(bs.backup_size AS float) AS size_bytes, bs.has_backup_checksums AS checksums, \
STUFF((SELECT N'|' + bmf.physical_device_name FROM msdb.dbo.backupmediafamily bmf \
 WHERE bmf.media_set_id = bs.media_set_id ORDER BY bmf.family_sequence_number \
 FOR XML PATH(''), TYPE).value('.', 'nvarchar(max)'), 1, 1, N'') AS files \
FROM msdb.dbo.backupset bs WHERE bs.database_name = @P1 AND bs.type = 'D' AND bs.is_copy_only = 0 \
ORDER BY bs.backup_finish_date DESC";

/// `FROM DISK = N'a', DISK = N'b'` for a striped backup.
pub fn disks(files: &[String]) -> Result<String> {
    if files.is_empty() {
        bail!("no backup file");
    }
    for f in files {
        if f.trim().is_empty() || f.contains('\0') {
            bail!("bad backup file name {f:?}");
        }
    }
    Ok(files
        .iter()
        .map(|f| format!("DISK = {}", quote_literal(f)))
        .collect::<Vec<_>>()
        .join(", "))
}

/// `RESTORE HEADERONLY` gives the backup's own date (when msdb is not where it was taken).
pub fn headeronly_sql(files: &[String]) -> Result<String> {
    Ok(format!("RESTORE HEADERONLY FROM {};", disks(files)?))
}

pub fn filelist_sql(files: &[String]) -> Result<String> {
    Ok(format!("RESTORE FILELISTONLY FROM {};", disks(files)?))
}

pub fn verifyonly_sql(files: &[String], checksum: bool) -> Result<String> {
    Ok(format!(
        "RESTORE VERIFYONLY FROM {}{};",
        disks(files)?,
        if checksum { " WITH CHECKSUM" } else { "" }
    ))
}

/// One file inside a backup, as `RESTORE FILELISTONLY` lists it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BackupFile {
    pub logical_name: String,
    /// `D` data, `L` log, `S` FILESTREAM / memory-optimized, `F` full-text
    pub kind: String,
    pub physical_name: String,
}

/// Where each file of the restored copy goes: `<dir>\<target>_<logical><ext>`, keeping the
/// original extension.
pub fn moves(
    files: &[BackupFile],
    target: &str,
    data_dir: &str,
    log_dir: &str,
) -> Result<Vec<(String, String)>> {
    let mut out = Vec::new();
    for f in files {
        let dir = if f.kind.eq_ignore_ascii_case("L") {
            log_dir
        } else {
            data_dir
        };
        if dir.trim().is_empty() {
            bail!(
                "no folder for {} file {:?}: set data_path / log_path",
                f.kind,
                f.logical_name
            );
        }
        let sep = if dir.contains('/') && !dir.contains('\\') {
            '/'
        } else {
            '\\'
        };
        let base = f.physical_name.rsplit(['\\', '/']).next().unwrap_or("");
        let ext = base
            .rfind('.')
            .map(|i| &base[i..])
            .filter(|e| e.len() <= 6)
            .unwrap_or(if f.kind.eq_ignore_ascii_case("L") {
                ".ldf"
            } else {
                ".ndf"
            });
        let safe: String = f
            .logical_name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let path = if f.kind.eq_ignore_ascii_case("S") || f.kind.eq_ignore_ascii_case("F") {
            // FILESTREAM and full-text catalogs are folders, not files
            format!("{}{sep}{target}_{safe}", dir.trim_end_matches(['\\', '/']))
        } else {
            format!(
                "{}{sep}{target}_{safe}{ext}",
                dir.trim_end_matches(['\\', '/'])
            )
        };
        out.push((f.logical_name.clone(), path));
    }
    Ok(out)
}

/// The restore itself: `RESTORE DATABASE [target] FROM DISK = ... WITH MOVE ..., RECOVERY`.
pub fn restore_sql(
    target: &str,
    files: &[String],
    moves: &[(String, String)],
    replace: bool,
    checksum: bool,
) -> Result<String> {
    let mut with: Vec<String> = moves
        .iter()
        .map(|(l, p)| format!("MOVE {} TO {}", quote_literal(l), quote_literal(p)))
        .collect();
    if replace {
        with.push("REPLACE".into());
    }
    if checksum {
        with.push("CHECKSUM".into());
    }
    with.push("RECOVERY".into());
    with.push("STATS = 10".into());
    Ok(format!(
        "RESTORE DATABASE {} FROM {} WITH {};",
        quote_name(target)?,
        disks(files)?,
        with.join(", ")
    ))
}

pub fn checkdb_sql(target: &str) -> Result<String> {
    Ok(format!(
        "DBCC CHECKDB ({}) WITH NO_INFOMSGS, ALL_ERRORMSGS;",
        quote_name(target)?
    ))
}

/// The extended property that marks a database as a drill's own copy.
const COPY_MARK: &str = "pneumatic_restore_drill";

/// Mark a restored copy, so a later drill may replace it.
pub fn mark_copy_sql(target: &str) -> Result<String> {
    Ok(format!(
        "EXEC {}.sys.sp_addextendedproperty @name = N'{COPY_MARK}', @value = N'1';",
        quote_name(target)?
    ))
}

/// Counts the mark [`mark_copy_sql`] leaves.
pub fn is_copy_sql(target: &str) -> Result<String> {
    Ok(format!(
        "SELECT COUNT(*) FROM {}.sys.extended_properties WHERE class = 0 AND name = N'{COPY_MARK}'",
        quote_name(target)?
    ))
}

/// Drop a drill's copy. Only for names [`check_restore_target`] accepts.
pub fn drop_sql(target: &str, source: &str) -> Result<String> {
    check_restore_target(target, source)?;
    let q = quote_name(target)?;
    Ok(format!(
        // a half-restored copy (RESTORING) has no users and refuses ALTER, but can be dropped
        "IF DB_ID({lit}) IS NOT NULL BEGIN IF DATABASEPROPERTYEX({lit}, 'Status') = 'ONLINE' ALTER DATABASE {q} SET SINGLE_USER WITH ROLLBACK IMMEDIATE; DROP DATABASE {q}; END",
        lit = quote_literal(target)
    ))
}

/// The same connection string pointed at another database (`Database=` or `Initial
/// Catalog=` replaced, or added).
pub fn with_database(conn: &str, database: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut found = false;
    for p in conn.split(';') {
        let key = p
            .split('=')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if key == "database" || key == "initial catalog" {
            if !found {
                parts.push(format!("Database={database}"));
                found = true;
            }
        } else if !p.trim().is_empty() {
            parts.push(p.to_string());
        }
    }
    if !found {
        parts.push(format!("Database={database}"));
    }
    parts.join(";")
}

/// The server host in a connection string (`Server=tcp:sql01.lab,1433` gives `sql01.lab`),
/// for the production guard.
pub fn server_host(conn: &str) -> Option<String> {
    conn.split(';').find_map(|p| {
        let (k, v) = p.split_once('=')?;
        let k = k.trim().to_ascii_lowercase();
        if !matches!(
            k.as_str(),
            "server" | "data source" | "address" | "addr" | "network address"
        ) {
            return None;
        }
        let v = v.trim();
        let v = v
            .strip_prefix("tcp:")
            .or_else(|| v.strip_prefix("TCP:"))
            .unwrap_or(v);
        let host = v.split([',', '\\']).next()?.trim();
        (!host.is_empty()).then(|| host.to_string())
    })
}

/// Refuse a machine whose own name looks like production.
pub fn refuse_production_name(what: &str, name: &str) -> Result<()> {
    if let Some(label) = crate::guard::production_label(&name.replace('\\', ".")) {
        bail!(
            "{what} is {name}, which looks like production (`{label}`): drills are for test environments only"
        );
    }
    Ok(())
}

#[cfg(feature = "mssql")]
pub use exec::*;

#[cfg(feature = "mssql")]
mod exec {
    use super::*;
    use crate::sql::{Sql, json_text};
    use anyhow::Context as _;
    use std::time::Duration;

    /// Run a statement that returns nothing worth keeping (KILL, ALTER, RESTORE, DBCC).
    /// Messages SQL Server sends (DBCC output, RESTORE progress) are ignored; errors fail.
    pub async fn execute(sql: &mut Sql, statement: &str, limit: Duration) -> Result<()> {
        tokio::time::timeout(limit, async {
            let stream = sql.client().simple_query(statement).await?;
            stream.into_results().await?;
            anyhow::Ok(())
        })
        .await
        .map_err(|_| anyhow::anyhow!("did not finish within {limit:?}"))?
    }

    /// [`execute`] for statements that take long: given up when the drill is asked to stop.
    /// The connection is of no use after that.
    pub async fn execute_unless_stopped(
        sql: &mut Sql,
        statement: &str,
        limit: Duration,
    ) -> Result<()> {
        tokio::select! {
            r = execute(sql, statement, limit) => r,
            _ = crate::resilience::stopped() => bail!("the drill was asked to stop"),
        }
    }

    /// Refuse a server that calls itself production, whatever name (an alias, an address,
    /// `localhost`) the connection string has for it.
    pub async fn refuse_production(sql: &mut Sql) -> Result<()> {
        for property in ["MachineName", "ServerName"] {
            let name = sql
                .scalar_string(
                    &format!("SELECT CAST(SERVERPROPERTY('{property}') AS nvarchar(256))"),
                    &[],
                )
                .await?;
            super::refuse_production_name("the SQL Server that answered", &name)?;
        }
        Ok(())
    }

    /// End the sessions `filter` selects. Returns how many were ended.
    pub async fn kill_sessions(sql: &mut Sql, filter: &SessionFilter) -> Result<usize> {
        let (q, params) = filter.query()?;
        let p: Vec<&str> = params.iter().map(String::as_str).collect();
        let rows = sql.query_json(&q, &p).await?;
        let ids: Vec<i64> = rows
            .iter()
            .filter_map(|r| r.get("session_id").and_then(|v| v.as_i64()))
            .collect();
        let batch = kill_batch(&ids);
        if batch.is_empty() {
            return Ok(0);
        }
        execute(sql, &batch, Duration::from_secs(30))
            .await
            .context("KILL (the login needs ALTER ANY CONNECTION)")?;
        Ok(batch.matches("KILL").count())
    }

    pub async fn preflight(sql: &mut Sql, group: &str) -> Result<Preflight> {
        let rows = sql.query_json(FAILOVER_PREFLIGHT, &[group]).await?;
        let Some(r) = rows.first() else {
            return Ok(Preflight::default());
        };
        let s = |k: &str| r.get(k).map(json_text).unwrap_or_default();
        Ok(Preflight {
            role: s("role"),
            health: s("health"),
            not_ready: r.get("not_ready").and_then(|v| v.as_i64()).unwrap_or(0),
            server: s("server"),
        })
    }

    pub async fn primary_replica(sql: &mut Sql, group: &str) -> Result<String> {
        sql.scalar_string(PRIMARY_REPLICA, &[group]).await
    }

    /// A planned failover of `group` to the replica `sql` is connected to. Checks first that
    /// it can happen without data loss. Returns the server that is now primary.
    pub async fn failover(sql: &mut Sql, group: &str, limit: Duration) -> Result<String> {
        let pf = preflight(sql, group).await?;
        if let Some(why) = pf.refusal(group) {
            bail!("not failing over: {why}");
        }
        execute(sql, &failover_sql(group)?, limit)
            .await
            .context("ALTER AVAILABILITY GROUP ... FAILOVER")?;
        Ok(pf.server)
    }

    /// Run a query and keep every row as text columns (for RESTORE FILELISTONLY/HEADERONLY).
    pub async fn rows_text(
        sql: &mut Sql,
        statement: &str,
        limit: Duration,
    ) -> Result<Vec<std::collections::BTreeMap<String, String>>> {
        let rows = tokio::time::timeout(limit, sql.query_json(statement, &[]))
            .await
            .map_err(|_| anyhow::anyhow!("did not finish within {limit:?}"))??;
        Ok(rows
            .into_iter()
            .map(|r| r.iter().map(|(k, v)| (k.clone(), json_text(v))).collect())
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_literals_are_quoted() {
        assert_eq!(quote_name("AG1").unwrap(), "[AG1]");
        assert_eq!(quote_name("a]b").unwrap(), "[a]]b]");
        assert!(quote_name("").is_err());
        assert!(quote_name("a\nb").is_err());
        assert_eq!(quote_literal("O'Neil"), "N'O''Neil'");
        assert_eq!(
            failover_sql("AG]; DROP").unwrap(),
            "ALTER AVAILABILITY GROUP [AG]]; DROP] FAILOVER;"
        );
    }

    #[test]
    fn kill_needs_a_filter_and_skips_system_sessions() {
        assert!(SessionFilter::default().query().is_err());
        let f = SessionFilter {
            program_name: Some("DowntimeApp".into()),
            database: Some("Downtime".into()),
            ..Default::default()
        };
        let (sql, params) = f.query().unwrap();
        assert!(sql.contains("session_id <> @@SPID"));
        assert!(sql.contains("program_name = @P1"));
        assert!(sql.contains("DB_NAME(database_id) = @P2"));
        assert_eq!(params, ["DowntimeApp", "Downtime"]);
        assert_eq!(kill_batch(&[12, 57, 58]), "KILL 57;KILL 58;");
    }

    #[test]
    fn failover_preflight_refuses_unsafe_states() {
        let ok = Preflight {
            role: "SECONDARY".into(),
            health: "HEALTHY".into(),
            not_ready: 0,
            server: "SQL02".into(),
        };
        assert_eq!(ok.refusal("AG1"), None);
        let primary = Preflight {
            role: "PRIMARY".into(),
            ..ok.clone()
        };
        assert!(
            primary
                .refusal("AG1")
                .unwrap()
                .contains("already the primary")
        );
        let lagging = Preflight {
            not_ready: 2,
            ..ok.clone()
        };
        assert!(lagging.refusal("AG1").unwrap().contains("data loss"));
        assert!(Preflight::default().refusal("AG1").is_some());
    }

    #[test]
    fn restore_targets_must_be_drill_copies() {
        check_restore_target("Downtime_restore_drill", "Downtime").unwrap();
        assert!(check_restore_target("Downtime", "Downtime").is_err());
        assert!(check_restore_target("Downtime_copy", "Downtime").is_err());
        assert!(drop_sql("Downtime_copy", "Downtime").is_err());
        // a real database that merely has the word in its name
        assert!(check_restore_target("Drilldown_Reporting", "Downtime").is_err());
        assert!(check_restore_target("Downtime_drill", "Downtime").is_err());
        let d = drop_sql("Downtime_restore_drill", "Downtime").unwrap();
        assert!(d.contains("DROP DATABASE [Downtime_restore_drill]"));
        assert!(d.contains("DATABASEPROPERTYEX(N'Downtime_restore_drill', 'Status') = 'ONLINE'"));
    }

    #[test]
    fn a_server_that_calls_itself_production_is_refused() {
        assert!(refuse_production_name("x", r"SQLPRD01\MAIN").is_err());
        assert!(refuse_production_name("x", "HOSP-PROD-SQL").is_err());
        refuse_production_name("x", r"SQLTEST01\MAIN").unwrap();
        refuse_production_name("x", "").unwrap();
    }

    #[test]
    fn restore_statement() {
        let files = vec![
            BackupFile {
                logical_name: "Downtime".into(),
                kind: "D".into(),
                physical_name: r"D:\Data\Downtime.mdf".into(),
            },
            BackupFile {
                logical_name: "Downtime_log".into(),
                kind: "L".into(),
                physical_name: r"L:\Logs\Downtime_log.ldf".into(),
            },
        ];
        let m = moves(&files, "Downtime_drill", r"E:\Drill\", r"E:\DrillLog").unwrap();
        assert_eq!(m[0].1, r"E:\Drill\Downtime_drill_Downtime.mdf");
        assert_eq!(m[1].1, r"E:\DrillLog\Downtime_drill_Downtime_log.ldf");
        let sql = restore_sql(
            "Downtime_drill",
            &[r"\\nas\sql\Downtime's.bak".into()],
            &m,
            false,
            true,
        )
        .unwrap();
        assert!(sql.starts_with(
            r"RESTORE DATABASE [Downtime_drill] FROM DISK = N'\\nas\sql\Downtime''s.bak' WITH MOVE N'Downtime' TO N'E:\Drill\Downtime_drill_Downtime.mdf'"
        ));
        assert!(sql.ends_with("CHECKSUM, RECOVERY, STATS = 10;"));
        assert!(!sql.contains("REPLACE"));
        assert!(moves(&files, "x_drill", "", "").is_err());
        assert!(disks(&[]).is_err());
        let linux = moves(&files[..1], "d_drill", "/var/opt/mssql/data", "").unwrap();
        assert_eq!(linux[0].1, "/var/opt/mssql/data/d_drill_Downtime.mdf");
    }

    #[test]
    fn connection_strings() {
        let c = "Server=tcp:sql01.lab,1433;Database=Downtime;User Id=qa;Password=x;TrustServerCertificate=true";
        assert_eq!(
            with_database(c, "Downtime_drill"),
            "Server=tcp:sql01.lab,1433;Database=Downtime_drill;User Id=qa;Password=x;TrustServerCertificate=true"
        );
        assert_eq!(
            with_database("Data Source=sql01;Initial Catalog=A", "B"),
            "Data Source=sql01;Database=B"
        );
        assert_eq!(with_database("Server=s", "B"), "Server=s;Database=B");
        assert_eq!(server_host(c).as_deref(), Some("sql01.lab"));
        assert_eq!(
            server_host(r"Data Source=SQLPRD01\INST;Database=x").as_deref(),
            Some("SQLPRD01")
        );
        assert_eq!(server_host("Database=x"), None);
    }
}
