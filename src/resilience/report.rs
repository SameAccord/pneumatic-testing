//! Judging a scenario's readings, and the drill report (Markdown, JSON, JUnit, HTML).

use std::fmt::Write as _;
use std::path::Path;
use std::time::Duration;

use anyhow::Result;
use serde::{Deserialize, Serialize};

use super::probe::{Sample, State};
use super::{DataCheckResult, Drill, Scenario};
use crate::dbcheck::fmt_duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Passed,
    Failed,
    /// The drill could not run the scenario (page broken before, fault not injected...).
    Error,
    Skipped,
}

impl Outcome {
    pub fn label(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Failed => "FAILED",
            Self::Error => "error",
            Self::Skipped => "skipped",
        }
    }
}

/// One scenario's result.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScenarioResult {
    pub name: String,
    pub fault: String,
    pub outcome: Outcome,
    /// one line: what happened
    pub summary: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failures: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    /// one mark per reading: `.` fresh, `!` error shown, `S` stale, `_` blank, `?` no answer,
    /// `|` where the fault started and `^` where it was put back
    pub timeline: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_to_error_s: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_to_recover_s: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub silent_s: Option<f64>,
    pub reconnects: u32,
    pub inject_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restored_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub data: Vec<DataCheckResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screenshot: Option<String>,
    pub samples: Vec<Sample>,
}

impl ScenarioResult {
    fn bare(sc: &Scenario, outcome: Outcome, summary: &str) -> Self {
        Self {
            name: sc.name.clone(),
            fault: sc.fault.describe(),
            outcome,
            summary: summary.to_string(),
            failures: Vec::new(),
            notes: Vec::new(),
            timeline: String::new(),
            time_to_error_s: None,
            time_to_recover_s: None,
            silent_s: None,
            reconnects: 0,
            inject_ms: 0,
            restored_ms: None,
            data: Vec::new(),
            screenshot: None,
            samples: Vec::new(),
        }
    }

    pub fn skipped(sc: &Scenario, why: &str) -> Self {
        Self::bare(sc, Outcome::Skipped, why)
    }

    pub fn error(sc: &Scenario, why: &str) -> Self {
        Self::bare(sc, Outcome::Error, why)
    }

    pub(super) fn from_judged(
        sc: &Scenario,
        j: Judged,
        samples: Vec<Sample>,
        notes: Vec<String>,
        data: Vec<DataCheckResult>,
    ) -> Self {
        let mut r = Self::bare(sc, j.outcome, &j.summary);
        r.failures = j.failures;
        r.notes = notes;
        r.timeline = j.timeline;
        r.time_to_error_s = j.time_to_error_s;
        r.time_to_recover_s = j.time_to_recover_s;
        r.silent_s = j.silent_s;
        r.reconnects = j.reconnects;
        r.data = data;
        r.samples = samples;
        r
    }
}

/// What [`judge`] looks at.
pub struct JudgeInput<'a> {
    pub samples: &'a [Sample],
    pub inject_ms: u64,
    pub restored_ms: u64,
    pub recovered_ms: Option<u64>,
    /// `Some(true)`: it had not recovered, and a reload fixed it
    pub reload_fixed: Option<bool>,
    pub allow_reload: bool,
    pub recover_within: Duration,
    pub data: &'a [DataCheckResult],
}

/// The verdict on one scenario.
#[derive(Debug, Clone)]
pub struct Judged {
    pub outcome: Outcome,
    pub summary: String,
    pub failures: Vec<String>,
    pub timeline: String,
    pub time_to_error_s: Option<f64>,
    pub time_to_recover_s: Option<f64>,
    pub silent_s: Option<f64>,
    pub reconnects: u32,
}

fn secs(ms: u64) -> f64 {
    (ms as f64 / 100.0).round() / 10.0
}

/// A reading in a sentence, for messages.
pub fn describe_sample(s: &Sample) -> String {
    let what = match s.state {
        State::Fresh => "fresh".to_string(),
        State::Flagged => format!("error shown ({})", s.shown.clone().unwrap_or_default()),
        State::Stale => "stale data, no error shown".to_string(),
        State::Blank => "blank, no error shown".to_string(),
        State::Unknown => "no answer from the page".to_string(),
    };
    if s.reasons.is_empty() || s.state == State::Flagged {
        what
    } else {
        format!("{what}: {}", s.reasons.join("; "))
    }
}

