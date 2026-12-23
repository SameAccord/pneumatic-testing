//! Redesign mode: after a new UI lands, run the suite once as a baseline and sort every
//! failure, then write the locator fixes as **one patch for a person to review**.
//!
//! - **moved** and **renamed** elements (healed during the run, see [`crate::selfheal`]) become
//!   a unified diff that swaps each old selector for the healed one in the test sources and
//!   locator files ([`propose_patch`]). The patch is written to a file and never applied:
//!   `git apply --check proposed-locators.patch`, read it, then `git apply` it yourself.
//! - **flow changes** and **missing features** (from [`crate::triage`] and the feature
//!   inventory, [`crate::features`]) are listed for a person. They are never in the patch: a
//!   control that moved to another page needs new steps, and a missing feature is a finding.
//! - **new features** are listed so they get tests.
//! - [`lint_selector`] flags locators bound to the layout (`nth=`, `:nth-child`, long CSS
//!   chains, indexed XPath, generated ids and classes, Vue/Angular/Blazor scoped attributes)
//!   so the next redesign breaks fewer tests. Write tests against intent: role and name,
//!   label, text, test id.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::features::{FeatureDiff, FeatureRef};
use crate::selfheal::{Drift, DriftKind};
use crate::triage::{FailureKind, Triage};

// ---------- locator lint ----------

/// One way a selector is tied to the layout.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LintIssue {
    /// short rule name: `nth`, `css-position`, `long-chain`, `xpath-index`, `generated-id`,
    /// `generated-class`, `scoped-attr`
    pub rule: String,
    pub why: String,
}

fn issue(rule: &str, why: &str) -> LintIssue {
    LintIssue {
        rule: rule.into(),
        why: why.into(),
    }
}

/// Ways `selector` depends on layout or generated names. Empty for intent-based selectors
/// (`role=button[name="Save"]`, `label=Record number`, `testid=save`, `text=Search`).
pub fn lint_selector(selector: &str) -> Vec<LintIssue> {
    let s = selector.trim();
    let mut out = Vec::new();
    if s.is_empty() {
        return out;
    }
    let lower = s.to_lowercase();
    if lower.contains("nth=") {
        out.push(issue(
            "nth",
            "picks the element by its position; a new item above it moves it",
        ));
    }
    if [
        ":nth-child",
        ":nth-of-type",
        ":first-child",
        ":last-child",
        ":nth-last",
        ":eq(",
    ]
    .iter()
    .any(|p| lower.contains(p))
    {
        out.push(issue(
            "css-position",
            "CSS position in the parent; any layout change breaks it",
        ));
    }
    let is_xpath = s.starts_with("xpath=") || s.starts_with('/') || s.starts_with("(/");
    if is_xpath {
        let body = s.trim_start_matches("xpath=");
        if body.starts_with("/html") || body.starts_with("/body") {
            out.push(issue(
                "xpath-absolute",
                "absolute XPath from the document root",
            ));
        }
        if body.contains(['['])
            && body
                .split('[')
                .skip(1)
                .any(|p| p.starts_with(|c: char| c.is_ascii_digit()))
        {
            out.push(issue(
                "xpath-index",
                "XPath with position indexes like div[3]",
            ));
        }
    }
    // CSS: count combinators outside brackets and quotes in the plain CSS part
    let css = !is_xpath
        && ![
            "role=",
            "label=",
            "text=",
            "testid=",
            "placeholder=",
            "alt=",
            "title=",
            "ref=",
            "ocr=",
        ]
        .iter()
        .any(|p| s.starts_with(p));
    if css {
        if css_steps(s) > 3 && !s.contains(">>") {
            out.push(issue(
                "long-chain",
                "a long CSS path follows the page structure; target the element itself",
            ));
        }
        if has_generated_id(s) {
            out.push(issue(
                "generated-id",
                "an id with numbers or a hash is usually generated and changes between builds",
            ));
        }
        if has_generated_class(s) {
            out.push(issue(
                "generated-class",
                "a generated or styling class (css-1x2y3z, sc-, jss12, Mui...-12) changes with the build or the theme",
            ));
        }
    }
    if lower.contains("data-v-")
        || lower.contains("_ngcontent")
        || lower.contains("_nghost")
        || has_blazor_scope(s)
    {
        out.push(issue(
            "scoped-attr",
            "a component framework's scoped-style attribute (Vue data-v-, Angular _ngcontent, Blazor b-xxxxxxxxxx) changes every build",
        ));
    }
    out
}

