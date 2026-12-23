//! Feature inventory: what an application offers (pages, buttons, links, fields, tabs, menu
//! items, forms, headings, and the links that make flows between pages), saved as a baseline
//! when a version ships and compared with the next version.
//!
//! A failed test says a step broke. The inventory says what the application no longer has:
//!
//! - **missing**: a feature of the baseline that v2 does not have (not renamed, not moved),
//!   a whole page gone, or a link between pages gone (a flow);
//! - **renamed**: the same control under a new name (same test id, id or field name, or the
//!   one clear lookalike of the same kind in the same form);
//! - **moved**: the same control, now on another page;
//! - **new**: something v2 has that the baseline did not, so it gets a test.
//!
//! The healer ([`crate::selfheal`]) and the redesign report ([`crate::baseline`]) read this
//! first: an element whose feature is **missing** in v2 is never healed onto a lookalike,
//! because a missing feature is a finding for a person, not a locator to fix.
//!
//! Capture is read-only: [`capture`] reads the open page; [`crawl`] follows same-origin links
//! (never one that signs out, deletes or submits), and a test runner can add every page its
//! tests visit. Feature names are masked for personal data before they are saved, and values
//! are never read. Controls repeated on every row of a table or list (an Edit link) are one
//! feature; one-off row text (a record's name) is data and is left out.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::sensitive::Scanner;
use crate::tab::Tab;

/// One control or landmark on a page.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Feature {
    pub role: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub testid: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub name_attr: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub label: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub placeholder: String,
    #[serde(rename = "type", skip_serializing_if = "String::is_empty")]
    pub kind: String,
    #[serde(skip_serializing_if = "is_false")]
    pub required: bool,
    #[serde(skip_serializing_if = "is_zero")]
    pub level: u8,
    /// same-origin link target, as a page key (`/records/:id`)
    #[serde(skip_serializing_if = "String::is_empty")]
    pub to: String,
    /// host of a link to another site
    #[serde(skip_serializing_if = "String::is_empty")]
    pub external: String,
    /// the form it belongs to
    #[serde(skip_serializing_if = "String::is_empty")]
    pub form: String,
    /// repeated on rows of a table or list
    #[serde(skip_serializing_if = "is_false")]
    pub rows: bool,
}

fn is_false(b: &bool) -> bool {
    !*b
}
fn is_zero(n: &u8) -> bool {
    *n == 0
}

impl Feature {
    /// What a person calls it: its name, else label, placeholder, test id, id or field name.
    pub fn title(&self) -> &str {
        [
            &self.name,
            &self.label,
            &self.placeholder,
            &self.testid,
            &self.id,
            &self.name_attr,
        ]
        .into_iter()
        .find(|s| !s.is_empty())
        .map(String::as_str)
        .unwrap_or("")
    }

    /// Identity within a page: role and normalised title (and the form, for fields).
    pub fn key(&self) -> String {
        format!("{}|{}|{}", self.role, norm(self.title()), norm(&self.form))
    }

    /// `button "Search"`, `textbox "Record number" in form "Search records"`
    pub fn describe(&self) -> String {
        let mut s = format!("{} \"{}\"", self.role, self.title());
        if !self.form.is_empty() {
            s.push_str(&format!(" in form \"{}\"", self.form));
        }
        if self.rows {
            s.push_str(" (on each row)");
        }
        if !self.to.is_empty() {
            s.push_str(&format!(" -> {}", self.to));
        }
        s
    }

    fn mask(&mut self, sc: &Scanner) {
        for s in [
            &mut self.name,
            &mut self.label,
            &mut self.placeholder,
            &mut self.form,
        ] {
            *s = sc.mask_text(s);
        }
    }

