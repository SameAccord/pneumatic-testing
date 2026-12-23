//! Failure triage: sort a failed (or healed, or retried) test into what a person does next.
//!
//! [`classify`] reads what is already known about a failure, and nothing else (no page access,
//! so it runs in a report, a runner or an agent the same way):
//!
//! | kind | means | next step |
//! |---|---|---|
//! | [`FailureKind::MissingFeature`] | the feature inventory says the element's feature is gone | ask the team: removed on purpose, or a bug |
//! | [`FailureKind::FlowChanged`] | the steps no longer match the app (a control moved to another page, an element gone with nothing like it) | rewrite the steps |
//! | [`FailureKind::UiChange`] | the element is there under a new selector (moved or renamed) | accept the proposed locator patch |
//! | [`FailureKind::RealBug`] | the app answered wrong: a 5xx, a page exception, a Blazor error banner, a wrong value | file a bug with the screenshot and page state |
//! | [`FailureKind::Flaky`] | timing: passed on a retry, slow requests, a moving or covered element | fix the wait, not the app |
//! | [`FailureKind::Environment`] | the machine or browser: low memory, high CPU, a crashed tab, a lost circuit | rerun; look at the server |
//! | [`FailureKind::TestProblem`] | the test itself: a bad selector, an error in the script | fix the test |
//!
//! The order matters: a missing feature is never reported as a UI change (so it is never
//! healed), and an app error outranks a timeout it caused.

use serde::{Deserialize, Serialize};

use crate::diagnose::CauseKind;
use crate::error::ErrorKind;
use crate::selfheal::Drift;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    MissingFeature,
    FlowChanged,
    UiChange,
    RealBug,
    Flaky,
    Environment,
    TestProblem,
    Unknown,
}

impl FailureKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::MissingFeature => "missing feature",
            Self::FlowChanged => "flow changed",
            Self::UiChange => "UI change",
            Self::RealBug => "real bug",
            Self::Flaky => "flaky timing",
            Self::Environment => "environment",
            Self::TestProblem => "test problem",
            Self::Unknown => "unknown",
        }
    }
}

/// What is known about one failure. Fill what you have; the rest stays empty.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Signals {
    /// the test passed in the end
    pub passed: bool,
    /// how many attempts it took (1 = first try)
    pub attempts: u32,
    /// the error message of the (first) failure
    pub message: String,
    pub error_kind: Option<ErrorKind>,
    /// timeout causes, most likely first
    pub causes: Vec<CauseKind>,
    /// selectors self-healing replaced during the test
    pub drift: Vec<Drift>,
    /// candidates a heal or a timeout message listed for a selector that found nothing
    pub similar_elements: usize,
    /// what the app did wrong while the test ran: `500 POST /api/save`, `page error: ...`,
    /// `Blazor error banner`
    pub app_errors: Vec<String>,
    /// the test's history: `flaky`, `broken`, `stable`, `new`
    pub history: Option<String>,
    /// features the inventory says are missing, for the elements this test used
    pub missing_features: Vec<String>,
    /// features the inventory says moved to another page
    pub moved_features: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Triage {
    pub kind: FailureKind,
    /// why, in a sentence
    pub reason: String,
    /// what a person does next
    pub next: String,
    /// `high`, `medium` or `low`
    pub confidence: String,
}

impl Triage {
    fn new(kind: FailureKind, confidence: &str, reason: impl Into<String>, next: &str) -> Self {
        Self {
            kind,
            reason: reason.into(),
            next: next.into(),
            confidence: confidence.into(),
        }
    }

    /// `triage: UI change (high): ... Next: ...`
    pub fn line(&self) -> String {
        format!(
            "triage: {} ({}): {} Next: {}",
            self.kind.label(),
            self.confidence,
            self.reason,
            self.next
        )
    }
}

fn says(msg: &str, words: &[&str]) -> bool {
    let m = msg.to_lowercase();
    words.iter().any(|w| m.contains(w))
}

