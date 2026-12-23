//! Resilience drills: does the app hold up when things break?
//!
//! A drill keeps one real browser session open on a page of the app and breaks something under
//! it: the SQL Server connection, the IIS app pool, the Blazor live connection, the network.
//! It reads the page every few seconds before, during and after (a [`Probe`]) and passes only
//! when the app **recovers on its own, or shows a clear error while it cannot, and never shows
//! old data as if it were current**. That last case is the one that matters during a hospital
//! downtime: a census or a medication list that quietly stopped updating.
//!
//! Four kinds of drill, all described in one JSON file ([`Drill`]) and run by `pneumatic-drill`:
//!
//! | Part | What it does | Module |
//! |---|---|---|
//! | `scenarios` | inject a fault, watch the page, put things back, judge | [`fault`], [`probe`], [`proxy`] |
//! | `scenarios` with `sql_failover` | a planned Always On failover while the page is open; `data_checks` prove nothing was lost | [`sqlops`] |
//! | `restore` | restore the latest backup into a scratch database, check it, point the app at it | [`restore`] |
//! | `shift` | one session open for a whole shift (12 h or more) with the page clock sped up, watching memory, circuits and data refresh | [`shift`] |
//!
//! ```json
//! {
//!   "name": "ward board",
//!   "app": "https://downtime.lab.example.org/board",
//!   "allow_origins": ["*.lab.example.org"],
//!   "connections": { "default": "PNEUMATIC_MSSQL", "secondary": "PNEUMATIC_MSSQL_SQL02" },
//!   "probe": {
//!     "data": "#census",
//!     "as_of": { "selector": "#as-of", "attribute": "datetime", "max_age": "2m" },
//!     "error_selectors": [".offline-banner"]
//!   },
//!   "proxies": [ { "name": "sql", "control": "http://web01.lab.example.org:14339" } ],
//!   "scenarios": [
//!     { "name": "SQL link cut", "fault": { "kind": "proxy", "proxy": "sql", "action": "cut" } },
//!     { "name": "SQL unreachable", "fault": { "kind": "proxy", "proxy": "sql", "action": "blackhole", "for": "3m" } },
//!     { "name": "app pool recycle", "fault": { "kind": "iis_recycle", "app_pool": "Downtime", "computer": "web01.lab.example.org" } },
//!     { "name": "Blazor connection dropped", "fault": { "kind": "drop_live_connection" } }
//!   ]
//! }
//! ```
//!
//! How one scenario runs:
//!
//! 1. **Baseline.** The page must read as fresh first; a page that is already broken is an
//!    error, not a result.
//! 2. **Fault.** Injected; lasting faults (`for`) are put back when their time is up.
//! 3. **Watch.** The page is read every `sample_every`. At least `observe` passes after the
//!    fault, then the drill waits up to `recover_within` for two fresh readings in a row.
//! 4. **Judge.** Fails when a reading showed stale data, or a blank page, with no error in
//!    sight; when the page did not recover (and says whether a reload would have fixed it);
//!    or when a `data_checks` query shows data was lost.
//!
//! **Test environments only.** The app address goes through the same production guard as the
//! load tests ([`crate::guard`]), and so do the SQL Server and web server names that
//! disruptive faults act on. Faults that touch shared servers (`sql_kill`, `sql_failover`,
//! `iis_recycle`, `command`) and the restore drill also need `--allow-disruptive`.

pub mod fault;
pub mod probe;
pub mod proxy;
pub mod report;
pub mod restore;
pub mod shift;
pub mod sqlops;

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, bail};
use serde::{Deserialize, Serialize};

pub use fault::{Fault, ProxyHandle};
pub use probe::{Probe, Sample, State};
pub use proxy::{FaultProxy, FaultRequest, ProxyFault};
pub use report::{DrillReport, Outcome, ScenarioResult};

use crate::dbcheck::{Dur, fmt_duration};
use crate::guard::{OriginPattern, OriginPolicy};
use crate::tab::Tab;

/// A drill file. See the module docs.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Drill {
    pub name: String,
    /// The page to keep open and watch.
    pub app: String,
    /// Test environments that are not on the default list (`*.lab.example.org`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow_origins: Vec<String>,
    /// Connection name → the environment variable holding its connection string.
    /// `default` is `PNEUMATIC_MSSQL` unless set.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub connections: BTreeMap<String, String>,
    #[serde(default)]
    pub probe: Probe,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser: Option<BrowserSpec>,
    /// Steps to sign in before the first scenario.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub setup: Vec<Step>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub proxies: Vec<ProxySpec>,
    #[serde(default)]
    pub defaults: Defaults,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scenarios: Vec<Scenario>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shift: Option<shift::ShiftSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restore: Option<restore::RestoreSpec>,
}

