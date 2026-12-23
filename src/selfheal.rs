//! Self-healing locators: when a selector stops finding its element, act on the element it
//! most likely meant, and say so.
//!
//! Off by default. With [`SelfHealing`] on a tab ([`crate::Tab::set_self_healing`]), an
//! action or wait whose selector has matched nothing for [`SelfHealing::after`] ranks the
//! elements on the page against what the selector was written for: the fingerprint saved for
//! it (a `<name>.locators.json` from the recorder, or one learned on an earlier green run),
//! else what the selector itself says (role and name, label, text, test id). When the best
//! candidate is clearly the one, the action goes on with it, and a [`Drift`] is recorded:
//!
//! ```text
//! drift: `#search-btn` -> `role=button[name="Find records"]` (renamed, score 0.91, next 0.40)
//! ```
//!
//! **Confidence and approval.** A heal scoring at least [`SelfHealing::auto_accept`] (0.9) is
//! accepted on its own. One between [`SelfHealing::min_score`] and that is a guess a person
//! should check: the action still goes on (so the rest of the test is checked in the same
//! run), but the drift is marked [`Approval::Pending`], a runner fails the test with the id to
//! approve, and the heal is queued in [`HealApprovals`] (`.pneumatic/heal-approvals.json`).
//! Once a person approves it, later runs take that heal as accepted; once rejected, it is
//! never made again. Below `min_score` nothing is healed.
//!
//! **A heal is never silent.** The test passes, the drift is listed with the result
//! (pneumatic_test notes, `drift.json`, the baseline report) and the selector in the script
//! stays as it was until a person accepts the proposed patch ([`crate::baseline`]).
//!
//! It heals only when all of these hold, else the action fails as before (its message still
//! lists similar elements):
//!
//! - the best candidate scores at least [`SelfHealing::min_score`] (0.8) and beats the next
//!   by [`SelfHealing::min_margin`] (0.15): two lookalikes are a question for a person;
//! - something that identifies the element still matches (test id, name, label, text...),
//!   not only its tag or role;
//! - the candidate does not do something the original did not say: a button now named
//!   "Delete", "Remove", "Sign out", "Discard"... is never a heal for one that was not
//!   ([`risky_rename`]);
//! - the selector is not a snapshot `ref=`, an XPath or a chain into a frame;
//! - **the feature inventory does not call it missing.** With a baseline
//!   ([`SelfHealing::with_features`], see [`crate::features`]), the page is compared with its
//!   baseline first: an element whose feature is gone from the page (or moved to another
//!   page) is never healed onto a lookalike, and a rename the inventory found must be the
//!   element the heal picks.
//!
//! With [`SelfHealing::learn`] the tab also keeps the fingerprint of every element an action
//! found by its own selector ([`crate::Tab::learned_fingerprints`]), so the next run can heal
//! a bare CSS or id selector too. Learned fingerprints are masked like recorded ones.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// When and how a tab heals. See the module docs.
#[derive(Debug, Clone)]
pub struct SelfHealing {
    /// lowest score (0..1) a candidate needs
    pub min_score: f64,
    /// how far ahead of the next candidate the best one must be
    pub min_margin: f64,
    /// how long a selector must have matched nothing before healing is tried (capped at half
    /// the action's timeout): a slow page is not a changed page
    pub after: Duration,
    /// keep the fingerprints of elements found by their own selector
    pub learn: bool,
    /// fingerprints by selector (a locators file, or learned on an earlier run)
    pub fingerprints: BTreeMap<String, Value>,
    /// the feature inventory of the version the tests were written for: checked before every
    /// heal, so a missing feature is never healed
    pub features: Option<Arc<crate::features::FeatureMap>>,
    /// a heal scoring at least this is accepted on its own; between `min_score` and this it
    /// needs a person's approval ([`Approval::Pending`])
    pub auto_accept: f64,
    /// what people decided about earlier heals
    pub approvals: Option<Arc<HealApprovals>>,
}

impl Default for SelfHealing {
    fn default() -> Self {
        Self {
            min_score: 0.8,
            min_margin: 0.15,
            after: Duration::from_secs(2),
            learn: true,
            fingerprints: BTreeMap::new(),
            features: None,
            auto_accept: 0.9,
            approvals: None,
        }
    }
}

impl SelfHealing {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn min_score(mut self, s: f64) -> Self {
        self.min_score = s.clamp(0.5, 1.0);
        self
    }

