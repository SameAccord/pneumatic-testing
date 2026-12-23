//! Wait for a Blazor app to be ready before acting on it.
//!
//! A Blazor Server page is often prerendered: the buttons are visible and enabled before the
//! SignalR circuit is up, and clicks in that window do nothing. That is a classic source of
//! "random" timeouts. pneumatic installs a small script before any page script
//! (`blazor_hook.js`, on by default, `LaunchOptions::blazor_hook`) that records when the
//! circuit's SignalR handshake completes and when the socket closes. [`Tab::wait_for_blazor`]
//! waits until:
//!
//! - `window.Blazor` exists (the framework script ran),
//! - the circuit is connected (handshake done, socket still open), when `require_circuit`,
//! - no reconnect dialog (`#components-reconnect-modal`) is showing,
//! - optionally, your own expression is truthy (for example a "loaded" marker your app sets).
//!
//! It fails fast, with the reason, when the `#blazor-error-ui` banner shows. Set
//! `LaunchOptions::blazor` (or `Tab::set_blazor_wait`) to run this check before every action.
//!
//! For Blazor WebAssembly and Blazor Hybrid there is no circuit: use `require_circuit: false`
//! ([`BlazorWait::webassembly`], [`BlazorWait::hybrid`]). If the app falls
//! back from WebSockets to long polling, the hook cannot see the handshake: use
//! `require_circuit: false` plus `expression`.

use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::tab::Tab;

pub(crate) const HOOK_JS: &str = include_str!("js/blazor_hook.js");

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct BlazorWait {
    /// `None` uses the tab's default timeout.
    #[serde(with = "opt_ms")]
    pub timeout: Option<Duration>,
    /// Wait for the SignalR circuit (Blazor Server). Turn off for Blazor WebAssembly.
    pub require_circuit: bool,
    /// Also wait for `window.Blazor` to exist.
    pub require_blazor: bool,
    /// Extra JavaScript expression that must be truthy.
    pub expression: Option<String>,
    /// Once ready, how long it must stay ready (a circuit that drops right away is not ready).
    #[serde(with = "ms")]
    pub settle: Duration,
}

impl Default for BlazorWait {
    fn default() -> Self {
        Self {
            timeout: None,
            require_circuit: true,
            require_blazor: true,
            expression: None,
            settle: Duration::from_millis(100),
        }
    }
}

impl BlazorWait {
    /// Blazor WebAssembly: no circuit to wait for.
    pub fn webassembly() -> Self {
        Self {
            require_circuit: false,
            ..Default::default()
        }
    }

