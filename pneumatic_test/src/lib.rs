//! A Playwright Test-style runner for [`pneumatic`].
//!
//! Write each test as an `async fn` that takes a [`TestContext`], list them in
//! [`main!`], and run the file as a test target with `harness = false`:
//!
//! ```toml
//! # Cargo.toml
//! [[test]]
//! name = "e2e"
//! harness = false
//! ```
//!
//! ```no_run
//! use pneumatic_test::{TestContext, expect};
//!
//! async fn home_page_has_title(t: TestContext) -> anyhow::Result<()> {
//!     let page = t.page().await?;
//!     t.goto("/").await?;
//!     pneumatic_test::expect_page(&page).to_have_title("Example Domain").await?;
//!     expect(&page, "h1").to_have_text("Example Domain").await?;
//!     Ok(())
//! }
//!
//! pneumatic_test::main!(home_page_has_title @smoke);
//! ```
//!
//! `cargo test --test e2e -- --workers 4 --retries 1 --tag smoke --html report.html`
//!
//! What it does, per test:
//! - Workers share a pool of browsers (`--browsers`, default one per worker), launched the
//!   first time a test asks for a page; each test gets a fresh, isolated browser context
//!   (cookies and storage of its own). Dead browsers are relaunched and old or large ones
//!   replaced (`--recycle-after`, `--browser-max-mb`). See [`pool`].
//! - A test fails on `Err`, on a panic or when it runs past `--timeout`. With `--retries`, a
//!   test that fails and then passes is reported as flaky.
//! - A timeout names its likely cause (see [`pneumatic::diagnose`]): for a whole test that
//!   ran out of time, also whether the runner was still starting the browser or opening the
//!   page, or whether no browser action was running (the test's own code). The diagnosis is
//!   saved as `test-results/<test>/timeout.json`.
//! - Each run's outcomes go to a history file (`--history`) that flags flaky, broken and
//!   slower-than-usual tests and writes `test-results/flaky.md`. See [`history`].
//! - On failure it keeps a full-page screenshot and the trace (`--trace`, default
//!   `retain-on-failure`), linked from the HTML report.
//! - With `--scans`, the passive scans run on every page the test opened, after the test.
//!   Findings are listed with the result; any at or above `--fail-on` fail the test.
//! - Every result gets one status ([`pneumatic::report::Status`]): passed, flaky, healed,
//!   fixed, failed, error, known_issue, quarantined, blocked or skipped. Failures listed in
//!   `.pneumatic/known-issues.json` with a ticket are `known_issue` and do not fail the run
//!   (see [`pneumatic::known_issues`]).
//! - Each finished test is written to `test-results/journal.jsonl` at once; `--resume`
//!   finishes a run that died part-way without rerunning what it already ran. See
//!   [`journal`].

pub mod breaker;
pub mod configfile;
pub mod data;
pub mod healing;
pub mod heartbeat;
pub mod history;
pub mod journal;
pub mod known;
pub mod merge;
pub mod pool;
pub mod quarantine;
pub mod script;
pub mod steps;
pub mod testdata;

use std::any::Any;
use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use pneumatic::diagnose::{DiagnoseOptions, Diagnosis};
use pneumatic::firefox::{Firefox, FirefoxContext, FirefoxTab};
use pneumatic::memory::{self, MemoryLimits, WorkerPlan};
use pneumatic::report::{Outcome, Status, StepRecord, TestResult, TestRun};
use pneumatic::scans::{self, ScanFinding, ScanKind, ScanOptions};
use pneumatic::security::{Finding, Severity};
use pneumatic::sensitive::{SensitiveOptions, mask_for_report};
use pneumatic::storage_state::StorageState;
use pneumatic::trace::{TraceMode, TraceOptions};
use pneumatic::webkit::{WebKit, WebKitTab};
use pneumatic::{AnyPage, BrowserContext, Channel, Driver, LaunchOptions, Tab};

use history::{History, RunOutcome, RunRecord, Stability};
use pool::{Lease, Pool, Recycle};

pub use pneumatic::{self, TextMatch, expect, expect_page};

/// The future a test returns.
pub type TestFuture = Pin<Box<dyn Future<Output = Result<()>> + Send>>;
/// A test or hook: an `async fn(TestContext) -> Result<()>` behind a pointer.
pub type TestFn = fn(TestContext) -> TestFuture;
/// A test body: a function or a closure (data-driven tests capture their row).
pub type TestBody = Arc<dyn Fn(TestContext) -> TestFuture + Send + Sync>;

/// One registered test.
#[derive(Clone)]
pub struct Test {
    pub name: String,
    pub tags: Vec<String>,
    pub func: TestBody,
    pub timeout: Option<Duration>,
    pub retries: Option<u32>,
    pub skip: Option<String>,
    /// the source file that defines the test (`file!()`, set by [`main!`]), for
    /// `--sarif-file-location test`
    pub source: Option<String>,
    /// the sign-in role its pages start with (see [`Runner::role`]); wins over a project's
    pub role: Option<String>,
    /// requirement IDs it covers, and external test-case IDs (`ado:1234`, `xray:PROJ-12`,
    /// `testrail:C345`): see [`Test::covers`]
    pub requirements: Vec<String>,
    /// the screen its pages run on, instead of `--viewport` (see [`Test::viewport`])
    pub viewport: Option<pneumatic::ViewportSetting>,
}

impl Test {
    pub fn new(name: &str, func: TestFn) -> Self {
        Self::from_fn(&name.replace(' ', ""), func)
    }
    /// A test from a closure; the name is kept as given.
    pub fn from_fn(
        name: &str,
        func: impl Fn(TestContext) -> TestFuture + Send + Sync + 'static,
    ) -> Self {
        Self {
            name: name.to_string(),
            tags: Vec::new(),
            func: Arc::new(func),
            timeout: None,
            retries: None,
            skip: None,
            source: None,
            role: None,
            requirements: Vec::new(),
            viewport: None,
        }
    }
    /// The requirements this test covers (`REQ-12`) and the external test cases it reports to
    /// (`ado:1234`, `xray:PROJ-12`, `testrail:C345`). They go into the HTML, JUnit and JSON
    /// results, and `pneumatic-evidence` builds the traceability matrix and publishes from them.
    pub fn covers(mut self, ids: &[&str]) -> Self {
        for id in ids {
            let id = id.trim();
            if !id.is_empty() && !self.requirements.iter().any(|r| r == id) {
                self.requirements.push(id.to_string());
            }
        }
        self
    }
    /// Start this test's pages signed in as `role` (registered with [`Runner::role`]).
    pub fn role(mut self, role: &str) -> Self {
        self.role = Some(role.to_string());
        self
    }
    /// Run this test's pages on another screen than `--viewport`: `"1920x1080@1.25"`,
    /// `"1366x768@1.5,zoom=110%"` or `"native"` (see [`pneumatic::viewport`]). Panics on a
    /// setting that does not parse, when the test list is built.
    pub fn viewport(mut self, setting: &str) -> Self {
        match setting.parse() {
            Ok(v) => self.viewport = Some(v),
            Err(e) => panic!("test {}: viewport {setting:?}: {e}", self.name),
        }
        self
    }
    /// Add a tag (with or without the leading `@`).
    pub fn tag(mut self, tag: &str) -> Self {
        let t = tag.trim_start_matches('@').to_string();
        if !t.is_empty() && !self.tags.contains(&t) {
            self.tags.push(t);
        }
        self
    }
    pub fn timeout(mut self, d: Duration) -> Self {
        self.timeout = Some(d);
        self
    }
    pub fn retries(mut self, n: u32) -> Self {
        self.retries = Some(n);
        self
    }
    /// Report the test as skipped with this reason instead of running it.
    pub fn skip(mut self, reason: &str) -> Self {
        self.skip = Some(reason.to_string());
        self
    }
    /// The file that defines the test, as `file!()` gives it (relative to the workspace root).
    pub fn source(mut self, file: &str) -> Self {
        self.source = Some(file.replace('\\', "/"));
        self
    }
    /// The name with its tags, as `--grep` sees it: `login_works @smoke @auth`.
    pub fn title(&self) -> String {
        let mut s = self.name.clone();
        for t in &self.tags {
            s.push_str(" @");
            s.push_str(t);
        }
        s
    }
}

/// Register tests and run them: `pneumatic_test::main!(login_works @smoke, checkout @slow);`
///
/// For data-driven tests or sign-in roles, write `main` yourself with [`tests!`]:
/// `Runner::new(tests![login_works @smoke]).role("nurse", sign_in_nurse).exit()`.
#[macro_export]
macro_rules! main {
    ($($($f:ident)::+ $(@ $tag:ident)* $([$($req:literal),* $(,)?])?),* $(,)?) => {
        fn main() {
            let tests: ::std::vec::Vec<$crate::Test> =
                $crate::tests![$($($f)::+ $(@ $tag)* $([$($req),*])?),*];
            ::std::process::exit($crate::Runner::new(tests).run_main());
        }
    };
}

/// The list [`main!`] registers, for a `main` of your own:
/// `let tests = pneumatic_test::tests![login_works @smoke, checkout ["PROJ-12", "PROJ-12/AC1"]];`
///
/// `@tag`s come after the name; a list of string IDs in brackets is what the test covers
/// ([`Test::covers`]: requirement and ticket IDs, for the traceability matrix and QA reports).
#[macro_export]
macro_rules! tests {
    ($($($f:ident)::+ $(@ $tag:ident)* $([$($req:literal),* $(,)?])?),* $(,)?) => {
        ::std::vec![$(
            $crate::Test::new(stringify!($($f)::+), |t| ::std::boxed::Box::pin($($f)::+(t)))
                .source(file!())
                $(.tag(stringify!($tag)))*
                $(.covers(&[$($req),*]))?
        ),*]
    };
}

// ------------------------------------------------------------------------------------------
// configuration

/// Which failures `--retries` retries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryPolicy {
    /// Retry what a retry can fix (timing, the machine, unknown); not a failure that triage
    /// calls a real bug, a missing feature, a changed flow, a UI change or a test problem
    /// with medium or high confidence: a retry would only hide it or waste the time. A test
    /// the history calls flaky is always retried (its wrong value may be a race).
    Smart,
    /// Retry every failure.
    All,
}

/// The order tests start in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Order {
    /// With several workers, the tests the history says take longest start first (new tests
    /// before them), so a long test does not start last and keep the run waiting. Results are
    /// still reported in the order the tests were registered.
    Longest,
    /// As registered.
    Declared,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenshotMode {
    Off,
    On,
    OnlyOnFailure,
}

impl ScreenshotMode {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s.to_ascii_lowercase().replace('_', "-").as_str() {
            "off" => ScreenshotMode::Off,
            "on" => ScreenshotMode::On,
            "only-on-failure" | "on-failure" => ScreenshotMode::OnlyOnFailure,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone)]
pub struct Config {
    pub workers: usize,
    pub retries: u32,
    pub timeout: Duration,
    pub grep: Option<regex::Regex>,
    pub grep_invert: Option<regex::Regex>,
    /// Plain substring filters (cargo test's positional filter).
    pub filters: Vec<String>,
    pub exact: bool,
    pub tags: Vec<String>,
    pub skip_tags: Vec<String>,
    pub shard: Option<(usize, usize)>,
    pub max_failures: usize,
    pub list: bool,
    pub trace: TraceMode,
    pub screenshot: ScreenshotMode,
    /// record a video of each test's first page (Chrome and Edge): off (default), on,
    /// retain-on-failure
    pub video: pneumatic::VideoMode,
    pub output: PathBuf,
    pub junit: Option<PathBuf>,
    pub html: Option<PathBuf>,
    /// security findings as SARIF 2.1.0 (GitHub code scanning, DefectDojo)
    pub sarif: Option<PathBuf>,
    /// where SARIF results point (`None` = the page URL); see [`SarifLocation`]
    pub sarif_file_location: Option<SarifLocation>,
    /// SARIF `automationDetails.id` category, for GitHub code scanning
    pub sarif_category: Option<String>,
    /// send the browsers' traffic through this proxy (OWASP ZAP, Burp)
    pub proxy: Option<String>,
    pub json: Option<PathBuf>,
    pub headed: bool,
    pub channel: Option<Channel>,
    pub executable: Option<PathBuf>,
    pub base_url: Option<String>,
    pub storage_state: Option<PathBuf>,
    pub update_snapshots: bool,
    pub scans: Vec<ScanKind>,
    pub fail_on: Option<Severity>,
    pub patterns: Option<PathBuf>,
    pub no_sandbox: bool,
    pub quiet: bool,
    pub name: String,
    /// Start fewer workers, and hold new tests back, while free memory is low.
    pub memory: MemoryLimits,
    /// browsers shared by the workers (`None` = one per worker)
    pub browsers: Option<usize>,
    /// replace a browser after it has served this many tests (0 = never)
    pub recycle_after: u32,
    /// replace a browser whose processes use more than this many MB
    pub browser_max_mb: Option<f64>,
    /// test history file (`None` = off)
    pub history: Option<PathBuf>,
    /// runs kept per test in the history
    pub history_keep: usize,
    /// run in Firefox (`--browser firefox`) instead of Chrome or Edge
    pub firefox: bool,
    /// run in WebKit (`--browser webkit`: WebKitGTK or WPE on Linux, Safari on macOS)
    pub webkit: bool,
    /// `[[project]]`s from the config file: the suite runs once per project
    pub projects: Vec<Project>,
    /// `--project NAME`: only these projects
    pub project_filter: Vec<String>,
    /// the config file these options came from, if any
    pub config_file: Option<PathBuf>,
    /// heal selectors that stop matching (see docs/resilience-healing.md)
    pub self_heal: bool,
    /// saved element fingerprints for self-healing
    pub fingerprints: PathBuf,
    /// fail a test whose selectors were healed
    pub fail_on_drift: bool,
    /// the feature inventory of the version the tests were written for; heals are checked
    /// against it so a missing feature is never healed
    pub features: Option<PathBuf>,
    /// capture each page's features at teardown and merge them into this file
    pub features_record: Option<PathBuf>,
    /// baseline run on a new UI: sort failures, write a report and a locator patch
    pub redesign: bool,
    /// where the redesign patch and the locator lint look for selectors
    pub sources: Vec<PathBuf>,
    /// heals scoring at least this are accepted on their own; lower ones wait for a person
    /// (default 0.9)
    pub heal_auto_accept: Option<f64>,
    /// the heal approval queue and people's decisions
    pub heal_approvals: PathBuf,
    /// park known-flaky tests: their failures are reported but do not fail the run
    pub quarantine: bool,
    /// the quarantine list
    pub quarantine_file: PathBuf,
    /// clean first-try passes in a row that release a parked test (0: never on its own)
    pub quarantine_release_after: u32,
    /// the known-issues list (read when it exists, unless `--no-known-issues`)
    pub known_issues: PathBuf,
    /// match failures against the known-issues list (default on)
    pub use_known_issues: bool,
    /// a known issue whose test passes fails the run, so its entry is removed
    pub strict_known_issues: bool,
    /// for `--known-issue-add`: the ticket, failure pattern, summary and expiry
    pub known_issue_ticket: Option<String>,
    pub known_issue_match: Option<String>,
    pub known_issue_summary: Option<String>,
    pub known_issue_expires: Option<String>,
    /// keep the results of an interrupted run (its journal) and run only the rest
    pub resume: bool,
    /// asked before the run and when the breaker counts enough failures: is the application up
    pub health_url: Option<String>,
    /// failures in a row that look like the application being down before the run stops and
    /// the rest are `blocked` (0: never)
    pub breaker: usize,
    /// which failures are retried (see [`RetryPolicy`])
    pub retry_policy: RetryPolicy,
    /// the order tests start in (see [`Order`])
    pub order: Order,
    /// heartbeat file for monitoring (see [`heartbeat`])
    pub heartbeat: Option<PathBuf>,
    /// seconds between heartbeats (default 60)
    pub heartbeat_every: Option<Duration>,
    /// Zabbix server or proxy for the heartbeat, `host[:port]`
    pub zabbix_server: Option<String>,
    /// the host name in Zabbix (default this computer's name)
    pub zabbix_host: Option<String>,
    /// the test-data ledger (see [`testdata`])
    pub test_data: PathBuf,
    /// leave the data this run's tests create (the next run's sweeper removes it)
    pub keep_data: bool,
    /// approve, reject, release or list, then exit without running tests
    pub manage: Vec<Manage>,
    /// sample the memory of every browser process during the run and write
    /// `memory.json` and `memory.md` in the output folder (default on)
    pub memory_report: bool,
    /// the `--low-memory` profile: one shared browser (a fresh context per test), the
    /// headless shell when it is installed and no browser was named, and Chromium's memory
    /// saver flags with at most 2 renderer processes. No GPU, so no WebGL.
    pub low_memory: bool,
    /// the screen every page runs on: size, pixel ratio and zoom, or native (see
    /// [`pneumatic::viewport`]); default `1280x720`, or `PNEUMATIC_VIEWPORT`
    pub viewport: pneumatic::ViewportSetting,
    /// environment variable holding the connection string for [`TestContext::sql_query`]
    /// and friends (default `PNEUMATIC_MSSQL`)
    pub sql_env: String,
    /// when SQL steps may change data (off unless `--sql-allow-writes`); see
    /// [`pneumatic::sqlsteps`]
    pub sql_write: pneumatic::sqlsteps::WritePolicy,
    /// the Mailpit web address for [`TestContext::wait_for_mail`] (default
    /// `http://127.0.0.1:8025`, or `PNEUMATIC_MAIL_URL`)
    pub mail_url: Option<String>,
    /// SMTP `host:port` for [`TestContext::send_mail`] (default `127.0.0.1:1025`)
    pub smtp: Option<String>,
    /// allow an SMTP host other than this computer
    pub smtp_allow_remote: bool,
    /// where [`TestContext::files`] keeps backups of the files tests change
    pub file_backups: PathBuf,
}

/// A change to the heal approvals or the quarantine, made instead of a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Manage {
    ApproveHeal(String),
    RejectHeal(String),
    HealList,
    QuarantineAdd(String),
    ReleaseQuarantine(String),
    QuarantineList,
    /// add a known issue for this test (ticket and pattern from the `known_issue_*` options)
    KnownIssueAdd(String),
    /// remove the known issues of this test or ticket
    KnownIssueRemove(String),
    KnownIssueList,
}

/// One project: a name, its own options, and the role its tests sign in as.
#[derive(Debug, Clone)]
pub struct Project {
    pub name: String,
    pub role: Option<String>,
    pub config: Box<Config>,
}

impl Default for Config {
    fn default() -> Self {
        let cpus = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(2);
        Self {
            workers: (cpus / 2).max(1),
            retries: 0,
            timeout: Duration::from_secs(30),
            grep: None,
            grep_invert: None,
            filters: Vec::new(),
            exact: false,
            tags: Vec::new(),
            skip_tags: Vec::new(),
            shard: None,
            max_failures: 0,
            list: false,
            trace: TraceMode::RetainOnFailure,
            screenshot: ScreenshotMode::OnlyOnFailure,
            video: pneumatic::VideoMode::Off,
            output: PathBuf::from("test-results"),
            junit: None,
            html: None,
            sarif: None,
            sarif_file_location: None,
            sarif_category: None,
            proxy: None,
            json: None,
            headed: false,
            channel: None,
            executable: None,
            base_url: None,
            storage_state: None,
            update_snapshots: false,
            scans: Vec::new(),
            fail_on: Some(Severity::High),
            patterns: None,
            no_sandbox: false,
            quiet: false,
            name: "pneumatic_test".into(),
            memory: MemoryLimits::from_env(),
            browsers: None,
            recycle_after: 0,
            browser_max_mb: None,
            history: Some(PathBuf::from(".pneumatic_test/history.json")),
            history_keep: 50,
            firefox: false,
            webkit: false,
            projects: Vec::new(),
            project_filter: Vec::new(),
            config_file: None,
            self_heal: false,
            fingerprints: PathBuf::from(healing::DEFAULT_FINGERPRINTS),
            fail_on_drift: false,
            features: None,
            features_record: None,
            redesign: false,
            sources: Vec::new(),
            heal_auto_accept: None,
            heal_approvals: PathBuf::from(healing::DEFAULT_APPROVALS),
            quarantine: false,
            quarantine_file: PathBuf::from(quarantine::DEFAULT_FILE),
            quarantine_release_after: quarantine::DEFAULT_RELEASE_AFTER,
            known_issues: PathBuf::from(pneumatic::known_issues::DEFAULT_FILE),
            use_known_issues: true,
            strict_known_issues: false,
            known_issue_ticket: None,
            known_issue_match: None,
            known_issue_summary: None,
            known_issue_expires: None,
            resume: false,
            health_url: None,
            breaker: breaker::DEFAULT_LIMIT,
            retry_policy: RetryPolicy::Smart,
            order: Order::Longest,
            heartbeat: None,
            heartbeat_every: None,
            zabbix_server: None,
            zabbix_host: None,
            test_data: PathBuf::from(testdata::DEFAULT_LEDGER),
            keep_data: false,
            manage: Vec::new(),
            memory_report: true,
            low_memory: false,
            viewport: pneumatic::ViewportSetting::default(),
            sql_env: "PNEUMATIC_MSSQL".into(),
            sql_write: pneumatic::sqlsteps::WritePolicy::default(),
            mail_url: None,
            smtp: None,
            smtp_allow_remote: false,
            file_backups: PathBuf::from(steps::DEFAULT_FILE_BACKUPS),
        }
    }
}