    pub fn min_margin(mut self, m: f64) -> Self {
        self.min_margin = m.clamp(0.0, 1.0);
        self
    }

    pub fn after(mut self, d: Duration) -> Self {
        self.after = d;
        self
    }

    /// The score from which a heal needs no approval (at least `min_score`; 1.0 sends every
    /// heal to a person).
    pub fn auto_accept(mut self, s: f64) -> Self {
        self.auto_accept = s.clamp(0.5, 1.0);
        self
    }

    /// The score a heal needs to be accepted on its own, never below `min_score`.
    pub fn accept_from(&self) -> f64 {
        self.auto_accept.max(self.min_score)
    }

    /// Use people's earlier decisions: approved heals are accepted, rejected ones never made.
    pub fn with_approvals(mut self, a: HealApprovals) -> Self {
        self.approvals = Some(Arc::new(a));
        self
    }

    /// As [`Self::with_approvals`], from a file (a missing file is no decisions yet).
    pub fn with_approvals_file(self, path: &Path) -> Result<Self> {
        Ok(self.with_approvals(HealApprovals::load(path)?))
    }

    /// Whether a heal of `selector` to `healed_to` with `score` is accepted, needs a person,
    /// or was rejected (`None`).
    pub fn approval_for(&self, selector: &str, healed_to: &str, score: f64) -> Option<Approval> {
        match self
            .approvals
            .as_ref()
            .and_then(|a| a.decision(selector, healed_to))
        {
            Some(Decision::Rejected) => None,
            Some(Decision::Approved) => Some(Approval::Approved),
            None if score >= self.accept_from() => Some(Approval::Auto),
            None => Some(Approval::Pending),
        }
    }

    pub fn learn(mut self, on: bool) -> Self {
        self.learn = on;
        self
    }

    /// Add the fingerprints of a `<name>.locators.json` (or a learned fingerprints file).
    /// Entries already present win.
    pub fn with_fingerprints_file(mut self, path: &Path) -> Result<Self> {
        for (k, v) in read_fingerprints(path)? {
            self.fingerprints.entry(k).or_insert(v);
        }
        Ok(self)
    }

    /// Check every heal against this feature inventory baseline first (see the module docs).
    pub fn with_features(mut self, map: crate::features::FeatureMap) -> Self {
        self.features = Some(Arc::new(map));
        self
    }

    /// As [`Self::with_features`], from a saved feature map.
    pub fn with_features_file(self, path: &Path) -> Result<Self> {
        Ok(self.with_features(crate::features::FeatureMap::load(path)?))
    }

    pub fn with_fingerprints(mut self, map: BTreeMap<String, Value>) -> Self {
        for (k, v) in map {
            self.fingerprints.entry(k).or_insert(v);
        }
        self
    }
}

/// What changed about a healed element.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DriftKind {
    /// everything that identifies it still matches exactly: only its place, id or CSS path
    /// changed
    Moved,
    /// it is still the best match, but its name, label, text or test id changed
    Renamed,
}

impl DriftKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Moved => "moved",
            Self::Renamed => "renamed",
        }
    }
}

/// One heal: the selector in the script, what the action used instead and why.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Drift {
    /// the selector as the script has it
    pub selector: String,
    /// the selector the action used
    pub healed_to: String,
    pub kind: DriftKind,
    pub score: f64,
    /// the next candidate's score, if any
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner_up: Option<f64>,
    /// which parts of the fingerprint matched (`name ~0.80`, `role`...)
    #[serde(default)]
    pub why: Vec<String>,
    /// the action or wait that healed (`act`, `wait_for`)
    #[serde(default)]
    pub action: String,
    /// the page it happened on
    #[serde(default)]
    pub url: String,
    /// where the fingerprint came from: `saved`, `learned` or `selector`
    #[serde(default)]
    pub source: String,
    /// the test it happened in, when a runner knows it
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub test: String,
    /// what the feature inventory said (`renamed in the inventory (same test id)`, `no
    /// baseline for this page`); empty when no inventory was loaded
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub inventory: String,
    /// accepted on its score, approved by a person, or waiting for one
    #[serde(default)]
    pub approval: Approval,
}

/// How a heal was accepted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Approval {
    /// scored at least [`SelfHealing::auto_accept`]
    #[default]
    Auto,
    /// a person approved this heal earlier ([`HealApprovals`])
    Approved,
    /// a lower score: the test fails until a person approves it
    Pending,
}

impl Approval {
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "accepted",
            Self::Approved => "approved",
            Self::Pending => "needs approval",
        }
    }
}

