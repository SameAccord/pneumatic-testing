//! The checks file: YAML (or JSON) that lists what pneumatic-monitor checks, so a site needs one
//! binary and one file, no code. See `docs/monitor.md` for the full reference.
//!
//! Secrets never go in the file itself. A value can read Windows Credential Manager
//! (`${cred:pneumatic-monitor/sql}`, the secret; `${cred-user:pneumatic-monitor/sql}`, its user name),
//! an environment variable (`${env:PNEUMATIC_PASSWORD}`) or a file (`${file:C:\secure\sql.txt}`);
//! every value read that way is masked in all output, except values that are URLs (so a
//! `base_url` from the environment stays readable).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};

/// A duration written as `500ms`, `20s`, `5m`, `1h` or a plain number of seconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Dur(pub Duration);

impl Dur {
    pub fn parse(s: &str) -> Result<Self> {
        let t = s.trim().to_ascii_lowercase();
        let (num, mult_ms) = if let Some(n) = t.strip_suffix("ms") {
            (n, 1.0)
        } else if let Some(n) = t.strip_suffix('s') {
            (n, 1000.0)
        } else if let Some(n) = t.strip_suffix('m') {
            (n, 60_000.0)
        } else if let Some(n) = t.strip_suffix('h') {
            (n, 3_600_000.0)
        } else if let Some(n) = t.strip_suffix('d') {
            (n, 86_400_000.0)
        } else {
            (t.as_str(), 1000.0)
        };
        let v: f64 = num
            .trim()
            .parse()
            .map_err(|_| anyhow!("not a duration: {s:?} (use 500ms, 20s, 5m, 1h or 7d)"))?;
        if !v.is_finite() || v < 0.0 {
            bail!("not a duration: {s:?}");
        }
        Ok(Dur(Duration::from_millis((v * mult_ms).round() as u64)))
    }
}

impl<'de> Deserialize<'de> for Dur {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        let v = Value::deserialize(d)?;
        match &v {
            Value::Number(n) => n
                .as_f64()
                .filter(|f| *f >= 0.0)
                .map(|f| Dur(Duration::from_millis((f * 1000.0).round() as u64)))
                .ok_or_else(|| serde::de::Error::custom("duration must be a positive number")),
            Value::String(s) => Dur::parse(s).map_err(serde::de::Error::custom),
            _ => Err(serde::de::Error::custom(
                "duration must be a string like 20s or a number of seconds",
            )),
        }
    }
}

/// What a failing check means for the overall status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OnFail {
    #[default]
    Critical,
    Warning,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Defaults {
    /// Relative check URLs (`/health`) are joined to this.
    pub base_url: Option<String>,
    /// Per-check time limit unless the check sets its own.
    pub timeout: Dur,
    /// Browser for `browser` checks: `chrome`, `msedge`, `chromium`, `headless-shell`,
    /// `firefox`. Empty: auto-detect (see the README's "Browsers").
    pub browser: Option<String>,
    /// Run Chrome-family browsers in one process for `browser` checks (the lightest way to
    /// run them; see docs/monitor.md "Lightest engine"). Off by default.
    pub single_process: bool,
    /// The browser version the site has frozen, for example `159` or `159.0.8154`
    /// (comma-separate several). A `browser` check run by any other version warns, so an
    /// update that slipped past the freeze shows in Zabbix. Chrome, Edge and the headless
    /// shell. See docs/monitor.md "Pinned browser versions".
    pub browser_version: Option<String>,
    /// Verify TLS certificates (on by default; turn off only for a test server with a
    /// self-signed certificate).
    pub tls_verify: bool,
    /// Extra request headers for HTTP checks.
    pub headers: BTreeMap<String, String>,
    /// SQL Server connection string (ADO.NET) for SQL checks that do not set their own.
    /// Write it as `${cred:..}`, `${env:..}` or `${file:..}`, never inline. Default: the
    /// `PNEUMATIC_MSSQL` environment variable.
    pub connection: Option<String>,
}