/// Pass or fail one scenario from its readings. See the module docs of [`super`].
pub fn judge(i: &JudgeInput) -> Judged {
    let after: Vec<&Sample> = i.samples.iter().filter(|s| s.t_ms >= i.inject_ms).collect();
    let mut failures = Vec::new();

    // the timeline, with the fault and the restore marked
    let mut timeline = String::new();
    let (mut put_fault, mut put_restore) = (false, i.restored_ms == i.inject_ms);
    for s in i.samples {
        if !put_fault && s.t_ms >= i.inject_ms {
            timeline.push('|');
            put_fault = true;
        }
        if put_fault && !put_restore && s.t_ms >= i.restored_ms {
            timeline.push('^');
            put_restore = true;
        }
        timeline.push(s.state.mark());
    }

    // silent problems: stale data at once; blank only when it lasts two readings (a page
    // reloading is blank for a moment)
    let mut silent_ms = 0u64;
    let mut first_silent: Option<&Sample> = None;
    // runs of consecutive silent readings, as index ranges into `after`
    let mut runs: Vec<(usize, usize)> = Vec::new();
    let mut open: Option<usize> = None;
    for (k, s) in after.iter().enumerate() {
        match (s.state.is_silent_problem(), open) {
            (true, None) => open = Some(k),
            (false, Some(a)) => {
                runs.push((a, k - 1));
                open = None;
            }
            _ => {}
        }
    }
    if let Some(a) = open {
        runs.push((a, after.len() - 1));
    }
    for (a, b) in runs {
        let run = &after[a..=b];
        if run.iter().any(|s| s.state == State::Stale) || run.len() >= 2 {
            silent_ms = silent_ms.max(after[b].t_ms - after[a].t_ms);
            first_silent.get_or_insert(after[a]);
        }
    }
    if let Some(s) = first_silent {
        failures.push(format!(
            "{} at {:.1}s after the fault, with no error in sight{}",
            match s.state {
                State::Blank => "the page went blank",
                _ => "the page showed old data as if it were current",
            },
            secs(s.t_ms - i.inject_ms),
            if s.reasons.is_empty() {
                String::new()
            } else {
                format!(" ({})", s.reasons.join("; "))
            }
        ));
    }

    let time_to_error_s = after
        .iter()
        .find(|s| s.state == State::Flagged)
        .map(|s| secs(s.t_ms - i.inject_ms));
    let time_to_recover_s = i
        .recovered_ms
        .map(|r| secs(r.saturating_sub(i.restored_ms)));

    match (i.recovered_ms, i.reload_fixed) {
        (Some(_), _) => {}
        (None, Some(true)) if i.allow_reload => {}
        (None, Some(true)) => failures.push(format!(
            "did not recover by itself within {}; a page reload fixed it (a person would have to know to reload)",
            fmt_duration(i.recover_within)
        )),
        (None, _) => failures.push(format!(
            "did not recover within {}, not even after a reload{}",
            fmt_duration(i.recover_within),
            after
                .last()
                .map(|s| format!(" (last reading: {})", describe_sample(s)))
                .unwrap_or_default()
        )),
    }

    for d in i.data {
        if !d.passed {
            failures.push(format!(
                "data check {:?}: {} before, {} after",
                d.name, d.before, d.after
            ));
        }
    }

    let unknown = after.iter().filter(|s| s.state == State::Unknown).count();
    let reconnects = {
        let counts: Vec<u32> = i
            .samples
            .iter()
            .filter_map(|s| s.blazor.map(|b| b.closes))
            .collect();
        match (counts.first(), counts.last()) {
            (Some(a), Some(b)) => b.saturating_sub(*a),
            _ => 0,
        }
    };

    let outcome = if failures.is_empty() {
        Outcome::Passed
    } else {
        Outcome::Failed
    };
    let summary = if outcome == Outcome::Failed {
        failures[0].clone()
    } else {
        let rec = match (time_to_recover_s, i.reload_fixed) {
            (Some(t), _) => format!("recovered {t:.1}s after the fault ended"),
            (None, _) => "recovered after a reload (allowed)".into(),
        };
        let affected = after.iter().any(|s| s.state != State::Fresh);
        match time_to_error_s {
            Some(t) => format!("showed an error after {t:.1}s, {rec}"),
            None if !affected => {
                format!("no visible effect: {rec} (check that the fault reached the app)")
            }
            None if unknown > 0 => format!("the page did not answer {unknown} time(s), {rec}"),
            None => rec,
        }
    };
    Judged {
        outcome,
        summary,
        failures,
        timeline,
        time_to_error_s,
        time_to_recover_s,
        silent_s: first_silent.map(|_| secs(silent_ms)),
        reconnects,
    }
}

