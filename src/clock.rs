//! A fake clock for the page, like Playwright's `page.clock`: tests set the date and move time
//! on instead of waiting for it. An idle-logoff test runs 15 minutes of the page's timers in
//! well under a second, and date logic (midnight, a 07:00 shift change, a daylight-saving
//! night) can be checked on any day.
//!
//! ```no_run
//! # async fn demo(tab: &pneumatic::Tab) -> anyhow::Result<()> {
//! use std::time::Duration;
//! use pneumatic::clock::ClockOptions;
//! // a paused clock at 06:59 on the night the clocks go back, in the tab's time zone
//! tab.set_timezone("America/Chicago").await?;
//! tab.clock().install(&ClockOptions::paused_at("2026-11-01T01:59:00")).await?;
//! tab.goto("http://app.test/ward").await?;
//! tab.clock().run_for(Duration::from_secs(15 * 60)).await?; // the idle timer fires
//! # Ok(()) }
//! ```
//!
//! How it works: a script installed before the page's own ones (in every new document of the
//! tab, and in the current one) replaces `Date`, `setTimeout`, `setInterval` and
//! `performance.now`. A running clock moves with real time from the time it was given; a
//! paused one stands still until [`Clock::run_for`], [`Clock::fast_forward`] or
//! [`Clock::resume`]. After a navigation the new page starts at the clock's time.
//!
//! Limits, so a test reads right:
//! - Only the page's time moves. The server's clock does not: a server-side session timeout
//!   still needs real waiting (the idle check says which side it checked).
//! - `requestAnimationFrame`, CSS animations and web workers keep real time.
//! - Timers started by scripts whose URL contains a [`ClockOptions::keep_real`] entry stay
//!   real. The default keeps Blazor's `/_framework/` scripts on real time, so a Blazor Server
//!   circuit's SignalR heartbeat does not time out while the app's own timers jump ahead.
//! - Pop-up windows and frames the page already had when the clock was installed in it get
//!   their own clock; the commands here drive the main frame's.

use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use chromiumoxide::cdp::browser_protocol::page::{
    AddScriptToEvaluateOnNewDocumentParams, RemoveScriptToEvaluateOnNewDocumentParams,
    ScriptIdentifier,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::tab::Tab;

/// The page-side clock, with `__PNEUMATIC_CLOCK_INIT__` for its starting state.
pub const CLOCK_JS: &str = include_str!("js/clock.js");

/// A point in time for the clock: milliseconds since the Unix epoch, or a date string the
/// page's `Date` reads (`2026-03-08T01:59:00` is local time in the tab's time zone, so it
/// follows [`Tab::set_timezone`]; `2026-03-08T07:59:00Z` is UTC).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ClockTime {
    Millis(i64),
    Text(String),
}

impl From<i64> for ClockTime {
    fn from(v: i64) -> Self {
        Self::Millis(v)
    }
}
impl From<&str> for ClockTime {
    fn from(v: &str) -> Self {
        Self::Text(v.into())
    }
}
impl From<String> for ClockTime {
    fn from(v: String) -> Self {
        Self::Text(v)
    }
}
impl From<std::time::SystemTime> for ClockTime {
    fn from(t: std::time::SystemTime) -> Self {
        let ms = match t.duration_since(std::time::UNIX_EPOCH) {
            Ok(d) => d.as_millis() as i64,
            Err(e) => -(e.duration().as_millis() as i64),
        };
        Self::Millis(ms)
    }
}

impl ClockTime {
    fn to_json(&self) -> Value {
        match self {
            Self::Millis(m) => json!(m),
            Self::Text(s) => json!(s),
        }
    }
}

/// Default for [`ClockOptions::keep_real`]: Blazor's framework scripts (with SignalR inside).
pub const KEEP_REAL_DEFAULT: &[&str] = &["/_framework/"];

/// How to install the clock.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClockOptions {
    /// Where the clock starts; `None` is now.
    pub time: Option<ClockTime>,
    /// Start paused: time stands still until `run_for`, `fast_forward` or `resume`.
    pub paused: bool,
    /// Script URL parts whose timers keep real time (see the module notes).
    pub keep_real: Vec<String>,
}

impl Default for ClockOptions {
    fn default() -> Self {
        Self {
            time: None,
            paused: false,
            keep_real: KEEP_REAL_DEFAULT.iter().map(|s| s.to_string()).collect(),
        }
    }
}

impl ClockOptions {
    /// Running from `time`.
    pub fn at(time: impl Into<ClockTime>) -> Self {
        Self {
            time: Some(time.into()),
            ..Self::default()
        }
    }
    /// Standing still at `time`.
    pub fn paused_at(time: impl Into<ClockTime>) -> Self {
        Self {
            time: Some(time.into()),
            paused: true,
            ..Self::default()
        }
    }
}

