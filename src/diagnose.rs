//! Why did it time out? When an action, wait or assertion runs out of time, the tab looks at
//! the page and the machine for a couple of seconds and names the likely causes:
//!
//! - the Blazor circuit disconnected, is reconnecting, or the app shows its error banner
//! - requests the page sent are still waiting for an answer (addresses masked)
//! - the machine is short of memory or its CPUs are busy
//! - the page itself does not answer (a long script or a hung renderer)
//! - the element never appeared, was removed, is hidden, covered, disabled or moving
//! - a page load that never finished (`goto`, `reload`, `back`)
//! - for a whole test that ran out of time (`pneumatic_test`): the runner was still launching the
//!   browser or opening the test's page, or no browser action was running at all, so the time
//!   went in the test's own code (a sleep, a database query, a lock)
//!
//! The causes go into the error message ("Likely cause: ..."), the trace, and the JUnit and
//! HTML reports. [`crate::Tab::last_timeout`] returns the whole [`Diagnosis`].
//!
//! [`diagnose`] is a plain function over [`TimeoutFacts`], so the rules are unit-tested
//! without a browser.

use serde::{Deserialize, Serialize};

use crate::blazor::BlazorState;
use crate::memory::SystemMemory;

/// A request that had not finished when the time ran out. The address is masked.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct PendingRequest {
    pub url: String,
    pub method: String,
    pub resource_type: String,
    /// how long it had been waiting, in ms
    pub age_ms: u64,
}

/// What the tab found when the time ran out.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct TimeoutFacts {
    /// `click`, `goto`, `wait_for`, `expect`...
    pub action: String,
    /// the selector or address (addresses masked)
    pub target: String,
    pub timeout_ms: u64,
    /// the last thing the element check said (`no element matches`, `element is not visible`,
    /// `another element would receive the click: ...`)
    pub element: Option<String>,
    /// the selector matched something earlier in the wait (so "no element matches" at the end
    /// means it was removed)
    pub element_seen_earlier: bool,
    /// `None` when the page has no Blazor app
    pub blazor: Option<BlazorState>,
    /// requests still waiting for an answer, oldest first (at most 20)
    pub pending: Vec<PendingRequest>,
    pub pending_total: usize,
    pub memory: Option<SystemMemory>,
    /// how busy all CPUs were, 0 to 100
    pub cpu_percent: Option<f32>,
    /// resident memory of the browser and its processes, when the caller knows it
    pub browser_mb: Option<f64>,
    /// `Some(false)` when a trivial script did not come back within a second
    pub page_responsive: Option<bool>,
    /// masked address of the page
    pub url: String,
    /// What the test runner was doing for the test when its time ran out, when it was not a
    /// browser action (`launching the browser`, `opening a page`). Set by `pneumatic_test`.
    pub runner_phase: Option<String>,
    /// The runner checked and no browser action was running when the time ran out: the test
    /// was in its own code. Set by `pneumatic_test`.
    pub browser_idle: bool,
}

/// When a fact counts as a cause.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Thresholds {
    /// less free memory than this is low, in MB
    pub low_memory_mb: f64,
    /// a higher share of memory in use is low too, in percent
    pub high_memory_percent: f64,
    pub high_cpu_percent: f32,
    /// requests younger than this are normal traffic, not a cause, in ms
    pub slow_request_ms: u64,
}

impl Default for Thresholds {
    fn default() -> Self {
        Self {
            low_memory_mb: 500.0,
            high_memory_percent: 95.0,
            high_cpu_percent: 90.0,
            slow_request_ms: 1000,
        }
    }
}

/// How the tab diagnoses timeouts ([`crate::Tab::set_diagnose`]).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct DiagnoseOptions {
    /// Off: timeouts say only what the element check said (no page or machine checks).
    pub enabled: bool,
    /// Measure CPU load (adds about 250 ms to a timeout).
    pub cpu: bool,
    pub thresholds: Thresholds,
}

impl Default for DiagnoseOptions {
    fn default() -> Self {
        Self {
            enabled: true,
            cpu: true,
            thresholds: Thresholds::default(),
        }
    }
}

