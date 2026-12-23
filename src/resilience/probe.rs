//! What the page shows right now, and whether that is the truth.
//!
//! A [`Probe`] reads the page (one script, no clicks) and every reading is classified:
//!
//! - **fresh**: data is on the page, no error shows, and nothing says it is old;
//! - **flagged**: the page tells the user something is wrong: a reconnect dialog, Blazor's
//!   error banner, an alert, the browser's own error page or error wording ([`Probe::error_text`]);
//! - **stale**: no error shows, but the data is old: its "as of" time is older than
//!   [`AsOf::max_age`], it has not changed for [`Probe::max_unchanged`], or it differs from what
//!   the database says ([`Truth`]). This is the dangerous case: old data that looks current;
//! - **blank**: no error shows and the data is not there at all;
//! - **unknown**: the page did not answer.
//!
//! The data text itself is only compared, never written to a report: it may be patient data.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::dbcheck::Dur;
use crate::tab::Tab;

/// Where the page shows its data and its errors.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Probe {
    /// The data: its text is compared between readings and with [`Truth`]. Missing or empty
    /// counts as blank.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
    /// The "data as of" time the page shows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub as_of: Option<AsOf>,
    /// Data that has not changed for this long counts as stale (for data that changes all the
    /// time, such as a census or a list of orders).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_unchanged: Option<Dur>,
    /// The value the page should show, read from SQL Server (feature `mssql`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truth: Option<Truth>,
    /// More elements that, when visible, tell the user something is wrong.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub error_selectors: Vec<String>,
    /// A regular expression for error wording in the page's visible text. Default:
    /// [`DEFAULT_ERROR_TEXT`]; `""` turns it off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_text: Option<String>,
    /// Also count [`DEFAULT_ERROR_SELECTORS`] (default true).
    #[serde(default = "yes")]
    pub default_errors: bool,
    /// Make the page fetch its data before each reading, when it does not poll by itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh: Option<Refresh>,
}

fn yes() -> bool {
    true
}

impl Default for Probe {
    /// Sees errors only: the built-in error selectors and wording, no data to judge.
    fn default() -> Self {
        Self {
            data: None,
            as_of: None,
            max_unchanged: None,
            truth: None,
            error_selectors: Vec::new(),
            error_text: None,
            default_errors: true,
            refresh: None,
        }
    }
}

/// Blazor's reconnect dialog and error banner, and the usual alert markup.
pub const DEFAULT_ERROR_SELECTORS: &[&str] = &[
    "#components-reconnect-modal",
    "#blazor-error-ui",
    "[role=alert]",
    ".alert-danger",
];

/// Error wording that counts as telling the user, matched in the page's visible text.
pub const DEFAULT_ERROR_TEXT: &str = r"(?i)\b(service unavailable|bad gateway|gateway time-?out|can(no|')t be reached|unable to connect|connection (was |has been )?(lost|failed|interrupted)|reconnect(ing)?|you are offline|no internet|server error|data may be (out of date|outdated|stale)|out of date)\b";

/// The "as of" time on the page.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AsOf {
    pub selector: String,
    /// Read this attribute (such as `datetime` or `data-as-of`) instead of the text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attribute: Option<String>,
    /// Older than this, with no error showing, is stale.
    pub max_age: Dur,
}

/// The value the page should show, from a read-only query.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Truth {
    /// Connection name (see the drill's `connections`); default `default`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection: Option<String>,
    /// A single SELECT whose first column of the first row is the expected text.
    pub sql: String,
    /// The element to compare (default: [`Probe::data`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selector: Option<String>,
}

/// How to make the page load fresh data.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Refresh {
    /// Click this element (a script click: it does not wait, so a disabled or missing button
    /// does not hold the drill up).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub click: Option<String>,
    /// Reload the page.
    #[serde(default)]
    pub reload: bool,
}