pub const HELP: &str = "pneumatic_test runner options (after `cargo test --test NAME --`):
  --workers N            parallel workers (default: half the CPUs)
  --retries N            retry failed tests; a pass on retry is reported as flaky
  --timeout SECS         per-test timeout (default 30)
  --grep REGEX           run tests whose title (name and @tags) matches
  --grep-invert REGEX    skip tests whose title matches
  --tag TAG              only tests with this tag (repeat for any of several)
  --skip-tag TAG         leave out tests with this tag
  --shard I/N            run the I-th of N slices (for CI matrices)
  --max-failures N       stop after N failed tests
  --list                 list the tests that would run, then exit
  --trace MODE           off | on | retain-on-failure (default) | on-first-retry
  --screenshot MODE      off | on | only-on-failure (default)
  --video MODE           off (default) | on | retain-on-failure: an .avi of the first page
                         in DIR/videos (Chrome and Edge)
  --output DIR           traces, screenshots and snapshot diffs (default test-results)
  --html PATH            HTML report (default DIR/report.html)
  --junit PATH           JUnit XML for CI
  --json PATH            results as JSON
  --sarif PATH           security findings (scans and checks the tests record) as SARIF
                         2.1.0, for GitHub code scanning or DefectDojo
  --sarif-file-location test|PATH[:LINE]
                         point SARIF results at a repository file instead of the page
                         URL, so GitHub code scanning can show them: `test` = the test's
                         own source file, or a file such as src/Program.cs
  --sarif-category NAME  SARIF category (automationDetails.id), to keep analyses apart
  --proxy URL            send all browser traffic through a proxy such as OWASP ZAP or
                         Burp (http://127.0.0.1:8080; env PNEUMATIC_PROXY); localhost included
  --headed               show the browser
  --browser NAME         chrome, msedge, chromium, chrome-headless-shell, chrome-beta...
                         firefox or webkit (tests use t.any_page(); no traces, scans,
                         mocks or roles; webkit needs WebKitWebDriver or safaridriver)
  --executable PATH      browser binary (wins over --browser)
  --base-url URL         used by t.goto(\"/path\") (env PNEUMATIC_BASE_URL)
  --storage-state PATH   saved login to load into every test (treat it as a secret)
  --update-snapshots     accept current screenshots as the new baselines
  --scans LIST           passive scans after each test: security, sensitive, overshare,
                         leaks, a11y, all or none (default none)
  --fail-on SEVERITY     fail a test on a finding at or above: info, low, medium, high
                         (default) or none
  --patterns FILE        personal-data pattern file for the sensitive scan
  --no-sandbox           needed when running as root in a container
  --memory-aware on|off  fewer workers, and a pause before new tests, when free memory is
                         low (default on; env PNEUMATIC_MEMORY_AWARE)
  --min-free-mb MB       memory to leave free for everything else (default 1024;
                         env PNEUMATIC_MIN_FREE_MB)
  --worker-mb MB         memory one worker's browser needs (default 500; env PNEUMATIC_WORKER_MB)
  --memory-wait SECS     longest pause for memory before a test starts anyway (default 120;
                         env PNEUMATIC_MEMORY_WAIT_S)
  --viewport SCREEN      the screen pages run on: WIDTHxHEIGHT[@SCALE][,zoom=Z], e.g.
                         1280x720 (default), 1280x720@1.5 (display scaling 150%),
                         1366x768@1.25,zoom=110%, or native for the window as it is
                         (env PNEUMATIC_VIEWPORT; a test can set its own with
                         Test::viewport). Clicks and ocr= boxes are in CSS pixels, so
                         they land the same at every setting
  --low-memory           the low-memory profile: one shared browser (each test still gets a
                         fresh context), the headless shell when installed and no --browser
                         is given, memory saver flags, at most 2 renderer processes; no GPU,
                         so WebGL pages do not work. See docs/low-memory.md
  --memory-report on|off sample every browser process during the run and write memory.json
                         and memory.md in the output folder: peak, per process kind, per
                         browser and per test (default on)
  --browsers N           browsers shared by the workers (default: one per worker); each
                         test still gets its own context, so fewer browsers save memory
  --recycle-after N      replace a browser after N tests (default 0: never)
  --browser-max-mb MB    replace a browser whose processes use more than MB
  --history PATH|none    test history for flaky, broken and slower-than-usual tests
                         (default .pneumatic_test/history.json)
  --history-keep N       runs kept per test in the history (default 50)
  --config PATH|none     options file (default pneumatic.toml here or in the package
                         folder; env PNEUMATIC_CONFIG); its [[project]]s each run the suite
  --project NAME         run only this project (repeat for several)
  --self-heal            when a selector matches nothing, use the one clear lookalike
                         (same role, label or text) and report it as drift; checked
                         against the feature inventory first, so a missing feature is
                         never healed
  --fingerprints FILE    saved element fingerprints (default .pneumatic/fingerprints.json;
                         learned from green runs)
  --fail-on-drift        fail a test whose selectors had to be healed
  --features FILE        feature inventory of the version the tests were written for
                         (default .pneumatic/features.json when healing)
  --features-record FILE capture the features of every page the tests open, merged into FILE
  --redesign             baseline run on a new UI: no learning; sorts failures into moved,
                         renamed, flow changed and missing features, and writes
                         DIR/redesign/ with a report and a locator patch (never applied)
  --sources DIR          where the patch and locator lint look (repeat; default tests, src)
  --heal-auto-accept X   heals scoring at least X (default 0.9) are accepted on their own;
                         lower ones (down to the 0.8 minimum) let the test go on but fail
                         it until a person approves the heal
  --heal-approvals FILE  heal approval queue (default .pneumatic/heal-approvals.json)
  --approve-heal ID|all  approve a waiting heal (repeat), then exit
  --reject-heal ID|all   reject a waiting heal: it is never made again; then exit
  --heal-list            list heals waiting for approval, then exit
  --quarantine           park known-flaky tests: a test that passes only on a retry, or
                         that the history calls flaky, is parked; its failures are
                         reported (JUnit skipped, HTML, console) but do not fail the run
  --quarantine-file FILE the quarantine list (default .pneumatic/quarantine.json)
  --quarantine-release-after N
                         clean first-try passes in a row that release a parked test
                         (default 10; 0: only by hand)
  --quarantine-add NAME  park a test by hand, then exit
  --release-quarantine NAME|all
                         release parked tests, then exit
  --quarantine-list      list parked tests, then exit
  --known-issues FILE    known issues: failures with a ticket that are reported as
                         known_issue and do not fail the run while they fail the way the
                         entry says (default .pneumatic/known-issues.json, read if present)
  --no-known-issues      ignore the known-issues list
  --strict-known-issues  a known issue whose test passes fails the run (remove the entry)
  --known-issue-add NAME add a known issue for a test, then exit; with
                         --known-issue-ticket KEY (required), --known-issue-match REGEX
                         (default: the test's last failure in the journal, numbers
                         generalised), --known-issue-summary TEXT and
                         --known-issue-expires DATE|30d|never (default 90d)
  --known-issue-remove NAME|TICKET
                         remove known issues of a test or ticket, then exit
  --known-issues-list    list known issues, then exit
  --health-url URL       asked before the run and when the breaker counts enough failures;
                         no answer or a 5xx means the application is down
  --breaker N            stop after N failures in a row that look like the application or
                         the machine (and a failed health check): the rest are reported as
                         blocked and the run exits 1 (default 5; 0: never)
  --retry-policy smart|all
                         smart (default): --retries are not used on failures triage calls
                         a real bug, missing feature, changed flow, UI change or test
                         problem; all: retry every failure
  --order longest|declared
                         longest (default): with several workers, start the tests the
                         history says take longest first; declared: as registered
  --heartbeat FILE       write a JSON heartbeat at the start, while running and at the end
  --heartbeat-every S    seconds between heartbeats (default 60)
  --zabbix-server HOST[:PORT]
                         send the heartbeat to the trapper item pneumatic.runner.heartbeat
  --zabbix-host NAME     the host name in Zabbix (default this computer's name)
  --test-data FILE       ledger of test data the tests create (default
                         .pneumatic_test/test-data.jsonl); see Runner::cleanup
  --keep-data            leave this run's test data (the next run's sweeper removes it)
  --sql-env NAME         environment variable with the SQL Server connection string for
                         t.sql_query and friends (default PNEUMATIC_MSSQL)
  --sql-allow-writes     let SQL steps change data (t.sql_execute, t.sql_script, t.sql_setup);
                         off by default: queries are read-only
  --sql-write-server H   allow writes only on this server (repeat or comma-separate)
  --sql-write-database D allow writes only in this database (repeat or comma-separate)
  --mail-url URL         Mailpit web address for t.wait_for_mail (default
                         http://127.0.0.1:8025, or PNEUMATIC_MAIL_URL)
  --smtp HOST:PORT       SMTP server for t.send_mail (default 127.0.0.1:1025)
  --smtp-allow-remote    allow an SMTP server that is not this computer
  --file-backups DIR     backups of files tests change with t.files() (default
                         .pneumatic/file-backups); restored at the end of each test
  --resume               finish an interrupted run: keep the results in DIR/journal.jsonl
                         and run only the tests that had not finished
  --update-baselines     same as --update-snapshots: rewrite visual baselines on purpose
Positional arguments filter by substring like cargo test; --exact matches whole names.";

impl Config {
    /// Parse runner arguments, on top of the config file's options (see [`configfile`]).
    /// Arguments that libtest passes (`--nocapture`, `--color`...) are accepted and ignored
    /// so `cargo test` invocations keep working.
    pub fn parse(args: &[String]) -> Result<Config> {
        if args.iter().any(|a| a == "-h" || a == "--help") {
            bail!("{HELP}");
        }
        let file = match configfile::locate(args)? {
            Some(p) => configfile::load(&p)?,
            None => configfile::FileConfig::default(),
        };
        let cli = configfile::strip_config_arg(args);
        let joined = |extra: &[String]| -> Vec<String> {
            file.args
                .iter()
                .chain(extra)
                .chain(cli.iter())
                .cloned()
                .collect()
        };
        let mut c = Config::parse_args(&joined(&[]))?;
        c.config_file = file.path.clone();
        for p in &file.projects {
            let mut pc = Config::parse_args(&joined(&p.args))
                .with_context(|| format!("project {:?}", p.name))?;
            pc.config_file = file.path.clone();
            c.projects.push(Project {
                name: p.name.clone(),
                role: p.role.clone(),
                config: Box::new(pc),
            });
        }
        for want in &c.project_filter {
            if !c.projects.iter().any(|p| &p.name == want) {
                let names: Vec<&str> = c.projects.iter().map(|p| p.name.as_str()).collect();
                bail!(
                    "--project {want}: no such project (projects: {})",
                    if names.is_empty() {
                        "none; add [[project]] tables to pneumatic.toml".to_string()
                    } else {
                        names.join(", ")
                    }
                );
            }
        }
        Ok(c)
    }

    /// Parse runner arguments alone (no config file).
    pub fn parse_args(args: &[String]) -> Result<Config> {
        let mut c = Config::default();
        if let Some(v) = pneumatic::ViewportSetting::from_env() {
            c.viewport = v?;
        }
        if let Ok(u) = std::env::var("PNEUMATIC_BASE_URL")
            && !u.is_empty()
        {
            c.base_url = Some(u);
        }
        if let Ok(u) = std::env::var("PNEUMATIC_MAIL_URL")
            && !u.is_empty()
        {
            c.mail_url = Some(u);
        }
        let mut html_set = false;
        let mut i = 0;
        let val = |i: &mut usize, flag: &str| -> Result<String> {
            *i += 1;
            args.get(*i)
                .cloned()
                .ok_or_else(|| anyhow!("{flag} needs a value"))
        };
        while i < args.len() {
            let a = args[i].as_str();
            // --flag=value
            let (flag, inline) = match a.split_once('=') {
                Some((f, v)) if f.starts_with("--") => (f, Some(v.to_string())),
                _ => (a, None),
            };
            let get = |i: &mut usize| -> Result<String> {
                match &inline {
                    Some(v) => Ok(v.clone()),
                    None => val(i, flag),
                }
            };
            match flag {
                "-h" | "--help" => bail!("{HELP}"),
                "--workers" | "-j" | "--test-threads" => {
                    c.workers = get(&mut i)?.parse().context("--workers")?;
                    c.workers = c.workers.max(1);
                }
                "--retries" => c.retries = get(&mut i)?.parse().context("--retries")?,
                "--timeout" => {
                    let s: f64 = get(&mut i)?.parse().context("--timeout")?;
                    c.timeout = Duration::from_secs_f64(s.max(0.001));
                }
                "--grep" | "-g" => c.grep = Some(regex::Regex::new(&get(&mut i)?)?),
                "--grep-invert" => c.grep_invert = Some(regex::Regex::new(&get(&mut i)?)?),
                "--tag" => c
                    .tags
                    .push(get(&mut i)?.trim_start_matches('@').to_string()),
                "--skip-tag" => c
                    .skip_tags
                    .push(get(&mut i)?.trim_start_matches('@').to_string()),
                "--shard" => {
                    let s = get(&mut i)?;
                    let (a, b) = s
                        .split_once('/')
                        .ok_or_else(|| anyhow!("--shard wants I/N, like 1/3"))?;
                    let (a, b): (usize, usize) = (a.parse()?, b.parse()?);
                    if a == 0 || b == 0 || a > b {
                        bail!("--shard {s}: I must be between 1 and N");
                    }
                    c.shard = Some((a, b));
                }
                "--max-failures" | "-x" => {
                    c.max_failures = if flag == "-x" {
                        1
                    } else {
                        get(&mut i)?.parse()?
                    }
                }
                "--list" => c.list = true,
                "--trace" => {
                    let s = get(&mut i)?;
                    c.trace = TraceMode::parse(&s).ok_or_else(|| anyhow!("--trace {s}"))?;
                }
                "--video" => {
                    let s = get(&mut i)?;
                    c.video = pneumatic::VideoMode::parse(&s)
                        .ok_or_else(|| anyhow!("--video {s}: use off, on or retain-on-failure"))?;
                }
                "--screenshot" => {
                    let s = get(&mut i)?;
                    c.screenshot =
                        ScreenshotMode::parse(&s).ok_or_else(|| anyhow!("--screenshot {s}"))?;
                }
                "--output" => c.output = PathBuf::from(get(&mut i)?),
                "--html" => {
                    let s = get(&mut i)?;
                    html_set = true;
                    c.html = if s == "none" { None } else { Some(s.into()) };
                }
                "--junit" => c.junit = Some(PathBuf::from(get(&mut i)?)),
                "--sarif" => c.sarif = Some(PathBuf::from(get(&mut i)?)),
                "--sarif-file-location" => {
                    c.sarif_file_location = Some(SarifLocation::parse(&get(&mut i)?)?)
                }
                "--sarif-category" => c.sarif_category = Some(get(&mut i)?),
                "--proxy" => c.proxy = Some(get(&mut i)?),
                "--json" => c.json = Some(PathBuf::from(get(&mut i)?)),
                "--headed" => c.headed = true,
                "--browser" | "--channel" => {
                    let v = get(&mut i)?;
                    let name = v.trim().to_ascii_lowercase();
                    c.firefox = name == "firefox";
                    c.webkit = matches!(name.as_str(), "webkit" | "safari");
                    c.channel = if c.firefox || c.webkit {
                        None
                    } else {
                        Some(Channel::parse(&v)?)
                    };
                }
                "--executable" => {
                    let v = get(&mut i)?;
                    if pneumatic::firefox::is_firefox(&v) {
                        c.firefox = true;
                    } else if pneumatic::webkit::is_webkit(&v) {
                        c.webkit = true;
                    }
                    c.executable = Some(PathBuf::from(v));
                }
                "--project" => c.project_filter.push(get(&mut i)?),
                "--config" => {
                    get(&mut i)?;
                }
                "--base-url" => c.base_url = Some(get(&mut i)?),
                "--storage-state" => c.storage_state = Some(PathBuf::from(get(&mut i)?)),
                "--update-snapshots" | "--update-baselines" | "-u" => c.update_snapshots = true,
                "--scans" => c.scans = ScanKind::parse_list(&get(&mut i)?)?,
                "--fail-on" => c.fail_on = scans::parse_gate(&get(&mut i)?)?,
                "--patterns" => c.patterns = Some(PathBuf::from(get(&mut i)?)),
                "--no-sandbox" => c.no_sandbox = true,
                "--low-memory" => c.low_memory = true,
                "--viewport" => {
                    let v = get(&mut i)?;
                    c.viewport = v.parse().with_context(|| format!("--viewport {v}"))?;
                }
                "--memory-report" => {
                    let s = get(&mut i)?;
                    c.memory_report = match s.to_ascii_lowercase().as_str() {
                        "on" | "true" | "1" | "yes" => true,
                        "off" | "false" | "0" | "no" => false,
                        _ => bail!("--memory-report wants on or off, not {s}"),
                    };
                }
                "--memory-aware" => {
                    let s = get(&mut i)?;
                    c.memory.enabled = match s.to_ascii_lowercase().as_str() {
                        "on" | "true" | "1" | "yes" => true,
                        "off" | "false" | "0" | "no" => false,
                        _ => bail!("--memory-aware wants on or off, not {s}"),
                    };
                }
                "--min-free-mb" => {
                    let v: f64 = get(&mut i)?.parse().context("--min-free-mb")?;
                    c.memory.reserve_mb = v.max(0.0);
                }
                "--worker-mb" => {
                    let v: f64 = get(&mut i)?.parse().context("--worker-mb")?;
                    c.memory.per_worker_mb = v.max(1.0);
                }
                "--memory-wait" => {
                    let v: f64 = get(&mut i)?.parse().context("--memory-wait")?;
                    c.memory.max_wait = Duration::from_secs_f64(v.max(0.0));
                }
                "--browsers" => {
                    let n: usize = get(&mut i)?.parse().context("--browsers")?;
                    c.browsers = Some(n.max(1));
                }
                "--recycle-after" => {
                    c.recycle_after = get(&mut i)?.parse().context("--recycle-after")?
                }
                "--browser-max-mb" => {
                    let v: f64 = get(&mut i)?.parse().context("--browser-max-mb")?;
                    c.browser_max_mb = (v > 0.0).then_some(v);
                }
                "--history" => {
                    let v = get(&mut i)?;
                    c.history = if matches!(v.as_str(), "none" | "off") {
                        None
                    } else {
                        Some(PathBuf::from(v))
                    };
                }
                "--history-keep" => {
                    let n: usize = get(&mut i)?.parse().context("--history-keep")?;
                    c.history_keep = n.max(1);
                }
                "--name" => c.name = get(&mut i)?,
                "--self-heal" => c.self_heal = true,
                "--fingerprints" => c.fingerprints = PathBuf::from(get(&mut i)?),
                "--fail-on-drift" => c.fail_on_drift = true,
                "--features" => c.features = Some(PathBuf::from(get(&mut i)?)),
                "--features-record" => c.features_record = Some(PathBuf::from(get(&mut i)?)),
                "--redesign" => c.redesign = true,
                "--sources" => c.sources.push(PathBuf::from(get(&mut i)?)),
                "--heal-auto-accept" => {
                    let v = get(&mut i)?;
                    let x: f64 = v
                        .parse()
                        .ok()
                        .filter(|x: &f64| (0.0..=1.0).contains(x))
                        .with_context(|| format!("--heal-auto-accept {v}: a score 0 to 1"))?;
                    c.heal_auto_accept = Some(x);
                }
                "--heal-approvals" => c.heal_approvals = PathBuf::from(get(&mut i)?),
                "--approve-heal" => c.manage.push(Manage::ApproveHeal(get(&mut i)?)),
                "--reject-heal" => c.manage.push(Manage::RejectHeal(get(&mut i)?)),
                "--heal-list" => c.manage.push(Manage::HealList),
                "--quarantine" => c.quarantine = true,
                "--quarantine-file" => c.quarantine_file = PathBuf::from(get(&mut i)?),
                "--quarantine-release-after" => {
                    let v = get(&mut i)?;
                    c.quarantine_release_after = v.parse().with_context(|| {
                        format!("--quarantine-release-after {v}: a whole number")
                    })?;
                }
                "--known-issues" => c.known_issues = PathBuf::from(get(&mut i)?),
                "--no-known-issues" => c.use_known_issues = false,
                "--strict-known-issues" => c.strict_known_issues = true,
                "--known-issue-add" => c.manage.push(Manage::KnownIssueAdd(get(&mut i)?)),
                "--known-issue-remove" => c.manage.push(Manage::KnownIssueRemove(get(&mut i)?)),
                "--known-issues-list" => c.manage.push(Manage::KnownIssueList),
                "--known-issue-ticket" => c.known_issue_ticket = Some(get(&mut i)?),
                "--known-issue-match" => c.known_issue_match = Some(get(&mut i)?),
                "--known-issue-summary" => c.known_issue_summary = Some(get(&mut i)?),
                "--known-issue-expires" => c.known_issue_expires = Some(get(&mut i)?),
                "--resume" => c.resume = true,
                "--health-url" => c.health_url = Some(get(&mut i)?),
                "--breaker" => {
                    let v = get(&mut i)?;
                    c.breaker = v
                        .parse()
                        .with_context(|| format!("--breaker {v}: a whole number (0: off)"))?;
                }
                "--retry-policy" => {
                    c.retry_policy = match get(&mut i)?.as_str() {
                        "smart" => RetryPolicy::Smart,
                        "all" => RetryPolicy::All,
                        v => bail!("--retry-policy {v}: smart or all"),
                    }
                }
                "--order" => {
                    c.order = match get(&mut i)?.as_str() {
                        "longest" => Order::Longest,
                        "declared" => Order::Declared,
                        v => bail!("--order {v}: longest or declared"),
                    }
                }
                "--heartbeat" => c.heartbeat = Some(PathBuf::from(get(&mut i)?)),
                "--heartbeat-every" => {
                    let v = get(&mut i)?;
                    let s: f64 = v
                        .parse()
                        .with_context(|| format!("--heartbeat-every {v}: seconds"))?;
                    c.heartbeat_every = Some(Duration::from_secs_f64(s.max(1.0)));
                }
                "--zabbix-server" => c.zabbix_server = Some(get(&mut i)?),
                "--zabbix-host" => c.zabbix_host = Some(get(&mut i)?),
                "--test-data" => c.test_data = PathBuf::from(get(&mut i)?),
                "--keep-data" => c.keep_data = true,
                "--sql-env" => c.sql_env = get(&mut i)?,
                "--sql-allow-writes" => c.sql_write.allow_writes = true,
                "--sql-write-server" => c.sql_write.servers.extend(
                    get(&mut i)?
                        .split(',')
                        .map(|v| v.trim().to_string())
                        .filter(|v| !v.is_empty()),
                ),
                "--sql-write-database" => c.sql_write.databases.extend(
                    get(&mut i)?
                        .split(',')
                        .map(|v| v.trim().to_string())
                        .filter(|v| !v.is_empty()),
                ),
                "--mail-url" => c.mail_url = Some(get(&mut i)?),
                "--smtp" => c.smtp = Some(get(&mut i)?),
                "--smtp-allow-remote" => c.smtp_allow_remote = true,
                "--file-backups" => c.file_backups = PathBuf::from(get(&mut i)?),
                "--quarantine-add" => c.manage.push(Manage::QuarantineAdd(get(&mut i)?)),
                "--release-quarantine" => c.manage.push(Manage::ReleaseQuarantine(get(&mut i)?)),
                "--quarantine-list" => c.manage.push(Manage::QuarantineList),
                "--exact" => c.exact = true,
                "-q" | "--quiet" => c.quiet = true,
                // libtest flags that take a value
                "--color" | "--format" | "-Z" | "--logfile" | "--skip" | "--report-time" => {
                    if inline.is_none() && !matches!(flag, "--report-time") {
                        i += 1;
                    }
                }
                // libtest flags without a value
                "--nocapture" | "--no-capture" | "--show-output" | "--ignored"
                | "--include-ignored" | "--test" | "--bench" | "--no-fail-fast" => {}
                f if f.starts_with('-') => bail!("unknown option {f}\n\n{HELP}"),
                f => c.filters.push(f.to_string()),
            }
            i += 1;
        }
        if !html_set {
            c.html = Some(c.output.join("report.html"));
        }
        if c.low_memory {
            c.apply_low_memory();
        }
        Ok(c)
    }

    /// The `--low-memory` profile's choices that are not launch flags: one shared browser
    /// unless `--browsers` says otherwise, and the headless shell when it is installed and
    /// no browser was named.
    fn apply_low_memory(&mut self) {
        if self.browsers.is_none() {
            self.browsers = Some(1);
        }
        if self.channel.is_none()
            && self.executable.is_none()
            && !self.firefox
            && !self.webkit
            && !self.headed
            && std::env::var_os("PNEUMATIC_CHROME").is_none()
            && std::env::var_os("PNEUMATIC_CHANNEL").is_none()
            && pneumatic::channel::find(Channel::HeadlessShell).is_some()
        {
            self.channel = Some(Channel::HeadlessShell);
        }
    }

    /// Does `test` pass the filters (not counting `--shard`)?
    pub fn selects(&self, test: &Test) -> bool {
        let title = test.title();
        if !self.filters.is_empty()
            && !self.filters.iter().any(|f| {
                if self.exact {
                    test.name == *f
                } else {
                    test.name.contains(f.as_str())
                }
            })
        {
            return false;
        }
        if let Some(g) = &self.grep
            && !g.is_match(&title)
        {
            return false;
        }
        if let Some(g) = &self.grep_invert
            && g.is_match(&title)
        {
            return false;
        }
        if !self.tags.is_empty() && !self.tags.iter().any(|t| test.tags.contains(t)) {
            return false;
        }
        !self.skip_tags.iter().any(|t| test.tags.contains(t))
    }

    /// The tests that will run, in order, after filters and `--shard`.
    pub fn select<'a>(&self, tests: &'a [Test]) -> Vec<&'a Test> {
        let picked: Vec<&Test> = tests.iter().filter(|t| self.selects(t)).collect();
        match self.shard {
            None => picked,
            Some((i, n)) => picked
                .into_iter()
                .enumerate()
                .filter(|(k, _)| k % n == i - 1)
                .map(|(_, t)| t)
                .collect(),
        }
    }

    fn launch_options(&self) -> LaunchOptions {
        let opts = LaunchOptions {
            executable: self.executable.clone(),
            channel: self.channel,
            headless: !self.headed,
            no_sandbox: self.no_sandbox,
            proxy: self.proxy.clone(),
            viewport: match self.viewport.screen() {
                Some(s) => (s.width, s.height),
                None => LaunchOptions::default().viewport,
            },
            ..LaunchOptions::default()
        };
        if self.low_memory {
            opts.low_memory()
        } else {
            opts
        }
    }
}

// ------------------------------------------------------------------------------------------
// shared browsers

type BrowserPool = Pool<Driver>;
type FirefoxPool = Pool<Firefox>;

/// Memory a test's browser context takes in a browser it shares, MB: what each worker beyond
/// the browsers adds, for the memory plan.
const PER_CONTEXT_MB: f64 = 150.0;

fn browser_pool(size: usize, cfg: &Config) -> Arc<BrowserPool> {
    let opts = cfg.launch_options();
    Pool::new(
        size,
        Recycle {
            after_tests: cfg.recycle_after,
            max_mb: cfg.browser_max_mb,
        },
        Arc::new(move || {
            let opts = opts.clone();
            Box::pin(async move { Driver::launch(opts).await.context("launching the browser") })
        }),
        // a browser whose process exited or whose DevTools connection broke is replaced
        Arc::new(|d: &Driver| d.is_alive()),
        Arc::new(|d: &Driver| {
            let pid = d.chrome_pid()?;
            pneumatic::watchdog::usage_now(Some(pid))
                .ok()
                .map(|u| u.browser_mb)
        }),
        Arc::new(|d: Driver| {
            Box::pin(async move {
                let _ = d.close().await;
            })
        }),
    )
}

fn firefox_pool(size: usize, cfg: &Config) -> Arc<FirefoxPool> {
    let mut opts = cfg.launch_options();
    // Chrome-only choices Firefox refuses rather than ignores
    opts.channel = None;
    Pool::new(
        size,
        Recycle {
            after_tests: cfg.recycle_after,
            max_mb: cfg.browser_max_mb,
        },
        Arc::new(move || {
            let opts = opts.clone();
            Box::pin(async move { Firefox::launch(opts).await.context("launching Firefox") })
        }),
        Arc::new(|_f: &Firefox| true),
        Arc::new(|f: &Firefox| {
            let pid = f.pid()?;
            pneumatic::watchdog::usage_now(Some(pid))
                .ok()
                .map(|u| u.browser_mb)
        }),
        Arc::new(|f: Firefox| {
            Box::pin(async move {
                let _ = f.close().await;
            })
        }),
    )
}

/// The browsers a project's tests run in.
#[derive(Clone)]
enum Engine {
    Chrome(Arc<BrowserPool>),
    Firefox(Arc<FirefoxPool>),
    /// WebKit over WebDriver has one cookie jar per session, so each test starts its own
    WebKit(Arc<LaunchOptions>),
}

impl Engine {
    fn new(size: usize, cfg: &Config) -> Self {
        if cfg.webkit {
            let mut o = cfg.launch_options();
            o.channel = None;
            Engine::WebKit(Arc::new(o))
        } else if cfg.firefox {
            Engine::Firefox(firefox_pool(size, cfg))
        } else {
            Engine::Chrome(browser_pool(size, cfg))
        }
    }
    async fn close(&self) {
        match self {
            Engine::Chrome(p) => p.close().await,
            Engine::Firefox(p) => p.close().await,
            Engine::WebKit(_) => {}
        }
    }
    fn stats(&self) -> pool::PoolStats {
        match self {
            Engine::Chrome(p) => p.stats(),
            Engine::Firefox(p) => p.stats(),
            Engine::WebKit(_) => pool::PoolStats::default(),
        }
    }
    fn events(&self) -> Vec<String> {
        match self {
            Engine::Chrome(p) => p.events(),
            Engine::Firefox(p) => p.events(),
            Engine::WebKit(_) => Vec::new(),
        }
    }
    fn name(&self) -> &'static str {
        match self {
            Engine::Chrome(_) => "chromium",
            Engine::Firefox(_) => "firefox",
            Engine::WebKit(_) => "webkit",
        }
    }
}