impl DiagnoseOptions {
    /// Defaults, turned off by `PNEUMATIC_DIAGNOSE=0` (or `off`).
    pub fn from_env() -> Self {
        let mut o = Self::default();
        if let Ok(v) = std::env::var("PNEUMATIC_DIAGNOSE") {
            o.enabled = !matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "0" | "off" | "false" | "no"
            );
        }
        o
    }
}

/// The kinds of cause, most decisive first.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(rename_all = "snake_case")]
pub enum CauseKind {
    PageUnresponsive,
    BlazorError,
    BlazorDisconnected,
    BlazorReconnecting,
    LowMemory,
    HighCpu,
    BrowserStartup,
    RequestsInFlight,
    SlowNavigation,
    ElementDetached,
    ElementMissing,
    ElementHidden,
    ElementCovered,
    ElementDisabled,
    ElementMoving,
    ElementNotEditable,
    ElementStillPresent,
    ElementOther,
    TestCode,
    Unknown,
}

impl CauseKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::PageUnresponsive => "page not responding",
            Self::BlazorError => "Blazor error banner",
            Self::BlazorDisconnected => "Blazor circuit disconnected",
            Self::BlazorReconnecting => "Blazor reconnecting",
            Self::LowMemory => "low memory",
            Self::HighCpu => "CPU busy",
            Self::BrowserStartup => "browser still starting",
            Self::RequestsInFlight => "requests still in flight",
            Self::SlowNavigation => "page load not finished",
            Self::ElementDetached => "element removed",
            Self::ElementMissing => "element never appeared",
            Self::ElementHidden => "element hidden",
            Self::ElementCovered => "element covered",
            Self::ElementDisabled => "element disabled",
            Self::ElementMoving => "element moving",
            Self::ElementNotEditable => "element not editable",
            Self::ElementStillPresent => "element still there",
            Self::ElementOther => "element not ready",
            Self::TestCode => "in the test's own code",
            Self::Unknown => "no cause found",
        }
    }
    /// The short name used in JUnit properties, filters and the test history: `low_memory`.
    pub fn code(self) -> &'static str {
        match self {
            Self::PageUnresponsive => "page_unresponsive",
            Self::BlazorError => "blazor_error",
            Self::BlazorDisconnected => "blazor_disconnected",
            Self::BlazorReconnecting => "blazor_reconnecting",
            Self::LowMemory => "low_memory",
            Self::HighCpu => "high_cpu",
            Self::BrowserStartup => "browser_startup",
            Self::RequestsInFlight => "requests_in_flight",
            Self::SlowNavigation => "slow_navigation",
            Self::ElementDetached => "element_detached",
            Self::ElementMissing => "element_missing",
            Self::ElementHidden => "element_hidden",
            Self::ElementCovered => "element_covered",
            Self::ElementDisabled => "element_disabled",
            Self::ElementMoving => "element_moving",
            Self::ElementNotEditable => "element_not_editable",
            Self::ElementStillPresent => "element_still_present",
            Self::ElementOther => "element_other",
            Self::TestCode => "test_code",
            Self::Unknown => "unknown",
        }
    }
    /// The page's or machine's state rather than the element's: worth retrying or
    /// investigating the environment, not the test.
    pub fn is_environment(self) -> bool {
        self <= Self::SlowNavigation
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Cause {
    pub kind: CauseKind,
    pub detail: String,
}

impl Cause {
    fn new(kind: CauseKind, detail: impl Into<String>) -> Self {
        Self {
            kind,
            detail: detail.into(),
        }
    }
    pub fn line(&self) -> String {
        format!("{}: {}", self.kind.label(), self.detail)
    }
}

/// The causes found, most decisive first, with the facts they came from.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Diagnosis {
    pub causes: Vec<Cause>,
    pub facts: TimeoutFacts,
}

