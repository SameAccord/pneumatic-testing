//! Audit-log checks: after a test views or prints patient data, confirm that the app wrote the
//! audit row with the right user, patient, action and time. HIPAA requires the trail
//! (45 CFR 164.312(b)), and it breaks quietly: a refactor that skips the audit call, writes the
//! service account instead of the signed-in user, or records the previous patient still passes
//! every UI test.
//!
//! Describe how to read the audit table once, in a spec:
//!
//! ```json
//! {
//!   "connection": "PNEUMATIC_MSSQL",
//!   "query": "SELECT UserName AS [user], PatientId AS patient, Action AS action, EventUtc AS at FROM dbo.AuditLog WHERE EventUtc >= @P1",
//!   "clock": "utc",
//!   "wait": "5s",
//!   "skew": "2s",
//!   "actions": { "view": "PatientViewed", "print": "PatientPrinted" }
//! }
//! ```
//!
//! Then around each action: take a [`Mark`] (the database's clock) before it, run the action,
//! and [`AuditLog::expect`] the row:
//!
//! ```no_run
//! # #[cfg(feature = "mssql")]
//! # async fn demo(tab: &pneumatic::Tab) -> anyhow::Result<()> {
//! use pneumatic::auditlog::{AuditExpect, AuditLog, AuditSpec};
//! let mut audit = AuditLog::connect(AuditSpec::load("audit.json".as_ref())?).await?;
//! let mark = audit.mark().await?;
//! tab.click("text=REC-0042").await?;
//! let r = audit
//!     .expect(&mark, &AuditExpect::new("view", "nurse.example", "REC-0042"))
//!     .await;
//! anyhow::ensure!(r.passed(), "{}: {}", r.message, r.problems.join("; "));
//! # Ok(()) }
//! ```
//!
//! How a row is judged:
//!
//! - The query must be one `SELECT` (see [`crate::sql::check_read_only`]) returning columns named
//!   `user`, `patient`, `action` and `at` (alias them with `AS`); other columns can be checked
//!   through [`AuditExpect::fields`]. `@P1` is the start of the window, `mark - skew`, as
//!   `yyyy-mm-ddThh:mm:ss.fff`, which SQL Server converts for `datetime`, `datetime2` and
//!   `datetimeoffset` columns alike.
//! - The window is measured on the **database's** clock, so a test machine with a wrong clock
//!   does not matter. `clock` says whether `at` holds UTC (`SYSUTCDATETIME`, the default) or the
//!   server's local time (`SYSDATETIME`); a value with an offset (`datetimeoffset`) is compared
//!   in UTC either way. `skew` allows for an app server whose clock differs from the database's.
//! - A row matches when the action (after the `actions` mapping), user, patient and every extra
//!   field are equal (trimmed, case ignored) and `at` falls between the mark and the moment the
//!   row was read, give or take `skew`. Audit writes are often queued, so the check polls for up
//!   to `wait`.
//! - Rows already in the window when the mark was taken (from the action before, a moment
//!   earlier) are left out: the mark keeps a fingerprint of each, never its content.
//! - By default at least one matching row must exist; [`AuditExpect::count`] asks for an exact
//!   number (`1` catches duplicate rows; `0` checks that an action is *not* recorded as this).
//!
//! Reports never show patient identifiers from the database. When no row matches, the nearest
//! row is described field by field ("user is `svc_app`, expected `nurse.example`; patient is a
//! different one"), with the expected patient masked to its last characters.
//!
//! The spec and evaluation are plain Rust and always built; connecting needs the `mssql`
//! feature.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::dbcheck::{CheckResult, DbReport, Dur, Status, TimeZone, fmt_duration, parse_timestamp};
use crate::sensitive::Scanner;

/// Environment variable with the connection string unless the spec names another.
pub const DEFAULT_ENV: &str = "PNEUMATIC_MSSQL";
/// Columns the query must return (aliased with `AS`).
pub const COLUMNS: [&str; 4] = ["user", "patient", "action", "at"];

fn d_env() -> String {
    DEFAULT_ENV.into()
}
fn d_wait() -> Dur {
    Dur(Duration::from_secs(5))
}
fn d_skew() -> Dur {
    Dur(Duration::from_secs(2))
}