impl Drift {
    /// `` `#a` -> `role=button[name="Find"]` (renamed, score 0.91, next 0.40) ``
    pub fn line(&self) -> String {
        let next = self
            .runner_up
            .map(|r| format!(", next {r:.2}"))
            .unwrap_or_default();
        let approval = match self.approval {
            Approval::Auto => String::new(),
            Approval::Approved => ", approved earlier".into(),
            Approval::Pending => format!(", needs approval: id {}", heal_id(self)),
        };
        format!(
            "drift: `{}` -> `{}` ({}, score {:.2}{next}{approval})",
            self.selector,
            self.healed_to,
            self.kind.label(),
            self.score
        )
    }

    pub fn pending(&self) -> bool {
        self.approval == Approval::Pending
    }
}

/// A short id for a heal (the same selector healed to the same one), for approving it.
pub fn heal_id(d: &Drift) -> String {
    id_of(&d.selector, &d.healed_to)
}

fn id_of(selector: &str, healed_to: &str) -> String {
    // FNV-1a: stable across runs and platforms
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in selector.bytes().chain([0u8]).chain(healed_to.bytes()) {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{:08x}", h >> 32)
}

/// A person's decision about one heal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Approved,
    Rejected,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HealDecision {
    pub id: String,
    pub selector: String,
    pub healed_to: String,
    pub decision: Decision,
    /// seconds since the epoch
    pub at: u64,
}

/// A heal that waits for a person.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PendingHeal {
    pub id: String,
    pub selector: String,
    pub healed_to: String,
    pub kind: DriftKind,
    pub score: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner_up: Option<f64>,
    #[serde(default)]
    pub why: Vec<String>,
    /// tests it happened in
    #[serde(default)]
    pub tests: Vec<String>,
    #[serde(default)]
    pub url: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub inventory: String,
    /// seconds since the epoch
    pub first_seen: u64,
    /// runs (or tabs) it was seen in
    #[serde(default)]
    pub seen: u32,
}

/// The approval queue and people's decisions (`.pneumatic/heal-approvals.json`). A runner adds
/// pending heals; a person approves or rejects them by id (`pneumatic_test --approve-heal ID`,
/// the MCP tool `heal_approvals`, or by editing the file). The URL is kept with masked query
/// values.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HealApprovals {
    #[serde(default)]
    pub pending: Vec<PendingHeal>,
    #[serde(default)]
    pub decisions: Vec<HealDecision>,
}

