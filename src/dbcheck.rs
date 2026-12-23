//! Database checks for SQL Server: stored procedures, read-only queries, data freshness and
//! source-versus-copy comparisons, described in a JSON file and run without writing test code.
//!
//! ```json
//! {
//!   "connections": { "default": "PNEUMATIC_MSSQL", "source": "PNEUMATIC_MSSQL_SOURCE" },
//!   "allow_procs": ["dbo.usp_Census"],
//!   "defaults": { "timeout": "30s", "lock_timeout": "5s", "transaction": "rollback" },
//!   "checks": [
//!     { "kind": "proc", "name": "census loads", "proc": "dbo.usp_Census",
//!       "params": { "Unit": "ICU" }, "max_time": "2s", "return_status": 0,
//!       "result_sets": [ { "columns": ["PatientId:int", "Unit", "AdmitDate:date"],
//!                          "min_rows": 1, "not_null": ["PatientId"] } ] },
//!     { "kind": "freshness", "name": "last sync", "max_age": "15m",
//!       "sql": "SELECT MAX(FinishedUtc) FROM dbo.SyncLog WHERE Status = 'OK'" },
//!     { "kind": "compare", "name": "patients copied", "tolerance": 0,
//!       "left":  { "connection": "source", "sql": "SELECT COUNT(*) FROM dbo.Patients" },
//!       "right": { "sql": "SELECT COUNT(*) FROM dbo.Patients" } },
//!     { "kind": "query", "name": "units configured", "sql": "SELECT Unit FROM dbo.Units",
//!       "result": { "min_rows": 1 } }
//!   ]
//! }
//! ```
//!
//! Safety rules, enforced when the file is loaded:
//!
//! - Connection strings never live in the file: `connections` maps a name to the **name of an
//!   environment variable**. `default` is `PNEUMATIC_MSSQL` unless the file says otherwise.
//! - A procedure runs only if it is listed in `allow_procs`. By default it runs inside a
//!   transaction that is always rolled back (`"transaction": "rollback"`), with a lock timeout,
//!   so a procedure that writes by mistake leaves nothing behind and does not wait on locks for
//!   long. Rollback cannot undo everything (mail sent, linked-server calls, identity and
//!   sequence values), so the allowlist and a login that may only run these procedures remain
//!   the real protection.
//! - `query`, `freshness` and `compare` SQL must be a single `SELECT` (see
//!   [`crate::sql::check_read_only`]).
//! - Reports never contain row data: only column names and types, row and NULL counts,
//!   timings, timestamps for freshness and numbers for comparisons. A comparison of text values
//!   says whether they differ without showing them.
//!
//! The spec, validation and evaluation are plain Rust and always built; running the checks
//! needs the `mssql` feature ([`run`], [`run_with`]).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Connection name used when a check names none.
pub const DEFAULT_CONNECTION: &str = "default";
/// Environment variable behind the `default` connection unless the file maps it elsewhere.
pub const DEFAULT_ENV: &str = "PNEUMATIC_MSSQL";
/// Name of the extra result set that carries a procedure's return status.
const RETURN_STATUS_COLUMN: &str = "pneumatic_return_status";

// ---------------------------------------------------------------------------------------------
// Spec
// ---------------------------------------------------------------------------------------------

/// A checks file. Load with [`DbChecks::load`] or [`DbChecks::from_json`], which also validate.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DbChecks {
    /// Connection name -> environment variable that holds its connection string.
    #[serde(default)]
    pub connections: BTreeMap<String, String>,
    /// Procedures that `proc` checks may run (`schema.name`; a bare name means `dbo`).
    #[serde(default)]
    pub allow_procs: Vec<String>,
    #[serde(default)]
    pub defaults: Defaults,
    pub checks: Vec<Check>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Defaults {
    /// Longest a check may run, connecting included. Default 30 s.
    pub timeout: Dur,
    /// `SET LOCK_TIMEOUT` for procedures: how long to wait for a lock before giving up.
    /// Default 5 s.
    pub lock_timeout: Dur,
    /// How procedures run unless a check says otherwise. Default `rollback`.
    pub transaction: TxMode,
}

impl Default for Defaults {
    fn default() -> Self {
        Self {
            timeout: Dur(Duration::from_secs(30)),
            lock_timeout: Dur(Duration::from_secs(5)),
            transaction: TxMode::Rollback,
        }
    }
}

/// How a procedure check runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TxMode {
    /// Inside a transaction that is always rolled back (the default).
    #[default]
    Rollback,
    /// As is. For procedures that manage their own transactions and are known to only read.
    None,
}

/// One check. The `kind` field picks the variant.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Check {
    Proc(ProcCheck),
    Query(QueryCheck),
    Freshness(FreshnessCheck),
    Compare(CompareCheck),
}

impl Check {
    pub fn name(&self) -> &str {
        match self {
            Check::Proc(c) => &c.name,
            Check::Query(c) => &c.name,
            Check::Freshness(c) => &c.name,
            Check::Compare(c) => &c.name,
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Check::Proc(_) => "proc",
            Check::Query(_) => "query",
            Check::Freshness(_) => "freshness",
            Check::Compare(_) => "compare",
        }
    }

    fn timeout(&self) -> Option<Dur> {
        match self {
            Check::Proc(c) => c.timeout,
            Check::Query(c) => c.timeout,
            Check::Freshness(c) => c.timeout,
            Check::Compare(c) => c.timeout,
        }
    }
}

/// Run an allowlisted stored procedure and check what comes back.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcCheck {
    pub name: String,
    #[serde(default)]
    pub connection: Option<String>,
    /// `schema.name`, `name` (means `dbo.name`) or `database.schema.name`; brackets allowed.
    pub proc: String,
    /// Named parameters, without or with the `@`. Strings, numbers, booleans or null.
    #[serde(default)]
    pub params: BTreeMap<String, Value>,
    #[serde(default)]
    pub transaction: Option<TxMode>,
    #[serde(default)]
    pub timeout: Option<Dur>,
    /// Fail when the procedure takes longer than this.
    #[serde(default)]
    pub max_time: Option<Dur>,
    /// Expected `RETURN` value.
    #[serde(default)]
    pub return_status: Option<i64>,
    /// Exact number of result sets.
    #[serde(default)]
    pub result_set_count: Option<usize>,
    /// Expectations for the first result sets, in order.
    #[serde(default)]
    pub result_sets: Vec<ResultSetSpec>,
}

/// A read-only `SELECT` and what it should return.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueryCheck {
    pub name: String,
    #[serde(default)]
    pub connection: Option<String>,
    pub sql: String,
    /// Values for `@P1`, `@P2`...
    #[serde(default)]
    pub params: Vec<Value>,
    #[serde(default)]
    pub timeout: Option<Dur>,
    #[serde(default)]
    pub max_time: Option<Dur>,
    #[serde(default)]
    pub result: ResultSetSpec,
}

/// A `SELECT` that returns one timestamp (the first column of the first row), which must be
/// no older than `max_age`. The age is measured against the database server's own clock, so
/// the clock of the machine running the check does not matter.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FreshnessCheck {
    pub name: String,
    #[serde(default)]
    pub connection: Option<String>,
    pub sql: String,
    #[serde(default)]
    pub params: Vec<Value>,
    pub max_age: Dur,
    /// What a timestamp without an offset means: `utc` (default) or `server` (the database
    /// server's local time, as `GETDATE()` / `SYSDATETIME()` write it). `datetimeoffset`
    /// values carry their own offset and ignore this.
    #[serde(default)]
    pub timezone: TimeZone,
    #[serde(default)]
    pub timeout: Option<Dur>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TimeZone {
    #[default]
    Utc,
    Server,
}

/// Two single-value queries, for example a row count in the source system and in the
/// downtime copy, that must agree within `tolerance`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompareCheck {
    pub name: String,
    pub left: Side,
    pub right: Side,
    /// Allowed difference: a number (`5`) or a percentage of the left value (`"1%"`).
    /// Default 0. Ignored for text values, which must be equal.
    #[serde(default)]
    pub tolerance: Option<Tolerance>,
    #[serde(default)]
    pub timeout: Option<Dur>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Side {
    #[serde(default)]
    pub connection: Option<String>,
    pub sql: String,
    #[serde(default)]
    pub params: Vec<Value>,
}

/// What a result set should look like.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ResultSetSpec {
    /// Columns that must be there: `"Name"` or `"Name:type"`. Types: int, decimal, float,
    /// bit, string, date, datetime, datetimeoffset, time, guid, binary, xml (SQL names such
    /// as `nvarchar`, `bigint` or `datetime2` work too). Names ignore case.
    pub columns: Vec<String>,
    /// The columns must be exactly these, in this order.
    pub exact_columns: bool,
    pub rows: Option<u64>,
    pub min_rows: Option<u64>,
    pub max_rows: Option<u64>,
    /// Columns that must have no NULLs.
    pub not_null: Vec<String>,
}

// ---------------------------------------------------------------------------------------------
// Durations and tolerances in the file
// ---------------------------------------------------------------------------------------------

/// A duration written as `"500ms"`, `"30s"`, `"15m"`, `"2h"`, `"1d"`, `"1h30m"` or a number
/// of seconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Value", into = "String")]
pub struct Dur(pub Duration);

impl TryFrom<Value> for Dur {
    type Error = String;
    fn try_from(v: Value) -> std::result::Result<Self, String> {
        match &v {
            Value::Number(n) => n
                .as_f64()
                .filter(|s| s.is_finite() && *s >= 0.0)
                .map(|s| Dur(secs(s)))
                .ok_or_else(|| format!("bad duration {v}")),
            Value::String(s) => parse_duration(s).map(Dur).map_err(|e| e.to_string()),
            _ => Err(format!(
                "bad duration {v}: use \"30s\", \"15m\" or a number of seconds"
            )),
        }
    }
}

impl From<Dur> for String {
    fn from(d: Dur) -> String {
        exact_duration(d.0)
    }
}

