//! Clock-change and time-zone edge cases for medication and event times, with the fake clock
//! ([`crate::clock`]) and the tab's time zone ([`crate::tab::Tab::set_timezone`]).
//!
//! [`edge_cases`] finds, for a year and the tab's time zone, the moments where times go wrong:
//!
//! - `dst-fall-back`: the clocks go back and one hour happens twice (01:30 is two different
//!   times that night).
//! - `dst-spring-forward`: the clocks go forward and one hour never happens (02:30 does not
//!   exist that night; a dose "every 4 hours" from 23:00 is due at 04:00, not 03:00).
//! - `midnight`: an event late in the evening must stay on its day, the next one on the next.
//! - `leap-day`: 29 February (the next leap year from the year asked for).
//! - `year-end`: 31 December to 1 January.
//!
//! Each case says where to start the paused clock ([`TimeCase::start`]). The test then does
//! what a user does (gives a dose, records an event, opens the chart), notes the real moment
//! of each event as a [`TimeEvent`], reads what the screen shows ([`Shown`]) and calls
//! [`check`]. For each event:
//!
//! - `times.wrong` (high): the time shown is not the event's time. The message says how it is
//!   wrong when it can tell: an hour out on a clock-change day, the wrong day (a UTC date near
//!   midnight), the wrong year, UTC shown as local time.
//! - `times.nonexistent` (high): the time shown does not exist in this time zone (it falls in
//!   the skipped hour).
//! - `times.ambiguous` (medium): the time falls in the repeated hour and the screen does not
//!   say which one (no zone like `CDT`/`CST` and no offset).
//! - `times.wrong-zone` (high): the zone or offset shown is not the one in force then.
//! - `times.order` (high): the events are listed by clock time, not by real time ([`TimeRules::order`]).
//! - `times.unreadable` (medium): the text does not match [`TimeRules::format`].
//!
//! ```no_run
//! # async fn demo(tab: &pneumatic::Tab) -> anyhow::Result<()> {
//! use pneumatic::patient::times::{self, Shown, TimeEvent, TimeRules};
//! tab.set_timezone("America/Chicago").await?;
//! for case in times::edge_cases(tab, 2026).await? {
//!     case.start(tab).await?;                       // paused 90 minutes before the edge
//!     tab.goto("http://app.test/mar").await?;
//!     // ... give a dose every 30 minutes across the edge, noting each real time ...
//!     let given = vec![TimeEvent::new("dose 1", case.start_ms)];
//!     let shown = vec![Shown::new("dose 1", &tab.text("#dose-1 .time").await?)];
//!     let r = times::check(tab, &given, &shown, &TimeRules::new("MM/DD/YYYY HH:mm")).await?;
//!     assert!(r.ok(), "{}: {}", case.id, r.summary(10));
//! }
//! # Ok(()) }
//! ```

use anyhow::Result;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::SafetyReport;
use crate::clock::{ClockOptions, ClockState};
use crate::format::{DateParts, parse_date_parts};
use crate::security::Severity;
use crate::tab::Tab;

/// A moment where times go wrong, in the tab's time zone.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TimeCase {
    /// `dst-fall-back`, `dst-spring-forward`, `midnight`, `leap-day`, `year-end`
    pub id: String,
    pub title: String,
    /// The edge itself (ms since the epoch): the first moment after the change.
    pub edge_ms: i64,
    /// Where to start the clock: 90 minutes before the edge.
    pub start_ms: i64,
    /// The edge in local time, as the page's `Date` shows it.
    pub edge_local: String,
    /// What to look for.
    pub notes: String,
}

impl TimeCase {
    /// Install the fake clock paused at [`TimeCase::start_ms`].
    pub async fn start(&self, tab: &Tab) -> Result<ClockState> {
        tab.clock()
            .install(&ClockOptions::paused_at(self.start_ms))
            .await
    }
}

const REAL_DATE: &str = "((globalThis[Symbol.for('pneumatic.clock.real')] || {}).Date || Date)";