    /// Whether `fp` (a fingerprint, or the hints a heal read from a selector) describes this
    /// feature.
    pub fn matches_fingerprint(&self, fp: &Value) -> bool {
        let s = |k: &str| fp.get(k).and_then(Value::as_str).unwrap_or("");
        let role_ok = s("role").is_empty() || same_family(s("role"), &self.role);
        if !s("testid").is_empty() && s("testid") == self.testid {
            return true;
        }
        if !s("id").is_empty() && s("id") == self.id {
            return role_ok;
        }
        if !s("nameAttr").is_empty() && s("nameAttr") == self.name_attr {
            return role_ok;
        }
        let mine: BTreeSet<String> = [&self.name, &self.label, &self.placeholder]
            .into_iter()
            .filter(|v| !v.is_empty())
            .map(|v| norm(v))
            .collect();
        role_ok
            && ["name", "label", "text", "placeholder"]
                .iter()
                .any(|k| !s(k).is_empty() && mine.contains(&norm(s(k))))
    }
}

/// The features of one page.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PageFeatures {
    /// the page key: path with ids replaced by `:id`
    pub path: String,
    pub url: String,
    pub title: String,
    pub features: Vec<Feature>,
    #[serde(skip_serializing_if = "is_false")]
    pub truncated: bool,
}

impl PageFeatures {
    fn add(&mut self, other: PageFeatures) {
        let have: BTreeSet<String> = self.features.iter().map(Feature::key).collect();
        for f in other.features {
            if !have.contains(&f.key()) {
                self.features.push(f);
            }
        }
        if self.title.is_empty() {
            self.title = other.title;
        }
        self.truncated |= other.truncated;
    }
}

/// An application's features, page by page: the baseline of a version.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FeatureMap {
    /// which version or build this is (`v1`, a build number...)
    pub label: String,
    pub pages: BTreeMap<String, PageFeatures>,
    pub masked: bool,
}

impl FeatureMap {
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            ..Default::default()
        }
    }

    /// Add a page (merged with what is already known about it).
    pub fn add_page(&mut self, mut page: PageFeatures) {
        if self.masked {
            mask_page(&mut page, Scanner::default_ref());
        }
        match self.pages.get_mut(&page.path) {
            Some(p) => p.add(page),
            None => {
                self.pages.insert(page.path.clone(), page);
            }
        }
    }

    /// Add every page of `other` (for example the pages a test run visited).
    pub fn merge(&mut self, other: FeatureMap) {
        for (_, p) in other.pages {
            self.add_page(p);
        }
    }

    pub fn feature_count(&self) -> usize {
        self.pages.values().map(|p| p.features.len()).sum()
    }

    /// Mask personal data in names, labels and titles (on by default when saving).
    pub fn mask(&mut self, sc: &Scanner) {
        for p in self.pages.values_mut() {
            mask_page(p, sc);
        }
        self.masked = true;
    }

    /// Save masked, atomically.
    pub fn save(&self, path: &Path) -> Result<()> {
        let mut m = self.clone();
        if !m.masked {
            m.mask(Scanner::default_ref());
        }
        if let Some(dir) = path.parent()
            && !dir.as_os_str().is_empty()
        {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(&m)?)?;
        std::fs::rename(&tmp, path).with_context(|| path.display().to_string())?;
        Ok(())
    }

    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path).with_context(|| path.display().to_string())?;
        serde_json::from_str(&text)
            .with_context(|| format!("{}: not a feature map", path.display()))
    }

    /// The page and feature a fingerprint describes, if the baseline has it. With `page`, that
    /// page is searched first.
    pub fn find(&self, fp: &Value, page: Option<&str>) -> Option<(&str, &Feature)> {
        let first = page.and_then(|p| self.pages.get(p));
        first.into_iter().chain(self.pages.values()).find_map(|p| {
            p.features
                .iter()
                .find(|f| f.matches_fingerprint(fp))
                .map(|f| (p.path.as_str(), f))
        })
    }
}

fn mask_page(p: &mut PageFeatures, sc: &Scanner) {
    p.title = sc.mask_text(&p.title);
    for f in &mut p.features {
        f.mask(sc);
    }
}

/// A feature and the page it is on.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FeatureRef {
    pub page: String,
    pub feature: Feature,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Renamed {
    pub page: String,
    pub before: Feature,
    pub after: Feature,
    /// what tied them together (`same test id`, `only lookalike in the form (0.67)`)
    pub why: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Moved {
    pub from: String,
    pub to: String,
    pub feature: Feature,
}

/// What changed between a baseline and the current version.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FeatureDiff {
    pub baseline: String,
    pub current: String,
    /// baseline features that are gone (not renamed, not moved)
    pub missing: Vec<FeatureRef>,
    /// features the baseline did not have: they need tests
    pub added: Vec<FeatureRef>,
    pub renamed: Vec<Renamed>,
    pub moved: Vec<Moved>,
    /// baseline pages the current version does not have
    pub pages_missing: Vec<String>,
    pub pages_added: Vec<String>,
    /// links between pages that are gone: `/home -> /reports ("Reports")`
    pub flows_missing: Vec<String>,
}