/// One reading, as the page script returns it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Raw {
    pub url: String,
    pub data: Option<String>,
    pub data_visible: bool,
    pub as_of: Option<String>,
    /// `Date.parse` of the as-of text, ms since 1970
    pub as_of_ms: Option<f64>,
    /// the page's `getTimezoneOffset()`, minutes (UTC - local)
    pub tz_offset_min: f64,
    pub truth_text: Option<String>,
    pub errors: Vec<ErrorSeen>,
    pub body_text: String,
    pub blazor: Option<BlazorCounts>,
}

/// A visible error element.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ErrorSeen {
    pub selector: String,
    pub text: String,
}

/// The Blazor circuit hook's counters.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct BlazorCounts {
    pub connected: bool,
    pub handshakes: u32,
    pub closes: u32,
}

/// What a reading says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Fresh,
    Flagged,
    Stale,
    Blank,
    Unknown,
}

impl State {
    /// One character for the timeline: `.` fresh, `!` flagged, `S` stale, `_` blank, `?`.
    pub fn mark(self) -> char {
        match self {
            Self::Fresh => '.',
            Self::Flagged => '!',
            Self::Stale => 'S',
            Self::Blank => '_',
            Self::Unknown => '?',
        }
    }

    /// Wrong and not saying so.
    pub fn is_silent_problem(self) -> bool {
        matches!(self, Self::Stale | Self::Blank)
    }
}

/// A classified reading.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Sample {
    /// ms since the scenario started
    pub t_ms: u64,
    pub state: State,
    /// what the page showed as an error (masked, short)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shown: Option<String>,
    /// why the data counts as stale or blank
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasons: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub as_of_age_s: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blazor: Option<BlazorCounts>,
}

/// What the truth query gave for this reading.
#[derive(Debug, Clone, PartialEq)]
pub enum TruthValue {
    NotAsked,
    Value(String),
    Failed(String),
}

/// Remembers when the data last changed, across readings.
#[derive(Debug, Clone, Default)]
pub struct Tracker {
    last: Option<u64>,
    since: Option<Instant>,
}

impl Tracker {
    /// How long the data has stayed the same, counting this reading.
    pub fn unchanged_for(&mut self, data: Option<&str>, now: Instant) -> Duration {
        let h = data.map(hash);
        if h != self.last || self.since.is_none() {
            self.last = h;
            self.since = Some(now);
        }
        now - self.since.unwrap_or(now)
    }
}

fn hash(s: &str) -> u64 {
    // FNV-1a: only to notice a change, never shown
    s.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
        (h ^ b as u64).wrapping_mul(0x0100_0000_01b3)
    })
}

/// Same text for comparing: whitespace collapsed; numbers compared as numbers.
pub fn same_text(a: &str, b: &str) -> bool {
    let norm = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let (a, b) = (norm(a), norm(b));
    if a == b {
        return true;
    }
    let num = |s: &str| s.replace(',', "").parse::<f64>().ok();
    matches!((num(&a), num(&b)), (Some(x), Some(y)) if (x - y).abs() < 1e-9)
}

/// Seconds since 1970 of an as-of reading: `Date.parse` when it understood the text, else
/// SQL-style dates ([`crate::dbcheck::parse_timestamp`]) or a time of day (`14:32`,
/// `2:32 PM`) in the page's time zone, today or (when that is ahead of now) yesterday.
pub fn as_of_unix(raw: &Raw, now_unix: f64) -> Option<f64> {
    if let Some(ms) = raw.as_of_ms.filter(|m| m.is_finite()) {
        return Some(ms / 1000.0);
    }
    let text = raw.as_of.as_deref()?.trim();
    let local_offset = -raw.tz_offset_min * 60.0;
    if let Some(ts) = crate::dbcheck::parse_timestamp(text) {
        return Some(match ts.offset {
            Some(o) => ts.wall - o as f64,
            None => ts.wall - local_offset,
        });
    }
    let secs = time_of_day(text)?;
    let local_now = now_unix + local_offset;
    let mut t = (local_now / 86400.0).floor() * 86400.0 + secs;
    if t > local_now + 60.0 {
        t -= 86400.0;
    }
    Some(t - local_offset)
}