/// What the clock says after a command.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClockState {
    /// the page's `Date.now()`
    pub time_ms: i64,
    /// the same in UTC, ISO 8601
    pub iso: String,
    /// the same as the page's `Date` prints it, in the tab's time zone
    pub local: String,
    pub paused: bool,
    /// `Date` is held at a fixed time ([`Clock::set_fixed_time`])
    pub fixed: bool,
    /// timers waiting
    pub timers: usize,
    /// timers fired since this page installed the clock
    pub fired: u64,
}

/// The new-document script in force, so a command can replace it with the clock's latest
/// time (a page opened later starts from there).
pub struct Installed {
    id: ScriptIdentifier,
    keep_real: Vec<String>,
}

/// The fake clock of a tab: [`Tab::clock`].
pub struct Clock<'a> {
    tab: &'a Tab,
}

/// The script for a new document, starting from `state`.
pub fn script(time_ms: f64, paused: bool, fixed: Option<f64>, keep_real: &[String]) -> String {
    let real_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0);
    let init = json!({
        "date": time_ms,
        "paused": paused,
        "fixed": fixed,
        "keepReal": keep_real,
        "realAt": real_at,
    });
    CLOCK_JS.replace("__PNEUMATIC_CLOCK_INIT__", &init.to_string())
}

const API: &str = "globalThis[Symbol.for('pneumatic.clock')]";

impl<'a> Clock<'a> {
    pub(crate) fn new(tab: &'a Tab) -> Self {
        Self { tab }
    }