/// `SQL link cut` → `sql-link-cut`
pub fn slug(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_matches('-').chars().take(60).collect()
}

/// Everything a drill run found.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DrillReport {
    pub name: String,
    /// the app address without its query string
    pub app: String,
    pub started: String,
    pub duration_s: f64,
    pub scenarios: Vec<ScenarioResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shift: Option<super::shift::ShiftReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restore: Option<super::restore::RestoreReport>,
    #[serde(skip)]
    started_at: Option<std::time::Instant>,
}

impl DrillReport {
    pub fn new(d: &Drill) -> Self {
        let app = d.app.split(['?', '#']).next().unwrap_or("").to_string();
        Self {
            name: d.name.clone(),
            app,
            started: super::utc_text(std::time::SystemTime::now()),
            duration_s: 0.0,
            scenarios: Vec::new(),
            shift: None,
            restore: None,
            started_at: Some(std::time::Instant::now()),
        }
    }

    pub fn finish(&mut self) {
        if let Some(t) = self.started_at {
            self.duration_s = (t.elapsed().as_secs_f64() * 10.0).round() / 10.0;
        }
    }

    /// Every part's outcome, worst first: failed, then error, then passed.
    pub fn outcomes(&self) -> Vec<Outcome> {
        let mut v: Vec<Outcome> = self.scenarios.iter().map(|s| s.outcome).collect();
        if let Some(s) = &self.shift {
            v.push(s.outcome);
        }
        if let Some(r) = &self.restore {
            v.push(r.outcome);
        }
        v
    }

    /// 0 all passed (or skipped), 1 something failed, 2 something could not run.
    pub fn exit_code(&self) -> i32 {
        let o = self.outcomes();
        if o.contains(&Outcome::Failed) {
            1
        } else if o.contains(&Outcome::Error) {
            2
        } else {
            0
        }
    }

    pub fn markdown(&self) -> String {
        let mut m = String::new();
        let _ = writeln!(m, "# Resilience drill: {}\n", self.name);
        let _ = writeln!(
            m,
            "App: {}  \nStarted: {}, took {}\n",
            self.app,
            self.started,
            fmt_duration(Duration::from_secs_f64(self.duration_s))
        );
        if !self.scenarios.is_empty() {
            let _ = writeln!(m, "## Faults\n");
            let _ = writeln!(
                m,
                "| Scenario | Fault | Result | Error shown after | Recovered after | What happened |"
            );
            let _ = writeln!(m, "|---|---|---|---|---|---|");
            for s in &self.scenarios {
                let _ = writeln!(
                    m,
                    "| {} | {} | {} | {} | {} | {} |",
                    cell(&s.name),
                    cell(&s.fault),
                    s.outcome.label(),
                    s.time_to_error_s
                        .map(|t| format!("{t:.1}s"))
                        .unwrap_or_else(|| "-".into()),
                    s.time_to_recover_s
                        .map(|t| format!("{t:.1}s"))
                        .unwrap_or_else(|| "-".into()),
                    cell(&s.summary)
                );
            }
            let _ = writeln!(
                m,
                "\nTimelines: one mark per reading. `.` fresh, `!` error shown, `S` **stale data with no error**, `_` blank with no error, `?` no answer, `|` fault, `^` put back.\n"
            );
            for s in &self.scenarios {
                if s.outcome == Outcome::Skipped {
                    let _ = writeln!(m, "- **{}**: skipped, {}", s.name, s.summary);
                    continue;
                }
                let _ = writeln!(
                    m,
                    "- **{}** `{}`{}",
                    s.name,
                    if s.timeline.is_empty() {
                        "-"
                    } else {
                        &s.timeline
                    },
                    if s.reconnects > 0 {
                        format!(" ({} reconnect(s))", s.reconnects)
                    } else {
                        String::new()
                    }
                );
                for f in s.failures.iter().skip(1) {
                    let _ = writeln!(m, "  - also: {f}");
                }
                for n in &s.notes {
                    let _ = writeln!(m, "  - {n}");
                }
                for d in &s.data {
                    let _ = writeln!(
                        m,
                        "  - data check {}: {} → {} ({})",
                        d.name,
                        d.before,
                        d.after,
                        if d.passed { "ok" } else { "LOST" }
                    );
                }
                if let Some(p) = &s.screenshot {
                    let _ = writeln!(m, "  - screenshot: {p}");
                }
            }
            m.push('\n');
        }
        if let Some(s) = &self.shift {
            m.push_str(&s.markdown());
            m.push('\n');
        }
        if let Some(r) = &self.restore {
            m.push_str(&r.markdown());
            m.push('\n');
        }
        m
    }