/// How many compound selectors a CSS selector chains (`a > b c` is 3), ignoring brackets,
/// parentheses and quotes.
fn css_steps(s: &str) -> usize {
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut steps = 0;
    let mut in_step = false;
    for c in s.chars() {
        if let Some(q) = quote {
            if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '"' | '\'' => quote = Some(c),
            '[' | '(' => depth += 1,
            ']' | ')' => depth -= 1,
            ' ' | '>' | '+' | '~' | ',' if depth == 0 => {
                in_step = false;
                continue;
            }
            _ => {}
        }
        if !in_step {
            steps += 1;
            in_step = true;
        }
    }
    steps
}

fn has_generated_id(s: &str) -> bool {
    s.split('#').skip(1).any(|rest| {
        let id: String = rest
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        looks_generated(&id)
    })
}

fn looks_generated(id: &str) -> bool {
    let digits = id.chars().filter(char::is_ascii_digit).count();
    let run = id
        .split(|c: char| !c.is_ascii_digit())
        .map(str::len)
        .max()
        .unwrap_or(0);
    let hexish =
        id.len() >= 8 && id.chars().all(|c| c.is_ascii_hexdigit() || c == '-') && digits >= 2;
    run >= 3 || hexish || (digits >= 2 && id.contains(':'))
}

fn has_generated_class(s: &str) -> bool {
    s.split('.').skip(1).any(|rest| {
        let class: String = rest
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        let l = class.to_lowercase();
        l.starts_with("css-")
            || l.starts_with("sc-")
            || (l.starts_with("jss") && l[3..].chars().all(|c| c.is_ascii_digit()) && l.len() > 3)
            || (l.starts_with("mui")
                && l.rsplit('-')
                    .next()
                    .is_some_and(|t| !t.is_empty() && t.chars().all(|c| c.is_ascii_digit())))
            || l.starts_with("svelte-")
            || looks_generated(&class)
    })
}

/// Blazor CSS isolation adds attributes like `b-3xxtam6d07` to elements.
fn has_blazor_scope(s: &str) -> bool {
    s.match_indices("[b-").any(|(i, _)| {
        let tail: String = s[i + 3..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric())
            .collect();
        tail.len() == 10
    })
}

/// A layout-bound selector found in a source file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LintHit {
    pub file: String,
    pub line: usize,
    pub selector: String,
    pub issues: Vec<LintIssue>,
}

/// Whether a string literal looks like a selector (not a URL, message or plain word).
pub fn looks_like_selector(s: &str) -> bool {
    let t = s.trim();
    if t.len() < 2 || t.len() > 300 || t.contains('\n') || t.starts_with("http") || t.contains(". ")
    {
        return false;
    }
    let second = t.chars().nth(1).unwrap_or(' ');
    let prefixed = [
        "role=",
        "css=",
        "xpath=",
        "//",
        "text=",
        "label=",
        "testid=",
        "placeholder=",
        "nth=",
        "ref=",
        "[",
    ]
    .iter()
    .any(|p| t.starts_with(p));
    let id_or_class = (t.starts_with('#') || t.starts_with('.'))
        && (second.is_ascii_alphabetic() || second == '_' || second == '-')
        && !t.contains('/');
    // tag followed by #id, .class or [attr]: `button#go`, `div.card > a`, `input[name=q]`
    let tag: String = t.chars().take_while(char::is_ascii_alphabetic).collect();
    let tagged = !tag.is_empty()
        && tag.len() <= 10
        && t[tag.len()..].starts_with(['#', '.', '[', ':'])
        && !t[tag.len()..].starts_with("::")
        && !t.contains("://");
    prefixed || id_or_class || tagged || t.contains(" >> ") || t.contains(":nth-")
}