enum Leased {
    Chrome(Lease<Driver>),
    Firefox(Lease<Firefox>),
}

// ------------------------------------------------------------------------------------------
// test context

/// A role's saved sign-in, made once per run (per project) by its setup function.
type RoleState = tokio::sync::OnceCell<std::result::Result<Arc<StorageState>, String>>;

struct Shared {
    config: Arc<Config>,
    scan_opts: Arc<ScanOptions>,
    storage: Option<Arc<StorageState>>,
    /// the project these tests run in, if the config file has projects
    project: Option<String>,
    /// the project's role, for tests that name none
    project_role: Option<String>,
    /// sign-in setup functions by role ([`Runner::role`])
    role_setups: Arc<HashMap<String, TestFn>>,
    role_states: HashMap<String, RoleState>,
    engine: Engine,
    /// the browser's version, read from the first browser a test leases
    browser_version: std::sync::OnceLock<String>,
    /// self-healing policy and what the run found (drift, features, failures)
    resilience: Arc<healing::Resilience>,
    /// the run's ID and the test data its tests created ([`TestContext::created`])
    ledger: Arc<testdata::Ledger>,
    /// how to remove each kind of test data ([`Runner::cleanup`])
    cleanups: Arc<HashMap<String, testdata::CleanupFn>>,
    /// tests the history calls flaky: `--retry-policy smart` retries them whatever triage says
    flaky_history: Arc<HashSet<String>>,
}

#[derive(Clone)]
enum Ctx {
    Chrome(BrowserContext),
    Firefox(FirefoxContext),
}

struct PageState {
    context: Option<Ctx>,
    pages: Vec<Arc<Tab>>,
    ff_pages: Vec<Arc<FirefoxTab>>,
    /// this test's own WebKit session and its pages
    webkit: Option<WebKit>,
    wk_pages: Vec<Arc<WebKitTab>>,
    /// contexts and pages opened with [`TestContext::page_as`]
    extra_contexts: Vec<Ctx>,
    extra_pages: Vec<Arc<Tab>>,
}

struct Inner {
    name: String,
    tags: Vec<String>,
    attempt: u32,
    worker: usize,
    dir: PathBuf,
    /// the sign-in role the test's pages start with
    role: Option<String>,
    /// the screen this test's pages run on, when it is not `--viewport`
    viewport: Mutex<Option<pneumatic::ViewportSetting>>,
    shared: Arc<Shared>,
    /// the browser this attempt runs in, leased from the pool on first use
    lease: tokio::sync::OnceCell<Leased>,
    state: tokio::sync::Mutex<PageState>,
    notes: Mutex<Vec<String>>,
    /// findings of security checks the test ran itself (see [`TestContext::record_findings`])
    checks: Mutex<Vec<(String, Finding)>>,
    values: Mutex<HashMap<std::any::TypeId, Arc<dyn Any + Send + Sync>>>,
    /// what the runner is doing for the test right now, when it is not a browser action
    phase: Mutex<Option<String>>,
    /// time spent waiting on a role's sign-in, which the test's timeout leaves out (the sign-in
    /// has a timeout of its own); see [`Untimed`]
    untimed: Mutex<Untimed>,
    /// a role's sign-in context: its browser's start is left out of its timeout
    untimed_launch: std::sync::atomic::AtomicBool,
    started: Instant,
    steps: Mutex<Vec<StepRecord>>,
    depth: std::sync::atomic::AtomicU32,
    /// failed soft assertions, in order
    soft: Mutex<Vec<String>>,
    /// test data this attempt created, removed when it ends
    created: Mutex<Vec<testdata::Record>>,
    /// command, SQL and file steps' undo work, run newest first when the attempt ends
    teardown: Mutex<Vec<steps::Deferred>>,
    /// files this attempt changed, put back when it ends
    files: Mutex<Option<pneumatic::files::FileSandbox>>,
    /// this attempt's SQL connection, opened on first use
    #[cfg(feature = "mssql")]
    sql: tokio::sync::Mutex<Option<pneumatic::sqlsteps::SqlSession>>,
    mail: std::sync::OnceLock<pneumatic::mail::MailCatcher>,
}

/// Clears the runner phase when the step that set it ends.
struct PhaseGuard<'a>(Option<&'a Mutex<Option<String>>>);

impl Drop for PhaseGuard<'_> {
    fn drop(&mut self) {
        if let Some(m) = self.0 {
            *m.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
    }
}

/// Runner work that a timeout does not count, because it has a limit of its own:
/// - in a test, waiting for a role's sign-in (the sign-in runs once per project, under its own
///   timeout, for every test that needs it; the test that happens to ask first should not pay
///   for it, or time out while it runs);
/// - in a role's sign-in, starting its browser (capped by the launch timeout). A test still
///   counts its own browser's start, so a slow start is diagnosed as `browser_startup`.
#[derive(Default)]
struct Untimed {
    /// guards alive now
    depth: u32,
    /// when the outermost guard alive now began
    since: Option<Instant>,
    /// finished untimed spans
    total: Duration,
}

impl Untimed {
    fn now_total(&self) -> Duration {
        self.total + self.since.map(|s| s.elapsed()).unwrap_or_default()
    }
}

/// Ends an untimed span when dropped (also when the test is cancelled inside it).
struct UntimedGuard<'a>(&'a Mutex<Untimed>);

impl Drop for UntimedGuard<'_> {
    fn drop(&mut self) {
        let mut u = self.0.lock().unwrap_or_else(|e| e.into_inner());
        u.depth = u.depth.saturating_sub(1);
        if u.depth == 0
            && let Some(s) = u.since.take()
        {
            u.total += s.elapsed();
        }
    }
}

/// Run `fut` within `budget`, not counting the time `t` spent in untimed runner work
/// ([`TestContext::untimed`]). `None`: the budget ran out.
async fn within_budget<F: Future>(t: &TestContext, budget: Duration, fut: F) -> Option<F::Output> {
    let mut fut = std::pin::pin!(fut);
    let start = tokio::time::Instant::now();
    loop {
        let deadline = start + budget + t.untimed_total();
        if let Ok(v) = tokio::time::timeout_at(deadline, fut.as_mut()).await {
            return Some(v);
        }
        // untimed work may have moved the deadline while we slept
        if start + budget + t.untimed_total() <= tokio::time::Instant::now() {
            return None;
        }
    }
}

/// Closes a step's record when its future is dropped before it finished (the test timed out
/// or stopped inside it), so the report shows where.
struct StepGuard<'a> {
    inner: &'a Inner,
    index: usize,
    started: Instant,
    done: bool,
}

impl Drop for StepGuard<'_> {
    fn drop(&mut self) {
        self.inner
            .depth
            .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        if self.done {
            return;
        }
        if let Ok(mut s) = self.inner.steps.lock()
            && let Some(rec) = s.get_mut(self.index)
        {
            rec.duration_s = self.started.elapsed().as_secs_f64();
            rec.passed = false;
            rec.error = Some("did not finish: the test stopped here (timeout or cancelled)".into());
        }
    }
}

/// What a test gets: its page(s), name, output folder and a few helpers. Cheap to clone.
#[derive(Clone)]
pub struct TestContext(Arc<Inner>);

impl TestContext {
    #[allow(clippy::too_many_arguments)]
    fn create(
        name: &str,
        tags: Vec<String>,
        attempt: u32,
        worker: usize,
        dir: PathBuf,
        role: Option<String>,
        shared: Arc<Shared>,
    ) -> Self {
        TestContext(Arc::new(Inner {
            name: name.to_string(),
            tags,
            attempt,
            worker,
            dir,
            role,
            viewport: Mutex::new(None),
            shared,
            lease: tokio::sync::OnceCell::new(),
            state: tokio::sync::Mutex::new(PageState {
                context: None,
                pages: Vec::new(),
                ff_pages: Vec::new(),
                webkit: None,
                wk_pages: Vec::new(),
                extra_contexts: Vec::new(),
                extra_pages: Vec::new(),
            }),
            notes: Mutex::new(Vec::new()),
            checks: Mutex::new(Vec::new()),
            values: Mutex::new(HashMap::new()),
            phase: Mutex::new(None),
            untimed: Mutex::new(Untimed::default()),
            untimed_launch: std::sync::atomic::AtomicBool::new(false),
            started: Instant::now(),
            steps: Mutex::new(Vec::new()),
            depth: std::sync::atomic::AtomicU32::new(0),
            soft: Mutex::new(Vec::new()),
            created: Mutex::new(Vec::new()),
            teardown: Mutex::new(Vec::new()),
            files: Mutex::new(None),
            #[cfg(feature = "mssql")]
            sql: tokio::sync::Mutex::new(None),
            mail: std::sync::OnceLock::new(),
        }))
    }

    pub fn name(&self) -> &str {
        &self.0.name
    }

    /// This run's ID (`r20261218-165242-1a2b`), also in `PNEUMATIC_RUN_ID`: put it in the
    /// test data a test creates, so a person (or a sweeper) can tell whose it is.
    pub fn run_id(&self) -> &str {
        self.0.shared.ledger.run_id()
    }

    /// A name unique in this run that carries its ID: `Test Patient r20261218-165242-1a2b-7`.
    pub fn unique(&self, prefix: &str) -> String {
        self.0.shared.ledger.unique(prefix)
    }

