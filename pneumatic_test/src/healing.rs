//! Self-healing, drift, triage, the feature inventory and redesign mode for the runner
//! (`--self-heal`, `--fail-on-drift`, `--features`, `--features-record`, `--redesign`).
//! See docs/resilience-healing.md.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;

use anyhow::{Context as _, Result};
use pneumatic::baseline::{self, Failure};
use pneumatic::features::{self, FeatureMap};
use pneumatic::selfheal::{self, Decision, Drift, HealApprovals, SelfHealing};
use pneumatic::triage::{self, Signals, Triage};
use serde_json::Value;

use crate::quarantine::Quarantine;
use crate::{Config, Manage};

pub const DEFAULT_FINGERPRINTS: &str = ".pneumatic/fingerprints.json";
pub const DEFAULT_FEATURES: &str = ".pneumatic/features.json";
pub const DEFAULT_APPROVALS: &str = ".pneumatic/heal-approvals.json";

/// What the whole run shares: the policy every tab gets, and what the tests found.
#[derive(Default)]
pub(crate) struct Resilience {
    pub policy: Option<SelfHealing>,
    /// the inventory of the version the tests were written for (`--features`)
    pub baseline: Option<FeatureMap>,
    pub drift: Mutex<Vec<Drift>>,
    pub learned: Mutex<BTreeMap<String, Value>>,
    /// pages captured at teardown (`--features-record`, `--redesign`)
    pub recorded: Mutex<Option<FeatureMap>>,
    pub failures: Mutex<Vec<Failure>>,
    pub warnings: Vec<String>,
}

impl Resilience {
    pub fn from_config(c: &Config) -> Result<Self> {
        let mut r = Resilience::default();
        let features_path = c
            .features
            .clone()
            .or_else(|| (c.self_heal || c.redesign).then(|| PathBuf::from(DEFAULT_FEATURES)));
        if let Some(p) = &features_path {
            if p.exists() {
                r.baseline =
                    Some(FeatureMap::load(p).with_context(|| {
                        format!("reading the feature inventory {}", p.display())
                    })?);
            } else if c.features.is_some() {
                anyhow::bail!("--features {}: no such file", p.display());
            } else {
                r.warnings.push(format!(
                    "no feature inventory at {}: heals are not checked against one (record one \
                     on the old version with --features-record {})",
                    p.display(),
                    p.display()
                ));
            }
        }
        if c.self_heal || c.redesign {
            let mut policy = SelfHealing::new();
            if c.fingerprints.exists() {
                policy = policy.with_fingerprints_file(&c.fingerprints)?;
            }
            if c.redesign {
                // a baseline run on a new UI must not learn the new UI as the truth
                policy = policy.learn(false);
            }
            if let Some(b) = &r.baseline {
                policy = policy.with_features(b.clone());
            }
            if let Some(x) = c.heal_auto_accept {
                policy = policy.auto_accept(x);
            }
            policy = policy.with_approvals_file(&c.heal_approvals)?;
            r.policy = Some(policy);
        }
        if c.features_record.is_some() || c.redesign {
            r.recorded = Mutex::new(Some(FeatureMap::new(c.name.clone())));
        }
        Ok(r)
    }

    pub fn records_features(&self) -> bool {
        self.recorded.lock().map(|r| r.is_some()).unwrap_or(false)
    }

    pub fn add_drift(&self, d: &[Drift]) {
        if let Ok(mut v) = self.drift.lock() {
            v.extend(d.iter().cloned());
        }
    }

    pub fn add_learned(&self, l: BTreeMap<String, Value>) {
        if let Ok(mut m) = self.learned.lock() {
            m.extend(l);
        }
    }

    pub fn add_page(&self, p: features::PageFeatures) {
        if let Ok(mut r) = self.recorded.lock()
            && let Some(m) = r.as_mut()
        {
            m.add_page(p);
        }
    }

    pub fn add_failure(&self, f: Failure) {
        if let Ok(mut v) = self.failures.lock() {
            v.push(f);
        }
    }