/// String literals in one line of source (double- and single-quoted, and Rust raw strings),
/// with their byte ranges (content only).
pub fn string_literals(line: &str) -> Vec<(usize, usize)> {
    let b = line.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        // Rust raw string r"..." / r#"..."#
        if b[i] == b'r' && (i == 0 || !(b[i - 1] as char).is_alphanumeric()) {
            let mut j = i + 1;
            let mut hashes = 0;
            while j < b.len() && b[j] == b'#' {
                hashes += 1;
                j += 1;
            }
            if j < b.len() && b[j] == b'"' {
                let close = format!("\"{}", "#".repeat(hashes));
                if let Some(end) = line[j + 1..].find(&close) {
                    out.push((j + 1, j + 1 + end));
                    i = j + 1 + end + close.len();
                    continue;
                }
            }
        }
        if b[i] == b'"' || b[i] == b'\'' {
            let q = b[i];
            let mut j = i + 1;
            let mut ok = false;
            while j < b.len() {
                if b[j] == b'\\' {
                    j += 2;
                    continue;
                }
                if b[j] == q {
                    ok = true;
                    break;
                }
                j += 1;
            }
            // a lone ' in Rust is a char or a lifetime: only keep it when it has 2+ chars
            if ok && (q == b'"' || j - i > 2) {
                out.push((i + 1, j));
                i = j + 1;
                continue;
            }
        }
        i += 1;
    }
    out
}

/// The text a literal stands for (undoing `\"` and `\\`).
fn unescape(raw: &str, quote: char) -> String {
    if quote == 'r' {
        return raw.to_string();
    }
    let mut out = String::new();
    let mut it = raw.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.next() {
                Some('"') => out.push('"'),
                Some('\'') => out.push('\''),
                Some('\\') => out.push('\\'),
                Some(o) => {
                    out.push('\\');
                    out.push(o);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn escape(text: &str, quote: char) -> String {
    match quote {
        'r' => text.to_string(),
        q => text.replace('\\', "\\\\").replace(q, &format!("\\{q}")),
    }
}

/// The quote style of the literal whose content starts at `start` (`"`, `'` or `r` for a
/// Rust raw string).
fn quote_at(line: &str, start: usize) -> char {
    let before = &line[..start];
    if before.ends_with('\'') {
        return '\'';
    }
    let t = before.trim_end_matches('"').trim_end_matches('#');
    if t.ends_with('r') && !t[..t.len() - 1].ends_with(|c: char| c.is_alphanumeric() || c == '_') {
        return 'r';
    }
    '"'
}

const SOURCE_EXT: &[&str] = &[
    "rs", "py", "js", "ts", "mjs", "cjs", "json", "yaml", "yml", "toml", "feature", "cs", "java",
];

/// Every source file under `roots` (files or folders), skipping `target`, `node_modules`,
/// `.git` and hidden folders.
pub fn source_files(roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack: Vec<PathBuf> = roots.to_vec();
    while let Some(p) = stack.pop() {
        if p.is_dir() {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if [
                "target",
                "node_modules",
                ".git",
                "test-results",
                "__pycache__",
            ]
            .contains(&name)
                || (name.starts_with('.') && name.len() > 1 && p != Path::new("."))
            {
                continue;
            }
            if let Ok(rd) = std::fs::read_dir(&p) {
                for e in rd.flatten() {
                    stack.push(e.path());
                }
            }
        } else if p
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| SOURCE_EXT.contains(&e))
        {
            out.push(p);
        }
    }
    out.sort();
    out
}

/// Lint every selector-looking string literal in the sources under `roots`.
pub fn lint_sources(roots: &[PathBuf]) -> Vec<LintHit> {
    let mut hits = Vec::new();
    for f in source_files(roots) {
        let Ok(text) = std::fs::read_to_string(&f) else {
            continue;
        };
        for (n, line) in text.lines().enumerate() {
            for (a, b) in string_literals(line) {
                let q = quote_at(line, a);
                let lit = unescape(&line[a..b], q);
                if !looks_like_selector(&lit) {
                    continue;
                }
                let issues = lint_selector(&lit);
                if !issues.is_empty() {
                    hits.push(LintHit {
                        file: f.display().to_string(),
                        line: n + 1,
                        selector: lit,
                        issues,
                    });
                }
            }
        }
    }
    hits
}

// ---------- proposed locator patch ----------

/// One replacement in a proposed patch.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Replacement {
    pub file: String,
    pub line: usize,
    pub old: String,
    pub new: String,
    pub kind: DriftKind,
}

/// A patch for a person to review. Never applied by Pneumatic.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Patch {
    /// unified diff (`git apply`-able), paths relative to `base`
    pub diff: String,
    pub replacements: Vec<Replacement>,
    /// healed selectors not found as a string literal anywhere (written by hand, built at run
    /// time...): fix these by hand
    pub not_found: Vec<Drift>,
}