/// Sort a failure. See the module docs for the order.
pub fn classify(s: &Signals) -> Triage {
    use FailureKind::*;
    let first = s.message.lines().next().unwrap_or("").trim();
    if let Some(f) = s.missing_features.first() {
        return Triage::new(
            MissingFeature,
            "high",
            format!(
                "the feature inventory says {f} is gone from this version{}; it was not healed",
                more(&s.missing_features)
            ),
            "ask the team whether it was removed on purpose; if not, file a bug. If it was, \
             retire or rewrite the test.",
        );
    }
    if let Some(f) = s.moved_features.first() {
        return Triage::new(
            FlowChanged,
            "high",
            format!("{f} moved to another page{}", more(&s.moved_features)),
            "update the test's steps to go where the control is now (not a locator fix).",
        );
    }
    if s.passed {
        if !s.drift.is_empty() {
            return Triage::new(
                UiChange,
                "high",
                format!(
                    "passed after self-healing {} selector(s): {}",
                    s.drift.len(),
                    s.drift[0].line()
                ),
                "review and apply the proposed locator patch, or fix the selectors by hand.",
            );
        }
        if s.attempts > 1 {
            return Triage::new(
                Flaky,
                "high",
                format!("passed on attempt {}; first failure: {first}", s.attempts),
                "make the wait explicit (for the response, the element state or the Blazor \
                 circuit) instead of retrying.",
            );
        }
        return Triage::new(Unknown, "high", "it passed", "nothing to do.");
    }
    let blazor_error = s.causes.contains(&CauseKind::BlazorError);
    if !s.app_errors.is_empty() || blazor_error {
        let what = s
            .app_errors
            .first()
            .cloned()
            .unwrap_or_else(|| "the Blazor error banner showed".into());
        return Triage::new(
            RealBug,
            "high",
            format!("the app reported an error while the test ran: {what}"),
            "file a bug with the screenshot, the page state and the failing request.",
        );
    }
    if let Some(k) = s.error_kind
        && matches!(
            k,
            ErrorKind::TabCrashed | ErrorKind::BrowserGone | ErrorKind::Launch
        )
    {
        return Triage::new(
            Environment,
            "high",
            format!("{k}: the browser or tab died, not the test"),
            "rerun; if it repeats, look at memory on the test machine.",
        );
    }
    if s.error_kind == Some(ErrorKind::Unresponsive) {
        return Triage::new(
            Environment,
            "high",
            "unresponsive: the browser or the page stopped answering (frozen, not crashed)"
                .to_string(),
            "rerun; if the same screen freezes again, open it by hand: a page that hangs on its \
             own (an endless script) is an application bug.",
        );
    }
    let env = [
        CauseKind::LowMemory,
        CauseKind::HighCpu,
        CauseKind::BrowserStartup,
        CauseKind::BlazorDisconnected,
    ];
    if let Some(c) = s.causes.iter().find(|c| env.contains(c)) {
        return Triage::new(
            Environment,
            "medium",
            format!("{} when it timed out", c.label()),
            "rerun on a quieter machine; check the server and the test machine's memory.",
        );
    }
    if matches!(
        s.error_kind,
        Some(ErrorKind::Selector | ErrorKind::PageScript)
    ) || s.causes.contains(&CauseKind::TestCode)
    {
        return Triage::new(
            TestProblem,
            "high",
            format!("the test's own code or selector failed: {first}"),
            "fix the selector or script.",
        );
    }
    let missing =
        s.causes.contains(&CauseKind::ElementMissing) || says(&s.message, &["no element matches"]);
    if missing {
        if s.similar_elements > 0 {
            return Triage::new(
                UiChange,
                "medium",
                format!(
                    "the selector found nothing, but {} similar element(s) are on the page",
                    s.similar_elements
                ),
                "check the suggested selector in the message, or run with self-healing and a \
                 feature inventory to get a patch.",
            );
        }
        return Triage::new(
            FlowChanged,
            "low",
            "the element is gone and nothing like it is on the page",
            "compare the page with the feature inventory: a missing feature is a bug or a \
             removal; otherwise the flow changed.",
        );
    }
    let timing = [
        CauseKind::PageUnresponsive,
        CauseKind::RequestsInFlight,
        CauseKind::SlowNavigation,
        CauseKind::ElementMoving,
        CauseKind::ElementCovered,
        CauseKind::BlazorReconnecting,
        CauseKind::ElementDetached,
    ];
    if let Some(c) = s.causes.iter().find(|c| timing.contains(c)) {
        let conf = if s.history.as_deref() == Some("flaky") {
            "high"
        } else {
            "medium"
        };
        return Triage::new(
            Flaky,
            conf,
            format!("timing: {}", c.label()),
            "wait for the response or the element's state, not a fixed time.",
        );
    }
    if says(
        &s.message,
        &["expected", "assert", "mismatch", "to equal", "to have"],
    ) {
        return Triage::new(
            RealBug,
            if s.history.as_deref() == Some("flaky") {
                "low"
            } else {
                "medium"
            },
            format!("the page showed a different value: {first}"),
            "check the value with the team or the database; file a bug if the app is wrong.",
        );
    }
    if s.history.as_deref() == Some("flaky") {
        return Triage::new(
            Flaky,
            "low",
            "this test has failed and passed on the same code before",
            "look at the trace of the failing attempt for a race.",
        );
    }
    Triage::new(
        Unknown,
        "low",
        format!("not enough to tell: {first}"),
        "open the trace and screenshot.",
    )
}