/// How to read the audit table. Load with [`AuditSpec::load`] or [`AuditSpec::from_json`],
/// which also validate.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuditSpec {
    /// Name of the environment variable holding the connection string (never the string
    /// itself). Default `PNEUMATIC_MSSQL`.
    #[serde(default = "d_env")]
    pub connection: String,
    /// One `SELECT` returning the audit rows written since `@P1`, with columns `user`,
    /// `patient`, `action` and `at`.
    pub query: String,
    /// The clock `at` is written in: `utc` (default) or `server` (the database server's local
    /// time).
    #[serde(default)]
    pub clock: TimeZone,
    /// How long to wait for the row to appear. Default 5 s.
    #[serde(default = "d_wait")]
    pub wait: Dur,
    /// How far `at` may be outside the window, for an app server whose clock differs from the
    /// database's. Default 2 s.
    #[serde(default = "d_skew")]
    pub skew: Dur,
    /// The test's action names mapped to the codes the app writes, e.g.
    /// `{"view": "PatientViewed"}`. Names not listed are compared as they are.
    #[serde(default)]
    pub actions: BTreeMap<String, String>,
}

impl AuditSpec {
    pub fn from_json(s: &str) -> Result<Self> {
        let spec: Self = serde_json::from_str(s).context("parsing the audit spec")?;
        spec.validate()?;
        Ok(spec)
    }

    pub fn load(path: &Path) -> Result<Self> {
        let s =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        Self::from_json(&s).with_context(|| format!("in {}", path.display()))
    }

    pub fn validate(&self) -> Result<()> {
        crate::readonly::check_read_only(&self.query).context("audit query")?;
        if !self.query.contains("@P1") && !self.query.contains("@p1") {
            bail!(
                "the audit query must limit rows to the window with @P1 (e.g. WHERE EventUtc >= @P1); \
                 without it every check reads the whole table"
            );
        }
        if self.connection.contains('=') || self.connection.contains(';') {
            bail!(
                "connection must name an environment variable (e.g. PNEUMATIC_MSSQL), not hold a connection string"
            );
        }
        if self.wait.0 > Duration::from_secs(300) {
            bail!("wait is at most 5 minutes");
        }
        Ok(())
    }

    /// The action code the app writes for `name`.
    pub fn action_code<'a>(&'a self, name: &'a str) -> &'a str {
        self.actions
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
            .unwrap_or(name)
    }
}

/// What one action must have written.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuditExpect {
    /// Shown in reports; default "<action> <patient (masked)> as <user>".
    #[serde(default)]
    pub name: Option<String>,
    /// `view`, `print`, ... (mapped through the spec's `actions`)
    pub action: String,
    /// The signed-in user the row must name
    pub user: String,
    /// The patient the action was about
    pub patient: String,
    /// Other columns the query returns and their expected values, e.g.
    /// `{"workstation": "WS-ICU-01"}`
    #[serde(default)]
    pub fields: BTreeMap<String, String>,
    /// Exactly this many matching rows; default: at least one.
    #[serde(default)]
    pub count: Option<usize>,
}

impl AuditExpect {
    pub fn new(action: &str, user: &str, patient: &str) -> Self {
        Self {
            name: None,
            action: action.into(),
            user: user.into(),
            patient: patient.into(),
            fields: BTreeMap::new(),
            count: None,
        }
    }
    pub fn named(mut self, name: &str) -> Self {
        self.name = Some(name.into());
        self
    }
    pub fn field(mut self, column: &str, value: &str) -> Self {
        self.fields.insert(column.into(), value.into());
        self
    }
    /// Exactly `n` matching rows (`1` also catches duplicates, `0` checks it is not recorded).
    pub fn count(mut self, n: usize) -> Self {
        self.count = Some(n);
        self
    }

    pub fn label(&self) -> String {
        self.name.clone().unwrap_or_else(|| {
            format!(
                "{} {} as {}",
                self.action,
                mask_id(&self.patient),
                self.user
            )
        })
    }
}

/// Keep the last three characters of an identifier: `REC-0042` -> `•••042`.
pub fn mask_id(s: &str) -> String {
    let c: Vec<char> = s.trim().chars().collect();
    if c.len() <= 3 {
        return "•••".into();
    }
    format!("•••{}", c[c.len() - 3..].iter().collect::<String>())
}