impl Default for Defaults {
    fn default() -> Self {
        Self {
            base_url: None,
            timeout: Dur(Duration::from_secs(30)),
            browser: None,
            single_process: false,
            browser_version: None,
            tls_verify: true,
            headers: BTreeMap::new(),
            connection: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct RunOptions {
    /// Hard limit for the whole run; checks still going are reported as UNKNOWN.
    pub timeout: Dur,
    /// Checks that run at once. Browser checks always run one at a time.
    pub concurrency: usize,
    /// Allow HTTP methods other than GET, HEAD and OPTIONS. Off by default: a monitor on a
    /// production server should only read.
    pub allow_writes: bool,
    /// Stored procedures that `sql_proc` checks may run (`schema.name`). A procedure can
    /// write, so each one must be named here as well as in its check.
    pub allow_procs: Vec<String>,
}

impl Default for RunOptions {
    fn default() -> Self {
        Self {
            timeout: Dur(Duration::from_secs(300)),
            concurrency: 4,
            allow_writes: false,
            allow_procs: Vec::new(),
        }
    }
}

/// HTTP status codes a check accepts: one code, a list, or a class like `2xx`.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(untagged)]
pub enum StatusSpec {
    One(u16),
    Many(Vec<u16>),
    Class(String),
}

impl StatusSpec {
    pub fn accepts(&self, code: u16) -> bool {
        match self {
            StatusSpec::One(c) => *c == code,
            StatusSpec::Many(v) => v.contains(&code),
            StatusSpec::Class(s) => s.split(',').map(str::trim).any(|p| match p.as_bytes() {
                [d, b'x' | b'X', b'x' | b'X'] if d.is_ascii_digit() => {
                    code / 100 == (d - b'0') as u16
                }
                _ => p.parse::<u16>().ok() == Some(code),
            }),
        }
    }
    pub fn describe(&self) -> String {
        match self {
            StatusSpec::One(c) => c.to_string(),
            StatusSpec::Many(v) => v
                .iter()
                .map(u16::to_string)
                .collect::<Vec<_>>()
                .join(" or "),
            StatusSpec::Class(s) => s.clone(),
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct HttpExpect {
    /// Default: any 2xx.
    pub status: Option<StatusSpec>,
    /// Text the body must contain (each one).
    pub contains: Vec<String>,
    /// Text the body must not contain, for example an error banner.
    pub not_contains: Vec<String>,
    /// A regular expression the body must match.
    pub regex: Option<String>,
    /// Response headers that must be present; the value must contain the given text
    /// (empty: present with any value).
    pub headers: BTreeMap<String, String>,
    /// Slower than this is a warning.
    pub warn_ms: Option<u64>,
    /// Slower than this fails the check.
    pub max_ms: Option<u64>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HttpCheck {
    pub url: String,
    #[serde(default = "get")]
    pub method: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default = "yes")]
    pub follow_redirects: bool,
    #[serde(default)]
    pub tls_verify: Option<bool>,
    #[serde(default)]
    pub expect: HttpExpect,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BlazorCheck {
    /// The hub's address (default `/_blazor`); `/negotiate` is added.
    #[serde(default = "blazor_hub")]
    pub url: String,
    /// WebSockets missing from the offered transports is a warning (a proxy or IIS setting
    /// that forces long polling, which makes Blazor Server slow and fragile).
    #[serde(default = "yes")]
    pub require_websockets: bool,
    #[serde(default)]
    pub tls_verify: Option<bool>,
    #[serde(default)]
    pub warn_ms: Option<u64>,
    #[serde(default)]
    pub max_ms: Option<u64>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TlsCheck {
    /// `https://host[:port]/...`, `host:port` or `host` (port 443).
    pub url: String,
    #[serde(default = "thirty")]
    pub warn_days: u32,
    #[serde(default = "seven")]
    pub crit_days: u32,
    /// Report an untrusted certificate (self-signed, unknown CA, wrong name) as a warning
    /// instead of critical.
    #[serde(default)]
    pub allow_untrusted: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SecurityCheck {
    pub url: String,
    /// Findings at or above this severity fail the check (default `high`).
    #[serde(default = "high")]
    pub fail_on: String,
    /// Findings at or above this severity make it a warning (default `medium`).
    #[serde(default = "medium")]
    pub warn_on: String,
    /// Finding ids to ignore, for example `header.permissions_policy`.
    #[serde(default)]
    pub ignore: Vec<String>,
    /// Also look for stack traces, SQL errors, versions and internal paths in the response.
    #[serde(default = "yes")]
    pub leaks: bool,
    #[serde(default)]
    pub tls_verify: Option<bool>,
}

/// One step of a browser check. In YAML: `- goto: /`, `- click: "#signin"`,
/// `- fill: { selector: "#username", value: "${env:PNEUMATIC_USER}" }`.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Step {
    Goto(String),
    Click(String),
    Fill {
        selector: String,
        value: String,
    },
    /// A key or combination, for example `Enter` or `Control+A`.
    Press(String),
    Select {
        selector: String,
        value: String,
    },
    WaitFor {
        selector: String,
        /// `visible` (default), `hidden`, `attached`, `detached`, `enabled`, `editable`
        #[serde(default)]
        state: Option<String>,
    },
    ExpectText {
        selector: String,
        text: String,
        /// Whole text must match (default: contains).
        #[serde(default)]
        exact: bool,
    },
    ExpectVisible(String),
    /// The page address must contain this.
    ExpectUrl(String),
    /// The page title must contain this.
    ExpectTitle(String),
    /// Wait for the Blazor circuit (or WebAssembly runtime) to be ready.
    WaitBlazor,
    /// Pause, for example `2s`. Prefer `wait_for`.
    Wait(Dur),
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserCheck {
    /// Overrides `defaults.browser`.
    #[serde(default)]
    pub browser: Option<String>,
    /// A browser binary; wins over `browser`. A Firefox binary runs the check in Firefox.
    #[serde(default)]
    pub executable: Option<PathBuf>,
    /// Overrides `defaults.single_process`. Chrome, Edge and the headless shell only.
    #[serde(default)]
    pub single_process: Option<bool>,
    /// Overrides `defaults.browser_version`.
    #[serde(default)]
    pub browser_version: Option<String>,
    /// Opened before the steps (same as a first `goto`).
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub steps: Vec<Step>,
    /// `server` or `wasm`: wait for Blazor before every action.
    #[serde(default)]
    pub blazor: Option<String>,
    /// Passive scans after the steps: `security`, `sensitive`, `leaks`, `a11y`, ... or `all`.
    #[serde(default)]
    pub scans: Vec<String>,
    #[serde(default = "high")]
    pub fail_on: String,
    #[serde(default = "medium")]
    pub warn_on: String,
    /// Resource types not to download: `images`, `fonts`, `media`, `stylesheets`.
    /// Default: images, fonts and media (less memory and bandwidth on the server).
    #[serde(default = "default_block")]
    pub block: Vec<String>,
    /// Time limit for each step's auto-wait (default 15s).
    #[serde(default)]
    pub step_timeout: Option<Dur>,
    /// Fail the check at once when the browser or the page has stopped answering for this
    /// long: frozen, not crashed (default 15s; `0` turns the probes off). The browser is then
    /// killed instead of holding the server's browser slot until the check's timeout.
    #[serde(default)]
    pub freeze_timeout: Option<Dur>,
    #[serde(default)]
    pub tls_verify: Option<bool>,
    #[serde(default)]
    pub warn_ms: Option<u64>,
    #[serde(default)]
    pub max_ms: Option<u64>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct SqlExpect {
    pub min_rows: Option<u64>,
    pub max_rows: Option<u64>,
    /// First column of the first row, as a number, must be at least / at most this.
    pub scalar_min: Option<f64>,
    pub scalar_max: Option<f64>,
    /// First column of the first row, as text, must equal this.
    pub scalar_equals: Option<String>,
    pub warn_ms: Option<u64>,
    pub max_ms: Option<u64>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SqlCheck {
    /// ADO.NET connection string. Default: the `PNEUMATIC_MSSQL` environment variable. Write it
    /// as `${env:NAME}` or `${file:PATH}`, never inline.
    #[serde(default)]
    pub connection: Option<String>,
    /// One read-only SELECT (or WITH ... SELECT); anything else is refused.
    pub query: String,
    /// Values for `@P1`, `@P2`, ...
    #[serde(default)]
    pub params: Vec<String>,
    #[serde(default)]
    pub expect: SqlExpect,
}

/// `sql_proc`: run an allowlisted stored procedure (inside a transaction that is always
/// rolled back, by default) and check its return value, result sets and time.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SqlProcCheck {
    /// Default: `defaults.connection`, then the `PNEUMATIC_MSSQL` environment variable.
    #[serde(default)]
    pub connection: Option<String>,
    /// `schema.name` (a bare name means `dbo`). Must be listed in `run.allow_procs`.
    pub proc: String,
    /// Named parameters, with or without the `@`: text, numbers, true/false or null.
    #[serde(default)]
    pub params: BTreeMap<String, Value>,
    /// `rollback` (default): run inside a transaction that is always rolled back. `none`: run
    /// as is, for a procedure that manages its own transaction and is known to only read.
    #[serde(default)]
    pub transaction: Option<crate::dbcheck::TxMode>,
    /// How long to wait for a lock held by someone else before giving up (default 5s).
    #[serde(default)]
    pub lock_timeout: Option<Dur>,
    /// Expected `RETURN` value.
    #[serde(default)]
    pub return_status: Option<i64>,
    /// Exact number of result sets.
    #[serde(default)]
    pub result_set_count: Option<usize>,
    /// Expectations for the first result sets, in order: `columns` (`Name` or `Name:type`),
    /// `exact_columns`, `rows`, `min_rows`, `max_rows`, `not_null`.
    #[serde(default)]
    pub result_sets: Vec<crate::dbcheck::ResultSetSpec>,
    #[serde(default)]
    pub warn_ms: Option<u64>,
    #[serde(default)]
    pub max_ms: Option<u64>,
}

/// `sql_freshness`: a SELECT that returns one timestamp (the newest sync, import or
/// message), which must be no older than `max_age`. Measured against the database server's
/// own clock, so the monitoring server's clock does not matter.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SqlFreshnessCheck {
    #[serde(default)]
    pub connection: Option<String>,
    /// One read-only SELECT whose first column of the first row is a date and time.
    pub query: String,
    /// Values for `@P1`, `@P2`, ...
    #[serde(default)]
    pub params: Vec<Value>,
    /// Older than this fails the check.
    pub max_age: Dur,
    /// Older than this is a WARNING (must be less than `max_age`).
    #[serde(default)]
    pub warn_age: Option<Dur>,
    /// What a timestamp without an offset means: `utc` (default) or `server` (the database
    /// server's local time, as `GETDATE()` writes it).
    #[serde(default)]
    pub timezone: crate::dbcheck::TimeZone,
    #[serde(default)]
    pub warn_ms: Option<u64>,
    #[serde(default)]
    pub max_ms: Option<u64>,
}

/// One side of a `sql_compare` check.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SqlSide {
    #[serde(default)]
    pub connection: Option<String>,
    pub query: String,
    #[serde(default)]
    pub params: Vec<Value>,
}

/// `sql_compare`: two single-value SELECTs (for example a count in the source system and in
/// the downtime copy) that must agree within `tolerance`.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SqlCompareCheck {
    pub left: SqlSide,
    pub right: SqlSide,
    /// Allowed difference: a number (`5`) or a percentage of the left value (`"1%"`).
    /// Default 0. Text values must be equal.
    #[serde(default)]
    pub tolerance: Option<crate::dbcheck::Tolerance>,
    #[serde(default)]
    pub warn_ms: Option<u64>,
    #[serde(default)]
    pub max_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CheckKind {
    Http(HttpCheck),
    BlazorNegotiate(BlazorCheck),
    Tls(TlsCheck),
    Security(SecurityCheck),
    Browser(BrowserCheck),
    Sql(SqlCheck),
    SqlProc(SqlProcCheck),
    SqlFreshness(SqlFreshnessCheck),
    SqlCompare(SqlCompareCheck),
}

impl CheckKind {
    pub fn name(&self) -> &'static str {
        match self {
            CheckKind::Http(_) => "http",
            CheckKind::BlazorNegotiate(_) => "blazor_negotiate",
            CheckKind::Tls(_) => "tls",
            CheckKind::Security(_) => "security",
            CheckKind::Browser(_) => "browser",
            CheckKind::Sql(_) => "sql",
            CheckKind::SqlProc(_) => "sql_proc",
            CheckKind::SqlFreshness(_) => "sql_freshness",
            CheckKind::SqlCompare(_) => "sql_compare",
        }
    }
    pub const ALL: [&'static str; 9] = [
        "http",
        "blazor_negotiate",
        "tls",
        "security",
        "browser",
        "sql",
        "sql_proc",
        "sql_freshness",
        "sql_compare",
    ];

    /// Whether the check talks to SQL Server (and so needs the `mssql` feature).
    pub fn is_sql(&self) -> bool {
        matches!(
            self,
            CheckKind::Sql(_)
                | CheckKind::SqlProc(_)
                | CheckKind::SqlFreshness(_)
                | CheckKind::SqlCompare(_)
        )
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Check {
    /// Letters, digits, `.`, `_` and `-` (it becomes part of a Zabbix item key).
    pub name: String,
    pub description: String,
    pub enabled: bool,
    pub on_fail: OnFail,
    pub timeout: Option<Dur>,
    #[serde(flatten)]
    pub kind: CheckKind,
}

/// The checks-file format this pneumatic-monitor reads (`version:` at the top of the file).
/// A file written for a newer format is refused rather than half-understood; see
/// docs/monitor.md "Upgrades and rollback".
pub const FORMAT_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize)]
pub struct Config {
    /// The file's format (`version:`; 1 when the file does not say).
    pub version: u32,
    /// What is being monitored, shown in reports (for example the site or server role).
    pub name: Option<String>,
    pub defaults: Defaults,
    pub run: RunOptions,
    pub checks: Vec<Check>,
    /// Values read with `${cred:..}`, `${env:..}` or `${file:..}` that must never appear in
    /// output.
    #[serde(skip)]
    pub secrets: Vec<String>,
    /// Every `${..}` reference in the file, in order (for `validate`).
    #[serde(skip)]
    pub refs: Vec<SecretRef>,
    /// Things that are allowed but probably wrong (for `validate`). See [`Config::lint`].
    #[serde(skip)]
    pub warnings: Vec<String>,
    /// The first 12 hex digits of the SHA-1 of the file as read (before `${..}` are filled
    /// in), so a report says which revision of a site's file ran. Set by [`Config::load`].
    #[serde(skip)]
    pub file_hash: Option<String>,
}

/// How `${..}` references are handled when a checks file is loaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SecretMode {
    /// Read them; a missing one is an error (what `run` does).
    #[default]
    Read,
    /// Do not read them: note whether each one is there for this account and put a
    /// placeholder in its place (what `validate` does, since an administrator checking a
    /// file is not the account the scheduled task runs as).
    Check,
}

/// One `${kind:name}` reference in a checks file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SecretRef {
    /// `cred`, `cred-user`, `env` or `file`.
    pub kind: String,
    pub name: String,
    /// Whether it can be read by the account that loaded the file (`None`: not looked up).
    pub found: Option<bool>,
    /// Why not, when it cannot.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

/// Placeholder for a secret that `SecretMode::Check` did not read.
pub const PLACEHOLDER: &str = "pneumatic-monitor-placeholder";

fn get() -> String {
    "GET".into()
}
fn yes() -> bool {
    true
}
fn blazor_hub() -> String {
    "/_blazor".into()
}
fn thirty() -> u32 {
    30
}
fn seven() -> u32 {
    7
}
fn high() -> String {
    "high".into()
}
fn medium() -> String {
    "medium".into()
}
fn default_block() -> Vec<String> {
    vec!["images".into(), "fonts".into(), "media".into()]
}

/// The short SHA-1 of a checks file's text, as reports show it.
pub fn file_hash(text: &str) -> String {
    use sha1::Digest;
    let d = sha1::Sha1::digest(text.as_bytes());
    d.iter().take(6).map(|b| format!("{b:02x}")).collect()
}

/// Check names end up in Zabbix item keys and JSONPath filters: keep them plain.
pub fn valid_name(name: &str) -> bool {
    let b = name.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && b[0].is_ascii_alphanumeric()
        && b.iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
}

impl Config {
    /// Read a checks file (`.yaml`, `.yml` or `.json`) and resolve `${env:..}` / `${file:..}`.
    pub fn load(path: &Path) -> Result<Self> {
        Self::load_with(path, SecretMode::Read)
    }

    /// [`Config::load`], choosing how secrets are handled.
    pub fn load_with(path: &Path, mode: SecretMode) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading checks file {}", path.display()))?;
        let is_json = path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("json"));
        let mut cfg = Self::parse_with(&text, is_json, mode)
            .with_context(|| format!("in {}", path.display()))?;
        cfg.file_hash = Some(file_hash(&text));
        Ok(cfg)
    }

    /// Parse checks from text (YAML unless `json`).
    pub fn parse(text: &str, json: bool) -> Result<Self> {
        Self::parse_with(text, json, SecretMode::Read)
    }

    pub fn parse_with(text: &str, json: bool, mode: SecretMode) -> Result<Self> {
        let raw: Value = if json {
            serde_json::from_str(text).context("not valid JSON")?
        } else {
            serde_norway::from_str(text).context("not valid YAML")?
        };
        Self::from_value_with(raw, mode)
    }

    pub fn from_value(raw: Value) -> Result<Self> {
        Self::from_value_with(raw, SecretMode::Read)
    }

    pub fn from_value_with(mut raw: Value, mode: SecretMode) -> Result<Self> {
        let mut warnings = Vec::new();
        inline_secrets(&raw, "", &mut warnings);
        let mut r = Resolver {
            mode,
            secrets: Vec::new(),
            refs: Vec::new(),
        };
        r.resolve(&mut raw)?;
        let Resolver { secrets, refs, .. } = r;
        let Value::Object(mut top) = raw else {
            bail!("the checks file must be a mapping with a `checks:` list");
        };
        let (version, said_version) = match top.remove("version") {
            None | Some(Value::Null) => (1, false),
            Some(Value::Number(n)) => match n.as_u64() {
                Some(v @ 1..) if v <= FORMAT_VERSION as u64 => (v as u32, true),
                Some(v) if v > FORMAT_VERSION as u64 => bail!(
                    "this checks file is format version {v}; this pneumatic-monitor ({}) reads version {FORMAT_VERSION} and older: upgrade pneumatic-monitor on this server first, or roll the checks file back",
                    env!("CARGO_PKG_VERSION")
                ),
                _ => bail!("`version` must be a whole number from 1 to {FORMAT_VERSION}"),
            },
            Some(_) => bail!("`version` must be a whole number, for example `version: 1`"),
        };
        if !said_version {
            warnings.push(format!(
                "no `version:` at the top of the file: add `version: {FORMAT_VERSION}` so an older pneumatic-monitor refuses a newer file instead of misreading it"
            ));
        }
        let name = match top.remove("name") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(s),
            Some(_) => bail!("`name` must be text"),
        };
        let defaults: Defaults = match top.remove("defaults") {
            None | Some(Value::Null) => Defaults::default(),
            Some(v) => serde_json::from_value(v).context("in `defaults`")?,
        };
        let run: RunOptions = match top.remove("run") {
            None | Some(Value::Null) => RunOptions::default(),
            Some(v) => serde_json::from_value(v).context("in `run`")?,
        };
        let list = match top.remove("checks") {
            Some(Value::Array(a)) => a,
            Some(_) => bail!("`checks` must be a list"),
            None => bail!("no `checks:` list"),
        };
        if let Some(k) = top.keys().next() {
            bail!("unknown top-level key `{k}` (expected version, name, defaults, run, checks)");
        }
        if run.concurrency == 0 {
            bail!("`run.concurrency` must be at least 1");
        }
        let mut checks = Vec::with_capacity(list.len());
        for (i, item) in list.into_iter().enumerate() {
            let c = parse_check(item).with_context(|| format!("in check #{}", i + 1))?;
            if checks.iter().any(|o: &Check| o.name == c.name) {
                bail!("two checks are named `{}`", c.name);
            }
            checks.push(c);
        }
        // Database checks: allowlisted procedures, read-only SELECTs, valid result-set
        // expectations. Checked here so `validate` catches them before a site goes live.
        for c in &checks {
            super::sql::validate(c, &run).with_context(|| format!("in check `{}`", c.name))?;
        }
        let mut secrets = secrets;
        secrets.retain(|s| s.len() >= 3);
        secrets.sort_by_key(|s| std::cmp::Reverse(s.len()));
        secrets.dedup();
        let mut cfg = Config {
            version,
            name,
            defaults,
            run,
            checks,
            secrets,
            refs,
            warnings,
            file_hash: None,
        };
        let more = cfg.lint();
        cfg.warnings.extend(more);
        Ok(cfg)
    }

    /// Things a checks file allows but that are probably wrong on a production server.
    pub fn lint(&self) -> Vec<String> {
        let mut w = Vec::new();
        let enabled: Vec<&Check> = self.checks.iter().filter(|c| c.enabled).collect();
        if enabled.is_empty() {
            w.push("no enabled checks: a run reports nothing".into());
        }
        if self.run.allow_writes {
            w.push("run.allow_writes is on: HTTP checks may send requests that change data".into());
        }
        if let Some(b) = &self.defaults.base_url
            && b.starts_with("http://")
            && !is_local_url(b)
        {
            w.push(format!(
                "defaults.base_url {b} is plain HTTP: sign-in pages and cookies cross the network unencrypted"
            ));
        }
        if !self.defaults.tls_verify {
            w.push("defaults.tls_verify is off: certificate problems will not be noticed".into());
        }
        let total = self.run.timeout.0;
        let mut browser_total = Duration::ZERO;
        for c in &enabled {
            let t = self.timeout_of(c);
            if t > total {
                w.push(format!(
                    "check `{}`: its timeout ({}) is longer than run.timeout ({}), so the run limit ends it first",
                    c.name,
                    crate::dbcheck::fmt_duration(t),
                    crate::dbcheck::fmt_duration(total)
                ));
            }
            let tls_off = match &c.kind {
                CheckKind::Http(h) => h.tls_verify == Some(false),
                CheckKind::BlazorNegotiate(b) => b.tls_verify == Some(false),
                CheckKind::Security(s) => s.tls_verify == Some(false),
                CheckKind::Browser(b) => b.tls_verify == Some(false),
                _ => false,
            };
            if tls_off {
                w.push(format!(
                    "check `{}`: tls_verify is off: certificate problems will not be noticed",
                    c.name
                ));
            }
            match &c.kind {
                CheckKind::Browser(_) => browser_total += t,
                CheckKind::SqlProc(p) if p.transaction == Some(crate::dbcheck::TxMode::None) => {
                    w.push(format!(
                        "check `{}`: transaction: none runs {} without a rolled-back transaction; only do this for a procedure that only reads",
                        c.name, p.proc
                    ))
                }
                _ => {}
            }
            if c.kind.is_sql() && !cfg!(feature = "mssql") {
                w.push(format!(
                    "check `{}`: this pneumatic-monitor was built without SQL Server support, so the check will report UNKNOWN",
                    c.name
                ));
            }
        }
        if browser_total > total {
            w.push(format!(
                "browser checks run one at a time and their timeouts add up to {}, more than run.timeout ({})",
                crate::dbcheck::fmt_duration(browser_total),
                crate::dbcheck::fmt_duration(total)
            ));
        }
        w
    }

    /// Join a check URL to `defaults.base_url` when it is relative.
    pub fn url(&self, u: &str) -> Result<String> {
        join_url(self.defaults.base_url.as_deref(), u)
    }

    pub fn timeout_of(&self, c: &Check) -> Duration {
        c.timeout.unwrap_or(self.defaults.timeout).0
    }

    /// Replace every secret value in `s` with `***`.
    pub fn mask(&self, s: &str) -> String {
        let mut out = s.to_string();
        for sec in &self.secrets {
            if out.contains(sec.as_str()) {
                out = out.replace(sec.as_str(), "***");
            }
        }
        out
    }
}

pub fn join_url(base: Option<&str>, u: &str) -> Result<String> {
    if u.starts_with("http://") || u.starts_with("https://") {
        return Ok(u.to_string());
    }
    let Some(base) = base else {
        bail!("{u:?} is relative but `defaults.base_url` is not set");
    };
    let b = url::Url::parse(base).with_context(|| format!("bad base_url {base:?}"))?;
    Ok(b.join(u)
        .with_context(|| format!("joining {u:?} to {base:?}"))?
        .to_string())
}

fn parse_check(item: Value) -> Result<Check> {
    let Value::Object(mut m) = item else {
        bail!("a check must be a mapping with at least `name` and `kind`");
    };
    let name = match m.remove("name") {
        Some(Value::String(s)) => s,
        _ => bail!("missing `name`"),
    };
    if !valid_name(&name) {
        bail!(
            "check name {name:?}: use letters, digits, `.`, `_` and `-` only (max 64), starting with a letter or digit"
        );
    }
    let ctx = || format!("in check `{name}`");
    let kind = match m.remove("kind") {
        Some(Value::String(s)) => s,
        _ => bail!(
            "check `{name}`: missing `kind` (one of {})",
            CheckKind::ALL.join(", ")
        ),
    };
    let description = match m.remove("description") {
        Some(Value::String(s)) => s,
        None | Some(Value::Null) => String::new(),
        Some(_) => bail!("check `{name}`: `description` must be text"),
    };
    let enabled = match m.remove("enabled") {
        Some(Value::Bool(b)) => b,
        None => true,
        Some(_) => bail!("check `{name}`: `enabled` must be true or false"),
    };
    let on_fail: OnFail = match m.remove("on_fail") {
        None => OnFail::default(),
        Some(v) => serde_json::from_value(v).with_context(ctx)?,
    };
    let timeout: Option<Dur> = match m.remove("timeout") {
        None | Some(Value::Null) => None,
        Some(v) => Some(serde_json::from_value(v).with_context(ctx)?),
    };
    let rest = Value::Object(m);
    let kind = match kind.as_str() {
        "http" => CheckKind::Http(serde_json::from_value(rest).with_context(ctx)?),
        "blazor_negotiate" | "blazor" => {
            CheckKind::BlazorNegotiate(serde_json::from_value(rest).with_context(ctx)?)
        }
        "tls" => CheckKind::Tls(serde_json::from_value(rest).with_context(ctx)?),
        "security" => CheckKind::Security(serde_json::from_value(rest).with_context(ctx)?),
        "browser" => CheckKind::Browser(serde_json::from_value(rest).with_context(ctx)?),
        "sql" => CheckKind::Sql(serde_json::from_value(rest).with_context(ctx)?),
        "sql_proc" => CheckKind::SqlProc(serde_json::from_value(rest).with_context(ctx)?),
        "sql_freshness" | "freshness" => {
            CheckKind::SqlFreshness(serde_json::from_value(rest).with_context(ctx)?)
        }
        "sql_compare" => CheckKind::SqlCompare(serde_json::from_value(rest).with_context(ctx)?),
        other => bail!(
            "check `{name}`: unknown kind `{other}` (one of {})",
            CheckKind::ALL.join(", ")
        ),
    };
    Ok(Check {
        name,
        description,
        enabled,
        on_fail,
        timeout,
        kind,
    })
}

/// Replaces `${..}` references while loading a checks file.
struct Resolver {
    mode: SecretMode,
    secrets: Vec<String>,
    refs: Vec<SecretRef>,
}

impl Resolver {
    /// Replace every `${..}` in every string, collecting the values read.
    fn resolve(&mut self, v: &mut Value) -> Result<()> {
        match v {
            Value::String(s) if s.contains("${") => {
                *s = self.interpolate(s)?;
            }
            Value::Array(a) => {
                for x in a {
                    self.resolve(x)?;
                }
            }
            Value::Object(m) => {
                let m: &mut Map<String, Value> = m;
                for x in m.values_mut() {
                    self.resolve(x)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn interpolate(&mut self, s: &str) -> Result<String> {
        let mut out = String::with_capacity(s.len());
        let mut rest = s;
        while let Some(i) = rest.find("${") {
            if rest[..i].ends_with('$') {
                out.push_str(&rest[..i - 1]);
                out.push_str("${");
                rest = &rest[i + 2..];
                continue;
            }
            out.push_str(&rest[..i]);
            let after = &rest[i + 2..];
            let end = after
                .find('}')
                // only what follows the `${`: before it there may be a password
                .ok_or_else(|| anyhow!("unclosed `${{` before {:?}", redact_hint(after)))?;
            let token = &after[..end];
            let (kind, name) = token
                .split_once(':')
                .map(|(k, n)| (k.trim(), n.trim()))
                .filter(|(k, _)| matches!(*k, "env" | "file" | "cred" | "cred-user"))
                .ok_or_else(|| {
                    anyhow!(
                        "unknown `${{{token}}}`: use ${{cred:NAME}}, ${{cred-user:NAME}}, ${{env:NAME}} or ${{file:PATH}}"
                    )
                })?;
            if name.is_empty() {
                bail!("`${{{kind}:}}` needs a name");
            }
            let read = read_secret(kind, name);
            let value = match self.mode {
                SecretMode::Read => read?,
                SecretMode::Check => {
                    let problem = read.err().map(|e| format!("{e:#}"));
                    self.refs.push(SecretRef {
                        kind: kind.into(),
                        name: name.into(),
                        found: Some(problem.is_none()),
                        problem,
                    });
                    out.push_str(PLACEHOLDER);
                    rest = &after[end + 1..];
                    continue;
                }
            };
            self.refs.push(SecretRef {
                kind: kind.into(),
                name: name.into(),
                found: Some(true),
                problem: None,
            });
            if value.starts_with("http://") || value.starts_with("https://") {
                self.secrets.extend(url_secrets(&value));
            } else {
                self.secrets.push(value.clone());
            }
            out.push_str(&value);
            rest = &after[end + 1..];
        }
        out.push_str(rest);
        Ok(out)
    }
}

/// Read one `${kind:name}` value.
fn read_secret(kind: &str, name: &str) -> Result<String> {
    Ok(match kind {
        "env" => {
            std::env::var(name).map_err(|_| anyhow!("environment variable {name} is not set"))?
        }
        "file" => {
            let t = std::fs::read_to_string(name)
                .with_context(|| format!("reading secret file {name}"))?;
            t.trim_end_matches(['\r', '\n']).to_string()
        }
        "cred" => super::winsec::read_required(name)?.secret,
        "cred-user" => {
            let c = super::winsec::read_required(name)?;
            if c.user.is_empty() {
                bail!("credential {name:?} has no user name");
            }
            c.user
        }
        _ => unreachable!("checked by the caller"),
    })
}

/// `${env:NAME}`, `${file:PATH}`, `${cred:NAME}`, `${cred-user:NAME}`; `$${` is a literal
/// `${`. The values read are added to `secrets`.
pub fn interpolate(s: &str, secrets: &mut Vec<String>) -> Result<String> {
    let mut r = Resolver {
        mode: SecretMode::Read,
        secrets: Vec::new(),
        refs: Vec::new(),
    };
    let out = r.interpolate(s)?;
    secrets.extend(r.secrets);
    Ok(out)
}

/// Warn about secrets written into the file itself: a connection string with a password,
/// or a literal value typed into a password field.
fn inline_secrets(v: &Value, path: &str, out: &mut Vec<String>) {
    match v {
        Value::String(s) => {
            let lower = s.to_ascii_lowercase();
            let pw = ["password=", "pwd="]
                .iter()
                .filter_map(|k| lower.find(k).map(|i| i + k.len()))
                .any(|i| {
                    !lower[i..].trim_start().starts_with("${") && !lower[i..].starts_with(';')
                });
            if pw {
                out.push(format!(
                    "{path}: a password is written into the file; use ${{cred:NAME}} (or ${{env:..}} / ${{file:..}}) instead"
                ));
            }
        }
        Value::Array(a) => {
            for (i, x) in a.iter().enumerate() {
                inline_secrets(x, &format!("{path}[{i}]"), out);
            }
        }
        Value::Object(m) => {
            // `fill: { selector: "#password", value: "literal" }`
            if let (Some(Value::String(sel)), Some(Value::String(val))) =
                (m.get("selector"), m.get("value"))
            {
                let sel = sel.to_ascii_lowercase();
                if (sel.contains("password") || sel.contains("passwd") || sel.contains("pwd"))
                    && !val.contains("${")
                    && !val.is_empty()
                {
                    out.push(format!(
                        "{path}: the value typed into {sel:?} is written into the file; use ${{cred:NAME}} instead"
                    ));
                }
            }
            for (k, x) in m {
                let p = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                inline_secrets(x, &p, out);
            }
        }
        _ => {}
    }
}

fn is_local_url(u: &str) -> bool {
    url::Url::parse(u)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .is_some_and(|h| {
            h == "localhost" || h == "127.0.0.1" || h == "[::1]" || h.ends_with(".localhost")
        })
}

fn redact_hint(s: &str) -> String {
    s.chars().take(20).collect()
}

/// What may not be shown of an address: its password and its query. The address itself is, so
/// a problem says which one it is about.
fn url_secrets(url: &str) -> Vec<String> {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let rest = rest.split('#').next().unwrap_or(rest);
    let (place, query) = match rest.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (rest, None),
    };
    let host = place.split('/').next().unwrap_or(place);
    let password = host
        .rsplit_once('@')
        .and_then(|(who, _)| who.split_once(':'))
        .map(|(_, password)| password);
    [password, query]
        .into_iter()
        .flatten()
        .map(str::to_string)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        assert_eq!(Dur::parse("500ms").unwrap().0, Duration::from_millis(500));
        assert_eq!(Dur::parse("20s").unwrap().0, Duration::from_secs(20));
        assert_eq!(Dur::parse("5m").unwrap().0, Duration::from_secs(300));
        assert_eq!(Dur::parse("1h").unwrap().0, Duration::from_secs(3600));
        assert_eq!(Dur::parse("1.5").unwrap().0, Duration::from_millis(1500));
        assert!(Dur::parse("soon").is_err());
        assert!(Dur::parse("-1s").is_err());
    }

    #[test]
    fn status_specs() {
        assert!(StatusSpec::Class("2xx".into()).accepts(204));
        assert!(!StatusSpec::Class("2xx".into()).accepts(302));
        assert!(StatusSpec::Class("2xx,302".into()).accepts(302));
        assert!(StatusSpec::Many(vec![200, 401]).accepts(401));
        assert!(StatusSpec::One(200).accepts(200));
    }

    #[test]
    fn names() {
        assert!(valid_name("home-page"));
        assert!(valid_name("db.orders_1"));
        assert!(!valid_name(""));
        assert!(!valid_name("-x"));
        assert!(!valid_name("has space"));
        assert!(!valid_name("quote'"));
    }

    #[test]
    fn interpolation_and_masking() {
        // SAFETY: tests in this module do not read these variables concurrently.
        unsafe {
            std::env::set_var("PNEUMATIC_MON_T_PW", "s3cret-pass");
            std::env::set_var("PNEUMATIC_MON_T_URL", "https://downtime.example.test");
        }
        let cfg = Config::parse(
            r##"
defaults:
  base_url: ${env:PNEUMATIC_MON_T_URL}
checks:
  - name: login
    kind: browser
    steps:
      - fill: { selector: "#pw", value: "${env:PNEUMATIC_MON_T_PW}" }
      - expect_text: { selector: h1, text: "Price $${x}" }
"##,
            false,
        )
        .unwrap();
        assert_eq!(
            cfg.defaults.base_url.as_deref(),
            Some("https://downtime.example.test")
        );
        assert_eq!(cfg.secrets, vec!["s3cret-pass".to_string()]);
        assert_eq!(cfg.mask("bad password s3cret-pass"), "bad password ***");
        assert_eq!(
            url_secrets("https://svc:p4ss@h.test/a?sig=abc#x"),
            ["p4ss", "sig=abc"]
        );
        assert!(url_secrets("https://h.test/a@b:c").is_empty());
        let CheckKind::Browser(b) = &cfg.checks[0].kind else {
            panic!()
        };
        match &b.steps[1] {
            Step::ExpectText { text, .. } => assert_eq!(text, "Price ${x}"),
            s => panic!("{s:?}"),
        }
    }

    #[test]
    fn missing_env_is_an_error() {
        let e = Config::parse(
            "checks:\n  - name: a\n    kind: http\n    url: ${env:PNEUMATIC_MON_T_NOT_SET_ANYWHERE}\n",
            false,
        )
        .unwrap_err();
        assert!(format!("{e:#}").contains("PNEUMATIC_MON_T_NOT_SET_ANYWHERE is not set"));
    }

    #[test]
    fn typos_are_reported_with_the_check_name() {
        let e = Config::parse(
            "checks:\n  - name: home\n    kind: http\n    url: /\n    expct: { status: 200 }\n",
            false,
        )
        .unwrap_err();
        let msg = format!("{e:#}");
        assert!(
            msg.contains("check `home`") && msg.contains("expct"),
            "{msg}"
        );

        let e = Config::parse("checks:\n  - name: x\n    kind: ftp\n", false).unwrap_err();
        assert!(format!("{e:#}").contains("unknown kind `ftp`"));

        let e = Config::parse(
            "checks:\n  - {name: a, kind: http, url: /}\n  - {name: a, kind: http, url: /}\n",
            false,
        )
        .unwrap_err();
        assert!(format!("{e:#}").contains("two checks are named `a`"));
    }

    #[test]
    fn steps_parse() {
        let cfg = Config::parse(
            r##"
checks:
  - name: flow
    kind: browser
    url: https://x.example.test/
    blazor: server
    steps:
      - wait_blazor
      - click: "#go"
      - wait_for: { selector: "#result", state: visible }
      - wait: 2s
      - expect_url: /app
"##,
            false,
        )
        .unwrap();
        let CheckKind::Browser(b) = &cfg.checks[0].kind else {
            panic!()
        };
        assert_eq!(b.steps.len(), 5);
        assert!(matches!(b.steps[0], Step::WaitBlazor));
        assert!(matches!(b.steps[3], Step::Wait(Dur(d)) if d == Duration::from_secs(2)));
        assert_eq!(b.block, vec!["images", "fonts", "media"]);
    }

    #[test]
    fn check_mode_reports_references_without_failing() {
        // SAFETY: tests in this module do not read these variables concurrently.
        unsafe { std::env::set_var("PNEUMATIC_MON_T_SET", "value-1") };
        let yaml = r#"
defaults:
  connection: ${cred:pneumatic-monitor-test/never-stored}
checks:
  - name: a
    kind: http
    url: https://x.example.test/${env:PNEUMATIC_MON_T_SET}/${env:PNEUMATIC_MON_T_UNSET_ZZ}
"#;
        assert!(
            Config::parse(yaml, false).is_err(),
            "Read mode fails on a missing secret"
        );
        let cfg = Config::parse_with(yaml, false, SecretMode::Check).unwrap();
        let mut found: Vec<(&str, &str, Option<bool>)> = cfg
            .refs
            .iter()
            .map(|r| (r.kind.as_str(), r.name.as_str(), r.found))
            .collect();
        found.sort();
        assert_eq!(
            found,
            vec![
                ("cred", "pneumatic-monitor-test/never-stored", Some(false)),
                ("env", "PNEUMATIC_MON_T_SET", Some(true)),
                ("env", "PNEUMATIC_MON_T_UNSET_ZZ", Some(false)),
            ]
        );
        assert!(cfg.secrets.is_empty(), "Check mode reads no secrets");
        assert_eq!(cfg.defaults.connection.as_deref(), Some(PLACEHOLDER));
        assert!(
            Config::parse(
                "checks:\n  - {name: a, kind: http, url: \"${vault:x}\"}\n",
                false
            )
            .is_err()
        );
    }

    #[test]
    fn lint_warns_about_risky_settings() {
        let cfg = Config::parse(
            r##"
defaults:
  base_url: http://downtime.example.test/
  connection: "Server=db;User Id=mon;Password=hunter22"
run:
  timeout: 1m
  allow_writes: true
checks:
  - name: slow
    kind: http
    url: /
    timeout: 2m
  - name: login
    kind: browser
    tls_verify: false
    steps:
      - fill: { selector: "#Password", value: "literal-pw" }
      - fill: { selector: "#user", value: "qa" }
"##,
            false,
        )
        .unwrap();
        let all = cfg.warnings.join("\n");
        for want in [
            "defaults.connection: a password is written into the file",
            "checks[1].steps[0].fill: the value typed into \"#password\"",
            "allow_writes",
            "plain HTTP",
            "check `slow`: its timeout (2m) is longer than run.timeout (1m)",
            "check `login`: tls_verify is off",
        ] {
            assert!(all.contains(want), "missing {want:?} in:\n{all}");
        }
        assert!(!all.contains("#user"), "{all}");
        // a local plain-HTTP base_url and a password from a reference are fine
        let cfg = Config::parse_with(
            "version: 1\ndefaults: {base_url: \"http://127.0.0.1:8099/\", connection: \"Server=db;Password=${env:PNEUMATIC_MON_T_PW}\"}\nchecks:\n  - {name: a, kind: http, url: /}\n",
            false,
            SecretMode::Check,
        )
        .unwrap();
        assert!(cfg.warnings.is_empty(), "{:?}", cfg.warnings);
    }

    #[test]
    fn format_versions() {
        let parse = |v: &str| {
            Config::parse(
                &format!("{v}checks:\n  - {{name: a, kind: http, url: 'http://127.0.0.1/'}}\n"),
                false,
            )
        };
        let cfg = parse("version: 1\n").unwrap();
        assert_eq!(cfg.version, 1);
        assert!(cfg.warnings.is_empty(), "{:?}", cfg.warnings);
        // files from before `version:` still load, with a hint
        let old = parse("").unwrap();
        assert_eq!(old.version, 1);
        assert!(old.warnings[0].contains("no `version:`"));
        let newer = format!("{:#}", parse("version: 2\n").unwrap_err());
        assert!(newer.contains("upgrade pneumatic-monitor"), "{newer}");
        for bad in [
            "version: 0\n",
            "version: '1'\n",
            "version: 1.5\n",
            "version: -1\n",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        assert_eq!(file_hash("abc"), "a9993e364706");
    }

    #[test]
    fn urls_join() {
        assert_eq!(
            join_url(Some("https://h.example.test/app/"), "health").unwrap(),
            "https://h.example.test/app/health"
        );
        assert_eq!(
            join_url(Some("https://h.example.test/app/"), "/health").unwrap(),
            "https://h.example.test/health"
        );
        assert!(join_url(None, "/x").is_err());
        assert_eq!(
            join_url(None, "http://a.example.test/").unwrap(),
            "http://a.example.test/"
        );
    }
}
