//! Known issues in the runner: `--known-issue-add`, `--known-issue-remove` and
//! `--known-issues-list`, and matching each finished test against the list (see
//! [`pneumatic::known_issues`] for the file and the rules).

use std::path::Path;
use std::sync::Mutex;

use anyhow::{Context as _, Result, bail};
use pneumatic::known_issues::{self, Event, KnownIssue, KnownIssues};
use pneumatic::report::{Outcome, Status, TestResult};

use crate::{Config, Manage, journal};

/// Add, remove or list known issues, as `c.manage` asks.
pub fn manage(c: &Config) -> Result<Vec<String>> {
    let mut out = Vec::new();
    let mut list: Option<KnownIssues> = None;
    let mut changed = false;
    let today = known_issues::today();
    for m in &c.manage {
        if !matches!(
            m,
            Manage::KnownIssueAdd(_) | Manage::KnownIssueRemove(_) | Manage::KnownIssueList
        ) {
            continue;
        }
        let l = match list.as_mut() {
            Some(l) => l,
            None => list.insert(KnownIssues::load(&c.known_issues)?),
        };
        match m {
            Manage::KnownIssueAdd(name) => {
                let ticket = c
                    .known_issue_ticket
                    .clone()
                    .filter(|t| !t.trim().is_empty())
                    .context("--known-issue-add needs --known-issue-ticket KEY")?;
                let pattern = match &c.known_issue_match {
                    Some(p) => p.clone(),
                    None => last_failure_signature(&c.output, name)?,
                };
                let expires = known_issues::parse_expiry(
                    c.known_issue_expires.as_deref().unwrap_or("90d"),
                    &today,
                )?;
                let issue = KnownIssue {
                    test: name.clone(),
                    ticket: ticket.clone(),
                    summary: c.known_issue_summary.clone().unwrap_or_default(),
                    pattern: pattern.clone(),
                    added: today.clone(),
                    expires: expires.clone(),
                };
                let word = if l.add(issue)? { "updated" } else { "added" };
                out.push(format!(
                    "known issue {word}: {name} -> {ticket}, matching `{pattern}`, expires {}",
                    expires.as_deref().unwrap_or("never")
                ));
                changed = true;
            }
            Manage::KnownIssueRemove(key) => {
                let removed = l.remove(key);
                if removed.is_empty() {
                    out.push(format!("no known issue for {key}"));
                }
                for k in removed {
                    out.push(format!("known issue removed: {} -> {}", k.test, k.ticket));
                    changed = true;
                }
            }
            Manage::KnownIssueList => out.push(l.markdown(&today)),
            _ => {}
        }
    }
    if changed && let Some(l) = &list {
        l.save(&c.known_issues)?;
        out.push(format!("saved {}", c.known_issues.display()));
    }
    Ok(out)
}

/// The pattern of `name`'s failure in the last run's journal.
fn last_failure_signature(output: &Path, name: &str) -> Result<String> {
    let prev = journal::read(output)?.with_context(|| {
        format!(
            "no --known-issue-match given, and no journal in {} to take {name:?}'s last failure \
             from",
            output.display()
        )
    })?;
    let Some(kept) = prev.results.get(name) else {
        bail!(
            "the last run in {} has no result for {name:?} (use the name the report shows); \
             or give the pattern with --known-issue-match REGEX",
            output.display()
        );
    };
    if !matches!(kept.result.outcome, Outcome::Failed | Outcome::Error) {
        bail!(
            "{name:?} did not fail in the last run, so there is no failure to describe; give the \
             pattern with --known-issue-match REGEX"
        );
    }
    let sig = known_issues::signature(&kept.result.message);
    if sig.is_empty() {
        bail!("{name:?} failed with no message; give the pattern with --known-issue-match REGEX");
    }
    Ok(sig)
}

/// The known-issues list a run matches its results against.
pub struct Matcher {
    list: KnownIssues,
    today: String,
    strict: bool,
    events: Mutex<Vec<Event>>,
}

impl Matcher {
    /// The list of `c.known_issues`, or `None` when it is off, missing or empty.
    pub fn load(c: &Config) -> Result<Option<Matcher>> {
        if !c.use_known_issues {
            return Ok(None);
        }
        let list = KnownIssues::load(&c.known_issues)?;
        if list.is_empty() {
            return Ok(None);
        }
        Ok(Some(Matcher {
            list,
            today: known_issues::today(),
            strict: c.strict_known_issues,
            events: Mutex::new(Vec::new()),
        }))
    }