/// What the inventory says about one element a test wanted.
#[derive(Debug, Clone, PartialEq)]
#[allow(clippy::large_enum_variant)] // short-lived, one per heal check
pub enum Verdict {
    /// the baseline does not know it (or there is no baseline for the page)
    Unknown,
    /// it is still there under the same name
    Present,
    /// renamed: a heal to the new name is expected
    Renamed(Renamed),
    /// it is on another page now: a flow change, not a locator to fix
    Moved(Moved),
    /// gone: a missing feature, never healed
    Missing(FeatureRef),
}

impl FeatureDiff {
    pub fn is_empty(&self) -> bool {
        self.missing.is_empty()
            && self.added.is_empty()
            && self.renamed.is_empty()
            && self.moved.is_empty()
            && self.pages_missing.is_empty()
            && self.pages_added.is_empty()
            && self.flows_missing.is_empty()
    }

    /// Whether anything the baseline had is gone (pages, features or flows).
    pub fn has_missing(&self) -> bool {
        !self.missing.is_empty() || !self.pages_missing.is_empty() || !self.flows_missing.is_empty()
    }

    /// What this diff says about the element `fp` describes (on `page`, when known).
    pub fn verdict(&self, fp: &Value, page: Option<&str>) -> Verdict {
        let on = |p: &str| page.is_none_or(|want| want == p);
        if let Some(m) = self
            .missing
            .iter()
            .find(|m| on(&m.page) && m.feature.matches_fingerprint(fp))
        {
            return Verdict::Missing(m.clone());
        }
        if let Some(m) = self
            .moved
            .iter()
            .find(|m| on(&m.from) && m.feature.matches_fingerprint(fp))
        {
            return Verdict::Moved(m.clone());
        }
        if let Some(r) = self
            .renamed
            .iter()
            .find(|r| on(&r.page) && r.before.matches_fingerprint(fp))
        {
            return Verdict::Renamed(r.clone());
        }
        Verdict::Unknown
    }

    /// The report for a person: missing first.
    pub fn to_markdown(&self) -> String {
        let mut s = format!(
            "# Feature inventory: {} -> {}\n\n",
            if self.baseline.is_empty() {
                "baseline"
            } else {
                &self.baseline
            },
            if self.current.is_empty() {
                "current"
            } else {
                &self.current
            }
        );
        if self.is_empty() {
            s.push_str("No differences: every baseline feature is still there, and nothing new.\n");
            return s;
        }
        let missing = self.missing.len() + self.pages_missing.len() + self.flows_missing.len();
        s.push_str(&format!(
            "{missing} missing, {} renamed, {} moved, {} new ({} new pages).\n\n",
            self.renamed.len(),
            self.moved.len(),
            self.added.len(),
            self.pages_added.len()
        ));
        if missing > 0 {
            s.push_str("## Missing (check with the team: removed on purpose, or a bug?)\n\n");
            for p in &self.pages_missing {
                s.push_str(&format!("- page `{p}` is gone\n"));
            }
            for f in &self.flows_missing {
                s.push_str(&format!("- link gone: {f}\n"));
            }
            for m in &self.missing {
                s.push_str(&format!("- `{}`: {}\n", m.page, m.feature.describe()));
            }
            s.push('\n');
        }
        if !self.moved.is_empty() {
            s.push_str("## Moved to another page (the flow changed: update the test steps)\n\n");
            for m in &self.moved {
                s.push_str(&format!(
                    "- {}: `{}` -> `{}`\n",
                    m.feature.describe(),
                    m.from,
                    m.to
                ));
            }
            s.push('\n');
        }
        if !self.renamed.is_empty() {
            s.push_str("## Renamed (locators can be updated)\n\n");
            for r in &self.renamed {
                s.push_str(&format!(
                    "- `{}`: {} -> {} ({})\n",
                    r.page,
                    r.before.describe(),
                    r.after.describe(),
                    r.why
                ));
            }
            s.push('\n');
        }
        if !self.added.is_empty() || !self.pages_added.is_empty() {
            s.push_str("## New (needs tests)\n\n");
            for p in &self.pages_added {
                s.push_str(&format!("- new page `{p}`\n"));
            }
            for a in &self.added {
                s.push_str(&format!("- `{}`: {}\n", a.page, a.feature.describe()));
            }
        }
        s
    }
}

