//! SQL Server as a test step: check what the application saved, and set up or clean up test
//! data around a test.
//!
//! ```no_run
//! # #[cfg(feature = "mssql")]
//! # async fn demo() -> anyhow::Result<()> {
//! use pneumatic::sqlsteps::{SqlSession, WritePolicy};
//!
//! // reads only, unless the policy allows writes
//! let mut db = SqlSession::from_env("PNEUMATIC_MSSQL", WritePolicy::read_only()).await?;
//! db.query("SELECT Status FROM dbo.Orders WHERE OrderId = @P1", &["1042"]).await?
//!     .expect_count(1)?
//!     .expect_scalar("Signed")?;
//!
//! // writes: only with allow_writes, and only on the servers listed
//! let policy = WritePolicy { allow_writes: true, servers: vec!["testsql01".into()], ..Default::default() };
//! let mut db = SqlSession::from_env("PNEUMATIC_MSSQL", policy).await?;
//! db.execute("UPDATE dbo.Settings SET Value = '1' WHERE Name = @P1", &["AutoLogoffMinutes"]).await?;
//! # Ok(()) }
//! ```
//!
//! Safety, because these steps will point at a shared test server:
//!
//! - [`SqlSession::query`] runs only a single `SELECT` (the read-only guard,
//!   [`crate::sql::check_read_only`]).
//! - [`SqlSession::execute`] and [`SqlSession::execute_script`] write, and refuse unless the
//!   [`WritePolicy`] allows writes. With `servers` (and `databases`) set, they also refuse any
//!   other server (or database) named in the connection string, so a test pointed at the wrong
//!   connection by mistake cannot change it.
//! - Writes run with `SET LOCK_TIMEOUT` (default 5 s), so a test never waits long behind the
//!   application's own locks, and each statement has a time limit (default 30 s).
//! - A login that can only do what the tests need is still the real protection.
//! - Messages never quote row values: counts, column names, and masked values (see
//!   [`crate::sensitive::mask`]); the SQL text is masked too.
//!
//! The policy, script splitting and the row checks ([`Rows`]) are plain Rust and always built;
//! talking to SQL Server needs the `mssql` feature.

use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::grid::{GridCompareOptions, GridData, GridRow, compare_grid};
use crate::sql::json_text;

/// When a test may change data.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WritePolicy {
    /// writes are refused unless this is on
    pub allow_writes: bool,
    /// if not empty, writes are refused on any other server (host name as in the connection
    /// string, case ignored)
    pub servers: Vec<String>,
    /// if not empty, writes are refused in any other database
    pub databases: Vec<String>,
    /// `SET LOCK_TIMEOUT` before writes
    #[serde(with = "ms")]
    pub lock_timeout: Duration,
    /// longest one statement or query may run
    #[serde(with = "ms")]
    pub timeout: Duration,
}

impl Default for WritePolicy {
    fn default() -> Self {
        Self {
            allow_writes: false,
            servers: Vec::new(),
            databases: Vec::new(),
            lock_timeout: Duration::from_secs(5),
            timeout: Duration::from_secs(30),
        }
    }
}

mod ms {
    use serde::{Deserialize, Deserializer, Serializer};
    use std::time::Duration;
    pub fn serialize<S: Serializer>(d: &Duration, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_u64(d.as_millis() as u64)
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Duration, D::Error> {
        Ok(Duration::from_millis(u64::deserialize(d)?))
    }
}

impl WritePolicy {
    /// Reads only (the default).
    pub fn read_only() -> Self {
        Self::default()
    }

