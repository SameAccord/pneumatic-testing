//! Timeout diagnosis for [`Tab`]: what the page and the machine looked like when the time ran
//! out (see [`crate::diagnose`]).

use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::Tab;
use crate::diagnose::{
    DiagnoseOptions, Diagnosis, PendingRequest, TimeoutError, TimeoutFacts, diagnose,
};
use crate::observe::now;
use crate::sensitive::Scanner;
use crate::trace::mask_url;

/// Most in-flight requests listed in a diagnosis.
const MAX_LISTED: usize = 20;

/// What a tab is busy with right now: the public action that is running and, while it waits
/// for an element, the last thing the element check said. A test runner reads it when a whole
/// test times out, to tell a stuck browser action from time spent in the test's own code.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Activity {
    /// `click`, `goto`, `wait_for`, `expect`... (`act` for an action waiting on its element)
    pub action: String,
    /// the selector or address, as given (not masked)
    pub target: String,
    pub elapsed_ms: u64,
    /// the last element check (`element is not visible`), when the action waits on one
    pub element: Option<String>,
    /// the selector matched something earlier in the wait
    pub element_seen_earlier: bool,
}

pub(crate) struct Busy {
    action: String,
    target: String,
    started: Instant,
    element: Option<(String, bool)>,
}

/// Clears the running action when the outermost action ends.
pub(crate) struct BusyGuard<'a>(&'a Mutex<Option<Busy>>);

impl Drop for BusyGuard<'_> {
    fn drop(&mut self) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

impl Tab {
    /// How timeouts are diagnosed (on by default; `PNEUMATIC_DIAGNOSE=0` turns it off).
    pub fn set_diagnose(&self, o: DiagnoseOptions) {
        *self.diagnose.lock().unwrap_or_else(|e| e.into_inner()) = o;
    }

    pub fn diagnose_options(&self) -> DiagnoseOptions {
        self.diagnose
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The diagnosis of this tab's most recent timeout, if any.
    pub fn last_timeout(&self) -> Option<Diagnosis> {
        self.last_timeout
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Forget the last timeout (the test runner does this between tests).
    pub fn clear_last_timeout(&self) {
        *self.last_timeout.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// The public action running on this tab now, `None` when it is idle (the test is in its
    /// own code between actions).
    pub fn activity(&self) -> Option<Activity> {
        let g = self.busy.lock().unwrap_or_else(|e| e.into_inner());
        g.as_ref().map(|b| Activity {
            action: b.action.clone(),
            target: b.target.clone(),
            elapsed_ms: b.started.elapsed().as_millis() as u64,
            element: b.element.as_ref().map(|(e, _)| e.clone()),
            element_seen_earlier: b.element.as_ref().is_some_and(|(_, s)| *s),
        })
    }

    /// Mark `action` as running until the guard drops. Only the outermost action counts (a
    /// click waits for its element inside), so a nested call returns `None`.
    pub(crate) fn begin_busy(&self, action: &str, target: &str) -> Option<BusyGuard<'_>> {
        let mut g = self.busy.lock().unwrap_or_else(|e| e.into_inner());
        if g.is_some() {
            return None;
        }
        *g = Some(Busy {
            action: action.into(),
            target: target.into(),
            started: Instant::now(),
            element: None,
        });
        Some(BusyGuard(&self.busy))
    }

    /// What the element check said last, for [`Tab::activity`].
    pub(crate) fn note_element(&self, reason: &str, seen_earlier: bool) {
        if let Some(b) = self.busy.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            match &mut b.element {
                Some((r, s)) => {
                    r.clear();
                    r.push_str(reason);
                    *s = seen_earlier;
                }
                None => b.element = Some((reason.to_string(), seen_earlier)),
            }
        }
    }

    /// The browser's process id, so a diagnosis can include its memory. The driver sets it.
    pub fn set_browser_pid(&self, pid: Option<u32>) {
        *self.browser_pid.lock().unwrap_or_else(|e| e.into_inner()) = pid;
    }

    /// Look at the page and the machine now and name what would make an action time out.
    /// Takes up to about two seconds. `element` is the last element check's reason and
    /// whether the selector matched earlier.
    pub async fn diagnose_now(
        &self,
        action: &str,
        target: &str,
        element: Option<(String, bool)>,
    ) -> Diagnosis {
        let opts = self.diagnose_options();
        let scanner = Scanner::default_ref();
        let target = if target.contains("://") {
            mask_url(scanner, target)
        } else {
            target.to_string()
        };
        let (element, seen_earlier) = match element {
            Some((e, s)) if !e.is_empty() => (Some(e), s),
            _ => (None, false),
        };
        let mut facts = TimeoutFacts {
            action: action.into(),
            target,
            timeout_ms: self.timeout.as_millis() as u64,
            element,
            element_seen_earlier: seen_earlier,
            ..Default::default()
        };
        if !opts.enabled {
            return diagnose(facts, &opts.thresholds);
        }

        let pid = *self.browser_pid.lock().unwrap_or_else(|e| e.into_inner());
        let cpu = opts.cpu;
        let machine = tokio::task::spawn_blocking(move || {
            let mem = crate::memory::system_memory();
            let browser = pid.and_then(|p| crate::watchdog::usage_now(Some(p)).ok());
            let cpu = if cpu {
                crate::memory::cpu_busy_percent(Duration::from_millis(250))
            } else {
                None
            };
            (mem, browser, cpu)
        });

        let second = Duration::from_secs(1);
        let responsive = match tokio::time::timeout(second, self.eval("1")).await {
            Ok(Ok(_)) => Some(true),
            Ok(Err(_)) => None, // between documents
            Err(_) => Some(false),
        };
        if responsive != Some(false) {
            if let Ok(Ok(st)) = tokio::time::timeout(second, self.blazor_state()).await
                && (st.blazor || st.hooked)
            {
                facts.blazor = Some(st);
            }
            if let Ok(Ok(Some(u))) = tokio::time::timeout(second, self.page.url()).await {
                facts.url = mask_url(scanner, &u);
            }
        }
        facts.page_responsive = responsive;

        let t = now();
        let inflight = self.obs.lock().map(|g| g.in_flight()).unwrap_or_default();
        facts.pending_total = inflight.len();
        let mut pending: Vec<PendingRequest> = inflight
            .into_iter()
            .map(|r| PendingRequest {
                url: mask_url(scanner, &r.url),
                method: r.method,
                resource_type: r.resource_type,
                age_ms: ((t - r.time).max(0.0) * 1000.0) as u64,
            })
            .collect();
        pending.truncate(MAX_LISTED);
        facts.pending = pending;

        if let Ok((mem, browser, cpu)) = machine.await {
            if mem.total_mb > 0.0 {
                facts.memory = Some(mem);
            }
            facts.browser_mb = browser.map(|u| u.browser_mb).filter(|mb| *mb > 0.0);
            facts.cpu_percent = cpu;
        }
        diagnose(facts, &opts.thresholds)
    }

    /// Build the error for a timeout: diagnose, remember the diagnosis, note it in the trace.
    pub(crate) async fn timeout_error(
        &self,
        action: &str,
        target: &str,
        message: String,
        element: Option<(String, bool)>,
    ) -> anyhow::Error {
        let d = self.diagnose_now(action, target, element).await;
        self.trace_meta("timeout_cause", &d.summary());
        self.trace_meta("timeout_details", &d.details());
        *self.last_timeout.lock().unwrap_or_else(|e| e.into_inner()) = Some(d.clone());
        TimeoutError {
            message,
            diagnosis: d,
        }
        .into()
    }
}
