//! Accessibility-tree snapshots, like Playwright's `toMatchAriaSnapshot`: a YAML-like outline
//! of the roles, accessible names, states and text under a selector, and an assertion that
//! compares it with an expected outline. Cheap regression checks that also catch accessibility
//! problems (a button that lost its name, a checkbox that no longer reports its state).
//!
//! ```no_run
//! # async fn demo(tab: &pneumatic::Tab) -> anyhow::Result<()> {
//! use pneumatic::expect;
//! println!("{}", tab.aria_snapshot("#orders").await?);
//! expect(tab, "nav").to_match_aria_snapshot(r#"
//!   - list:
//!     - listitem:
//!       - link "Home"
//!     - listitem:
//!       - link /Ward \d+/
//! "#).await?;
//! # Ok(()) }
//! ```
//!
//! The outline (what [`crate::Tab::aria_snapshot`] returns):
//!
//! ```text
//! - heading "Orders" [level=2]
//! - checkbox "Allergies" [checked]
//! - button "More" [disabled] [expanded=false]
//! - textbox "Name": Alice
//! - list:
//!   - listitem: Plain text
//!   - listitem:
//!     - link "Home"
//! - text: Hello there
//! ```
//!
//! Each line is `- role "name" [states]`, then `: text` for a single text child (a text box's
//! value) or `:` with the children indented below. Elements with no role (`div`, `span`, `p`)
//! are see-through, so their content joins the parent's. States: `checked` (also
//! `checked=mixed`), `disabled`, `expanded` / `expanded=false`, `level=N`, `pressed` (also
//! `pressed=mixed`), `selected`. Hidden and `aria-hidden` content is left out.
//!
//! Matching is partial, as in Playwright: an expected node matches when its role is the same,
//! its name (if given) matches, and the states it lists match; states and names it leaves out
//! are not checked. Expected children must appear among the actual children in the same order,
//! with others allowed in between. The expected outline can match anywhere under the selector.
//! Names and text are compared exactly after collapsing whitespace, or as a regular expression
//! written `/pattern/` (`/pattern/i` ignores case). `checked=false` (and the other `=false`
//! states) also matches an element that has no such state.
//!
//! A failure shows a diff of the expected outline against the actual one (`-` expected lines
//! that were not found, `+` actual lines).
//!
//! Snapshot files: [`crate::expect::LocatorAssertions::to_match_aria_snapshot_file`] keeps the
//! expected outline in `<snapshot dir>/<name>.aria.yml`, in the same folder as the screenshot
//! baselines (`PNEUMATIC_SNAPSHOT_DIR`, default `__screenshots__`). As with screenshots, the
//! first run writes the file and fails, `PNEUMATIC_UPDATE_SNAPSHOTS=1` (the runner's
//! `--update-snapshots`) rewrites it, and a mismatch writes `<name>-actual.aria.yml` to the
//! results folder. The saved file is an ordinary template: edit it to leave out what changes
//! between runs or to use `/regex/` names.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use regex::Regex;
use serde_json::Value;

use crate::tab::Tab;

/// A three-way state: `checked` and `pressed` can be "mixed".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tri {
    False,
    True,
    Mixed,
}

impl Tri {
    fn from_json(v: &Value) -> Option<Tri> {
        match v {
            Value::Bool(true) => Some(Tri::True),
            Value::Bool(false) => Some(Tri::False),
            Value::String(s) if s == "mixed" => Some(Tri::Mixed),
            _ => None,
        }
    }
}

/// One node of the accessibility tree.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AriaNode {
    pub role: String,
    /// accessible name (empty when it has none)
    pub name: String,
    /// headings, and anything with `aria-level`
    pub level: Option<u32>,
    pub checked: Option<Tri>,
    pub pressed: Option<Tri>,
    /// `None` when the element does not expand at all
    pub expanded: Option<bool>,
    pub selected: Option<bool>,
    pub disabled: bool,
    pub children: Vec<AriaChild>,
}

/// A child in the tree: an element with a role, or text.
#[derive(Debug, Clone, PartialEq)]
pub enum AriaChild {
    Text(String),
    Node(AriaNode),
}

/// The tree under a selector, as read from the page.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AriaTree {
    /// how many elements the selector matched (the tree is the first one's)
    pub count: usize,
    pub nodes: Vec<AriaChild>,
}

impl AriaTree {
    /// Read the page helper's answer (`{count, nodes}`).
    pub fn from_json(v: &Value) -> AriaTree {
        AriaTree {
            count: v.get("count").and_then(Value::as_u64).unwrap_or(0) as usize,
            nodes: children_from_json(v.get("nodes")),
        }
    }

    /// The YAML-like outline described in the module docs.
    pub fn render(&self) -> String {
        render(&self.nodes)
    }
}

fn children_from_json(v: Option<&Value>) -> Vec<AriaChild> {
    v.and_then(Value::as_array)
        .map(|a| a.iter().filter_map(child_from_json).collect())
        .unwrap_or_default()
}