    /// May a test write through this connection string? The error says why not.
    pub fn check(&self, conn: &str) -> Result<()> {
        if !self.allow_writes {
            bail!(
                "SQL writes are off: this step changes data. Turn them on for this run with \
                 `--sql-allow-writes` (or `sql-allow-writes = true` in pneumatic.toml), and \
                 list the test servers with `--sql-write-server`"
            );
        }
        if !self.servers.is_empty() {
            let host = crate::resilience::sqlops::server_host(conn)
                .ok_or_else(|| anyhow!("the connection string names no server"))?;
            if !self.servers.iter().any(|s| s.eq_ignore_ascii_case(&host)) {
                bail!(
                    "SQL writes are allowed only on {}; this connection is to {host}",
                    self.servers.join(", ")
                );
            }
        }
        if !self.databases.is_empty() {
            let db = database(conn).ok_or_else(|| {
                anyhow!("the connection string names no database, and writes are limited to some")
            })?;
            if !self.databases.iter().any(|d| d.eq_ignore_ascii_case(&db)) {
                bail!(
                    "SQL writes are allowed only in {}; this connection is to {db}",
                    self.databases.join(", ")
                );
            }
        }
        Ok(())
    }
}

/// The database a connection string names (`Database=` or `Initial Catalog=`).
pub fn database(conn: &str) -> Option<String> {
    conn.split(';').find_map(|p| {
        let (k, v) = p.split_once('=')?;
        let k = k.trim().to_ascii_lowercase();
        matches!(k.as_str(), "database" | "initial catalog")
            .then(|| v.trim().trim_matches(['{', '}']).to_string())
            .filter(|v| !v.is_empty())
    })
}

/// Split a script into batches on `GO` lines, as SSMS and sqlcmd do (`GO` alone on a line,
/// any case, optionally followed by a comment). Empty batches are dropped.
pub fn split_batches(script: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for line in script.lines() {
        let t = line.trim();
        let word = t.split("--").next().unwrap_or("").trim();
        if word.eq_ignore_ascii_case("go") {
            if !cur.trim().is_empty() {
                out.push(cur.trim().to_string());
            }
            cur.clear();
        } else {
            cur.push_str(line);
            cur.push('\n');
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur.trim().to_string());
    }
    out
}

/// A query's rows (JSON objects keyed by column name), with checks for test steps. Every
/// check returns the rows again, so they chain.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Rows {
    /// a short, masked form of the query, for messages
    pub label: String,
    pub rows: Vec<Map<String, Value>>,
}

impl Rows {
    pub fn new(label: &str, rows: Vec<Map<String, Value>>) -> Self {
        Self {
            label: crate::command::mask(&short(label)),
            rows,
        }
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// The first column of the first row as text (empty when there is no row or it is NULL).
    pub fn scalar(&self) -> String {
        self.rows
            .first()
            .and_then(|r| r.values().next())
            .map(json_text)
            .unwrap_or_default()
    }

    /// A column of every row as text.
    pub fn column(&self, name: &str) -> Result<Vec<String>> {
        self.rows
            .iter()
            .map(|r| {
                field(r, name)
                    .map(json_text)
                    .ok_or_else(|| self.no_column(name))
            })
            .collect()
    }

    /// One value as text: `row` counts from 0.
    pub fn value(&self, row: usize, column: &str) -> Result<String> {
        let r = self.rows.get(row).ok_or_else(|| {
            anyhow!(
                "{}: no row {} (it returned {})",
                self.label,
                row + 1,
                self.len()
            )
        })?;
        field(r, column)
            .map(json_text)
            .ok_or_else(|| self.no_column(column))
    }

    fn no_column(&self, name: &str) -> anyhow::Error {
        let cols: Vec<&String> = self
            .rows
            .first()
            .map(|r| r.keys().collect())
            .unwrap_or_default();
        anyhow!(
            "{}: no column {name:?} (columns: {})",
            self.label,
            cols.iter()
                .map(|c| c.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )
    }

    pub fn expect_count(&self, n: usize) -> Result<&Self> {
        if self.len() != n {
            bail!("{}: expected {n} row(s), got {}", self.label, self.len());
        }
        Ok(self)
    }

    pub fn expect_at_least(&self, n: usize) -> Result<&Self> {
        if self.len() < n {
            bail!(
                "{}: expected at least {n} row(s), got {}",
                self.label,
                self.len()
            );
        }
        Ok(self)
    }

    pub fn expect_empty(&self) -> Result<&Self> {
        self.expect_count(0)
    }

    /// The first value of the first row is this text (numbers compare as numbers: `12.70`
    /// passes for `12.7`).
    pub fn expect_scalar(&self, expected: &str) -> Result<&Self> {
        if self.is_empty() {
            bail!("{}: expected a row, got none", self.label);
        }
        let got = self.scalar();
        if !same(&got, expected) {
            bail!(
                "{}: expected {}, got {}",
                self.label,
                masked(expected),
                masked(&got)
            );
        }
        Ok(self)
    }

    /// A column holds exactly these values, in this order.
    pub fn expect_column(&self, name: &str, expected: &[&str]) -> Result<&Self> {
        let got = self.column(name)?;
        if got.len() != expected.len() {
            bail!(
                "{}: expected {} value(s) in {name}, got {}",
                self.label,
                expected.len(),
                got.len()
            );
        }
        for (i, (g, e)) in got.iter().zip(expected).enumerate() {
            if !same(g, e) {
                bail!(
                    "{}: row {}, {name}: expected {}, got {}",
                    self.label,
                    i + 1,
                    masked(e),
                    masked(g)
                );
            }
        }
        Ok(self)
    }

    /// Every row has `column` = `value` somewhere (order ignored): at least one row matches.
    pub fn expect_any(&self, column: &str, value: &str) -> Result<&Self> {
        let col = self.column(column)?;
        if !col.iter().any(|g| same(g, value)) {
            bail!(
                "{}: no row has {column} = {} ({} row(s))",
                self.label,
                masked(value),
                self.len()
            );
        }
        Ok(self)
    }

    /// The rows equal `expected` (JSON objects keyed by column), lined up by the `key` columns
    /// (or by position when `key` is empty), cell by cell the way [`crate::grid`] compares a
    /// page table: missing and extra rows and each differing cell are listed, values masked.
    pub fn expect_rows(&self, expected: &[Map<String, Value>], key: &[&str]) -> Result<&Self> {
        let mut headers: Vec<String> = Vec::new();
        for r in &self.rows {
            for k in r.keys() {
                if !headers.contains(k) {
                    headers.push(k.clone());
                }
            }
        }
        let grid = GridData {
            total: self.rows.len(),
            rows: self
                .rows
                .iter()
                .enumerate()
                .map(|(i, r)| GridRow {
                    row: i + 1,
                    loc: format!("row {}", i + 1),
                    cells: headers
                        .iter()
                        .map(|h| r.get(h).map(json_text).unwrap_or_default())
                        .collect(),
                })
                .collect(),
            headers,
        };
        let opts = GridCompareOptions {
            key: key.iter().map(|k| k.to_string()).collect(),
            ..Default::default()
        };
        let report = compare_grid(&self.label, &grid, expected, &opts)?;
        if !report.ok() {
            bail!("{}", report.summary(20));
        }
        Ok(self)
    }
}

fn field<'a>(r: &'a Map<String, Value>, name: &str) -> Option<&'a Value> {
    r.get(name).or_else(|| {
        r.iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v)
    })
}