impl HealApprovals {
    /// Read the file; a missing file is an empty queue.
    pub fn load(path: &Path) -> Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(s) if s.trim().is_empty() => Ok(Self::default()),
            Ok(s) => {
                serde_json::from_str(&s).with_context(|| format!("reading {}", path.display()))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(d) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(d)?;
        }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(self)? + "\n")?;
        std::fs::rename(&tmp, path).with_context(|| format!("writing {}", path.display()))
    }

    /// The latest decision about healing `selector` to `healed_to`.
    pub fn decision(&self, selector: &str, healed_to: &str) -> Option<Decision> {
        self.decisions
            .iter()
            .rev()
            .find(|d| d.selector == selector && d.healed_to == healed_to)
            .map(|d| d.decision)
    }

    /// Queue the pending heals among `drift` (one entry per id). Returns how many are new.
    pub fn queue(&mut self, drift: &[Drift]) -> usize {
        let now = unix_now();
        let mut new = 0;
        for d in drift.iter().filter(|d| d.pending()) {
            let id = heal_id(d);
            if self.decision(&d.selector, &d.healed_to).is_some() {
                continue;
            }
            match self.pending.iter_mut().find(|p| p.id == id) {
                Some(p) => {
                    p.seen += 1;
                    if !d.test.is_empty() && !p.tests.contains(&d.test) {
                        p.tests.push(d.test.clone());
                    }
                    p.score = d.score;
                }
                None => {
                    new += 1;
                    self.pending.push(PendingHeal {
                        id,
                        selector: d.selector.clone(),
                        healed_to: d.healed_to.clone(),
                        kind: d.kind,
                        score: d.score,
                        runner_up: d.runner_up,
                        why: d.why.clone(),
                        tests: if d.test.is_empty() {
                            Vec::new()
                        } else {
                            vec![d.test.clone()]
                        },
                        url: mask_url(&d.url),
                        inventory: d.inventory.clone(),
                        first_seen: now,
                        seen: 1,
                    });
                }
            }
        }
        new
    }

    /// Approve or reject pending heals by id (`all` for every pending one). Returns the ids
    /// decided and the ids that were not pending.
    pub fn decide(&mut self, ids: &[String], decision: Decision) -> (Vec<String>, Vec<String>) {
        let now = unix_now();
        let all = ids.iter().any(|i| i == "all");
        let mut done = Vec::new();
        let mut keep = Vec::new();
        for p in std::mem::take(&mut self.pending) {
            if all || ids.iter().any(|i| i.eq_ignore_ascii_case(&p.id)) {
                done.push(p.id.clone());
                self.decisions.push(HealDecision {
                    id: p.id,
                    selector: p.selector,
                    healed_to: p.healed_to,
                    decision,
                    at: now,
                });
            } else {
                keep.push(p);
            }
        }
        self.pending = keep;
        let unknown = ids
            .iter()
            .filter(|i| *i != "all" && !done.iter().any(|d| d.eq_ignore_ascii_case(i)))
            .cloned()
            .collect();
        (done, unknown)
    }

    /// The queue as Markdown.
    pub fn markdown(&self) -> String {
        let mut s = String::new();
        if self.pending.is_empty() {
            s.push_str("No heals wait for approval.\n");
        } else {
            s.push_str(
                "| Id | Selector | Healed to | Kind | Score | Tests |\n|---|---|---|---|---|---|\n",
            );
            for p in &self.pending {
                s.push_str(&format!(
                    "| {} | `{}` | `{}` | {} | {:.2}{} | {} |\n",
                    p.id,
                    cell(&p.selector),
                    cell(&p.healed_to),
                    p.kind.label(),
                    p.score,
                    p.runner_up
                        .map(|r| format!(" (next {r:.2})"))
                        .unwrap_or_default(),
                    cell(&p.tests.join(", "))
                ));
            }
        }
        let (a, r) = self
            .decisions
            .iter()
            .fold((0, 0), |(a, r), d| match d.decision {
                Decision::Approved => (a + 1, r),
                Decision::Rejected => (a, r + 1),
            });
        if a + r > 0 {
            s.push_str(&format!("\nDecided earlier: {a} approved, {r} rejected.\n"));
        }
        s
    }
}

fn cell(s: &str) -> String {
    s.replace('|', "\\|").replace('\n', " ")
}

/// The URL with query values replaced by `*` (they can carry record numbers and tokens).
fn mask_url(u: &str) -> String {
    let Some((base, q)) = u.split_once('?') else {
        return u.to_string();
    };
    let q = q.split('#').next().unwrap_or("");
    let masked: Vec<String> = q
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| match p.split_once('=') {
            Some((k, _)) => format!("{k}=*"),
            None => p.to_string(),
        })
        .collect();
    format!("{base}?{}", masked.join("&"))
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// The candidate a heal would use.
#[derive(Debug, Clone, PartialEq)]
pub struct Pick {
    pub selector: String,
    /// the candidate's accessible name (or label or text)
    pub name: String,
    pub score: f64,
    pub runner_up: Option<f64>,
    pub why: Vec<String>,
    pub kind: DriftKind,
}

/// Why no candidate was picked (for the failure message).
#[derive(Debug, Clone, PartialEq)]
pub enum NoPick {
    NoCandidates,
    LowScore {
        best: String,
        score: f64,
    },
    TooClose {
        best: String,
        score: f64,
        next: f64,
    },
    Risky {
        best: String,
        word: String,
    },
    /// the feature inventory says the element's feature is gone from this page
    Missing {
        feature: String,
        page: String,
    },
    /// the inventory found a rename, but the best match is something else
    NotTheRename {
        best: String,
        renamed_to: String,
    },
}

impl NoPick {
    pub fn reason(&self) -> String {
        match self {
            NoPick::NoCandidates => "self-healing found nothing similar on the page".into(),
            NoPick::LowScore { best, score } => {
                format!("self-healing did not act: the best match `{best}` scores only {score:.2}")
            }
            NoPick::TooClose { best, score, next } => format!(
                "self-healing did not act: `{best}` ({score:.2}) is too close to the next match \
                 ({next:.2}); a person should choose"
            ),
            NoPick::Risky { best, word } => format!(
                "self-healing did not act: the best match `{best}` says \"{word}\", which the \
                 original did not"
            ),
            NoPick::Missing { feature, page } => format!(
                "not healed: the feature inventory says {feature} is missing from `{page}` in \
                 this version (removed, or moved to another page); that is a finding for a \
                 person, not a locator to fix"
            ),
            NoPick::NotTheRename { best, renamed_to } => format!(
                "not healed: the feature inventory says it was renamed to {renamed_to}, but the \
                 best match is `{best}`"
            ),
        }
    }
}