fn child_from_json(v: &Value) -> Option<AriaChild> {
    if let Some(s) = v.as_str() {
        return Some(AriaChild::Text(s.to_string()));
    }
    let o = v.as_object()?;
    Some(AriaChild::Node(AriaNode {
        role: o.get("role")?.as_str()?.to_string(),
        name: o
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        level: o.get("level").and_then(Value::as_u64).map(|l| l as u32),
        checked: o.get("checked").and_then(Tri::from_json),
        pressed: o.get("pressed").and_then(Tri::from_json),
        expanded: o.get("expanded").and_then(Value::as_bool),
        selected: o.get("selected").and_then(Value::as_bool),
        disabled: o.get("disabled").and_then(Value::as_bool).unwrap_or(false),
        children: children_from_json(o.get("children")),
    }))
}

fn norm(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Text after `: `, quoted only when YAML would read it as something else.
fn yaml_text(t: &str) -> String {
    let lower = t.to_ascii_lowercase();
    let needs = t.is_empty()
        || t != t.trim()
        || t.starts_with([
            '-', '?', ':', ',', '[', ']', '{', '}', '#', '&', '*', '!', '|', '>', '\'', '"', '%',
            '@', '`', '/',
        ])
        || t.contains(": ")
        || t.contains(" #")
        || t.ends_with(':')
        || matches!(
            lower.as_str(),
            "true" | "false" | "null" | "yes" | "no" | "on" | "off" | "~"
        )
        || t.parse::<f64>().is_ok();
    if needs {
        serde_json::to_string(t).unwrap_or_default()
    } else {
        t.to_string()
    }
}

/// `role "name" [states]` for one node.
pub fn header(n: &AriaNode) -> String {
    let mut s = n.role.clone();
    if !n.name.is_empty() {
        s.push(' ');
        s.push_str(&serde_json::to_string(&n.name).unwrap_or_default());
    }
    match n.checked {
        Some(Tri::True) => s.push_str(" [checked]"),
        Some(Tri::Mixed) => s.push_str(" [checked=mixed]"),
        _ => {}
    }
    if n.disabled {
        s.push_str(" [disabled]");
    }
    match n.expanded {
        Some(true) => s.push_str(" [expanded]"),
        Some(false) => s.push_str(" [expanded=false]"),
        None => {}
    }
    if let Some(l) = n.level {
        s.push_str(&format!(" [level={l}]"));
    }
    match n.pressed {
        Some(Tri::True) => s.push_str(" [pressed]"),
        Some(Tri::Mixed) => s.push_str(" [pressed=mixed]"),
        _ => {}
    }
    if n.selected == Some(true) {
        s.push_str(" [selected]");
    }
    s
}

/// The YAML-like outline of a list of nodes.
pub fn render(nodes: &[AriaChild]) -> String {
    let mut out = String::new();
    for c in nodes {
        render_into(&mut out, c, 0);
    }
    out
}

fn render_into(out: &mut String, c: &AriaChild, indent: usize) {
    let pad = "  ".repeat(indent);
    match c {
        AriaChild::Text(t) => {
            out.push_str(&format!("{pad}- text: {}\n", yaml_text(t)));
        }
        AriaChild::Node(n) => {
            let h = header(n);
            match n.children.as_slice() {
                [] => out.push_str(&format!("{pad}- {h}\n")),
                [AriaChild::Text(t)] => out.push_str(&format!("{pad}- {h}: {}\n", yaml_text(t))),
                kids => {
                    out.push_str(&format!("{pad}- {h}:\n"));
                    for k in kids {
                        render_into(out, k, indent + 1);
                    }
                }
            }
        }
    }
}

// ---------- templates ----------

/// A name or text in a template: exact (after collapsing whitespace) or `/regex/`.
#[derive(Debug, Clone)]
pub enum TextPattern {
    Exact(String),
    Regex(Regex),
}

impl TextPattern {
    pub fn matches(&self, s: &str) -> bool {
        match self {
            TextPattern::Exact(e) => norm(s) == norm(e),
            TextPattern::Regex(r) => r.is_match(&norm(s)),
        }
    }

    /// `"quoted"` (JSON escapes), `/regex/flags` or bare text.
    fn parse(raw: &str) -> Result<TextPattern> {
        let t = raw.trim();
        if t.starts_with('/')
            && let Some(end) = t.rfind('/')
            && end > 0
            && t[end + 1..].chars().all(|c| matches!(c, 'i' | 's' | 'm'))
        {
            return regex_pattern(&t[1..end], &t[end + 1..]);
        }
        if t.starts_with('"') {
            let s: String =
                serde_json::from_str(t).map_err(|e| anyhow!("bad quoted text {t}: {e}"))?;
            return Ok(TextPattern::Exact(s));
        }
        if let Some(s) = t.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
            return Ok(TextPattern::Exact(s.replace("''", "'")));
        }
        Ok(TextPattern::Exact(t.to_string()))
    }
}