    /// The parts as test results, for JUnit and the HTML report.
    pub fn test_run(&self) -> crate::report::TestRun {
        use crate::report::{TestResult, TestRun};
        let mut run = TestRun::new(&format!("Resilience: {}", self.name));
        run.property("app", &self.app);
        let to = |name: &str, o: Outcome, secs: f64, msg: &str, details: &str| {
            let r = match o {
                Outcome::Passed => TestResult::passed(name, secs),
                Outcome::Failed => TestResult::failed(name, secs, msg),
                Outcome::Error => TestResult::error(name, secs, msg),
                Outcome::Skipped => TestResult::skipped(name, msg),
            };
            let r = r.with_classname("resilience");
            if details.is_empty() {
                r
            } else {
                r.with_details(details)
            }
        };
        for s in &self.scenarios {
            let secs = s.samples.last().map_or(0.0, |x| x.t_ms as f64 / 1000.0);
            let mut details = format!("{}\ntimeline {}\n", s.fault, s.timeline);
            for f in &s.failures {
                let _ = writeln!(details, "- {f}");
            }
            for n in &s.notes {
                let _ = writeln!(details, "- {n}");
            }
            let mut r = to(&s.name, s.outcome, secs, &s.summary, &details);
            if let Some(p) = &s.screenshot {
                r = r.with_screenshot(p);
            }
            run.add(r);
        }
        if let Some(s) = &self.shift {
            run.add(to(
                "long shift",
                s.outcome,
                s.real_s,
                &s.summary,
                &s.failures.join("\n"),
            ));
        }
        if let Some(r) = &self.restore {
            run.add(to(
                "restore drill",
                r.outcome,
                r.duration_s,
                &r.summary,
                &r.steps
                    .iter()
                    .map(|s| format!("{}: {}", s.name, s.detail))
                    .collect::<Vec<_>>()
                    .join("\n"),
            ));
        }
        run
    }

    /// `report.md`, `report.json`, `junit.xml` and `report.html` (plus `shift.csv` after a
    /// shift) in `dir`.
    pub fn write_all(&self, dir: &Path) -> Result<()> {
        std::fs::create_dir_all(dir)?;
        std::fs::write(dir.join("report.md"), self.markdown())?;
        std::fs::write(dir.join("report.json"), serde_json::to_string_pretty(self)?)?;
        let run = self.test_run();
        run.write_junit(dir.join("junit.xml"))?;
        run.write_html(dir.join("report.html"))?;
        if let Some(s) = &self.shift {
            std::fs::write(dir.join("shift.csv"), s.csv())?;
        }
        Ok(())
    }
}