/// Page-side helpers: wall time of an instant, instants of a wall time, zone names.
fn js(body: &str) -> String {
    format!(
        "(() => {{ const D = {REAL_DATE};
  const pad = (n, w = 2) => String(n).padStart(w, '0');
  const wall = t => {{ const d = new D(t); return [d.getFullYear(), d.getMonth() + 1, d.getDate(),
      d.getHours(), d.getMinutes(), d.getSeconds()]; }};
  const key = t => wall(t).join(',');
  const iso = t => {{ const w = wall(t); return w[0] + '-' + pad(w[1]) + '-' + pad(w[2]) + ' ' + pad(w[3]) + ':' + pad(w[4]); }};
  const zone = t => {{ try {{ const p = new Intl.DateTimeFormat('en-US', {{ timeZoneName: 'short' }})
      .formatToParts(new D(t)).find(p => p.type === 'timeZoneName'); return p ? p.value : ''; }}
      catch (_) {{ return ''; }} }};
  const off = t => -new D(t).getTimezoneOffset();
  const repeated = t => {{ const k = key(t); for (let d = -180; d <= 180; d += 15) {{
      if (d !== 0 && key(t + d * 60000) === k) return true; }} return false; }};
  const local = t => ({{ ms: t, parts: wall(t), offset_min: off(t), zone: zone(t), repeated: repeated(t), text: iso(t) }});
  const instants = p => {{ const base = new D(p[0], p[1] - 1, p[2], p[3], p[4], p[5]).getTime();
      const k = p.join(','); const out = [];
      for (let d = -180; d <= 180; d += 15) {{ const t = base + d * 60000; if (key(t) === k && !out.includes(t)) out.push(t); }}
      return out.sort((a, b) => a - b); }};
  {body} }})()"
    )
}

/// The edge cases for `year` in the tab's time zone (set it first with
/// [`Tab::set_timezone`]). A zone without daylight saving gets no `dst-*` cases.
pub async fn edge_cases(tab: &Tab, year: i32) -> Result<Vec<TimeCase>> {
    let body = format!(
        "const y = {year};
  const out = [];
  let t = D.UTC(y, 0, 1) - 86400000, prev = off(t);
  const end = D.UTC(y + 1, 0, 1) + 86400000;
  for (t += 3600000; t < end; t += 3600000) {{
    const o = off(t);
    if (o === prev) continue;
    let lo = t - 3600000, hi = t;
    while (hi - lo > 60000) {{ const mid = lo + Math.max(1, Math.round((hi - lo) / 120000)) * 60000;
      if (off(mid) === prev) lo = mid; else hi = mid; }}
    out.push({{ id: o < prev ? 'dst-fall-back' : 'dst-spring-forward', edge: hi, before: prev, after: o }});
    prev = o;
  }}
  let leap = y; while (!((leap % 4 === 0 && leap % 100 !== 0) || leap % 400 === 0)) leap++;
  out.push({{ id: 'midnight', edge: new D(y, 0, 15, 0, 0).getTime() }});
  out.push({{ id: 'leap-day', edge: new D(leap, 1, 29, 0, 0).getTime() }});
  out.push({{ id: 'year-end', edge: new D(y + 1, 0, 1, 0, 0).getTime() }});
  return out.map(c => Object.assign(c, {{ local: iso(c.edge) + ' ' + zone(c.edge),
      before_local: iso(c.edge - 1) + ' ' + zone(c.edge - 1) }}));"
    );
    let v = tab.eval(&js(&body)).await?;
    let mut out = Vec::new();
    for c in v.as_array().cloned().unwrap_or_default() {
        let id = c["id"].as_str().unwrap_or("").to_string();
        let edge = c["edge"].as_f64().unwrap_or(0.0) as i64;
        let local = c["local"].as_str().unwrap_or("").to_string();
        let before = c["before_local"].as_str().unwrap_or("").to_string();
        let (title, notes) = match id.as_str() {
            "dst-fall-back" => (
                "clocks go back: one hour happens twice",
                format!(
                    "Clock goes from {before} back to {local}. Times in the repeated hour must \
                     say which one (zone or offset), sort by real time, and an interval across \
                     the change is one real hour longer on the clock."
                ),
            ),
            "dst-spring-forward" => (
                "clocks go forward: one hour never happens",
                format!(
                    "Clock goes from {before} straight to {local}. No time in the skipped hour \
                     may be shown, and \"every 4 hours\" across it is 4 real hours."
                ),
            ),
            "midnight" => (
                "midnight",
                format!(
                    "Events just before {local} belong to the day before, events after it to \
                     the new day (a UTC date shows the wrong day here)."
                ),
            ),
            "leap-day" => (
                "leap day",
                format!("29 February exists this year ({local}); the day after is 1 March."),
            ),
            _ => (
                "end of the year",
                format!(
                    "From {before} to {local}: the date, the year and any \"days since\" must \
                     roll over together."
                ),
            ),
        };
        out.push(TimeCase {
            id,
            title: title.into(),
            edge_ms: edge,
            start_ms: edge - 90 * 60_000,
            edge_local: local,
            notes,
        });
    }
    Ok(out)
}

