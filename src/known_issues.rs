//! Known issues: failures the team already knows about, each tied to a ticket, so they are
//! reported as `known_issue` and do not fail the run while the ticket is open.
//!
//! The list lives in `.pneumatic/known-issues.json`, in the repository, so adding one is a
//! reviewed change like any other:
//!
//! ```json
//! {
//!   "issues": [
//!     {
//!       "test": "search finds a record",
//!       "ticket": "PNE-123",
//!       "summary": "search times out on names with accents",
//!       "match": "Timeout \\d+ms waiting for `#record`",
//!       "added": "2026-12-18",
//!       "expires": "2027-03-18"
//!     }
//!   ]
//! }
//! ```
//!
//! - **`test`** is the test's name. A name without a ` [project]` suffix covers the test in
//!   every project.
//! - **`match`** is a regular expression searched in the failure's message and details. It is
//!   required: a known issue says *how* the test fails, so a test that starts failing some
//!   other way is still `failed` (with a note that its known issue did not match). A known
//!   issue never hides a new bug.
//! - **`expires`** (default 90 days after `added`, or `never`): after it the entry no longer
//!   applies and its failures count again, so nothing stays parked by accident.
//! - When the test passes, the result is `fixed`: the ticket can be closed and the entry
//!   removed. `pneumatic_test --strict-known-issues` fails the run on it instead, so the
//!   entry has to go.
//!
//! Known issues are not quarantine: quarantine parks tests that pass and fail at random;
//! a known issue is a real failure with a ticket.

use std::path::Path;

use anyhow::{Context as _, Result, bail};
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::report::{Outcome, TestResult};

pub const DEFAULT_FILE: &str = ".pneumatic/known-issues.json";
/// Days an entry applies when it is added without an expiry.
pub const DEFAULT_EXPIRY_DAYS: i64 = 90;

/// One known issue: a test, how it fails, and the ticket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnownIssue {
    pub test: String,
    pub ticket: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub summary: String,
    /// Regular expression searched in the failure's message and details.
    #[serde(rename = "match")]
    pub pattern: String,
    /// `YYYY-MM-DD`
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub added: String,
    /// `YYYY-MM-DD` (UTC), or absent for no expiry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires: Option<String>,
}

impl KnownIssue {
    /// Whether this entry is about the test called `name` (with or without its project).
    pub fn applies_to(&self, name: &str) -> bool {
        name == self.test || without_project(name) == self.test
    }

    /// Expired on `today` (`YYYY-MM-DD`): the day after `expires`.
    pub fn expired(&self, today: &str) -> bool {
        self.expires.as_deref().is_some_and(|e| e < today)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct File {
    #[serde(default)]
    issues: Vec<KnownIssue>,
}

/// The known-issues list, with each pattern compiled.
#[derive(Debug, Clone, Default)]
pub struct KnownIssues {
    issues: Vec<KnownIssue>,
    compiled: Vec<Regex>,
}

/// What [`KnownIssues::classify`] found for one result, for the end of the run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// The test failed the way the entry says.
    Matched { test: String, ticket: String },
    /// The test passed: the issue looks fixed.
    Fixed { test: String, ticket: String },
    /// The test failed, but not the way any of its entries says: a new failure.
    Mismatch { test: String, tickets: Vec<String> },
    /// The entry has expired: its failures count again.
    Expired {
        test: String,
        ticket: String,
        expires: String,
    },
}

impl Event {
    pub fn line(&self) -> String {
        match self {
            Event::Matched { test, ticket } => format!("{test}: known issue {ticket}"),
            Event::Fixed { test, ticket } => format!(
                "{test}: passes, so known issue {ticket} looks fixed; close it and remove its entry"
            ),
            Event::Mismatch { test, tickets } => format!(
                "{test}: failed in a way known issue {} does not describe (counted as a failure)",
                tickets.join(", ")
            ),
            Event::Expired {
                test,
                ticket,
                expires,
            } => format!(
                "{test}: known issue {ticket} expired on {expires} and no longer applies; renew \
                 it or remove it"
            ),
        }
    }
}

impl KnownIssues {
    /// Read the list; a missing file is an empty list. An entry with no ticket, no pattern, a
    /// pattern that does not compile or a bad date is an error naming the entry.
    pub fn load(path: &Path) -> Result<Self> {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        let f: File = serde_json::from_str(&text)
            .with_context(|| format!("{}: not a known-issues file", path.display()))?;
        Self::from_issues(f.issues).with_context(|| path.display().to_string())
    }