impl Diagnosis {
    /// One line for an error message: the causes joined with `; `.
    pub fn summary(&self) -> String {
        if self.causes.is_empty() {
            return CauseKind::Unknown.label().into();
        }
        self.causes
            .iter()
            .map(Cause::line)
            .collect::<Vec<_>>()
            .join("; ")
    }
    /// The same with personal data and secrets masked, for a report: an element that covers
    /// another is quoted with its text.
    pub fn masked(&self) -> Self {
        use crate::sensitive::mask_for_report as mask;
        let mut d = self.clone();
        for c in &mut d.causes {
            c.detail = mask(&c.detail);
        }
        d.facts.target = mask(&d.facts.target);
        d.facts.element = d.facts.element.as_deref().map(mask);
        d
    }
    pub fn primary(&self) -> CauseKind {
        self.causes
            .first()
            .map(|c| c.kind)
            .unwrap_or(CauseKind::Unknown)
    }
    /// Short machine-readable list for JUnit properties and filters: `low_memory,requests_in_flight`.
    pub fn kinds(&self) -> String {
        if self.causes.is_empty() {
            return "unknown".into();
        }
        self.causes
            .iter()
            .map(|c| c.kind.code())
            .collect::<Vec<_>>()
            .join(",")
    }
    /// Several lines for a report: the causes, then the facts behind them.
    pub fn details(&self) -> String {
        let f = &self.facts;
        let mut out = vec![format!("Likely cause: {}", self.summary())];
        if let Some(p) = &f.runner_phase {
            out.push(format!("Runner: {p}"));
        }
        if let Some(m) = &f.memory {
            out.push(format!(
                "Memory: {:.0} MB free of {:.0} MB ({:.0}% in use){}",
                m.available_mb,
                m.total_mb,
                m.used_percent(),
                if m.limited { ", container limit" } else { "" }
            ));
        }
        if let Some(c) = f.cpu_percent {
            out.push(format!("CPU: {c:.0}% busy"));
        }
        if let Some(b) = f.browser_mb {
            out.push(format!("Browser: {b:.0} MB"));
        }
        if let Some(b) = &f.blazor {
            out.push(format!("Blazor: {}", b.summary()));
        }
        if f.pending_total > 0 {
            out.push(format!("Requests in flight: {}", f.pending_total));
            for p in &f.pending {
                out.push(format!(
                    "  {} {} ({}, {} ms)",
                    p.method, p.url, p.resource_type, p.age_ms
                ));
            }
        }
        if let Some(e) = &f.element {
            out.push(format!("Element check: {e}"));
        }
        if !f.url.is_empty() {
            out.push(format!("Page: {}", f.url));
        }
        out.join("\n")
    }
}

/// Diagnose with only the machine's state (memory and CPU), for a timeout with no page to look
/// at, such as a whole test running out of time before it opened one. Blocks for about 250 ms
/// when `opts.cpu` is on.
pub fn diagnose_machine(action: &str, target: &str, opts: &DiagnoseOptions) -> Diagnosis {
    let mut facts = TimeoutFacts {
        action: action.into(),
        target: target.into(),
        ..Default::default()
    };
    if opts.enabled {
        let m = crate::memory::system_memory();
        if m.total_mb > 0.0 {
            facts.memory = Some(m);
        }
        if opts.cpu {
            facts.cpu_percent =
                crate::memory::cpu_busy_percent(std::time::Duration::from_millis(250));
        }
    }
    diagnose(facts, &opts.thresholds)
}