fn cell(s: &str) -> String {
    s.replace('|', "\\|").replace('\n', " ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resilience::probe::BlazorCounts;

    fn s(t_ms: u64, state: State) -> Sample {
        Sample {
            t_ms,
            state,
            shown: (state == State::Flagged).then(|| "`#components-reconnect-modal`".into()),
            reasons: if state == State::Stale {
                vec!["as of 3m ago (max 2m)".into()]
            } else {
                vec![]
            },
            as_of_age_s: None,
            blazor: None,
        }
    }

    fn input<'a>(samples: &'a [Sample], recovered: Option<u64>) -> JudgeInput<'a> {
        JudgeInput {
            samples,
            inject_ms: 4000,
            restored_ms: 10_000,
            recovered_ms: recovered,
            reload_fixed: None,
            allow_reload: false,
            recover_within: Duration::from_secs(60),
            data: &[],
        }
    }

    use State::*;

    #[test]
    fn error_then_recovery_passes() {
        let v = [
            s(2000, Fresh),
            s(4000, Fresh),
            s(6000, Flagged),
            s(8000, Flagged),
            s(10_000, Flagged),
            s(12_000, Fresh),
            s(14_000, Fresh),
        ];
        let j = judge(&input(&v, Some(12_000)));
        assert_eq!(j.outcome, Outcome::Passed, "{:?}", j.failures);
        assert_eq!(j.time_to_error_s, Some(2.0));
        assert_eq!(j.time_to_recover_s, Some(2.0));
        assert_eq!(j.timeline, ".|.!!^!..");
        assert!(j.summary.starts_with("showed an error after 2.0s"));
    }

    #[test]
    fn stale_data_without_an_error_fails() {
        let v = [
            s(2000, Fresh),
            s(6000, Fresh),
            s(8000, Stale),
            s(10_000, Stale),
            s(12_000, Fresh),
            s(14_000, Fresh),
        ];
        let j = judge(&input(&v, Some(12_000)));
        assert_eq!(j.outcome, Outcome::Failed);
        assert!(
            j.failures[0].contains("old data as if it were current"),
            "{:?}",
            j.failures
        );
        assert!(j.failures[0].contains("4.0s after the fault"));
        assert_eq!(j.silent_s, Some(2.0));
    }

    #[test]
    fn a_single_blank_reading_is_a_reload_not_a_failure() {
        let v = [
            s(2000, Fresh),
            s(6000, Blank),
            s(8000, Flagged),
            s(12_000, Fresh),
            s(14_000, Fresh),
        ];
        assert_eq!(judge(&input(&v, Some(12_000))).outcome, Outcome::Passed);
        let v = [
            s(2000, Fresh),
            s(6000, Blank),
            s(8000, Blank),
            s(12_000, Fresh),
            s(14_000, Fresh),
        ];
        let j = judge(&input(&v, Some(12_000)));
        assert_eq!(j.outcome, Outcome::Failed);
        assert!(j.failures[0].contains("blank"));
    }

    #[test]
    fn no_recovery_and_reloads() {
        let v = [s(2000, Fresh), s(6000, Flagged), s(70_000, Flagged)];
        let mut i = input(&v, None);
        i.reload_fixed = Some(false);
        let j = judge(&i);
        assert_eq!(j.outcome, Outcome::Failed);
        assert!(j.failures[0].contains("not even after a reload"));
        i.reload_fixed = Some(true);
        assert!(judge(&i).failures[0].contains("a page reload fixed it"));
        i.allow_reload = true;
        assert_eq!(judge(&i).outcome, Outcome::Passed);
    }

    #[test]
    fn unaffected_lost_data_and_reconnects() {
        let mut v = vec![s(2000, Fresh), s(6000, Fresh), s(8000, Fresh)];
        v[0].blazor = Some(BlazorCounts {
            connected: true,
            handshakes: 1,
            closes: 0,
        });
        v[2].blazor = Some(BlazorCounts {
            connected: true,
            handshakes: 2,
            closes: 1,
        });
        let mut i = input(&v, Some(6000));
        i.restored_ms = 4000;
        let j = judge(&i);
        assert_eq!(j.outcome, Outcome::Passed);
        assert!(j.summary.contains("no visible effect"));
        assert_eq!(j.reconnects, 1);
        let lost = [DataCheckResult {
            name: "census rows".into(),
            before: "120".into(),
            after: "118".into(),
            passed: false,
        }];
        i.data = &lost;
        let j = judge(&i);
        assert_eq!(j.outcome, Outcome::Failed);
        assert!(j.failures[0].contains("census rows"));
    }

    #[test]
    fn slugs() {
        assert_eq!(slug("SQL link cut (30s)"), "sql-link-cut-30s");
    }
}