/// Turn the moved and renamed drift of a run into a unified diff over the sources under
/// `roots` (paths in the diff relative to `base`). Every literal equal to a drifted selector is
/// replaced with the healed one, quoted the same way. Drift of the same selector to two
/// different places is left out (a person picks). Nothing is written or applied.
pub fn propose_patch(drift: &[Drift], roots: &[PathBuf], base: &Path) -> Patch {
    let mut patch = Patch::default();
    // selector -> healed, unless the runs disagree
    let mut to: BTreeMap<&str, Option<&Drift>> = BTreeMap::new();
    for d in drift {
        to.entry(d.selector.as_str())
            .and_modify(|e| {
                if e.is_some_and(|x| x.healed_to != d.healed_to) {
                    *e = None;
                }
            })
            .or_insert(Some(d));
    }
    let mut found: BTreeSet<&str> = BTreeSet::new();
    for f in source_files(roots) {
        let Ok(text) = std::fs::read_to_string(&f) else {
            continue;
        };
        let mut changed = false;
        let mut lines: Vec<String> = Vec::new();
        for (n, raw_line) in split_keep(&text).into_iter().enumerate() {
            let mut line = raw_line.to_string();
            let mut offset_fix: Vec<(usize, usize, String)> = Vec::new();
            for (a, b) in string_literals(&line) {
                let q = quote_at(&line, a);
                let lit = unescape(&line[a..b], q);
                if let Some(Some(d)) = to.get(lit.as_str()) {
                    found.insert(d.selector.as_str());
                    // a raw string can hold the healed selector only without its closing quote
                    let new = if q == 'r' && d.healed_to.contains('"') {
                        continue;
                    } else {
                        escape(&d.healed_to, q)
                    };
                    offset_fix.push((a, b, new));
                    patch.replacements.push(Replacement {
                        file: rel(&f, base),
                        line: n + 1,
                        old: d.selector.clone(),
                        new: d.healed_to.clone(),
                        kind: d.kind,
                    });
                }
            }
            for (a, b, new) in offset_fix.into_iter().rev() {
                line.replace_range(a..b, &new);
                changed = true;
            }
            lines.push(line);
        }
        if changed {
            patch
                .diff
                .push_str(&unified(&rel(&f, base), &split_keep(&text), &lines));
        }
    }
    for (sel, d) in &to {
        match d {
            Some(d) if !found.contains(sel) => patch.not_found.push((*d).clone()),
            None => patch
                .not_found
                .extend(drift.iter().filter(|x| x.selector == *sel).cloned()),
            _ => {}
        }
    }
    patch
}

fn rel(p: &Path, base: &Path) -> String {
    p.strip_prefix(base)
        .unwrap_or(p)
        .to_string_lossy()
        .replace('\\', "/")
}

/// Lines with their endings (`\n` or `\r\n`) kept.
fn split_keep(text: &str) -> Vec<&str> {
    text.split_inclusive('\n').collect()
}

/// A unified diff of `old` -> `new` (same number of lines, changed in place), 3 lines of
/// context.
fn unified(path: &str, old: &[&str], new: &[String]) -> String {
    let changed: Vec<usize> = (0..old.len()).filter(|&i| old[i] != new[i]).collect();
    if changed.is_empty() {
        return String::new();
    }
    let mut out = format!("diff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n");
    let ctx = 3;
    let mut groups: Vec<(usize, usize)> = Vec::new();
    for &i in &changed {
        let (s, e) = (i.saturating_sub(ctx), (i + ctx + 1).min(old.len()));
        match groups.last_mut() {
            Some(g) if s <= g.1 => g.1 = e,
            _ => groups.push((s, e)),
        }
    }
    let line = |out: &mut String, prefix: char, l: &str| {
        out.push(prefix);
        out.push_str(l);
        if !l.ends_with('\n') {
            out.push_str("\n\\ No newline at end of file\n");
        }
    };
    for (s, e) in groups {
        let n = e - s;
        out.push_str(&format!("@@ -{},{n} +{},{n} @@\n", s + 1, s + 1));
        // keep the order git expects: within a run of changes, all removals then all additions
        let mut i = s;
        while i < e {
            if old[i] == new[i] {
                line(&mut out, ' ', old[i]);
                i += 1;
                continue;
            }
            let start = i;
            while i < e && old[i] != new[i] {
                i += 1;
            }
            for l in &old[start..i] {
                line(&mut out, '-', l);
            }
            for l in &new[start..i] {
                line(&mut out, '+', l);
            }
        }
    }
    out
}