/// Browser settings for the drill's session.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserSpec {
    #[serde(default)]
    pub ignore_https_errors: bool,
    /// A login state saved with `storage_state` (Playwright's format).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_state: Option<PathBuf>,
    /// Timeout for page actions and readings (default 10s).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<Dur>,
}

/// One sign-in step: exactly one of `goto`, `fill`, `click`, `press`, `wait_for`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goto: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fill: Option<String>,
    /// text for `fill`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    /// environment variable with the text for `fill` (passwords)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value_env: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub click: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub press: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_for: Option<String>,
}

impl Step {
    fn check(&self) -> Result<()> {
        let n = [
            self.goto.is_some(),
            self.fill.is_some(),
            self.click.is_some(),
            self.press.is_some(),
            self.wait_for.is_some(),
        ]
        .iter()
        .filter(|b| **b)
        .count();
        if n != 1 {
            bail!("a setup step needs exactly one of goto, fill, click, press, wait_for");
        }
        if self.fill.is_some() && self.value.is_none() && self.value_env.is_none() {
            bail!("a fill step needs value or value_env");
        }
        Ok(())
    }

    async fn run(&self, tab: &Tab, base: &url::Url) -> Result<()> {
        if let Some(u) = &self.goto {
            tab.goto(base.join(u)?.as_str()).await?;
        } else if let Some(sel) = &self.fill {
            let text = match (&self.value, &self.value_env) {
                (Some(v), _) => v.clone(),
                (None, Some(var)) => {
                    std::env::var(var).with_context(|| format!("{var} is not set"))?
                }
                _ => String::new(),
            };
            tab.fill(sel, &text).await?;
        } else if let Some(sel) = &self.click {
            tab.click(sel).await?;
        } else if let Some(k) = &self.press {
            tab.press(k).await?;
        } else if let Some(sel) = &self.wait_for {
            tab.wait_for(sel, crate::State::Visible).await?;
        }
        Ok(())
    }
}

/// A proxy: started by the drill (`listen` and `upstream`), or already running with a
/// control port (`control`, as `pneumatic-drill proxy` serves it).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProxySpec {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listen: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control: Option<String>,
    /// environment variable with the control port's token
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_env: Option<String>,
}

/// Timings shared by the scenarios; each scenario may override them.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Defaults {
    /// How often the page is read (default 2s).
    #[serde(default = "d_sample")]
    pub sample_every: Dur,
    /// How long after the fault ends the app may take to recover (default 2m).
    #[serde(default = "d_recover")]
    pub recover_within: Dur,
    /// The least time to watch after a fault, and how long a fault without `for` lasts
    /// (default 20s).
    #[serde(default = "d_observe")]
    pub observe: Dur,
    /// Accept recovery after a page reload (default false: a person should not have to
    /// reload).
    #[serde(default)]
    pub allow_reload: bool,
}

fn d_sample() -> Dur {
    Dur(Duration::from_secs(2))
}
fn d_recover() -> Dur {
    Dur(Duration::from_secs(120))
}
fn d_observe() -> Dur {
    Dur(Duration::from_secs(20))
}

impl Default for Defaults {
    fn default() -> Self {
        Self {
            sample_every: d_sample(),
            recover_within: d_recover(),
            observe: d_observe(),
            allow_reload: false,
        }
    }
}

/// One fault and how to judge it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scenario {
    pub name: String,
    pub fault: Fault,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_every: Option<Dur>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recover_within: Option<Dur>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observe: Option<Dur>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_reload: Option<bool>,
    /// Queries run before the fault and after recovery, to show nothing was lost.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub data_checks: Vec<DataCheck>,
}

/// A read-only query whose value must not drop (or must stay the same) across a fault.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DataCheck {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection: Option<String>,
    pub sql: String,
    #[serde(default)]
    pub expect: Expect,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Expect {
    /// the number may grow (new rows keep arriving) but not shrink
    #[default]
    NotLess,
    Same,
}

/// Before and after one [`DataCheck`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DataCheckResult {
    pub name: String,
    pub before: String,
    pub after: String,
    pub passed: bool,
}

/// Compare a data check's two values.
pub fn compare_values(expect: Expect, before: &str, after: &str) -> bool {
    let num = |s: &str| s.trim().replace(',', "").parse::<f64>().ok();
    match (expect, num(before), num(after)) {
        (Expect::NotLess, Some(b), Some(a)) => a >= b,
        (Expect::Same, Some(b), Some(a)) => (a - b).abs() < 1e-9,
        // text (a date, a checksum): equal, or for not_less, ordered as text
        (Expect::NotLess, _, _) => after.trim() >= before.trim(),
        (Expect::Same, _, _) => after.trim() == before.trim(),
    }
}