// ---------------------------------------------------------------------------------------------
// Time
// ---------------------------------------------------------------------------------------------

/// The database's clocks at one moment, in seconds since 1970 (wall-clock, each in its zone),
/// and the audit rows already in the window then. The window opens `skew` before the mark, so
/// without `seen` a row from the previous action could pass for this one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Mark {
    pub utc: f64,
    pub server: f64,
    /// [`row_key`] of each row already in the window when the mark was taken
    #[serde(default)]
    pub seen: Vec<String>,
}

impl Mark {
    /// Read the `utc` and `server` texts SQL Server gives for `SYSUTCDATETIME()` and
    /// `SYSDATETIME()`.
    pub fn from_texts(utc: &str, server: &str) -> Result<Self> {
        let p = |s: &str| {
            parse_timestamp(s)
                .map(|t| t.wall)
                .with_context(|| format!("could not read the database clock {s:?}"))
        };
        Ok(Self {
            utc: p(utc)?,
            server: p(server)?,
            seen: Vec::new(),
        })
    }

    fn in_clock(&self, c: TimeZone) -> f64 {
        match c {
            TimeZone::Utc => self.utc,
            TimeZone::Server => self.server,
        }
    }

    /// Text form, to hand a mark from one call to another (the MCP tools):
    /// `<utc>|<server>|<seen keys, comma-separated>`, times as `yyyy-mm-ddThh:mm:ss.fff`.
    pub fn to_token(&self) -> String {
        format!(
            "{}|{}|{}",
            sql_time(self.utc),
            sql_time(self.server),
            self.seen.join(",")
        )
    }

    pub fn from_token(s: &str) -> Result<Self> {
        let mut parts = s.trim().splitn(3, '|');
        let (Some(u), Some(l)) = (parts.next(), parts.next()) else {
            bail!(
                "a mark looks like 2026-12-16T10:30:05.123|2026-12-16T05:30:05.123|... (from audit_log_mark)"
            );
        };
        let mut m = Self::from_texts(u, l)?;
        m.seen = parts
            .next()
            .unwrap_or("")
            .split(',')
            .map(str::trim)
            .filter(|k| !k.is_empty())
            .map(String::from)
            .collect();
        if m.seen
            .iter()
            .any(|k| k.len() != 16 || !k.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            bail!("the mark's row keys are damaged; take a new mark with audit_log_mark");
        }
        Ok(m)
    }
}

/// A short, stable fingerprint of one audit row (all its columns), to tell rows that were
/// already there from new ones without keeping their content.
pub fn row_key(row: &Map<String, Value>) -> String {
    use sha1::{Digest, Sha1};
    let mut cols: Vec<(String, String)> = row
        .iter()
        .map(|(k, v)| (k.to_lowercase(), crate::sql::json_text(v)))
        .collect();
    cols.sort();
    let mut h = Sha1::new();
    for (k, v) in cols {
        h.update(k.as_bytes());
        h.update([0]);
        h.update(v.as_bytes());
        h.update([1]);
    }
    h.finalize()[..8]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The rows that were not in the window when `mark` was taken (one per seen key: two equal rows
/// before and three now leave one).
pub fn new_rows<'a>(rows: &'a [Map<String, Value>], mark: &Mark) -> Vec<&'a Map<String, Value>> {
    let mut seen = mark.seen.clone();
    rows.iter()
        .filter(|r| {
            let k = row_key(r);
            match seen.iter().position(|s| *s == k) {
                Some(i) => {
                    seen.swap_remove(i);
                    false
                }
                None => true,
            }
        })
        .collect()
}

/// `yyyy-mm-ddThh:mm:ss.fff` for wall-clock seconds since 1970 (milliseconds rounded down).
pub fn sql_time(secs: f64) -> String {
    let ms = (secs * 1000.0).floor() as i64;
    let (days, rem) = (ms.div_euclid(86_400_000), ms.rem_euclid(86_400_000));
    let (y, m, d) = civil_from_days(days);
    let (h, mi, s, f) = (
        rem / 3_600_000,
        rem / 60_000 % 60,
        rem / 1000 % 60,
        rem % 1000,
    );
    format!("{y:04}-{m:02}-{d:02}T{h:02}:{mi:02}:{s:02}.{f:03}")
}