fn regex_pattern(body: &str, flags: &str) -> Result<TextPattern> {
    // JavaScript's \/ inside /.../ is a plain slash
    let body = body.replace("\\/", "/");
    let re = if flags.is_empty() {
        body
    } else {
        format!("(?{flags}){body}")
    };
    Ok(TextPattern::Regex(Regex::new(&re).map_err(|e| {
        anyhow!("bad regular expression /{re}/: {e}")
    })?))
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum StateWant {
    Tri(Tri),
    Bool(bool),
    Level(u32),
}

#[derive(Debug, Clone)]
enum TemplateKind {
    Text(TextPattern),
    Role {
        role: String,
        name: Option<TextPattern>,
        states: Vec<(String, StateWant)>,
        /// `- listitem: One`: the node's text
        inline: Option<TextPattern>,
    },
}

/// One expected node and its expected children.
#[derive(Debug, Clone)]
pub struct TemplateNode {
    kind: TemplateKind,
    children: Vec<TemplateNode>,
}

/// An expected outline, parsed from the YAML-like text.
#[derive(Debug, Clone)]
pub struct Template {
    nodes: Vec<TemplateNode>,
}

const STATES: [&str; 6] = [
    "checked", "disabled", "expanded", "level", "pressed", "selected",
];

/// Parse one item's text (what follows `- `), without its children.
fn parse_item(rest: &str) -> Result<TemplateKind> {
    let rest = rest.trim();
    if let Some(t) = rest.strip_prefix("text:") {
        return Ok(TemplateKind::Text(TextPattern::parse(t)?));
    }
    if rest.starts_with('"') || rest.starts_with('/') {
        return Ok(TemplateKind::Text(TextPattern::parse(rest)?));
    }
    let chars: Vec<char> = rest.chars().collect();
    let mut i = 0;
    while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '-') {
        i += 1;
    }
    if i == 0 {
        bail!("expected a role, `text:` or a quoted text, found `{rest}`");
    }
    let role: String = chars[..i].iter().collect::<String>().to_ascii_lowercase();
    let mut name = None;
    let mut states = Vec::new();
    let mut inline = None;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        match c {
            '"' => {
                let start = i;
                i += 1;
                while i < chars.len() && chars[i] != '"' {
                    if chars[i] == '\\' {
                        i += 1;
                    }
                    i += 1;
                }
                if i >= chars.len() {
                    bail!("unclosed quote in `{rest}`");
                }
                i += 1;
                let q: String = chars[start..i].iter().collect();
                name = Some(TextPattern::parse(&q)?);
            }
            '/' => {
                let start = i + 1;
                i += 1;
                let mut in_class = false;
                while i < chars.len() && (chars[i] != '/' || in_class) {
                    match chars[i] {
                        '\\' => i += 1,
                        '[' => in_class = true,
                        ']' => in_class = false,
                        _ => {}
                    }
                    i += 1;
                }
                if i >= chars.len() {
                    bail!("unclosed /regex/ in `{rest}`");
                }
                let body: String = chars[start..i].iter().collect();
                i += 1;
                let fstart = i;
                while i < chars.len() && matches!(chars[i], 'i' | 's' | 'm') {
                    i += 1;
                }
                let flags: String = chars[fstart..i].iter().collect();
                name = Some(regex_pattern(&body, &flags)?);
            }
            '[' => {
                let start = i + 1;
                while i < chars.len() && chars[i] != ']' {
                    i += 1;
                }
                if i >= chars.len() {
                    bail!("unclosed [ in `{rest}`");
                }
                let inner: String = chars[start..i].iter().collect();
                i += 1;
                let (k, v) = match inner.split_once('=') {
                    Some((k, v)) => (k.trim().to_ascii_lowercase(), Some(v.trim().to_string())),
                    None => (inner.trim().to_ascii_lowercase(), None),
                };
                if !STATES.contains(&k.as_str()) {
                    bail!(
                        "unknown state [{k}] (known: {})",
                        STATES.map(|s| format!("[{s}]")).join(" ")
                    );
                }
                let v = v
                    .as_deref()
                    .map(|v| v.trim_matches('"').to_ascii_lowercase());
                let want = match (k.as_str(), v.as_deref()) {
                    ("level", Some(n)) => StateWant::Level(
                        n.parse()
                            .map_err(|_| anyhow!("[level={n}] needs a number"))?,
                    ),
                    ("level", None) => bail!("[level] needs a number: [level=2]"),
                    ("checked" | "pressed", None | Some("true")) => StateWant::Tri(Tri::True),
                    ("checked" | "pressed", Some("false")) => StateWant::Tri(Tri::False),
                    ("checked" | "pressed", Some("mixed")) => StateWant::Tri(Tri::Mixed),
                    (_, None | Some("true")) => StateWant::Bool(true),
                    (_, Some("false")) => StateWant::Bool(false),
                    (_, Some(v)) => bail!("[{k}={v}]: use true or false"),
                };
                states.push((k, want));
            }
            ':' => {
                let t: String = chars[i + 1..].iter().collect();
                if !t.trim().is_empty() {
                    inline = Some(TextPattern::parse(&t)?);
                }
                break;
            }
            _ => bail!(
                "unexpected `{}` in `{rest}` (a line looks like - role \"name\" [state]: text)",
                chars[i..].iter().collect::<String>()
            ),
        }
    }
    Ok(TemplateKind::Role {
        role,
        name,
        states,
        inline,
    })
}