    /// Say that the test created a record. It is written to the test-data ledger at once and
    /// removed with the [`Runner::cleanup`] for its kind when the attempt ends; if the run
    /// dies first, the next run's sweeper removes it (see [`testdata`]).
    pub fn created(&self, kind: &str, id: &str) {
        match self.0.shared.ledger.created(&self.0.name, kind, id) {
            Ok(r) => {
                if let Ok(mut v) = self.0.created.lock() {
                    v.push(r);
                }
            }
            Err(e) => self.annotate(&format!(
                "test data: could not write {kind} {id} to the ledger ({e:#}); it will not be \
                 cleaned up"
            )),
        }
    }
    pub fn tags(&self) -> &[String] {
        &self.0.tags
    }
    /// 0 for the first run, 1 for the first retry...
    pub fn attempt(&self) -> u32 {
        self.0.attempt
    }
    pub fn worker_index(&self) -> usize {
        self.0.worker
    }
    pub fn config(&self) -> &Config {
        &self.0.shared.config
    }
    /// The project this test runs in (`[[project]]` in pneumatic.toml), if any.
    pub fn project(&self) -> Option<&str> {
        self.0.shared.project.as_deref()
    }
    /// The sign-in role this test's pages start with, if any.
    pub fn role(&self) -> Option<&str> {
        self.0.role.as_deref()
    }
    /// `chromium` or `firefox`.
    pub fn engine(&self) -> &'static str {
        self.0.shared.engine.name()
    }
    /// This test's own folder for files it writes (`test-results/<name>/`).
    pub fn output_dir(&self) -> &Path {
        &self.0.dir
    }
    /// A path inside [`TestContext::output_dir`], creating the folder.
    pub fn output_path(&self, file: &str) -> Result<PathBuf> {
        std::fs::create_dir_all(&self.0.dir)?;
        Ok(self.0.dir.join(file))
    }
    pub fn base_url(&self) -> Option<&str> {
        self.0.shared.config.base_url.as_deref()
    }
    /// Resolve `path` against `--base-url` (absolute URLs pass through).
    pub fn url(&self, path: &str) -> String {
        join_url(self.base_url(), path)
    }
    /// Add a line to this test's result (shown in the HTML and JUnit reports).
    pub fn annotate(&self, line: &str) {
        if let Ok(mut n) = self.0.notes.lock() {
            n.push(line.to_string());
        }
    }
    /// Add the findings of a security check the test ran itself (`idor::check`,
    /// `csrf::check`...): they are listed with the result, gated by `--fail-on` like the
    /// scans, and written to `--sarif`. `check` names them there (`idor`, `csrf`...).
    pub fn record_findings(&self, check: &str, report: &pneumatic::SecurityReport) {
        if let Ok(mut c) = self.0.checks.lock() {
            for f in &report.findings {
                let mut f = f.clone();
                if f.url.is_empty() {
                    f.url = report.url.clone();
                }
                c.push((check.to_string(), f));
            }
        }
    }
    /// Store a value for the rest of this test (and its hooks), one per type.
    pub fn set<T: Any + Send + Sync>(&self, v: T) {
        if let Ok(mut m) = self.0.values.lock() {
            m.insert(std::any::TypeId::of::<T>(), Arc::new(v));
        }
    }
    pub fn get<T: Any + Send + Sync>(&self) -> Option<Arc<T>> {
        let m = self.0.values.lock().ok()?;
        m.get(&std::any::TypeId::of::<T>())
            .cloned()
            .and_then(|v| v.downcast::<T>().ok())
    }

    // ---------- steps and soft assertions ----------

    /// A named step (Playwright's `test.step`): its time and outcome go to the report, the
    /// trace marks it, and an error names it (`step "Sign in": ...`). Steps nest.
    ///
    /// ```no_run
    /// # async fn demo(t: pneumatic_test::TestContext) -> anyhow::Result<()> {
    /// let page = t.page().await?;
    /// t.step("Sign in", async {
    ///     page.fill("label=Username", "qa.nurse").await?;
    ///     page.click("role=button[name=Sign in]").await
    /// }).await?;
    /// # Ok(()) }
    /// ```
    pub async fn step<T>(&self, title: &str, f: impl Future<Output = Result<T>>) -> Result<T> {
        let depth = self
            .0
            .depth
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let index = {
            let mut s = self.0.steps.lock().unwrap_or_else(|e| e.into_inner());
            s.push(StepRecord {
                title: title.to_string(),
                depth,
                start_s: self.0.started.elapsed().as_secs_f64(),
                duration_s: 0.0,
                passed: true,
                error: None,
                soft: false,
            });
            s.len() - 1
        };
        let started = Instant::now();
        let mut guard = StepGuard {
            inner: &self.0,
            index,
            started,
            done: false,
        };
        let r = f.await;
        let error = r.as_ref().err().map(|e| format!("{e:#}"));
        if let Ok(mut s) = self.0.steps.lock()
            && let Some(rec) = s.get_mut(index)
        {
            rec.duration_s = started.elapsed().as_secs_f64();
            rec.passed = r.is_ok();
            rec.error = error.clone();
        }
        guard.done = true;
        drop(guard);
        let page = self.0.state.lock().await.pages.first().cloned();
        if let Some(p) = page {
            p.trace_step(title, started, error).await;
        }
        r.with_context(|| format!("step \"{title}\""))
    }

    /// A soft assertion (Playwright's `expect.soft`): when `check` fails, the test goes on
    /// and fails at the end with every soft failure listed. Returns the value when it passed.
    ///
    /// ```no_run
    /// # async fn demo(t: pneumatic_test::TestContext) -> anyhow::Result<()> {
    /// # let page = t.page().await?;
    /// use pneumatic_test::expect;
    /// t.soft(expect(&page, "#allergies").to_contain_text("Penicillin")).await;
    /// t.soft(expect(&page, "#weight").to_have_text("72 kg")).await;
    /// # Ok(()) }
    /// ```
    pub async fn soft<T>(&self, check: impl Future<Output = Result<T>>) -> Option<T> {
        match check.await {
            Ok(v) => Some(v),
            Err(e) => {
                self.record_soft(format!("{e:#}"));
                None
            }
        }
    }

    /// A soft check on a plain condition: records `what` as failed when `ok` is false.
    pub fn soft_check(&self, ok: bool, what: &str) -> bool {
        if !ok {
            self.record_soft(what.to_string());
        }
        ok
    }

    /// Soft failures so far in this attempt.
    pub fn soft_failures(&self) -> Vec<String> {
        self.0.soft.lock().map(|s| s.clone()).unwrap_or_default()
    }

    fn record_soft(&self, msg: String) {
        let depth = self.0.depth.load(std::sync::atomic::Ordering::SeqCst);
        if let Ok(mut s) = self.0.steps.lock() {
            s.push(StepRecord {
                title: "soft assertion".into(),
                depth,
                start_s: self.0.started.elapsed().as_secs_f64(),
                duration_s: 0.0,
                passed: false,
                error: Some(msg.clone()),
                soft: true,
            });
        }
        if let Ok(mut s) = self.0.soft.lock() {
            s.push(msg);
        }
    }

    fn steps(&self) -> Vec<StepRecord> {
        self.0.steps.lock().map(|s| s.clone()).unwrap_or_default()
    }

    // ---------- browsers and pages ----------

    async fn lease(&self) -> Result<&Leased> {
        if let Some(l) = self.0.lease.get() {
            return Ok(l);
        }
        let _phase = self.phase("waiting for a browser from the pool or launching one");
        let _untimed = self
            .0
            .untimed_launch
            .load(std::sync::atomic::Ordering::SeqCst)
            .then(|| self.untimed());
        let shared = &self.0.shared;
        self.0
            .lease
            .get_or_try_init(|| async {
                Ok::<_, anyhow::Error>(match &shared.engine {
                    Engine::Chrome(p) => {
                        let l = p.lease().await?;
                        if shared.browser_version.get().is_none()
                            && let Ok(Ok(v)) = tokio::time::timeout(
                                Duration::from_secs(5),
                                l.get().browser().version(),
                            )
                            .await
                        {
                            let _ = shared.browser_version.set(v.product);
                        }
                        Leased::Chrome(l)
                    }
                    Engine::Firefox(p) => {
                        let l = p.lease().await?;
                        let _ = shared
                            .browser_version
                            .set(format!("Firefox {}", l.get().version()));
                        Leased::Firefox(l)
                    }
                    Engine::WebKit(_) => bail!("WebKit browsers are not pooled"),
                })
            })
            .await
    }

    /// The browser this test runs in: leased from the shared pool on first use (launched when
    /// the pool needs one) and kept for the whole attempt. Chrome or Edge only; see
    /// [`TestContext::firefox`].
    pub async fn driver(&self) -> Result<Arc<Driver>> {
        if let Engine::WebKit(_) = self.0.shared.engine {
            bail!(
                "this test runs in WebKit: t.driver() and t.page() are for Chrome and Edge; \
                 use t.any_page()"
            );
        }
        match self.lease().await? {
            Leased::Chrome(l) => Ok(l.get().clone()),
            Leased::Firefox(_) => bail!(
                "this test runs in Firefox: t.driver() and t.page() are for Chrome and Edge; \
                 use t.any_page() (or t.firefox())"
            ),
        }
    }

    /// The Firefox this test runs in (`--browser firefox`).
    pub async fn firefox(&self) -> Result<Arc<Firefox>> {
        if !matches!(self.0.shared.engine, Engine::Firefox(_)) {
            bail!("this test runs in {}, not Firefox", self.engine());
        }
        match self.lease().await? {
            Leased::Firefox(l) => Ok(l.get().clone()),
            Leased::Chrome(_) => bail!("this test runs in Chrome or Edge, not Firefox"),
        }
    }

    /// Leave runner work out of the test's timeout until the guard drops (see [`Untimed`]).
    fn untimed(&self) -> UntimedGuard<'_> {
        let mut u = self.0.untimed.lock().unwrap_or_else(|e| e.into_inner());
        if u.depth == 0 {
            u.since = Some(Instant::now());
        }
        u.depth += 1;
        UntimedGuard(&self.0.untimed)
    }

    /// Untimed runner work so far, including a span still running.
    fn untimed_total(&self) -> Duration {
        self.0
            .untimed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .now_total()
    }

    /// Note what the runner is doing for the test until the guard drops, so a timeout can say
    /// "the browser was still starting". The outer step wins when they nest.
    fn phase(&self, what: &str) -> PhaseGuard<'_> {
        let mut p = self.0.phase.lock().unwrap_or_else(|e| e.into_inner());
        if p.is_some() {
            return PhaseGuard(None);
        }
        *p = Some(what.to_string());
        PhaseGuard(Some(&self.0.phase))
    }

    /// The screen this test's pages run on: its own ([`Test::viewport`],
    /// [`TestContext::use_viewport`]) or `--viewport`.
    pub fn viewport(&self) -> pneumatic::ViewportSetting {
        self.0
            .viewport
            .lock()
            .unwrap()
            .unwrap_or(self.0.shared.config.viewport)
    }

    /// Open this test's later pages on another screen (pages already open keep theirs; for
    /// those, call [`Tab::apply_viewport`](pneumatic::Tab::apply_viewport)).
    pub fn use_viewport(&self, v: pneumatic::ViewportSetting) {
        *self.0.viewport.lock().unwrap() = Some(v);
    }

    /// Click `selector` on `page` and wait for the file it downloads (up to `limit`); the
    /// file is saved under the run's output folder in `downloads/`. Returns its path.
    pub async fn download(&self, page: &Tab, selector: &str, limit: Duration) -> Result<PathBuf> {
        let driver = self.driver().await?;
        let ctx = {
            let st = self.0.state.lock().await;
            match &st.context {
                Some(Ctx::Chrome(c)) => Some(c.clone()),
                _ => None,
            }
        };
        let dir = self.0.shared.config.output.join("downloads");
        let d = driver
            .download(ctx.as_ref(), &dir, limit, || async {
                page.click(selector).await
            })
            .await?;
        Ok(d.path)
    }

    /// The test's first page, opened (in a fresh context) on first call. Chrome and Edge; a
    /// test that should also run in Firefox uses [`TestContext::any_page`].
    pub async fn page(&self) -> Result<Arc<Tab>> {
        {
            let st = self.0.state.lock().await;
            if let Some(p) = st.pages.first() {
                return Ok(p.clone());
            }
        }
        self.new_page().await
    }

    /// The saved sign-in this test's pages start with: the role's, else `--storage-state`.
    async fn start_state(&self) -> Result<Option<Arc<StorageState>>> {
        match &self.0.role {
            Some(r) => Ok(Some(self.role_state(r).await?)),
            None => Ok(self.0.shared.storage.clone()),
        }
    }

    /// Another page in the same context (shares cookies and storage with [`page`]).
    ///
    /// [`page`]: TestContext::page
    pub async fn new_page(&self) -> Result<Arc<Tab>> {
        let start = self.start_state().await?;
        let driver = self.driver().await?;
        let _phase = self.phase("opening a page (new context and tab)");
        let mut st = self.0.state.lock().await;
        if st.context.is_none() {
            st.context = Some(Ctx::Chrome(driver.new_context().await?));
        }
        let Some(Ctx::Chrome(ctx)) = st.context.clone() else {
            bail!("this test's context is not a Chrome one");
        };
        let tab = driver.new_tab_in(&ctx).await?;
        tab.apply_viewport(&self.viewport()).await?;
        let cfg = &self.0.shared.config;
        if st.pages.is_empty() && cfg.trace.active_for(self.0.attempt) {
            tab.start_trace(TraceOptions {
                mode: cfg.trace,
                dir: cfg.output.join("traces"),
                name: format!("{}-{}", file_name(&self.0.name), self.0.attempt),
                ..TraceOptions::default()
            })?;
            tab.trace_meta("test", &self.0.name);
            if let Some(r) = &self.0.role {
                tab.trace_meta("role", r);
            }
        }
        if st.pages.is_empty() && cfg.video.records() {
            let opts = pneumatic::VideoOptions::new(
                cfg.output.join("videos"),
                format!("{}-{}", file_name(&self.0.name), self.0.attempt),
            );
            if let Err(e) = tab.start_video(opts).await {
                self.annotate(&format!("video not recorded: {e}"));
            }
        }
        if st.pages.is_empty()
            && let Some(s) = &start
        {
            tab.set_storage_state(s).await?;
        }
        if let Some(policy) = &self.0.shared.resilience.policy {
            tab.set_self_healing(policy.clone());
        }
        // every page a test acts on goes into the inventory, not only the one it ends on
        if self.0.shared.resilience.records_features() {
            tab.record_pages();
        }
        let tab = Arc::new(tab);
        st.pages.push(tab.clone());
        Ok(tab)
    }

    /// A page signed in as another role, in a context of its own (its own cookies), for a
    /// test with two people in it: a nurse orders, a pharmacist verifies. The role's sign-in
    /// runs once per run ([`Runner::role`]). Chrome and Edge.
    pub async fn page_as(&self, role: &str) -> Result<Arc<Tab>> {
        let state = self.role_state(role).await?;
        let driver = self.driver().await?;
        let _phase = self.phase("opening a page for another role");
        let ctx = driver.new_context().await?;
        let tab = driver.new_tab_in(&ctx).await?;
        tab.apply_viewport(&self.viewport()).await?;
        tab.set_storage_state(&state).await?;
        if let Some(policy) = &self.0.shared.resilience.policy {
            tab.set_self_healing(policy.clone());
        }
        // every page a test acts on goes into the inventory, not only the one it ends on
        if self.0.shared.resilience.records_features() {
            tab.record_pages();
        }
        let tab = Arc::new(tab);
        let mut st = self.0.state.lock().await;
        st.extra_contexts.push(Ctx::Chrome(ctx));
        st.extra_pages.push(tab.clone());
        Ok(tab)
    }

    /// The test's first page in whichever browser the test runs in (Chrome, Edge or
    /// Firefox), with the calls they share ([`AnyPage`]). Roles and `--storage-state` apply in
    /// Chrome and Edge; Firefox starts signed out.
    pub async fn any_page(&self) -> Result<AnyPage> {
        if matches!(self.0.shared.engine, Engine::Chrome(_)) {
            return Ok(AnyPage::Chrome(self.page().await?));
        }
        {
            let st = self.0.state.lock().await;
            if let Some(p) = st.ff_pages.first() {
                return Ok(AnyPage::Firefox(p.clone()));
            }
            if let Some(p) = st.wk_pages.first() {
                return Ok(AnyPage::WebKit(p.clone()));
            }
        }
        if let Some(r) = &self.0.role {
            bail!(
                "role {r:?}: saved sign-ins are not loaded into {} yet; run role-based \
                 projects in Chrome or Edge",
                self.engine()
            );
        }
        if let Engine::WebKit(opts) = &self.0.shared.engine {
            let _phase = self.phase("starting WebKit (its WebDriver and a session)");
            let wk = WebKit::launch((**opts).clone())
                .await
                .context("launching WebKit")?;
            let tab = Arc::new(wk.new_tab().await?);
            let mut st = self.0.state.lock().await;
            st.webkit = Some(wk);
            st.wk_pages.push(tab.clone());
            return Ok(AnyPage::WebKit(tab));
        }
        let ff = self.firefox().await?;
        let _phase = self.phase("opening a page (new context and tab)");
        let mut st = self.0.state.lock().await;
        if st.context.is_none() {
            st.context = Some(Ctx::Firefox(ff.new_context().await?));
        }
        let Some(Ctx::Firefox(ctx)) = st.context.clone() else {
            bail!("this test's context is not a Firefox one");
        };
        let tab = Arc::new(ff.new_tab_in(&ctx).await?);
        st.ff_pages.push(tab.clone());
        Ok(AnyPage::Firefox(tab))
    }

    /// `any_page().goto(url(path))`.
    pub async fn any_goto(&self, path: &str) -> Result<AnyPage> {
        let p = self.any_page().await?;
        p.goto(&self.url(path)).await?;
        Ok(p)
    }

    /// `page().goto(url(path))`.
    pub async fn goto(&self, path: &str) -> Result<Arc<Tab>> {
        let p = self.page().await?;
        p.goto(&self.url(path)).await?;
        Ok(p)
    }

    /// The saved sign-in of `role`, made by its setup function the first time any test of this
    /// run (and project) asks for it.
    async fn role_state(&self, role: &str) -> Result<Arc<StorageState>> {
        let shared = &self.0.shared;
        let cell = shared.role_states.get(role).ok_or_else(|| {
            let mut names: Vec<&String> = shared.role_setups.keys().collect();
            names.sort();
            anyhow!(
                "no sign-in role {role:?}: register it with Runner::role({role:?}, setup_fn) \
                 (roles: {})",
                if names.is_empty() {
                    "none".to_string()
                } else {
                    names
                        .iter()
                        .map(|s| s.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                }
            )
        })?;
        if let Some(r) = cell.get() {
            return match r {
                Ok(s) => Ok(s.clone()),
                Err(e) => bail!("sign-in role {role:?} setup failed: {e}"),
            };
        }
        let _phase = self.phase("signing in for a role (its setup function)");
        let _untimed = self.untimed();
        // The setup runs on a task of its own, under its own timeout: when the test that
        // started it times out or is cancelled, the sign-in still finishes for the tests
        // waiting on it, instead of starting over (and launching a browser again) each time.
        let (s, name) = (shared.clone(), role.to_string());
        let r = tokio::spawn(async move {
            let Some(cell) = s.role_states.get(&name) else {
                return Err(format!("no sign-in role {name:?}"));
            };
            cell.get_or_init(|| run_role_setup(s.clone(), name.clone()))
                .await
                .clone()
        })
        .await
        .unwrap_or_else(|e| Err(format!("its task stopped: {e}")));
        match r {
            Ok(s) => Ok(s),
            Err(e) => bail!("sign-in role {role:?} setup failed: {e}"),
        }
    }

    fn notes(&self) -> Vec<String> {
        self.0.notes.lock().map(|n| n.clone()).unwrap_or_default()
    }

    fn checks(&self) -> Vec<(String, Finding)> {
        self.0.checks.lock().map(|n| n.clone()).unwrap_or_default()
    }

    /// Close the test's contexts (the leased browser stays in the pool).
    async fn close_contexts(&self, contexts: Vec<Ctx>) {
        let step = Duration::from_secs(15);
        let Some(l) = self.0.lease.get() else { return };
        for c in contexts {
            match (l, c) {
                (Leased::Chrome(l), Ctx::Chrome(c)) => {
                    let _ = tokio::time::timeout(step, l.get().close_context(c)).await;
                }
                (Leased::Firefox(l), Ctx::Firefox(c)) => {
                    let _ = tokio::time::timeout(step, l.get().close_context(c)).await;
                }
                _ => {}
            }
        }
    }
}

/// Run a role's setup function in a fresh, signed-out context and keep what it signed in.
/// The state is saved (for a look when it fails) as `<output>/.auth/<project-><role>.json`:
/// it holds live session tokens, so the output folder must stay out of version control.
fn run_role_setup(
    shared: Arc<Shared>,
    role: String,
) -> Pin<Box<dyn Future<Output = std::result::Result<Arc<StorageState>, String>> + Send>> {
    Box::pin(async move {
        let Some(func) = shared.role_setups.get(&role).copied() else {
            return Err(format!("no setup function for role {role:?}"));
        };
        if !matches!(shared.engine, Engine::Chrome(_)) {
            return Err(format!(
                "saved sign-ins are not loaded into {} yet",
                shared.engine.name()
            ));
        }
        let cfg = shared.config.clone();
        let prefix = shared
            .project
            .as_ref()
            .map(|p| format!("{p}-"))
            .unwrap_or_default();
        let name = format!("setup {prefix}{role}");
        let t = TestContext::create(
            &name,
            Vec::new(),
            0,
            0,
            cfg.output.join(file_name(&name)),
            None,
            shared.clone(),
        );
        // timed from when its browser is up: a cold start of a browser no test has used yet
        // (Edge took 27 s on a busy CI runner) says nothing about the sign-in
        t.0.untimed_launch
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let r = within_budget(&t, cfg.timeout, func(t.clone())).await;
        let outcome: std::result::Result<Arc<StorageState>, String> = match r {
            None => Err(format!(
                "timed out after {:.1} s",
                cfg.timeout.as_secs_f64()
            )),
            Some(Err(e)) => Err(format!("{e:#}")),
            Some(Ok(())) => {
                let page = t.0.state.lock().await.pages.first().cloned();
                match page {
                    None => Err("the setup function opened no page (call t.page())".into()),
                    Some(p) => match p.storage_state().await {
                        Ok(s) => {
                            let file = cfg
                                .output
                                .join(".auth")
                                .join(format!("{}.json", file_name(&format!("{prefix}{role}"))));
                            if let Some(d) = file.parent() {
                                let _ = std::fs::create_dir_all(d);
                            }
                            if let Err(e) = s.save(&file) {
                                eprintln!("warning: role {role:?} state not saved: {e:#}");
                            }
                            Ok(Arc::new(s))
                        }
                        Err(e) => Err(format!("reading the signed-in state: {e:#}")),
                    },
                }
            }
        };
        let (pages, contexts) = {
            let mut st = t.0.state.lock().await;
            let mut c: Vec<Ctx> = st.context.take().into_iter().collect();
            c.append(&mut st.extra_contexts);
            (std::mem::take(&mut st.pages), c)
        };
        if let Some(p) = pages.first()
            && p.is_recording_video()
        {
            let keep = t.0.shared.config.video.keep(outcome.is_ok());
            match tokio::time::timeout(Duration::from_secs(15), p.stop_video(keep)).await {
                Ok(Ok(Some(path))) => {
                    eprintln!("  role {role:?} setup video: {}", path.display())
                }
                Ok(Ok(None)) => {}
                Ok(Err(e)) => eprintln!("  role {role:?} setup video not saved: {e}"),
                Err(_) => eprintln!("  role {role:?} setup video not saved: timed out"),
            }
        }
        if let Some(p) = pages.first()
            && let Ok(Some(dir)) = p.stop_trace(Some(outcome.is_ok()))
        {
            eprintln!(
                "  role {role:?} setup trace: {}",
                dir.join("index.html").display()
            );
        }
        drop(pages);
        t.close_contexts(contexts).await;
        if let Err(e) = &outcome {
            eprintln!(
                "  role {role:?} setup FAILED: {}",
                mask_for_report(first_line(e))
            );
        }
        outcome
    })
}

/// Join a base URL and a path the way Playwright's `baseURL` does for the common cases.
pub fn join_url(base: Option<&str>, path: &str) -> String {
    let is_abs = path.contains("://") || path.starts_with("about:") || path.starts_with("data:");
    match base {
        Some(b) if !is_abs => {
            let b = b.trim_end_matches('/');
            if path.is_empty() {
                b.to_string()
            } else if path.starts_with('/') {
                format!("{b}{path}")
            } else {
                format!("{b}/{path}")
            }
        }
        _ => path.to_string(),
    }
}

/// A test name as a file or folder name.
pub fn file_name(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    s.trim_matches('_').chars().take(120).collect()
}

fn panic_text(p: Box<dyn Any + Send>) -> String {
    if let Some(s) = p.downcast_ref::<&str>() {
        s.to_string()
    } else if let Some(s) = p.downcast_ref::<String>() {
        s.clone()
    } else {
        "panic with a non-text payload".into()
    }
}

// ------------------------------------------------------------------------------------------
// running

/// The outcome of one attempt.
#[derive(Debug, Clone)]
pub struct Attempt {
    pub passed: bool,
    pub message: String,
    pub details: String,
    pub duration: Duration,
    pub trace: Option<PathBuf>,
    pub screenshot: Option<PathBuf>,
    pub findings: Vec<ScanFinding>,
    /// findings of checks the test recorded, with the check's name
    pub checks: Vec<(String, Finding)>,
    pub notes: Vec<String>,
    /// why it timed out, when it did
    pub cause: Option<Diagnosis>,
    /// what kind of failure the test's error was (see [`pneumatic::ErrorKind`]), when it failed
    /// with one
    pub kind: Option<pneumatic::ErrorKind>,
    /// named steps and soft failures of this attempt
    pub steps: Vec<StepRecord>,
    /// selectors self-healing replaced in this attempt
    pub drift: Vec<pneumatic::Drift>,
}

/// Turn the attempts of one test into its result: passed, flaky (passed on a retry) or failed.
/// What a failure quotes from the page is masked here, before it reaches any report, the
/// journal, the history or the console.
pub fn summarize(name: &str, attempts: &[Attempt], report_dir: &Path) -> TestResult {
    let last = attempts.last().expect("at least one attempt");
    let total: f64 = attempts.iter().map(|a| a.duration.as_secs_f64()).sum();
    let mut r = if last.passed {
        TestResult::passed(name, total)
    } else {
        TestResult::failed(name, total, &mask_for_report(&last.message))
            .with_details(&mask_for_report(&last.details))
    };
    r = r.with_attempts(attempts.len() as u32).with_steps(
        last.steps
            .iter()
            .cloned()
            .map(|mut s| {
                s.title = mask_for_report(&s.title);
                s.error = s.error.map(|e| mask_for_report(&e));
                s
            })
            .collect(),
    );
    // link the last attempt that kept a trace/screenshot (the failing one, usually)
    if let Some(t) = attempts.iter().rev().find_map(|a| a.trace.as_ref()) {
        r = r.with_trace(&rel(&t.join("index.html"), report_dir));
    }
    if let Some(s) = attempts.iter().rev().find_map(|a| a.screenshot.as_ref()) {
        r = r.with_screenshot(&rel(s, report_dir));
    }
    if last.passed && attempts.len() > 1 {
        let first = &attempts[0];
        r = r.with_note(&format!(
            "flaky: passed on attempt {}; first failure: {}",
            attempts.len(),
            first_line(&first.message)
        ));
    }
    for n in &last.notes {
        r = r.with_note(n);
    }
    for d in &last.drift {
        r = r.with_note(&d.line());
    }
    r = r.with_healed(last.drift.len() as u32);
    if let Some(t) = healing::triage_attempts(attempts) {
        r = r.with_note(&t.line());
    }
    for f in &last.findings {
        r = r.with_note(&f.line());
    }
    for (c, f) in &last.checks {
        r = r.with_note(&check_line(c, f));
    }
    if !last.passed
        && let Some(d) = &last.cause
    {
        r = r.with_cause(d.masked());
    }
    if !last.passed
        && let Some(k) = last.kind
        && k.tab_is_gone()
    {
        r = r.with_note(&format!(
            "{k}: the page or browser died under the test, not an assertion; the browser is \
             replaced before the next test if it is gone"
        ));
    }
    for n in &mut r.notes {
        *n = mask_for_report(n);
    }
    r
}

