//! The explorer's frontier: every application state an exploration has seen (page, open
//! dialog, role), the actions each state offers, and which of them were tried. It lives in a
//! file in the run folder, not in the agent's context, so a long exploration does not forget
//! where it has been and a new agent session can carry on from the same frontier.
//!
//! An exploration works one role at a time. After each action the agent observes the page:
//! a state not seen before, or new controls on a known one, is something new; an action that
//! changes nothing is not. When `stop_after` actions in a row turn up nothing new the role is
//! done. The coverage map is then feature x role x has-a-test, with what could not be
//! reached and why.
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use pneumatic::features::{Feature, PageFeatures};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Default: stop a role after this many actions in a row found nothing new.
pub const STOP_AFTER: u32 = 25;

/// Words that mark a control the explorer leaves alone: it signs out (losing the role) or
/// destroys data. The agent may still try one on purpose and record it.
const SIGNS_OUT: &[&str] = &[
    "logout", "log out", "log-out", "signout", "sign out", "sign-out", "logoff", "log off",
];
const DESTRUCTIVE: &[&str] = &[
    "delete",
    "remove",
    "purge",
    "erase",
    "revoke",
    "deactivate",
    "void",
    "pay",
    "purchase",
    "unsubscribe",
    "discharge",
];

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Frontier {
    /// actions in a row with nothing new before a role is done
    pub stop_after: u32,
    pub roles: BTreeMap<String, RoleMap>,
    pub unreachable: Vec<Unreachable>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct RoleMap {
    pub states: Vec<StateNode>,
    /// actions in a row that turned up nothing new
    pub streak: u32,
    pub tried: u32,
    pub done: bool,
    /// the state the last observation saw
    pub current: String,
    next_id: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct StateNode {
    /// `page` or `page [dialog: name]`
    pub key: String,
    pub page: String,
    pub url: String,
    pub title: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub dialog: String,
    /// the actions that lead here from the first state
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub via: Vec<String>,
    pub features: Vec<Feature>,
    pub actions: Vec<Action>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Action {
    pub id: String,
    /// open, click, choose, fill, form, row, keyboard, small-screen, offline, empty-state,
    /// error-state, grid-sort, grid-filter, grid-paging
    pub kind: String,
    /// what to act on, as a person says it
    pub target: String,
    /// a selector for it, when the page gave a stable one
    #[serde(skip_serializing_if = "String::is_empty")]
    pub selector: String,
    /// untried, tried, skipped
    pub status: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub outcome: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub note: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Unreachable {
    pub role: String,
    pub item: String,
    /// missing data, missing role, or another reason
    pub reason: String,
}

/// What the page showed besides its features.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct PageExtras {
    /// the accessible name of the open modal dialog, if any
    pub dialog: String,
    /// tables or grids on the page
    pub grids: u32,
}

/// The script that reads [`PageExtras`] from the page.
pub const EXTRAS_JS: &str = r#"(() => {
  const vis = el => { const r = el.getBoundingClientRect(); const s = getComputedStyle(el);
    return r.width > 0 && r.height > 0 && s.visibility !== 'hidden' && s.display !== 'none'; };
  const ds = [...document.querySelectorAll('dialog[open], [role=dialog], [role=alertdialog], [aria-modal=true]')].filter(vis);
  const d = ds[ds.length - 1];
  let name = '';
  if (d) {
    const by = d.getAttribute('aria-labelledby');
    const lab = by && document.getElementById(by);
    name = (d.getAttribute('aria-label') || (lab && lab.textContent) ||
      ((d.querySelector('h1,h2,h3,h4,legend,.modal-title') || {}).textContent) || 'dialog');
    name = name.replace(/\s+/g, ' ').trim().slice(0, 80);
  }
  const grids = [...document.querySelectorAll('table, [role=grid], [role=table], [role=treegrid]')].filter(vis).length;
  return { dialog: name, grids };
})()"#;

/// The result of one observation.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Observed {
    pub key: String,
    pub new_state: bool,
    pub new_actions: usize,
    pub streak: u32,
    pub stop: bool,
    pub outcome: String,
}