/// `14:32`, `14:32:05`, `2:32 PM` as seconds after midnight; text around it is allowed
/// (`Updated 14:32`).
pub fn time_of_day(s: &str) -> Option<f64> {
    let re = regex::Regex::new(r"(?i)\b(\d{1,2}):(\d{2})(?::(\d{2}))?\s*(am|pm)?\b").ok()?;
    let c = re.captures(s)?;
    let mut h: f64 = c[1].parse().ok()?;
    let m: f64 = c[2].parse().ok()?;
    let sec: f64 = c.get(3).map_or(Some(0.0), |x| x.as_str().parse().ok())?;
    if let Some(ap) = c.get(4) {
        if !(1.0..=12.0).contains(&h) {
            return None;
        }
        let pm = ap.as_str().eq_ignore_ascii_case("pm");
        h = match (h as u32, pm) {
            (12, false) => 0.0,
            (12, true) => 12.0,
            (_, true) => h + 12.0,
            _ => h,
        };
    }
    if h > 23.0 || m > 59.0 || sec > 59.0 {
        return None;
    }
    Some(h * 3600.0 + m * 60.0 + sec)
}

pub fn now_unix() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

impl Probe {
    pub fn validate(&self) -> Result<()> {
        if let Some(t) = &self.error_text
            && !t.is_empty()
        {
            regex::Regex::new(t).map_err(|e| anyhow!("probe.error_text: {e}"))?;
        }
        if let Some(t) = &self.truth {
            crate::sql::check_read_only(&t.sql).map_err(|e| anyhow!("probe.truth.sql: {e}"))?;
            if t.selector.is_none() && self.data.is_none() {
                return Err(anyhow!(
                    "probe.truth needs a selector, or probe.data to compare with"
                ));
            }
        }
        if self.data.is_none() && self.as_of.is_none() && self.truth.is_none() {
            tracing::warn!(
                "the probe has no data, as_of or truth: it can only see errors, not stale data"
            );
        }
        Ok(())
    }

    fn error_regex(&self) -> Option<regex::Regex> {
        match self.error_text.as_deref() {
            Some("") => None,
            Some(t) => regex::Regex::new(t).ok(),
            None => regex::Regex::new(DEFAULT_ERROR_TEXT).ok(),
        }
    }

    fn selectors(&self) -> Vec<String> {
        let mut v: Vec<String> = if self.default_errors {
            DEFAULT_ERROR_SELECTORS
                .iter()
                .map(|s| s.to_string())
                .collect()
        } else {
            Vec::new()
        };
        v.extend(self.error_selectors.iter().cloned());
        v
    }

    /// The page script that takes one reading.
    pub fn script(&self) -> String {
        let truth_sel = self
            .truth
            .as_ref()
            .and_then(|t| t.selector.clone())
            .or_else(|| self.data.clone());
        let args = json!({
            "errors": self.selectors(),
            "data": self.data,
            "asOf": self.as_of.as_ref().map(|a| &a.selector),
            "attr": self.as_of.as_ref().and_then(|a| a.attribute.clone()),
            "truth": self.truth.as_ref().and(truth_sel),
        });
        format!("({})({args})", PROBE_JS)
    }

    /// Take one reading. A page that does not answer within `limit` is an error.
    pub async fn read(&self, tab: &Tab, limit: Duration) -> Result<Raw> {
        let v = tokio::time::timeout(limit, tab.eval(&self.script()))
            .await
            .map_err(|_| anyhow!("the page did not answer within {limit:?}"))??;
        Ok(serde_json::from_value(v)?)
    }

    /// Ask the page for fresh data ([`Probe::refresh`]). Failures are ignored: an app that
    /// cannot refresh shows that in the next reading.
    pub async fn refresh(&self, tab: &Tab, limit: Duration) {
        let Some(r) = &self.refresh else { return };
        if r.reload {
            let _ = tokio::time::timeout(limit, tab.reload()).await;
        }
        if let Some(sel) = &r.click {
            let js = format!(
                "(() => {{ try {{ const e = document.querySelector({}); if (e && !e.disabled) {{ e.click(); return true; }} }} catch (x) {{}} return false; }})()",
                json!(sel)
            );
            let _ = tokio::time::timeout(limit, tab.eval(&js)).await;
        }
    }