fn first_line(s: &str) -> &str {
    s.lines().next().unwrap_or("")
}

fn rel(p: &Path, base: &Path) -> String {
    let abs = |p: &Path| std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    let (p2, b2) = (abs(p), abs(base));
    p2.strip_prefix(&b2)
        .map(|r| r.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| p2.to_string_lossy().replace('\\', "/"))
}

/// Register tests, hooks and settings, then [`Runner::run`].
pub struct Runner {
    tests: Vec<Test>,
    before_each: Vec<TestFn>,
    after_each: Vec<TestFn>,
    scan_options: ScanOptions,
    roles: HashMap<String, TestFn>,
    cleanups: HashMap<String, testdata::CleanupFn>,
}

/// Results of a whole run.
pub struct RunSummary {
    pub run: TestRun,
    pub flaky: usize,
    pub failed: usize,
    pub interrupted: bool,
}

impl RunSummary {
    pub fn exit_code(&self) -> i32 {
        if self.failed > 0 || self.interrupted {
            1
        } else {
            0
        }
    }
}

/// The tests of one project (or of the whole run when there are no projects) and what they
/// share.
struct Unit {
    shared: Arc<Shared>,
    tests: Vec<Test>,
}

impl Runner {
    pub fn new(tests: Vec<Test>) -> Self {
        Self {
            tests,
            before_each: Vec::new(),
            after_each: Vec::new(),
            scan_options: ScanOptions::default(),
            roles: HashMap::new(),
            cleanups: HashMap::new(),
        }
    }
    /// How to remove test data of one kind (through the API or SQL). Records a test reports
    /// with [`TestContext::created`] are removed when its attempt ends, and records left by a
    /// run that died are removed at the start of the next run (see [`testdata`]).
    pub fn cleanup(
        mut self,
        kind: &str,
        f: impl Fn(testdata::Record) -> TestFuture + Send + Sync + 'static,
    ) -> Self {
        self.cleanups.insert(kind.to_string(), Arc::new(f));
        self
    }
    pub fn test(mut self, t: Test) -> Self {
        self.tests.push(t);
        self
    }
    /// Add several tests (from [`data::each_csv`], [`tests!`]...).
    pub fn tests(mut self, t: impl IntoIterator<Item = Test>) -> Self {
        self.tests.extend(t);
        self
    }
    /// A sign-in role: `setup` signs in once per run (per project) on a fresh page, and the
    /// signed-in state (cookies and storage) is loaded into the pages of every test that uses
    /// the role ([`Test::role`], a project's `role`, [`TestContext::page_as`]), like a
    /// Playwright setup project. A role nobody uses never signs in.
    ///
    /// ```no_run
    /// use pneumatic_test::{Runner, TestContext, tests};
    /// async fn sign_in_nurse(t: TestContext) -> anyhow::Result<()> {
    ///     let page = t.goto("/login").await?;
    ///     page.fill("label=Username", &std::env::var("NURSE_USER")?).await?;
    ///     page.fill("label=Password", &std::env::var("NURSE_PASSWORD")?).await?;
    ///     page.click("role=button[name=Sign in]").await?;
    ///     page.wait_for("#welcome", pneumatic_test::pneumatic::State::Visible).await?;
    ///     Ok(())
    /// }
    /// # async fn med_list(t: TestContext) -> anyhow::Result<()> { Ok(()) }
    /// fn main() {
    ///     Runner::new(tests![med_list]).role("nurse", |t| Box::pin(sign_in_nurse(t))).exit();
    /// }
    /// ```
    pub fn role(mut self, name: &str, setup: TestFn) -> Self {
        self.roles.insert(name.to_string(), setup);
        self
    }
    /// Runs before every test, in the test's context (log in, seed data...). An error fails
    /// the test.
    pub fn before_each(mut self, f: TestFn) -> Self {
        self.before_each.push(f);
        self
    }
    /// Runs after every test, pass or fail. An error fails the test.
    pub fn after_each(mut self, f: TestFn) -> Self {
        self.after_each.push(f);
        self
    }
    pub fn scan_options(mut self, o: ScanOptions) -> Self {
        self.scan_options = o;
        self
    }

    /// [`Runner::run_main`], then exit the process with its code (for a `main` of your own).
    pub fn exit(self) -> ! {
        std::process::exit(self.run_main())
    }

    /// Parse `std::env::args`, run, print a summary and return the exit code.
    pub fn run_main(self) -> i32 {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let config = match Config::parse(&args) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("{e:#}");
                return 2;
            }
        };
        let rt = match tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
        {
            Ok(rt) => rt,
            Err(e) => {
                eprintln!("could not start the async runtime: {e}");
                return 2;
            }
        };
        match rt.block_on(self.run(config)) {
            Ok(s) => s.exit_code(),
            Err(e) => {
                eprintln!("{e:#}");
                2
            }
        }
    }

    /// The projects to run: the config file's (after `--project`), or the run itself.
    fn plan_projects(config: &Config) -> Vec<(Option<String>, Option<String>, Arc<Config>)> {
        if config.projects.is_empty() {
            return vec![(None, None, Arc::new(config.clone()))];
        }
        config
            .projects
            .iter()
            .filter(|p| config.project_filter.is_empty() || config.project_filter.contains(&p.name))
            .map(|p| {
                (
                    Some(p.name.clone()),
                    p.role.clone(),
                    Arc::new((*p.config).clone()),
                )
            })
            .collect()
    }

    pub async fn run(self, config: Config) -> Result<RunSummary> {
        if !config.manage.is_empty() {
            for line in healing::manage(&config)? {
                println!("{line}");
            }
            for line in known::manage(&config)? {
                println!("{line}");
            }
            return Ok(RunSummary {
                run: TestRun::new(&config.name),
                flaky: 0,
                failed: 0,
                interrupted: false,
            });
        }
        let projects = Self::plan_projects(&config);
        // each project selects with its own filters (a project may set grep or tags)
        let picked: Vec<Vec<Test>> = projects
            .iter()
            .map(|(name, _, cfg)| {
                cfg.select(&self.tests)
                    .into_iter()
                    .map(|t| {
                        let mut t = t.clone();
                        if let Some(n) = name {
                            t.name = format!("{} [{n}]", t.name);
                        }
                        t
                    })
                    .collect()
            })
            .collect();
        let total: usize = picked.iter().map(Vec::len).sum();
        if config.list {
            for tests in &picked {
                for t in tests {
                    println!("{}", t.title());
                }
            }
            println!("{total} test(s)");
            return Ok(RunSummary {
                run: TestRun::new(&config.name),
                flaky: 0,
                failed: 0,
                interrupted: false,
            });
        }
        if config.update_snapshots {
            // SAFETY of set_var: done before any worker thread of ours starts
            unsafe { std::env::set_var("PNEUMATIC_UPDATE_SNAPSHOTS", "1") };
        }
        if std::env::var_os("PNEUMATIC_RESULTS_DIR").is_none() {
            // visual check images (baseline, actual, diff) go into this run's folder
            let dir = config.output.join("visual");
            // SAFETY of set_var: as above, before any worker thread of ours starts
            unsafe { std::env::set_var("PNEUMATIC_RESULTS_DIR", &dir) };
        }
        // the run's ID, for the test data it creates (a caller may set PNEUMATIC_RUN_ID)
        let run_id = std::env::var("PNEUMATIC_RUN_ID")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| {
                let id = testdata::new_run_id();
                // SAFETY of set_var: as above, before any worker thread of ours starts
                unsafe { std::env::set_var("PNEUMATIC_RUN_ID", &id) };
                id
            });
        let ledger = Arc::new(testdata::Ledger::new(config.test_data.clone(), run_id));
        let cleanups = Arc::new(self.cleanups.clone());
        // test data that runs which died left behind
        if !cleanups.is_empty() {
            match testdata::sweep(&ledger, &cleanups).await {
                Ok(s) if !config.quiet => {
                    for l in s.lines() {
                        println!("  {l}");
                    }
                }
                Ok(_) => {}
                Err(e) => eprintln!("warning: test data sweep: {e:#}"),
            }
        }
        // files that runs which died changed and never put back
        for l in pneumatic::files::restore_leftovers(&config.file_backups) {
            if !config.quiet || l.starts_with("could not") {
                println!("  {l}");
            }
        }
        let mut scan_opts = self.scan_options.clone();
        if let Some(p) = &config.patterns {
            scan_opts.sensitive = SensitiveOptions::from_file(p)?;
        }
        // the patterns also decide what is masked, so they count without any scan too
        if config.patterns.is_some() || projects.iter().any(|(_, _, c)| !c.scans.is_empty()) {
            pneumatic::sensitive::set_global(&scan_opts.sensitive)?;
        }
        let scan_opts = Arc::new(scan_opts);
        let requested = config.workers.min(total).max(1);
        let plan: WorkerPlan = {
            let mut limits = config.memory.clone();
            // workers sharing a browser need a context's worth each, not a browser's
            if let Some(b) = config.browsers
                && b < requested
            {
                let per = limits.per_worker_mb;
                limits.per_worker_mb = (b as f64 * per
                    + (requested - b) as f64 * PER_CONTEXT_MB.min(per))
                    / requested as f64;
            }
            tokio::task::spawn_blocking(move || {
                memory::plan_workers(requested, memory::system_memory().available_mb, &limits)
            })
            .await
            .map_err(|e| anyhow!("memory check: {e}"))?
        };
        let workers = plan.workers;
        let browsers = config.browsers.unwrap_or(workers).clamp(1, workers);
        // the history before this run, for "slower than usual". A file that cannot be read is
        // left alone (not overwritten) and the run goes on without history.
        let history_before = match &config.history {
            Some(p) => match History::load(p) {
                Ok(h) => Some((h, p.clone())),
                Err(e) => {
                    eprintln!("warning: {e:#}; test history is off for this run");
                    None
                }
            },
            None => None,
        };
        let report_dir = config
            .html
            .as_ref()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .unwrap_or_else(|| config.output.clone());
        let role_setups = Arc::new(self.roles.clone());
        let resilience = Arc::new(healing::Resilience::from_config(&config)?);
        if !config.quiet {
            for w in &resilience.warnings {
                eprintln!("warning: {w}");
            }
        }
        let flaky_history: Arc<HashSet<String>> = Arc::new(
            history_before
                .as_ref()
                .map(|(h, _)| {
                    h.tests
                        .keys()
                        .filter(|n| {
                            h.stats(n)
                                .is_some_and(|s| s.stability == history::Stability::Flaky)
                        })
                        .cloned()
                        .collect()
                })
                .unwrap_or_default(),
        );
        let mut units: Vec<Unit> = Vec::new();
        for ((name, role, cfg), tests) in projects.iter().zip(picked) {
            let storage = match &cfg.storage_state {
                Some(p) => Some(Arc::new(StorageState::load(p)?)),
                None => None,
            };
            if let Some(r) = role
                && !role_setups.contains_key(r)
                && !tests.is_empty()
            {
                bail!(
                    "project {:?} uses role {r:?}, which no Runner::role(..) registers",
                    name.as_deref().unwrap_or("")
                );
            }
            units.push(Unit {
                shared: Arc::new(Shared {
                    config: cfg.clone(),
                    scan_opts: scan_opts.clone(),
                    storage,
                    project: name.clone(),
                    project_role: role.clone(),
                    role_setups: role_setups.clone(),
                    role_states: role_setups
                        .keys()
                        .map(|k| (k.clone(), RoleState::new()))
                        .collect(),
                    engine: Engine::new(browsers, cfg),
                    browser_version: std::sync::OnceLock::new(),
                    resilience: resilience.clone(),
                    ledger: ledger.clone(),
                    cleanups: cleanups.clone(),
                    flaky_history: flaky_history.clone(),
                }),
                tests,
            });
        }
        let hooks = Arc::new((self.before_each.clone(), self.after_each.clone()));
        // queue: (index, unit, test), project by project so each project's browsers close
        // once its tests are done
        let mut items = Vec::new();
        let mut sources: Vec<Option<(String, String)>> = Vec::new();
        for (ui, u) in units.iter().enumerate() {
            for t in &u.tests {
                sources.push(t.source.clone().map(|f| (f, short_name(&t.name))));
                items.push((items.len(), ui, t.clone()));
            }
        }
        // --resume: keep what the interrupted run finished, run the rest
        let mut kept_results: Vec<(usize, Done)> = Vec::new();
        // kept results the interrupted run already counted in the history and quarantine
        let mut counted: HashSet<usize> = HashSet::new();
        let mut keep_entries: Vec<journal::Entry> = Vec::new();
        let mut resume_line: Option<String> = None;
        if config.resume {
            match journal::read(&config.output)? {
                Some(mut prev) => {
                    items.retain(|(idx, _, t)| match prev.results.remove(&t.name) {
                        Some(k) => {
                            if prev.recorded.contains(&t.name) {
                                counted.insert(*idx);
                            }
                            let result = k
                                .result
                                .with_note("result kept from the interrupted run (--resume)");
                            kept_results.push((
                                *idx,
                                Done {
                                    result,
                                    cause: k.cause,
                                    findings: k.findings,
                                    app_down: false,
                                },
                            ));
                            false
                        }
                        None => true,
                    });
                    keep_entries = prev.entries;
                    resume_line = Some(format!(
                        "  resume: {} result(s) kept from {}{}",
                        kept_results.len(),
                        journal::path(&config.output).display(),
                        if prev.torn > 0 {
                            format!(" ({} unreadable line(s) dropped)", prev.torn)
                        } else {
                            String::new()
                        }
                    ));
                }
                None => {
                    resume_line = Some(format!(
                        "  resume: no journal in {}; running every test",
                        config.output.display()
                    ))
                }
            }
        }
        if !config.quiet {
            let count = if kept_results.is_empty() {
                format!("{total} test(s)")
            } else {
                format!("{} of {total} test(s)", items.len())
            };
            println!(
                "Running {count} using {} worker(s){}{}",
                workers,
                if browsers < workers {
                    format!(" sharing {browsers} browser(s)")
                } else {
                    String::new()
                },
                if units.len() > 1 || units.iter().any(|u| u.shared.project.is_some()) {
                    let names: Vec<&str> = units
                        .iter()
                        .filter_map(|u| u.shared.project.as_deref())
                        .collect();
                    format!(" in {} project(s): {}", names.len(), names.join(", "))
                } else {
                    String::new()
                }
            );
            if let Some(l) = &resume_line {
                println!("{l}");
            }
            if let Some(f) = &config.config_file {
                println!("  options from {}", f.display());
            }
            if plan.reason.is_some() {
                println!("  {}", plan.summary());
            }
        }
        let journal: Option<Arc<journal::Journal>> = match journal::Journal::start(
            &config.output,
            &keep_entries,
            &journal::Entry::Start {
                run: config.name.clone(),
                started_at: TestRun::new("").timestamp,
                pid: std::process::id(),
                tests: items.len(),
                resumed: kept_results.len(),
            },
        ) {
            Ok(j) => Some(Arc::new(j)),
            Err(e) => {
                eprintln!("warning: no result journal this run (--resume will not work): {e:#}");
                None
            }
        };
        // failures known to the team, with a ticket: reported, not failing the run
        let known: Option<Arc<known::Matcher>> = known::Matcher::load(&config)?.map(Arc::new);
        if let Some(k) = &known
            && !config.quiet
        {
            println!(
                "  known issues: {} in {}{}",
                k.len(),
                config.known_issues.display(),
                if config.strict_known_issues {
                    " (strict: a known issue that passes fails the run)"
                } else {
                    ""
                }
            );
        }
        // kept results are checked against the list as it is now (it may have changed since)
        if let Some(k) = &known {
            for (_, d) in kept_results.iter_mut() {
                k.apply(&mut d.result);
            }
        }
        // tests still to run per project: its browsers close after its last one
        let remaining: Arc<Vec<std::sync::atomic::AtomicUsize>> = Arc::new(
            (0..units.len())
                .map(|ui| {
                    std::sync::atomic::AtomicUsize::new(
                        items.iter().filter(|(_, u, _)| *u == ui).count(),
                    )
                })
                .collect(),
        );
        let engines: Vec<Engine> = units.iter().map(|u| u.shared.engine.clone()).collect();
        let shareds: Arc<Vec<Arc<Shared>>> =
            Arc::new(units.iter().map(|u| u.shared.clone()).collect());
        // longest first (by history), so a long test does not start last and hold up the run
        if config.order == Order::Longest && workers > 1 {
            let durations: HashMap<String, f64> = history_before
                .as_ref()
                .map(|(h, _)| {
                    items
                        .iter()
                        .filter_map(|(_, _, t)| {
                            h.stats(&t.name)
                                .and_then(|s| s.median_duration_s)
                                .map(|d| (t.name.clone(), d))
                        })
                        .collect()
                })
                .unwrap_or_default();
            longest_first(&mut items, &durations);
        }
        let queue: Arc<Mutex<VecDeque<(usize, usize, Test)>>> =
            Arc::new(Mutex::new(items.into_iter().collect()));
        // the application is down: stop and mark the rest blocked
        let breaker = Arc::new(breaker::Breaker::new(
            config.breaker,
            config.health_url.clone(),
        ));
        if let Some(r) = breaker.preflight().await
            && !config.quiet
        {
            match r {
                Ok(seen) => println!("  health check: {seen}"),
                Err(why) => println!("  health check FAILED: {why}; no test will run"),
            }
        }
        // a dead-man's switch for monitoring (Zabbix)
        let heartbeat = heartbeat::Heartbeat::start(
            heartbeat::Target {
                file: config.heartbeat.clone(),
                zabbix_server: config.zabbix_server.clone(),
                zabbix_host: config.zabbix_host.clone(),
                every: config.heartbeat_every,
            },
            &config.name,
            total,
        )
        .await;
        // kept results count toward --max-failures like new ones
        let failures = Arc::new(std::sync::atomic::AtomicUsize::new(
            kept_results
                .iter()
                .filter(|(_, d)| d.result.fails_run())
                .count(),
        ));
        let results: Arc<Mutex<Vec<(usize, Done)>>> = Arc::new(Mutex::new(kept_results));
        // known-flaky tests parked by --quarantine: their failures do not fail the run
        let parked: Option<Arc<quarantine::Quarantine>> = if config.quarantine {
            Some(Arc::new(quarantine::Quarantine::load(
                &config.quarantine_file,
            )?))
        } else {
            None
        };
        if let Some(q) = &parked
            && !q.tests.is_empty()
            && !config.quiet
        {
            println!(
                "  quarantine: {} parked test(s) in {} (their failures are reported, not \
                 counted)",
                q.tests.len(),
                config.quarantine_file.display()
            );
        }
        // tests running right now: the memory pause only holds a test back while another runs
        let running = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let started = Instant::now();
        let started_at = TestRun::new("").timestamp;
        // memory of every process this run starts (browsers and their helpers)
        let profiler: Option<Arc<pneumatic::memprofile::MemProfiler>> = if config.memory_report {
            match pneumatic::memprofile::MemProfiler::start(Duration::from_millis(250)) {
                Ok(p) => Some(Arc::new(p)),
                Err(e) => {
                    eprintln!("warning: memory report off: {e:#}");
                    None
                }
            }
        } else {
            None
        };
        let mut handles = Vec::new();
        for w in 0..workers {
            let (queue, results, shareds, hooks, failures, report_dir, running, remaining) = (
                queue.clone(),
                results.clone(),
                shareds.clone(),
                hooks.clone(),
                failures.clone(),
                report_dir.clone(),
                running.clone(),
                remaining.clone(),
            );
            let parked = parked.clone();
            let known = known.clone();
            let journal = journal.clone();
            let profiler = profiler.clone();
            let breaker = breaker.clone();
            let heartbeat = heartbeat.clone();
            let max = config.max_failures;
            let quiet = config.quiet;
            let memory_limits = config.memory.clone();
            handles.push(tokio::spawn(async move {
                loop {
                    if max > 0 && failures.load(std::sync::atomic::Ordering::SeqCst) >= max {
                        break;
                    }
                    if breaker.tripped().is_some() {
                        break;
                    }
                    let next = queue.lock().ok().and_then(|mut q| q.pop_front());
                    let Some((idx, ui, test)) = next else { break };
                    let shared = &shareds[ui];
                    let wait = memory_pause(&memory_limits, &running).await;
                    running.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let window = profiler.as_ref().map(|p| p.begin(&test.name));
                    let mut done = run_test(&test, w, shared, &hooks, &report_dir).await;
                    running.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                    if let (Some(p), Some(win)) = (&profiler, window) {
                        let m = p.end(win);
                        if done.result.usage.is_none() {
                            done.result = done.result.with_usage(m.to_usage());
                        }
                    }
                    if let Some(wait) = wait {
                        done.result = done.result.with_note(&wait);
                    }
                    if let Some(p) = &shared.project {
                        done.result = done.result.with_classname(p);
                    }
                    if let Some(why) = parked.as_ref().and_then(|q| q.reason(&done.result.name))
                        && matches!(done.result.outcome, Outcome::Failed | Outcome::Error)
                    {
                        done.result = done.result.with_quarantine(&why);
                    }
                    if let Some(k) = &known {
                        k.classify(&mut done.result);
                    }
                    // on disk before it counts: a run that dies now keeps this result. It is
                    // written before --strict-known-issues, which a resumed run applies again
                    if let Some(j) = &journal {
                        j.record(&journal::Entry::Result {
                            result: done.result.clone(),
                            cause: done.cause.clone(),
                            findings: done.findings.clone(),
                        });
                    }
                    if let Some(k) = &known {
                        k.enforce(&mut done.result);
                    }
                    let r = &done.result;
                    if r.fails_run() {
                        failures.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    }
                    if !quiet {
                        print_line(r);
                    }
                    if let Some(h) = &heartbeat {
                        h.tested(r);
                    }
                    breaker
                        .record(done.app_down, r.outcome != Outcome::Skipped)
                        .await;
                    if let Ok(mut v) = results.lock() {
                        v.push((idx, done));
                    }
                    // the project's last test: its browsers can go
                    if remaining[ui].fetch_sub(1, std::sync::atomic::Ordering::SeqCst) == 1 {
                        shared.engine.close().await;
                    }
                }
            }));
        }
        for h in handles {
            h.await.map_err(|e| anyhow!("worker stopped: {e}"))?;
        }
        for e in &engines {
            e.close().await;
        }
        if let Some(p) = profiler.and_then(|p| Arc::try_unwrap(p).ok()) {
            let report = p.finish();
            if let Err(e) = write_memory_report(&config.output, &report) {
                eprintln!("warning: writing the memory report: {e:#}");
            } else if !config.quiet {
                println!(
                    "  memory: peak {:.0} MB in {} processes (report in {})",
                    report.peak.total_mb,
                    report.peak.processes,
                    config.output.join("memory.md").display()
                );
            }
        }
        // the breaker tripped: what did not run is blocked, not missing. Not journaled, so
        // --resume runs it once the application is back.
        let tripped = breaker.tripped();
        let mut blocked = 0;
        if let Some(why) = &tripped {
            let rest: Vec<(usize, usize, Test)> = queue
                .lock()
                .map(|mut q| q.drain(..).collect())
                .unwrap_or_default();
            blocked = rest.len();
            if let Ok(mut v) = results.lock() {
                for (idx, ui, test) in rest {
                    let mut result = TestResult::blocked(
                        &test.name,
                        &format!("the application looks down: {why}"),
                    )
                    .with_requirements(&test.requirements);
                    if let Some(p) = &shareds[ui].project {
                        result = result.with_classname(p);
                    }
                    v.push((
                        idx,
                        Done {
                            result,
                            cause: None,
                            findings: Vec::new(),
                            app_down: false,
                        },
                    ));
                }
            }
        }
        let leftover = queue.lock().map(|q| q.len()).unwrap_or(0);
        let mut done = std::mem::take(&mut *results.lock().map_err(|_| anyhow!("results lock"))?);
        done.sort_by_key(|(i, _)| *i);
        let history_after = history_before
            .as_ref()
            .and_then(|(before, path)| record_history(before, path, &mut done, &counted, &config));
        // park new flaky tests, count clean passes, release fixed and broken ones
        let quarantine_lines = if config.quarantine {
            let runs: Vec<(String, quarantine::RunKind, Option<String>)> = done
                .iter()
                .filter(|(i, d)| !counted.contains(i) && d.result.blocked.is_none())
                .map(|(_, d)| {
                    let r = &d.result;
                    let kind = match r.outcome {
                        Outcome::Passed if r.attempts > 1 => quarantine::RunKind::Flaky,
                        Outcome::Passed => quarantine::RunKind::Clean,
                        Outcome::Skipped => quarantine::RunKind::Skipped,
                        Outcome::Failed | Outcome::Error => quarantine::RunKind::Failed,
                    };
                    let first = r.notes.iter().find_map(|n| {
                        n.strip_prefix("flaky: ")
                            .and_then(|n| n.split_once("first failure: "))
                            .map(|(_, f)| f.to_string())
                    });
                    (r.name.clone(), kind, first)
                })
                .collect();
            let mut q = parked.as_ref().map(|q| (**q).clone()).unwrap_or_default();
            let lines = q.update(
                &runs,
                history_after.as_ref(),
                config.quarantine_release_after,
            );
            if let Err(e) = q.save(&config.quarantine_file) {
                eprintln!("warning: saving the quarantine list: {e:#}");
            }
            lines
        } else {
            Vec::new()
        };
        // what this run counted, so a --resume after it does not count it again
        if let Some(j) = &journal {
            j.record(&journal::Entry::End {
                recorded: done
                    .iter()
                    .filter(|(i, d)| d.result.blocked.is_none() && !counted.contains(i))
                    .map(|(_, d)| d.result.name.clone())
                    .collect(),
            });
        }
        let mut run = TestRun::new(&config.name);
        if config.firefox {
            run.property("browser", "firefox");
        } else if let Some(c) = config.channel {
            run.property("browser", c.name());
        }
        for u in &units {
            if let Some(p) = &u.shared.project {
                let c = &u.shared.config;
                let browser = if c.firefox {
                    "firefox".to_string()
                } else {
                    c.channel
                        .map(|c| c.name().to_string())
                        .unwrap_or_else(|| "default".into())
                };
                let mut line = format!("{p}: {browser}");
                if let Some(r) = &u.shared.project_role {
                    line.push_str(&format!(", role {r}"));
                }
                if let Some(b) = &c.base_url {
                    line.push_str(&format!(", {b}"));
                }
                run.property("project", &line);
            }
        }
        if let Some(f) = &config.config_file {
            run.property("config", &f.display().to_string());
        }
        run.property("workers", &workers.to_string());
        run.property("browsers", &browsers.to_string());
        // who ran what where, for evidence packages (pneumatic-evidence) and the reports
        {
            let env = &mut run.environment;
            let browser = if config.firefox {
                "firefox".to_string()
            } else if config.webkit {
                "webkit".to_string()
            } else {
                config
                    .channel
                    .map(|c| c.name().to_string())
                    .unwrap_or_else(|| "default".into())
            };
            env.insert("browser".into(), browser);
            let versions: Vec<String> = units
                .iter()
                .filter_map(|u| u.shared.browser_version.get().cloned())
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect();
            if !versions.is_empty() {
                env.insert("browser_version".into(), versions.join(", "));
            }
            if let Some(b) = &config.base_url {
                env.insert("base_url".into(), b.clone());
            }
            env.insert("host".into(), run.hostname.clone());
            if let Some(u) = std::env::var("USERNAME")
                .ok()
                .or_else(|| std::env::var("USER").ok())
            {
                let user = match std::env::var("USERDOMAIN") {
                    Ok(d) if cfg!(windows) && !d.is_empty() => format!("{d}\\{u}"),
                    _ => u,
                };
                env.insert("user".into(), user);
            }
            let projects: Vec<&str> = units
                .iter()
                .filter_map(|u| u.shared.project.as_deref())
                .collect();
            if !projects.is_empty() {
                env.insert("project".into(), projects.join(", "));
            }
            env.insert("started_at".into(), started_at.clone());
            env.insert("finished_at".into(), TestRun::new("").timestamp);
            env.insert(
                "pneumatic_version".into(),
                env!("CARGO_PKG_VERSION").to_string(),
            );
        }
        let mut pool_stats = pool::PoolStats::default();
        for e in &engines {
            let s = e.stats();
            pool_stats.launched += s.launched;
            pool_stats.recycled += s.recycled;
            pool_stats.relaunched_dead += s.relaunched_dead;
            for ev in e.events() {
                run.property("browser_event", &ev);
            }
        }
        if plan.reason.is_some() {
            run.property("memory_plan", &plan.summary());
        }
        if !config.scans.is_empty() {
            let names: Vec<&str> = config.scans.iter().map(|k| k.name()).collect();
            run.property("scans", &names.join(","));
            run.property(
                "fail_on",
                config.fail_on.map(|s| s.label()).unwrap_or("none"),
            );
            run.property("note", pneumatic::security::NOTE);
        }
        let mut flaky = 0;
        let mut failed = 0;
        let mut sarif = pneumatic::sarif::Sarif::new();
        if let Some(c) = &config.sarif_category {
            sarif.set_category(c);
        }
        if let Some(SarifLocation::File(l)) = &config.sarif_file_location {
            sarif.set_file_location(Some(l.clone()));
        }
        for (idx, d) in done {
            let at = match (&config.sarif_file_location, sources.get(idx)) {
                (Some(SarifLocation::Test), Some(Some((file, name)))) if !d.findings.is_empty() => {
                    Some(test_location(file, name))
                }
                (Some(SarifLocation::Test), _) if !d.findings.is_empty() => {
                    // GitHub would refuse the whole file over this one URL location
                    eprintln!(
                        "warning: {} has no source file (register it with pneumatic_test::main! or \
                         Test::source(file!())); its SARIF findings point at the page URL, \
                         which GitHub code scanning rejects",
                        d.result.name
                    );
                    None
                }
                _ => None,
            };
            for (check, f) in &d.findings {
                sarif.add_at(check, f, at.clone());
            }
            let r = d.result;
            if r.outcome == Outcome::Passed && r.attempts > 1 {
                flaky += 1;
            }
            if r.fails_run() {
                failed += 1;
            }
            run.add(r);
        }
        if let Some(p) = &config.html {
            run.write_html(p)?;
        }
        if let Some(p) = &config.junit {
            run.write_junit(p)?;
        }
        if let Some(p) = &config.sarif {
            sarif.write(p)?;
        }
        if let Some(p) = &config.json {
            let dir = p
                .parent()
                .filter(|d| !d.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            std::fs::create_dir_all(dir)?;
            // where the trace and screenshot links start from, for pneumatic-merge-reports
            let mut out = run.clone();
            out.property(
                merge::REPORT_DIR_PROPERTY,
                &merge::relative_to(&merge::absolute(&report_dir), &merge::absolute(dir))
                    .to_string_lossy()
                    .replace('\\', "/"),
            );
            std::fs::write(p, serde_json::to_string_pretty(&out)?)?;
        }
        // tests of this run the history calls flaky or broken, and the full list for CI
        let unstable: Vec<history::TestStats> = match &history_after {
            Some(h) => {
                let names: HashSet<&str> = run.results.iter().map(|r| r.name.as_str()).collect();
                h.unstable()
                    .into_iter()
                    .filter(|s| names.contains(s.name.as_str()))
                    .collect()
            }
            None => Vec::new(),
        };
        let flaky_md = history_after.as_ref().and_then(|h| {
            let p = config.output.join("flaky.md");
            (std::fs::create_dir_all(&config.output).is_ok()
                && std::fs::write(&p, h.markdown()).is_ok())
            .then_some(p)
        });
        if !config.quiet {
            let c = run.counts();
            println!();
            let mut parked_note = String::new();
            for (n, what) in [
                (c.known_issues, "known issue(s) (not failing the run)"),
                (c.fixed, "known issue(s) now passing"),
                (c.quarantined, "quarantined (not failing the run)"),
                (c.blocked, "blocked"),
            ] {
                if n > 0 {
                    parked_note.push_str(&format!(", {n} {what}"));
                }
            }
            println!(
                "  {} passed, {} failed, {} flaky, {} skipped{parked_note} ({:.1} s)",
                c.passed.saturating_sub(flaky),
                failed,
                flaky,
                c.skipped,
                started.elapsed().as_secs_f64()
            );
            for l in &quarantine_lines {
                println!("  quarantine: {l}");
            }
            if let Some(k) = &known {
                for l in k.summary() {
                    println!("  known issues: {l}");
                }
            }
            if let Some(j) = &journal {
                println!("  journal: {}", j.path().display());
            }
            if leftover > 0 {
                println!("  {leftover} not run: stopped after --max-failures");
            }
            if let Some(why) = &tripped {
                println!("  STOPPED: the application looks down: {why}");
                println!("  {blocked} test(s) blocked; when it is back, --resume runs only those");
            }
            if browsers < workers || pool_stats.recycled + pool_stats.relaunched_dead > 0 {
                println!(
                    "  browsers: {} launched for {} worker(s), {} replaced, {} relaunched after dying",
                    pool_stats.launched, workers, pool_stats.recycled, pool_stats.relaunched_dead
                );
            }
            if !unstable.is_empty() {
                println!("  unstable by history:");
                for s in unstable.iter().take(5) {
                    println!("    {} - {}", s.name, s.line());
                }
                if let Some(p) = &flaky_md {
                    println!("    all: {}", p.display());
                }
            }
            if let Some(p) = &config.html {
                println!("  report: {}", p.display());
            }
        }
        let mut c = config.clone();
        if c.sources.is_empty() {
            c.sources = healing::default_sources();
        }
        match resilience.finish(&c) {
            Ok(lines) if !config.quiet => {
                for l in lines {
                    println!("  {l}");
                }
            }
            Ok(_) => {}
            Err(e) => eprintln!("warning: writing the healing reports: {e:#}"),
        }
        let interrupted = leftover > 0 || tripped.is_some();
        if let Some(h) = &heartbeat {
            h.finish(
                if interrupted { "stopped" } else { "finished" },
                blocked,
                run.status_line(),
            )
            .await;
        }
        Ok(RunSummary {
            run,
            flaky,
            failed,
            interrupted,
        })
    }
}