/// A duration as [`parse_duration`] reads it back without loss: `1h30m`, `90ms`, `0s`.
pub fn exact_duration(d: Duration) -> String {
    let ms = d.as_millis();
    if !ms.is_multiple_of(1000) {
        return format!("{ms}ms");
    }
    let s = d.as_secs();
    let mut out = String::new();
    for (n, unit) in [
        (s / 86400, "d"),
        ((s % 86400) / 3600, "h"),
        ((s % 3600) / 60, "m"),
        (s % 60, "s"),
    ] {
        if n > 0 {
            out.push_str(&format!("{n}{unit}"));
        }
    }
    if out.is_empty() { "0s".into() } else { out }
}

/// Seconds as a [`Duration`] that never panics: negative and NaN become zero, a number too big
/// for a `Duration` becomes [`Duration::MAX`]. (`Duration::from_secs_f64` panics on all three,
/// and these numbers come from files, options and page text.)
pub fn secs(s: f64) -> Duration {
    Duration::try_from_secs_f64(s.max(0.0)).unwrap_or(Duration::MAX)
}

/// Parse `"500ms"`, `"30s"`, `"15m"`, `"2h"`, `"1d"`, `"1h30m"` or a plain number of seconds.
pub fn parse_duration(s: &str) -> Result<Duration> {
    let t = s.trim().to_ascii_lowercase();
    if t.is_empty() {
        bail!("empty duration");
    }
    if let Ok(n) = t.parse::<f64>() {
        if n.is_finite() && n >= 0.0 {
            return Ok(secs(n));
        }
        bail!("bad duration {s:?}");
    }
    let mut total = 0.0f64;
    let mut rest = t.as_str();
    while !rest.is_empty() {
        let num_len = rest
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .ok_or_else(|| anyhow!("duration {s:?} needs a unit (ms, s, m, h, d)"))?;
        if num_len == 0 {
            bail!("bad duration {s:?}");
        }
        let n: f64 = rest[..num_len]
            .parse()
            .map_err(|_| anyhow!("bad duration {s:?}"))?;
        rest = &rest[num_len..];
        let unit_len = rest
            .find(|c: char| c.is_ascii_digit() || c == '.')
            .unwrap_or(rest.len());
        let secs = match rest[..unit_len].trim() {
            "ms" => 0.001,
            "s" | "sec" | "secs" => 1.0,
            "m" | "min" | "mins" => 60.0,
            "h" | "hr" | "hrs" => 3600.0,
            "d" | "day" | "days" => 86400.0,
            u => bail!("bad duration unit {u:?} in {s:?} (use ms, s, m, h or d)"),
        };
        total += n * secs;
        rest = &rest[unit_len..];
    }
    Ok(secs(total))
}

/// `850ms`, `2.4s`, `15m`, `1h 5m`, `2d 3h`.
pub fn fmt_duration(d: Duration) -> String {
    let ms = d.as_millis();
    if ms < 1000 {
        return format!("{ms}ms");
    }
    if ms < 60_000 {
        let s = d.as_secs_f64();
        return if ms.is_multiple_of(1000) {
            format!("{}s", ms / 1000)
        } else {
            format!("{s:.1}s")
        };
    }
    let s = d.as_secs();
    let (days, h, m, sec) = (s / 86400, (s % 86400) / 3600, (s % 3600) / 60, s % 60);
    let mut parts = Vec::new();
    if days > 0 {
        parts.push(format!("{days}d"));
    }
    if h > 0 {
        parts.push(format!("{h}h"));
    }
    if m > 0 && days == 0 {
        parts.push(format!("{m}m"));
    }
    if sec > 0 && days == 0 && h == 0 {
        parts.push(format!("{sec}s"));
    }
    parts.join(" ")
}

/// Allowed difference in a comparison.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "Value", into = "Value")]
pub enum Tolerance {
    Absolute(f64),
    Percent(f64),
}

impl TryFrom<Value> for Tolerance {
    type Error = String;
    fn try_from(v: Value) -> std::result::Result<Self, String> {
        let t = match &v {
            Value::Number(n) => n.as_f64().map(Tolerance::Absolute),
            Value::String(s) => {
                let s = s.trim();
                match s.strip_suffix('%') {
                    Some(p) => p.trim().parse().ok().map(Tolerance::Percent),
                    None => s.parse().ok().map(Tolerance::Absolute),
                }
            }
            _ => None,
        };
        match t {
            Some(Tolerance::Absolute(x) | Tolerance::Percent(x)) if x.is_finite() && x >= 0.0 => {
                Ok(t.unwrap())
            }
            _ => Err(format!(
                "bad tolerance {v}: use a number (5) or a percentage (\"1%\")"
            )),
        }
    }
}

impl From<Tolerance> for Value {
    fn from(t: Tolerance) -> Value {
        match t {
            Tolerance::Absolute(x) => Value::from(x),
            Tolerance::Percent(x) => Value::from(format!("{x}%")),
        }
    }
}