/// Words that make an action do something else. A heal never moves a script onto an element
/// with one of them unless the element it was written for had it too.
pub const RISKY_WORDS: &[&str] = &[
    "delete",
    "remove",
    "discard",
    "cancel",
    "void",
    "sign out",
    "log out",
    "logout",
    "signout",
    "deactivate",
    "disable",
    "reject",
    "deny",
    "decline",
    "purge",
    "erase",
    "reset",
    "revoke",
    "close account",
    "unsubscribe",
    "archive",
];

/// The risky word `have` says and `want` does not, if any.
pub fn risky_rename(want: &str, have: &str) -> Option<&'static str> {
    let w = want.to_lowercase();
    let h = have.to_lowercase();
    RISKY_WORDS
        .iter()
        .find(|word| h.contains(*word) && !w.contains(*word))
        .copied()
}

/// What the original element was called, from a heal answer's `hints`.
fn wanted_text(hints: &Value) -> String {
    [
        "name",
        "label",
        "text",
        "placeholder",
        "testid",
        "id",
        "nameAttr",
    ]
    .iter()
    .filter_map(|k| hints.get(*k).and_then(Value::as_str))
    .collect::<Vec<_>>()
    .join(" ")
}

const IDENTITY: &[&str] = &[
    "testid",
    "name",
    "id",
    "label",
    "text",
    "to",
    "nameAttr",
    "placeholder",
];

/// The lowest score at which a heal the feature inventory confirms as a rename is still
/// proposed. Such a heal always waits for a person (see [`pick_heal`]).
pub const RENAMED_FLOOR: f64 = 0.5;

/// [`pick`], with the feature inventory's word on it. Below `min_score` one thing may still make
/// a heal worth showing a person: the inventory, comparing the old and new page on its own,
/// says the element was renamed (same field name, same id...). Then the best match may be picked
/// from [`RENAMED_FLOOR`], with the same lead over the runner-up and the same checks. The caller
/// still checks that it is the element the inventory names. A heal picked this way scores below
/// `min_score`, so also below the auto-accept level: the test fails and the heal is queued for a
/// person, unless a person already approved it.
pub fn pick_heal(
    answer: &Value,
    min_score: f64,
    min_margin: f64,
    inventory_says_renamed: bool,
) -> std::result::Result<Pick, NoPick> {
    match pick(answer, min_score, min_margin) {
        Err(NoPick::LowScore { .. }) if inventory_says_renamed && RENAMED_FLOOR < min_score => {
            pick(answer, RENAMED_FLOOR, min_margin)
        }
        other => other,
    }
}

/// Choose from the answer of [`crate::Tab::heal`] (`{hints, candidates: [{selector, score,
/// name, why}]}`), or say why not.
pub fn pick(answer: &Value, min_score: f64, min_margin: f64) -> std::result::Result<Pick, NoPick> {
    let cands = answer["candidates"].as_array().cloned().unwrap_or_default();
    let Some(best) = cands.first() else {
        return Err(NoPick::NoCandidates);
    };
    let sel = best["selector"].as_str().unwrap_or_default().to_string();
    let score = best["score"].as_f64().unwrap_or(0.0);
    let next = cands.get(1).and_then(|c| c["score"].as_f64());
    if sel.is_empty() || score < min_score {
        return Err(NoPick::LowScore { best: sel, score });
    }
    if let Some(n) = next
        && score - n < min_margin
    {
        return Err(NoPick::TooClose {
            best: sel,
            score,
            next: n,
        });
    }
    let why: Vec<String> = best["why"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|w| w.as_str().map(String::from))
        .collect();
    // something that identifies the element must match, not only its tag or role
    let identity = why.iter().any(|w| {
        let key = w.split(' ').next().unwrap_or("");
        IDENTITY.contains(&key)
    });
    if !identity {
        return Err(NoPick::LowScore { best: sel, score });
    }
    let name = best["name"].as_str().unwrap_or_default();
    if let Some(word) = risky_rename(&wanted_text(&answer["hints"]), name) {
        return Err(NoPick::Risky {
            best: sel,
            word: word.to_string(),
        });
    }
    // moved: every identifying part that was compared matched exactly
    let exact_identity = why
        .iter()
        .filter(|w| IDENTITY.contains(&w.split(' ').next().unwrap_or("")))
        .all(|w| !w.contains('~'));
    let kind = if exact_identity && score >= 0.95 {
        DriftKind::Moved
    } else {
        DriftKind::Renamed
    };
    Ok(Pick {
        selector: sel,
        name: name.to_string(),
        score,
        runner_up: next,
        why,
        kind,
    })
}