/// When an event really happened (or is due): milliseconds since the epoch.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TimeEvent {
    pub key: String,
    pub ms: i64,
}

impl TimeEvent {
    pub fn new(key: &str, ms: i64) -> Self {
        Self {
            key: key.into(),
            ms,
        }
    }
}

/// What the screen shows for an event, in display order.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Shown {
    pub key: String,
    pub text: String,
}

impl Shown {
    pub fn new(key: &str, text: &str) -> Self {
        Self {
            key: key.into(),
            text: text.into(),
        }
    }
}

/// Read the shown times from a table: the key column and the time column, by header or
/// 1-based number, in display order.
pub async fn read_shown(tab: &Tab, table: &str, key: &str, time: &str) -> Result<Vec<Shown>> {
    let g = tab.read_grid(table, None).await?;
    let col = |h: &str| -> Result<usize> {
        if let Ok(n) = h.parse::<usize>()
            && n >= 1
        {
            return Ok(n - 1);
        }
        g.headers
            .iter()
            .position(|x| x.trim().eq_ignore_ascii_case(h.trim()))
            .ok_or_else(|| anyhow::anyhow!("no column `{h}` in `{table}` ({:?})", g.headers))
    };
    let (k, t) = (col(key)?, col(time)?);
    Ok(g.rows
        .iter()
        .map(|r| Shown {
            key: r.cells.get(k).cloned().unwrap_or_default(),
            text: r.cells.get(t).cloned().unwrap_or_default(),
        })
        .collect())
}

/// Ascending or descending.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Order {
    Asc,
    Desc,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TimeRules {
    /// How the screen writes a time (`MM/DD/YYYY HH:mm`, `DD MMM YYYY h:mm A`); see
    /// [`crate::format`]. A zone (`CDT`, `GMT-5`, `+01:00`) after it is read separately.
    pub format: String,
    /// Medium finding for a time in the repeated hour with no zone or offset. On by default.
    pub ambiguous: bool,
    /// The shown events must be in this order of real time.
    pub order: Option<Order>,
}

impl Default for TimeRules {
    fn default() -> Self {
        Self {
            format: "MM/DD/YYYY HH:mm".into(),
            ambiguous: true,
            order: None,
        }
    }
}

impl TimeRules {
    pub fn new(format: &str) -> Self {
        Self {
            format: format.into(),
            ..Self::default()
        }
    }
    pub fn order(mut self, o: Order) -> Self {
        self.order = Some(o);
        self
    }
}

/// An instant in the tab's time zone.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LocalTime {
    pub ms: i64,
    /// year, month, day, hour, minute, second
    pub parts: [i64; 6],
    /// minutes east of UTC (Chicago in winter: -360)
    pub offset_min: i64,
    /// short zone name (`CST`, `GMT+1`)
    pub zone: String,
    /// this wall time happens twice (the repeated hour)
    pub repeated: bool,
    /// `YYYY-MM-DD HH:mm`
    pub text: String,
}

/// One event, expected and shown, with what the page says about the shown wall time.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TimeFact {
    pub key: String,
    pub expected: Option<LocalTime>,
    pub text: String,
    /// the shown time read with the format
    pub parts: Option<[i64; 6]>,
    /// the zone or offset written after the time
    pub zone_text: Option<String>,
    /// the instants with that wall time in the tab's zone: none in the skipped hour, two in
    /// the repeated hour
    pub instants: Vec<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TimeFacts {
    pub timezone: String,
    pub facts: Vec<TimeFact>,
}

fn zone_re() -> Regex {
    Regex::new(
        r"(?:\s|^)(?:\(?)((?:GMT|UTC)(?:[+-]\d{1,2}(?::?\d{2})?)?|[+-]\d{2}:?\d{2}|[A-Z][A-Z]?[DS]?T|[A-Z]{3,5})(?:\)?)\s*$",
    )
    .unwrap()
}

/// Split `01:30 CDT` into the time and its zone.
pub fn split_zone(text: &str) -> (String, Option<String>) {
    let t = text.trim();
    match zone_re().captures(t) {
        Some(c) if !matches!(&c[1], "AM" | "PM") => {
            let whole = c.get(0).unwrap();
            (
                t[..whole.start()].trim().to_string(),
                Some(c[1].to_string()),
            )
        }
        _ => (t.to_string(), None),
    }
}