impl Tolerance {
    fn allowed(self, left: f64) -> f64 {
        match self {
            Tolerance::Absolute(x) => x,
            Tolerance::Percent(p) => left.abs() * p / 100.0,
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Loading and validation
// ---------------------------------------------------------------------------------------------

impl DbChecks {
    /// Read and validate a checks file.
    pub fn load(path: &Path) -> Result<Self> {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        Self::from_json(&text).with_context(|| format!("in {}", path.display()))
    }

    /// Parse and validate a checks file's text.
    pub fn from_json(text: &str) -> Result<Self> {
        let spec: DbChecks = serde_json::from_str(text).context("parsing the checks file")?;
        spec.validate()?;
        Ok(spec)
    }

    /// The checks whose name matches `pattern`, for running a subset.
    pub fn filtered(&self, pattern: &regex::Regex) -> DbChecks {
        DbChecks {
            checks: self
                .checks
                .iter()
                .filter(|c| pattern.is_match(c.name()))
                .cloned()
                .collect(),
            ..self.clone()
        }
    }

    /// Refuse stored procedures that `allowed` does not name, and any that would run outside the
    /// rolled-back transaction. For callers whose checks come from somebody they do not trust to
    /// choose (pneumatic-mcp: an agent writes the checks, `allow_procs` included, so the list has
    /// to come from the person who started the server).
    pub fn restrict_procs(&self, allowed: &[String]) -> Result<()> {
        let mut keys = BTreeSet::new();
        for p in allowed {
            keys.insert(proc_key(&parse_proc_name(p)?));
        }
        for c in &self.checks {
            let Check::Proc(p) = c else { continue };
            if !keys.contains(&proc_key(&parse_proc_name(&p.proc)?)) {
                bail!(
                    "check {:?}: procedure {} was not allowed when the server started",
                    p.name,
                    p.proc
                );
            }
            if p.transaction.unwrap_or(self.defaults.transaction) == TxMode::None {
                bail!(
                    "check {:?}: \"transaction\": \"none\" is not accepted here; procedures run in \
                     a transaction that is rolled back",
                    p.name
                );
            }
        }
        Ok(())
    }

    /// Environment variable behind a connection name.
    pub fn connection_env(&self, name: &str) -> Option<&str> {
        match self.connections.get(name) {
            Some(v) => Some(v.as_str()),
            None if name == DEFAULT_CONNECTION => Some(DEFAULT_ENV),
            None => None,
        }
    }

    /// Check the whole file before anything runs: unique names, known connections,
    /// environment variable names (not connection strings), allowlisted and well-formed
    /// procedure names, parameter names and values, read-only SQL, sensible limits.
    pub fn validate(&self) -> Result<()> {
        for (name, env) in &self.connections {
            if !is_identifier(name) {
                bail!("connection name {name:?}: use letters, digits and _");
            }
            if env.contains('=') || env.contains(';') {
                bail!(
                    "connection {name:?}: give the name of an environment variable that holds \
                     the connection string, not the connection string itself"
                );
            }
            if !is_identifier(env) {
                bail!("connection {name:?}: {env:?} is not an environment variable name");
            }
        }
        let mut allowed = BTreeSet::new();
        for p in &self.allow_procs {
            let parts = parse_proc_name(p).with_context(|| format!("allow_procs: {p:?}"))?;
            allowed.insert(proc_key(&parts));
        }
        if self.defaults.timeout.0.is_zero() {
            bail!("defaults.timeout must be more than 0");
        }

        let mut names = BTreeSet::new();
        for c in &self.checks {
            let n = c.name().trim();
            if n.is_empty() {
                bail!("every check needs a name");
            }
            if !names.insert(n.to_ascii_lowercase()) {
                bail!("two checks are named {n:?}; names must be unique");
            }
            let ctx = || format!("check {n:?}");
            if c.timeout().is_some_and(|t| t.0.is_zero()) {
                bail!("{}: timeout must be more than 0", ctx());
            }
            let uses_connection = |conn: &Option<String>| -> Result<()> {
                let conn = conn.as_deref().unwrap_or(DEFAULT_CONNECTION);
                if self.connection_env(conn).is_none() {
                    bail!(
                        "{}: unknown connection {conn:?} (add it under \"connections\")",
                        ctx()
                    );
                }
                Ok(())
            };
            match c {
                Check::Proc(p) => {
                    uses_connection(&p.connection)?;
                    let parts = parse_proc_name(&p.proc).with_context(ctx)?;
                    if !allowed.contains(&proc_key(&parts)) {
                        bail!(
                            "{}: procedure {} is not in allow_procs; add it there to let checks \
                             run it",
                            ctx(),
                            p.proc
                        );
                    }
                    for (k, v) in &p.params {
                        param_name(k).with_context(ctx)?;
                        check_param_value(v).with_context(|| format!("{}: @{k}", ctx()))?;
                    }
                    for (i, rs) in p.result_sets.iter().enumerate() {
                        validate_result_set(rs)
                            .with_context(|| format!("{}: result set {}", ctx(), i + 1))?;
                    }
                }
                Check::Query(q) => {
                    uses_connection(&q.connection)?;
                    validate_select(&q.sql, &q.params).with_context(ctx)?;
                    validate_result_set(&q.result).with_context(ctx)?;
                }
                Check::Freshness(f) => {
                    uses_connection(&f.connection)?;
                    validate_select(&f.sql, &f.params).with_context(ctx)?;
                    if f.max_age.0.is_zero() {
                        bail!("{}: max_age must be more than 0", ctx());
                    }
                }
                Check::Compare(cmp) => {
                    for (label, side) in [("left", &cmp.left), ("right", &cmp.right)] {
                        uses_connection(&side.connection)?;
                        validate_select(&side.sql, &side.params)
                            .with_context(|| format!("{}: {label}", ctx()))?;
                    }
                }
            }
        }
        Ok(())
    }
}

fn validate_select(sql: &str, params: &[Value]) -> Result<()> {
    crate::sql::check_read_only(sql)?;
    for (i, v) in params.iter().enumerate() {
        check_param_value(v).with_context(|| format!("@P{}", i + 1))?;
    }
    Ok(())
}

fn validate_result_set(rs: &ResultSetSpec) -> Result<()> {
    for c in &rs.columns {
        let (name, ty) = split_column_spec(c);
        if name.is_empty() {
            bail!("empty column name in {c:?}");
        }
        if let Some(t) = ty
            && type_family(t).is_none()
        {
            bail!(
                "column {c:?}: unknown type {t:?} (int, decimal, float, bit, string, date, \
                 datetime, datetimeoffset, time, guid, binary, xml)"
            );
        }
    }
    if let (Some(lo), Some(hi)) = (rs.min_rows, rs.max_rows)
        && lo > hi
    {
        bail!("min_rows {lo} is more than max_rows {hi}");
    }
    Ok(())
}

fn check_param_value(v: &Value) -> Result<()> {
    match v {
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => Ok(()),
        _ => bail!("parameter values must be a string, number, true/false or null"),
    }
}

fn is_identifier(s: &str) -> bool {
    let mut ch = s.chars();
    matches!(ch.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && ch.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// `@Name` or `Name` -> `Name`, refusing anything that is not a plain identifier.
pub fn param_name(s: &str) -> Result<&str> {
    let n = s.strip_prefix('@').unwrap_or(s);
    if !is_identifier(n) || n.len() > 128 {
        bail!("bad parameter name {s:?}: use letters, digits and _");
    }
    Ok(n)
}

/// Split `db.schema.name`, `schema.name` or `name` (each part bare or in `[brackets]`) into
/// its parts.
pub fn parse_proc_name(s: &str) -> Result<Vec<String>> {
    let s = s.trim();
    let mut parts = Vec::new();
    let mut rest = s;
    loop {
        let (part, after) = if let Some(r) = rest.strip_prefix('[') {
            let end = r
                .find(']')
                .ok_or_else(|| anyhow!("unclosed [ in procedure name {s:?}"))?;
            let p = &r[..end];
            if p.is_empty() || p.chars().any(|c| c.is_control()) {
                bail!("bad part [{p}] in procedure name {s:?}");
            }
            (p.to_string(), &r[end + 1..])
        } else {
            let end = rest.find('.').unwrap_or(rest.len());
            let p = &rest[..end];
            let mut ch = p.chars();
            let ok = matches!(ch.next(), Some(c) if c.is_ascii_alphabetic() || c == '_' || c == '#')
                && ch.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '$' | '#' | '@'));
            if !ok {
                bail!(
                    "bad procedure name {s:?}: use schema.name with letters, digits and _ (or \
                     [brackets])"
                );
            }
            (p.to_string(), &rest[end..])
        };
        if part.len() > 128 {
            bail!("procedure name part too long in {s:?}");
        }
        parts.push(part);
        if after.is_empty() {
            break;
        }
        rest = after
            .strip_prefix('.')
            .ok_or_else(|| anyhow!("bad procedure name {s:?}"))?;
    }
    if parts.len() > 3 {
        bail!("procedure name {s:?} has more than three parts (database.schema.name)");
    }
    if parts.len() == 1 {
        parts.insert(0, "dbo".into());
    }
    Ok(parts)
}

/// `[schema].[name]`, safe to put in SQL text.
pub fn quote_proc(parts: &[String]) -> String {
    parts
        .iter()
        .map(|p| format!("[{}]", p.replace(']', "]]")))
        .collect::<Vec<_>>()
        .join(".")
}

fn proc_key(parts: &[String]) -> String {
    parts.join(".").to_lowercase()
}

/// The batch that runs a procedure: lock timeout, optional rolled-back transaction, named
/// parameters bound as `@P1`, `@P2`... in `param_names` order, and the return status as a
/// last one-row result set.
pub fn proc_batch(
    proc_parts: &[String],
    param_names: &[&str],
    tx: TxMode,
    lock_timeout: Duration,
) -> String {
    let args = param_names
        .iter()
        .enumerate()
        .map(|(i, n)| format!("@{n} = @P{}", i + 1))
        .collect::<Vec<_>>()
        .join(", ");
    let exec = if args.is_empty() {
        format!("EXEC @pneumatic_rc = {};", quote_proc(proc_parts))
    } else {
        format!("EXEC @pneumatic_rc = {} {args};", quote_proc(proc_parts))
    };
    let mut sql = format!(
        "SET NOCOUNT ON;\nSET LOCK_TIMEOUT {};\n",
        lock_timeout.as_millis().min(i32::MAX as u128)
    );
    if tx == TxMode::Rollback {
        sql.push_str("BEGIN TRANSACTION;\n");
    }
    sql.push_str("DECLARE @pneumatic_rc int;\n");
    sql.push_str(&exec);
    sql.push('\n');
    if tx == TxMode::Rollback {
        sql.push_str("IF @@TRANCOUNT > 0 ROLLBACK TRANSACTION;\n");
    }
    sql.push_str(&format!(
        "SELECT @pneumatic_rc AS [{RETURN_STATUS_COLUMN}];"
    ));
    sql
}

fn split_column_spec(s: &str) -> (&str, Option<&str>) {
    match s.rsplit_once(':') {
        Some((n, t)) => (n.trim(), Some(t.trim())),
        None => (s.trim(), None),
    }
}

/// The type family a spec type or SQL type name belongs to.
pub fn type_family(t: &str) -> Option<&'static str> {
    Some(match t.trim().to_ascii_lowercase().as_str() {
        "int" | "integer" | "bigint" | "smallint" | "tinyint" => "int",
        "decimal" | "numeric" | "money" | "smallmoney" => "decimal",
        "float" | "real" | "double" => "float",
        "bit" | "bool" | "boolean" => "bit",
        "string" | "text" | "ntext" | "varchar" | "nvarchar" | "char" | "nchar" => "string",
        "date" => "date",
        "datetime" | "datetime2" | "smalldatetime" => "datetime",
        "datetimeoffset" => "datetimeoffset",
        "time" => "time",
        "guid" | "uniqueidentifier" => "guid",
        "binary" | "varbinary" | "image" => "binary",
        "xml" => "xml",
        _ => return None,
    })
}

// ---------------------------------------------------------------------------------------------
// What came back, and the verdict
// ---------------------------------------------------------------------------------------------

/// One result set as seen: column names and type families, row and NULL counts. The first
/// row's values are kept for scalar checks but never reported.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ResultSetObs {
    pub columns: Vec<ColumnObs>,
    pub rows: u64,
    /// NULL count per column, same order as `columns`.
    pub nulls: Vec<u64>,
    #[serde(skip)]
    pub first_row: Option<Vec<Value>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ColumnObs {
    pub name: String,
    /// Type family (`int`, `string`, `datetime`...), see [`type_family`].
    #[serde(rename = "type")]
    pub ty: String,
}

impl ResultSetObs {
    fn first_value(&self) -> Option<&Value> {
        self.first_row.as_ref().and_then(|r| r.first())
    }
    fn column_index(&self, name: &str) -> Option<usize> {
        self.columns
            .iter()
            .position(|c| c.name.eq_ignore_ascii_case(name))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    /// Ran and met every expectation.
    Pass,
    /// Ran, and something was not as expected.
    Fail,
    /// Could not run: no connection, an SQL error, a timeout.
    Error,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Status::Pass => "PASS",
            Status::Fail => "FAIL",
            Status::Error => "ERROR",
        }
    }
}

/// The verdict for one check. `value` is the number worth graphing: rows in the first result
/// set (`proc`, `query`), age in seconds (`freshness`) or right minus left (`compare`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckResult {
    pub name: String,
    pub kind: String,
    pub status: Status,
    pub elapsed_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    /// One line.
    pub message: String,
    /// Every unmet expectation, one per line.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub problems: Vec<String>,
}

impl CheckResult {
    pub fn passed(&self) -> bool {
        self.status == Status::Pass
    }

    /// A check that could not run.
    pub fn error(check: &Check, elapsed: Duration, err: &anyhow::Error) -> Self {
        Self {
            name: check.name().into(),
            kind: check.kind().into(),
            status: Status::Error,
            elapsed_ms: elapsed.as_millis() as u64,
            value: None,
            unit: None,
            message: error_hint(&crate::sql::without_values(&format!("{err:#}"))),
            problems: Vec::new(),
        }
    }

    fn verdict(
        check: &Check,
        elapsed: Duration,
        value: Option<(f64, &str)>,
        ok_message: String,
        problems: Vec<String>,
    ) -> Self {
        let status = if problems.is_empty() {
            Status::Pass
        } else {
            Status::Fail
        };
        let message = match problems.as_slice() {
            [] => ok_message,
            [one] => one.clone(),
            [first, rest @ ..] => format!("{first} (and {} more)", rest.len()),
        };
        Self {
            name: check.name().into(),
            kind: check.kind().into(),
            status,
            elapsed_ms: elapsed.as_millis() as u64,
            value: value.map(|v| v.0),
            unit: value.map(|v| v.1.to_string()),
            message,
            problems,
        }
    }
}