/// Lowercase, single spaces, no punctuation at the ends.
pub fn norm(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_lowercase()
}

const FAMILIES: &[&[&str]] = &[
    &["button", "link", "menuitem", "tab"],
    &["textbox", "searchbox", "combobox", "spinbutton"],
    &["checkbox", "radio", "switch"],
];

fn same_family(a: &str, b: &str) -> bool {
    a == b || FAMILIES.iter().any(|f| f.contains(&a) && f.contains(&b))
}

/// 0..1: how alike two names are (same as the page helpers' measure).
pub fn similarity(a: &str, b: &str) -> f64 {
    let (a, b) = (norm(a), norm(b));
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    if a == b {
        return 1.0;
    }
    let mut best: f64 = 0.0;
    if a.contains(&b) || b.contains(&a) {
        let (x, y) = (a.chars().count() as f64, b.chars().count() as f64);
        best = 0.6 + 0.4 * x.min(y) / x.max(y);
    }
    let words = |s: &str| -> BTreeSet<String> {
        s.split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .map(String::from)
            .collect()
    };
    let (ta, tb) = (words(&a), words(&b));
    let inter = ta.intersection(&tb).count() as f64;
    let union = (ta.len() + tb.len()) as f64 - inter;
    if union > 0.0 {
        best = best.max(0.9 * inter / union);
    }
    best
}

/// Pair up features of one page that were renamed; returns (renames, still missing, still new).
fn pair_renames(
    page: &str,
    missing: Vec<Feature>,
    added: Vec<Feature>,
) -> (Vec<Renamed>, Vec<Feature>, Vec<Feature>) {
    let mut renamed = Vec::new();
    let mut added: Vec<Option<Feature>> = added.into_iter().map(Some).collect();
    let mut left = Vec::new();
    // 1: a stable attribute still matches
    'outer: for m in missing {
        for slot in added.iter_mut() {
            let Some(a) = slot else { continue };
            if !same_family(&m.role, &a.role) {
                continue;
            }
            let why = if !m.testid.is_empty() && m.testid == a.testid {
                "same test id"
            } else if !m.id.is_empty() && m.id == a.id {
                "same id"
            } else if !m.name_attr.is_empty() && m.name_attr == a.name_attr && m.form == a.form {
                "same field name"
            } else {
                continue;
            };
            renamed.push(Renamed {
                page: page.to_string(),
                before: m,
                after: slot.take().expect("checked above"),
                why: why.into(),
            });
            continue 'outer;
        }
        left.push(m);
    }
    // 2: the one clear lookalike of the same role in the same form (both ways best)
    let mut still = Vec::new();
    for m in left {
        let score = |a: &Feature| {
            if a.role != m.role || a.form != m.form || a.rows != m.rows {
                0.0
            } else {
                similarity(m.title(), a.title())
            }
        };
        let mut ranked: Vec<(usize, f64)> = added
            .iter()
            .enumerate()
            .filter_map(|(i, a)| a.as_ref().map(|a| (i, score(a))))
            .filter(|(_, s)| *s >= 0.5)
            .collect();
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
        let clear = match ranked.as_slice() {
            [(i, s)] => Some((*i, *s)),
            [(i, s), (_, n), ..] if s - n >= 0.15 => Some((*i, *s)),
            _ => None,
        };
        match clear {
            Some((i, s)) => renamed.push(Renamed {
                page: page.to_string(),
                before: m,
                after: added[i].take().expect("ranked from Some"),
                why: format!("only lookalike in the same place ({s:.2})"),
            }),
            None => still.push(m),
        }
    }
    (renamed, still, added.into_iter().flatten().collect())
}