fn to_arr(p: DateParts) -> [i64; 6] {
    [
        p.0, p.1 as i64, p.2 as i64, p.3 as i64, p.4 as i64, p.5 as i64,
    ]
}

/// Gather what [`analyze`] needs: each expected instant in local time, and the instants the
/// shown wall times stand for, from the tab's time zone.
pub async fn facts(
    tab: &Tab,
    expected: &[TimeEvent],
    shown: &[Shown],
    rules: &TimeRules,
) -> Result<TimeFacts> {
    let mut out = TimeFacts::default();
    let parsed: Vec<(String, Option<String>, Option<[i64; 6]>)> = shown
        .iter()
        .map(|s| {
            let (time, zone) = split_zone(&s.text);
            let parts = parse_date_parts(&rules.format, &time)
                .or_else(|| parse_date_parts(&rules.format, s.text.trim()))
                .map(to_arr);
            (time, zone, parts)
        })
        .collect();
    let ms: Vec<i64> = expected.iter().map(|e| e.ms).collect();
    let parts: Vec<Option<[i64; 6]>> = parsed.iter().map(|p| p.2).collect();
    let body = format!(
        "const ms = {}; const parts = {};
  return {{ tz: Intl.DateTimeFormat().resolvedOptions().timeZone,
    local: ms.map(local), instants: parts.map(p => p ? instants(p) : []) }};",
        json!(ms),
        json!(parts)
    );
    let v = tab.eval(&js(&body)).await?;
    out.timezone = v["tz"].as_str().unwrap_or("").to_string();
    let locals: Vec<LocalTime> = serde_json::from_value(v["local"].clone())?;
    let instants: Vec<Vec<i64>> = serde_json::from_value(v["instants"].clone())?;
    for (i, s) in shown.iter().enumerate() {
        let e = expected.iter().position(|e| e.key == s.key);
        out.facts.push(TimeFact {
            key: s.key.clone(),
            expected: e.map(|e| locals[e].clone()),
            text: s.text.clone(),
            parts: parsed[i].2,
            zone_text: parsed[i].1.clone(),
            instants: instants[i].clone(),
        });
    }
    Ok(out)
}

/// Days since 1970-01-01 for a civil date.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// Wall time as minutes since 1970 (as if it were UTC), to compare two wall times.
fn wall_min(p: &[i64; 6]) -> i64 {
    days_from_civil(p[0], p[1], p[2]) * 1440 + p[3] * 60 + p[4]
}

fn utc_min(ms: i64) -> i64 {
    ms.div_euclid(60_000)
}

fn fmt_offset(min: i64) -> String {
    let s = if min < 0 { '-' } else { '+' };
    format!("{s}{:02}:{:02}", min.abs() / 60, min.abs() % 60)
}

/// Does a zone text agree with the expected zone and offset?
fn zone_matches(z: &str, e: &LocalTime) -> bool {
    let z = z.trim();
    if z.eq_ignore_ascii_case(&e.zone) {
        return true;
    }
    // offsets: +01:00, -0500, GMT-5, UTC+05:30
    let num = z.trim_start_matches("GMT").trim_start_matches("UTC").trim();
    if num.is_empty() {
        return e.offset_min == 0;
    }
    let sign = if num.starts_with('-') { -1 } else { 1 };
    let digits: String = num.chars().filter(|c| c.is_ascii_digit()).collect();
    let min = match digits.len() {
        1 | 2 => digits.parse::<i64>().unwrap_or(99) * 60,
        3 | 4 => {
            let (h, m) = digits.split_at(digits.len() - 2);
            h.parse::<i64>().unwrap_or(99) * 60 + m.parse::<i64>().unwrap_or(0)
        }
        _ => return false,
    };
    sign * min == e.offset_min
}