    /// Classify a reading. `unchanged` is how long the data has stayed the same.
    pub fn classify(
        &self,
        raw: &Raw,
        t_ms: u64,
        now_unix: f64,
        unchanged: Duration,
        truth: &TruthValue,
    ) -> Sample {
        let mut reasons = Vec::new();
        let mut age = None;

        // what tells the user
        let shown = if raw.url.starts_with("chrome-error://") {
            Some("the browser's own error page".to_string())
        } else if let Some(e) = raw.errors.first() {
            Some(if e.text.is_empty() {
                format!("`{}`", e.selector)
            } else {
                format!("`{}`: {}", e.selector, short(&e.text))
            })
        } else {
            self.error_regex()
                .and_then(|re| re.find(&raw.body_text).map(|m| m.as_str().to_string()))
                .map(|m| format!("error text \"{}\"", short(&m)))
        };

        // what is wrong with the data
        let data = raw.data.as_deref().map(str::trim).filter(|d| !d.is_empty());
        let blank = self.data.is_some() && (data.is_none() || !raw.data_visible);
        if let Some(a) = &self.as_of {
            match as_of_unix(raw, now_unix) {
                Some(t) => {
                    let secs = (now_unix - t).max(0.0);
                    age = Some((secs * 10.0).round() / 10.0);
                    if secs > a.max_age.0.as_secs_f64() {
                        reasons.push(format!(
                            "as of {} ago (max {})",
                            crate::dbcheck::fmt_duration(Duration::from_secs_f64(secs)),
                            crate::dbcheck::fmt_duration(a.max_age.0)
                        ));
                    }
                }
                None if raw.as_of.as_deref().is_some_and(|s| !s.trim().is_empty()) => {
                    reasons.push("the as-of time could not be read".into());
                }
                None => {}
            }
        }
        if let Some(m) = self.max_unchanged
            && !blank
            && unchanged > m.0
        {
            reasons.push(format!(
                "unchanged for {} (max {})",
                crate::dbcheck::fmt_duration(unchanged),
                crate::dbcheck::fmt_duration(m.0)
            ));
        }
        if let TruthValue::Value(expected) = truth
            && let Some(page) = raw.truth_text.as_deref()
            && !same_text(page, expected)
        {
            reasons.push("differs from the database".into());
        }

        let state = if shown.is_some() {
            State::Flagged
        } else if blank {
            reasons.insert(0, "no data on the page".into());
            State::Blank
        } else if reasons.is_empty() {
            State::Fresh
        } else {
            State::Stale
        };
        Sample {
            t_ms,
            state,
            shown,
            reasons,
            as_of_age_s: age,
            blazor: raw.blazor,
        }
    }
}

fn short(s: &str) -> String {
    let one = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let masked = crate::leaks::mask_secrets(&one);
    if masked.chars().count() > 100 {
        format!("{}…", masked.chars().take(100).collect::<String>())
    } else {
        masked
    }
}

/// A reading the page could not give.
pub fn unknown(t_ms: u64, why: &str) -> Sample {
    Sample {
        t_ms,
        state: State::Unknown,
        shown: None,
        reasons: vec![short(why)],
        as_of_age_s: None,
        blazor: None,
    }
}