    /// Write what the run found; returns lines for the console.
    pub fn finish(&self, c: &Config) -> Result<Vec<String>> {
        let mut out = Vec::new();
        let drift = self.drift.lock().map(|d| d.clone()).unwrap_or_default();
        if !drift.is_empty() {
            std::fs::create_dir_all(&c.output)?;
            let p = c.output.join("drift.json");
            std::fs::write(&p, serde_json::to_string_pretty(&drift)?)?;
            out.push(format!(
                "locator drift: {} selector(s) healed, listed in {}",
                drift.len(),
                p.display()
            ));
        }
        if drift.iter().any(Drift::pending) {
            let mut a = HealApprovals::load(&c.heal_approvals)?;
            let new = a.queue(&drift);
            a.save(&c.heal_approvals)?;
            out.push(format!(
                "heals waiting for approval: {} ({new} new) in {}; list them with --heal-list, \
                 approve with --approve-heal ID",
                a.pending.len(),
                c.heal_approvals.display()
            ));
        }
        let learned = self.learned.lock().map(|l| l.clone()).unwrap_or_default();
        if c.self_heal && !c.redesign && !learned.is_empty() {
            let n = selfheal::merge_fingerprints(&c.fingerprints, &learned)?;
            if n > 0 {
                out.push(format!(
                    "fingerprints: {n} new or updated in {}",
                    c.fingerprints.display()
                ));
            }
        }
        let recorded = self.recorded.lock().ok().and_then(|r| r.clone());
        if let (Some(p), Some(map)) = (&c.features_record, &recorded) {
            let mut all = if p.exists() {
                FeatureMap::load(p).unwrap_or_else(|_| FeatureMap::new(c.name.clone()))
            } else {
                FeatureMap::new(c.name.clone())
            };
            all.merge(map.clone());
            all.save(p)?;
            out.push(format!(
                "feature inventory: {} page(s), {} feature(s) in {}",
                all.pages.len(),
                all.feature_count(),
                p.display()
            ));
        }
        if c.redesign {
            let diff = match (&self.baseline, &recorded) {
                (Some(b), Some(cur)) if !cur.pages.is_empty() => Some(features::diff(b, cur)),
                _ => None,
            };
            let failures = self.failures.lock().map(|f| f.clone()).unwrap_or_default();
            let dir = c.output.join("redesign");
            let base = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
            let r = baseline::write_report(&dir, &drift, failures, diff, &c.sources, &base)?;
            out.push(format!(
                "redesign: {} moved, {} renamed, {} flow change(s), {} missing feature(s); \
                 report {}",
                r.moved.len(),
                r.renamed.len(),
                r.flow_changed.len(),
                r.missing.len(),
                dir.join("redesign-report.md").display()
            ));
            if let Some(f) = &r.patch_file {
                out.push(format!(
                    "proposed locator patch (not applied; review, then `git apply`): {}",
                    dir.join(f).display()
                ));
            }
        }
        Ok(out)
    }
}

/// The message for a test whose heals wait for a person (`None` when none do).
pub(crate) fn pending_message(drift: &[Drift]) -> Option<String> {
    let lines: Vec<String> = drift
        .iter()
        .filter(|d| d.pending())
        .map(|d| d.line())
        .collect();
    (!lines.is_empty()).then(|| {
        format!(
            "{} heal(s) scored below the auto-accept level and wait for a person; the test \
             went on with them, but it fails until they are approved \
             (`--approve-heal ID`, or `--reject-heal ID` to fix the selector instead):\n{}",
            lines.len(),
            lines.join("\n")
        )
    })
}