impl Drill {
    pub fn load(path: &Path) -> Result<Self> {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let d: Self = serde_json::from_str(&text)
            .with_context(|| format!("{} is not a valid drill file", path.display()))?;
        d.validate()?;
        Ok(d)
    }

    pub fn from_json(text: &str) -> Result<Self> {
        let d: Self = serde_json::from_str(text)?;
        d.validate()?;
        Ok(d)
    }

    /// The origin policy for this drill: the default test domains plus `allow_origins`.
    pub fn policy(&self) -> Result<OriginPolicy> {
        let extra = self
            .allow_origins
            .iter()
            .map(|p| OriginPattern::parse(p))
            .collect::<Result<Vec<_>>>()?;
        Ok(OriginPolicy::with_allowed(extra))
    }

    /// Refuse an app address or server name that is not a test environment.
    pub fn check_target(&self, what: &str, target: &str) -> Result<()> {
        let url = if target.contains("://") {
            target.to_string()
        } else {
            format!("http://{target}/")
        };
        self.policy()?.check(&url).map_err(|why| {
            anyhow!(
                "drill `{}` will not touch {what} {target}: {}. Drills are for test environments only; add the host to `allow_origins` if it is one",
                self.name,
                why.replacen("pneumatic-mcp refuses", "refusing", 1)
            )
        })
    }

    pub fn validate(&self) -> Result<()> {
        url::Url::parse(&self.app).with_context(|| format!("app {:?}", self.app))?;
        self.policy()?;
        self.probe.validate()?;
        for s in &self.setup {
            s.check()?;
        }
        let mut names = std::collections::HashSet::new();
        let mut handles = HashMap::new();
        for p in &self.proxies {
            if !names.insert(&p.name) {
                bail!("two proxies are named {:?}", p.name);
            }
            match (&p.listen, &p.upstream, &p.control) {
                (Some(_), Some(_), None) | (None, None, Some(_)) => {}
                _ => bail!(
                    "proxy {:?}: give `listen` and `upstream` (started by the drill) or `control` (already running)",
                    p.name
                ),
            }
            handles.insert(
                p.name.clone(),
                ProxyHandle::Remote {
                    control: String::new(),
                    token: None,
                },
            );
        }
        let mut seen = std::collections::HashSet::new();
        for sc in &self.scenarios {
            if !seen.insert(&sc.name) {
                bail!("two scenarios are named {:?}", sc.name);
            }
            sc.fault
                .validate(&handles)
                .with_context(|| format!("scenario {:?}", sc.name))?;
            for c in &sc.data_checks {
                crate::sql::check_read_only(&c.sql)
                    .with_context(|| format!("scenario {:?}, data check {:?}", sc.name, c.name))?;
            }
        }
        if let Some(s) = &self.shift {
            s.validate()?;
        }
        if let Some(r) = &self.restore {
            r.validate()?;
        }
        Ok(())
    }

    /// The environment variable a connection name reads.
    pub fn connection_env(&self, name: &str) -> Option<String> {
        self.connections
            .get(name)
            .cloned()
            .or_else(|| (name == "default").then(|| "PNEUMATIC_MSSQL".to_string()))
    }

    /// The connection string for a connection name, from its environment variable.
    pub fn connection(&self, name: &str) -> Result<String> {
        let var = self
            .connection_env(name)
            .ok_or_else(|| anyhow!("unknown connection {name:?} (see `connections`)"))?;
        match std::env::var(&var) {
            Ok(v) if !v.trim().is_empty() => Ok(v),
            _ => bail!("{var} is not set (connection {name:?})"),
        }
    }

    /// Check the servers a fault acts on against the production guard.
    fn check_fault_targets(&self, f: &Fault) -> Result<()> {
        let conn_host = |name: &str| -> Result<()> {
            let conn = self.connection(name)?;
            let host = sqlops::server_host(&conn)
                .ok_or_else(|| anyhow!("no server in connection {name:?}"))?;
            self.check_target("SQL Server", &host)
        };
        match f {
            Fault::SqlKill { connection, .. } => {
                conn_host(connection.as_deref().unwrap_or("default"))
            }
            Fault::SqlFailover {
                connection,
                fail_back,
                ..
            } => {
                conn_host(connection)?;
                if let Some(c) = fail_back {
                    conn_host(c)?;
                }
                Ok(())
            }
            Fault::IisRecycle {
                computer: Some(c), ..
            } => self.check_target("web server", c),
            Fault::IisRecycle { computer: None, .. } | Fault::Command { .. } => {
                let name = sysinfo::System::host_name().unwrap_or_default();
                sqlops::refuse_production_name("this machine", &name)
            }
            Fault::Proxy { proxy, .. } => {
                let p = self.proxies.iter().find(|p| p.name == *proxy);
                for a in p.iter().flat_map(|p| [&p.upstream, &p.control]).flatten() {
                    sqlops::refuse_production_name("the other end of the proxy", &host_of(a))?;
                }
                Ok(())
            }
            Fault::Offline { .. } | Fault::Network { .. } | Fault::DropLiveConnection => Ok(()),
        }
    }
}