/// Compare a baseline with the current version. Pages are matched by key.
pub fn diff(baseline: &FeatureMap, current: &FeatureMap) -> FeatureDiff {
    let mut d = FeatureDiff {
        baseline: baseline.label.clone(),
        current: current.label.clone(),
        ..Default::default()
    };
    let mut missing: Vec<FeatureRef> = Vec::new();
    let mut added: Vec<FeatureRef> = Vec::new();
    for (path, bp) in &baseline.pages {
        let Some(cp) = current.pages.get(path) else {
            d.pages_missing.push(path.clone());
            missing.extend(bp.features.iter().map(|f| FeatureRef {
                page: path.clone(),
                feature: f.clone(),
            }));
            continue;
        };
        let pd = diff_page(bp, cp);
        d.renamed.extend(pd.renamed);
        missing.extend(pd.missing);
        added.extend(pd.added);
    }
    for (path, cp) in &current.pages {
        if !baseline.pages.contains_key(path) {
            d.pages_added.push(path.clone());
            added.extend(cp.features.iter().map(|f| FeatureRef {
                page: path.clone(),
                feature: f.clone(),
            }));
        }
    }
    // moved: gone from one page, the same feature appears on another
    let mut added_left: Vec<Option<FeatureRef>> = added.into_iter().map(Some).collect();
    for m in missing {
        let found = added_left.iter_mut().find(|a| {
            a.as_ref().is_some_and(|a| {
                a.page != m.page
                    && a.feature.key() == m.feature.key()
                    && m.feature.role != "heading"
            })
        });
        match found {
            Some(slot) => {
                let a = slot.take().expect("checked");
                d.moved.push(Moved {
                    from: m.page,
                    to: a.page,
                    feature: m.feature,
                });
            }
            None => d.missing.push(m),
        }
    }
    d.added = added_left.into_iter().flatten().collect();
    // features of a missing page are listed under the page
    d.missing.retain(|m| !d.pages_missing.contains(&m.page));
    d.added
        .retain(|a| !d.pages_added.contains(&a.page) || is_notable(&a.feature));
    // flows: links between pages that both versions have
    let edges = |m: &FeatureMap| -> BTreeMap<(String, String), String> {
        m.pages
            .values()
            .flat_map(|p| {
                p.features
                    .iter()
                    .filter(|f| f.role == "link" && !f.to.is_empty() && f.to != p.path)
                    .map(|f| ((p.path.clone(), f.to.clone()), f.title().to_string()))
            })
            .collect()
    };
    let now = edges(current);
    for ((from, to), name) in edges(baseline) {
        if current.pages.contains_key(&from) && !now.contains_key(&(from.clone(), to.clone())) {
            d.flows_missing
                .push(format!("`{from}` -> `{to}` (link \"{name}\")"));
        }
    }
    d
}

fn is_notable(f: &Feature) -> bool {
    f.role != "heading"
}

/// Compare one page of the baseline with the same page now (the healer's check).
pub fn diff_page(baseline: &PageFeatures, current: &PageFeatures) -> FeatureDiff {
    let now: BTreeSet<String> = current.features.iter().map(Feature::key).collect();
    let before: BTreeSet<String> = baseline.features.iter().map(Feature::key).collect();
    let gone: Vec<Feature> = baseline
        .features
        .iter()
        .filter(|f| !now.contains(&f.key()))
        .cloned()
        .collect();
    let new: Vec<Feature> = current
        .features
        .iter()
        .filter(|f| !before.contains(&f.key()))
        .cloned()
        .collect();
    let (renamed, gone, new) = pair_renames(&baseline.path, gone, new);
    let r = |f: Feature| FeatureRef {
        page: baseline.path.clone(),
        feature: f,
    };
    FeatureDiff {
        renamed,
        missing: gone.into_iter().map(r).collect(),
        added: new.into_iter().map(r).collect(),
        ..Default::default()
    }
}

/// Read the features of the open page (read-only; values are never read).
pub async fn capture(tab: &Tab) -> Result<PageFeatures> {
    let v = tab.helpers("L.features({max: 1500})").await?;
    Ok(serde_json::from_value(v)?)
}