/// Name the likely causes, most decisive first.
pub fn diagnose(facts: TimeoutFacts, t: &Thresholds) -> Diagnosis {
    let mut causes = Vec::new();
    // where the time went, when it was not in a browser action: this decides the cause, and
    // what the machine looked like is listed after it
    if let Some(p) = &facts.runner_phase {
        causes.push(Cause::new(
            CauseKind::BrowserStartup,
            format!("the runner was still {p} for the test (slow browser start, busy machine, or a browser shared by many tests)"),
        ));
    } else if facts.browser_idle {
        causes.push(Cause::new(
            CauseKind::TestCode,
            "no browser action was running: the time went in the test's own code (a sleep, a database query, a lock, a loop)",
        ));
    }
    // while a page loads there is no document to run the check script in, so it never answers:
    // that says nothing about the page
    let navigating = matches!(facts.action.as_str(), "goto" | "reload" | "back");
    if facts.page_responsive == Some(false) && !navigating {
        causes.push(Cause::new(
            CauseKind::PageUnresponsive,
            "a one-line script did not come back within a second (a long-running script, a hung tab or a dialog)",
        ));
    }
    if let Some(b) = &facts.blazor {
        if b.error_shown {
            causes.push(Cause::new(
                CauseKind::BlazorError,
                if b.error_text.is_empty() {
                    "#blazor-error-ui is showing".to_string()
                } else {
                    format!("#blazor-error-ui is showing: {}", b.error_text)
                },
            ));
        }
        if b.reconnect {
            causes.push(Cause::new(
                CauseKind::BlazorReconnecting,
                "the reconnect dialog is showing",
            ));
        } else if b.hooked && b.handshakes > 0 && !b.connected {
            causes.push(Cause::new(
                CauseKind::BlazorDisconnected,
                format!(
                    "the SignalR circuit closed ({} time(s)) and is not connected",
                    b.closes
                ),
            ));
        } else if b.hooked && b.blazor && b.sockets == 0 && facts.action == "wait_for_blazor" {
            causes.push(Cause::new(
                CauseKind::BlazorDisconnected,
                "no SignalR WebSocket opened",
            ));
        }
    }
    if let Some(m) = &facts.memory
        && m.total_mb > 0.0
        && (m.available_mb < t.low_memory_mb || m.used_percent() >= t.high_memory_percent)
    {
        causes.push(Cause::new(
            CauseKind::LowMemory,
            format!(
                "{:.0} MB free of {:.0} MB ({:.0}% in use){}",
                m.available_mb,
                m.total_mb,
                m.used_percent(),
                facts
                    .browser_mb
                    .map(|b| format!(", browser using {b:.0} MB"))
                    .unwrap_or_default()
            ),
        ));
    }
    if let Some(c) = facts.cpu_percent
        && c >= t.high_cpu_percent
    {
        causes.push(Cause::new(CauseKind::HighCpu, format!("{c:.0}% busy")));
    }
    let slow: Vec<&PendingRequest> = facts
        .pending
        .iter()
        .filter(|p| p.age_ms >= t.slow_request_ms)
        .collect();
    if !slow.is_empty() {
        let shown: Vec<String> = slow
            .iter()
            .take(3)
            .map(|p| format!("{} {} ({} ms)", p.method, p.url, p.age_ms))
            .collect();
        let more = facts.pending_total.saturating_sub(shown.len());
        causes.push(Cause::new(
            CauseKind::RequestsInFlight,
            format!(
                "{}{}",
                shown.join(", "),
                if more > 0 {
                    format!(" and {more} more")
                } else {
                    String::new()
                }
            ),
        ));
    }
    if navigating {
        causes.push(Cause::new(
            CauseKind::SlowNavigation,
            if facts.target.is_empty() {
                "the page did not reach its load event".to_string()
            } else {
                format!("{} did not reach its load event", facts.target)
            },
        ));
    }
    if let Some(e) = &facts.element {
        causes.push(element_cause(e, facts.element_seen_earlier));
    }
    Diagnosis { causes, facts }
}

fn element_cause(reason: &str, seen_earlier: bool) -> Cause {
    let r = reason.to_ascii_lowercase();
    if r.contains("no element matches") {
        return if seen_earlier {
            Cause::new(
                CauseKind::ElementDetached,
                "it was on the page earlier in the wait and was then removed (a re-render)",
            )
        } else {
            Cause::new(
                CauseKind::ElementMissing,
                "nothing on the page matches the selector",
            )
        };
    }
    let kind = if r.contains("another element") || r.contains("covers") {
        CauseKind::ElementCovered
    } else if r.contains("not visible") {
        CauseKind::ElementHidden
    } else if r.contains("disabled") {
        CauseKind::ElementDisabled
    } else if r.contains("moving") || r.contains("animating") {
        CauseKind::ElementMoving
    } else if r.contains("not editable") {
        CauseKind::ElementNotEditable
    } else if r.contains("still attached") || r.contains("still visible") {
        CauseKind::ElementStillPresent
    } else {
        CauseKind::ElementOther
    };
    Cause::new(kind, reason)
}

/// A timeout, with what [`diagnose`] found. It travels inside `anyhow::Error`; get it back with
/// `err.downcast_ref::<TimeoutError>()`.
#[derive(Debug, Clone)]
pub struct TimeoutError {
    pub message: String,
    pub diagnosis: Diagnosis,
}

impl std::fmt::Display for TimeoutError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}\nLikely cause: {}",
            self.message,
            self.diagnosis.summary()
        )
    }
}

impl std::error::Error for TimeoutError {}