/// A suggested next action, with how to reach its state.
#[derive(Debug, Clone, PartialEq)]
pub struct Next {
    pub action: Action,
    pub state: String,
    pub url: String,
    pub via: Vec<String>,
    pub here: bool,
}

fn has_word(text: &str, words: &[&str]) -> bool {
    let t = text.to_lowercase();
    words.iter().any(|w| t.contains(w))
}

/// A stable selector for a feature, best first, as the recorder would choose.
pub fn selector_of(f: &Feature) -> String {
    let q = |s: &str| s.replace('"', "\\\"");
    if !f.testid.is_empty() {
        return format!("testid={}", f.testid);
    }
    if !f.name.is_empty() && !f.rows {
        return format!("role={}[name=\"{}\"]", f.role, q(&f.name));
    }
    if !f.label.is_empty() {
        return format!("label=\"{}\"", q(&f.label));
    }
    if !f.placeholder.is_empty() {
        return format!("placeholder=\"{}\"", q(&f.placeholder));
    }
    if !f.id.is_empty() {
        return format!("#{}", f.id);
    }
    if !f.name_attr.is_empty() {
        return format!("[name=\"{}\"]", q(&f.name_attr));
    }
    String::new()
}

const FIELDS: &[&str] = &[
    "textbox",
    "searchbox",
    "spinbutton",
    "combobox",
    "listbox",
    "checkbox",
    "radio",
    "switch",
    "slider",
];

/// The actions a feature offers: one per control, one per form (its fields are explored
/// together: empty, invalid, then valid values), one per control repeated on rows.
fn actions_for(features: &[Feature]) -> Vec<(String, String, String, String)> {
    // (kind, target, selector, skip reason)
    let mut out = Vec::new();
    let mut forms: BTreeSet<String> = BTreeSet::new();
    for f in features {
        let title = f.title().to_string();
        let words = format!("{} {}", title, f.to);
        let skip = if has_word(&words, SIGNS_OUT) {
            "signs out (would lose the role): try it only on purpose".to_string()
        } else if has_word(&words, DESTRUCTIVE) {
            "destroys or pays: try it only on purpose, on data made for it".to_string()
        } else {
            String::new()
        };
        let kind = match f.role.as_str() {
            "link" if !f.external.is_empty() => continue,
            "link" => "open",
            "button" | "tab" | "menuitem" => "click",
            r if FIELDS.contains(&r) => {
                if !f.form.is_empty() {
                    if forms.insert(f.form.clone()) {
                        out.push((
                            "form".into(),
                            format!(
                                "form \"{}\": submit it empty, with invalid values, then valid ones",
                                f.form
                            ),
                            String::new(),
                            String::new(),
                        ));
                    }
                    continue;
                }
                if matches!(r, "combobox" | "listbox" | "radio") {
                    "choose"
                } else {
                    "fill"
                }
            }
            _ => continue,
        };
        let (kind, target) = if f.rows {
            ("row", format!("{} on a row (try one row)", f.describe()))
        } else {
            (kind, f.describe())
        };
        out.push((kind.into(), target, selector_of(f), skip));
    }
    out
}

/// Probes made once per page (not per dialog): ways of using the page that its controls
/// don't show.
fn probes(grids: u32) -> Vec<(&'static str, &'static str)> {
    let mut p = vec![
        (
            "keyboard",
            "use the page with the keyboard only: Tab through it, open and close what it offers with Enter, Space and Escape",
        ),
        (
            "small-screen",
            "browser_emulate a phone, then check nothing is cut off or unreachable",
        ),
        (
            "offline",
            "browser_emulate offline, use the page's main action, check the message, then go back online",
        ),
        (
            "empty-state",
            "browser_route its data calls to an empty list ([] or {}), reload, check the empty message",
        ),
        (
            "error-state",
            "browser_route its data calls to a 500, reload, check the error message (no stack trace)",
        ),
    ];
    if grids > 0 {
        p.push(("grid-sort", "sort each column of the grid both ways"));
        p.push((
            "grid-filter",
            "filter the grid: a match, no match, odd characters",
        ));
        p.push((
            "grid-paging",
            "page through the grid: next, last, back to first",
        ));
    }
    p
}