    /// Blazor Hybrid (`BlazorWebView` in a WinForms, WPF or MAUI app): components run in
    /// .NET and talk to the page in-process, so there is no circuit either. Waits for
    /// `window.Blazor` and fails fast on the error banner.
    pub fn hybrid() -> Self {
        Self::webassembly()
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

mod opt_ms {
    use serde::{Deserialize, Deserializer, Serializer};
    use std::time::Duration;
    pub fn serialize<S: Serializer>(d: &Option<Duration>, s: S) -> Result<S::Ok, S::Error> {
        match d {
            Some(d) => s.serialize_some(&(d.as_millis() as u64)),
            None => s.serialize_none(),
        }
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Duration>, D::Error> {
        Ok(Option::<u64>::deserialize(d)?.map(Duration::from_millis))
    }
}

/// What the page reported on the last check.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct BlazorState {
    pub blazor: bool,
    pub hooked: bool,
    pub sockets: u32,
    pub connected: bool,
    pub handshakes: u32,
    pub closes: u32,
    pub reconnect: bool,
    pub error_shown: bool,
    pub error_text: String,
    pub ready_state: String,
}

impl BlazorState {
    /// Why it is not ready yet, or `None` when ready.
    pub fn not_ready(&self, o: &BlazorWait) -> Option<String> {
        if o.require_blazor && !self.blazor {
            return Some("window.Blazor is not defined yet (blazor.*.js has not run)".into());
        }
        if o.require_circuit {
            if !self.hooked {
                return Some(
                    "the circuit hook is not installed (LaunchOptions::blazor_hook is off, or the page loaded before the tab existed)"
                        .into(),
                );
            }
            if self.sockets == 0 {
                return Some("no SignalR WebSocket opened yet".into());
            }
            if !self.connected {
                return Some(if self.handshakes > 0 {
                    format!("the circuit disconnected (closed {} time(s))", self.closes)
                } else {
                    "the SignalR handshake has not completed".into()
                });
            }
        }
        if self.reconnect {
            return Some("the reconnect dialog is showing".into());
        }
        None
    }

    pub fn summary(&self) -> String {
        format!(
            "Blazor loaded: {}, circuit sockets: {}, connected: {}, handshakes: {}, closes: {}, reconnect dialog: {}, error banner: {}",
            self.blazor,
            self.sockets,
            self.connected,
            self.handshakes,
            self.closes,
            self.reconnect,
            self.error_shown
        )
    }
}

fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

impl Tab {
    /// Current Blazor state of the page.
    pub async fn blazor_state(&self) -> Result<BlazorState> {
        let v = self.helpers("L.blazorState()").await?;
        Ok(serde_json::from_value(v)?)
    }

    /// Wait until the Blazor app is ready (see the module docs). Errors name what was missing.
    pub async fn wait_for_blazor(&self, o: &BlazorWait) -> Result<BlazorState> {
        let timeout = o.timeout.unwrap_or(self.timeout());
        self.wait_for_blazor_until(o, Instant::now() + timeout, timeout)
            .await
    }

    pub(crate) async fn wait_for_blazor_until(
        &self,
        o: &BlazorWait,
        deadline: Instant,
        timeout: Duration,
    ) -> Result<BlazorState> {
        let _busy = self.begin_busy("wait_for_blazor", "");
        let mut ready_since: Option<Instant> = None;
        let mut last = String::from("page not checked yet");
        let mut last_state = BlazorState::default();
        loop {
            match self.blazor_state().await {
                Ok(st) => {
                    if st.error_shown {
                        bail!(
                            "Blazor shows its error banner (#blazor-error-ui){}",
                            if st.error_text.is_empty() {
                                String::new()
                            } else {
                                format!(": {}", st.error_text)
                            }
                        );
                    }
                    let mut reason = st.not_ready(o);
                    if reason.is_none()
                        && let Some(expr) = &o.expression
                    {
                        match self.evaluate(expr).await {
                            Ok(v) if truthy(&v) => {}
                            Ok(_) => reason = Some(format!("`{expr}` is not truthy yet")),
                            Err(e) => reason = Some(format!("`{expr}` failed: {e}")),
                        }
                    }
                    match reason {
                        None => {
                            let since = *ready_since.get_or_insert_with(Instant::now);
                            if since.elapsed() >= o.settle {
                                return Ok(st);
                            }
                        }
                        Some(r) => {
                            ready_since = None;
                            last = r;
                        }
                    }
                    last_state = st;
                }
                // a navigation in the middle of a check: try again
                Err(e) => {
                    ready_since = None;
                    last = e.to_string();
                }
            }
            if Instant::now() >= deadline {
                let msg = format!(
                    "Blazor not ready after {} ms: {last}. ({})",
                    timeout.as_millis(),
                    last_state.summary()
                );
                return Err(self.timeout_error("wait_for_blazor", "", msg, None).await);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readiness_reasons() {
        let o = BlazorWait::default();
        let mut s = BlazorState::default();
        assert!(s.not_ready(&o).unwrap().contains("window.Blazor"));
        s.blazor = true;
        assert!(s.not_ready(&o).unwrap().contains("hook"));
        s.hooked = true;
        assert!(s.not_ready(&o).unwrap().contains("no SignalR"));
        s.sockets = 1;
        assert!(s.not_ready(&o).unwrap().contains("handshake"));
        s.connected = true;
        s.handshakes = 1;
        assert!(s.not_ready(&o).is_none());
        s.reconnect = true;
        assert!(s.not_ready(&o).unwrap().contains("reconnect"));
        s.reconnect = false;
        s.connected = false;
        s.closes = 1;
        assert!(s.not_ready(&o).unwrap().contains("disconnected"));
        assert!(s.not_ready(&BlazorWait::webassembly()).is_none());
        let j: BlazorWait =
            serde_json::from_str(r#"{"timeout":5000,"require_circuit":false}"#).unwrap();
        assert_eq!(j.timeout, Some(Duration::from_secs(5)));
        assert!(!j.require_circuit && j.require_blazor);
    }
}