fn more(v: &[String]) -> String {
    if v.len() > 1 {
        format!(" (and {} more)", v.len() - 1)
    } else {
        String::new()
    }
}

/// Features a refused heal named as missing (`not healed: the feature inventory says X is
/// missing from `page``), as `X on `page``.
pub fn missing_in_message(msg: &str) -> Vec<String> {
    const LEAD: &str = "the feature inventory says ";
    const MID: &str = " is missing from `";
    let mut out = Vec::new();
    let mut rest = msg;
    while let Some(i) = rest.find(LEAD) {
        rest = &rest[i + LEAD.len()..];
        let Some(j) = rest.find(MID) else { continue };
        let feature = &rest[..j];
        let after = &rest[j + MID.len()..];
        let page = after.split('`').next().unwrap_or("");
        let item = format!("{feature} on `{page}`");
        if !feature.contains('\n') && !out.contains(&item) {
            out.push(item);
        }
    }
    out
}

impl Signals {
    /// Signals from a test's outcome as a runner sees it; the message supplies the similar
    /// elements and the features a refused heal named as missing.
    pub fn from_outcome(
        passed: bool,
        attempts: u32,
        message: &str,
        error_kind: Option<ErrorKind>,
        causes: Vec<CauseKind>,
        drift: Vec<Drift>,
    ) -> Self {
        Signals {
            passed,
            attempts,
            message: message.to_string(),
            error_kind,
            causes,
            drift,
            similar_elements: similar_in_message(message),
            missing_features: missing_in_message(message),
            ..Signals::default()
        }
    }
}

/// How many similar elements a timeout or heal message lists (`similar elements:` lines).
pub fn similar_in_message(msg: &str) -> usize {
    let Some(i) = msg.find("imilar element") else {
        return 0;
    };
    let rest = &msg[i..];
    // one line per candidate (`  - sel (0.91)`), or the timeout hint's `sel (0.91), sel (0.40)`
    let listed = rest
        .lines()
        .skip(1)
        .take_while(|l| l.trim_start().starts_with('-'))
        .count();
    if listed > 0 {
        return listed;
    }
    let line = rest.lines().next().unwrap_or("");
    line.matches(" (0.").count() + line.matches(" (1.").count()
}