impl Frontier {
    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self {
                stop_after: STOP_AFTER,
                ..Default::default()
            });
        }
        let t = std::fs::read_to_string(path).with_context(|| path.display().to_string())?;
        let mut f: Frontier = serde_json::from_str(&t)
            .with_context(|| format!("{} is not a frontier file", path.display()))?;
        if f.stop_after == 0 {
            f.stop_after = STOP_AFTER;
        }
        Ok(f)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(self)?)?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }

    /// Record what the page shows now for `role`. `after` is the action just performed (its
    /// id from [`Frontier::next`]); `error` is how it failed, `finding` anything worth noting.
    pub fn observe(
        &mut self,
        role: &str,
        page: PageFeatures,
        extras: &PageExtras,
        after: Option<&str>,
        error: Option<&str>,
        finding: Option<&str>,
    ) -> Result<Observed> {
        let stop_after = self.stop_after.max(1);
        let rm = self.roles.entry(role.to_string()).or_default();
        let key = if extras.dialog.is_empty() {
            page.path.clone()
        } else {
            format!("{} [dialog: {}]", page.path, extras.dialog)
        };
        // the action that led here, checked before anything changes
        let from = match after {
            Some(id) => {
                let Some((si, ai)) = find(rm, id) else {
                    anyhow::bail!(
                        "no action {id} for role {role}: give the id explore_frontier next returned"
                    );
                };
                Some((si, ai))
            }
            None => None,
        };
        let page_seen = rm.states.iter().any(|s| s.page == page.path);
        let mut new_state = false;
        let mut new_actions = 0;
        let idx = match rm.states.iter().position(|s| s.key == key) {
            Some(i) => {
                // controls that were not there before (a field shown after a choice)
                let known: BTreeSet<String> =
                    rm.states[i].features.iter().map(Feature::key).collect();
                let fresh: Vec<Feature> = page
                    .features
                    .iter()
                    .filter(|f| !known.contains(&f.key()))
                    .cloned()
                    .collect();
                let known_targets: BTreeSet<String> = rm.states[i]
                    .actions
                    .iter()
                    .map(|a| a.target.clone())
                    .collect();
                for (kind, target, selector, skip) in actions_for(&fresh) {
                    if known_targets.contains(&target) {
                        continue;
                    }
                    let id = new_id(&mut rm.next_id);
                    rm.states[i]
                        .actions
                        .push(action(id, kind, target, selector, skip));
                    new_actions += 1;
                }
                rm.states[i].features.extend(fresh);
                rm.states[i].url = page.url.clone();
                i
            }
            None => {
                new_state = true;
                let via = match from {
                    Some((si, ai)) => {
                        let s = &rm.states[si];
                        let mut v = s.via.clone();
                        if v.is_empty() {
                            v.push(format!("open {}", s.url));
                        }
                        v.push(s.actions[ai].target.clone());
                        v
                    }
                    None => Vec::new(),
                };
                // a dialog's state offers what the dialog added, not the page behind it
                let behind: BTreeSet<String> = if extras.dialog.is_empty() {
                    BTreeSet::new()
                } else {
                    rm.states
                        .iter()
                        .filter(|s| s.page == page.path)
                        .flat_map(|s| s.actions.iter().map(|a| a.target.clone()))
                        .collect()
                };
                // and once the page itself is a state, its controls are tried there, not
                // under a dialog that covered them
                if extras.dialog.is_empty() {
                    let mine: BTreeSet<String> = actions_for(&page.features)
                        .into_iter()
                        .map(|a| a.1)
                        .collect();
                    for s in rm.states.iter_mut().filter(|s| s.page == page.path) {
                        for a in s
                            .actions
                            .iter_mut()
                            .filter(|a| a.status == "untried" && mine.contains(&a.target))
                        {
                            a.status = "skipped".into();
                            a.note =
                                format!("the same control on {} without the dialog", page.path);
                        }
                    }
                }
                let mut actions = Vec::new();
                for (kind, target, selector, skip) in actions_for(&page.features) {
                    if behind.contains(&target) {
                        continue;
                    }
                    let id = new_id(&mut rm.next_id);
                    actions.push(action(id, kind, target, selector, skip));
                }
                if !page_seen && extras.dialog.is_empty() {
                    for (kind, target) in probes(extras.grids) {
                        let id = new_id(&mut rm.next_id);
                        actions.push(action(
                            id,
                            kind.into(),
                            target.into(),
                            String::new(),
                            String::new(),
                        ));
                    }
                }
                new_actions = actions.len();
                rm.states.push(StateNode {
                    key: key.clone(),
                    page: page.path.clone(),
                    url: page.url.clone(),
                    title: page.title.clone(),
                    dialog: extras.dialog.clone(),
                    via,
                    features: page.features.clone(),
                    actions,
                });
                rm.states.len() - 1
            }
        };
        let mut outcome = String::new();
        if let Some((si, ai)) = from {
            outcome = if let Some(e) = error {
                format!("error: {e}")
            } else if new_state {
                format!("new state {key}")
            } else if new_actions > 0 {
                format!("{new_actions} new control(s) on {key}")
            } else {
                format!("nothing new ({key})")
            };
            if let Some(f) = finding {
                outcome.push_str(&format!("; finding: {f}"));
            }
            let a = &mut rm.states[si].actions[ai];
            a.status = "tried".into();
            a.outcome = outcome.clone();
            rm.tried += 1;
            let nothing = error.is_none() && finding.is_none() && !new_state && new_actions == 0;
            rm.streak = if nothing { rm.streak + 1 } else { 0 };
        }
        rm.current = rm.states[idx].key.clone();
        if rm.streak >= stop_after {
            rm.done = true;
        }
        Ok(Observed {
            key,
            new_state,
            new_actions,
            streak: rm.streak,
            stop: rm.done,
            outcome,
        })
    }

    /// Up to `count` untried actions for `role`: the current state's first, then the other
    /// states in the order they were found.
    pub fn next(&self, role: &str, count: usize) -> Vec<Next> {
        let Some(rm) = self.roles.get(role) else {
            return Vec::new();
        };
        let mut order: Vec<&StateNode> = rm.states.iter().filter(|s| s.key == rm.current).collect();
        order.extend(rm.states.iter().filter(|s| s.key != rm.current));
        let mut out = Vec::new();
        for s in order {
            for a in s.actions.iter().filter(|a| a.status == "untried") {
                if out.len() >= count {
                    return out;
                }
                out.push(Next {
                    action: a.clone(),
                    state: s.key.clone(),
                    url: s.url.clone(),
                    via: s.via.clone(),
                    here: s.key == rm.current,
                });
            }
        }
        out
    }

    pub fn skip(&mut self, role: &str, id: &str, reason: &str) -> Result<()> {
        let rm = self
            .roles
            .get_mut(role)
            .with_context(|| format!("no role {role} in this exploration"))?;
        let (si, ai) = find(rm, id).with_context(|| format!("no action {id} for role {role}"))?;
        let a = &mut rm.states[si].actions[ai];
        a.status = "skipped".into();
        a.note = reason.to_string();
        Ok(())
    }

    pub fn unreachable(&mut self, role: &str, item: &str, reason: &str) {
        if let Some(u) = self
            .unreachable
            .iter_mut()
            .find(|u| u.role == role && u.item == item)
        {
            u.reason = reason.to_string();
            return;
        }
        self.unreachable.push(Unreachable {
            role: role.into(),
            item: item.into(),
            reason: reason.into(),
        });
    }

    /// One line per role: states, actions tried and left, the streak, done or not.
    pub fn status(&self) -> String {
        if self.roles.is_empty() {
            return "Nothing explored yet: open the first page, then explore_frontier observe."
                .into();
        }
        let mut s = String::new();
        for (role, rm) in &self.roles {
            let all: Vec<&Action> = rm.states.iter().flat_map(|s| &s.actions).collect();
            let left = all.iter().filter(|a| a.status == "untried").count();
            let skipped = all.iter().filter(|a| a.status == "skipped").count();
            s.push_str(&format!(
                "- {role}: {} states, {} actions tried, {left} untried, {skipped} skipped; {} in a row with nothing new (stops at {}){}\n",
                rm.states.len(),
                rm.tried,
                rm.streak,
                self.stop_after,
                if rm.done {
                    ": DONE"
                } else if left == 0 {
                    ": nothing left to try"
                } else {
                    ""
                }
            ));
        }
        if !self.unreachable.is_empty() {
            s.push_str(&format!(
                "- could not reach: {} item(s)\n",
                self.unreachable.len()
            ));
        }
        s
    }
}