/// Within each project, put the tests that take longest (median from the history) first, and
/// tests with no history before those: they may be long too. Projects keep their order, so
/// each project's browsers still close after its last test. Equal tests keep theirs.
fn longest_first(items: &mut [(usize, usize, Test)], durations: &HashMap<String, f64>) {
    items.sort_by(|a, b| {
        let d = |t: &Test| durations.get(&t.name).copied().unwrap_or(f64::INFINITY);
        a.1.cmp(&b.1).then(d(&b.2).total_cmp(&d(&a.2)))
    });
}

/// A test name without the ` [project]` the runner adds, for finding its `fn` in the source.
fn short_name(name: &str) -> String {
    let base = match name.rsplit_once(" [") {
        Some((b, rest)) if rest.ends_with(']') => b,
        _ => name,
    };
    // a data-driven case: `finds_record[REC-1]`
    base.split('[').next().unwrap_or(base).to_string()
}

/// Hold a test back while free memory is low and another test is running. Returns a note
/// for the result when it waited.
async fn memory_pause(
    limits: &MemoryLimits,
    running: &std::sync::atomic::AtomicUsize,
) -> Option<String> {
    if !limits.enabled || running.load(std::sync::atomic::Ordering::SeqCst) == 0 {
        return None;
    }
    let w = memory::wait_for_memory(limits, || {
        // a worker that waits with nothing else running would wait for nobody
        if running.load(std::sync::atomic::Ordering::SeqCst) == 0 {
            f64::INFINITY
        } else {
            memory::system_memory().available_mb
        }
    })
    .await;
    if !w.waited() {
        return None;
    }
    let mut w = w;
    if !w.available_mb.is_finite() {
        w.available_mb = memory::system_memory().available_mb;
    }
    Some(w.summary())
}

/// Add this run to the history file, then note on each result what the history says: slower
/// than usual (against the history before this run), flaky or broken. Returns the history
/// after this run, or `None` when it could not be saved (a warning is printed).
fn record_history(
    before: &History,
    path: &Path,
    done: &mut [(usize, Done)],
    counted: &HashSet<usize>,
    config: &Config,
) -> Option<History> {
    let commit = history::commit_from_env();
    let at = history::unix_now();
    let browser = config.channel.map(|c| c.name().to_string());
    let records: Vec<(String, RunRecord)> = done
        .iter()
        // a blocked test did not run: it says nothing about the test. A result kept by
        // --resume that the interrupted run already counted is not counted twice.
        .filter(|(i, d)| d.result.blocked.is_none() && !counted.contains(i))
        .map(|(_, d)| {
            let r = &d.result;
            let outcome = match r.outcome {
                Outcome::Passed if r.attempts > 1 => RunOutcome::Flaky,
                Outcome::Passed => RunOutcome::Passed,
                Outcome::Skipped => RunOutcome::Skipped,
                Outcome::Failed | Outcome::Error => RunOutcome::Failed,
            };
            let record = RunRecord {
                at,
                outcome,
                attempts: r.attempts,
                duration_s: (r.duration_s * 1000.0).round() / 1000.0,
                cause: d.cause.clone(),
                commit: commit.clone(),
                browser: browser.clone(),
            };
            (r.name.clone(), record)
        })
        .collect();
    let after = match History::append_and_save(path, &records, config.history_keep) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("warning: test history not saved: {e:#}");
            return None;
        }
    };
    for (_, d) in done.iter_mut() {
        let r = &mut d.result;
        if r.outcome == Outcome::Passed
            && let Some(line) = history::slowdown(before.stats(&r.name).as_ref(), r.duration_s)
        {
            r.notes.push(line);
        }
        if let Some(st) = after.stats(&r.name)
            && matches!(st.stability, Stability::Flaky | Stability::Broken)
        {
            r.notes.push(format!("history: {}", st.line()));
        }
    }
    Some(after)
}

fn print_line(r: &TestResult) {
    let status = r.status();
    let tag = status.tag();
    println!("  {tag:<5} {} ({:.2} s)", r.name, r.duration_s);
    match (status, &r.known_issue) {
        (Status::KnownIssue, Some(k)) => {
            let s = if k.summary.is_empty() {
                String::new()
            } else {
                format!(": {}", k.summary)
            };
            println!("        known issue {}{s}, not failing the run", k.ticket);
        }
        (Status::Fixed, Some(k)) => println!(
            "        known issue {} passes: close it and remove its entry",
            k.ticket
        ),
        (Status::Blocked, _) => {
            println!("        blocked: {}", r.blocked.as_deref().unwrap_or(""))
        }
        _ => {}
    }
    if status == Status::Quarantined
        && let Some(why) = &r.quarantined
    {
        println!("        quarantined, not failing the run: {why}");
    }
    if matches!(r.outcome, Outcome::Failed | Outcome::Error) {
        for l in r.message.lines().take(6) {
            println!("        {l}");
        }
        if let Some(n) = r.notes.iter().find(|n| n.starts_with("not retried: ")) {
            println!("        {}", n.split(';').next().unwrap_or(n));
        }
    }
}

type Hooks = (Vec<TestFn>, Vec<TestFn>);

/// A finished test and, when an attempt timed out, the cause's code (for the history).
struct Done {
    result: TestResult,
    cause: Option<String>,
    /// the last attempt's findings, for --sarif
    findings: Vec<(String, Finding)>,
    /// it failed in a way that looks like the application or the machine (for the breaker)
    app_down: bool,
}

/// Where `--sarif-file-location` points SARIF results.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SarifLocation {
    /// the source file of the test that found it (the line of its `fn`, else 1)
    Test,
    /// one repository file for every finding
    File(pneumatic::sarif::FileLocation),
}

impl SarifLocation {
    pub fn parse(s: &str) -> Result<Self> {
        if s.trim().eq_ignore_ascii_case("test") {
            Ok(Self::Test)
        } else {
            Ok(Self::File(pneumatic::sarif::FileLocation::parse(s)?))
        }
    }
}

/// The test's file and the line of `fn <name>` in it (1 when the file can't be read here).
/// `file!()` is relative to the workspace root, so look there as well as in the current folder.
fn test_location(file: &str, name: &str) -> pneumatic::sarif::FileLocation {
    let short = name.rsplit("::").next().unwrap_or(name);
    let mut places = vec![PathBuf::from(file)];
    if let Ok(dir) = std::env::var("CARGO_MANIFEST_DIR") {
        places.extend(Path::new(&dir).ancestors().map(|a| a.join(file)));
    }
    let line = places
        .iter()
        .find_map(|p| std::fs::read_to_string(p).ok())
        .and_then(|src| fn_line(&src, short))
        .unwrap_or(1);
    pneumatic::sarif::FileLocation::new(file, line)
}

/// 1-based line of `fn name(` or `fn name<` in Rust source.
fn fn_line(src: &str, name: &str) -> Option<u32> {
    let a = format!("fn {name}(");
    let b = format!("fn {name}<");
    src.lines()
        .position(|l| l.contains(&a) || l.contains(&b))
        .map(|i| i as u32 + 1)
}

/// One line for a check's finding, like [`ScanFinding::line`].
fn check_line(check: &str, f: &Finding) -> String {
    let mut s = format!("{} {check}/{}: {}", f.severity.label(), f.id, f.title);
    if !f.url.is_empty() {
        s.push_str(&format!(" ({})", f.url));
    }
    s
}

fn write_memory_report(dir: &Path, r: &pneumatic::memprofile::MemoryReport) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    std::fs::write(dir.join("memory.json"), serde_json::to_vec_pretty(r)?)?;
    std::fs::write(dir.join("memory.md"), r.to_markdown())?;
    Ok(())
}

async fn run_test(
    test: &Test,
    worker: usize,
    shared: &Arc<Shared>,
    hooks: &Arc<Hooks>,
    report_dir: &Path,
) -> Done {
    if let Some(reason) = &test.skip {
        return Done {
            result: TestResult::skipped(&test.name, reason).with_requirements(&test.requirements),
            cause: None,
            findings: Vec::new(),
            app_down: false,
        };
    }
    let cfg = &shared.config;
    let retries = test.retries.unwrap_or(cfg.retries);
    let timeout = test.timeout.unwrap_or(cfg.timeout);
    let mut attempts = Vec::new();
    let mut not_retried: Option<String> = None;
    for attempt in 0..=retries {
        let a = run_attempt(test, attempt, worker, shared, hooks, timeout).await;
        let passed = a.passed;
        attempts.push(a);
        if passed {
            break;
        }
        if attempt < retries
            && cfg.retry_policy == RetryPolicy::Smart
            && !shared.flaky_history.contains(&test.name)
            && let Some(why) = retry_would_hide(&attempts)
        {
            not_retried = Some(why);
            break;
        }
    }
    // the last timeout, also when a retry then passed (a flaky test's cause is the point)
    let cause = attempts
        .iter()
        .rev()
        .find_map(|a| a.cause.as_ref().map(|d| d.primary().code().to_string()));
    let findings = attempts
        .last()
        .map(|a| {
            a.findings
                .iter()
                .map(|f| (f.scan.name().to_string(), f.finding.clone()))
                .chain(a.checks.iter().cloned())
                .collect()
        })
        .unwrap_or_default();
    let mut app_down = false;
    if let Some(last) = attempts.last()
        && !last.passed
    {
        let triage = healing::triage_attempts(&attempts);
        app_down =
            breaker::looks_like_app_down(triage.as_ref().map(|t| t.kind), last.kind, &last.message);
        if let Some(triage) = triage {
            shared.resilience.add_failure(pneumatic::baseline::Failure {
                test: test.name.clone(),
                message: mask_for_report(first_line(&last.message)),
                triage,
            });
        }
    }
    let mut result =
        summarize(&test.name, &attempts, report_dir).with_requirements(&test.requirements);
    if let Some(why) = not_retried {
        result = result.with_note(&why);
    }
    Done {
        result,
        cause,
        findings,
        app_down,
    }
}

/// With `--retry-policy smart`: why the failure so far should not be retried, or `None` when
/// a retry may help. Only a medium or high confidence triage stops the retries.
fn retry_would_hide(attempts: &[Attempt]) -> Option<String> {
    use pneumatic::triage::FailureKind as K;
    let t = healing::triage_attempts(attempts)?;
    let stop = matches!(
        t.kind,
        K::RealBug | K::MissingFeature | K::FlowChanged | K::UiChange | K::TestProblem
    ) && t.confidence != "low";
    stop.then(|| {
        format!(
            "not retried: triage says {} ({}), which a retry would only hide; \
             --retry-policy all retries every failure",
            t.kind.label(),
            t.confidence
        )
    })
}

/// The line [`debug_pause`] prints (on stderr) when it holds a failed test's page open.
pub const DEBUG_PAUSED: &str = "PNEUMATIC_DEBUG_PAUSED";