    pub fn from_issues(issues: Vec<KnownIssue>) -> Result<Self> {
        let mut compiled = Vec::with_capacity(issues.len());
        for (i, k) in issues.iter().enumerate() {
            compiled.push(validate(k).with_context(|| {
                format!("known issue #{} ({:?}, {:?})", i + 1, k.test, k.ticket)
            })?);
        }
        Ok(Self { issues, compiled })
    }

    pub fn issues(&self) -> &[KnownIssue] {
        &self.issues
    }

    pub fn is_empty(&self) -> bool {
        self.issues.is_empty()
    }

    /// Write the list (sorted by test, then ticket), creating its folder.
    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(d) = path.parent()
            && !d.as_os_str().is_empty()
        {
            std::fs::create_dir_all(d)?;
        }
        let mut issues = self.issues.clone();
        issues.sort_by(|a, b| a.test.cmp(&b.test).then(a.ticket.cmp(&b.ticket)));
        let mut text = serde_json::to_string_pretty(&File { issues })?;
        text.push('\n');
        std::fs::write(path, text).with_context(|| format!("writing {}", path.display()))
    }

    /// Add an entry, replacing one for the same test and ticket. Returns whether it replaced.
    pub fn add(&mut self, issue: KnownIssue) -> Result<bool> {
        let re = validate(&issue)?;
        if let Some(i) = self
            .issues
            .iter()
            .position(|k| k.test == issue.test && k.ticket == issue.ticket)
        {
            self.issues[i] = issue;
            self.compiled[i] = re;
            return Ok(true);
        }
        self.issues.push(issue);
        self.compiled.push(re);
        Ok(false)
    }

    /// Remove every entry for this test name or ticket; returns what was removed.
    pub fn remove(&mut self, test_or_ticket: &str) -> Vec<KnownIssue> {
        let mut removed = Vec::new();
        let mut i = 0;
        while i < self.issues.len() {
            let k = &self.issues[i];
            if k.test == test_or_ticket || k.ticket == test_or_ticket {
                removed.push(self.issues.remove(i));
                self.compiled.remove(i);
            } else {
                i += 1;
            }
        }
        removed
    }

    /// Match a finished result against the list, on `today` (`YYYY-MM-DD`): set or clear
    /// [`TestResult::known_issue`], add a note when an entry expired or did not match the
    /// failure, and say what happened.
    pub fn classify(&self, r: &mut TestResult, today: &str) -> Vec<Event> {
        r.known_issue = None;
        let mut events = Vec::new();
        let mut live: Vec<usize> = Vec::new();
        for (i, k) in self.issues.iter().enumerate() {
            if !k.applies_to(&r.name) {
                continue;
            }
            if k.expired(today) {
                if r.outcome != Outcome::Skipped {
                    let e = Event::Expired {
                        test: r.name.clone(),
                        ticket: k.ticket.clone(),
                        expires: k.expires.clone().unwrap_or_default(),
                    };
                    note_once(r, e.line());
                    events.push(e);
                }
                continue;
            }
            live.push(i);
        }
        if live.is_empty() {
            return events;
        }
        match r.outcome {
            Outcome::Failed | Outcome::Error => {
                let text = format!("{}\n{}", r.message, r.details);
                match live.iter().find(|&&i| self.compiled[i].is_match(&text)) {
                    Some(&i) => {
                        let k = &self.issues[i];
                        r.known_issue = Some(crate::report::KnownIssueMark {
                            ticket: k.ticket.clone(),
                            summary: k.summary.clone(),
                        });
                        events.push(Event::Matched {
                            test: r.name.clone(),
                            ticket: k.ticket.clone(),
                        });
                    }
                    None => {
                        let e = Event::Mismatch {
                            test: r.name.clone(),
                            tickets: live
                                .iter()
                                .map(|&i| self.issues[i].ticket.clone())
                                .collect(),
                        };
                        note_once(r, e.line());
                        events.push(e);
                    }
                }
            }
            Outcome::Passed => {
                let k = &self.issues[live[0]];
                r.known_issue = Some(crate::report::KnownIssueMark {
                    ticket: k.ticket.clone(),
                    summary: k.summary.clone(),
                });
                for &i in &live {
                    events.push(Event::Fixed {
                        test: r.name.clone(),
                        ticket: self.issues[i].ticket.clone(),
                    });
                }
            }
            Outcome::Skipped => {}
        }
        events
    }