impl Template {
    /// Parse an expected outline. Indentation is spaces (any consistent amount); blank lines
    /// and `#` comments are ignored.
    pub fn parse(text: &str) -> Result<Template> {
        let mut flat: Vec<(usize, TemplateKind, usize)> = Vec::new();
        for (n, line) in text.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if line.starts_with('\t') || line.trim_start_matches(' ').starts_with('\t') {
                bail!("line {}: indent with spaces, not tabs", n + 1);
            }
            let indent = line.len() - line.trim_start().len();
            let Some(rest) = trimmed.strip_prefix('-') else {
                bail!("line {}: each line starts with `- `: `{trimmed}`", n + 1);
            };
            let kind = parse_item(rest).map_err(|e| anyhow!("line {}: {e}", n + 1))?;
            flat.push((indent, kind, n + 1));
        }
        fn build(
            flat: &[(usize, TemplateKind, usize)],
            i: &mut usize,
            indent: usize,
        ) -> Vec<TemplateNode> {
            let mut out = Vec::new();
            while *i < flat.len() && flat[*i].0 >= indent {
                let (my, kind, _) = &flat[*i];
                *i += 1;
                let children = if *i < flat.len() && flat[*i].0 > *my {
                    let child_indent = flat[*i].0;
                    build(flat, i, child_indent)
                } else {
                    Vec::new()
                };
                out.push(TemplateNode {
                    kind: kind.clone(),
                    children,
                });
            }
            out
        }
        let base = flat.iter().map(|f| f.0).min().unwrap_or(0);
        let mut i = 0;
        let nodes = build(&flat, &mut i, base);
        Ok(Template { nodes })
    }

    /// Does `actual` contain this outline (see the module docs for the rules)?
    pub fn matches(&self, actual: &[AriaChild]) -> bool {
        if self.nodes.is_empty() {
            return true;
        }
        fn anywhere(t: &[TemplateNode], list: &[AriaChild]) -> bool {
            if contains_list(t, list) {
                return true;
            }
            list.iter().any(|c| match c {
                AriaChild::Node(n) => anywhere(t, &n.children),
                AriaChild::Text(_) => false,
            })
        }
        anywhere(&self.nodes, actual)
    }
}

/// The expected nodes appear among `actual`, in order (greedy: the earliest match for each is
/// never worse, since items match independently).
fn contains_list(t: &[TemplateNode], actual: &[AriaChild]) -> bool {
    let mut j = 0;
    for want in t {
        loop {
            if j >= actual.len() {
                return false;
            }
            let hit = node_matches(want, &actual[j]);
            j += 1;
            if hit {
                break;
            }
        }
    }
    true
}

/// All text of a node: its own text children, else everything under it, else its name.
fn text_of(n: &AriaNode) -> String {
    let own: Vec<&str> = n
        .children
        .iter()
        .filter_map(|c| match c {
            AriaChild::Text(t) => Some(t.as_str()),
            _ => None,
        })
        .collect();
    if !own.is_empty() {
        return own.join(" ");
    }
    fn all(c: &[AriaChild], out: &mut Vec<String>) {
        for k in c {
            match k {
                AriaChild::Text(t) => out.push(t.clone()),
                AriaChild::Node(n) => {
                    if n.children.is_empty() {
                        if !n.name.is_empty() {
                            out.push(n.name.clone());
                        }
                    } else {
                        all(&n.children, out);
                    }
                }
            }
        }
    }
    let mut v = Vec::new();
    all(&n.children, &mut v);
    if v.is_empty() {
        n.name.clone()
    } else {
        v.join(" ")
    }
}

fn tri_ok(want: Tri, have: Option<Tri>) -> bool {
    match want {
        Tri::False => matches!(have, None | Some(Tri::False)),
        w => have == Some(w),
    }
}

fn bool_ok(want: bool, have: Option<bool>) -> bool {
    if want {
        have == Some(true)
    } else {
        have != Some(true)
    }
}