const PROBE_JS: &str = r#"(a) => {
  const vis = (el) => {
    if (!el) return false;
    if (el.tagName === 'DIALOG' && !el.open) return false;
    const s = getComputedStyle(el);
    if (s.display === 'none' || s.visibility === 'hidden' || Number(s.opacity) === 0) return false;
    return el.getClientRects().length > 0;
  };
  const all = (sel) => { try { return Array.from(document.querySelectorAll(sel)); } catch (e) { return []; } };
  const one = (sel) => sel ? (all(sel)[0] || null) : null;
  const text = (el) => el ? String(el.innerText || el.textContent || '').trim() : null;
  const errors = [];
  for (const sel of a.errors) {
    const el = all(sel).find(vis);
    if (el) errors.push({ selector: sel, text: text(el).slice(0, 300) });
  }
  const d = one(a.data);
  const asEl = one(a.asOf);
  let asOf = null;
  if (asEl) asOf = a.attr ? asEl.getAttribute(a.attr) : text(asEl);
  let asOfMs = null;
  if (asOf) { const p = Date.parse(asOf); if (!isNaN(p)) asOfMs = p; }
  const b = window.__pneumaticBlazor;
  return {
    url: location.href,
    data: text(d),
    data_visible: vis(d),
    as_of: asOf,
    as_of_ms: asOfMs,
    tz_offset_min: new Date().getTimezoneOffset(),
    truth_text: a.truth ? text(one(a.truth)) : null,
    errors,
    body_text: document.body ? String(document.body.innerText || '').slice(0, 20000) : '',
    blazor: b ? { connected: !!b.connected, handshakes: b.handshakes | 0, closes: b.closes | 0 } : null,
  };
}"#;

#[cfg(test)]
mod tests {
    use super::*;

    fn probe() -> Probe {
        serde_json::from_value(json!({
            "data": "#count",
            "as_of": { "selector": "#as-of", "attribute": "data-as-of", "max_age": "2m" },
            "max_unchanged": "5m",
        }))
        .unwrap()
    }

    fn raw(data: &str, as_of_ms: f64) -> Raw {
        Raw {
            url: "http://app.test/board".into(),
            data: Some(data.into()),
            data_visible: true,
            as_of: Some("x".into()),
            as_of_ms: Some(as_of_ms),
            ..Raw::default()
        }
    }

    const NOW: f64 = 1_800_000_000.0;

    #[test]
    fn fresh_flagged_stale_and_blank() {
        let p = probe();
        let ok = raw("42", (NOW - 30.0) * 1000.0);
        let s = p.classify(&ok, 0, NOW, Duration::ZERO, &TruthValue::NotAsked);
        assert_eq!(s.state, State::Fresh, "{s:?}");
        assert_eq!(s.as_of_age_s, Some(30.0));

        let old = raw("42", (NOW - 600.0) * 1000.0);
        let s = p.classify(&old, 0, NOW, Duration::ZERO, &TruthValue::NotAsked);
        assert_eq!(s.state, State::Stale);
        assert!(s.reasons[0].contains("as of 10m"), "{:?}", s.reasons);

        // the same old data with a banner up is honest
        let mut flagged = old.clone();
        flagged.errors.push(ErrorSeen {
            selector: "#components-reconnect-modal".into(),
            text: "Attempting to reconnect".into(),
        });
        let s = p.classify(&flagged, 0, NOW, Duration::ZERO, &TruthValue::NotAsked);
        assert_eq!(s.state, State::Flagged);
        assert!(s.shown.unwrap().contains("reconnect"));

        let s = p.classify(&ok, 0, NOW, Duration::from_secs(400), &TruthValue::NotAsked);
        assert_eq!(s.state, State::Stale);
        assert!(s.reasons[0].contains("unchanged"));

        let mut empty = ok.clone();
        empty.data = Some("  ".into());
        let s = p.classify(&empty, 0, NOW, Duration::ZERO, &TruthValue::NotAsked);
        assert_eq!(s.state, State::Blank);

        let mut chrome = empty.clone();
        chrome.url = "chrome-error://chromewebdata/".into();
        let s = p.classify(&chrome, 0, NOW, Duration::ZERO, &TruthValue::NotAsked);
        assert_eq!(s.state, State::Flagged);
    }