// ---------- the report ----------

/// A failed test and how it was sorted.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Failure {
    pub test: String,
    pub message: String,
    pub triage: Triage,
}

/// Everything a baseline run against a new UI found, sorted.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RedesignReport {
    pub moved: Vec<Drift>,
    pub renamed: Vec<Drift>,
    /// tests whose steps no longer fit (a control moved to another page, an element gone)
    pub flow_changed: Vec<Failure>,
    /// tests that hit a feature the inventory says is gone
    pub missing: Vec<Failure>,
    /// other failures (real bugs, flaky timing, environment...)
    pub other: Vec<Failure>,
    /// the feature inventory diff, when a baseline was given
    pub features: Option<FeatureDiff>,
    pub lint: Vec<LintHit>,
    /// file name of the proposed patch, if one was written
    pub patch_file: Option<String>,
    pub patch_replacements: usize,
    pub not_found: Vec<Drift>,
    /// heals scored below the auto-accept level: they wait for a person and stay out of the
    /// patch until approved
    #[serde(default)]
    pub pending: Vec<Drift>,
}

impl RedesignReport {
    /// Sort the drift and failures of a run.
    pub fn build(drift: &[Drift], failures: Vec<Failure>, features: Option<FeatureDiff>) -> Self {
        let mut r = RedesignReport {
            features,
            ..Default::default()
        };
        let mut seen = BTreeSet::new();
        for d in drift {
            if !seen.insert((d.selector.clone(), d.healed_to.clone())) {
                continue;
            }
            if d.pending() {
                r.pending.push(d.clone());
                continue;
            }
            match d.kind {
                DriftKind::Moved => r.moved.push(d.clone()),
                DriftKind::Renamed => r.renamed.push(d.clone()),
            }
        }
        for f in failures {
            match f.triage.kind {
                FailureKind::MissingFeature => r.missing.push(f),
                FailureKind::FlowChanged => r.flow_changed.push(f),
                _ => r.other.push(f),
            }
        }
        r
    }