/// Judge the facts; see the module notes.
pub fn analyze(f: &TimeFacts, rules: &TimeRules) -> SafetyReport {
    let mut r = SafetyReport::new("times");
    let tz = if f.timezone.is_empty() {
        "the tab's time zone".to_string()
    } else {
        f.timezone.clone()
    };
    for x in &f.facts {
        let Some(e) = &x.expected else {
            r.add(
                "times.unknown-event",
                Severity::Low,
                "shown event not in the expected list",
                "Every row read from the screen should have an expected time.",
                format!("{}: \"{}\"", x.key, x.text),
                "",
            );
            continue;
        };
        r.checked
            .push(format!("{} at {} {}", x.key, e.text, e.zone));
        let ev = |what: &str| format!("{}: shows \"{}\", {what}", x.key, x.text.trim());
        let Some(p) = x.parts else {
            r.add(
                "times.unreadable",
                Severity::Medium,
                "time not in the expected format",
                format!("Expected {}.", rules.format),
                ev(&format!("expected {} {}", e.text, e.zone)),
                "",
            );
            continue;
        };
        if x.instants.is_empty() {
            r.add(
                "times.nonexistent",
                Severity::High,
                "a time that does not exist (the skipped hour)",
                format!(
                    "The clocks go forward in {tz} and this wall time never happens; the \
                     event really was at {} {}.",
                    e.text, e.zone
                ),
                ev(&format!("should be {} {}", e.text, e.zone)),
                "",
            );
            continue;
        }
        if !x.instants.contains(&e.ms) {
            let diff = wall_min(&p) - wall_min(&e.parts);
            let utc_diff = wall_min(&p) - utc_min(e.ms);
            let why = if utc_diff == 0 && e.offset_min != 0 {
                "it is the UTC time, not the local time".to_string()
            } else if diff.abs() == 60 && (x.instants.len() > 1 || e.repeated || near_change(x)) {
                format!(
                    "an hour {} on a clock-change day",
                    if diff > 0 { "late" } else { "early" }
                )
            } else if diff.abs() == 60 {
                format!("an hour {}", if diff > 0 { "late" } else { "early" })
            } else if p[0] != e.parts[0] && p[1..] == e.parts[1..] {
                format!("the year is {} instead of {}", p[0], e.parts[0])
            } else if diff % 1440 == 0
                && days_from_civil(p[0], p[1], p[2]) == utc_min(e.ms).div_euclid(1440)
            {
                "the date is the UTC date while the time is local".to_string()
            } else if diff % 1440 == 0 {
                let leap = e.parts[1] == 2 && e.parts[2] == 29;
                format!(
                    "the date is {} day(s) {}{}",
                    diff.abs() / 1440,
                    if diff > 0 { "late" } else { "early" },
                    if leap { " (29 February)" } else { "" }
                )
            } else {
                format!("{} minutes out", diff)
            };
            r.add(
                "times.wrong",
                Severity::High,
                "wrong time shown",
                format!("In {tz} the event was at {} {}.", e.text, e.zone),
                ev(&format!("should be {} {}: {why}", e.text, e.zone)),
                "",
            );
            continue;
        }
        match &x.zone_text {
            Some(z) if !zone_matches(z, e) => r.add(
                "times.wrong-zone",
                Severity::High,
                "wrong time zone or offset shown",
                format!(
                    "At that moment {tz} was on {} (UTC{}).",
                    e.zone,
                    fmt_offset(e.offset_min)
                ),
                ev(&format!(
                    "should say {} or {}",
                    e.zone,
                    fmt_offset(e.offset_min)
                )),
                "",
            ),
            None if rules.ambiguous && x.instants.len() > 1 => r.add(
                "times.ambiguous",
                Severity::Medium,
                "time in the repeated hour without its zone",
                "The clocks go back and this wall time happens twice; without the zone (or \
                 offset) a reader cannot tell which, nor the order of two doses.",
                ev(&format!("which is {} {}", e.text, e.zone)),
                "",
            ),
            _ => {}
        }
    }
    if let Some(o) = rules.order {
        let shown: Vec<(&TimeFact, i64)> = f
            .facts
            .iter()
            .filter_map(|x| x.expected.as_ref().map(|e| (x, e.ms)))
            .collect();
        for w in shown.windows(2) {
            let ((a, ta), (b, tb)) = (w[0], w[1]);
            let bad = match o {
                Order::Asc => ta > tb,
                Order::Desc => ta < tb,
            };
            if bad {
                let (ea, eb) = (a.expected.as_ref().unwrap(), b.expected.as_ref().unwrap());
                r.add(
                    "times.order",
                    Severity::High,
                    "events out of order",
                    "Events must be listed in the order they happened; sorting by the clock \
                     time puts the repeated hour (or a date written day first) in the wrong \
                     order.",
                    format!(
                        "\"{}\" ({} {}) is listed before \"{}\" ({} {})",
                        a.key, ea.text, ea.zone, b.key, eb.text, eb.zone
                    ),
                    "",
                );
                break;
            }
        }
    }
    r
}