fn header_matches(kind: &TemplateKind, a: &AriaChild) -> bool {
    match (kind, a) {
        (TemplateKind::Text(p), AriaChild::Text(t)) => p.matches(t),
        (
            TemplateKind::Role {
                role,
                name,
                states,
                inline,
            },
            AriaChild::Node(n),
        ) => {
            if *role != n.role {
                return false;
            }
            if let Some(p) = name
                && !p.matches(&n.name)
            {
                return false;
            }
            for (k, w) in states {
                let ok = match (k.as_str(), *w) {
                    ("checked", StateWant::Tri(t)) => tri_ok(t, n.checked),
                    ("pressed", StateWant::Tri(t)) => tri_ok(t, n.pressed),
                    ("expanded", StateWant::Bool(b)) => bool_ok(b, n.expanded),
                    ("selected", StateWant::Bool(b)) => bool_ok(b, n.selected),
                    ("disabled", StateWant::Bool(b)) => b == n.disabled,
                    ("level", StateWant::Level(l)) => n.level == Some(l),
                    _ => false,
                };
                if !ok {
                    return false;
                }
            }
            if let Some(p) = inline
                && !p.matches(&text_of(n))
            {
                return false;
            }
            true
        }
        _ => false,
    }
}

fn node_matches(t: &TemplateNode, a: &AriaChild) -> bool {
    if !header_matches(&t.kind, a) {
        return false;
    }
    match a {
        AriaChild::Node(n) => contains_list(&t.children, &n.children),
        AriaChild::Text(_) => t.children.is_empty(),
    }
}

// ---------- diff ----------

/// The node a rendered line describes (children left out), to compare it with a template line.
fn line_node(line: &str) -> Option<AriaChild> {
    let rest = line.trim().strip_prefix('-')?;
    match parse_item(rest).ok()? {
        TemplateKind::Text(TextPattern::Exact(t)) => Some(AriaChild::Text(t)),
        TemplateKind::Text(_) => None,
        TemplateKind::Role {
            role,
            name,
            states,
            inline,
        } => {
            let mut n = AriaNode {
                role,
                ..Default::default()
            };
            match name {
                Some(TextPattern::Exact(s)) => n.name = s,
                Some(_) => return None,
                None => {}
            }
            for (k, w) in states {
                match (k.as_str(), w) {
                    ("checked", StateWant::Tri(t)) => n.checked = Some(t),
                    ("pressed", StateWant::Tri(t)) => n.pressed = Some(t),
                    ("expanded", StateWant::Bool(b)) => n.expanded = Some(b),
                    ("selected", StateWant::Bool(b)) => n.selected = Some(b),
                    ("disabled", StateWant::Bool(b)) => n.disabled = b,
                    ("level", StateWant::Level(l)) => n.level = Some(l),
                    _ => {}
                }
            }
            if let Some(TextPattern::Exact(t)) = inline {
                n.children.push(AriaChild::Text(t));
            }
            Some(AriaChild::Node(n))
        }
    }
}

/// Whether an expected line and an actual line say the same thing (a `/regex/` or a left-out
/// state still counts as the same).
fn same_line(expected: &str, actual: &str) -> bool {
    if expected.trim() == actual.trim() {
        return true;
    }
    let (Some(rest), Some(a)) = (expected.trim().strip_prefix('-'), line_node(actual)) else {
        return false;
    };
    match parse_item(rest) {
        Ok(kind) => header_matches(&kind, &a),
        Err(_) => false,
    }
}

/// Remove the indentation every non-blank line shares.
fn dedent(text: &str) -> Vec<String> {
    let lines: Vec<&str> = text
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#'))
        .collect();
    let base = lines
        .iter()
        .map(|l| l.len() - l.trim_start().len())
        .min()
        .unwrap_or(0);
    lines
        .iter()
        .map(|l| l[base..].trim_end().to_string())
        .collect()
}

/// A line diff of the expected outline against the actual one: `  ` both, `- ` expected only,
/// `+ ` actual only. Lines count as the same when the expected one matches the actual one.
pub fn diff(expected: &str, actual: &str) -> String {
    let e = dedent(expected);
    let a = dedent(actual);
    let (n, m) = (e.len(), a.len());
    if n.saturating_mul(m) > 4_000_000 {
        let mut out = String::from("(too long to diff; expected, then actual)\n");
        for l in &e {
            out.push_str(&format!("- {l}\n"));
        }
        for l in &a {
            out.push_str(&format!("+ {l}\n"));
        }
        return out;
    }
    // longest common subsequence, from the end
    let mut lcs = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            lcs[i][j] = if same_line(&e[i], &a[j]) {
                lcs[i + 1][j + 1] + 1
            } else {
                lcs[i + 1][j].max(lcs[i][j + 1])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    let mut out = String::new();
    while i < n || j < m {
        if i < n && j < m && same_line(&e[i], &a[j]) {
            out.push_str(&format!("  {}\n", a[j]));
            i += 1;
            j += 1;
        } else if i < n && (j >= m || lcs[i + 1][j] >= lcs[i][j + 1]) {
            out.push_str(&format!("- {}\n", e[i]));
            i += 1;
        } else {
            out.push_str(&format!("+ {}\n", a[j]));
            j += 1;
        }
    }
    out
}

// ---------- snapshot files ----------

/// Where aria snapshot files live; mirrors [`crate::visual::ScreenshotOptions`].
#[derive(Debug, Clone)]
pub struct AriaSnapshotOptions {
    /// Default: `PNEUMATIC_SNAPSHOT_DIR` or `__screenshots__` (the screenshot baselines' folder).
    pub snapshot_dir: PathBuf,
    /// Where `<name>-actual.aria.yml` goes on a mismatch. Default: `PNEUMATIC_RESULTS_DIR` or
    /// `test-results`.
    pub results_dir: PathBuf,
    /// Write the current outline instead of comparing. Default: `PNEUMATIC_UPDATE_SNAPSHOTS=1`.
    pub update: bool,
}

impl Default for AriaSnapshotOptions {
    fn default() -> Self {
        let v = crate::visual::ScreenshotOptions::default();
        Self {
            snapshot_dir: v.snapshot_dir,
            results_dir: v.results_dir,
            update: v.update,
        }
    }
}

/// The file a snapshot name is kept in.
pub fn snapshot_path(name: &str, opts: &AriaSnapshotOptions) -> Result<PathBuf> {
    let base = name
        .strip_suffix(".aria.yml")
        .or_else(|| name.strip_suffix(".yml"))
        .unwrap_or(name);
    let clean = crate::visual::sanitize(base);
    if clean.is_empty() {
        bail!("aria snapshot name is empty");
    }
    Ok(opts.snapshot_dir.join(format!("{clean}.aria.yml")))
}

fn write(path: &Path, text: &str) -> Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    std::fs::write(path, text).with_context(|| format!("writing {}", path.display()))
}