    pub fn to_markdown(&self) -> String {
        let mut s = String::from("# Redesign baseline report\n\n");
        let missing_features = self
            .features
            .as_ref()
            .map(|d| d.missing.len() + d.pages_missing.len() + d.flows_missing.len())
            .unwrap_or(0);
        s.push_str(&format!(
            "- **Missing features:** {} (tests hitting them: {})\n- **Flow changed:** {} tests\n- **Moved:** {} selectors\n- **Renamed:** {} selectors\n- **Other failures:** {}\n- **New features (need tests):** {}\n- **Layout-bound locators:** {}\n\n",
            missing_features,
            self.missing.len(),
            self.flow_changed.len(),
            self.moved.len(),
            self.renamed.len(),
            self.other.len(),
            self.features.as_ref().map(|d| d.added.len() + d.pages_added.len()).unwrap_or(0),
            self.lint.len(),
        ));
        if let Some(p) = &self.patch_file {
            s.push_str(&format!(
                "The moved and renamed locators are in `{p}` ({} replacements). It has **not** been applied: read it, then `git apply --check {p}` and `git apply {p}`.\n\n",
                self.patch_replacements
            ));
        }
        if !self.pending.is_empty() {
            s.push_str("## Heals waiting for approval (not in the patch)\n\n");
            for d in &self.pending {
                s.push_str(&format!(
                    "- `{}` -> `{}` (score {:.2}, id {}): approve with `pneumatic_test --approve-heal {}`\n",
                    d.selector,
                    d.healed_to,
                    d.score,
                    crate::selfheal::heal_id(d),
                    crate::selfheal::heal_id(d)
                ));
            }
            s.push('\n');
        }
        if !self.missing.is_empty() || missing_features > 0 {
            s.push_str("## Missing features (for a person; never healed)\n\n");
            for f in &self.missing {
                s.push_str(&format!("- **{}**: {}\n", f.test, f.triage.reason));
            }
            if let Some(d) = &self.features {
                for p in &d.pages_missing {
                    s.push_str(&format!("- page `{p}` is gone\n"));
                }
                for fl in &d.flows_missing {
                    s.push_str(&format!("- link gone: {fl}\n"));
                }
                for m in &d.missing {
                    s.push_str(&format!("- `{}`: {}\n", m.page, m.feature.describe()));
                }
            }
            s.push('\n');
        }
        if !self.flow_changed.is_empty() {
            s.push_str("## Flow changed (rewrite these steps)\n\n");
            for f in &self.flow_changed {
                s.push_str(&format!(
                    "- **{}**: {} {}\n",
                    f.test, f.triage.reason, f.triage.next
                ));
            }
            s.push('\n');
        }
        for (title, list) in [("Moved", &self.moved), ("Renamed", &self.renamed)] {
            if list.is_empty() {
                continue;
            }
            s.push_str(&format!("## {title} (in the proposed patch)\n\n"));
            for d in list {
                let t = if d.test.is_empty() {
                    String::new()
                } else {
                    format!(" in {}", d.test)
                };
                s.push_str(&format!(
                    "- `{}` -> `{}` (score {:.2}{t})\n",
                    d.selector, d.healed_to, d.score
                ));
            }
            s.push('\n');
        }
        if !self.not_found.is_empty() {
            s.push_str("## Healed, but not found in the sources (fix by hand)\n\n");
            for d in &self.not_found {
                s.push_str(&format!("- `{}` -> `{}`\n", d.selector, d.healed_to));
            }
            s.push('\n');
        }
        if !self.other.is_empty() {
            s.push_str("## Other failures\n\n");
            for f in &self.other {
                s.push_str(&format!(
                    "- **{}** ({}): {}\n",
                    f.test,
                    f.triage.kind.label(),
                    f.triage.reason
                ));
            }
            s.push('\n');
        }
        if let Some(d) = &self.features
            && (!d.added.is_empty() || !d.pages_added.is_empty())
        {
            s.push_str("## New features (need tests)\n\n");
            for p in &d.pages_added {
                s.push_str(&format!("- new page `{p}`\n"));
            }
            for a in &d.added {
                s.push_str(&format!("- `{}`: {}\n", a.page, a.feature.describe()));
            }
            s.push('\n');
        }
        if !self.lint.is_empty() {
            s.push_str(
                "## Layout-bound locators (rewrite against role, label, text or test id)\n\n",
            );
            for h in self.lint.iter().take(200) {
                let rules: Vec<&str> = h.issues.iter().map(|i| i.rule.as_str()).collect();
                s.push_str(&format!(
                    "- `{}:{}` `{}`: {}\n",
                    h.file,
                    h.line,
                    h.selector,
                    rules.join(", ")
                ));
            }
            if self.lint.len() > 200 {
                s.push_str(&format!("- ... and {} more\n", self.lint.len() - 200));
            }
        }
        s
    }
}

/// Write `redesign-report.md`, `redesign-report.json` and (when there is drift to fix)
/// `proposed-locators.patch` into `dir`. Returns the report.
pub fn write_report(
    dir: &Path,
    drift: &[Drift],
    failures: Vec<Failure>,
    features: Option<FeatureDiff>,
    sources: &[PathBuf],
    base: &Path,
) -> Result<RedesignReport> {
    std::fs::create_dir_all(dir)?;
    let mut r = RedesignReport::build(drift, failures, features);
    let fixable: Vec<Drift> = r.moved.iter().chain(&r.renamed).cloned().collect();
    if !sources.is_empty() {
        r.lint = lint_sources(sources);
        if !fixable.is_empty() {
            let p = propose_patch(&fixable, sources, base);
            r.not_found = p.not_found;
            r.patch_replacements = p.replacements.len();
            if !p.diff.is_empty() {
                std::fs::write(dir.join("proposed-locators.patch"), &p.diff)?;
                r.patch_file = Some("proposed-locators.patch".into());
            }
        }
    } else {
        r.not_found = fixable;
    }
    std::fs::write(dir.join("redesign-report.md"), r.to_markdown())?;
    std::fs::write(
        dir.join("redesign-report.json"),
        serde_json::to_string_pretty(&r)?,
    )?;
    Ok(r)
}