/// Selectors self-healing leaves alone: snapshot refs (they change every snapshot), XPath
/// (no fingerprint to compare) and chains into frames.
pub fn heals(selector: &str) -> bool {
    let s = selector.trim();
    !(s.is_empty()
        || s.starts_with("ref=")
        || s.starts_with("xpath=")
        || s.starts_with("//")
        || s.starts_with("ocr=")
        || s.contains("enter-frame"))
}

/// Per-tab state: the policy, selectors healed so far (the rest of the action and later
/// actions use the healed one), drift seen and fingerprints learned.
#[derive(Default)]
pub(crate) struct HealState {
    pub(crate) policy: Mutex<Option<SelfHealing>>,
    pub(crate) redirects: Mutex<BTreeMap<String, String>>,
    pub(crate) drift: Mutex<Vec<Drift>>,
    pub(crate) learned: Mutex<BTreeMap<String, Value>>,
    /// the features of each page an action was about to act on, by URL without its query;
    /// `None` unless [`crate::Tab::record_pages`] turned it on
    pub(crate) pages: Mutex<Option<BTreeMap<String, crate::features::PageFeatures>>>,
    /// why self-healing last declined to act, with its selector: kept for a test that times
    /// out while the action is still waiting, whose own message is then never seen
    pub(crate) last_refusal: Mutex<Option<String>>,
}

impl HealState {
    pub(crate) fn redirect(&self, selector: &str) -> Option<String> {
        let r = self.redirects.lock().unwrap_or_else(|e| e.into_inner());
        if r.is_empty() {
            return None;
        }
        r.get(selector).cloned()
    }
}

/// Read a fingerprints file: a JSON object from selector to fingerprint (the recorder's
/// `<name>.locators.json` has this shape). A missing file is empty.
pub fn read_fingerprints(path: &Path) -> Result<BTreeMap<String, Value>> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(e) => return Err(e).with_context(|| path.display().to_string()),
    };
    let v: Value =
        serde_json::from_str(&text).with_context(|| format!("{}: not JSON", path.display()))?;
    let Value::Object(map) = v else {
        anyhow::bail!(
            "{}: not a JSON object of selector -> fingerprint",
            path.display()
        );
    };
    Ok(map.into_iter().filter(|(_, v)| v.is_object()).collect())
}

/// Merge `new` into the fingerprints file at `path` (entries already there are kept: a heal
/// must compare with the element as it was, not as it drifted to) and write it atomically.
/// Returns how many entries were added.
pub fn merge_fingerprints(path: &Path, new: &BTreeMap<String, Value>) -> Result<usize> {
    let mut all = read_fingerprints(path)?;
    let mut added = 0;
    for (k, v) in new {
        if !all.contains_key(k) {
            all.insert(k.clone(), v.clone());
            added += 1;
        }
    }
    if added == 0 {
        return Ok(0);
    }
    if let Some(dir) = path.parent()
        && !dir.as_os_str().is_empty()
    {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(&all)?)?;
    std::fs::rename(&tmp, path)?;
    Ok(added)
}