/// What a snapshot file check decides, given the current outline.
#[derive(Debug)]
pub enum FileVerdict {
    /// the file was (re)written
    Written(PathBuf),
    /// the file's template, to compare with
    Compare(String, PathBuf),
}

/// Write or read the file for `name`: with `update`, or when it does not exist yet, the current
/// outline is written (a new file is an error for the caller to report, so a missing baseline
/// never passes silently).
pub fn file_verdict(name: &str, actual: &str, opts: &AriaSnapshotOptions) -> Result<FileVerdict> {
    let path = snapshot_path(name, opts)?;
    if opts.update || !path.exists() {
        write(&path, actual)?;
        return Ok(FileVerdict::Written(path));
    }
    let text =
        std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    Ok(FileVerdict::Compare(text, path))
}

/// Save the outline that did not match next to the other failure output.
pub fn write_actual(name: &str, actual: &str, opts: &AriaSnapshotOptions) -> Result<PathBuf> {
    let p = snapshot_path(name, opts)?;
    let file = p
        .file_name()
        .map(|f| f.to_string_lossy().replace(".aria.yml", "-actual.aria.yml"))
        .unwrap_or_else(|| "actual.aria.yml".into());
    let rel = p
        .strip_prefix(&opts.snapshot_dir)
        .ok()
        .and_then(|r| r.parent())
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let out = opts.results_dir.join(rel).join(file);
    write(&out, actual)?;
    Ok(out)
}

// ---------- in the browser ----------

impl Tab {
    /// The accessibility tree under the first match of `selector` (see [`crate::aria`]).
    pub async fn aria_tree(&self, selector: &str) -> Result<AriaTree> {
        let v = self
            .pneumatic_sel(selector, crate::frames::Reach::default(), |s| {
                format!("L.ariaTree({s})")
            })
            .await?;
        if let Some(e) = v.get("error").and_then(Value::as_str) {
            bail!("{e}");
        }
        Ok(AriaTree::from_json(&v))
    }