/// Missing features a test's selectors point at: the baseline features the fingerprints (or
/// selector hints) describe that the diff lists as missing.
pub fn missing_for(diff: &FeatureDiff, fingerprints: &[serde_json::Value]) -> Vec<FeatureRef> {
    let mut out: Vec<FeatureRef> = Vec::new();
    for fp in fingerprints {
        if let crate::features::Verdict::Missing(m) = diff.verdict(fp, None)
            && !out.contains(&m)
        {
            out.push(m);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(sel: &str, to: &str, kind: DriftKind) -> Drift {
        Drift {
            selector: sel.into(),
            healed_to: to.into(),
            kind,
            score: 0.9,
            runner_up: None,
            why: vec![],
            action: "act".into(),
            url: String::new(),
            source: "saved".into(),
            test: "t".into(),
            inventory: String::new(),
            approval: Default::default(),
        }
    }

    #[test]
    fn lint_flags_layout_bound_selectors_only() {
        let rules = |s: &str| {
            lint_selector(s)
                .into_iter()
                .map(|i| i.rule)
                .collect::<Vec<_>>()
        };
        for good in [
            "role=button[name=\"Save\"]",
            "label=Record number",
            "testid=save",
            "text=Search",
            "#save",
            "[data-testid=save]",
            "form#search input[name=q]",
        ] {
            assert!(rules(good).is_empty(), "{good}: {:?}", rules(good));
        }
        assert_eq!(rules("li >> nth=2"), vec!["nth"]);
        assert!(rules("ul li:nth-child(3) a").contains(&"css-position".to_string()));
        assert!(
            rules("div.app > div.main > section > div > button")
                .contains(&"long-chain".to_string())
        );
        assert!(rules("xpath=/html/body/div[2]/button[1]").contains(&"xpath-index".to_string()));
        assert!(rules("xpath=/html/body/div[2]/button[1]").contains(&"xpath-absolute".to_string()));
        assert_eq!(rules("#ember1234"), vec!["generated-id"]);
        assert_eq!(rules("#react-select-3-input"), Vec::<String>::new());
        assert_eq!(rules(".css-1x2y3z"), vec!["generated-class"]);
        assert_eq!(rules("button[data-v-7ba5bd90]"), vec!["scoped-attr"]);
        assert_eq!(rules("div[b-3xxtam6d07]"), vec!["scoped-attr"]);
    }

    #[test]
    fn finds_literals_and_keeps_quotes() {
        let line = r##"    page.click("#go").await?; t.fill('label=Record', "x\"y"); let r = r#"[a="b"]"#;"##;
        let lits: Vec<String> = string_literals(line)
            .into_iter()
            .map(|(a, b)| line[a..b].to_string())
            .collect();
        assert!(lits.contains(&"#go".to_string()), "{lits:?}");
        assert!(lits.contains(&"label=Record".to_string()));
        assert!(lits.contains(&"x\\\"y".to_string()), "{lits:?}");
        assert!(lits.contains(&"[a=\"b\"]".to_string()), "{lits:?}");
    }

    #[test]
    fn patch_replaces_literals_and_never_writes() {
        let dir = std::env::temp_dir().join(format!("pnz-baseline-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("tests")).unwrap();
        let rs =
            "fn t() {\n    page.click(\"#go\").await?;\n    page.click(\"#stay\").await?;\n}\n";
        let py = "page.click('#go')\r\npage.fill(\"#rec\", '1')\r\n";
        let json = "{\n  \"#go\": {\"role\": \"button\", \"name\": \"Go\"}\n}";
        std::fs::write(dir.join("tests/a.rs"), rs).unwrap();
        std::fs::write(dir.join("tests/b.py"), py).unwrap();
        std::fs::write(dir.join("tests/a.locators.json"), json).unwrap();
        let drift = vec![
            d("#go", "role=button[name=\"Find\"]", DriftKind::Renamed),
            d("#rec", "#record", DriftKind::Moved),
            d("#nowhere", "#x", DriftKind::Moved),
        ];
        let p = propose_patch(&drift, &[dir.join("tests")], &dir);
        // files are untouched
        assert_eq!(std::fs::read_to_string(dir.join("tests/a.rs")).unwrap(), rs);
        assert!(p.diff.contains("-    page.click(\"#go\").await?;\n+    page.click(\"role=button[name=\\\"Find\\\"]\").await?;\n"), "{}", p.diff);
        assert!(
            p.diff
                .contains("+page.click('role=button[name=\"Find\"]')\r\n"),
            "{}",
            p.diff
        );
        assert!(p.diff.contains("+page.fill(\"#record\", '1')\r\n"));
        assert!(p.diff.contains("\\ No newline at end of file"));
        assert!(
            p.diff
                .contains("--- a/tests/a.rs\n+++ b/tests/a.rs\n@@ -1,4 +1,4 @@\n")
        );
        assert_eq!(p.replacements.len(), 4);
        assert_eq!(p.not_found.len(), 1);
        assert_eq!(p.not_found[0].selector, "#nowhere");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn patch_applies_with_git() {
        // skipped where git is not installed
        if std::process::Command::new("git")
            .arg("--version")
            .output()
            .is_err()
        {
            return;
        }
        let dir = std::env::temp_dir().join(format!("pnz-apply-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("t")).unwrap();
        let src = "a\nb\nc\npage.click(\"#go\")\nd\ne\nf\ng\nh\ni\nj\npage.click(\"#go\")\nk";
        std::fs::write(dir.join("t/x.rs"), src).unwrap();
        std::fs::write(dir.join("t/y.py"), "page.click('#go')\r\nx = 1\r\n").unwrap();
        let p = propose_patch(
            &[d("#go", "role=button[name=\"Find\"]", DriftKind::Renamed)],
            &[dir.join("t")],
            &dir,
        );
        std::fs::write(dir.join("p.patch"), &p.diff).unwrap();
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .args(args)
                .current_dir(&dir)
                .output()
                .unwrap()
        };
        let out = git(&["apply", "--check", "-v", "p.patch"]);
        assert!(
            out.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&out.stderr),
            p.diff
        );
        assert!(git(&["apply", "p.patch"]).status.success());
        let after = std::fs::read_to_string(dir.join("t/x.rs")).unwrap();
        assert_eq!(
            after.matches("role=button[name=\\\"Find\\\"]").count(),
            2,
            "{after}"
        );
        assert!(!after.ends_with('\n'));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn report_sorts_and_lists_missing_first() {
        use crate::triage::{FailureKind, Triage};
        let t = |k: FailureKind| Triage {
            kind: k,
            reason: "r".into(),
            next: "n".into(),
            confidence: "high".into(),
        };
        let r = RedesignReport::build(
            &[
                d("#a", "#b", DriftKind::Moved),
                d("#a", "#b", DriftKind::Moved),
                d("#c", "text=C", DriftKind::Renamed),
            ],
            vec![
                Failure {
                    test: "print".into(),
                    message: "m".into(),
                    triage: t(FailureKind::MissingFeature),
                },
                Failure {
                    test: "history".into(),
                    message: "m".into(),
                    triage: t(FailureKind::FlowChanged),
                },
                Failure {
                    test: "save".into(),
                    message: "m".into(),
                    triage: t(FailureKind::RealBug),
                },
            ],
            None,
        );
        assert_eq!((r.moved.len(), r.renamed.len()), (1, 1));
        let mut low = d("#low", "#low2", DriftKind::Moved);
        low.approval = crate::selfheal::Approval::Pending;
        let r2 = RedesignReport::build(&[low], vec![], None);
        assert!(r2.moved.is_empty());
        assert_eq!(r2.pending.len(), 1);
        assert!(r2.to_markdown().contains("waiting for approval"));
        assert_eq!(
            (r.missing.len(), r.flow_changed.len(), r.other.len()),
            (1, 1, 1)
        );
        let md = r.to_markdown();
        assert!(md.find("## Missing features").unwrap() < md.find("## Moved").unwrap());
    }
}