/// SQL Server's messages for the cases a checks file can fix, with a hint.
fn error_hint(msg: &str) -> String {
    if msg.contains("Transaction count after EXECUTE") {
        format!(
            "{msg} (the procedure commits or rolls back on its own, which ends the check's \
             transaction; if it only reads, set \"transaction\": \"none\")"
        )
    } else if msg.contains("Lock request time out") {
        format!("{msg} (waited longer than lock_timeout for a lock held by someone else)")
    } else {
        msg.to_string()
    }
}

/// Compare a result set with its spec; push one line per problem.
pub fn check_result_set(
    label: &str,
    spec: &ResultSetSpec,
    obs: &ResultSetObs,
    out: &mut Vec<String>,
) {
    let have: Vec<String> = obs
        .columns
        .iter()
        .map(|c| format!("{}:{}", c.name, c.ty))
        .collect();
    for want in &spec.columns {
        let (name, ty) = split_column_spec(want);
        match obs.column_index(name) {
            None => out.push(format!(
                "{label}: missing column {name} (has {})",
                if have.is_empty() {
                    "no columns".into()
                } else {
                    have.join(", ")
                }
            )),
            Some(i) => {
                let got = &obs.columns[i].ty;
                if let Some(t) = ty.and_then(type_family)
                    && got != t
                {
                    out.push(format!("{label}: column {name} is {got}, expected {t}"));
                }
            }
        }
    }
    if spec.exact_columns {
        let want: Vec<String> = spec
            .columns
            .iter()
            .map(|c| split_column_spec(c).0.to_ascii_lowercase())
            .collect();
        let got: Vec<String> = obs
            .columns
            .iter()
            .map(|c| c.name.to_ascii_lowercase())
            .collect();
        if want != got {
            out.push(format!(
                "{label}: columns are [{}], expected exactly [{}]",
                obs.columns
                    .iter()
                    .map(|c| c.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", "),
                spec.columns
                    .iter()
                    .map(|c| split_column_spec(c).0)
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    }
    let n = obs.rows;
    if let Some(r) = spec.rows
        && n != r
    {
        out.push(format!("{label}: {n} row(s), expected {r}"));
    }
    if let Some(lo) = spec.min_rows
        && n < lo
    {
        out.push(format!("{label}: {n} row(s), expected at least {lo}"));
    }
    if let Some(hi) = spec.max_rows
        && n > hi
    {
        out.push(format!("{label}: {n} row(s), expected at most {hi}"));
    }
    for col in &spec.not_null {
        match obs.column_index(col) {
            None => out.push(format!(
                "{label}: not_null column {col} is not in the result"
            )),
            Some(i) => {
                let nulls = obs.nulls.get(i).copied().unwrap_or(0);
                if nulls > 0 {
                    out.push(format!(
                        "{label}: column {col} has {nulls} NULL(s) in {n} row(s)"
                    ));
                }
            }
        }
    }
}

fn time_limit(max: Option<Dur>, elapsed: Duration, out: &mut Vec<String>) {
    if let Some(m) = max
        && elapsed > m.0
    {
        out.push(format!(
            "took {}, limit {}",
            fmt_duration(elapsed),
            fmt_duration(m.0)
        ));
    }
}

/// What a procedure run produced. `result_sets` excludes the return-status set.
#[derive(Debug, Clone, Default)]
pub struct ProcObs {
    pub result_sets: Vec<ResultSetObs>,
    pub return_status: Option<i64>,
    pub elapsed: Duration,
}

impl ProcObs {
    /// Split the return-status result set (the last one) off the raw result sets.
    pub fn from_raw(mut sets: Vec<ResultSetObs>, elapsed: Duration) -> Self {
        let return_status = sets
            .pop_if(|s| {
                s.columns.len() == 1 && s.columns[0].name.eq_ignore_ascii_case(RETURN_STATUS_COLUMN)
            })
            .and_then(|s| s.first_value().and_then(Value::as_i64));
        Self {
            result_sets: sets,
            return_status,
            elapsed,
        }
    }
}

pub fn evaluate_proc(check: &Check, p: &ProcCheck, obs: &ProcObs) -> CheckResult {
    let mut problems = Vec::new();
    if let Some(want) = p.return_status {
        match obs.return_status {
            Some(got) if got == want => {}
            Some(got) => problems.push(format!("returned {got}, expected {want}")),
            None => problems.push(format!("no return status, expected {want}")),
        }
    }
    let n = obs.result_sets.len();
    if let Some(want) = p.result_set_count
        && n != want
    {
        problems.push(format!("{n} result set(s), expected {want}"));
    }
    for (i, spec) in p.result_sets.iter().enumerate() {
        let label = format!("result set {}", i + 1);
        match obs.result_sets.get(i) {
            Some(rs) => check_result_set(&label, spec, rs, &mut problems),
            None => problems.push(format!("{label} is missing ({n} came back)")),
        }
    }
    time_limit(p.max_time, obs.elapsed, &mut problems);
    let rows = obs.result_sets.first().map(|r| r.rows).unwrap_or(0);
    let ok = format!(
        "{} result set(s), {rows} row(s) in the first, returned {}, {}",
        n,
        obs.return_status
            .map(|r| r.to_string())
            .unwrap_or_else(|| "nothing".into()),
        fmt_duration(obs.elapsed)
    );
    CheckResult::verdict(
        check,
        obs.elapsed,
        Some((rows as f64, "rows")),
        ok,
        problems,
    )
}

pub fn evaluate_query(
    check: &Check,
    q: &QueryCheck,
    sets: &[ResultSetObs],
    elapsed: Duration,
) -> CheckResult {
    let mut problems = Vec::new();
    let empty = ResultSetObs::default();
    let rs = sets.first().unwrap_or(&empty);
    check_result_set("result", &q.result, rs, &mut problems);
    time_limit(q.max_time, elapsed, &mut problems);
    let ok = format!("{} row(s), {}", rs.rows, fmt_duration(elapsed));
    CheckResult::verdict(check, elapsed, Some((rs.rows as f64, "rows")), ok, problems)
}

/// The database server's clocks at the time of a freshness check, as text from
/// `SYSUTCDATETIME()` and `SYSDATETIME()`.
#[derive(Debug, Clone)]
pub struct DbNow {
    pub utc: String,
    pub server: String,
}

pub fn evaluate_freshness(
    check: &Check,
    f: &FreshnessCheck,
    value: Option<&Value>,
    now: &DbNow,
    elapsed: Duration,
) -> CheckResult {
    let fail = |msg: String| CheckResult::verdict(check, elapsed, None, String::new(), vec![msg]);
    let text = match value {
        None => return fail("the query returned no rows".into()),
        Some(Value::Null) => {
            return fail("the query returned NULL: nothing has been recorded yet".into());
        }
        Some(Value::String(s)) => s.clone(),
        Some(_) => return fail("expected a date or time (the value is not shown)".into()),
    };
    let Some(ts) = parse_timestamp(&text) else {
        return fail("the value is not a date or time (it is not shown)".into());
    };
    let parse_now = |s: &str| {
        parse_timestamp(s)
            .map(|t| t.wall)
            .ok_or_else(|| format!("could not read the server clock {s:?}"))
    };
    let (value_secs, now_secs) = match (ts.offset, f.timezone) {
        // An offset pins the instant: compare in UTC.
        (Some(off), _) => (ts.wall - off as f64, parse_now(&now.utc)),
        (None, TimeZone::Utc) => (ts.wall, parse_now(&now.utc)),
        (None, TimeZone::Server) => (ts.wall, parse_now(&now.server)),
    };
    let now_secs = match now_secs {
        Ok(n) => n,
        Err(e) => return fail(e),
    };
    let age = now_secs - value_secs;
    let limit = f.max_age.0;
    let mut problems = Vec::new();
    if age < -60.0 {
        let hint = if ts.offset.is_none() && f.timezone == TimeZone::Utc {
            "; if the column holds the server's local time, set \"timezone\": \"server\""
        } else {
            ""
        };
        problems.push(format!(
            "last update {text} is {} in the future{hint}",
            fmt_duration(Duration::from_secs_f64(-age))
        ));
    } else if age > limit.as_secs_f64() {
        problems.push(format!(
            "last update {text} is {} old, limit {}",
            fmt_duration(Duration::from_secs_f64(age)),
            fmt_duration(limit)
        ));
    }
    let age = age.max(0.0);
    let ok = format!(
        "last update {text}, {} ago (limit {})",
        fmt_duration(Duration::from_secs_f64(age)),
        fmt_duration(limit)
    );
    CheckResult::verdict(check, elapsed, Some((age.round(), "s")), ok, problems)
}

pub fn evaluate_compare(
    check: &Check,
    c: &CompareCheck,
    left: Option<&Value>,
    right: Option<&Value>,
    elapsed: Duration,
) -> CheckResult {
    let fail = |msg: String| CheckResult::verdict(check, elapsed, None, String::new(), vec![msg]);
    let (l, r) = match (left, right) {
        (None | Some(Value::Null), _) => return fail("left returned no value".into()),
        (_, None | Some(Value::Null)) => return fail("right returned no value".into()),
        (Some(l), Some(r)) => (l, r),
    };
    match (as_number(l), as_number(r)) {
        (Some(a), Some(b)) => {
            let diff = b - a;
            let tol = c.tolerance.unwrap_or(Tolerance::Absolute(0.0));
            let allowed = tol.allowed(a);
            let tol_text = match tol {
                Tolerance::Absolute(x) => fmt_num(x),
                Tolerance::Percent(p) => format!("{}% = {}", fmt_num(p), fmt_num(allowed)),
            };
            let mut problems = Vec::new();
            if diff.abs() > allowed + 1e-9 {
                problems.push(format!(
                    "left {} and right {} differ by {}, allowed {tol_text}",
                    fmt_num(a),
                    fmt_num(b),
                    fmt_num(diff)
                ));
            }
            let ok = format!(
                "left {} and right {} (difference {}, allowed {tol_text})",
                fmt_num(a),
                fmt_num(b),
                fmt_num(diff)
            );
            CheckResult::verdict(check, elapsed, Some((diff, "")), ok, problems)
        }
        _ => {
            // Text may be personal data: say whether it matches, never what it is.
            let same = crate::sql::json_text(l).trim() == crate::sql::json_text(r).trim();
            let problems = if same {
                vec![]
            } else {
                vec!["left and right values differ (text values are not shown)".into()]
            };
            CheckResult::verdict(
                check,
                elapsed,
                None,
                "left and right are equal".into(),
                problems,
            )
        }
    }
}

fn as_number(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        Value::String(s) => s.trim().parse::<f64>().ok().filter(|x| x.is_finite()),
        _ => None,
    }
}

fn fmt_num(x: f64) -> String {
    if x.fract() == 0.0 && x.abs() < 1e15 {
        format!("{}", x as i64)
    } else {
        let s = format!("{x:.4}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

// ---------------------------------------------------------------------------------------------
// Timestamps
// ---------------------------------------------------------------------------------------------

/// A timestamp as read: wall-clock seconds since 1970-01-01 (in its own zone) and, when the
/// text carried one, its UTC offset in seconds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Timestamp {
    pub wall: f64,
    pub offset: Option<i64>,
}

/// Read `2026-12-15`, `2026-12-15 10:30`, `2026-12-15 10:30:05.1234567`,
/// `2026-12-15T10:30:05Z` or `2026-12-15T10:30:05+02:00` (what SQL Server's date and time
/// types look like as text).
pub fn parse_timestamp(s: &str) -> Option<Timestamp> {
    let s = s.trim();
    let num = |t: &str| -> Option<i64> {
        if t.is_empty() || !t.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        t.parse().ok()
    };
    let (date, rest) = (s.get(..10)?, s.get(10..)?);
    let mut dp = date.split('-');
    let (y, m, d) = (num(dp.next()?)?, num(dp.next()?)?, num(dp.next()?)?);
    if dp.next().is_some() || !(1..=12).contains(&m) || !(1..=days_in_month(y, m)).contains(&d) {
        return None;
    }
    let mut secs = days_from_civil(y, m, d) as f64 * 86400.0;
    let mut offset = None;
    let rest = rest.trim_start_matches(['T', ' ']);
    if !rest.is_empty() {
        // split off a zone: Z, +HH:MM or -HH:MM
        let (time, zone) = if let Some(t) = rest.strip_suffix('Z') {
            (t, Some(0))
        } else if let Some(i) = rest.rfind(['+', '-']) {
            let z = &rest[i..];
            let sign = if z.starts_with('-') { -1 } else { 1 };
            let mut zp = z[1..].split(':');
            let (zh, zm) = (num(zp.next()?)?, num(zp.next().unwrap_or("0"))?);
            if zh > 14 || zm > 59 {
                return None;
            }
            (&rest[..i], Some(sign * (zh * 3600 + zm * 60)))
        } else {
            (rest, None)
        };
        let time = time.trim();
        let mut tp = time.split(':');
        let h = num(tp.next()?)?;
        let mi = num(tp.next()?)?;
        let sec: f64 = match tp.next() {
            None => 0.0,
            Some(x) => {
                let (whole, frac) = x.split_once('.').unwrap_or((x, ""));
                let w = num(whole)? as f64;
                if !frac.is_empty() && !frac.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                w + format!("0.{}", if frac.is_empty() { "0" } else { frac })
                    .parse::<f64>()
                    .ok()?
            }
        };
        if tp.next().is_some() || h > 23 || mi > 59 || sec >= 61.0 {
            return None;
        }
        secs += (h * 3600 + mi * 60) as f64 + sec;
        offset = zone;
    }
    Some(Timestamp { wall: secs, offset })
}

fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        _ => 28,
    }
}

/// Days since 1970-01-01 (proleptic Gregorian).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

// ---------------------------------------------------------------------------------------------
// Report
// ---------------------------------------------------------------------------------------------

/// Results of a run, in the order the checks were written.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DbReport {
    pub results: Vec<CheckResult>,
}

impl DbReport {
    pub fn passed(&self) -> bool {
        self.results.iter().all(CheckResult::passed)
    }

    pub fn count(&self, s: Status) -> usize {
        self.results.iter().filter(|r| r.status == s).count()
    }

    /// 0 when every check passed, 1 when any failed, 2 when any could not run.
    pub fn exit_code(&self) -> i32 {
        if self.count(Status::Error) > 0 {
            2
        } else if self.count(Status::Fail) > 0 {
            1
        } else {
            0
        }
    }

    pub fn summary(&self) -> String {
        format!(
            "{} check(s): {} passed, {} failed, {} could not run",
            self.results.len(),
            self.count(Status::Pass),
            self.count(Status::Fail),
            self.count(Status::Error)
        )
    }

    /// A Markdown table, then every problem of the checks that did not pass.
    pub fn to_markdown(&self) -> String {
        let mut s = format!(
            "{}\n\n| Status | Check | Kind | Time | Result |\n|---|---|---|---|---|\n",
            self.summary()
        );
        for r in &self.results {
            s.push_str(&format!(
                "| {} | {} | {} | {} | {} |\n",
                r.status.label(),
                md_cell(&r.name),
                r.kind,
                fmt_duration(Duration::from_millis(r.elapsed_ms)),
                md_cell(&r.message)
            ));
        }
        let failing: Vec<_> = self
            .results
            .iter()
            .filter(|r| r.problems.len() > 1)
            .collect();
        if !failing.is_empty() {
            s.push('\n');
            for r in failing {
                s.push_str(&format!("**{}**\n", md_cell(&r.name)));
                for p in &r.problems {
                    s.push_str(&format!("- {p}\n"));
                }
            }
        }
        s
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default()
    }

    /// Fail with the summary and every problem when a check did not pass.
    pub fn assert_passed(&self) -> Result<()> {
        if self.passed() {
            return Ok(());
        }
        let lines: Vec<String> = self
            .results
            .iter()
            .filter(|r| !r.passed())
            .map(|r| format!("{} {}: {}", r.status.label(), r.name, r.message))
            .collect();
        bail!("{}\n{}", self.summary(), lines.join("\n"))
    }

    /// Add each check as a test case, for the JUnit and HTML reports in [`crate::report`].
    pub fn add_to(&self, run: &mut crate::report::TestRun, classname: &str) {
        use crate::report::TestResult;
        for r in &self.results {
            let secs = r.elapsed_ms as f64 / 1000.0;
            let t = match r.status {
                Status::Pass => TestResult::passed(&r.name, secs),
                Status::Fail => TestResult::failed(&r.name, secs, &r.message),
                Status::Error => TestResult::error(&r.name, secs, &r.message),
            };
            let t = if r.problems.len() > 1 {
                t.with_details(&r.problems.join("\n"))
            } else {
                t
            };
            run.add(t.with_classname(classname));
        }
    }
}

fn md_cell(s: &str) -> String {
    s.replace('|', "\\|").replace('\n', " ")
}

// ---------------------------------------------------------------------------------------------
// Running (feature mssql)
// ---------------------------------------------------------------------------------------------

/// Run every check, connection strings from the environment variables the file names.
#[cfg(feature = "mssql")]
pub async fn run(spec: &DbChecks) -> DbReport {
    run_with(spec, |name| {
        let var = spec
            .connection_env(name)
            .ok_or_else(|| anyhow!("unknown connection {name:?}"))?;
        match std::env::var(var) {
            Ok(v) if !v.trim().is_empty() => Ok(v),
            _ => bail!("{var} is not set (connection {name:?})"),
        }
    })
    .await
}

/// Run every check, one after another, getting each connection string from `resolve`
/// (connection name -> connection string). Connections are opened on first use and reused;
/// one that fails or times out is dropped, which also rolls back anything it left open.
#[cfg(feature = "mssql")]
pub async fn run_with(
    spec: &DbChecks,
    resolve: impl Fn(&str) -> Result<String> + Send + Sync,
) -> DbReport {
    let mut pool = exec::Pool::new(&resolve);
    let mut report = DbReport::default();
    for check in &spec.checks {
        let timeout = check.timeout().unwrap_or(spec.defaults.timeout).0;
        let start = std::time::Instant::now();
        let res = tokio::time::timeout(timeout, exec::run_one(&mut pool, spec, check)).await;
        let result = match res {
            Ok(Ok(r)) => r,
            Ok(Err(e)) => {
                pool.drop_all();
                CheckResult::error(check, start.elapsed(), &e)
            }
            Err(_) => {
                pool.drop_all();
                CheckResult::error(
                    check,
                    start.elapsed(),
                    &anyhow!("timed out after {}", fmt_duration(timeout)),
                )
            }
        };
        tracing::info!(check = %result.name, status = result.status.label(), "{}", result.message);
        report.results.push(result);
    }
    report
}

#[cfg(feature = "mssql")]
mod exec {
    use super::*;
    use crate::sql::Sql;
    use futures::TryStreamExt;
    use std::collections::HashMap;
    use std::time::Instant;
    use tiberius::{ColumnType, Query, QueryItem};

    pub(super) struct Pool<'a> {
        resolve: &'a (dyn Fn(&str) -> Result<String> + Send + Sync),
        open: HashMap<String, Sql>,
    }

    impl<'a> Pool<'a> {
        pub(super) fn new(resolve: &'a (dyn Fn(&str) -> Result<String> + Send + Sync)) -> Self {
            Self {
                resolve,
                open: HashMap::new(),
            }
        }

        async fn get(&mut self, name: Option<&str>) -> Result<&mut Sql> {
            let name = name.unwrap_or(DEFAULT_CONNECTION).to_string();
            if !self.open.contains_key(&name) {
                let conn = (self.resolve)(&name)?;
                let sql = Sql::connect(&conn)
                    .await
                    .with_context(|| format!("connecting ({name})"))?;
                self.open.insert(name.clone(), sql);
            }
            Ok(self.open.get_mut(&name).expect("just inserted"))
        }

        /// After an error or timeout a connection may be mid-batch or hold a transaction:
        /// close them all and start fresh on the next check.
        pub(super) fn drop_all(&mut self) {
            self.open.clear();
        }
    }

    pub(super) async fn run_one(
        pool: &mut Pool<'_>,
        spec: &DbChecks,
        check: &Check,
    ) -> Result<CheckResult> {
        match check {
            Check::Proc(p) => {
                let parts = parse_proc_name(&p.proc)?;
                let names: Vec<&str> = p
                    .params
                    .keys()
                    .map(|k| param_name(k))
                    .collect::<Result<_>>()?;
                let values: Vec<&Value> = p.params.values().collect();
                let tx = p.transaction.unwrap_or(spec.defaults.transaction);
                let batch = proc_batch(&parts, &names, tx, spec.defaults.lock_timeout.0);
                let db = pool.get(p.connection.as_deref()).await?;
                let start = Instant::now();
                let sets = stream(db, &batch, &values).await?;
                let obs = ProcObs::from_raw(sets, start.elapsed());
                Ok(evaluate_proc(check, p, &obs))
            }
            Check::Query(q) => {
                crate::sql::check_read_only(&q.sql)?;
                let db = pool.get(q.connection.as_deref()).await?;
                let start = Instant::now();
                let values: Vec<&Value> = q.params.iter().collect();
                let sets = stream(db, &q.sql, &values).await?;
                Ok(evaluate_query(check, q, &sets, start.elapsed()))
            }
            Check::Freshness(f) => {
                crate::sql::check_read_only(&f.sql)?;
                let db = pool.get(f.connection.as_deref()).await?;
                let start = Instant::now();
                let values: Vec<&Value> = f.params.iter().collect();
                let sets = stream(db, &f.sql, &values).await?;
                let clock = stream(
                    db,
                    "SELECT CONVERT(varchar(33), SYSUTCDATETIME(), 121) AS u, \
                     CONVERT(varchar(33), SYSDATETIME(), 121) AS s",
                    &[],
                )
                .await?;
                let row = clock
                    .first()
                    .and_then(|s| s.first_row.clone())
                    .ok_or_else(|| anyhow!("could not read the server clock"))?;
                let text = |i: usize| row.get(i).map(crate::sql::json_text).unwrap_or_default();
                let now = DbNow {
                    utc: text(0),
                    server: text(1),
                };
                let value = sets.first().and_then(|s| s.first_value());
                Ok(evaluate_freshness(check, f, value, &now, start.elapsed()))
            }
            Check::Compare(c) => {
                let start = Instant::now();
                let mut vals = Vec::new();
                for side in [&c.left, &c.right] {
                    crate::sql::check_read_only(&side.sql)?;
                    let db = pool.get(side.connection.as_deref()).await?;
                    let values: Vec<&Value> = side.params.iter().collect();
                    let sets = stream(db, &side.sql, &values).await?;
                    vals.push(sets.first().and_then(|s| s.first_value()).cloned());
                }
                Ok(evaluate_compare(
                    check,
                    c,
                    vals[0].as_ref(),
                    vals[1].as_ref(),
                    start.elapsed(),
                ))
            }
        }
    }

    /// Run a batch and record every result set's shape and counts (and its first row).
    async fn stream(db: &mut Sql, sql: &str, params: &[&Value]) -> Result<Vec<ResultSetObs>> {
        let mut q = Query::new(sql.to_string());
        for v in params {
            match v {
                Value::Null => q.bind(Option::<String>::None),
                Value::Bool(b) => q.bind(*b),
                Value::Number(n) => match n.as_i64() {
                    Some(i) => q.bind(i),
                    None => q.bind(n.as_f64().ok_or_else(|| anyhow!("bad number {n}"))?),
                },
                Value::String(s) => q.bind(s.clone()),
                other => bail!("unsupported parameter value {other}"),
            }
        }
        let mut st = q.query(db.client()).await?;
        let mut sets: Vec<ResultSetObs> = Vec::new();
        while let Some(item) = st.try_next().await? {
            match item {
                QueryItem::Metadata(m) => {
                    let columns: Vec<ColumnObs> = m
                        .columns()
                        .iter()
                        .map(|c| ColumnObs {
                            name: c.name().to_string(),
                            ty: family_of(c.column_type()).to_string(),
                        })
                        .collect();
                    let n = columns.len();
                    sets.push(ResultSetObs {
                        columns,
                        rows: 0,
                        nulls: vec![0; n],
                        first_row: None,
                    });
                }
                QueryItem::Row(row) => {
                    if sets.is_empty() {
                        sets.push(ResultSetObs::default());
                    }
                    let set = sets.last_mut().expect("not empty");
                    set.rows += 1;
                    let keep = set.first_row.is_none();
                    let mut first = Vec::new();
                    for (i, (_, data)) in row.cells().enumerate() {
                        let v = crate::sql::column_to_json(data);
                        if v.is_null()
                            && let Some(n) = set.nulls.get_mut(i)
                        {
                            *n += 1;
                        }
                        if keep {
                            first.push(v);
                        }
                    }
                    if keep {
                        set.first_row = Some(first);
                    }
                }
            }
        }
        Ok(sets)
    }

    fn family_of(t: ColumnType) -> &'static str {
        use ColumnType::*;
        match t {
            Int1 | Int2 | Int4 | Int8 | Intn => "int",
            Decimaln | Numericn | Money | Money4 => "decimal",
            Float4 | Float8 | Floatn => "float",
            Bit | Bitn => "bit",
            BigVarChar | BigChar | NVarchar | NChar | Text | NText => "string",
            Daten => "date",
            Datetime | Datetime4 | Datetimen | Datetime2 => "datetime",
            DatetimeOffsetn => "datetimeoffset",
            Timen => "time",
            Guid => "guid",
            BigVarBin | BigBinary | Image => "binary",
            Xml => "xml",
            Null => "null",
            Udt => "udt",
            SSVariant => "variant",
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Tests (no database needed)
// ---------------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn spec(checks: Value) -> Result<DbChecks> {
        DbChecks::from_json(
            &json!({
                "connections": { "source": "PNEUMATIC_MSSQL_SOURCE" },
                "allow_procs": ["dbo.usp_Census", "[rpt].[usp Summary]", "usp_Bare"],
                "checks": checks
            })
            .to_string(),
        )
    }

    fn rs(cols: &[(&str, &str)], rows: u64, nulls: &[u64]) -> ResultSetObs {
        ResultSetObs {
            columns: cols
                .iter()
                .map(|(n, t)| ColumnObs {
                    name: n.to_string(),
                    ty: t.to_string(),
                })
                .collect(),
            rows,
            nulls: nulls.to_vec(),
            first_row: None,
        }
    }

    #[test]
    fn durations() {
        assert_eq!(parse_duration("30s").unwrap(), Duration::from_secs(30));
        assert_eq!(parse_duration("15m").unwrap(), Duration::from_secs(900));
        assert_eq!(parse_duration("1h30m").unwrap(), Duration::from_secs(5400));
        assert_eq!(parse_duration("500ms").unwrap(), Duration::from_millis(500));
        assert_eq!(parse_duration("2").unwrap(), Duration::from_secs(2));
        assert_eq!(parse_duration(" 1D ").unwrap(), Duration::from_secs(86400));
        assert!(parse_duration("15").is_ok());
        assert!(parse_duration("15x").is_err());
        assert!(parse_duration("m").is_err());
        assert!(parse_duration("-5s").is_err());
        assert_eq!(fmt_duration(Duration::from_millis(850)), "850ms");
        assert_eq!(fmt_duration(Duration::from_millis(2400)), "2.4s");
        assert_eq!(fmt_duration(Duration::from_secs(900)), "15m");
        assert_eq!(fmt_duration(Duration::from_secs(902)), "15m 2s");
        assert_eq!(fmt_duration(Duration::from_secs(3900)), "1h 5m");
        assert_eq!(fmt_duration(Duration::from_secs(3 * 86400 + 7200)), "3d 2h");
        assert_eq!(exact_duration(Duration::from_secs(86400 + 1800)), "1d30m");
        assert_eq!(exact_duration(Duration::from_millis(1500)), "1500ms");
        assert_eq!(exact_duration(Duration::ZERO), "0s");
        for d in ["1d30m", "1500ms", "0s", "2h5s"] {
            let back = parse_duration(&exact_duration(parse_duration(d).unwrap())).unwrap();
            assert_eq!(back, parse_duration(d).unwrap());
        }
    }

    #[test]
    fn proc_names_and_batch() {
        assert_eq!(parse_proc_name("usp_X").unwrap(), ["dbo", "usp_X"]);
        assert_eq!(parse_proc_name("rpt.usp_X").unwrap(), ["rpt", "usp_X"]);
        assert_eq!(parse_proc_name("[rpt].[usp X]").unwrap(), ["rpt", "usp X"]);
        assert_eq!(parse_proc_name("Db.dbo.p").unwrap(), ["Db", "dbo", "p"]);
        for bad in [
            "dbo.p; DROP TABLE x",
            "dbo.p--",
            "a.b.c.d",
            "dbo.[p",
            "",
            "dbo.",
            "1abc",
            "dbo.p'",
        ] {
            assert!(parse_proc_name(bad).is_err(), "{bad:?} should be refused");
        }
        assert_eq!(quote_proc(&["dbo".into(), "a]b".into()]), "[dbo].[a]]b]");

        let sql = proc_batch(
            &["dbo".into(), "usp_Census".into()],
            &["Unit", "AsOf"],
            TxMode::Rollback,
            Duration::from_secs(5),
        );
        assert!(sql.contains("SET LOCK_TIMEOUT 5000;"));
        assert!(sql.contains("BEGIN TRANSACTION;"));
        assert!(sql.contains("EXEC @pneumatic_rc = [dbo].[usp_Census] @Unit = @P1, @AsOf = @P2;"));
        assert!(sql.contains("IF @@TRANCOUNT > 0 ROLLBACK TRANSACTION;"));
        assert!(sql.ends_with("SELECT @pneumatic_rc AS [pneumatic_return_status];"));
        let sql = proc_batch(
            &["dbo".into(), "p".into()],
            &[],
            TxMode::None,
            Duration::ZERO,
        );
        assert!(!sql.contains("TRANSACTION"));
        assert!(sql.contains("EXEC @pneumatic_rc = [dbo].[p];"));
    }

    #[test]
    fn a_caller_cannot_allow_its_own_procedures() {
        let one = |proc: &str, tx: &str| {
            DbChecks::from_json(
                &json!({
                    "allow_procs": [proc],
                    "checks": [{ "kind": "proc", "name": "x", "proc": proc, "transaction": tx }]
                })
                .to_string(),
            )
            .unwrap()
        };
        let allowed = ["dbo.usp_Census".to_string()];
        assert!(
            one("[DBO].[usp_census]", "rollback")
                .restrict_procs(&allowed)
                .is_ok()
        );
        assert!(
            one("sys.sp_executesql", "rollback")
                .restrict_procs(&allowed)
                .is_err()
        );
        assert!(
            one("dbo.usp_Census", "none")
                .restrict_procs(&allowed)
                .is_err()
        );
        assert!(
            one("dbo.usp_Census", "rollback")
                .restrict_procs(&[])
                .is_err()
        );
    }

    #[test]
    fn validation() {
        let ok = spec(json!([
            { "kind": "proc", "name": "a", "proc": "usp_Census", "params": { "@Unit": "ICU", "N": 3, "Flag": true, "X": null } },
            { "kind": "proc", "name": "b", "proc": "rpt.[usp Summary]" },
            { "kind": "proc", "name": "c", "proc": "dbo.usp_Bare" },
            { "kind": "freshness", "name": "d", "sql": "SELECT MAX(t) FROM s", "max_age": "15m", "timezone": "server" },
            { "kind": "compare", "name": "e", "tolerance": "1%",
              "left": { "connection": "source", "sql": "SELECT COUNT(*) FROM a" },
              "right": { "sql": "SELECT COUNT(*) FROM a" } },
            { "kind": "query", "name": "f", "sql": "SELECT 1 AS x", "result": { "rows": 1, "columns": ["x:int"] } }
        ]));
        assert!(ok.is_ok(), "{ok:?}");

        let err = |checks: Value| format!("{:#}", spec(checks).unwrap_err());
        assert!(
            err(json!([{ "kind": "proc", "name": "a", "proc": "dbo.usp_Other" }]))
                .contains("not in allow_procs")
        );
        assert!(
            err(json!([{ "kind": "query", "name": "a", "sql": "DELETE FROM x" }]))
                .contains("SELECT")
        );
        assert!(
            err(json!([{ "kind": "query", "name": "a", "sql": "SELECT 1; SELECT 2" }]))
                .contains("one statement")
        );
        assert!(
            err(json!([{ "kind": "freshness", "name": "a", "sql": "EXEC x", "max_age": "1m" }]))
                .contains("SELECT")
        );
        assert!(
            err(json!([{ "kind": "query", "name": "a", "sql": "SELECT 1", "connection": "nope" }]))
                .contains("unknown connection")
        );
        assert!(err(json!([{ "kind": "proc", "name": "a", "proc": "usp_Census", "params": { "x;y": 1 } }])).contains("parameter name"));
        assert!(err(json!([{ "kind": "proc", "name": "a", "proc": "usp_Census", "params": { "x": [1] } }])).contains("parameter values"));
        assert!(err(json!([{ "kind": "query", "name": "a", "sql": "SELECT 1", "result": { "max_row": 1 } }])).contains("unknown field"));
        assert!(err(json!([{ "kind": "query", "name": "a", "sql": "SELECT 1", "result": { "columns": ["x:widget"] } }])).contains("unknown type"));
        assert!(err(json!([{ "kind": "query", "name": "a", "sql": "SELECT 1", "result": { "min_rows": 5, "max_rows": 1 } }])).contains("min_rows"));
        assert!(err(json!([{ "kind": "query", "name": "a", "sql": "SELECT 1" }, { "kind": "query", "name": "A", "sql": "SELECT 2" }])).contains("unique"));
        assert!(
            err(
                json!([{ "kind": "freshness", "name": "a", "sql": "SELECT 1", "max_age": "soon" }])
            )
            .contains("duration")
        );
        assert!(
            err(json!([{ "kind": "compare", "name": "a", "tolerance": "-1",
            "left": { "sql": "SELECT 1" }, "right": { "sql": "SELECT 1" } }]))
            .contains("tolerance")
        );
        assert!(err(json!([{ "kind": "sproc", "name": "a" }])).contains("unknown variant"));

        let conn_string = DbChecks::from_json(
            r#"{"connections":{"default":"Server=tcp:x;Password=secret"},"checks":[]}"#,
        )
        .unwrap_err();
        assert!(format!("{conn_string:#}").contains("not the connection string itself"));
    }

    #[test]
    fn default_connection() {
        let s = spec(json!([])).unwrap();
        assert_eq!(s.connection_env("default"), Some("PNEUMATIC_MSSQL"));
        assert_eq!(s.connection_env("source"), Some("PNEUMATIC_MSSQL_SOURCE"));
        assert_eq!(s.connection_env("other"), None);
        let s = DbChecks::from_json(r#"{"connections":{"default":"APP_DB"},"checks":[]}"#).unwrap();
        assert_eq!(s.connection_env("default"), Some("APP_DB"));
    }

    #[test]
    fn proc_verdicts() {
        let s = spec(
            json!([{ "kind": "proc", "name": "census", "proc": "usp_Census",
            "return_status": 0, "result_set_count": 1, "max_time": "2s",
            "result_sets": [ { "columns": ["PatientId:int", "unit:string", "AdmitDate:date"],
                               "min_rows": 1, "max_rows": 100, "not_null": ["PatientId"] } ] }]),
        )
        .unwrap();
        let c = &s.checks[0];
        let Check::Proc(p) = c else { unreachable!() };
        let mut ret = rs(&[("pneumatic_return_status", "int")], 1, &[0]);
        ret.first_row = Some(vec![json!(0)]);
        let good = rs(
            &[
                ("PatientId", "int"),
                ("Unit", "string"),
                ("AdmitDate", "date"),
            ],
            12,
            &[0, 0, 0],
        );
        let obs = ProcObs::from_raw(vec![good.clone(), ret.clone()], Duration::from_millis(40));
        assert_eq!(obs.return_status, Some(0));
        let r = evaluate_proc(c, p, &obs);
        assert_eq!(r.status, Status::Pass, "{r:?}");
        assert_eq!(r.value, Some(12.0));

        let mut ret3 = ret.clone();
        ret3.first_row = Some(vec![json!(3)]);
        let bad = rs(&[("PatientId", "string"), ("Unit", "string")], 0, &[0, 0]);
        let obs = ProcObs::from_raw(vec![bad, good, ret3], Duration::from_secs(3));
        let r = evaluate_proc(c, p, &obs);
        assert_eq!(r.status, Status::Fail);
        let all = r.problems.join("\n");
        for want in [
            "returned 3, expected 0",
            "2 result set(s), expected 1",
            "column PatientId is string, expected int",
            "missing column AdmitDate",
            "0 row(s), expected at least 1",
            "took 3s, limit 2s",
        ] {
            assert!(all.contains(want), "missing {want:?} in:\n{all}");
        }

        let nulls = rs(
            &[
                ("PatientId", "int"),
                ("Unit", "string"),
                ("AdmitDate", "date"),
            ],
            5,
            &[2, 0, 0],
        );
        let r = evaluate_proc(c, p, &ProcObs::from_raw(vec![nulls, ret], Duration::ZERO));
        assert!(
            r.problems
                .iter()
                .any(|p| p.contains("PatientId has 2 NULL(s) in 5 row(s)"))
        );

        let r = evaluate_proc(c, p, &ProcObs::from_raw(vec![], Duration::ZERO));
        assert!(
            r.problems
                .iter()
                .any(|p| p.contains("result set 1 is missing"))
        );
        assert!(r.problems.iter().any(|p| p.contains("no return status")));
    }

    #[test]
    fn exact_columns_and_query() {
        let s = spec(json!([{ "kind": "query", "name": "q", "sql": "SELECT a, b FROM t",
            "max_time": "1s", "result": { "columns": ["A", "B"], "exact_columns": true, "rows": 2 } }]))
        .unwrap();
        let c = &s.checks[0];
        let Check::Query(q) = c else { unreachable!() };
        let r = evaluate_query(
            c,
            q,
            &[rs(&[("a", "int"), ("b", "int")], 2, &[0, 0])],
            Duration::ZERO,
        );
        assert!(r.passed(), "{r:?}");
        let r = evaluate_query(
            c,
            q,
            &[rs(
                &[("b", "int"), ("a", "int"), ("c", "int")],
                3,
                &[0, 0, 0],
            )],
            Duration::ZERO,
        );
        let all = r.problems.join("\n");
        assert!(
            all.contains("columns are [b, a, c], expected exactly [A, B]"),
            "{all}"
        );
        assert!(all.contains("3 row(s), expected 2"));
        let r = evaluate_query(c, q, &[], Duration::ZERO);
        assert!(
            r.problems
                .iter()
                .any(|p| p.contains("missing column A (has no columns)"))
        );
    }

    #[test]
    fn timestamps() {
        let t = parse_timestamp("1970-01-02").unwrap();
        assert_eq!(t.wall, 86400.0);
        assert_eq!(t.offset, None);
        let t = parse_timestamp("2026-12-15 10:30:05.1234567").unwrap();
        let base = parse_timestamp("2026-12-15").unwrap().wall;
        assert!((t.wall - base - 37805.1234567).abs() < 1e-6);
        assert_eq!(
            parse_timestamp("2026-12-15T10:30").unwrap().wall,
            base + 37800.0
        );
        assert_eq!(
            parse_timestamp("2026-12-15T10:30:00Z").unwrap().offset,
            Some(0)
        );
        assert_eq!(
            parse_timestamp("2026-12-15T10:30:00+02:00").unwrap().offset,
            Some(7200)
        );
        assert_eq!(
            parse_timestamp("2026-12-15T10:30:00-05:30").unwrap().offset,
            Some(-19800)
        );
        assert_eq!(parse_timestamp("2024-02-29").map(|t| t.offset), Some(None));
        for bad in [
            "2025-02-29",
            "2026-13-01",
            "2026-12-15 25:00",
            "yesterday",
            "12/15/2026",
            "2026-12-15 10:30:xx",
        ] {
            assert!(parse_timestamp(bad).is_none(), "{bad:?}");
        }
        // known epoch value
        assert_eq!(parse_timestamp("2000-03-01").unwrap().wall, 951868800.0);
    }

    #[test]
    fn freshness_verdicts() {
        let s = spec(json!([
            { "kind": "freshness", "name": "utc", "sql": "SELECT 1", "max_age": "15m" },
            { "kind": "freshness", "name": "local", "sql": "SELECT 1", "max_age": "15m", "timezone": "server" }
        ]))
        .unwrap();
        let (cu, cl) = (&s.checks[0], &s.checks[1]);
        let (Check::Freshness(fu), Check::Freshness(fl)) = (cu, cl) else {
            unreachable!()
        };
        // server clock: 10:00 UTC, 05:00 local (UTC-5)
        let now = DbNow {
            utc: "2026-12-15 10:00:00.0000000".into(),
            server: "2026-12-15 05:00:00.0000000".into(),
        };
        let v = |s: &str| json!(s);

        let r = evaluate_freshness(
            cu,
            fu,
            Some(&v("2026-12-15 09:52:00")),
            &now,
            Duration::ZERO,
        );
        assert!(r.passed(), "{r:?}");
        assert_eq!(r.value, Some(480.0));
        assert!(r.message.contains("8m ago (limit 15m)"), "{}", r.message);

        let r = evaluate_freshness(
            cu,
            fu,
            Some(&v("2026-12-15 09:30:00")),
            &now,
            Duration::ZERO,
        );
        assert_eq!(r.status, Status::Fail);
        assert!(r.message.contains("30m old, limit 15m"), "{}", r.message);

        // a local-time column (UTC-5) read as UTC looks 5 hours old...
        let r = evaluate_freshness(
            cu,
            fu,
            Some(&v("2026-12-15 04:58:00")),
            &now,
            Duration::ZERO,
        );
        assert!(r.message.contains("5h 2m old"), "{}", r.message);
        // ...and one east of UTC looks to be in the future: say how to fix it
        let r = evaluate_freshness(
            cu,
            fu,
            Some(&v("2026-12-15 14:58:00")),
            &now,
            Duration::ZERO,
        );
        assert!(
            r.message.contains("in the future") && r.message.contains("\"timezone\": \"server\""),
            "{}",
            r.message
        );

        // server-local column, server timezone
        let r = evaluate_freshness(
            cl,
            fl,
            Some(&v("2026-12-15 04:58:00")),
            &now,
            Duration::ZERO,
        );
        assert!(r.passed(), "{r:?}");
        assert_eq!(r.value, Some(120.0));
        // an offset wins over the timezone setting
        let r = evaluate_freshness(
            cl,
            fl,
            Some(&v("2026-12-15T04:55:00-05:00")),
            &now,
            Duration::ZERO,
        );
        assert_eq!(r.value, Some(300.0));
        // a few seconds of clock skew is not an error
        let r = evaluate_freshness(
            cu,
            fu,
            Some(&v("2026-12-15 10:00:20")),
            &now,
            Duration::ZERO,
        );
        assert!(r.passed());
        assert_eq!(r.value, Some(0.0));

        let r = evaluate_freshness(cu, fu, Some(&Value::Null), &now, Duration::ZERO);
        assert!(r.message.contains("NULL"));
        let r = evaluate_freshness(cu, fu, None, &now, Duration::ZERO);
        assert!(r.message.contains("no rows"));
        let r = evaluate_freshness(cu, fu, Some(&json!(5)), &now, Duration::ZERO);
        assert_eq!(r.status, Status::Fail);
        let r = evaluate_freshness(cu, fu, Some(&v("2026-12-15")), &now, Duration::ZERO);
        assert!(r.message.contains("10h old"), "{}", r.message);
    }

    #[test]
    fn compare_verdicts() {
        let s = spec(json!([
            { "kind": "compare", "name": "abs", "tolerance": 2, "left": { "sql": "SELECT 1" }, "right": { "sql": "SELECT 1" } },
            { "kind": "compare", "name": "pct", "tolerance": "1%", "left": { "sql": "SELECT 1" }, "right": { "sql": "SELECT 1" } },
            { "kind": "compare", "name": "exact", "left": { "sql": "SELECT 1" }, "right": { "sql": "SELECT 1" } }
        ]))
        .unwrap();
        let get = |i: usize| match &s.checks[i] {
            Check::Compare(c) => (&s.checks[i], c),
            _ => unreachable!(),
        };
        let (c, a) = get(0);
        assert!(
            evaluate_compare(c, a, Some(&json!(100)), Some(&json!(98)), Duration::ZERO).passed()
        );
        let r = evaluate_compare(c, a, Some(&json!(100)), Some(&json!(97)), Duration::ZERO);
        assert_eq!(r.status, Status::Fail);
        assert_eq!(r.value, Some(-3.0));
        assert!(
            r.message
                .contains("left 100 and right 97 differ by -3, allowed 2"),
            "{}",
            r.message
        );

        let (c, p) = get(1);
        assert!(
            evaluate_compare(
                c,
                p,
                Some(&json!(1000)),
                Some(&json!("1010")),
                Duration::ZERO
            )
            .passed()
        );
        let r = evaluate_compare(c, p, Some(&json!(1000)), Some(&json!(1011)), Duration::ZERO);
        assert!(r.message.contains("allowed 1% = 10"), "{}", r.message);

        let (c, e) = get(2);
        assert!(
            evaluate_compare(
                c,
                e,
                Some(&json!("12.50")),
                Some(&json!(12.5)),
                Duration::ZERO
            )
            .passed()
        );
        let r = evaluate_compare(
            c,
            e,
            Some(&json!("Example, Alice")),
            Some(&json!("Example, Alicia")),
            Duration::ZERO,
        );
        assert_eq!(r.status, Status::Fail);
        assert!(
            !r.message.contains("Alice"),
            "text values must not be shown: {}",
            r.message
        );
        assert!(
            evaluate_compare(
                c,
                e,
                Some(&json!("ok")),
                Some(&json!("ok ")),
                Duration::ZERO
            )
            .passed()
        );
        assert!(
            evaluate_compare(c, e, Some(&Value::Null), Some(&json!(1)), Duration::ZERO)
                .message
                .contains("left returned no value")
        );
        assert!(
            evaluate_compare(c, e, Some(&json!(1)), None, Duration::ZERO)
                .message
                .contains("right returned no value")
        );
    }

    #[test]
    fn report_output() {
        let s = spec(json!([{ "kind": "query", "name": "q|1", "sql": "SELECT 1" }])).unwrap();
        let c = &s.checks[0];
        let pass = CheckResult::verdict(
            c,
            Duration::from_millis(12),
            Some((3.0, "rows")),
            "3 row(s)".into(),
            vec![],
        );
        let fail = CheckResult::verdict(
            c,
            Duration::ZERO,
            None,
            String::new(),
            vec!["a".into(), "b".into()],
        );
        let err = CheckResult::error(
            c,
            Duration::ZERO,
            &anyhow!("Transaction count after EXECUTE indicates ..."),
        );
        assert!(err.message.contains("\"transaction\": \"none\""));
        let rep = DbReport {
            results: vec![pass.clone()],
        };
        assert!(rep.passed() && rep.exit_code() == 0 && rep.assert_passed().is_ok());
        let rep = DbReport {
            results: vec![pass.clone(), fail.clone()],
        };
        assert_eq!(rep.exit_code(), 1);
        assert_eq!(fail.message, "a (and 1 more)");
        let rep = DbReport {
            results: vec![pass, fail, err],
        };
        assert_eq!(rep.exit_code(), 2);
        let md = rep.to_markdown();
        assert!(md.contains("3 check(s): 1 passed, 1 failed, 1 could not run"));
        assert!(
            md.contains("| PASS | q\\|1 | query | 12ms | 3 row(s) |"),
            "{md}"
        );
        assert!(md.contains("- b"));
        let j: Value = serde_json::from_str(&rep.to_json()).unwrap();
        assert_eq!(j["results"][0]["status"], "pass");
        assert_eq!(j["results"][0]["unit"], "rows");
        assert!(
            rep.assert_passed()
                .unwrap_err()
                .to_string()
                .contains("FAIL q|1: a (and 1 more)")
        );

        let mut run = crate::report::TestRun::new("db");
        rep.add_to(&mut run, "db-checks");
        assert_eq!(run.results.len(), 3);
    }

    #[test]
    fn spec_round_trips() {
        let s = spec(json!([{ "kind": "freshness", "name": "f", "sql": "SELECT 1", "max_age": "1h30m" },
                            { "kind": "compare", "name": "c", "tolerance": "2%", "left": { "sql": "SELECT 1" }, "right": { "sql": "SELECT 1" } }]))
        .unwrap();
        let text = serde_json::to_string(&s).unwrap();
        assert!(text.contains("\"max_age\":\"1h30m\""), "{text}");
        let again = DbChecks::from_json(&text).unwrap();
        assert_eq!(again.checks.len(), 2);
    }

    #[test]
    fn example_file_is_valid() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/db_checks.json");
        DbChecks::load(&path).unwrap();
    }
}