/// A fingerprint with every string masked for personal data (names, numbers, e-mail
/// addresses), as the recorder does.
pub fn mask_fingerprint(v: &Value) -> Value {
    match v {
        Value::String(s) => Value::String(crate::sensitive::Scanner::default_ref().mask_text(s)),
        Value::Array(a) => Value::Array(a.iter().map(mask_fingerprint).collect()),
        Value::Object(o) => Value::Object(
            o.iter()
                .map(|(k, v)| (k.clone(), mask_fingerprint(v)))
                .collect(),
        ),
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn answer(c: Value) -> Value {
        json!({"count": 0, "hints": {"role": "button", "name": "Find records"}, "candidates": c})
    }

    #[test]
    fn a_rename_the_inventory_found_may_be_picked_below_the_floor() {
        // the search box after a release: id and label changed, field name and placeholder kept
        let a = json!({"count": 0, "hints": {"role": "searchbox", "name": "Search orders"}, "candidates": [
            {"selector": "role=searchbox[name=\"Find orders\"]", "score": 0.61, "name": "Find orders",
             "why": ["name ~0.30", "role", "nameAttr", "placeholder", "type", "tag"]},
            {"selector": "role=button[name=\"Find\"]", "score": 0.31, "name": "Find", "why": ["id ~0.30"]}
        ]});
        // on its score alone: no heal
        assert!(matches!(
            pick_heal(&a, 0.8, 0.15, false),
            Err(NoPick::LowScore { .. })
        ));
        // the inventory says it was renamed: picked, with its low score kept
        let p = pick_heal(&a, 0.8, 0.15, true).unwrap();
        assert_eq!(p.selector, "role=searchbox[name=\"Find orders\"]");
        assert!(p.score < 0.8);
        // and it can never be accepted without a person
        let policy = SelfHealing::new();
        assert_eq!(
            policy.approval_for("#search", &p.selector, p.score),
            Some(Approval::Pending)
        );
        // still not below the floor, nor without a clear lead
        let low = json!({"count": 0, "hints": {}, "candidates": [
            {"selector": "#x", "score": 0.45, "name": "x", "why": ["name ~0.30"]}]});
        assert!(pick_heal(&low, 0.8, 0.15, true).is_err());
        let close = json!({"count": 0, "hints": {}, "candidates": [
            {"selector": "#x", "score": 0.6, "name": "x", "why": ["nameAttr"]},
            {"selector": "#y", "score": 0.55, "name": "y", "why": ["nameAttr"]}]});
        assert!(matches!(
            pick_heal(&close, 0.8, 0.15, true),
            Err(NoPick::TooClose { .. })
        ));
    }

    #[test]
    fn picks_a_clear_winner_as_renamed() {
        let a = answer(json!([
            {"selector": "role=button[name=\"Find record\"]", "score": 0.88, "name": "Find record", "why": ["name ~0.85", "role"]},
            {"selector": "role=button[name=\"Clear\"]", "score": 0.4, "name": "Clear", "why": ["role"]}
        ]));
        let p = pick(&a, 0.8, 0.15).unwrap();
        assert_eq!(p.selector, "role=button[name=\"Find record\"]");
        assert_eq!(p.kind, DriftKind::Renamed);
        assert_eq!(p.runner_up, Some(0.4));
    }

    #[test]
    fn exact_identity_is_moved() {
        let a = answer(json!([
            {"selector": "testid=\"find\"", "score": 1.0, "name": "Find records", "why": ["testid", "name", "role"]}
        ]));
        assert_eq!(pick(&a, 0.8, 0.15).unwrap().kind, DriftKind::Moved);
    }

    #[test]
    fn refuses_low_close_and_role_only() {
        let low =
            answer(json!([{"selector": "a", "score": 0.6, "name": "x", "why": ["name ~0.5"]}]));
        assert!(matches!(
            pick(&low, 0.8, 0.15),
            Err(NoPick::LowScore { .. })
        ));
        let close = answer(json!([
            {"selector": "a", "score": 0.9, "name": "Find", "why": ["name ~0.9"]},
            {"selector": "b", "score": 0.85, "name": "Find all", "why": ["name ~0.8"]}
        ]));
        assert!(matches!(
            pick(&close, 0.8, 0.15),
            Err(NoPick::TooClose { .. })
        ));
        let role_only =
            answer(json!([{"selector": "a", "score": 0.9, "name": "x", "why": ["role", "tag"]}]));
        assert!(pick(&role_only, 0.8, 0.15).is_err());
        assert_eq!(
            pick(&answer(json!([])), 0.8, 0.15),
            Err(NoPick::NoCandidates)
        );
    }

    #[test]
    fn never_heals_onto_a_destructive_control() {
        let a = json!({"hints": {"role": "button", "name": "Save record"}, "candidates": [
            {"selector": "role=button[name=\"Delete record\"]", "score": 0.85, "name": "Delete record", "why": ["name ~0.6", "role"]}
        ]});
        assert!(matches!(pick(&a, 0.8, 0.15), Err(NoPick::Risky { .. })));
        // the original said it too: fine
        assert_eq!(risky_rename("Delete row", "Delete record"), None);
        assert_eq!(risky_rename("Save", "Sign out"), Some("sign out"));
    }

    #[test]
    fn leaves_refs_xpath_and_frames_alone() {
        assert!(heals("#search"));
        assert!(heals("role=button[name=\"Go\"]"));
        assert!(!heals("ref=e12"));
        assert!(!heals("xpath=//div"));
        assert!(!heals("#f >> enter-frame >> #b"));
    }

    #[test]
    fn fingerprints_file_merges_without_overwriting() {
        let dir = std::env::temp_dir().join(format!("pneumatic-fp-{}", std::process::id()));
        let path = dir.join("fp.json");
        let _ = std::fs::remove_file(&path);
        let mut a = BTreeMap::new();
        a.insert("#a".to_string(), json!({"tag": "button", "name": "Old"}));
        assert_eq!(merge_fingerprints(&path, &a).unwrap(), 1);
        let mut b = BTreeMap::new();
        b.insert("#a".to_string(), json!({"tag": "button", "name": "New"}));
        b.insert("#b".to_string(), json!({"tag": "input"}));
        assert_eq!(merge_fingerprints(&path, &b).unwrap(), 1);
        let back = read_fingerprints(&path).unwrap();
        assert_eq!(back["#a"]["name"], "Old");
        assert!(back.contains_key("#b"));
        assert!(
            read_fingerprints(&dir.join("missing.json"))
                .unwrap()
                .is_empty()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn drift_line_reads_well() {
        let d = Drift {
            selector: "#go".into(),
            healed_to: "role=button[name=\"Go\"]".into(),
            kind: DriftKind::Renamed,
            score: 0.912,
            runner_up: Some(0.4),
            why: vec![],
            action: "act".into(),
            url: String::new(),
            source: "saved".into(),
            test: String::new(),
            inventory: String::new(),
            approval: Default::default(),
        };
        assert_eq!(
            d.line(),
            "drift: `#go` -> `role=button[name=\"Go\"]` (renamed, score 0.91, next 0.40)"
        );
    }

    fn pend(sel: &str, to: &str, score: f64) -> Drift {
        Drift {
            selector: sel.into(),
            healed_to: to.into(),
            kind: DriftKind::Moved,
            score,
            runner_up: Some(0.5),
            why: vec![],
            action: "click".into(),
            url: "https://app.test/chart?record=123&tab=2".into(),
            source: "saved".into(),
            test: "checkout".into(),
            inventory: String::new(),
            approval: Approval::Pending,
        }
    }

    #[test]
    fn scores_decide_until_a_person_does() {
        let h = SelfHealing::new().auto_accept(0.92);
        assert_eq!(h.approval_for("#a", "#b", 0.95), Some(Approval::Auto));
        assert_eq!(h.approval_for("#a", "#b", 0.85), Some(Approval::Pending));
        // never below min_score
        let h2 = SelfHealing::new().min_score(0.95).auto_accept(0.6);
        assert_eq!(h2.accept_from(), 0.95);

        let mut a = HealApprovals::default();
        assert_eq!(
            a.queue(&[pend("#a", "#b", 0.85), pend("#a", "#b", 0.86)]),
            1
        );
        assert_eq!(a.pending[0].seen, 2);
        assert_eq!(a.pending[0].url, "https://app.test/chart?record=*&tab=*");
        let id = a.pending[0].id.clone();
        assert_eq!(id, heal_id(&pend("#a", "#b", 0.1)));
        assert_eq!(id.len(), 8);
        let (done, unknown) = a.decide(&[id.clone(), "nope".into()], Decision::Approved);
        assert_eq!((done, unknown), (vec![id], vec!["nope".to_string()]));
        assert!(a.pending.is_empty());

        a.queue(&[pend("#c", "#d", 0.8)]);
        a.decide(&["all".into()], Decision::Rejected);
        let h = h.with_approvals(a.clone());
        assert_eq!(h.approval_for("#a", "#b", 0.7), Some(Approval::Approved));
        assert_eq!(h.approval_for("#c", "#d", 0.99), None);
        // decided heals are not queued again
        assert_eq!(a.queue(&[pend("#c", "#d", 0.8)]), 0);
        assert!(a.markdown().contains("1 approved, 1 rejected"));
    }

    #[test]
    fn approvals_file_round_trips() {
        let dir = std::env::temp_dir().join(format!("pn-approvals-{}", std::process::id()));
        let path = dir.join("heal-approvals.json");
        assert_eq!(
            HealApprovals::load(&path).unwrap(),
            HealApprovals::default()
        );
        let mut a = HealApprovals::default();
        a.queue(&[pend("#x", "#y", 0.82)]);
        a.save(&path).unwrap();
        assert_eq!(HealApprovals::load(&path).unwrap(), a);
        let pending = pend("#x", "#y", 0.82);
        assert!(pending.line().contains("needs approval: id"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