    /// Install the clock in this tab: in the current page now and in every page it opens
    /// later. Installing again starts over from `o`.
    pub async fn install(&self, o: &ClockOptions) -> Result<ClockState> {
        let start = match &o.time {
            None => std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as f64)
                .unwrap_or(0.0),
            Some(ClockTime::Millis(m)) => *m as f64,
            Some(ClockTime::Text(s)) => {
                // read with the page's own Date, so local times follow the tab's time zone
                let v = self
                    .tab
                    .eval(&format!(
                        "(() => {{ const D = (globalThis[Symbol.for('pneumatic.clock.real')] || {{}}).Date || Date; return new D({}).getTime(); }})()",
                        json!(s)
                    ))
                    .await?;
                match v.as_f64() {
                    Some(ms) if ms.is_finite() => ms,
                    _ => bail!(
                        "the page's Date can't read `{s}` as a time (try 2026-03-08T01:59:00)"
                    ),
                }
            }
        };
        // a page that already has a clock (installed before) is set to the new start instead
        let already = self.tab.eval(&format!("!!{API}")).await?.as_bool() == Some(true);
        self.register(start, o.paused, None, o.keep_real.clone(), !already)
            .await?;
        if already {
            self.call(&format!("{API}.setFixedTime(null)")).await?;
            self.call(&format!("{API}.setSystemTime({start})")).await?;
            if o.paused {
                self.call(&format!("{API}.pause()")).await?;
            } else {
                self.call(&format!("{API}.resume()")).await?;
            }
        }
        self.state()
            .await?
            .ok_or_else(|| anyhow!("the clock did not install in this page"))
    }

    /// Move time on by `d`, firing every timer that falls due, in order, as if the page had
    /// been left open that long (intervals fire each time). Then the clock goes on as before
    /// (running or paused).
    pub async fn run_for(&self, d: Duration) -> Result<ClockState> {
        self.command(&format!("{API}.runFor({})", d.as_millis()))
            .await
    }

    /// Jump `d` ahead, as a laptop waking from sleep: each timer that fell due fires once.
    pub async fn fast_forward(&self, d: Duration) -> Result<ClockState> {
        self.command(&format!("{API}.fastForward({})", d.as_millis()))
            .await
    }

    /// Run on to `time` (firing timers on the way) and stop there. Errors if `time` is
    /// before the clock's time: use [`Clock::set_system_time`] to go back.
    pub async fn pause_at(&self, time: impl Into<ClockTime>) -> Result<ClockState> {
        let t = time.into().to_json();
        self.command(&format!("{API}.pauseAt({t})")).await
    }

    /// Stop time.
    pub async fn pause(&self) -> Result<ClockState> {
        self.command(&format!("{API}.pause()")).await
    }

    /// Let time run with the real clock again.
    pub async fn resume(&self) -> Result<ClockState> {
        self.command(&format!("{API}.resume()")).await
    }

    /// Change the date without firing any timer, as when someone changes the PC's clock
    /// (also backwards).
    pub async fn set_system_time(&self, time: impl Into<ClockTime>) -> Result<ClockState> {
        let t = time.into().to_json();
        self.command(&format!("{API}.setSystemTime({t})")).await
    }

    /// Make `Date` always say `time` (`None`: follow the clock again). Timers keep running.
    pub async fn set_fixed_time(&self, time: Option<ClockTime>) -> Result<ClockState> {
        let t = time.map_or(Value::Null, |t| t.to_json());
        self.command(&format!("{API}.setFixedTime({t})")).await
    }

    /// The clock's time and timers, or `None` when this page has no fake clock.
    pub async fn state(&self) -> Result<Option<ClockState>> {
        let v = self
            .tab
            .eval(&format!("{API} ? {API}.state() : null"))
            .await?;
        if v.is_null() {
            return Ok(None);
        }
        Ok(Some(serde_json::from_value(v)?))
    }

    /// Whether the tab has a clock installed.
    pub fn installed(&self) -> bool {
        self.tab.clock_script.lock().unwrap().is_some()
    }

    /// Run a command, then carry the clock's new time into pages opened later.
    async fn command(&self, js: &str) -> Result<ClockState> {
        let keep_real = match &*self.tab.clock_script.lock().unwrap() {
            Some(i) => i.keep_real.clone(),
            None => bail!("no fake clock in this tab: call clock().install() first"),
        };
        if self.tab.eval(&format!("!!{API}")).await?.as_bool() != Some(true) {
            bail!(
                "this page has no fake clock (it was opened by another tab, or loaded before \
                 install from a cache): install it again"
            );
        }
        let v = self.call(js).await?;
        let s: ClockState = serde_json::from_value(v)?;
        let fixed = if s.fixed {
            Some(s.time_ms as f64)
        } else {
            None
        };
        // a fixed Date hides the clock's own time; the next page starts at the fixed time
        self.register(s.time_ms as f64, s.paused, fixed, keep_real, false)
            .await?;
        Ok(s)
    }

    async fn call(&self, js: &str) -> Result<Value> {
        self.tab.eval(js).await.map_err(|e| {
            anyhow!(
                "{}",
                e.to_string().replace("page script error: ", "clock: ")
            )
        })
    }

    /// Replace the new-document script; `now` also runs it in the current page (and its
    /// frames).
    async fn register(
        &self,
        time_ms: f64,
        paused: bool,
        fixed: Option<f64>,
        keep_real: Vec<String>,
        now: bool,
    ) -> Result<()> {
        let old = self.tab.clock_script.lock().unwrap().take();
        if let Some(old) = old {
            self.tab
                .page()
                .execute(RemoveScriptToEvaluateOnNewDocumentParams::new(old.id))
                .await?;
        }
        let src = script(time_ms, paused, fixed, &keep_real);
        let mut p = AddScriptToEvaluateOnNewDocumentParams::new(src.clone());
        if now {
            p.run_immediately = Some(true);
        }
        let r = self.tab.page().execute(p).await?;
        *self.tab.clock_script.lock().unwrap() = Some(Installed {
            id: r.result.identifier,
            keep_real,
        });
        if now {
            // `runImmediately` is new in Chrome 125; on older ones this installs it in the
            // current page (the script does nothing where the clock is already in)
            self.tab.eval(&src).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_carries_its_start() {
        let s = script(1_000.0, true, None, &["/_framework/".into()]);
        assert!(!s.contains("__PNEUMATIC_CLOCK_INIT__"));
        assert!(
            s.contains(r#""date":1000.0"#) || s.contains(r#""date":1000"#),
            "{s}"
        );
        assert!(s.contains(r#""keepReal":["/_framework/"]"#));
    }

    #[test]
    fn times_read_from_json_and_values() {
        let o: ClockOptions =
            serde_json::from_str(r#"{"time": "2026-11-01T01:59:00", "paused": true}"#).unwrap();
        assert_eq!(o.time, Some(ClockTime::Text("2026-11-01T01:59:00".into())));
        assert_eq!(o.keep_real, vec!["/_framework/".to_string()]);
        let o: ClockOptions = serde_json::from_str(r#"{"time": 1700000000000}"#).unwrap();
        assert_eq!(o.time, Some(ClockTime::Millis(1_700_000_000_000)));
        assert_eq!(
            ClockTime::from(std::time::UNIX_EPOCH + Duration::from_millis(5)),
            ClockTime::Millis(5)
        );
        assert_eq!(ClockTime::from("x").to_json(), json!("x"));
    }
}