/// Apply `--approve-heal`, `--reject-heal`, `--quarantine-add` and `--release-quarantine`,
/// and print the lists; returns lines for the console.
pub fn manage(c: &Config) -> Result<Vec<String>> {
    let mut out = Vec::new();
    let mut approvals: Option<HealApprovals> = None;
    let mut quarantine: Option<Quarantine> = None;
    for m in &c.manage {
        match m {
            Manage::ApproveHeal(id) | Manage::RejectHeal(id) => {
                let a = match approvals.as_mut() {
                    Some(a) => a,
                    None => approvals.insert(HealApprovals::load(&c.heal_approvals)?),
                };
                let (decision, word) = match m {
                    Manage::ApproveHeal(_) => (Decision::Approved, "approved"),
                    _ => (Decision::Rejected, "rejected"),
                };
                let (done, unknown) = a.decide(std::slice::from_ref(id), decision);
                for d in done {
                    out.push(format!("heal {d} {word}"));
                }
                for u in unknown {
                    out.push(format!(
                        "heal {u}: not waiting for approval (see --heal-list)"
                    ));
                }
            }
            Manage::HealList => {
                let a = match approvals.as_ref() {
                    Some(a) => a.clone(),
                    None => HealApprovals::load(&c.heal_approvals)?,
                };
                out.push(a.markdown());
            }
            Manage::QuarantineAdd(name) | Manage::ReleaseQuarantine(name) => {
                let q = match quarantine.as_mut() {
                    Some(q) => q,
                    None => quarantine.insert(Quarantine::load(&c.quarantine_file)?),
                };
                if let Manage::QuarantineAdd(_) = m {
                    if q.add(name, "parked by hand") {
                        out.push(format!("parked: {name}"));
                    } else {
                        out.push(format!("already parked: {name}"));
                    }
                } else {
                    let (released, unknown) = q.release(std::slice::from_ref(name));
                    for r in released {
                        out.push(format!("released: {r}"));
                    }
                    for u in unknown {
                        out.push(format!("not parked: {u}"));
                    }
                }
            }
            Manage::QuarantineList => {
                let q = match quarantine.as_ref() {
                    Some(q) => q.clone(),
                    None => Quarantine::load(&c.quarantine_file)?,
                };
                out.push(q.markdown());
            }
            // known issues are managed in crate::known
            Manage::KnownIssueAdd(_) | Manage::KnownIssueRemove(_) | Manage::KnownIssueList => {}
        }
    }
    if let Some(a) = &approvals {
        a.save(&c.heal_approvals)?;
    }
    if let Some(q) = &quarantine {
        q.save(&c.quarantine_file)?;
    }
    Ok(out)
}

/// Triage one test from its attempts. `None` for a clean first-try pass.
pub(crate) fn triage_attempts(attempts: &[crate::Attempt]) -> Option<Triage> {
    let last = attempts.last()?;
    let drift: Vec<Drift> = last.drift.clone();
    if last.passed && attempts.len() == 1 && drift.is_empty() {
        return None;
    }
    let failing = attempts.iter().find(|a| !a.passed).unwrap_or(last);
    let causes = failing
        .cause
        .as_ref()
        .map(|d| d.causes.iter().map(|c| c.kind).collect())
        .unwrap_or_default();
    let s = Signals::from_outcome(
        last.passed,
        attempts.len() as u32,
        &failing.message,
        failing.kind,
        causes,
        drift,
    );
    let mut t = triage::classify(&s);
    // it quotes the failure, and goes into reports
    t.reason = pneumatic::sensitive::mask_for_report(&t.reason);
    Some(t)
}