    /// The list as a Markdown table.
    pub fn markdown(&self, today: &str) -> String {
        if self.issues.is_empty() {
            return "No known issues.".into();
        }
        let mut s =
            String::from("| test | ticket | summary | expires | match |\n|---|---|---|---|---|\n");
        let cell = |t: &str| t.replace('|', "\\|").replace('\n', " ");
        for k in &self.issues {
            let exp = match &k.expires {
                Some(e) if k.expired(today) => format!("{e} (expired)"),
                Some(e) => e.clone(),
                None => "never".into(),
            };
            s.push_str(&format!(
                "| {} | {} | {} | {} | `{}` |\n",
                cell(&k.test),
                cell(&k.ticket),
                cell(&k.summary),
                exp,
                cell(&k.pattern)
            ));
        }
        s
    }
}

fn validate(k: &KnownIssue) -> Result<Regex> {
    if k.test.trim().is_empty() {
        bail!("`test` is empty");
    }
    if k.ticket.trim().is_empty() {
        bail!("`ticket` is empty: every known issue needs the ticket that tracks it");
    }
    if k.pattern.trim().is_empty() {
        bail!(
            "`match` is empty: give a pattern of the failure, so a different failure of the \
             test is still reported as one"
        );
    }
    for (field, d) in [("added", Some(&k.added)), ("expires", k.expires.as_ref())] {
        if let Some(d) = d
            && !d.is_empty()
            && parse_date(d).is_none()
        {
            bail!("`{field}` {d:?} is not a YYYY-MM-DD date");
        }
    }
    Regex::new(&k.pattern).with_context(|| format!("`match` {:?}", k.pattern))
}

/// Add a note unless the result has it already (a result kept by `--resume` is matched again).
fn note_once(r: &mut TestResult, line: String) {
    if !r.notes.contains(&line) {
        r.notes.push(line);
    }
}

/// `search [prod]` -> `search`; a data-driven `finds[REC-1]` keeps its brackets.
fn without_project(name: &str) -> &str {
    match name.rsplit_once(" [") {
        Some((base, rest)) if rest.ends_with(']') => base,
        _ => name,
    }
}

/// A pattern for a failure message: its first line, escaped, with every run of digits
/// matching any number (timeouts, ids and counts change between runs). Cut to 160
/// characters, which is plenty to tell failures apart.
pub fn signature(message: &str) -> String {
    let line = message
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    let cut: String = line.chars().take(160).collect();
    let escaped = regex::escape(&cut);
    let digits = Regex::new(r"[0-9]+").expect("static regex");
    digits.replace_all(&escaped, r"\d+").into_owned()
}

/// Today in UTC, `YYYY-MM-DD`.
pub fn today() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    format_days(secs.div_euclid(86_400))
}

/// `date` plus `days`, both as `YYYY-MM-DD`.
pub fn add_days(date: &str, days: i64) -> Result<String> {
    let d = parse_date(date).with_context(|| format!("{date:?} is not a YYYY-MM-DD date"))?;
    Ok(format_days(d + days))
}

/// An expiry as given on the command line: `YYYY-MM-DD`, `30d` (days from `today`) or
/// `never` (`None`).
pub fn parse_expiry(s: &str, today: &str) -> Result<Option<String>> {
    let s = s.trim();
    if s.eq_ignore_ascii_case("never") {
        return Ok(None);
    }
    if let Some(n) = s.strip_suffix('d')
        && let Ok(n) = n.parse::<i64>()
    {
        return Ok(Some(add_days(today, n)?));
    }
    if parse_date(s).is_some() {
        return Ok(Some(s.to_string()));
    }
    bail!("expiry {s:?}: a date (2027-03-31), a number of days (30d) or never")
}