/// `PNEUMATIC_DEBUG_HOLD=SECONDS` (set by pneumatic-mcp's `test_debug`): when a test fails, keep its
/// browser and page open, print `PNEUMATIC_DEBUG_PAUSED {"test", "ws", "target", "url", "error"}` on
/// stderr, and wait for a line on stdin (or for the time to run out) before cleaning up. An
/// agent can attach to the live page in the meantime and see what went wrong.
async fn debug_pause(t: &TestContext, message: &str) {
    let Some(secs) = std::env::var("PNEUMATIC_DEBUG_HOLD")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|s| *s > 0)
    else {
        return;
    };
    let page = t.0.state.lock().await.pages.first().cloned();
    let driver = match t.0.lease.get() {
        Some(Leased::Chrome(l)) => Some(l.get().clone()),
        _ => None,
    };
    let (Some(page), Some(driver)) = (page, driver) else {
        return;
    };
    let info = serde_json::json!({
        "test": t.name(),
        "ws": driver.ws_url(),
        "target": page.target_id(),
        "url": pneumatic::trace::mask_url(
            pneumatic::sensitive::Scanner::default_ref(),
            &page.url().await.unwrap_or_default(),
        ),
        "error": mask_for_report(message),
    });
    eprintln!("{DEBUG_PAUSED} {info}");
    let wait = tokio::task::spawn_blocking(|| {
        let mut line = String::new();
        let _ = std::io::stdin().read_line(&mut line);
    });
    let _ = tokio::time::timeout(Duration::from_secs(secs), wait).await;
    eprintln!("PNEUMATIC_DEBUG_RESUMED");
}

/// A whole test ran out of time: see what it was doing, stop it, then diagnose. What it was
/// doing is read first, because stopping it ends the browser action it was in.
/// Why self-healing declined to act on each of the test's pages, for a test that timed out:
/// the waiting action's own message, which would say so, is never seen then.
fn heal_refusals(t: &TestContext) -> Vec<String> {
    match t.0.state.try_lock() {
        Ok(st) => st
            .pages
            .iter()
            .chain(st.extra_pages.iter())
            .filter_map(|p| p.last_heal_refusal())
            .collect(),
        Err(_) => Vec::new(),
    }
}

async fn explain_test_timeout(
    t: &TestContext,
    handle: &mut tokio::task::JoinHandle<Result<()>>,
) -> Diagnosis {
    let phase = t.0.phase.lock().unwrap_or_else(|e| e.into_inner()).clone();
    // the test may hold the page list while it opens a page; the phase covers that case
    let pages = match t.0.state.try_lock() {
        Ok(st) => st.pages.clone(),
        Err(_) => Vec::new(),
    };
    let activity = pages
        .iter()
        .find_map(|p| p.activity().map(|a| (p.clone(), a)));
    handle.abort();
    let busy_page = activity.as_ref().map(|(p, _)| p.clone());
    let page = busy_page.or_else(|| pages.first().cloned());
    let (d, opts) = match (page, &activity) {
        (Some(p), Some((_, a))) => {
            let element = a.element.clone().map(|e| (e, a.element_seen_earlier));
            (
                p.diagnose_now(&a.action, &a.target, element).await,
                p.diagnose_options(),
            )
        }
        (Some(p), None) => (
            p.diagnose_now("test", t.name(), None).await,
            p.diagnose_options(),
        ),
        (None, _) => {
            let name = t.name().to_string();
            let opts = DiagnoseOptions::from_env();
            let o = opts.clone();
            let d = tokio::task::spawn_blocking(move || {
                pneumatic::diagnose::diagnose_machine("test", &name, &o)
            })
            .await
            .unwrap_or_default();
            (d, opts)
        }
    };
    let mut facts = d.facts;
    facts.browser_idle = phase.is_none() && activity.is_none();
    facts.runner_phase = phase;
    pneumatic::diagnose::diagnose(facts, &opts.thresholds)
}

/// `test-results/<test>/timeout.json`: the cause and the facts behind it (addresses masked).
fn save_timeout_report(t: &TestContext, message: &str, d: &Diagnosis) {
    let report = serde_json::json!({
        "test": t.name(),
        "attempt": t.attempt(),
        "message": mask_for_report(message),
        "cause": d.primary().code(),
        "summary": mask_for_report(&d.summary()),
        "diagnosis": d.masked(),
    });
    if let Ok(path) = t.output_path("timeout.json")
        && let Ok(text) = serde_json::to_string_pretty(&report)
        && let Err(e) = std::fs::write(&path, text)
    {
        t.annotate(&format!("timeout report not saved: {e}"));
    }
}

async fn run_attempt(
    test: &Test,
    attempt: u32,
    worker: usize,
    shared: &Arc<Shared>,
    hooks: &Arc<Hooks>,
    timeout: Duration,
) -> Attempt {
    let cfg = &shared.config;
    let mut dir_name = file_name(&test.name);
    if attempt > 0 {
        dir_name.push_str(&format!("-retry{attempt}"));
    }
    let role = test.role.clone().or_else(|| shared.project_role.clone());
    let t = TestContext::create(
        &test.name,
        test.tags.clone(),
        attempt,
        worker,
        cfg.output.join(dir_name),
        role,
        shared.clone(),
    );
    if let Some(v) = test.viewport {
        t.use_viewport(v);
    }
    let start = Instant::now();

    // body (with before/after hooks) on its own task so a panic is caught, under the timeout
    let body = {
        let t = t.clone();
        let hooks = hooks.clone();
        let func = test.func.clone();
        async move {
            for h in &hooks.0 {
                h(t.clone()).await.context("before_each")?;
            }
            let r = func(t.clone()).await;
            let mut after = Ok(());
            for h in &hooks.1 {
                if let Err(e) = h(t.clone()).await {
                    after = Err(e.context("after_each"));
                    break;
                }
            }
            r.and(after)
        }
    };
    let mut handle = tokio::spawn(body);
    let mut cause: Option<Diagnosis> = None;
    let mut kind: Option<pneumatic::ErrorKind> = None;
    let (mut passed, mut message, details) = match within_budget(&t, timeout, &mut handle).await {
        Some(Ok(Ok(()))) => (true, String::new(), String::new()),
        Some(Ok(Err(e))) => {
            cause = pneumatic::diagnosis_of(&e).cloned();
            kind = Some(pneumatic::error::kind_of(&e));
            (false, format!("{e:#}"), format!("{e:?}"))
        }
        Some(Err(je)) if je.is_panic() => {
            let m = format!("panicked: {}", panic_text(je.into_panic()));
            (false, m, String::new())
        }
        Some(Err(je)) => (false, format!("test task stopped: {je}"), String::new()),
        None => {
            let untimed = t.untimed_total();
            // read before the test's task is stopped
            let refusals = heal_refusals(&t);
            let d = explain_test_timeout(&t, &mut handle).await;
            let left_out = if untimed >= Duration::from_millis(500) {
                format!(
                    " (not counting {:.1} s waiting for a role's sign-in)",
                    untimed.as_secs_f64()
                )
            } else {
                String::new()
            };
            let mut m = format!(
                "timed out after {:.1} s{left_out}\nLikely cause: {}",
                timeout.as_secs_f64(),
                d.summary()
            );
            for r in refusals {
                m.push_str(&format!("\nSelf-healing did not act on {r}"));
            }
            let details = d.details();
            cause = Some(d);
            (false, m, details)
        }
    };

    // soft assertions: the test went on past them, so it fails now with all of them
    let soft = t.soft_failures();
    if !soft.is_empty() {
        let list: Vec<String> = soft
            .iter()
            .map(|m| format!("- {}", m.replace('\n', "\n  ")))
            .collect();
        let m = format!(
            "{} soft assertion(s) failed:\n{}",
            soft.len(),
            list.join("\n")
        );
        message = if passed { m } else { format!("{message}\n{m}") };
        passed = false;
    }
    if let Some(d) = &cause {
        save_timeout_report(&t, &message, d);
    }
    if !passed {
        debug_pause(&t, &message).await;
    }

    // teardown: scans, screenshot, trace, close the context
    let (pages, ff_pages, wk_pages, webkit, contexts) = {
        let mut st = t.0.state.lock().await;
        let mut pages = std::mem::take(&mut st.pages);
        pages.append(&mut st.extra_pages);
        let mut contexts: Vec<Ctx> = st.context.take().into_iter().collect();
        contexts.append(&mut st.extra_contexts);
        (
            pages,
            std::mem::take(&mut st.ff_pages),
            std::mem::take(&mut st.wk_pages),
            st.webkit.take(),
            contexts,
        )
    };
    if (!ff_pages.is_empty() || !wk_pages.is_empty()) && !cfg.scans.is_empty() {
        t.annotate("scans skipped: they need Chrome or Edge (DevTools)");
    }
    let step = Duration::from_secs(15);
    let mut findings = Vec::new();
    if !cfg.scans.is_empty() {
        for p in &pages {
            if let Ok(f) =
                tokio::time::timeout(step, scans::run(p, &cfg.scans, &shared.scan_opts)).await
            {
                findings.extend(f);
            }
        }
        let bad = scans::over_gate(&findings, cfg.fail_on);
        if !bad.is_empty() {
            let lines: Vec<String> = bad.iter().map(|f| f.line()).collect();
            let gate = cfg.fail_on.map(|s| s.label()).unwrap_or("");
            let m = format!(
                "{} security finding(s) at or above {gate}:\n{}",
                bad.len(),
                lines.join("\n")
            );
            if passed {
                message = m;
            } else {
                message = format!("{message}\n{m}");
            }
            passed = false;
        }
    }
    let checks = t.checks();
    if let Some(gate) = cfg.fail_on {
        let bad: Vec<String> = checks
            .iter()
            .filter(|(_, f)| f.severity >= gate)
            .map(|(c, f)| check_line(c, f))
            .collect();
        if !bad.is_empty() {
            let m = format!(
                "{} security check finding(s) at or above {}:\n{}",
                bad.len(),
                gate.label(),
                bad.join("\n")
            );
            message = if passed { m } else { format!("{message}\n{m}") };
            passed = false;
        }
    }
    // self-healing drift, learned fingerprints and the feature inventory, while pages are open
    let res = &shared.resilience;
    let mut drift = Vec::new();
    for p in &pages {
        drift.extend(p.drift().into_iter().map(|mut d| {
            d.test = test.name.clone();
            d
        }));
    }
    if passed && drift.is_empty() {
        for p in &pages {
            res.add_learned(p.learned_fingerprints());
        }
    }
    res.add_drift(&drift);
    if res.records_features() {
        for p in &pages {
            for f in p.recorded_pages() {
                res.add_page(f);
            }
            match tokio::time::timeout(step, pneumatic::features::capture(p)).await {
                Ok(Ok(f)) => res.add_page(f),
                Ok(Err(e)) => t.annotate(&format!("features not recorded: {e}")),
                Err(_) => t.annotate("features not recorded: capturing them timed out"),
            }
        }
    }
    if cfg.fail_on_drift && !drift.is_empty() {
        let lines: Vec<String> = drift.iter().map(|d| d.line()).collect();
        let m = format!(
            "{} selector(s) healed (--fail-on-drift):\n{}",
            drift.len(),
            lines.join("\n")
        );
        message = if passed { m } else { format!("{message}\n{m}") };
        passed = false;
    }
    if !cfg.redesign
        && let Some(m) = healing::pending_message(&drift)
    {
        message = if passed { m } else { format!("{message}\n{m}") };
        passed = false;
    }
    let mut screenshot = None;
    let want_shot = match cfg.screenshot {
        ScreenshotMode::Off => false,
        ScreenshotMode::On => true,
        ScreenshotMode::OnlyOnFailure => !passed,
    };
    if want_shot {
        let png = if let Some(p) = pages.first() {
            tokio::time::timeout(step, p.screenshot(true)).await.ok()
        } else if let Some(p) = ff_pages.first() {
            tokio::time::timeout(step, p.screenshot(true)).await.ok()
        } else if let Some(p) = wk_pages.first() {
            tokio::time::timeout(step, p.screenshot(true)).await.ok()
        } else {
            None
        };
        if let Some(Ok(png)) = png
            && let Ok(path) = t.output_path(if passed {
                "screenshot.png"
            } else {
                "failure.png"
            })
            && std::fs::write(&path, png).is_ok()
        {
            screenshot = Some(path);
        }
    }
    if let Some(p) = pages.first()
        && p.is_recording_video()
    {
        let keep = t.0.shared.config.video.keep(passed);
        match tokio::time::timeout(step, p.stop_video(keep)).await {
            Ok(Ok(Some(path))) => t.annotate(&format!("video: {}", path.display())),
            Ok(Ok(None)) => {}
            Ok(Err(e)) => t.annotate(&format!("video not saved: {e}")),
            Err(_) => t.annotate("video not saved: stopping it timed out"),
        }
    }
    let mut trace = None;
    if let Some(p) = pages.first() {
        match p.stop_trace(Some(passed)) {
            Ok(path) => trace = path,
            Err(e) => t.annotate(&format!("trace not saved: {e}")),
        }
    }
    drop(pages);
    drop(ff_pages);
    drop(wk_pages);
    t.close_contexts(contexts).await;
    if let Some(wk) = webkit {
        let _ = tokio::time::timeout(step, wk.close()).await;
    }
    // undo work the steps registered (SQL teardown, t.defer), then files put back
    let undo = steps::finish(&t).await;
    if !undo.is_empty() {
        if passed {
            passed = false;
            message = format!("teardown: {}", undo.join("; "));
        } else {
            for p in &undo {
                t.annotate(&format!("teardown: {p}"));
            }
        }
    }
    // the test data this attempt created, newest first (--keep-data leaves it to the sweeper)
    let created = t.0.created.lock().map(|v| v.clone()).unwrap_or_default();
    if !created.is_empty() {
        if cfg.keep_data {
            t.annotate(&format!(
                "test data: kept {} record(s) (--keep-data); the next run's sweeper removes them",
                created.len()
            ));
        } else {
            for p in testdata::remove(&created, &shared.cleanups, &shared.ledger).await {
                t.annotate(&p);
            }
        }
    }
    Attempt {
        passed,
        message,
        details,
        duration: start.elapsed(),
        trace,
        screenshot,
        findings,
        checks,
        notes: t.notes(),
        cause,
        kind,
        steps: t.steps(),
        drift,
    }
}

#[cfg(test)]
mod tests {
    async fn covered_a(_t: TestContext) -> Result<()> {
        Ok(())
    }
    async fn covered_b(_t: TestContext) -> Result<()> {
        Ok(())
    }

    #[test]
    fn tests_macro_takes_tags_and_covered_ids() {
        let t: Vec<Test> = crate::tests![covered_a @smoke ["PROJ-1", "PROJ-1/AC2",], covered_b];
        assert_eq!(t[0].tags, ["smoke"]);
        assert_eq!(t[0].requirements, ["PROJ-1", "PROJ-1/AC2"]);
        assert!(t[1].requirements.is_empty());
    }

    use super::*;

    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    fn noop(_t: TestContext) -> TestFuture {
        Box::pin(async { Ok(()) })
    }

    #[test]
    fn parses_options_and_libtest_flags() {
        let c = Config::parse(&args(
            "--workers 3 --retries=2 --timeout 1.5 --tag smoke --skip-tag slow --trace on \
             --nocapture --color never --scans pii,headers --fail-on medium --shard 2/3 login",
        ))
        .unwrap();
        assert_eq!(c.workers, 3);
        assert_eq!(c.retries, 2);
        assert_eq!(c.timeout, Duration::from_millis(1500));
        assert_eq!(c.tags, vec!["smoke"]);
        assert_eq!(c.skip_tags, vec!["slow"]);
        assert_eq!(c.trace, TraceMode::On);
        assert_eq!(c.video, pneumatic::VideoMode::Off);
        let v = Config::parse_args(&["--video".into(), "retain-on-failure".into()]).unwrap();
        assert_eq!(v.video, pneumatic::VideoMode::RetainOnFailure);
        assert!(Config::parse_args(&["--video".into(), "sometimes".into()]).is_err());
        assert_eq!(c.scans, vec![ScanKind::Sensitive, ScanKind::Security]);
        assert_eq!(c.fail_on, Some(Severity::Medium));
        assert_eq!(c.shard, Some((2, 3)));
        assert_eq!(c.filters, vec!["login"]);
        assert_eq!(c.html, Some(PathBuf::from("test-results/report.html")));
        assert!(Config::parse(&args("--bogus")).is_err());
        assert!(Config::parse(&args("--shard 4/3")).is_err());
        assert!(Config::parse(&args("--browser firefox")).unwrap().firefox);
        assert_eq!(
            Config::parse(&args("--browser edge")).unwrap().channel,
            Some(Channel::Msedge)
        );
    }

    #[test]
    fn parses_sarif_and_proxy() {
        let c = Config::parse(&args("--sarif out/security.sarif --proxy 127.0.0.1:8080")).unwrap();
        assert_eq!(
            c.sarif.as_deref(),
            Some(std::path::Path::new("out/security.sarif"))
        );
        assert_eq!(c.proxy.as_deref(), Some("127.0.0.1:8080"));
        assert_eq!(c.launch_options().proxy.as_deref(), Some("127.0.0.1:8080"));
        assert!(Config::parse(&args("--sarif")).is_err());
        assert_eq!(c.sarif_file_location, None);
        let c = Config::parse(&args(
            "--sarif s.sarif --sarif-file-location src/Program.cs:7 --sarif-category pneumatic",
        ))
        .unwrap();
        assert_eq!(
            c.sarif_file_location,
            Some(SarifLocation::File(pneumatic::sarif::FileLocation::new(
                "src/Program.cs",
                7
            )))
        );
        assert_eq!(c.sarif_category.as_deref(), Some("pneumatic"));
        let c = Config::parse(&args("--sarif-file-location test")).unwrap();
        assert_eq!(c.sarif_file_location, Some(SarifLocation::Test));
        assert!(Config::parse(&args("--sarif-file-location src/")).is_err());
    }

    #[test]
    fn finds_a_tests_fn_line() {
        let src =
            "use x;\n\nasync fn other(t: T) {}\nasync fn sign_in(t: TestContext) -> Result<()> {\n";
        assert_eq!(fn_line(src, "sign_in"), Some(4));
        assert_eq!(fn_line(src, "missing"), None);
        // this very file, found from the crate's folder
        let l = test_location("pneumatic_test/src/lib.rs", "tests::finds_a_tests_fn_line");
        assert_eq!(l.path, "pneumatic_test/src/lib.rs");
        assert!(l.line > 1);
        let l = test_location("no/such/file.rs", "x");
        assert_eq!((l.path.as_str(), l.line), ("no/such/file.rs", 1));
    }

    #[test]
    fn main_macro_records_the_source_file() {
        let t = Test::new("x", |_| Box::pin(async { Ok(()) })).source(file!());
        assert!(t.source.as_deref().unwrap().ends_with("src/lib.rs"));
    }

    #[test]
    fn parses_memory_limits() {
        let c = Config::parse(&args(
            "--memory-aware off --min-free-mb 2048 --worker-mb 300 --memory-wait=5",
        ))
        .unwrap();
        assert!(!c.memory.enabled);
        assert_eq!(c.memory.reserve_mb, 2048.0);
        assert_eq!(c.memory.per_worker_mb, 300.0);
        assert_eq!(c.memory.max_wait, Duration::from_secs(5));
        assert!(Config::parse(&args("--memory-aware maybe")).is_err());
        assert!(Config::parse(&args("--min-free-mb lots")).is_err());
    }

    #[test]
    fn parses_pool_and_history_options() {
        let c = Config::parse(&args(
            "--browsers 2 --recycle-after 50 --browser-max-mb 1500 --history ci/h.json \
             --history-keep 20",
        ))
        .unwrap();
        assert_eq!(c.browsers, Some(2));
        assert_eq!(c.recycle_after, 50);
        assert_eq!(c.browser_max_mb, Some(1500.0));
        assert_eq!(c.history, Some(PathBuf::from("ci/h.json")));
        assert_eq!(c.history_keep, 20);
        let d = Config::parse(&args("--history none --browsers 0")).unwrap();
        assert!(d.history.is_none());
        assert_eq!(d.browsers, Some(1), "at least one browser");
        let e = Config::default();
        assert_eq!(
            e.history,
            Some(PathBuf::from(".pneumatic_test/history.json"))
        );
        assert!(e.browsers.is_none() && e.recycle_after == 0 && e.browser_max_mb.is_none());
        assert!(Config::parse(&args("--browsers many")).is_err());
    }

    #[tokio::test]
    async fn memory_pause_waits_only_beside_a_running_test() {
        let limits = MemoryLimits {
            enabled: true,
            reserve_mb: f64::MAX / 4.0,
            per_worker_mb: 1.0,
            max_wait: Duration::from_millis(50),
            poll: Duration::from_millis(10),
        };
        let running = std::sync::atomic::AtomicUsize::new(0);
        // nothing else running: never hold a test back
        assert_eq!(memory_pause(&limits, &running).await, None);
        running.store(1, std::sync::atomic::Ordering::SeqCst);
        let note = memory_pause(&limits, &running).await.unwrap();
        assert!(note.contains("started anyway"), "{note}");
        let off = MemoryLimits {
            enabled: false,
            ..limits
        };
        assert_eq!(memory_pause(&off, &running).await, None);
    }

    #[test]
    fn filters_by_tag_grep_and_shard() {
        let tests = vec![
            Test::new("login_works", noop).tag("smoke"),
            Test::new("checkout", noop).tag("@slow"),
            Test::new("search", noop),
            Test::new("profile", noop).tag("smoke").tag("slow"),
        ];
        let names = |c: &Config| -> Vec<String> {
            c.select(&tests).iter().map(|t| t.name.clone()).collect()
        };
        let c = Config::parse(&args("--tag smoke")).unwrap();
        assert_eq!(names(&c), vec!["login_works", "profile"]);
        let c = Config::parse(&args("--tag smoke --skip-tag slow")).unwrap();
        assert_eq!(names(&c), vec!["login_works"]);
        let c = Config::parse(&args("--grep @slow")).unwrap();
        assert_eq!(names(&c), vec!["checkout", "profile"]);
        let c = Config::parse(&args("--grep-invert ^s")).unwrap();
        assert_eq!(names(&c).len(), 3);
        let c = Config::parse(&args("--shard 1/2")).unwrap();
        assert_eq!(names(&c), vec!["login_works", "search"]);
        let c = Config::parse(&args("--exact check")).unwrap();
        assert!(names(&c).is_empty());
        assert_eq!(tests[3].title(), "profile @smoke @slow");
    }