/// Where the redesign report and patch look for selectors when `--sources` is not given.
pub fn default_sources() -> Vec<PathBuf> {
    ["tests", "src"]
        .iter()
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn flags_and_policy() {
        let dir = std::env::temp_dir().join(format!("pn-heal-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let fp = dir.join("fp.json");
        let feats = dir.join("features.json");
        let c = Config::parse_args(&args(&[
            "--self-heal",
            "--fail-on-drift",
            "--fingerprints",
            fp.to_str().unwrap(),
            "--features-record",
            feats.to_str().unwrap(),
        ]))
        .unwrap();
        assert!(c.self_heal && c.fail_on_drift && !c.redesign);
        assert_eq!(c.fingerprints, fp);
        let r = Resilience::from_config(&c).unwrap();
        let policy = r.policy.as_ref().expect("healing on");
        assert!(policy.learn);
        assert!(r.records_features());
        // no inventory at the default path: a warning, not an error
        assert!(
            r.warnings
                .iter()
                .any(|w| w.contains("no feature inventory"))
        );

        // --features naming a missing file is an error
        let c = Config::parse_args(&args(&["--self-heal", "--features", "nope.json"])).unwrap();
        assert!(Resilience::from_config(&c).is_err());

        // redesign never learns, and writes its report even with nothing found
        let mut c = Config::parse_args(&args(&["--redesign"])).unwrap();
        c.output = dir.join("out");
        let r = Resilience::from_config(&c).unwrap();
        assert!(!r.policy.as_ref().unwrap().learn);
        let lines = r.finish(&c).unwrap();
        assert!(
            lines.iter().any(|l| l.starts_with("redesign:")),
            "{lines:?}"
        );
        assert!(c.output.join("redesign/redesign-report.md").exists());
        assert!(!c.output.join("redesign/proposed-locators.patch").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn approvals_and_quarantine_are_managed_without_a_run() {
        let dir = std::env::temp_dir().join(format!("pn-manage-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ap = dir.join("approvals.json");
        let qf = dir.join("quarantine.json");
        let mut d = Drift {
            selector: "#save".into(),
            healed_to: "role=button[name=\"Save\"]".into(),
            kind: selfheal::DriftKind::Renamed,
            score: 0.84,
            runner_up: Some(0.3),
            why: vec![],
            action: "click".into(),
            url: String::new(),
            source: "saved".into(),
            test: "saves a form".into(),
            inventory: String::new(),
            approval: selfheal::Approval::Pending,
        };
        let msg = pending_message(std::slice::from_ref(&d)).unwrap();
        assert!(msg.contains("--approve-heal"), "{msg}");
        let mut a = HealApprovals::default();
        a.queue(std::slice::from_ref(&d));
        a.save(&ap).unwrap();
        let id = selfheal::heal_id(&d);

        let c = Config::parse_args(&args(&[
            "--heal-approvals",
            ap.to_str().unwrap(),
            "--quarantine-file",
            qf.to_str().unwrap(),
            "--approve-heal",
            &id,
            "--quarantine-add",
            "slow login",
            "--quarantine-list",
            "--heal-list",
        ]))
        .unwrap();
        let out = manage(&c).unwrap();
        assert!(
            out.iter().any(|l| l == &format!("heal {id} approved")),
            "{out:?}"
        );
        assert!(out.iter().any(|l| l == "parked: slow login"), "{out:?}");
        assert!(out.iter().any(|l| l.contains("No heals wait")), "{out:?}");
        assert!(out.iter().any(|l| l.contains("slow login")), "{out:?}");

        // the approval now counts in a run's policy
        let c = Config::parse_args(&args(&[
            "--self-heal",
            "--heal-auto-accept",
            "0.95",
            "--heal-approvals",
            ap.to_str().unwrap(),
        ]))
        .unwrap();
        let r = Resilience::from_config(&c).unwrap();
        let p = r.policy.as_ref().unwrap();
        assert_eq!(
            p.approval_for(&d.selector, &d.healed_to, 0.84),
            Some(selfheal::Approval::Approved)
        );
        assert_eq!(
            p.approval_for("#other", "#x", 0.9),
            Some(selfheal::Approval::Pending)
        );
        d.approval = selfheal::Approval::Approved;
        assert!(pending_message(&[d]).is_none());

        let c = Config::parse_args(&args(&[
            "--quarantine-file",
            qf.to_str().unwrap(),
            "--release-quarantine",
            "all",
        ]))
        .unwrap();
        assert!(
            manage(&c)
                .unwrap()
                .iter()
                .any(|l| l == "released: slow login")
        );
        assert!(Config::parse_args(&args(&["--heal-auto-accept", "2"])).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