/// Days since 1970-01-01 of a `YYYY-MM-DD` date.
fn parse_date(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let y: i64 = s[..4].parse().ok()?;
    let m: i64 = s[5..7].parse().ok()?;
    let d: i64 = s[8..].parse().ok()?;
    if !(1..=12).contains(&m) || d < 1 || d > days_in_month(y, m) {
        return None;
    }
    // days-from-civil (Howard Hinnant)
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}

fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        2 if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

fn format_days(days: i64) -> String {
    // civil-from-days (Howard Hinnant)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::report::Status;

    fn issue(test: &str, ticket: &str, pattern: &str) -> KnownIssue {
        KnownIssue {
            test: test.into(),
            ticket: ticket.into(),
            summary: "search is slow".into(),
            pattern: pattern.into(),
            added: "2026-12-18".into(),
            expires: Some("2027-03-18".into()),
        }
    }

    const TODAY: &str = "2026-12-20";

    #[test]
    fn a_matching_failure_is_a_known_issue_and_does_not_fail_the_run() {
        let k = KnownIssues::from_issues(vec![issue(
            "search",
            "PNE-1",
            r"Timeout \d+ms waiting for `#record`",
        )])
        .unwrap();
        let mut r = TestResult::failed("search", 1.0, "Timeout 30000ms waiting for `#record`");
        let ev = k.classify(&mut r, TODAY);
        assert_eq!(r.status(), Status::KnownIssue);
        assert!(!r.fails_run());
        assert_eq!(
            ev,
            vec![Event::Matched {
                test: "search".into(),
                ticket: "PNE-1".into()
            }]
        );
    }

    #[test]
    fn a_different_failure_still_fails() {
        let k = KnownIssues::from_issues(vec![issue("search", "PNE-1", "Timeout")]).unwrap();
        let mut r = TestResult::failed("search", 1.0, "expected 3 rows, got 0");
        let ev = k.classify(&mut r, TODAY);
        assert_eq!(r.status(), Status::Failed);
        assert!(r.fails_run());
        assert!(matches!(ev[0], Event::Mismatch { .. }));
        assert!(r.notes[0].contains("does not describe"), "{:?}", r.notes);
    }

    #[test]
    fn the_pattern_also_searches_the_details() {
        let k = KnownIssues::from_issues(vec![issue("search", "PNE-1", "HTTP 500")]).unwrap();
        let mut r =
            TestResult::failed("search", 1.0, "no rows").with_details("GET /api -> HTTP 500");
        k.classify(&mut r, TODAY);
        assert_eq!(r.status(), Status::KnownIssue);
    }

    #[test]
    fn a_pass_means_fixed() {
        let k = KnownIssues::from_issues(vec![issue("search", "PNE-1", "Timeout")]).unwrap();
        let mut r = TestResult::passed("search", 1.0);
        let ev = k.classify(&mut r, TODAY);
        assert_eq!(r.status(), Status::Fixed);
        assert!(!r.fails_run());
        assert!(ev[0].line().contains("close it"), "{}", ev[0].line());
    }

    #[test]
    fn an_expired_entry_no_longer_applies() {
        let k = KnownIssues::from_issues(vec![issue("search", "PNE-1", "Timeout")]).unwrap();
        let mut r = TestResult::failed("search", 1.0, "Timeout 5000ms");
        let ev = k.classify(&mut r, "2027-03-19");
        assert_eq!(r.status(), Status::Failed);
        assert!(matches!(ev[0], Event::Expired { .. }));
        // the last day still applies
        let mut r = TestResult::failed("search", 1.0, "Timeout 5000ms");
        k.classify(&mut r, "2027-03-18");
        assert_eq!(r.status(), Status::KnownIssue);
    }

    #[test]
    fn covers_every_project_unless_the_name_has_one() {
        let k = KnownIssues::from_issues(vec![
            issue("search", "PNE-1", "Timeout"),
            issue("login [edge]", "PNE-2", "Timeout"),
        ])
        .unwrap();
        for (name, known) in [
            ("search [chrome]", true),
            ("search [edge]", true),
            ("login [edge]", true),
            ("login [chrome]", false),
            ("search_more", false),
        ] {
            let mut r = TestResult::failed(name, 1.0, "Timeout");
            k.classify(&mut r, TODAY);
            assert_eq!(r.status() == Status::KnownIssue, known, "{name}");
        }
        // a data-driven case is its own name
        let k = KnownIssues::from_issues(vec![issue("finds[REC-1]", "PNE-3", "x")]).unwrap();
        let mut r = TestResult::failed("finds[REC-1] [prod]", 1.0, "x");
        k.classify(&mut r, TODAY);
        assert_eq!(r.status(), Status::KnownIssue);
    }

    #[test]
    fn reclassifying_clears_an_old_mark() {
        let k = KnownIssues::from_issues(vec![issue("search", "PNE-1", "Timeout")]).unwrap();
        let mut r = TestResult::failed("search", 1.0, "Timeout");
        k.classify(&mut r, TODAY);
        assert!(r.known_issue.is_some());
        KnownIssues::default().classify(&mut r, TODAY);
        assert_eq!(r.status(), Status::Failed);
        // matching a result again (--resume) does not repeat its notes
        let mut r = TestResult::failed("search", 1.0, "other");
        k.classify(&mut r, TODAY);
        k.classify(&mut r, TODAY);
        assert_eq!(r.notes.len(), 1, "{:?}", r.notes);
    }

    #[test]
    fn bad_entries_are_refused_with_their_position() {
        for (k, want) in [
            (issue("t", "", "x"), "ticket"),
            (issue("t", "PNE-1", ""), "match"),
            (issue("t", "PNE-1", "(unclosed"), "match"),
            (
                KnownIssue {
                    expires: Some("2027-02-30".into()),
                    ..issue("t", "PNE-1", "x")
                },
                "expires",
            ),
        ] {
            let e = KnownIssues::from_issues(vec![issue("ok", "PNE-0", "x"), k]).unwrap_err();
            let msg = format!("{e:#}");
            assert!(msg.contains("#2") && msg.contains(want), "{msg}");
        }
    }

    #[test]
    fn add_replace_remove_save_and_load() {
        let dir = std::env::temp_dir().join(format!("pneumatic-known-{}", std::process::id()));
        let path = dir.join("known-issues.json");
        let mut k = KnownIssues::load(&path).unwrap();
        assert!(k.is_empty());
        assert!(!k.add(issue("b", "PNE-2", "x")).unwrap());
        assert!(!k.add(issue("a", "PNE-1", "x")).unwrap());
        assert!(k.add(issue("a", "PNE-1", "y")).unwrap());
        k.save(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"match\": \"y\""), "{text}");
        assert!(
            text.find("\"a\"").unwrap() < text.find("\"b\"").unwrap(),
            "sorted"
        );
        let mut k = KnownIssues::load(&path).unwrap();
        assert_eq!(k.issues().len(), 2);
        assert_eq!(k.remove("PNE-2").len(), 1);
        assert_eq!(k.remove("a").len(), 1);
        assert!(k.is_empty());
        assert!(k.markdown(TODAY).contains("No known issues"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn signatures_match_the_same_failure_with_other_numbers() {
        let sig = signature("\n  Timeout 30000ms waiting for `#rec-12` (3 tries)\nstack...");
        assert_eq!(sig, r"Timeout \d+ms waiting for `\#rec\-\d+` \(\d+ tries\)");
        let re = Regex::new(&sig).unwrap();
        assert!(re.is_match("Timeout 5000ms waiting for `#rec-7` (1 tries)"));
        assert!(!re.is_match("Timeout 5000ms waiting for `#other` (1 tries)"));
        assert_eq!(signature(""), "");
    }

    #[test]
    fn dates() {
        assert_eq!(add_days("2026-12-18", 90).unwrap(), "2027-03-18");
        assert_eq!(add_days("2028-02-28", 1).unwrap(), "2028-02-29");
        assert_eq!(add_days("2027-01-01", -1).unwrap(), "2026-12-31");
        assert!(parse_date("2027-13-01").is_none());
        assert!(parse_date("27-01-01").is_none());
        assert_eq!(parse_expiry("never", TODAY).unwrap(), None);
        assert_eq!(
            parse_expiry("30d", TODAY).unwrap().as_deref(),
            Some("2027-01-19")
        );
        assert_eq!(
            parse_expiry("2027-06-01", TODAY).unwrap().as_deref(),
            Some("2027-06-01")
        );
        assert!(parse_expiry("soon", TODAY).is_err());
        assert_eq!(today().len(), 10);
    }
}