    pub fn len(&self) -> usize {
        self.list.issues().len()
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    /// Match one finished result, then apply `--strict-known-issues`.
    pub fn apply(&self, r: &mut TestResult) {
        self.classify(r);
        self.enforce(r);
    }

    /// Match one finished result against the list (again, for a result kept by `--resume`).
    pub fn classify(&self, r: &mut TestResult) {
        let ev = self.list.classify(r, &self.today);
        if let Ok(mut v) = self.events.lock() {
            v.extend(ev);
        }
    }

    /// With `--strict-known-issues`, a `fixed` result becomes a failure that says to remove
    /// the entry.
    pub fn enforce(&self, r: &mut TestResult) {
        if self.strict
            && r.status() == Status::Fixed
            && let Some(k) = r.known_issue.take()
        {
            r.outcome = Outcome::Failed;
            r.message = format!(
                "known issue {} passes (--strict-known-issues): close it and remove its entry \
                 from the known-issues list",
                k.ticket
            );
        }
    }

    /// Lines for the end of the run: fixed, expired and mismatched entries (matched ones are
    /// in the counts).
    pub fn summary(&self) -> Vec<String> {
        let Ok(v) = self.events.lock() else {
            return Vec::new();
        };
        v.iter()
            .filter(|e| !matches!(e, Event::Matched { .. }))
            .map(Event::line)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(dir: &Path) -> Config {
        Config {
            output: dir.join("out"),
            known_issues: dir.join("known-issues.json"),
            ..Config::default()
        }
    }

    #[test]
    fn add_from_the_journal_list_and_remove() {
        let dir = std::env::temp_dir().join(format!("pneumatic-known-rt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut c = config(&dir);
        // the last run: search failed
        let j = journal::Journal::start(
            &c.output,
            &[],
            &journal::Entry::Start {
                run: "s".into(),
                started_at: "t".into(),
                pid: 1,
                tests: 1,
                resumed: 0,
            },
        )
        .unwrap();
        j.record(&journal::Entry::Result {
            result: TestResult::failed("search", 1.0, "Timeout 30000ms waiting for `#go`"),
            cause: None,
            findings: Vec::new(),
        });
        drop(j);

        c.manage = vec![Manage::KnownIssueAdd("search".into())];
        let e = manage(&c).unwrap_err();
        assert!(format!("{e:#}").contains("--known-issue-ticket"), "{e:#}");

        c.known_issue_ticket = Some("PNE-9".into());
        let out = manage(&c).unwrap();
        assert!(out[0].contains(r"Timeout \d+ms"), "{out:?}");
        assert!(out[0].contains("expires 20"), "{out:?}");
        let list = KnownIssues::load(&c.known_issues).unwrap();
        assert_eq!(list.issues()[0].ticket, "PNE-9");

        c.manage = vec![Manage::KnownIssueAdd("login".into())];
        let e = manage(&c).unwrap_err();
        assert!(format!("{e:#}").contains("no result for"), "{e:#}");

        c.manage = vec![Manage::KnownIssueList];
        assert!(manage(&c).unwrap()[0].contains("| search | PNE-9 |"));

        c.manage = vec![Manage::KnownIssueRemove("PNE-9".into())];
        let out = manage(&c).unwrap();
        assert!(out[0].contains("removed: search -> PNE-9"), "{out:?}");
        assert!(KnownIssues::load(&c.known_issues).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn strict_turns_fixed_into_a_failure() {
        let dir =
            std::env::temp_dir().join(format!("pneumatic-known-strict-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut c = config(&dir);
        let mut l = KnownIssues::default();
        l.add(KnownIssue {
            test: "search".into(),
            ticket: "PNE-1".into(),
            summary: String::new(),
            pattern: "Timeout".into(),
            added: String::new(),
            expires: None,
        })
        .unwrap();
        l.save(&c.known_issues).unwrap();

        let m = Matcher::load(&c).unwrap().unwrap();
        let mut r = TestResult::passed("search", 1.0);
        m.apply(&mut r);
        assert_eq!(r.status(), Status::Fixed);
        assert!(m.summary()[0].contains("looks fixed"), "{:?}", m.summary());

        c.strict_known_issues = true;
        let m = Matcher::load(&c).unwrap().unwrap();
        let mut r = TestResult::passed("search", 1.0);
        m.apply(&mut r);
        assert_eq!(r.status(), Status::Failed);
        assert!(r.message.contains("--strict-known-issues"));

        c.use_known_issues = false;
        assert!(Matcher::load(&c).unwrap().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