/// The diagnosis inside an error, if it is (or wraps) a timeout.
pub fn diagnosis_of(err: &anyhow::Error) -> Option<&Diagnosis> {
    err.chain()
        .find_map(|e| e.downcast_ref::<TimeoutError>())
        .map(|t| &t.diagnosis)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts() -> TimeoutFacts {
        TimeoutFacts {
            action: "click".into(),
            target: "#save".into(),
            timeout_ms: 5000,
            memory: Some(SystemMemory {
                total_mb: 16000.0,
                available_mb: 8000.0,
                limited: false,
            }),
            cpu_percent: Some(20.0),
            page_responsive: Some(true),
            ..Default::default()
        }
    }

    #[test]
    fn healthy_machine_points_at_the_element() {
        let mut f = facts();
        f.element = Some("another element would receive the click: div.overlay".into());
        let d = diagnose(f, &Thresholds::default());
        assert_eq!(d.primary(), CauseKind::ElementCovered);
        assert_eq!(d.causes.len(), 1);
        assert!(d.summary().contains("div.overlay"));
    }

    #[test]
    fn disconnected_circuit_comes_first() {
        let mut f = facts();
        f.element = Some("no element matches".into());
        f.blazor = Some(BlazorState {
            blazor: true,
            hooked: true,
            sockets: 1,
            connected: false,
            handshakes: 1,
            closes: 1,
            ..Default::default()
        });
        let d = diagnose(f, &Thresholds::default());
        assert_eq!(d.primary(), CauseKind::BlazorDisconnected);
        assert_eq!(d.kinds(), "blazor_disconnected,element_missing");
        assert!(d.primary().is_environment());
    }

    #[test]
    fn reconnect_dialog_and_error_banner() {
        let mut f = facts();
        f.blazor = Some(BlazorState {
            blazor: true,
            reconnect: true,
            error_shown: true,
            error_text: "An unhandled error has occurred.".into(),
            ..Default::default()
        });
        let d = diagnose(f, &Thresholds::default());
        assert_eq!(d.causes[0].kind, CauseKind::BlazorError);
        assert_eq!(d.causes[1].kind, CauseKind::BlazorReconnecting);
    }

    #[test]
    fn low_memory_and_busy_cpu() {
        let mut f = facts();
        f.memory = Some(SystemMemory {
            total_mb: 8000.0,
            available_mb: 300.0,
            limited: false,
        });
        f.cpu_percent = Some(97.0);
        f.browser_mb = Some(2100.0);
        let d = diagnose(f, &Thresholds::default());
        assert_eq!(d.causes[0].kind, CauseKind::LowMemory);
        assert!(d.causes[0].detail.contains("300 MB free"));
        assert!(d.causes[0].detail.contains("browser using 2100 MB"));
        assert_eq!(d.causes[1].kind, CauseKind::HighCpu);
    }

    #[test]
    fn high_share_in_use_counts_as_low_memory() {
        let mut f = facts();
        f.memory = Some(SystemMemory {
            total_mb: 64000.0,
            available_mb: 1200.0,
            limited: true,
        });
        let d = diagnose(f, &Thresholds::default());
        assert_eq!(d.primary(), CauseKind::LowMemory);
        assert!(d.details().contains("container limit"));
    }

    #[test]
    fn only_slow_requests_count() {
        let mut f = facts();
        f.pending = vec![
            PendingRequest {
                url: "https://app.test/api/orders?id=***".into(),
                method: "GET".into(),
                resource_type: "Fetch".into(),
                age_ms: 4800,
            },
            PendingRequest {
                url: "https://app.test/fresh".into(),
                method: "GET".into(),
                resource_type: "Fetch".into(),
                age_ms: 50,
            },
        ];
        f.pending_total = 2;
        let d = diagnose(f, &Thresholds::default());
        assert_eq!(d.primary(), CauseKind::RequestsInFlight);
        assert!(d.causes[0].detail.contains("/api/orders?id=***"));
        assert!(!d.causes[0].detail.contains("fresh"));
        assert!(d.causes[0].detail.contains("1 more"));
    }

    #[test]
    fn removed_element_is_detached() {
        let mut f = facts();
        f.element = Some("no element matches".into());
        f.element_seen_earlier = true;
        assert_eq!(
            diagnose(f, &Thresholds::default()).primary(),
            CauseKind::ElementDetached
        );
    }

    #[test]
    fn element_reasons_are_classified() {
        for (r, k) in [
            ("element is not visible", CauseKind::ElementHidden),
            ("element is disabled", CauseKind::ElementDisabled),
            ("element is moving (animating)", CauseKind::ElementMoving),
            ("element is not editable", CauseKind::ElementNotEditable),
            ("still attached", CauseKind::ElementStillPresent),
            (
                "another element covers the frame the element is in: div",
                CauseKind::ElementCovered,
            ),
            ("something new", CauseKind::ElementOther),
        ] {
            assert_eq!(element_cause(r, false).kind, k, "{r}");
        }
    }

    #[test]
    fn unresponsive_page_and_unknown() {
        let mut f = facts();
        f.page_responsive = Some(false);
        assert_eq!(
            diagnose(f, &Thresholds::default()).primary(),
            CauseKind::PageUnresponsive
        );
        let d = diagnose(facts(), &Thresholds::default());
        assert_eq!(d.primary(), CauseKind::Unknown);
        assert_eq!(d.summary(), "no cause found");
        assert_eq!(d.kinds(), "unknown");
    }

    #[test]
    fn runner_phase_and_test_code_come_first() {
        let d = diagnose(
            TimeoutFacts {
                action: "test".into(),
                runner_phase: Some("launching the browser".into()),
                browser_idle: true,
                ..facts()
            },
            &Thresholds::default(),
        );
        assert_eq!(d.primary(), CauseKind::BrowserStartup);
        assert!(d.details().contains("Runner: launching the browser"));
        assert!(!d.kinds().contains("test_code"), "the phase explains it");

        let low = SystemMemory {
            total_mb: 4000.0,
            available_mb: 200.0,
            limited: false,
        };
        let d = diagnose(
            TimeoutFacts {
                action: "test".into(),
                browser_idle: true,
                memory: Some(low),
                ..TimeoutFacts::default()
            },
            &Thresholds::default(),
        );
        assert_eq!(
            d.kinds(),
            "test_code,low_memory",
            "the machine is listed after"
        );
        assert!(!CauseKind::TestCode.is_environment());
        assert!(CauseKind::BrowserStartup.is_environment());

        // a machine-only diagnosis that did not check the browser does not blame the test
        let d = diagnose(
            TimeoutFacts {
                action: "test".into(),
                ..TimeoutFacts::default()
            },
            &Thresholds::default(),
        );
        assert_eq!(d.primary(), CauseKind::Unknown);
    }

    #[test]
    fn navigation_that_never_loads() {
        let d = diagnose(
            TimeoutFacts {
                action: "goto".into(),
                target: "https://app.test/orders".into(),
                pending: vec![PendingRequest {
                    url: "https://app.test/api/orders".into(),
                    method: "GET".into(),
                    resource_type: "Fetch".into(),
                    age_ms: 9000,
                }],
                pending_total: 1,
                // the check script cannot run before the document arrives
                page_responsive: Some(false),
                ..facts()
            },
            &Thresholds::default(),
        );
        assert_eq!(
            d.kinds(),
            "requests_in_flight,slow_navigation",
            "root cause first"
        );
        assert!(CauseKind::SlowNavigation.is_environment());
        let codes: Vec<String> = [CauseKind::BrowserStartup, CauseKind::TestCode]
            .iter()
            .map(|k| {
                serde_json::to_value(k)
                    .unwrap()
                    .as_str()
                    .unwrap()
                    .to_string()
            })
            .collect();
        assert_eq!(
            codes,
            ["browser_startup", "test_code"],
            "code() matches serde"
        );
    }

    #[test]
    fn timeout_error_carries_the_diagnosis() {
        let mut f = facts();
        f.element = Some("element is not visible".into());
        let e: anyhow::Error = TimeoutError {
            message: "Timeout 5000ms waiting for `#save` to be visible".into(),
            diagnosis: diagnose(f, &Thresholds::default()),
        }
        .into();
        let e = e.context("click #save");
        let d = diagnosis_of(&e).expect("diagnosis");
        assert_eq!(d.primary(), CauseKind::ElementHidden);
        let shown = format!("{:#}", e);
        assert!(shown.contains("Likely cause: element hidden"), "{shown}");
    }
}