static STOP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Ask the running drill to end early (`pneumatic-drill` does on Ctrl+C). The fault in place is
/// put back and a restored copy is dropped before the run returns; nothing new starts.
pub fn request_stop() {
    STOP.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// Whether [`request_stop`] was called.
pub fn stop_requested() -> bool {
    STOP.load(std::sync::atomic::Ordering::SeqCst)
}

/// Returns once [`request_stop`] was called.
#[cfg(feature = "mssql")]
pub(crate) async fn stopped() {
    while !stop_requested() {
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// How to run a drill.
#[derive(Debug, Clone)]
pub struct RunOptions {
    /// Allow faults that act on shared servers, and the restore drill.
    pub allow_disruptive: bool,
    pub headless: bool,
    /// Run only scenarios whose name matches.
    pub only: Option<regex::Regex>,
    /// Where screenshots of failures go.
    pub out_dir: Option<PathBuf>,
    pub no_sandbox: bool,
}

impl Default for RunOptions {
    fn default() -> Self {
        Self {
            allow_disruptive: false,
            headless: true,
            only: None,
            out_dir: None,
            no_sandbox: false,
        }
    }
}

/// The host in `sql01.lab:1433` or `http://sql01.lab:14339`.
fn host_of(address: &str) -> String {
    let a = address.split_once("://").map_or(address, |(_, a)| a);
    let a = a.split('/').next().unwrap_or(a);
    a.rsplit_once(':').map_or(a, |(h, _)| h).to_string()
}

/// Start the drill's own proxies and connect to the remote ones.
pub async fn start_proxies(drill: &Drill) -> Result<HashMap<String, ProxyHandle>> {
    let mut out = HashMap::new();
    for p in &drill.proxies {
        let h = match (&p.listen, &p.upstream, &p.control) {
            (Some(l), Some(u), _) => ProxyHandle::Local(Arc::new(FaultProxy::start(l, u).await?)),
            (_, _, Some(c)) => {
                let token = match &p.token_env {
                    Some(v) => Some(proxy::token_from_env(v)?),
                    None => None,
                };
                let h = ProxyHandle::Remote {
                    control: c.clone(),
                    token,
                };
                h.status()
                    .await
                    .with_context(|| format!("proxy {:?} at {c}", p.name))?;
                h
            }
            _ => bail!("proxy {:?} has neither listen/upstream nor control", p.name),
        };
        out.insert(p.name.clone(), h);
    }
    Ok(out)
}

/// Launch the browser, sign in and open the app.
pub async fn open_session(drill: &Drill, opts: &RunOptions) -> Result<(crate::Driver, Tab)> {
    drill.check_target("the app at", &drill.app)?;
    let b = drill.browser.clone().unwrap_or_default();
    let launch = crate::LaunchOptions {
        headless: opts.headless,
        no_sandbox: opts.no_sandbox,
        ignore_https_errors: b.ignore_https_errors,
        timeout: b.timeout.map_or(Duration::from_secs(10), |d| d.0),
        ..crate::LaunchOptions::default()
    };
    let driver = crate::Driver::launch(launch).await?;
    let tab = driver.new_tab().await?;
    if let Some(p) = &b.storage_state {
        let st = crate::storage_state::StorageState::load(p)?;
        tab.set_storage_state(&st).await?;
    }
    let base = url::Url::parse(&drill.app)?;
    for (i, s) in drill.setup.iter().enumerate() {
        s.run(&tab, &base)
            .await
            .with_context(|| format!("setup step {}", i + 1))?;
    }
    tab.goto(&drill.app).await?;
    settle_blazor(&tab).await;
    Ok((driver, tab))
}

/// When the page is a Blazor app, give its circuit a moment to connect. Never fails: a page
/// that is not ready shows in the first reading.
async fn settle_blazor(tab: &Tab) {
    let is_blazor = tab
        .eval("typeof window.Blazor !== 'undefined' || !!document.querySelector('script[src*=\"blazor.\"]')")
        .await
        .ok()
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if is_blazor {
        let w = crate::BlazorWait {
            timeout: Some(Duration::from_secs(20)),
            ..crate::BlazorWait::default()
        };
        let _ = tab.wait_for_blazor(&w).await;
    }
}

/// Reads the page and, with a `truth` query, the database.
pub struct Reader<'a> {
    pub probe: &'a Probe,
    pub tab: &'a Tab,
    pub limit: Duration,
    #[cfg(feature = "mssql")]
    truth: tokio::sync::Mutex<Option<crate::sql::Sql>>,
    #[cfg_attr(not(feature = "mssql"), allow(dead_code))]
    truth_conn: Option<String>,
}

impl<'a> Reader<'a> {
    pub fn new(drill: &'a Drill, probe: &'a Probe, tab: &'a Tab) -> Result<Self> {
        let truth_conn = match &probe.truth {
            Some(t) => {
                if cfg!(not(feature = "mssql")) {
                    bail!("probe.truth needs SQL Server support: build with `--features mssql`");
                }
                Some(drill.connection(t.connection.as_deref().unwrap_or("default"))?)
            }
            None => None,
        };
        let limit = drill
            .browser
            .as_ref()
            .and_then(|b| b.timeout)
            .map_or(Duration::from_secs(10), |d| d.0);
        Ok(Self {
            probe,
            tab,
            limit,
            #[cfg(feature = "mssql")]
            truth: tokio::sync::Mutex::new(None),
            truth_conn,
        })
    }

    async fn truth(&self) -> probe::TruthValue {
        let Some(t) = &self.probe.truth else {
            return probe::TruthValue::NotAsked;
        };
        #[cfg(feature = "mssql")]
        {
            let Some(conn) = &self.truth_conn else {
                return probe::TruthValue::NotAsked;
            };
            let mut g = self.truth.lock().await;
            if g.is_none() {
                match tokio::time::timeout(self.limit, crate::sql::Sql::connect(conn)).await {
                    Ok(Ok(s)) => *g = Some(s),
                    Ok(Err(e)) => return probe::TruthValue::Failed(e.to_string()),
                    Err(_) => return probe::TruthValue::Failed("connect timed out".into()),
                }
            }
            let sql = g.as_mut().unwrap();
            match tokio::time::timeout(self.limit, sql.scalar_string(&t.sql, &[])).await {
                Ok(Ok(v)) => probe::TruthValue::Value(v),
                Ok(Err(e)) => {
                    *g = None;
                    probe::TruthValue::Failed(e.to_string())
                }
                Err(_) => {
                    *g = None;
                    probe::TruthValue::Failed("query timed out".into())
                }
            }
        }
        #[cfg(not(feature = "mssql"))]
        {
            let _ = t;
            probe::TruthValue::NotAsked
        }
    }

    /// One reading, classified.
    pub async fn sample(&self, start: Instant, tracker: &mut probe::Tracker) -> Sample {
        let t_ms = start.elapsed().as_millis() as u64;
        match self.probe.read(self.tab, self.limit).await {
            Ok(raw) => {
                let unchanged = tracker.unchanged_for(raw.data.as_deref(), Instant::now());
                let truth = self.truth().await;
                self.probe
                    .classify(&raw, t_ms, probe::now_unix(), unchanged, &truth)
            }
            Err(e) => probe::unknown(t_ms, &e.to_string()),
        }
    }
}

/// `2026-12-16T19:30:05Z`
pub fn utc_text(t: std::time::SystemTime) -> String {
    let secs = t
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // civil-from-days (Howard Hinnant)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

/// Run the drill's scenarios in one browser session.
pub async fn run_scenarios(drill: &Drill, opts: &RunOptions) -> Result<Vec<ScenarioResult>> {
    let picked: Vec<&Scenario> = drill
        .scenarios
        .iter()
        .filter(|s| opts.only.as_ref().is_none_or(|re| re.is_match(&s.name)))
        .collect();
    if picked.is_empty() {
        return Ok(Vec::new());
    }
    let proxies = start_proxies(drill).await?;
    let (driver, tab) = open_session(drill, opts).await?;
    let resolve = |name: &str| drill.connection(name);
    let env = fault::Env {
        tab: &tab,
        proxies: &proxies,
        connection: &resolve,
        lasts: drill.defaults.observe.0,
    };
    let reader = Reader::new(drill, &drill.probe, &tab)?;
    let mut out = Vec::new();
    let mut left_broken = None;
    for sc in picked {
        let r = if let Some(earlier) = &left_broken {
            ScenarioResult::error(
                sc,
                &format!(
                    "not run: `{earlier}` could not be put back, so the system is still broken"
                ),
            )
        } else if stop_requested() {
            ScenarioResult::error(sc, "not run: the drill was asked to stop")
        } else if sc.fault.is_disruptive() && !opts.allow_disruptive {
            ScenarioResult::skipped(
                sc,
                "acts on shared servers: run with --allow-disruptive (test environments only)",
            )
        } else if let Err(e) = drill.check_fault_targets(&sc.fault) {
            ScenarioResult::error(sc, &format!("{e:#}"))
        } else {
            let env = fault::Env {
                lasts: sc.observe.unwrap_or(drill.defaults.observe).0,
                ..env
            };
            let (r, put_back) = run_one(drill, sc, &env, &reader, opts).await;
            if !put_back {
                left_broken = Some(sc.name.clone());
            }
            r
        };
        tracing::info!("{}: {:?}", r.name, r.outcome);
        out.push(r);
    }
    let _ = driver.close().await;
    Ok(out)
}

/// Bookkeeping for one scenario's readings.
struct Watch {
    start: Instant,
    every: Duration,
    tracker: probe::Tracker,
    samples: Vec<Sample>,
}

impl Watch {
    async fn tick(&mut self, reader: &Reader<'_>) -> State {
        reader.probe.refresh(reader.tab, reader.limit).await;
        tokio::time::sleep(self.every).await;
        let s = reader.sample(self.start, &mut self.tracker).await;
        let st = s.state;
        self.samples.push(s);
        st
    }

    fn now_ms(&self) -> u64 {
        self.start.elapsed().as_millis() as u64
    }

    /// The last two readings, both at or after `since_ms`, are fresh.
    fn recovered_since(&self, since_ms: u64) -> Option<u64> {
        let n = self.samples.len();
        if n < 2 {
            return None;
        }
        let (a, b) = (&self.samples[n - 2], &self.samples[n - 1]);
        (a.t_ms >= since_ms && a.state == State::Fresh && b.state == State::Fresh).then_some(a.t_ms)
    }
}

/// The result, and whether everything was put back.
async fn run_one(
    drill: &Drill,
    sc: &Scenario,
    env: &fault::Env<'_>,
    reader: &Reader<'_>,
    opts: &RunOptions,
) -> (ScenarioResult, bool) {
    let d = &drill.defaults;
    let every = sc.sample_every.unwrap_or(d.sample_every).0;
    let recover_within = sc.recover_within.unwrap_or(d.recover_within).0;
    let observe = sc.observe.unwrap_or(d.observe).0;
    let allow_reload = sc.allow_reload.unwrap_or(d.allow_reload);
    let mut w = Watch {
        start: Instant::now(),
        every,
        tracker: probe::Tracker::default(),
        samples: Vec::new(),
    };
    let mut notes = Vec::new();

    // 1. baseline: the page must be healthy before we break anything
    let base_deadline = Instant::now() + recover_within;
    let mut reloaded = false;
    loop {
        if w.tick(reader).await == State::Fresh {
            break;
        }
        if Instant::now() >= base_deadline || stop_requested() {
            let last = w
                .samples
                .last()
                .map(report::describe_sample)
                .unwrap_or_default();
            let mut r = ScenarioResult::error(
                sc,
                &format!("the page was not healthy before the fault: {last}"),
            );
            r.samples = w.samples;
            return (r, true);
        }
        if !reloaded && w.samples.len() >= 3 {
            // a page left broken by the previous scenario gets one reload
            reloaded = true;
            let _ = tokio::time::timeout(reader.limit, env.tab.reload()).await;
            settle_blazor(env.tab).await;
        }
    }

    // data checks before
    let before = match run_data_checks(drill, &sc.data_checks).await {
        Ok(v) => v,
        Err(e) => {
            let mut r = ScenarioResult::error(sc, &format!("data checks before the fault: {e:#}"));
            r.samples = w.samples;
            return (r, true);
        }
    };

    // 2. fault
    let inject_ms = w.now_ms();
    let inject_at = Instant::now();
    let mut injected = match fault::inject(&sc.fault, env).await {
        Ok(i) => i,
        Err(e) => {
            let put_back = e.downcast_ref::<fault::NotPutBack>().is_none();
            let mut r = ScenarioResult::error(
                sc,
                &if put_back {
                    format!("could not inject the fault: {e:#}")
                } else {
                    format!("STILL BROKEN, put it back by hand: {e:#}")
                },
            );
            r.samples = w.samples;
            return (r, put_back);
        }
    };
    notes.push(injected.note.clone());
    let one_shot = sc.fault.is_one_shot();
    let lasts = if one_shot {
        Duration::ZERO
    } else {
        sc.fault.lasts().unwrap_or(observe)
    };
    if let Some(a) = &drill.probe.as_of
        && !one_shot
        && lasts < a.max_age.0
    {
        notes.push(format!(
            "the fault lasted {} but as_of.max_age is {}: stale data could only show after the fault ended",
            fmt_duration(lasts),
            fmt_duration(a.max_age.0)
        ));
    }
    let restore_at = inject_at + lasts;
    let watch_until = inject_at + lasts.max(observe);
    let mut restored_ms = if injected.restores_early() {
        None
    } else {
        Some(inject_ms)
    };

    // 3. watch until recovered or out of time
    let mut recovered_ms = None;
    loop {
        if restored_ms.is_none() && (Instant::now() >= restore_at || stop_requested()) {
            match fault::undo(&mut injected, env).await {
                Ok(Some(n)) => notes.push(n),
                Ok(None) => {}
                Err(e) => notes.push(format!("putting things back failed, trying again: {e:#}")),
            }
            restored_ms = Some(w.now_ms());
        }
        if stop_requested() {
            break;
        }
        w.tick(reader).await;
        if let Some(r) = restored_ms
            && Instant::now() >= watch_until
            && let Some(t) = w.recovered_since(r)
        {
            recovered_ms = Some(t);
            break;
        }
        if Instant::now() >= restore_at.max(watch_until) + recover_within {
            break;
        }
    }

    // did a reload help?
    let mut reload_fixed = None;
    if recovered_ms.is_none() && !stop_requested() {
        let _ = tokio::time::timeout(reader.limit, env.tab.reload()).await;
        settle_blazor(env.tab).await;
        let mark = w.now_ms();
        let deadline = Instant::now() + recover_within.min(Duration::from_secs(60));
        let mut fixed = false;
        while Instant::now() < deadline {
            w.tick(reader).await;
            if w.recovered_since(mark).is_some() {
                fixed = true;
                break;
            }
        }
        reload_fixed = Some(fixed);
    }

    // put back whatever is left (a fail-back after a failover, or what failed above)
    let mut unsure = None;
    let put_back = match fault::undo(&mut injected, env).await {
        Ok(n) => {
            notes.extend(n);
            true
        }
        Err(e) => {
            unsure = Some(format!("STILL BROKEN, put it back by hand: {e:#}"));
            false
        }
    };

    // data checks after
    let mut data = Vec::new();
    if !sc.data_checks.is_empty() {
        match run_data_checks(drill, &sc.data_checks).await {
            Ok(after) => {
                for ((c, b), a) in sc.data_checks.iter().zip(before).zip(after) {
                    data.push(DataCheckResult {
                        name: c.name.clone(),
                        passed: compare_values(c.expect, &b, &a),
                        before: b,
                        after: a,
                    });
                }
            }
            // whether anything was lost is then not known, which is no pass
            Err(e) => {
                unsure.get_or_insert(format!("data checks after the fault: {e:#}"));
            }
        }
    }

    let judged = report::judge(&report::JudgeInput {
        samples: &w.samples,
        inject_ms,
        restored_ms: restored_ms.unwrap_or(inject_ms),
        recovered_ms,
        reload_fixed,
        allow_reload,
        recover_within,
        data: &data,
    });
    let mut r = ScenarioResult::from_judged(sc, judged, w.samples, notes, data);
    r.inject_ms = inject_ms;
    r.restored_ms = restored_ms;
    if stop_requested() {
        unsure.get_or_insert("the drill was asked to stop".into());
    }
    if let Some(why) = unsure {
        r.summary = format!("{why} (the page: {})", r.summary);
        // a failure the page showed stands; a pass does not
        if r.outcome != Outcome::Failed || !put_back {
            r.outcome = Outcome::Error;
        }
    }
    if r.outcome == Outcome::Failed
        && let Some(dir) = &opts.out_dir
        && let Ok(png) = env.tab.screenshot(false).await
    {
        let path = dir.join(format!("{}.png", report::slug(&sc.name)));
        if std::fs::create_dir_all(dir).is_ok() && std::fs::write(&path, png).is_ok() {
            r.screenshot = Some(path.display().to_string());
        }
    }
    (r, put_back)
}

/// Run each data check's query and return its value as text.
pub async fn run_data_checks(drill: &Drill, checks: &[DataCheck]) -> Result<Vec<String>> {
    if checks.is_empty() {
        return Ok(Vec::new());
    }
    #[cfg(feature = "mssql")]
    {
        let mut out = Vec::new();
        let mut conns: HashMap<String, crate::sql::Sql> = HashMap::new();
        for c in checks {
            let name = c.connection.clone().unwrap_or_else(|| "default".into());
            if !conns.contains_key(&name) {
                let s = crate::sql::Sql::connect(&drill.connection(&name)?).await?;
                conns.insert(name.clone(), s);
            }
            let sql = conns.get_mut(&name).unwrap();
            let v = tokio::time::timeout(Duration::from_secs(60), sql.query_read_only(&c.sql, &[]))
                .await
                .map_err(|_| anyhow!("{} timed out", c.name))??;
            out.push(
                v.first()
                    .and_then(|r| r.values().next())
                    .map(crate::sql::json_text)
                    .unwrap_or_default(),
            );
        }
        Ok(out)
    }
    #[cfg(not(feature = "mssql"))]
    {
        let _ = drill;
        bail!("data_checks need SQL Server support: build with `--features mssql`")
    }
}

/// Everything in a drill file that is there: scenarios, then the shift, then the restore.
pub async fn run_all(drill: &Drill, opts: &RunOptions) -> Result<DrillReport> {
    let mut rep = DrillReport::new(drill);
    rep.scenarios = run_scenarios(drill, opts).await?;
    if let Some(s) = &drill.shift {
        rep.shift = Some(shift::run(drill, s, opts).await?);
    }
    if let Some(r) = &drill.restore {
        rep.restore = Some(restore::run(drill, r, opts).await);
    }
    rep.finish();
    Ok(rep)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn drill() -> serde_json::Value {
        json!({
            "name": "board",
            "app": "http://127.0.0.1:5000/board",
            "probe": { "data": "#count", "as_of": { "selector": "#as-of", "max_age": "10s" } },
            "proxies": [ { "name": "sql", "listen": "127.0.0.1:0", "upstream": "127.0.0.1:1433" } ],
            "scenarios": [
                { "name": "cut", "fault": { "kind": "proxy", "proxy": "sql", "action": "cut" } },
                { "name": "kill", "fault": { "kind": "sql_kill", "program_name": "App" },
                  "data_checks": [ { "name": "rows", "sql": "SELECT COUNT(*) FROM dbo.Census" } ] }
            ]
        })
    }

    #[test]
    fn a_drill_file_loads_and_validates() {
        let d = Drill::from_json(&drill().to_string()).unwrap();
        assert_eq!(d.scenarios.len(), 2);
        assert_eq!(d.defaults.sample_every.0, Duration::from_secs(2));
        assert_eq!(
            d.connection_env("default").as_deref(),
            Some("PNEUMATIC_MSSQL")
        );
        assert!(d.connection_env("other").is_none());

        let mut bad = drill();
        bad["scenarios"][0]["fault"]["proxy"] = json!("web");
        assert!(Drill::from_json(&bad.to_string()).is_err());

        let mut bad = drill();
        bad["scenarios"][1]["data_checks"][0]["sql"] = json!("DELETE FROM dbo.Census");
        assert!(Drill::from_json(&bad.to_string()).is_err());

        let mut bad = drill();
        bad["proxies"][0]["control"] = json!("http://x:1");
        assert!(Drill::from_json(&bad.to_string()).is_err());

        let mut bad = drill();
        bad["scenarios"][1]["name"] = json!("cut");
        assert!(Drill::from_json(&bad.to_string()).is_err());

        let mut bad = drill();
        bad["setup"] = json!([{ "goto": "/login", "click": "#go" }]);
        assert!(Drill::from_json(&bad.to_string()).is_err());

        let mut typo = drill();
        typo["scenarioz"] = json!([]);
        assert!(Drill::from_json(&typo.to_string()).is_err());
    }

    #[test]
    fn the_example_site_drill_is_valid() {
        let d = Drill::load(Path::new("examples/drills/site.json")).unwrap();
        assert!(d.scenarios.len() >= 10);
        assert!(d.scenarios.iter().any(|s| s.fault.is_disruptive()));
        assert_eq!(
            d.shift.as_ref().unwrap().real_duration(),
            Duration::from_secs(720)
        );
        assert!(d.restore.is_some());
    }

    #[test]
    fn production_hosts_are_refused() {
        let mut j = drill();
        j["allow_origins"] = json!(["*.lab.example.org"]);
        let d = Drill::from_json(&j.to_string()).unwrap();
        d.check_target("app", "http://127.0.0.1:5000/board")
            .unwrap();
        d.check_target("SQL Server", "sql01.lab.example.org")
            .unwrap();
        assert!(
            d.check_target("SQL Server", "sqlprod01.example.org")
                .is_err()
        );
        assert!(
            d.check_target("SQL Server", "sql-prd.lab.example.org")
                .is_err()
        );
        assert!(d.check_target("web server", "web01.hospital.org").is_err());
    }

    #[test]
    fn utc_text_formats() {
        assert_eq!(utc_text(std::time::UNIX_EPOCH), "1970-01-01T00:00:00Z");
        for s in [
            "2026-12-16T19:50:05Z",
            "2028-02-29T23:59:59Z",
            "2027-01-01T00:00:00Z",
        ] {
            let ts = crate::dbcheck::parse_timestamp(s).unwrap();
            let t = std::time::UNIX_EPOCH + Duration::from_secs(ts.wall as u64);
            assert_eq!(utc_text(t), s);
        }
    }

    #[test]
    fn data_check_comparisons() {
        assert!(compare_values(Expect::NotLess, "1,204", "1210"));
        assert!(!compare_values(Expect::NotLess, "1204", "1200"));
        assert!(compare_values(Expect::Same, "12", "12.0"));
        assert!(!compare_values(Expect::Same, "12", "13"));
        assert!(compare_values(
            Expect::NotLess,
            "2026-12-16T10:00:00",
            "2026-12-16T10:05:00"
        ));
        assert!(!compare_values(Expect::Same, "abc", "abd"));
    }
}