/// Days since 1970-01-01 to a date (proleptic Gregorian).
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// `@P1`: the start of the window in the spec's clock.
pub fn since_param(spec: &AuditSpec, mark: &Mark) -> String {
    sql_time(mark.in_clock(spec.clock) - spec.skew.0.as_secs_f64())
}

// ---------------------------------------------------------------------------------------------
// Judging rows
// ---------------------------------------------------------------------------------------------

fn col<'a>(row: &'a Map<String, Value>, name: &str) -> Option<&'a Value> {
    row.iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v)
}

fn text(v: Option<&Value>) -> String {
    v.map(crate::sql::json_text)
        .unwrap_or_default()
        .trim()
        .to_string()
}

fn same(a: &str, b: &str) -> bool {
    a.trim().eq_ignore_ascii_case(b.trim())
}

/// How one row compares with the expectation.
#[derive(Debug)]
struct RowFit {
    action: bool,
    user: bool,
    patient: bool,
    fields: Vec<(String, bool)>,
    time: Result<(), String>,
    user_seen: String,
    action_seen: String,
}

impl RowFit {
    fn matches(&self) -> bool {
        self.action
            && self.user
            && self.patient
            && self.time.is_ok()
            && self.fields.iter().all(|f| f.1)
    }
    fn score(&self) -> usize {
        // the action and patient say which event this was; weigh them above the rest
        2 * usize::from(self.action)
            + 2 * usize::from(self.patient)
            + usize::from(self.user)
            + usize::from(self.time.is_ok())
            + self.fields.iter().filter(|f| f.1).count()
    }
    fn describe(&self, e: &AuditExpect, code: &str) -> String {
        let mask = |s: &str| Scanner::default_ref().mask_text(s);
        let mut parts = Vec::new();
        if !self.action {
            parts.push(format!(
                "action is `{}`, expected `{code}`",
                mask(&self.action_seen)
            ));
        }
        if !self.user {
            parts.push(if self.user_seen.is_empty() {
                format!("user is empty, expected `{}`", e.user)
            } else {
                format!("user is `{}`, expected `{}`", mask(&self.user_seen), e.user)
            });
        }
        if !self.patient {
            parts.push(format!(
                "patient is a different one, expected {}",
                mask_id(&e.patient)
            ));
        }
        for (k, ok) in &self.fields {
            if !ok {
                parts.push(format!("{k} differs"));
            }
        }
        if let Err(t) = &self.time {
            parts.push(t.clone());
        }
        parts.join("; ")
    }
}

fn fit(
    spec: &AuditSpec,
    e: &AuditExpect,
    row: &Map<String, Value>,
    mark: &Mark,
    now: &Mark,
) -> RowFit {
    let code = spec.action_code(&e.action);
    let action_seen = text(col(row, "action"));
    let user_seen = text(col(row, "user"));
    let skew = spec.skew.0.as_secs_f64();
    let at = text(col(row, "at"));
    let time = match parse_timestamp(&at) {
        None if at.is_empty() => Err("at is empty".to_string()),
        None => Err(format!("at {at:?} is not a date and time")),
        Some(ts) => {
            let (v, from, to) = match ts.offset {
                Some(off) => (ts.wall - off as f64, mark.utc, now.utc),
                None => (ts.wall, mark.in_clock(spec.clock), now.in_clock(spec.clock)),
            };
            if v < from - skew {
                Err(format!(
                    "at is {} before the action started",
                    fmt_duration(Duration::from_secs_f64(from - v))
                ))
            } else if v > to + skew {
                let hint = if ts.offset.is_none() && spec.clock == TimeZone::Utc {
                    "; if the column holds the server's local time, set \"clock\": \"server\""
                } else {
                    ""
                };
                Err(format!(
                    "at is {} in the future{hint}",
                    fmt_duration(Duration::from_secs_f64(v - to))
                ))
            } else {
                Ok(())
            }
        }
    };
    RowFit {
        action: same(&action_seen, code),
        user: same(&user_seen, &e.user),
        patient: same(&text(col(row, "patient")), &e.patient),
        fields: e
            .fields
            .iter()
            .map(|(k, v)| (k.clone(), same(&text(col(row, k)), v)))
            .collect(),
        time,
        user_seen,
        action_seen,
    }
}