fn new_id(n: &mut u32) -> String {
    *n += 1;
    format!("a{n}")
}

fn action(id: String, kind: String, target: String, selector: String, skip: String) -> Action {
    let skipped = !skip.is_empty();
    Action {
        id,
        kind,
        target,
        selector,
        status: if skipped { "skipped" } else { "untried" }.into(),
        outcome: String::new(),
        note: skip,
    }
}

fn find(rm: &RoleMap, id: &str) -> Option<(usize, usize)> {
    rm.states
        .iter()
        .enumerate()
        .find_map(|(si, s)| s.actions.iter().position(|a| a.id == id).map(|ai| (si, ai)))
}

// ---------- coverage ----------

/// A test's recorded elements: the fingerprints in a `.locators.json` file.
pub struct TestPrints {
    pub test: String,
    pub prints: Vec<Value>,
}

/// Every `*.locators.json` under `dirs` (not in target/, .git/ or node_modules/).
pub fn load_test_prints(dirs: &[PathBuf]) -> Vec<TestPrints> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for d in dirs {
        walk(d, 0, &mut |p: &Path| {
            let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
                return;
            };
            let Some(test) = name.strip_suffix(".locators.json") else {
                return;
            };
            let canon = std::fs::canonicalize(p).unwrap_or(p.to_path_buf());
            if !seen.insert(canon) {
                return;
            }
            let Ok(t) = std::fs::read_to_string(p) else {
                return;
            };
            let Ok(Value::Object(m)) = serde_json::from_str::<Value>(&t) else {
                return;
            };
            out.push(TestPrints {
                test: test.to_string(),
                prints: m.into_iter().map(|(_, v)| v).collect(),
            });
        });
    }
    out
}