fn same(got: &str, expected: &str) -> bool {
    use crate::format::{Compare, compare_values};
    matches!(
        compare_values(got.trim(), expected.trim()),
        Compare::Same | Compare::SameNumberDifferentFormat
    )
}

fn masked(v: &str) -> String {
    if v.is_empty() {
        "(empty)".into()
    } else {
        crate::sensitive::mask("", v)
    }
}

fn short(sql: &str) -> String {
    let one: String = sql.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() > 120 {
        format!("SQL `{}...`", one.chars().take(117).collect::<String>())
    } else {
        format!("SQL `{one}`")
    }
}

#[cfg(feature = "mssql")]
pub use session::SqlSession;

#[cfg(feature = "mssql")]
mod session {
    use super::*;
    use crate::sql::Sql;
    use anyhow::Context;

    /// A SQL Server connection for test steps, with a [`WritePolicy`].
    pub struct SqlSession {
        sql: Sql,
        conn: String,
        policy: WritePolicy,
        lock_set: bool,
    }

    /// The server's error without the row value some of them quote: it ends up in test reports.
    fn without_row_values(e: &anyhow::Error) -> anyhow::Error {
        anyhow!("{}", crate::sql::without_values(&format!("{e:#}")))
    }

    impl SqlSession {
        /// Connect with an ADO.NET connection string.
        pub async fn connect(conn: &str, policy: WritePolicy) -> Result<Self> {
            let sql = tokio::time::timeout(policy.timeout, Sql::connect(conn))
                .await
                .map_err(|_| anyhow!("connecting to SQL Server timed out"))??;
            Ok(Self {
                sql,
                conn: conn.to_string(),
                policy,
                lock_set: false,
            })
        }