/// Judge the rows read since `mark` (read at `now`) against one expectation. Plain Rust: the
/// part the database side and the unit tests share.
pub fn evaluate(
    spec: &AuditSpec,
    e: &AuditExpect,
    rows: &[Map<String, Value>],
    mark: &Mark,
    now: &Mark,
    elapsed: Duration,
) -> CheckResult {
    let code = spec.action_code(&e.action);
    let mut problems = Vec::new();
    let rows = new_rows(rows, mark);
    if let Some(first) = rows.first() {
        let mut missing: Vec<&str> = COLUMNS
            .iter()
            .copied()
            .filter(|c| col(first, c).is_none())
            .collect();
        missing.extend(
            e.fields
                .keys()
                .map(String::as_str)
                .filter(|c| col(first, c).is_none()),
        );
        if !missing.is_empty() {
            return CheckResult {
                name: e.label(),
                kind: "audit".into(),
                status: Status::Error,
                elapsed_ms: elapsed.as_millis() as u64,
                value: None,
                unit: None,
                message: format!(
                    "the audit query returns no column named {}: alias the columns with AS (user, patient, action, at)",
                    missing.join(", ")
                ),
                problems: Vec::new(),
            };
        }
    }
    let fits: Vec<RowFit> = rows.iter().map(|r| fit(spec, e, r, mark, now)).collect();
    let matched = fits.iter().filter(|f| f.matches()).count();
    let window = format!(
        "since {} ({} on the database), waited {}",
        sql_time(mark.in_clock(spec.clock)),
        match spec.clock {
            TimeZone::Utc => "UTC",
            TimeZone::Server => "server time",
        },
        fmt_duration(elapsed)
    );
    match e.count {
        None if matched == 0 => {
            if rows.is_empty() {
                problems.push(format!("no `{code}` audit row was written {window}"));
            } else {
                problems.push(format!(
                    "no row matches among {} audit row(s) {window}",
                    rows.len()
                ));
                if let Some(best) = fits.iter().max_by_key(|f| f.score()) {
                    problems.push(format!("nearest row: {}", best.describe(e, code)));
                }
            }
        }
        Some(n) if matched != n => {
            problems.push(format!(
                "{matched} matching `{code}` row(s), expected exactly {n} ({window})"
            ));
            if matched == 0
                && let Some(best) = fits.iter().max_by_key(|f| f.score())
            {
                problems.push(format!("nearest row: {}", best.describe(e, code)));
            }
        }
        _ => {}
    }
    let ok = format!(
        "{matched} `{code}` row(s) for {} as {}, written in the window",
        mask_id(&e.patient),
        e.user
    );
    let status = if problems.is_empty() {
        Status::Pass
    } else {
        Status::Fail
    };
    let message = match problems.as_slice() {
        [] => ok,
        [one] => one.clone(),
        [first, rest @ ..] => format!("{first}; {}", rest.join("; ")),
    };
    CheckResult {
        name: e.label(),
        kind: "audit".into(),
        status,
        elapsed_ms: elapsed.as_millis() as u64,
        value: Some(matched as f64),
        unit: Some("rows".into()),
        message,
        problems,
    }
}

/// Whether to stop polling: the answer cannot get better by waiting longer.
pub fn settled(e: &AuditExpect, r: &CheckResult) -> bool {
    let matched = r.value.unwrap_or(0.0) as usize;
    match e.count {
        None => r.status == Status::Pass,
        // more rows can only arrive: once over, it stays over
        Some(n) => matched > n,
    }
}

/// One result as a report, for [`DbReport::to_markdown`], JUnit and the HTML report.
pub fn report(results: Vec<CheckResult>) -> DbReport {
    DbReport { results }
}

// ---------------------------------------------------------------------------------------------
// Running (feature mssql)
// ---------------------------------------------------------------------------------------------

/// A connection to the audit table.
#[cfg(feature = "mssql")]
pub struct AuditLog {
    pub spec: AuditSpec,
    db: crate::sql::Sql,
}