    #[test]
    fn urls_and_file_names() {
        assert_eq!(join_url(Some("http://h:8080/"), "/a"), "http://h:8080/a");
        assert_eq!(join_url(Some("http://h/app"), "b"), "http://h/app/b");
        assert_eq!(join_url(Some("http://h"), "https://x/"), "https://x/");
        assert_eq!(join_url(None, "/a"), "/a");
        assert_eq!(file_name("mod::login works/../x"), "mod__login_works____x");
    }

    fn attempt(passed: bool, msg: &str) -> Attempt {
        Attempt {
            passed,
            message: msg.into(),
            details: String::new(),
            duration: Duration::from_millis(100),
            trace: None,
            screenshot: None,
            findings: Vec::new(),
            checks: Vec::new(),
            notes: Vec::new(),
            cause: None,
            kind: None,
            steps: Vec::new(),
            drift: Vec::new(),
        }
    }

    fn shared_for(cfg: Config) -> Arc<Shared> {
        let cfg = Arc::new(cfg);
        Arc::new(Shared {
            engine: Engine::new(1, &cfg),
            config: cfg,
            scan_opts: Arc::new(ScanOptions::default()),
            storage: None,
            project: None,
            project_role: None,
            role_setups: Arc::new(HashMap::new()),
            role_states: HashMap::new(),
            browser_version: std::sync::OnceLock::new(),
            resilience: Arc::new(healing::Resilience::default()),
            ledger: Arc::new(testdata::Ledger::new(
                std::env::temp_dir().join("pneumatic-test-ledger.jsonl"),
                "r-test".into(),
            )),
            cleanups: Arc::new(HashMap::new()),
            flaky_history: Arc::new(HashSet::new()),
        })
    }

    fn ctx() -> TestContext {
        TestContext::create(
            "t",
            Vec::new(),
            0,
            0,
            std::env::temp_dir().join("pneumatic-test-ctx"),
            None,
            shared_for(Config::default()),
        )
    }

    #[tokio::test]
    async fn steps_record_nesting_outcomes_and_name_errors() {
        let t = ctx();
        let v = t
            .step("outer", async {
                t.step("inner", async { Ok(1) }).await?;
                Ok(2)
            })
            .await
            .unwrap();
        assert_eq!(v, 2);
        let e = t
            .step("save", async { Err::<(), _>(anyhow!("expect failed")) })
            .await
            .unwrap_err();
        assert_eq!(format!("{e:#}"), "step \"save\": expect failed");
        let s = t.steps();
        assert_eq!(s.len(), 3);
        assert_eq!((s[0].title.as_str(), s[0].depth), ("outer", 0));
        assert_eq!((s[1].title.as_str(), s[1].depth), ("inner", 1));
        assert!(s[0].passed && s[1].passed);
        assert!(!s[2].passed);
        assert_eq!(s[2].error.as_deref(), Some("expect failed"));
        assert_eq!(t.0.depth.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn a_step_cut_short_says_the_test_stopped_there() {
        let t = ctx();
        let _ = tokio::time::timeout(
            Duration::from_millis(20),
            t.step("waits forever", std::future::pending::<Result<()>>()),
        )
        .await;
        let s = t.steps();
        assert!(!s[0].passed);
        assert!(s[0].error.as_deref().unwrap().contains("did not finish"));
        assert_eq!(t.0.depth.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn soft_assertions_are_collected() {
        let t = ctx();
        assert_eq!(t.soft(async { Ok(5) }).await, Some(5));
        assert_eq!(
            t.soft(async { Err::<(), _>(anyhow!("weight wrong")) })
                .await,
            None
        );
        assert!(!t.soft_check(false, "12 rows"));
        assert!(t.soft_check(true, "never recorded"));
        assert_eq!(t.soft_failures(), vec!["weight wrong", "12 rows"]);
        assert!(t.steps().iter().all(|s| s.soft && !s.passed));
    }

    #[tokio::test]
    async fn chrome_only_calls_say_so_in_firefox() {
        let cfg = Config {
            firefox: true,
            ..Config::default()
        };
        let t = TestContext::create(
            "t",
            Vec::new(),
            0,
            0,
            std::env::temp_dir(),
            None,
            shared_for(cfg),
        );
        assert_eq!(t.engine(), "firefox");
        // no browser is leased: the engine decides before launching anything
        let e = match &t.0.shared.engine {
            Engine::Firefox(_) => "firefox",
            Engine::Chrome(_) => "chrome",
            Engine::WebKit(_) => "webkit",
        };
        assert_eq!(e, "firefox");
    }

    #[tokio::test]
    async fn untimed_runner_work_is_left_out_of_the_timeout() {
        let t = ctx();
        let budget = Duration::from_millis(150);
        let r = within_budget(&t, budget, async {
            {
                let _g = t.untimed();
                tokio::time::sleep(Duration::from_millis(400)).await;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
            7
        })
        .await;
        assert_eq!(r, Some(7));
        assert!(t.untimed_total() >= Duration::from_millis(400));
        // the test's own time still counts
        let t = ctx();
        let r = within_budget(&t, budget, async {
            tokio::time::sleep(Duration::from_millis(400)).await;
        })
        .await;
        assert_eq!(r, None);
    }

    static SLOW_SETUPS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

    async fn slow_setup(_t: TestContext) -> Result<()> {
        SLOW_SETUPS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(300)).await;
        bail!("signed in nowhere, on purpose")
    }

    #[tokio::test]
    async fn a_role_sign_in_outlives_the_test_that_started_it() {
        let cfg = Config {
            output: std::env::temp_dir().join("pneumatic-role-outlives"),
            ..Config::default()
        };
        let mut shared = shared_for(cfg);
        {
            let s = Arc::get_mut(&mut shared).expect("not shared yet");
            let mut setups: HashMap<String, TestFn> = HashMap::new();
            setups.insert("slow".into(), |t| Box::pin(slow_setup(t)));
            s.role_setups = Arc::new(setups);
            s.role_states.insert("slow".into(), RoleState::new());
        }
        let mk = || {
            TestContext::create(
                "t",
                Vec::new(),
                0,
                0,
                std::env::temp_dir().join("pneumatic-role-outlives"),
                None,
                shared.clone(),
            )
        };
        // the first test to need the role times out (is cancelled) during the sign-in
        let first = mk();
        let h = tokio::spawn(async move { first.role_state("slow").await.map(|_| ()) });
        tokio::time::sleep(Duration::from_millis(50)).await;
        h.abort();
        // the next one gets the same sign-in's result; it is not started again
        let e = mk().role_state("slow").await.unwrap_err().to_string();
        assert!(e.contains("signed in nowhere, on purpose"), "{e}");
        assert_eq!(SLOW_SETUPS.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn unknown_roles_are_named() {
        let t = ctx();
        let e = t.role_state("nurse").await.unwrap_err().to_string();
        assert!(e.contains("no sign-in role \"nurse\""), "{e}");
    }

    #[test]
    fn firefox_and_projects_from_arguments() {
        let c = Config::parse_args(&args("--browser firefox --project a")).unwrap();
        assert!(c.firefox && c.channel.is_none());
        assert_eq!(c.project_filter, vec!["a"]);
        let c = Config::parse_args(&args("--browser firefox --browser msedge")).unwrap();
        assert!(!c.firefox && c.channel.is_some());
        let c = Config::parse_args(&args("--browser webkit")).unwrap();
        assert!(c.webkit && !c.firefox && c.channel.is_none());
        assert!(Config::parse(&args("--config none --project nope")).is_err());
    }

    #[test]
    fn projects_layer_file_project_and_command_line() {
        let dir = std::env::temp_dir().join(format!("pneumatic-cfg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("pneumatic.toml");
        std::fs::write(
            &f,
            "workers = 3\nretries = 1\nbase-url = \"http://a\"\n[[project]]\nname = \"edge\"\nbrowser = \"msedge\"\nretries = 2\nrole = \"nurse\"\n[[project]]\nname = \"ff\"\nbrowser = \"firefox\"\n",
        )
        .unwrap();
        let a = vec![
            "--config".to_string(),
            f.display().to_string(),
            "--base-url".into(),
            "http://cli".into(),
        ];
        let c = Config::parse(&a).unwrap();
        assert_eq!(c.workers, 3);
        assert_eq!(c.retries, 1);
        assert_eq!(c.base_url.as_deref(), Some("http://cli"));
        assert_eq!(c.projects.len(), 2);
        let edge = &c.projects[0];
        assert_eq!(edge.config.retries, 2);
        assert_eq!(edge.config.base_url.as_deref(), Some("http://cli"));
        assert_eq!(edge.role.as_deref(), Some("nurse"));
        assert!(c.projects[1].config.firefox);
        let plan = Runner::plan_projects(&c);
        assert_eq!(plan.len(), 2);
        let mut only = c.clone();
        only.project_filter = vec!["ff".into()];
        assert_eq!(Runner::plan_projects(&only).len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn short_names_drop_project_and_case() {
        assert_eq!(short_name("login [edge]"), "login");
        assert_eq!(short_name("finds_record[REC-1] [ff]"), "finds_record");
        assert_eq!(short_name("plain"), "plain");
    }

    #[test]
    fn failed_attempt_keeps_its_timeout_cause() {
        let mut a = attempt(false, "timed out after 1.0 s");
        a.cause = Some(pneumatic::diagnose::diagnose_machine(
            "test",
            "t",
            &DiagnoseOptions {
                cpu: false,
                ..Default::default()
            },
        ));
        let r = summarize("t", &[a.clone()], Path::new("test-results"));
        assert!(r.cause.is_some());
        a.passed = true;
        assert!(
            summarize("t", &[a], Path::new("test-results"))
                .cause
                .is_none()
        );
    }

    #[test]
    fn summarizes_flaky_and_failed() {
        let dir = Path::new("test-results");
        let r = summarize("t", &[attempt(false, "boom\nmore"), attempt(true, "")], dir);
        assert_eq!(r.outcome, Outcome::Passed);
        assert_eq!(r.attempts, 2);
        assert!(r.notes[0].contains("first failure: boom"));
        let mut a = attempt(false, "expected \"\", got \"123-45-6789\"");
        a.details = "body: password=hunter2".into();
        a.notes = vec!["seen 123-45-6789".into()];
        a.steps = vec![StepRecord {
            title: "Type \"123-45-6789\" into SSN".into(),
            depth: 0,
            start_s: 0.0,
            duration_s: 0.1,
            passed: true,
            error: None,
            soft: false,
        }];
        a.cause = Some(Diagnosis {
            causes: vec![pneumatic::diagnose::Cause {
                kind: pneumatic::diagnose::CauseKind::ElementCovered,
                detail: "covered by <div>123-45-6789</div>".into(),
            }],
            facts: pneumatic::diagnose::TimeoutFacts {
                element: Some("<div>123-45-6789</div> would receive the click".into()),
                ..Default::default()
            },
        });
        let r = summarize("t", &[a], dir);
        let all = serde_json::to_string(&r).unwrap();
        assert!(!all.contains("123-45") && !all.contains("hunter2"), "{all}");
        let mut a = attempt(false, "nope");
        a.trace = Some(PathBuf::from("test-results/traces/t-0"));
        let r = summarize("t", &[a], dir);
        assert_eq!(r.outcome, Outcome::Failed);
        assert_eq!(r.trace.as_deref(), Some("traces/t-0/index.html"));
    }

    /// Three tests that never open a page: no browser is launched.
    fn no_browser_tests() -> Vec<Test> {
        vec![
            Test::from_fn("passes", |_| Box::pin(async { Ok(()) })),
            Test::from_fn("fails known", |_| {
                Box::pin(async { Err(anyhow!("search timed out after 5000ms")) })
            }),
            Test::from_fn("fails new", |_| {
                Box::pin(async { Err(anyhow!("expected 3 rows, got 0")) })
            }),
        ]
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_run_matches_known_issues_journals_and_resumes() {
        let dir = std::env::temp_dir().join(format!("pneumatic-resume-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut list = pneumatic::known_issues::KnownIssues::default();
        list.add(pneumatic::known_issues::KnownIssue {
            test: "fails known".into(),
            ticket: "PNE-1".into(),
            summary: "search is slow".into(),
            pattern: r"search timed out after \d+ms".into(),
            added: String::new(),
            expires: None,
        })
        .unwrap();
        let cfg = Config {
            output: dir.join("out"),
            known_issues: dir.join("known-issues.json"),
            history: None,
            memory_report: false,
            quiet: true,
            workers: 1,
            ..Config::default()
        };
        list.save(&cfg.known_issues).unwrap();

        let s = Runner::new(no_browser_tests())
            .run(cfg.clone())
            .await
            .unwrap();
        let status = |s: &RunSummary, name: &str| {
            s.run
                .results
                .iter()
                .find(|r| r.name == name)
                .map(|r| r.status())
        };
        assert_eq!(status(&s, "passes"), Some(Status::Passed));
        assert_eq!(status(&s, "fails known"), Some(Status::KnownIssue));
        assert_eq!(status(&s, "fails new"), Some(Status::Failed));
        assert_eq!((s.failed, s.exit_code()), (1, 1));
        let prev = journal::read(&cfg.output).unwrap().unwrap();
        assert_eq!(prev.results.len(), 3);
        assert_eq!(
            prev.results["fails known"].result.status(),
            Status::KnownIssue,
            "the journal keeps the status"
        );

        // the run dies after its first test, part-way through writing the second
        let j = journal::Journal::start(
            &cfg.output,
            &[],
            &journal::Entry::Start {
                run: "r".into(),
                started_at: "t".into(),
                pid: 1,
                tests: 3,
                resumed: 0,
            },
        )
        .unwrap();
        j.record(&journal::Entry::Result {
            result: TestResult::passed("passes", 0.1),
            cause: None,
            findings: Vec::new(),
        });
        drop(j);
        {
            use std::io::Write as _;
            std::fs::OpenOptions::new()
                .append(true)
                .open(journal::path(&cfg.output))
                .unwrap()
                .write_all(br#"{"type":"result","result":{"na"#)
                .unwrap();
        }
        // between the crash and the resume someone adds a known issue for the kept test
        list.add(pneumatic::known_issues::KnownIssue {
            test: "passes".into(),
            ticket: "PNE-2".into(),
            summary: String::new(),
            pattern: "never".into(),
            added: String::new(),
            expires: None,
        })
        .unwrap();
        list.save(&cfg.known_issues).unwrap();
        let s = Runner::new(no_browser_tests())
            .run(Config {
                resume: true,
                ..cfg.clone()
            })
            .await
            .unwrap();
        assert_eq!(s.run.results.len(), 3, "the whole run is reported");
        let kept = &s.run.results[0];
        assert_eq!(kept.name, "passes");
        assert_eq!(
            kept.status(),
            Status::Fixed,
            "kept results are matched against the list as it is now"
        );
        assert!(
            kept.notes.iter().any(|n| n.contains("--resume")),
            "{:?}",
            kept.notes
        );
        assert!(
            s.run.results[1..]
                .iter()
                .all(|r| !r.notes.iter().any(|n| n.contains("--resume"))),
            "the others ran again"
        );
        assert_eq!(status(&s, "fails known"), Some(Status::KnownIssue));
        assert_eq!(s.failed, 1);
        let after = journal::read(&cfg.output).unwrap().unwrap();
        assert_eq!(after.torn, 0, "the torn line is gone");
        assert_eq!(after.results.len(), 3);

        // without the list, the known issue fails the run
        let s = Runner::new(no_browser_tests())
            .run(Config {
                use_known_issues: false,
                ..cfg.clone()
            })
            .await
            .unwrap();
        assert_eq!(s.failed, 2);
        let _ = std::fs::remove_dir_all(&dir);
    }
    fn quiet_cfg(dir: &Path) -> Config {
        Config {
            output: dir.join("out"),
            known_issues: dir.join("known-issues.json"),
            test_data: dir.join("test-data.jsonl"),
            history: None,
            memory_report: false,
            quiet: true,
            workers: 1,
            ..Config::default()
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_breaker_stops_a_run_whose_app_is_down_and_resume_finishes_it() {
        let dir = std::env::temp_dir().join(format!("pneumatic-breaker-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        static DOWN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
        DOWN.store(true, std::sync::atomic::Ordering::SeqCst);
        let tests = || -> Vec<Test> {
            (1..=6)
                .map(|i| {
                    Test::from_fn(&format!("page {i}"), |_| {
                        Box::pin(async {
                            if DOWN.load(std::sync::atomic::Ordering::SeqCst) {
                                Err(anyhow!(
                                    "navigating to http://ward.test/: net::ERR_CONNECTION_REFUSED"
                                ))
                            } else {
                                Ok(())
                            }
                        })
                    })
                })
                .collect()
        };
        let cfg = Config {
            breaker: 3,
            heartbeat: Some(dir.join("heartbeat.json")),
            history: Some(dir.join("history.json")),
            ..quiet_cfg(&dir)
        };
        let s = Runner::new(tests()).run(cfg.clone()).await.unwrap();
        let statuses: Vec<Status> = s.run.results.iter().map(|r| r.status()).collect();
        assert_eq!(
            statuses,
            [
                Status::Failed,
                Status::Failed,
                Status::Failed,
                Status::Blocked,
                Status::Blocked,
                Status::Blocked
            ]
        );
        assert!(s.interrupted && s.exit_code() == 1);
        let why = s.run.results[3].blocked.clone().unwrap();
        assert!(why.contains("3 failures in a row"), "{why}");
        let beat: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("heartbeat.json")).unwrap())
                .unwrap();
        assert_eq!(
            (beat["state"].as_str(), beat["blocked"].as_u64()),
            (Some("stopped"), Some(3))
        );
        assert_eq!(beat["done"], 3);

        // the application is back: --resume runs the blocked tests (and keeps the failures)
        DOWN.store(false, std::sync::atomic::Ordering::SeqCst);
        let s = Runner::new(tests())
            .run(Config {
                resume: true,
                ..cfg.clone()
            })
            .await
            .unwrap();
        let statuses: Vec<Status> = s.run.results.iter().map(|r| r.status()).collect();
        assert_eq!(&statuses[3..], [Status::Passed; 3]);
        assert_eq!(&statuses[..3], [Status::Failed; 3]);
        assert!(!s.interrupted);
        // each test counted once in the history: the stopped run already counted the failures
        let h = history::History::load(&dir.join("history.json")).unwrap();
        let runs = |n: &str| h.tests.get(n).map_or(0, |v| v.len());
        assert_eq!((runs("page 1"), runs("page 4")), (1, 1));

        // off: every test runs
        DOWN.store(true, std::sync::atomic::Ordering::SeqCst);
        let s = Runner::new(tests())
            .run(Config { breaker: 0, ..cfg })
            .await
            .unwrap();
        assert_eq!(s.failed, 6);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn smart_retries_skip_what_a_retry_would_hide() {
        let dir = std::env::temp_dir().join(format!("pneumatic-retry-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let tests = || {
            vec![
                Test::from_fn("wrong value", |_| {
                    Box::pin(async { Err(anyhow!("expected 12 rows, got 11")) })
                }),
                Test::from_fn("unclear", |_| {
                    Box::pin(async { Err(anyhow!("the export file was empty")) })
                }),
            ]
        };
        let cfg = Config {
            retries: 2,
            ..quiet_cfg(&dir)
        };
        let s = Runner::new(tests()).run(cfg.clone()).await.unwrap();
        let (bug, unclear) = (&s.run.results[0], &s.run.results[1]);
        assert_eq!(bug.attempts, 1, "a real bug is not retried");
        assert!(
            bug.notes
                .iter()
                .any(|n| n.starts_with("not retried: triage says real bug")),
            "{:?}",
            bug.notes
        );
        assert_eq!(unclear.attempts, 3, "an unclear failure is");
        let s = Runner::new(tests())
            .run(Config {
                retry_policy: RetryPolicy::All,
                ..cfg
            })
            .await
            .unwrap();
        assert_eq!(s.run.results[0].attempts, 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_data_is_removed_after_the_test_and_swept_after_a_crash() {
        let dir = std::env::temp_dir().join(format!("pneumatic-data-run-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let removed: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let cfg = quiet_cfg(&dir);
        // a run that died left patient 7
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            &cfg.test_data,
            r#"{"op":"created","kind":"patient","id":"7","test":"t","run":"r0","pid":4294967200,"at":1}"#
                .to_string()
                + "\n",
        )
        .unwrap();
        let log = removed.clone();
        let s = Runner::new(vec![Test::from_fn("admits", |t| {
            Box::pin(async move {
                let name = t.unique("Test Patient");
                assert!(name.contains(t.run_id()), "{name}");
                t.created("patient", "41");
                t.created("patient", "42");
                t.created("patient", "stuck-43");
                Ok(())
            })
        })])
        .cleanup("patient", move |r| {
            let log = log.clone();
            Box::pin(async move {
                if r.id.starts_with("stuck") {
                    anyhow::bail!("HTTP 409");
                }
                log.lock().unwrap().push(r.id);
                Ok(())
            })
        })
        .run(cfg.clone())
        .await
        .unwrap();
        assert_eq!(*removed.lock().unwrap(), ["7", "42", "41"]);
        let r = &s.run.results[0];
        assert!(
            r.notes
                .iter()
                .any(|n| n.contains("removing patient stuck-43 failed")),
            "{:?}",
            r.notes
        );
        let left: Vec<String> = testdata::live(&cfg.test_data)
            .unwrap()
            .into_iter()
            .map(|r| r.id)
            .collect();
        assert_eq!(left, ["stuck-43"], "left for the next run's sweeper");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn longest_tests_start_first_within_each_project() {
        let t = |n: &str| Test::from_fn(n, |_| Box::pin(async { Ok(()) }));
        let mut items = vec![
            (0, 0, t("quick")),
            (1, 0, t("slow")),
            (2, 0, t("new")),
            (3, 1, t("b quick")),
            (4, 1, t("b slow")),
        ];
        let d: HashMap<String, f64> = [
            ("quick", 1.0),
            ("slow", 30.0),
            ("b quick", 2.0),
            ("b slow", 9.0),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
        longest_first(&mut items, &d);
        let order: Vec<&str> = items.iter().map(|(_, _, t)| t.name.as_str()).collect();
        assert_eq!(order, ["new", "slow", "quick", "b slow", "b quick"]);
    }
}