#[cfg(test)]
mod tests {
    #[test]
    fn missing_features_from_a_refused_heal() {
        let m = "waiting for `#print`: timed out after 5.0 s (not healed: the feature \
                 inventory says button \"Print\" is missing from `/records/:id` in this version \
                 (removed, or moved to another page); that is a finding for a person, not a \
                 locator to fix)";
        let v = super::missing_in_message(m);
        assert_eq!(v, vec!["button \"Print\" on `/records/:id`".to_string()]);
        let s = super::Signals::from_outcome(false, 1, m, None, vec![], vec![]);
        assert_eq!(super::classify(&s).kind, super::FailureKind::MissingFeature);
    }

    use super::*;
    use crate::selfheal::DriftKind;

    fn drift() -> Drift {
        Drift {
            selector: "#go".into(),
            healed_to: "role=button[name=\"Find\"]".into(),
            kind: DriftKind::Renamed,
            score: 0.9,
            runner_up: None,
            why: vec![],
            action: "act".into(),
            url: String::new(),
            source: "saved".into(),
            test: String::new(),
            inventory: String::new(),
            approval: Default::default(),
        }
    }

    #[test]
    fn missing_feature_outranks_everything() {
        let s = Signals {
            missing_features: vec!["button \"Print\"".into()],
            message: "Timeout 5000ms waiting for #print: no element matches".into(),
            similar_elements: 3,
            ..Default::default()
        };
        let t = classify(&s);
        assert_eq!(t.kind, FailureKind::MissingFeature);
        assert!(t.line().contains("not healed") || t.reason.contains("not healed"));
    }

    #[test]
    fn sorts_the_common_cases() {
        let k = |s: Signals| classify(&s).kind;
        assert_eq!(
            k(Signals {
                passed: true,
                drift: vec![drift()],
                ..Default::default()
            }),
            FailureKind::UiChange
        );
        assert_eq!(
            k(Signals {
                passed: true,
                attempts: 2,
                message: "Timeout".into(),
                ..Default::default()
            }),
            FailureKind::Flaky
        );
        assert_eq!(
            k(Signals {
                app_errors: vec!["500 POST /api/save".into()],
                causes: vec![CauseKind::RequestsInFlight],
                ..Default::default()
            }),
            FailureKind::RealBug
        );
        assert_eq!(
            k(Signals {
                causes: vec![CauseKind::LowMemory],
                ..Default::default()
            }),
            FailureKind::Environment
        );
        assert_eq!(
            k(Signals {
                error_kind: Some(ErrorKind::TabCrashed),
                ..Default::default()
            }),
            FailureKind::Environment
        );
        assert_eq!(
            k(Signals {
                causes: vec![CauseKind::ElementMissing],
                similar_elements: 2,
                ..Default::default()
            }),
            FailureKind::UiChange
        );
        assert_eq!(
            k(Signals {
                causes: vec![CauseKind::ElementMissing],
                ..Default::default()
            }),
            FailureKind::FlowChanged
        );
        assert_eq!(
            k(Signals {
                moved_features: vec!["tab \"History\"".into()],
                ..Default::default()
            }),
            FailureKind::FlowChanged
        );
        assert_eq!(
            k(Signals {
                causes: vec![CauseKind::SlowNavigation],
                ..Default::default()
            }),
            FailureKind::Flaky
        );
        assert_eq!(
            k(Signals {
                message: "expected \"Active\" but found \"Inactive\"".into(),
                ..Default::default()
            }),
            FailureKind::RealBug
        );
        assert_eq!(
            k(Signals {
                error_kind: Some(ErrorKind::Selector),
                ..Default::default()
            }),
            FailureKind::TestProblem
        );
        assert_eq!(k(Signals::default()), FailureKind::Unknown);
    }

    #[test]
    fn counts_similar_elements_in_messages() {
        let m = "Timeout 5000ms waiting for #go: no element matches\nsimilar elements:\n  - `role=button[name=\"Find\"]` (0.91)\n  - `#x` (0.4)\n";
        assert_eq!(similar_in_message(m), 2);
        let m = "Timeout: no element matches. Similar elements on the page now (has the selector changed?): #a (0.91), #b (0.40)";
        assert_eq!(similar_in_message(m), 2);
        assert_eq!(similar_in_message("Timeout"), 0);
    }
}