        /// Connect with the connection string in an environment variable.
        pub async fn from_env(var: &str, policy: WritePolicy) -> Result<Self> {
            let conn = std::env::var(var).with_context(|| format!("{var} is not set"))?;
            Self::connect(&conn, policy).await
        }

        pub fn policy(&self) -> &WritePolicy {
            &self.policy
        }

        /// A read-only query (one `SELECT`), with `@P1`, `@P2`... parameters.
        pub async fn query(&mut self, sql: &str, params: &[&str]) -> Result<Rows> {
            crate::sql::check_read_only(sql)?;
            let label = short(sql);
            let rows = tokio::time::timeout(self.policy.timeout, self.sql.query_json(sql, params))
                .await
                .map_err(|_| anyhow!("{}: timed out", crate::command::mask(&label)))?
                .map_err(|e| without_row_values(&e).context(crate::command::mask(&label)))?;
            Ok(Rows::new(sql, rows))
        }

        /// Wait until a query's rows pass `check` (the application saves in the background),
        /// asking again every `every`, for up to `limit`. Returns the last rows; the error is
        /// the last check's.
        pub async fn wait_for(
            &mut self,
            sql: &str,
            params: &[&str],
            limit: Duration,
            every: Duration,
            check: impl Fn(&Rows) -> Result<()>,
        ) -> Result<Rows> {
            let start = std::time::Instant::now();
            loop {
                let rows = self.query(sql, params).await?;
                match check(&rows) {
                    Ok(()) => return Ok(rows),
                    Err(e) if start.elapsed() >= limit => {
                        return Err(
                            e.context(format!("still failing after {:.0} s", limit.as_secs_f64()))
                        );
                    }
                    Err(_) => tokio::time::sleep(every).await,
                }
            }
        }

        /// Run one statement that changes data (needs writes allowed). Returns rows affected.
        pub async fn execute(&mut self, sql: &str, params: &[&str]) -> Result<u64> {
            self.policy.check(&self.conn)?;
            self.set_lock_timeout().await?;
            let label = crate::command::mask(&short(sql));
            let p: Vec<&dyn tiberius::ToSql> =
                params.iter().map(|s| s as &dyn tiberius::ToSql).collect();
            let r = tokio::time::timeout(self.policy.timeout, self.sql.client().execute(sql, &p))
                .await
                .map_err(|_| anyhow!("{label}: timed out"))?
                .map_err(|e| without_row_values(&e.into()).context(label.clone()))?;
            Ok(r.total())
        }

        /// Run a script that changes data (needs writes allowed), batch by batch on `GO`
        /// lines. Stops at the first batch that fails, naming it. Returns rows affected.
        pub async fn execute_script(&mut self, script: &str) -> Result<u64> {
            let mut total = 0;
            for (i, b) in split_batches(script).iter().enumerate() {
                total += self
                    .execute(b, &[])
                    .await
                    .with_context(|| format!("batch {}", i + 1))?;
            }
            Ok(total)
        }

        async fn set_lock_timeout(&mut self) -> Result<()> {
            if self.lock_set {
                return Ok(());
            }
            let ms = self.policy.lock_timeout.as_millis().min(i32::MAX as u128);
            self.sql
                .client()
                .execute(format!("SET LOCK_TIMEOUT {ms}"), &[])
                .await
                .context("setting the lock timeout")?;
            self.lock_set = true;
            Ok(())
        }

        /// The underlying connection, for anything not covered here (no policy checks).
        pub fn sql(&mut self) -> &mut Sql {
            &mut self.sql
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const CONN: &str = "Server=tcp:TestSQL01,1433;Database=QA_Downtime;User Id=qa;Password=x;TrustServerCertificate=true";

    #[test]
    fn writes_need_the_opt_in_and_the_right_server() {
        let e = WritePolicy::read_only()
            .check(CONN)
            .unwrap_err()
            .to_string();
        assert!(e.contains("--sql-allow-writes"), "{e}");
        let open = WritePolicy {
            allow_writes: true,
            ..Default::default()
        };
        open.check(CONN).unwrap();
        let listed = WritePolicy {
            allow_writes: true,
            servers: vec!["testsql01".into()],
            databases: vec!["qa_downtime".into()],
            ..Default::default()
        };
        listed.check(CONN).unwrap();
        let e = listed
            .check(&CONN.replace("TestSQL01", "ProdSQL01"))
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("only on testsql01") && e.contains("ProdSQL01"),
            "{e}"
        );
        let e = listed
            .check(&CONN.replace("QA_Downtime", "Live"))
            .unwrap_err()
            .to_string();
        assert!(e.contains("only in qa_downtime"), "{e}");
        assert!(listed.check("Database=QA_Downtime").is_err());
    }