/// The shown wall time sits next to a clock change: one of its neighbouring hours has a
/// different number of instants.
fn near_change(x: &TimeFact) -> bool {
    x.expected
        .as_ref()
        .is_some_and(|e| e.repeated || x.instants.len() != 1)
}

/// [`facts`] then [`analyze`].
pub async fn check(
    tab: &Tab,
    expected: &[TimeEvent],
    shown: &[Shown],
    rules: &TimeRules,
) -> Result<SafetyReport> {
    Ok(analyze(&facts(tab, expected, shown, rules).await?, rules))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lt(ms: i64, parts: [i64; 6], off: i64, zone: &str, repeated: bool) -> LocalTime {
        LocalTime {
            ms,
            parts,
            offset_min: off,
            zone: zone.into(),
            repeated,
            text: format!(
                "{}-{:02}-{:02} {:02}:{:02}",
                parts[0], parts[1], parts[2], parts[3], parts[4]
            ),
        }
    }

    // 2026-11-01 01:30 CDT = 06:30Z, 01:30 CST = 07:30Z (America/Chicago)
    const FIRST: i64 = 1_793_514_600_000;
    const SECOND: i64 = FIRST + 3_600_000;

    #[test]
    fn zones_split_off() {
        assert_eq!(
            split_zone("11/01/2026 01:30 CDT"),
            ("11/01/2026 01:30".into(), Some("CDT".into()))
        );
        assert_eq!(split_zone("11/01/2026 1:30 AM").1, None);
        assert_eq!(
            split_zone("01/11/2026 01:30 (GMT+1)").1.as_deref(),
            Some("GMT+1")
        );
        assert_eq!(
            split_zone("2026-11-01 01:30 -05:00").1.as_deref(),
            Some("-05:00")
        );
    }

    #[test]
    fn repeated_hour_needs_a_zone_and_order() {
        let p = [2026, 11, 1, 1, 30, 0];
        let f = TimeFacts {
            timezone: "America/Chicago".into(),
            facts: vec![
                TimeFact {
                    key: "dose 2".into(),
                    expected: Some(lt(SECOND, p, -360, "CST", true)),
                    text: "11/01/2026 01:30".into(),
                    parts: Some(p),
                    zone_text: None,
                    instants: vec![FIRST, SECOND],
                },
                TimeFact {
                    key: "dose 1".into(),
                    expected: Some(lt(FIRST, p, -300, "CDT", true)),
                    text: "11/01/2026 01:30 CST".into(),
                    parts: Some(p),
                    zone_text: Some("CST".into()),
                    instants: vec![FIRST, SECOND],
                },
            ],
        };
        let r = analyze(&f, &TimeRules::default().order(Order::Asc));
        let ids: Vec<&str> = r.findings.iter().map(|f| f.id.as_str()).collect();
        assert_eq!(ids, ["times.ambiguous", "times.wrong-zone", "times.order"]);
    }

    #[test]
    fn utc_date_near_midnight_and_skipped_hour() {
        // 2026-01-14 23:30 CST = 2026-01-15 05:30Z
        let ms = 1_768_455_000_000;
        let e = lt(ms, [2026, 1, 14, 23, 30, 0], -360, "CST", false);
        let f = TimeFacts {
            timezone: "America/Chicago".into(),
            facts: vec![
                TimeFact {
                    key: "late dose".into(),
                    expected: Some(e.clone()),
                    text: "01/15/2026 23:30".into(),
                    parts: Some([2026, 1, 15, 23, 30, 0]),
                    instants: vec![ms + 86_400_000],
                    ..TimeFact::default()
                },
                TimeFact {
                    key: "spring".into(),
                    expected: Some(e),
                    text: "03/08/2026 02:30".into(),
                    parts: Some([2026, 3, 8, 2, 30, 0]),
                    instants: vec![],
                    ..TimeFact::default()
                },
            ],
        };
        let r = analyze(&f, &TimeRules::default());
        assert!(
            r.findings[0].evidence.contains("the UTC date"),
            "{}",
            r.summary(5)
        );
        assert_eq!(r.findings[1].id, "times.nonexistent");
    }

    #[test]
    fn civil_days() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2000, 3, 1), 11017);
        assert_eq!(utc_min(FIRST) - wall_min(&[2026, 11, 1, 6, 30, 0]), 0);
    }
}