#[cfg(feature = "mssql")]
impl AuditLog {
    /// Connect with the connection string in the spec's environment variable.
    pub async fn connect(spec: AuditSpec) -> Result<Self> {
        spec.validate()?;
        let conn = match std::env::var(&spec.connection) {
            Ok(v) if !v.trim().is_empty() => v,
            _ => bail!(
                "{} is not set, so the audit log cannot be read",
                spec.connection
            ),
        };
        Self::connect_with(spec, &conn).await
    }

    /// Connect with an explicit ADO.NET connection string.
    pub async fn connect_with(spec: AuditSpec, conn: &str) -> Result<Self> {
        spec.validate()?;
        let db = crate::sql::Sql::connect(conn).await?;
        Ok(Self { spec, db })
    }

    /// The database's clocks now, and the rows already in the window. Take it right before
    /// the action.
    pub async fn mark(&mut self) -> Result<Mark> {
        let mut m = self.clock().await?;
        let since = since_param(&self.spec, &m);
        let rows = self.db.query_read_only(&self.spec.query, &[&since]).await?;
        m.seen = rows.iter().map(row_key).collect();
        Ok(m)
    }

    async fn clock(&mut self) -> Result<Mark> {
        let rows = self
            .db
            .query_json(
                "SELECT CONVERT(varchar(27), SYSUTCDATETIME(), 126) AS utc, \
                 CONVERT(varchar(27), SYSDATETIME(), 126) AS server",
                &[],
            )
            .await?;
        let r = rows.first().context("the database returned no clock")?;
        Mark::from_texts(&text(col(r, "utc")), &text(col(r, "server")))
    }

    async fn read(&mut self, since: &str) -> Result<(Vec<Map<String, Value>>, Mark)> {
        let rows = self.db.query_read_only(&self.spec.query, &[since]).await?;
        let now = self.clock().await?;
        Ok((rows, now))
    }