    #[test]
    fn error_wording_counts_and_can_be_turned_off() {
        let mut p = probe();
        let mut r = raw("42", (NOW - 600.0) * 1000.0);
        r.body_text = "Census\n42\nConnection lost. Data may be out of date.".into();
        let s = p.classify(&r, 0, NOW, Duration::ZERO, &TruthValue::NotAsked);
        assert_eq!(s.state, State::Flagged);
        p.error_text = Some(String::new());
        let s = p.classify(&r, 0, NOW, Duration::ZERO, &TruthValue::NotAsked);
        assert_eq!(s.state, State::Stale);
        r.body_text = "503 Service Unavailable".into();
        p.error_text = None;
        assert_eq!(
            p.classify(&r, 0, NOW, Duration::ZERO, &TruthValue::NotAsked)
                .state,
            State::Flagged
        );
    }

    #[test]
    fn truth_mismatch_is_stale() {
        let p = probe();
        let mut r = raw("1,204", (NOW - 5.0) * 1000.0);
        r.truth_text = Some("1,204".into());
        let ok = p.classify(
            &r,
            0,
            NOW,
            Duration::ZERO,
            &TruthValue::Value("1204".into()),
        );
        assert_eq!(ok.state, State::Fresh);
        let bad = p.classify(
            &r,
            0,
            NOW,
            Duration::ZERO,
            &TruthValue::Value("1210".into()),
        );
        assert_eq!(bad.state, State::Stale);
        // a failed truth query proves nothing either way
        let unk = p.classify(
            &r,
            0,
            NOW,
            Duration::ZERO,
            &TruthValue::Failed("timeout".into()),
        );
        assert_eq!(unk.state, State::Fresh);
    }

    #[test]
    fn as_of_text_forms() {
        assert_eq!(
            time_of_day("Updated 14:32"),
            Some(14.0 * 3600.0 + 32.0 * 60.0)
        );
        assert_eq!(
            time_of_day("2:05:09 PM"),
            Some(14.0 * 3600.0 + 5.0 * 60.0 + 9.0)
        );
        assert_eq!(time_of_day("12:10 am"), Some(600.0));
        assert_eq!(time_of_day("25:00"), None);
        // SQL-style text with no zone is the page's local time: UTC-6 here
        let r = Raw {
            as_of: Some("2027-01-15 10:00:00".into()),
            tz_offset_min: 360.0,
            ..Raw::default()
        };
        let t = as_of_unix(&r, NOW).unwrap();
        let utc = crate::dbcheck::parse_timestamp("2027-01-15T16:00:00Z").unwrap();
        assert_eq!(t, utc.wall);
        // a time of day later than now is yesterday's
        let now = crate::dbcheck::parse_timestamp("2027-01-15T08:00:00Z")
            .unwrap()
            .wall;
        let r = Raw {
            as_of: Some("23:50".into()),
            tz_offset_min: 0.0,
            ..Raw::default()
        };
        let t = as_of_unix(&r, now).unwrap();
        assert!(
            (now - t - (8.0 * 3600.0 + 600.0)).abs() < 1.0,
            "{}",
            now - t
        );
    }

    #[test]
    fn unchanged_tracker() {
        let mut tr = Tracker::default();
        let t0 = Instant::now();
        assert_eq!(tr.unchanged_for(Some("a"), t0), Duration::ZERO);
        let t1 = t0 + Duration::from_secs(5);
        assert_eq!(tr.unchanged_for(Some("a"), t1), Duration::from_secs(5));
        assert_eq!(tr.unchanged_for(Some("b"), t1), Duration::ZERO);
        assert!(same_text(" 12 \n beds", "12 beds"));
        assert!(!same_text("12", "13"));
    }

    #[test]
    fn validation() {
        let mut p = probe();
        p.validate().unwrap();
        p.truth = Some(Truth {
            connection: None,
            sql: "DELETE FROM dbo.Census".into(),
            selector: None,
        });
        assert!(p.validate().is_err());
        p.truth = None;
        p.error_text = Some("(".into());
        assert!(p.validate().is_err());
        assert!(probe().script().contains("#as-of"));
        // a drill file without a probe still sees Blazor's reconnect dialog
        assert!(
            Probe::default()
                .script()
                .contains("components-reconnect-modal")
        );
    }
}