    #[test]
    fn database_names() {
        assert_eq!(database(CONN).as_deref(), Some("QA_Downtime"));
        assert_eq!(
            database("Data Source=x;Initial Catalog={Test DB}").as_deref(),
            Some("Test DB")
        );
        assert_eq!(database("Server=x"), None);
    }

    #[test]
    fn go_splits_batches() {
        let s = "CREATE TABLE #t (a int)\nGO\ninsert #t values (1)\n  go -- done\n\nGO\nSELECT 1\ngoal\n";
        let b = split_batches(s);
        assert_eq!(
            b,
            vec![
                "CREATE TABLE #t (a int)",
                "insert #t values (1)",
                "SELECT 1\ngoal"
            ]
        );
        assert!(split_batches("GO\n\nGO").is_empty());
    }

    fn rows(v: Value) -> Vec<Map<String, Value>> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|r| r.as_object().unwrap().clone())
            .collect()
    }

    #[test]
    fn row_checks() {
        let r = Rows::new(
            "SELECT OrderId, Status, Total FROM dbo.Orders",
            rows(json!([
                {"OrderId": 1, "Status": "Signed", "Total": "12.70"},
                {"OrderId": 2, "Status": "Draft", "Total": null}
            ])),
        );
        r.expect_count(2)
            .unwrap()
            .expect_at_least(1)
            .unwrap()
            .expect_scalar("1")
            .unwrap()
            .expect_column("status", &["Signed", "Draft"])
            .unwrap()
            .expect_column("Total", &["12.7", ""])
            .unwrap()
            .expect_any("Status", "Draft")
            .unwrap();
        assert_eq!(r.value(1, "Status").unwrap(), "Draft");
        assert!(r.expect_empty().is_err());
        let e = r.value(0, "Nope").unwrap_err().to_string();
        assert!(e.contains("columns: OrderId, Status, Total"), "{e}");
        assert!(r.value(5, "Status").is_err());
    }

    #[test]
    fn failures_mask_values() {
        let r = Rows::new(
            "SELECT SSN FROM dbo.Patients WHERE Name = 'Jane Q Public'",
            rows(json!([{"SSN": "123-45-6789"}])),
        );
        let e = r.expect_scalar("987-65-4321").unwrap_err().to_string();
        assert!(
            !e.contains("123-45-6789") && !e.contains("987-65-4321"),
            "{e}"
        );
        assert!(e.contains("expected") && e.contains("got"), "{e}");
        let e = r
            .expect_column("SSN", &["111-22-3333"])
            .unwrap_err()
            .to_string();
        assert!(!e.contains("123-45-6789"), "{e}");
        let e = r.expect_any("SSN", "111-22-3333").unwrap_err().to_string();
        assert!(!e.contains("111-22-3333"), "{e}");
    }

    #[test]
    fn rows_compare_like_a_grid() {
        let r = Rows::new(
            "SELECT * FROM dbo.Units",
            rows(json!([
                {"Unit": "ICU", "Beds": 12},
                {"Unit": "ER", "Beds": 30}
            ])),
        );
        r.expect_rows(
            &rows(json!([{"Unit": "ER", "Beds": "30"}, {"Unit": "ICU", "Beds": 12}])),
            &["Unit"],
        )
        .unwrap();
        let e = r
            .expect_rows(
                &rows(json!([{"Unit": "ICU", "Beds": 14}, {"Unit": "PEDS", "Beds": 8}])),
                &["Unit"],
            )
            .unwrap_err()
            .to_string();
        assert!(e.contains("Beds"), "{e}");
    }

    #[test]
    fn policy_serde() {
        let p: WritePolicy =
            serde_json::from_str(r#"{"allow_writes":true,"servers":["a"],"lock_timeout":2000}"#)
                .unwrap();
        assert_eq!(p.lock_timeout, Duration::from_secs(2));
        assert_eq!(p.timeout, Duration::from_secs(30));
    }
}