    /// The YAML-like accessibility outline under the first match of `selector`, like
    /// Playwright's `locator.aria_snapshot()`. Waits for the selector to match (up to the tab's
    /// timeout). See [`crate::aria`] for the format.
    pub async fn aria_snapshot(&self, selector: &str) -> Result<String> {
        let start = std::time::Instant::now();
        loop {
            let t = self.aria_tree(selector).await?;
            if t.count > 0 {
                return Ok(t.render());
            }
            if start.elapsed() >= self.timeout() {
                bail!(
                    "aria snapshot: no element matches `{selector}` after {}ms",
                    self.timeout().as_millis()
                );
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

/// Where an aria assertion's expected outline comes from.
pub(crate) enum Expected<'a> {
    Inline(&'a str),
    File(&'a str, &'a AriaSnapshotOptions),
}

/// The body of `expect(tab, sel).to_match_aria_snapshot(..)` and `..._file(..)`.
pub(crate) async fn expect_aria(
    tab: &Tab,
    selector: &str,
    negate: bool,
    timeout: Duration,
    message: Option<&str>,
    expected: Expected<'_>,
) -> Result<()> {
    let _busy = tab.begin_busy("expect", selector);
    let (template_text, file) = match expected {
        Expected::Inline(t) => (t.to_string(), None),
        Expected::File(name, opts) => {
            // the outline once the selector matches, to write or to compare with
            let actual = match crate::expect::poll(
                timeout,
                || tab.aria_tree(selector),
                |r| match r {
                    Ok(t) => t.count > 0,
                    Err(e) => crate::liveness::is_final(e),
                },
            )
            .await
            {
                Ok(r) => r?,
                Err((r, _)) => {
                    r?;
                    bail!(
                        "expect(`{selector}`) to match aria snapshot `{name}`: no element matches after {}ms",
                        timeout.as_millis()
                    );
                }
            };
            match file_verdict(name, &actual.render(), opts)? {
                FileVerdict::Written(p) if opts.update => {
                    tracing::info!("aria snapshot written: {}", p.display());
                    return Ok(());
                }
                FileVerdict::Written(p) => bail!(
                    "no aria snapshot `{name}` yet; wrote {}. Check it and run again",
                    p.display()
                ),
                FileVerdict::Compare(text, _) => (text, Some((name, opts))),
            }
        }
    };
    let template = Template::parse(&template_text)
        .map_err(|e| anyhow!("expected aria snapshot does not parse: {e}"))?;
    let r = crate::expect::poll(
        timeout,
        || tab.aria_tree(selector),
        |r| match r {
            Ok(t) => (t.count > 0 && template.matches(&t.nodes)) != negate,
            Err(e) => crate::liveness::is_final(e),
        },
    )
    .await;
    match r {
        Ok(Err(e)) => Err(e),
        Ok(_) => Ok(()),
        Err((last, _)) => {
            let lead = message.map(|m| format!("{m}\n")).unwrap_or_default();
            let body = match &last {
                Ok(t) if t.count == 0 => "  actual: no element matches".to_string(),
                Ok(t) if negate => format!(
                    "  actual (matches, but should not):\n{}",
                    indent(&t.render())
                ),
                Ok(t) => {
                    let rendered = t.render();
                    let saved = match file {
                        Some((name, opts)) => match write_actual(name, &rendered, opts) {
                            Ok(p) => format!("\n  actual outline written to {}", p.display()),
                            Err(e) => format!("\n  (could not save the actual outline: {e})"),
                        },
                        None => String::new(),
                    };
                    format!(
                        "  diff (- expected, + actual):\n{}{saved}",
                        indent(&diff(&template_text, &rendered))
                    )
                }
                Err(e) => format!("  actual: error: {e}"),
            };
            let what = match file {
                Some((name, _)) => format!("to match aria snapshot `{name}`"),
                None => "to match aria snapshot".into(),
            };
            let msg = format!(
                "{lead}expect(`{selector}`){} {what} failed after {}ms\n{body}",
                if negate { ".not" } else { "" },
                timeout.as_millis()
            );
            Err(tab.timeout_error("expect", selector, msg, None).await)
        }
    }
}

fn indent(s: &str) -> String {
    s.lines()
        .map(|l| format!("    {l}"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tree() -> Vec<AriaChild> {
        AriaTree::from_json(&json!({"count": 1, "nodes": [
            {"role": "navigation", "name": "Main", "children": [
                {"role": "list", "name": "", "children": [
                    {"role": "listitem", "name": "", "children": [
                        {"role": "link", "name": "Home", "children": []}]},
                    {"role": "listitem", "name": "", "children": [
                        {"role": "link", "name": "Ward 12", "children": []}]},
                    {"role": "listitem", "name": "", "children": ["Plain text"]}
                ]}
            ]},
            {"role": "heading", "name": "Orders", "level": 2, "children": []},
            {"role": "checkbox", "name": "Allergies", "checked": true, "children": []},
            {"role": "checkbox", "name": "Bloods", "checked": false, "children": []},
            {"role": "checkbox", "name": "All", "checked": "mixed", "children": []},
            {"role": "button", "name": "More", "expanded": false, "disabled": true, "children": []},
            {"role": "button", "name": "Bold", "pressed": true, "children": []},
            {"role": "textbox", "name": "Name", "children": ["Alice"]},
            "Hello: there",
            {"role": "tab", "name": "Vitals", "selected": true, "children": []}
        ]}))
        .nodes
    }

    #[test]
    fn renders_the_outline() {
        let r = render(&tree());
        assert_eq!(
            r,
            r#"- navigation "Main":
  - list:
    - listitem:
      - link "Home"
    - listitem:
      - link "Ward 12"
    - listitem: Plain text
- heading "Orders" [level=2]
- checkbox "Allergies" [checked]
- checkbox "Bloods"
- checkbox "All" [checked=mixed]
- button "More" [disabled] [expanded=false]
- button "Bold" [pressed]
- textbox "Name": Alice
- text: "Hello: there"
- tab "Vitals" [selected]
"#
        );
        assert_eq!(yaml_text("42"), "\"42\"");
        assert_eq!(yaml_text("true"), "\"true\"");
        assert_eq!(yaml_text("- x"), "\"- x\"");
        assert_eq!(yaml_text("plain words"), "plain words");
    }

    #[test]
    fn the_rendering_matches_itself() {
        let t = tree();
        let r = render(&t);
        assert!(Template::parse(&r).unwrap().matches(&t), "{r}");
    }

    fn ok(tpl: &str) -> bool {
        Template::parse(tpl).unwrap().matches(&tree())
    }

    #[test]
    fn partial_matching() {
        // children are a subsequence, in order
        assert!(ok(
            "- list:\n  - listitem:\n    - link \"Home\"\n  - listitem: Plain text"
        ));
        assert!(!ok(
            "- list:\n  - listitem: Plain text\n  - listitem:\n    - link \"Home\""
        ));
        // names and states left out are not checked
        assert!(ok("- checkbox \"Bloods\"\n- button"));
        assert!(ok("- heading [level=2]"));
        assert!(!ok("- heading [level=3]"));
        // states
        assert!(ok("- checkbox \"Allergies\" [checked]"));
        assert!(ok("- checkbox \"Bloods\" [checked=false]"));
        assert!(!ok("- checkbox \"Bloods\" [checked]"));
        assert!(ok("- checkbox [checked=mixed]"));
        assert!(ok("- button \"More\" [disabled] [expanded=false]"));
        assert!(!ok("- button \"More\" [expanded]"));
        assert!(ok("- button \"Bold\" [pressed=true]"));
        // a button with no pressed state counts as not pressed
        assert!(ok("- button \"More\" [pressed=false]"));
        assert!(ok("- tab [selected]"));
        // regex names, inline text, text nodes
        assert!(ok("- link /Ward \\d+/"));
        assert!(ok("- link /ward/i"));
        assert!(!ok("- link /ward/"));
        assert!(ok("- textbox \"Name\": Alice"));
        assert!(ok("- textbox \"Name\": /^Al/"));
        assert!(!ok("- textbox \"Name\": Bob"));
        assert!(ok("- text: \"Hello: there\""));
        assert!(ok("- listitem: Plain text"));
        // anywhere under the root, but a missing node fails
        assert!(ok("- listitem:\n  - link \"Ward 12\""));
        assert!(!ok("- link \"Discharge\""));
        // exact names, whitespace collapsed
        assert!(ok("- heading \"  Orders \""));
        assert!(!ok("- heading \"Order\""));
        // an empty template matches anything
        assert!(ok("# nothing\n"));
    }

    #[test]
    fn template_errors_are_readable() {
        let e = Template::parse("- button [shiny]").unwrap_err().to_string();
        assert!(
            e.contains("line 1") && e.contains("unknown state [shiny]"),
            "{e}"
        );
        let e = Template::parse("button").unwrap_err().to_string();
        assert!(e.contains("starts with `- `"), "{e}");
        let e = Template::parse("- link \"Home").unwrap_err().to_string();
        assert!(e.contains("unclosed quote"), "{e}");
        let e = Template::parse("- link /(/").unwrap_err().to_string();
        assert!(e.contains("bad regular expression"), "{e}");
        let e = Template::parse("- heading [level=x]")
            .unwrap_err()
            .to_string();
        assert!(e.contains("needs a number"), "{e}");
    }

    #[test]
    fn diff_marks_missing_and_extra_lines() {
        let actual = "- list:\n  - listitem: One\n  - listitem: Three\n";
        let d = diff(
            "\n      - list:\n        - listitem: One\n        - listitem: Two\n",
            actual,
        );
        assert_eq!(
            d,
            "  - list:\n    - listitem: One\n-   - listitem: Two\n+   - listitem: Three\n"
        );
        // a regex line or a left-out state is not reported as a difference
        let d = diff(
            "- link /Ward/\n- button \"More\"",
            "- link \"Ward 12\"\n- button \"More\" [disabled]",
        );
        assert!(
            !d.lines().any(|l| l.starts_with('-') || l.starts_with('+')),
            "{d}"
        );
    }

    #[test]
    fn snapshot_files_mirror_screenshot_baselines() {
        let dir = std::env::temp_dir().join(format!("pneumatic-aria-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut opts = AriaSnapshotOptions {
            snapshot_dir: dir.join("snaps"),
            results_dir: dir.join("results"),
            update: false,
        };
        // first run writes the file
        let v = file_verdict("menus/main", "- button \"A\"\n", &opts).unwrap();
        let p = match v {
            FileVerdict::Written(p) => p,
            other => panic!("{other:?}"),
        };
        assert!(p.ends_with("menus/main.aria.yml"));
        // then compares with it
        match file_verdict("menus/main.aria.yml", "- button \"B\"\n", &opts).unwrap() {
            FileVerdict::Compare(t, _) => assert_eq!(t, "- button \"A\"\n"),
            other => panic!("{other:?}"),
        }
        let a = write_actual("menus/main", "- button \"B\"\n", &opts).unwrap();
        assert!(a.ends_with("menus/main-actual.aria.yml"), "{}", a.display());
        // update rewrites it
        opts.update = true;
        file_verdict("menus/main", "- button \"B\"\n", &opts).unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "- button \"B\"\n");
        assert!(snapshot_path("../..", &opts).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