    /// Wait up to the spec's `wait` for the row(s) `e` describes, written since `mark`. Never
    /// fails: a missing connection or an SQL error comes back as an `Error` result.
    pub async fn expect(&mut self, mark: &Mark, e: &AuditExpect) -> CheckResult {
        let start = std::time::Instant::now();
        let since = since_param(&self.spec, mark);
        let wait = self.spec.wait.0;
        loop {
            let r = match self.read(&since).await {
                Ok((rows, now)) => evaluate(&self.spec, e, &rows, mark, &now, start.elapsed()),
                Err(err) => {
                    return CheckResult {
                        name: e.label(),
                        kind: "audit".into(),
                        status: Status::Error,
                        elapsed_ms: start.elapsed().as_millis() as u64,
                        value: None,
                        unit: None,
                        message: format!("{err:#}"),
                        problems: Vec::new(),
                    };
                }
            };
            if r.status == Status::Error || settled(e, &r) || start.elapsed() >= wait {
                tracing::info!(check = %r.name, status = r.status.label(), "{}", r.message);
                return r;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    /// Run `action`, then expect `e`: mark, act, check.
    pub async fn around<F, Fut, T>(&mut self, e: &AuditExpect, action: F) -> Result<CheckResult>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<T>>,
    {
        let mark = self.mark().await?;
        action().await?;
        Ok(self.expect(&mark, e).await)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> AuditSpec {
        AuditSpec::from_json(
            r#"{"query": "SELECT UserName AS [user], PatientId AS patient, Action AS action, EventUtc AS at FROM dbo.AuditLog WHERE EventUtc >= @P1",
                "actions": {"view": "PatientViewed", "print": "PatientPrinted"}}"#,
        )
        .unwrap()
    }

    fn row(user: &str, patient: &str, action: &str, at: &str) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("user".into(), user.into());
        m.insert("Patient".into(), patient.into());
        m.insert("action".into(), action.into());
        m.insert("at".into(), at.into());
        m
    }

    const MARK: &str = "2026-12-16T10:30:00.000|2026-12-16T05:30:00.000|";
    const NOW: &str = "2026-12-16T10:30:03.000|2026-12-16T05:30:03.000";

    fn run(e: &AuditExpect, rows: &[Map<String, Value>]) -> CheckResult {
        evaluate(
            &spec(),
            e,
            rows,
            &Mark::from_token(MARK).unwrap(),
            &Mark::from_token(NOW).unwrap(),
            Duration::from_secs(1),
        )
    }

    #[test]
    fn spec_rules() {
        assert!(AuditSpec::from_json(r#"{"query": "DELETE FROM dbo.AuditLog"}"#).is_err());
        let e = AuditSpec::from_json(r#"{"query": "SELECT * FROM dbo.AuditLog"}"#).unwrap_err();
        assert!(format!("{e:#}").contains("@P1"));
        let e = AuditSpec::from_json(
            r#"{"query": "SELECT 1 WHERE 1 = @P1", "connection": "Server=x;Password=y"}"#,
        )
        .unwrap_err();
        assert!(format!("{e:#}").contains("environment variable"));
        let s = spec();
        assert_eq!(s.connection, "PNEUMATIC_MSSQL");
        assert_eq!(s.wait.0, Duration::from_secs(5));
        assert_eq!(s.action_code("VIEW"), "PatientViewed");
        assert_eq!(s.action_code("export"), "export");
    }

    #[test]
    fn times_and_marks() {
        assert_eq!(sql_time(0.0), "1970-01-01T00:00:00.000");
        let t = parse_timestamp("2026-12-16T10:30:05.1234567").unwrap().wall;
        assert_eq!(sql_time(t), "2026-12-16T10:30:05.123");
        let leap = parse_timestamp("2024-02-29 23:59:59.999").unwrap().wall;
        assert_eq!(sql_time(leap), "2024-02-29T23:59:59.999");
        let m = Mark::from_token(MARK).unwrap();
        assert_eq!(Mark::from_token(&m.to_token()).unwrap(), m);
        assert_eq!(since_param(&spec(), &m), "2026-12-16T10:29:58.000");
        let mut local = spec();
        local.clock = TimeZone::Server;
        assert_eq!(since_param(&local, &m), "2026-12-16T05:29:58.000");
        assert!(Mark::from_token("yesterday").is_err());
    }

    #[test]
    fn the_right_row_passes() {
        let e = AuditExpect::new("view", "nurse.example", "REC-0042");
        let r = run(
            &e,
            &[
                row(
                    "clerk.example",
                    "REC-0099",
                    "PatientViewed",
                    "2026-12-16T10:30:01",
                ),
                row(
                    "NURSE.example ",
                    "rec-0042",
                    "patientviewed",
                    "2026-12-16 10:30:02.5",
                ),
            ],
        );
        assert_eq!(r.status, Status::Pass, "{}", r.message);
        assert_eq!(r.value, Some(1.0));
        assert!(r.name.contains("•••042") && !r.name.contains("REC-0042"));
        // a datetimeoffset in another zone is compared in UTC
        let r = run(
            &e,
            &[row(
                "nurse.example",
                "REC-0042",
                "PatientViewed",
                "2026-12-16T05:30:02-05:00",
            )],
        );
        assert_eq!(r.status, Status::Pass, "{}", r.message);
    }

    #[test]
    fn says_what_is_wrong_without_showing_patients() {
        let e = AuditExpect::new("view", "nurse.example", "REC-0042");
        let r = run(&e, &[]);
        assert_eq!(r.status, Status::Fail);
        assert!(
            r.message.contains("no `PatientViewed` audit row"),
            "{}",
            r.message
        );

        // the service account instead of the signed-in user
        let r = run(
            &e,
            &[row(
                "svc_app",
                "REC-0042",
                "PatientViewed",
                "2026-12-16T10:30:01",
            )],
        );
        assert_eq!(r.status, Status::Fail);
        assert!(
            r.message
                .contains("user is `svc_app`, expected `nurse.example`"),
            "{}",
            r.message
        );

        // the previous patient
        let r = run(
            &e,
            &[row(
                "nurse.example",
                "REC-0099",
                "PatientViewed",
                "2026-12-16T10:30:01",
            )],
        );
        assert!(
            r.message
                .contains("patient is a different one, expected •••042")
        );
        assert!(!r.message.contains("REC-0099") && !r.message.contains("REC-0042"));

        // local time written into a UTC column
        let r = run(
            &e,
            &[row(
                "nurse.example",
                "REC-0042",
                "PatientViewed",
                "2026-12-16T15:30:01",
            )],
        );
        assert!(r.message.contains("in the future") && r.message.contains("\"clock\": \"server\""));

        // a print recorded as a view
        let p = AuditExpect::new("print", "nurse.example", "REC-0042");
        let r = run(
            &p,
            &[row(
                "nurse.example",
                "REC-0042",
                "PatientViewed",
                "2026-12-16T10:30:01",
            )],
        );
        assert!(
            r.message
                .contains("action is `PatientViewed`, expected `PatientPrinted`"),
            "{}",
            r.message
        );
    }

    #[test]
    fn counts_and_fields() {
        let rows = [
            row(
                "nurse.example",
                "REC-0042",
                "PatientPrinted",
                "2026-12-16T10:30:01",
            ),
            row(
                "nurse.example",
                "REC-0042",
                "PatientPrinted",
                "2026-12-16T10:30:01.2",
            ),
        ];
        let once = AuditExpect::new("print", "nurse.example", "REC-0042").count(1);
        let r = run(&once, &rows);
        assert_eq!(r.status, Status::Fail);
        assert!(r.message.contains("2 matching") && r.message.contains("exactly 1"));
        assert!(settled(&once, &r), "two rows can only become more");
        let none = AuditExpect::new("view", "nurse.example", "REC-0042").count(0);
        let r = run(&none, &rows);
        assert_eq!(r.status, Status::Pass);
        assert!(!settled(&none, &r), "a 0 count waits the whole window");

        let mut with_ws = rows[0].clone();
        with_ws.insert("Workstation".into(), "WS-ICU-01".into());
        let e = AuditExpect::new("print", "nurse.example", "REC-0042")
            .field("workstation", "ws-icu-01");
        assert_eq!(run(&e, std::slice::from_ref(&with_ws)).status, Status::Pass);
        let e = e.field("reason", "x");
        let r = run(&e, &[with_ws]);
        assert_eq!(r.status, Status::Error);
        assert!(r.message.contains("reason"));

        let mut bad = Map::new();
        bad.insert("UserName".into(), "nurse.example".into());
        let r = run(&AuditExpect::new("view", "n", "p"), &[bad]);
        assert_eq!(r.status, Status::Error);
        assert!(r.message.contains("user, patient, action, at") || r.message.contains("AS"));
    }

    #[test]
    fn rows_from_before_the_mark_are_left_out() {
        let e = AuditExpect::new("view", "nurse.example", "REC-0042");
        let earlier = row(
            "nurse.example",
            "REC-0042",
            "PatientViewed",
            "2026-12-16T10:29:59",
        );
        let mut mark = Mark::from_token(MARK).unwrap();
        mark.seen = vec![row_key(&earlier)];
        let now = Mark::from_token(NOW).unwrap();
        let r = evaluate(
            &spec(),
            &e,
            std::slice::from_ref(&earlier),
            &mark,
            &now,
            Duration::ZERO,
        );
        assert_eq!(r.status, Status::Fail, "the previous view does not count");
        let again = [earlier.clone(), earlier.clone()];
        let r = evaluate(&spec(), &e, &again, &mark, &now, Duration::ZERO);
        assert_eq!(r.status, Status::Pass, "a second, equal row is new");
        // the token carries the keys, never the rows
        let t = mark.to_token();
        assert!(!t.contains("REC") && !t.contains("nurse"));
        assert_eq!(Mark::from_token(&t).unwrap(), mark);
        assert!(Mark::from_token("2026-12-16T10:30:00|2026-12-16T05:30:00|zz").is_err());
        assert_eq!(row_key(&earlier).len(), 16);
    }

    #[test]
    fn markdown_never_holds_the_patient() {
        let e = AuditExpect::new("view", "nurse.example", "REC-0042");
        let r = run(
            &e,
            &[row(
                "nurse.example",
                "REC-0099",
                "PatientViewed",
                "2026-12-16T10:30:01",
            )],
        );
        let md = report(vec![r]).to_markdown();
        assert!(md.contains("FAIL") && !md.contains("REC-00"), "{md}");
    }
}