fn walk(dir: &Path, depth: usize, f: &mut dyn FnMut(&Path)) {
    if depth > 6 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            let n = e.file_name();
            let n = n.to_string_lossy();
            if matches!(n.as_ref(), "target" | ".git" | "node_modules") {
                continue;
            }
            walk(&p, depth + 1, f);
        } else {
            f(&p);
        }
    }
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct CoverageRow {
    pub page: String,
    pub feature: String,
    /// role -> seen by it
    pub roles: BTreeMap<String, bool>,
    /// tests whose recorded elements match it
    pub tests: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Coverage {
    pub roles: Vec<String>,
    pub rows: Vec<CoverageRow>,
    pub unreachable: Vec<Unreachable>,
    pub untried: BTreeMap<String, usize>,
    pub skipped: Vec<(String, String, String)>,
}

/// The coverage map: each control seen, by page, with the roles that saw it and the tests
/// that use it.
pub fn coverage(f: &Frontier, tests: &[TestPrints]) -> Coverage {
    let roles: Vec<String> = f.roles.keys().cloned().collect();
    let mut rows: BTreeMap<(String, String), CoverageRow> = BTreeMap::new();
    let mut untried = BTreeMap::new();
    let mut skipped = Vec::new();
    // a control seen on the page itself belongs to the page, not to a dialog over it
    let on_page: BTreeSet<(String, String)> = f
        .roles
        .values()
        .flat_map(|rm| rm.states.iter().filter(|s| s.dialog.is_empty()))
        .flat_map(|s| s.features.iter().map(|ft| (s.page.clone(), ft.key())))
        .collect();
    for (role, rm) in &f.roles {
        let mut left = 0;
        for s in &rm.states {
            for a in &s.actions {
                if a.status == "untried" {
                    left += 1;
                }
                if a.status == "skipped" {
                    skipped.push((role.clone(), a.target.clone(), a.note.clone()));
                }
            }
            for feat in &s.features {
                if matches!(feat.role.as_str(), "heading" | "form" | "dialog") {
                    continue;
                }
                let page = if s.dialog.is_empty() || on_page.contains(&(s.page.clone(), feat.key()))
                {
                    s.page.clone()
                } else {
                    format!("{} [dialog: {}]", s.page, s.dialog)
                };
                let row = rows
                    .entry((page.clone(), feat.key()))
                    .or_insert_with(|| CoverageRow {
                        page,
                        feature: feat.describe(),
                        roles: roles.iter().map(|r| (r.clone(), false)).collect(),
                        tests: tests
                            .iter()
                            .filter(|t| t.prints.iter().any(|p| feat.matches_fingerprint(p)))
                            .map(|t| t.test.clone())
                            .collect(),
                    });
                row.roles.insert(role.clone(), true);
            }
        }
        untried.insert(role.clone(), left);
    }
    Coverage {
        roles,
        rows: rows.into_values().collect(),
        unreachable: f.unreachable.clone(),
        untried,
        skipped,
    }
}

impl Coverage {
    pub fn tested(&self) -> usize {
        self.rows.iter().filter(|r| !r.tests.is_empty()).count()
    }

    pub fn to_markdown(&self) -> String {
        let mut md = String::from("# Exploration coverage\n\n");
        md.push_str(&format!(
            "{} controls seen, {} with a test, {} without.\n\n",
            self.rows.len(),
            self.tested(),
            self.rows.len() - self.tested()
        ));
        md.push_str("| page | control |");
        for r in &self.roles {
            md.push_str(&format!(" {r} |"));
        }
        md.push_str(" test |\n|---|---|");
        for _ in &self.roles {
            md.push_str("---|");
        }
        md.push_str("---|\n");
        for row in &self.rows {
            md.push_str(&format!(
                "| `{}` | {} |",
                row.page,
                row.feature.replace('|', "\\|")
            ));
            for r in &self.roles {
                md.push_str(if row.roles.get(r) == Some(&true) {
                    " seen |"
                } else {
                    " - |"
                });
            }
            md.push_str(&if row.tests.is_empty() {
                " **none** |\n".to_string()
            } else {
                format!(" {} |\n", row.tests.join(", "))
            });
        }
        md.push_str("\n## Could not reach\n\n");
        if self.unreachable.is_empty() {
            md.push_str("Nothing recorded.\n");
        } else {
            for u in &self.unreachable {
                md.push_str(&format!("- **{}** ({}): {}\n", u.item, u.role, u.reason));
            }
        }
        md.push_str("\n## Left untried\n\n");
        for (r, n) in &self.untried {
            md.push_str(&format!("- {r}: {n} action(s)\n"));
        }
        if !self.skipped.is_empty() {
            md.push_str("\n## Skipped on purpose\n\n");
            for (r, t, why) in &self.skipped {
                md.push_str(&format!("- {t} ({r}): {why}\n"));
            }
        }
        md
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn feat(role: &str, name: &str) -> Feature {
        Feature {
            role: role.into(),
            name: name.into(),
            ..Default::default()
        }
    }

    fn page(path: &str, features: Vec<Feature>) -> PageFeatures {
        PageFeatures {
            path: path.into(),
            url: format!("http://app.test{path}"),
            title: "t".into(),
            features,
            ..Default::default()
        }
    }

    fn no_extras() -> PageExtras {
        PageExtras::default()
    }

    #[test]
    fn a_new_page_offers_its_controls_and_probes() {
        let mut f = Frontier::load(Path::new("no-such-file.json")).unwrap();
        let mut name = feat("textbox", "");
        name.label = "Name".into();
        name.form = "New patient".into();
        let mut dob = feat("textbox", "");
        dob.label = "Date of birth".into();
        dob.form = "New patient".into();
        let o = f
            .observe(
                "nurse",
                page(
                    "/patients",
                    vec![
                        feat("heading", "Patients"),
                        feat("button", "Search"),
                        feat("button", "Sign out"),
                        name,
                        dob,
                    ],
                ),
                &PageExtras {
                    dialog: String::new(),
                    grids: 1,
                },
                None,
                None,
                None,
            )
            .unwrap();
        assert!(o.new_state);
        let rm = &f.roles["nurse"];
        let kinds: Vec<&str> = rm.states[0]
            .actions
            .iter()
            .map(|a| a.kind.as_str())
            .collect();
        // one action for the form, not one per field; the sign-out button is skipped
        assert_eq!(kinds.iter().filter(|k| **k == "form").count(), 1);
        assert!(kinds.contains(&"grid-sort") && kinds.contains(&"offline"));
        let out = rm.states[0]
            .actions
            .iter()
            .find(|a| a.target.contains("Sign out"))
            .unwrap();
        assert_eq!(out.status, "skipped");
        assert_eq!(
            rm.states[0].actions[0].selector,
            "role=button[name=\"Search\"]"
        );
    }

    #[test]
    fn stops_after_n_actions_with_nothing_new() {
        let mut f = Frontier {
            stop_after: 2,
            ..Default::default()
        };
        let p = || {
            page(
                "/home",
                vec![
                    feat("button", "A"),
                    feat("button", "B"),
                    feat("button", "C"),
                ],
            )
        };
        f.observe("clerk", p(), &no_extras(), None, None, None)
            .unwrap();
        let n = f.next("clerk", 3);
        assert_eq!(n.len(), 3);
        assert!(n[0].here);
        let o = f
            .observe(
                "clerk",
                p(),
                &no_extras(),
                Some(&n[0].action.id),
                None,
                None,
            )
            .unwrap();
        assert_eq!((o.streak, o.stop), (1, false));
        assert!(o.outcome.starts_with("nothing new"));
        // a finding resets the streak
        let o = f
            .observe(
                "clerk",
                p(),
                &no_extras(),
                Some(&n[1].action.id),
                None,
                Some("console error"),
            )
            .unwrap();
        assert_eq!(o.streak, 0);
        let o = f
            .observe(
                "clerk",
                p(),
                &no_extras(),
                Some(&n[2].action.id),
                None,
                None,
            )
            .unwrap();
        assert_eq!(o.streak, 1);
        let next = f.next("clerk", 1);
        let o = f
            .observe(
                "clerk",
                p(),
                &no_extras(),
                Some(&next[0].action.id),
                None,
                None,
            )
            .unwrap();
        assert!(o.stop && f.roles["clerk"].done);
        assert!(
            f.observe("clerk", p(), &no_extras(), Some("a999"), None, None)
                .is_err()
        );
    }

    #[test]
    fn dialogs_are_states_reached_through_an_action() {
        let mut f = Frontier::default();
        f.observe(
            "nurse",
            page("/home", vec![feat("button", "New")]),
            &no_extras(),
            None,
            None,
            None,
        )
        .unwrap();
        let id = f.next("nurse", 1)[0].action.id.clone();
        let o = f
            .observe(
                "nurse",
                page("/home", vec![feat("button", "New"), feat("button", "Save")]),
                &PageExtras {
                    dialog: "New order".into(),
                    grids: 0,
                },
                Some(&id),
                None,
                None,
            )
            .unwrap();
        assert!(o.new_state);
        assert_eq!(o.key, "/home [dialog: New order]");
        let rm = &f.roles["nurse"];
        assert_eq!(
            rm.states[1].via,
            vec!["open http://app.test/home", "button \"New\""]
        );
        // a dialog gets no page probes again, and not the page's own controls
        assert!(rm.states[1].actions.iter().all(|a| a.kind == "click"));
        let targets: Vec<&str> = rm.states[1]
            .actions
            .iter()
            .map(|a| a.target.as_str())
            .collect();
        assert_eq!(targets, vec!["button \"Save\""]);
        // the next actions start in the dialog
        assert_eq!(f.next("nurse", 1)[0].state, "/home [dialog: New order]");
    }

    #[test]
    fn a_page_first_seen_under_a_dialog_takes_its_controls_back() {
        let mut f = Frontier::default();
        let cookies = PageExtras {
            dialog: "Cookies".into(),
            grids: 0,
        };
        f.observe(
            "a",
            page(
                "/m",
                vec![feat("button", "Order"), feat("button", "Accept")],
            ),
            &cookies,
            None,
            None,
            None,
        )
        .unwrap();
        let accept = f.next("a", 5)[1].action.id.clone();
        f.observe(
            "a",
            page("/m", vec![feat("button", "Order")]),
            &no_extras(),
            Some(&accept),
            None,
            None,
        )
        .unwrap();
        let rm = &f.roles["a"];
        let order_under_dialog = rm.states[0]
            .actions
            .iter()
            .find(|a| a.target.contains("Order"))
            .unwrap();
        assert_eq!(order_under_dialog.status, "skipped");
        assert!(
            rm.states[1]
                .actions
                .iter()
                .any(|a| a.target.contains("Order") && a.status == "untried")
        );
    }

    #[test]
    fn new_controls_on_a_known_state_count_as_new() {
        let mut f = Frontier::default();
        f.observe(
            "a",
            page("/x", vec![feat("button", "One")]),
            &no_extras(),
            None,
            None,
            None,
        )
        .unwrap();
        let id = f.next("a", 1)[0].action.id.clone();
        let o = f
            .observe(
                "a",
                page(
                    "/x",
                    vec![feat("button", "One"), feat("checkbox", "Urgent")],
                ),
                &no_extras(),
                Some(&id),
                None,
                None,
            )
            .unwrap();
        assert_eq!((o.new_state, o.new_actions, o.streak), (false, 1, 0));
    }

    #[test]
    fn coverage_marks_roles_tests_and_what_was_unreachable() {
        let mut f = Frontier::default();
        f.observe(
            "nurse",
            page("/p", vec![feat("button", "Save"), feat("button", "Print")]),
            &no_extras(),
            None,
            None,
            None,
        )
        .unwrap();
        f.observe(
            "clerk",
            page("/p", vec![feat("button", "Save")]),
            &no_extras(),
            None,
            None,
            None,
        )
        .unwrap();
        f.unreachable("clerk", "/reports", "role has no link to it");
        let tests = vec![TestPrints {
            test: "save_works".into(),
            prints: vec![json!({"role": "button", "name": "Save"})],
        }];
        let c = coverage(&f, &tests);
        assert_eq!(c.rows.len(), 2);
        let save = c.rows.iter().find(|r| r.feature.contains("Save")).unwrap();
        assert_eq!(save.tests, vec!["save_works"]);
        assert!(save.roles["clerk"]);
        let print = c.rows.iter().find(|r| r.feature.contains("Print")).unwrap();
        assert!(!print.roles["clerk"]);
        assert_eq!(c.tested(), 1);
        // the page's controls seen again under a dialog are one row
        f.observe(
            "nurse",
            page("/p", vec![feat("button", "Save"), feat("button", "Close")]),
            &PageExtras {
                dialog: "Print".into(),
                grids: 0,
            },
            None,
            None,
            None,
        )
        .unwrap();
        let c = coverage(&f, &tests);
        assert_eq!(c.rows.len(), 3);
        assert!(
            c.rows
                .iter()
                .any(|r| r.page == "/p [dialog: Print]" && r.feature.contains("Close"))
        );
        let md = c.to_markdown();
        assert!(md.contains("**none**") && md.contains("role has no link to it"));
    }

    #[test]
    fn saves_and_loads() {
        let dir = std::env::temp_dir().join(format!("pneumatic-frontier-{}", std::process::id()));
        let path = dir.join("frontier.json");
        let mut f = Frontier::default();
        f.observe(
            "a",
            page("/x", vec![feat("button", "One")]),
            &no_extras(),
            None,
            None,
            None,
        )
        .unwrap();
        f.save(&path).unwrap();
        let g = Frontier::load(&path).unwrap();
        assert_eq!(g.roles["a"].states.len(), 1);
        assert_eq!(g.stop_after, STOP_AFTER);
        // ids keep counting after a reload
        let mut g = g;
        g.observe(
            "a",
            page("/y", vec![feat("button", "Two")]),
            &no_extras(),
            None,
            None,
            None,
        )
        .unwrap();
        let ids: BTreeSet<String> = g.roles["a"]
            .states
            .iter()
            .flat_map(|s| s.actions.iter().map(|a| a.id.clone()))
            .collect();
        assert_eq!(
            ids.len(),
            g.roles["a"]
                .states
                .iter()
                .map(|s| s.actions.len())
                .sum::<usize>()
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