/// Words in a link that a crawl never follows.
const NO_FOLLOW: &[&str] = &[
    "logout",
    "log out",
    "log-out",
    "signout",
    "sign out",
    "sign-out",
    "logoff",
    "log off",
    "delete",
    "remove",
    "cancel",
    "void",
    "reset",
    "unsubscribe",
    "purge",
    "erase",
    "revoke",
    "deactivate",
    "disable",
    "archive",
    "approve",
    "reject",
    "submit",
    "pay",
    "purchase",
];

/// Whether a crawl may follow a link (no sign-out, delete, submit... in its name or path).
pub fn may_follow(f: &Feature) -> bool {
    if f.role != "link" || f.to.is_empty() {
        return false;
    }
    let text = format!("{} {}", f.title(), f.to).to_lowercase();
    !NO_FOLLOW.iter().any(|w| text.contains(w))
}

/// Visit `start` and the same-origin pages its links lead to (breadth first, at most
/// `max_pages`), reading each page's features. Follows links only (no buttons, no forms),
/// skips any that sign out, delete, submit or pay ([`may_follow`]), and leaves pages whose
/// path contains one of `skip`. Pages with ids in their path are visited once per key.
pub async fn crawl(
    tab: &Tab,
    start: &str,
    max_pages: usize,
    skip: &[String],
) -> Result<FeatureMap> {
    let mut map = FeatureMap::new("");
    tab.goto(start).await?;
    let first = capture(tab).await?;
    let origin = {
        let u = url::Url::parse(&first.url).with_context(|| format!("bad url {}", first.url))?;
        u.origin().ascii_serialization()
    };
    let mut queue: std::collections::VecDeque<(String, String)> = Default::default();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    seen.insert(first.path.clone());
    let enqueue = |p: &PageFeatures,
                   queue: &mut std::collections::VecDeque<(String, String)>,
                   seen: &mut BTreeSet<String>| {
        for f in &p.features {
            if may_follow(f)
                && !skip.iter().any(|s| f.to.contains(s.as_str()))
                && seen.insert(f.to.clone())
            {
                queue.push_back((f.to.clone(), f.title().to_string()));
            }
        }
    };
    enqueue(&first, &mut queue, &mut seen);
    map.add_page(first);
    while map.pages.len() < max_pages.max(1) {
        let Some((path, _)) = queue.pop_front() else {
            break;
        };
        // a key with :id cannot be visited directly; take the real link from the page
        if path.contains(":id") {
            continue;
        }
        if tab.goto(&format!("{origin}{path}")).await.is_err() {
            continue;
        }
        let Ok(p) = capture(tab).await else { continue };
        if !p.url.starts_with(&origin) {
            continue;
        }
        enqueue(&p, &mut queue, &mut seen);
        map.add_page(p);
    }
    Ok(map)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn f(role: &str, name: &str) -> Feature {
        Feature {
            role: role.into(),
            name: name.into(),
            ..Default::default()
        }
    }

    fn page(path: &str, features: Vec<Feature>) -> PageFeatures {
        PageFeatures {
            path: path.into(),
            features,
            ..Default::default()
        }
    }

    fn v1() -> FeatureMap {
        let mut m = FeatureMap::new("v1");
        let mut search = f("button", "Search");
        search.testid = "search".into();
        let mut rec = f("textbox", "Record number");
        rec.name_attr = "record".into();
        rec.form = "Search records".into();
        let mut reports = f("link", "Reports");
        reports.to = "/reports".into();
        m.add_page(page(
            "/home",
            vec![
                search,
                rec,
                f("button", "Print"),
                f("button", "Export CSV"),
                reports,
                f("tab", "History"),
            ],
        ));
        m.add_page(page("/reports", vec![f("button", "Run report")]));
        m.add_page(page("/admin", vec![f("button", "Add user")]));
        m
    }

    fn v2() -> FeatureMap {
        let mut m = FeatureMap::new("v2");
        let mut search = f("button", "Find records");
        search.testid = "search".into();
        let mut rec = f("textbox", "Record #");
        rec.name_attr = "record".into();
        rec.form = "Search records".into();
        m.add_page(page(
            "/home",
            vec![
                search,
                rec,
                f("button", "Export to CSV"),
                f("button", "Share"),
            ],
        ));
        m.add_page(page(
            "/reports",
            vec![f("button", "Run report"), f("tab", "History")],
        ));
        m.add_page(page("/settings", vec![f("button", "Save")]));
        m
    }

    #[test]
    fn diff_sorts_missing_renamed_moved_and_new() {
        let d = diff(&v1(), &v2());
        let renamed: Vec<_> = d
            .renamed
            .iter()
            .map(|r| (r.before.title(), r.after.title(), r.why.as_str()))
            .collect();
        assert!(renamed.contains(&("Search", "Find records", "same test id")));
        assert!(renamed.contains(&("Record number", "Record #", "same field name")));
        assert!(
            renamed
                .iter()
                .any(|r| r.0 == "Export CSV" && r.1 == "Export to CSV")
        );
        // Print is gone, not renamed to Share (they do not look alike)
        assert_eq!(
            d.missing
                .iter()
                .map(|m| m.feature.title())
                .collect::<Vec<_>>(),
            vec!["Print", "Reports"]
        );
        assert_eq!(d.moved.len(), 1);
        assert_eq!(
            (d.moved[0].from.as_str(), d.moved[0].to.as_str()),
            ("/home", "/reports")
        );
        assert_eq!(d.pages_missing, vec!["/admin".to_string()]);
        assert_eq!(d.pages_added, vec!["/settings".to_string()]);
        assert!(d.added.iter().any(|a| a.feature.title() == "Share"));
        assert_eq!(d.flows_missing.len(), 1, "{:?}", d.flows_missing);
        assert!(d.flows_missing[0].contains("/home` -> `/reports"));
        assert!(d.has_missing());
        let md = d.to_markdown();
        assert!(md.find("## Missing").unwrap() < md.find("## Renamed").unwrap());
        assert!(md.contains("page `/admin` is gone"));
        assert!(md.contains("## New (needs tests)"));
        assert!(diff(&v1(), &v1()).is_empty());
    }

    #[test]
    fn verdicts_for_the_healer() {
        let d = diff(&v1(), &v2());
        // a selector written for Print: missing, never healed
        assert!(matches!(
            d.verdict(&json!({"role": "button", "name": "Print"}), Some("/home")),
            Verdict::Missing(_)
        ));
        // the History tab went to another page: a flow change
        assert!(matches!(
            d.verdict(&json!({"role": "tab", "text": "History"}), Some("/home")),
            Verdict::Moved(_)
        ));
        // the search button kept its test id: a rename the healer may follow
        assert!(matches!(
            d.verdict(&json!({"testid": "search"}), Some("/home")),
            Verdict::Renamed(_)
        ));
        assert_eq!(
            d.verdict(&json!({"role": "button", "name": "Nope"}), Some("/home")),
            Verdict::Unknown
        );
    }

    #[test]
    fn saved_maps_are_masked_and_merge() {
        let dir = std::env::temp_dir().join(format!("pnz-features-{}", std::process::id()));
        let path = dir.join("features.json");
        let mut m = v1();
        m.add_page(page(
            "/people/:id",
            vec![f("heading", "Example, Alice 123-45-6789")],
        ));
        m.save(&path).unwrap();
        let back = FeatureMap::load(&path).unwrap();
        assert!(back.masked);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("123-45-6789"), "{text}");
        assert_eq!(back.feature_count(), m.feature_count());
        let mut more = FeatureMap::new("run");
        more.add_page(page(
            "/home",
            vec![f("button", "Search"), f("button", "Help")],
        ));
        let mut merged = back.clone();
        merged.merge(more);
        assert_eq!(merged.feature_count(), back.feature_count() + 1);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn crawl_never_follows_destructive_links() {
        let mut l = f("link", "Sign out");
        l.to = "/logout".into();
        assert!(!may_follow(&l));
        let mut l = f("link", "Records");
        l.to = "/records".into();
        assert!(may_follow(&l));
        l.to = "/records/delete".into();
        assert!(!may_follow(&l));
        assert!(!may_follow(&f("button", "Records")));
    }
}
