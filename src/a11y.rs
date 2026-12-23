//! Accessibility scan with axe-core (the engine behind axe-playwright and @axe-core/playwright),
//! injected into the page and run in place. axe-core is bundled from `vendor/axe.min.js`
//! (MPL-2.0).

use serde::{Deserialize, Serialize};

use crate::tab::Tab;

pub const AXE_JS: &str = include_str!("../vendor/axe.min.js");

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct A11yOptions {
    /// axe tags to run, e.g. `wcag2a`, `wcag2aa`, `wcag21aa`, `wcag22aa`, `best-practice`.
    /// Empty = axe's default rule set.
    pub tags: Vec<String>,
    /// Only scan inside these selectors (empty = whole page).
    pub include: Vec<String>,
    /// Skip these selectors (third-party widgets you do not own, for example).
    pub exclude: Vec<String>,
    /// Rule ids to turn off, e.g. `color-contrast` while the design system is being fixed.
    pub disable_rules: Vec<String>,
}

impl A11yOptions {
    /// WCAG 2.1 A and AA, a common accessibility target.
    pub fn wcag21aa() -> Self {
        Self {
            tags: ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa"]
                .map(String::from)
                .to_vec(),
            ..Default::default()
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Impact {
    Minor,
    Moderate,
    Serious,
    Critical,
}

impl Impact {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s.to_ascii_lowercase().as_str() {
            "minor" => Impact::Minor,
            "moderate" => Impact::Moderate,
            "serious" => Impact::Serious,
            "critical" => Impact::Critical,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct A11yNode {
    pub target: serde_json::Value,
    pub html: String,
    #[serde(default, rename = "failureSummary")]
    pub failure_summary: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Violation {
    pub id: String,
    pub impact: Option<Impact>,
    pub description: String,
    pub help: String,
    #[serde(rename = "helpUrl")]
    pub help_url: String,
    pub tags: Vec<String>,
    #[serde(rename = "nodeCount")]
    pub node_count: usize,
    pub nodes: Vec<A11yNode>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Incomplete {
    pub id: String,
    pub impact: Option<Impact>,
    pub help: String,
    #[serde(rename = "nodeCount")]
    pub node_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct A11yReport {
    pub url: String,
    #[serde(rename = "axeVersion")]
    pub axe_version: String,
    pub violations: Vec<Violation>,
    /// Checks axe could not decide (needs a person to look).
    pub incomplete: Vec<Incomplete>,
}

impl A11yReport {
    pub fn count_at_least(&self, i: Impact) -> usize {
        self.violations
            .iter()
            .filter(|v| v.impact.is_some_and(|x| x >= i))
            .count()
    }

    /// Fail a test when any violation has this impact or worse.
    pub fn assert_below(&self, i: Impact) -> anyhow::Result<()> {
        let bad: Vec<&Violation> = self
            .violations
            .iter()
            .filter(|v| v.impact.is_some_and(|x| x >= i))
            .collect();
        if bad.is_empty() {
            return Ok(());
        }
        let list = bad
            .iter()
            .map(|v| {
                format!(
                    "[{:?}] {} ({} element(s)): {}",
                    v.impact.unwrap_or(Impact::Minor),
                    v.id,
                    v.node_count,
                    v.help
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        anyhow::bail!(
            "{} accessibility violation(s) at {:?} or worse:\n{list}",
            bad.len(),
            i
        )
    }

    pub fn to_markdown(&self) -> String {
        let mut out = format!(
            "# Accessibility (axe-core {}) for {}\n\n{} violation(s), {} check(s) need a manual look.\n\n",
            self.axe_version,
            self.url,
            self.violations.len(),
            self.incomplete.len()
        );
        if !self.violations.is_empty() {
            out.push_str("| Impact | Rule | Elements | Help |\n|---|---|---|---|\n");
            let mut v: Vec<&Violation> = self.violations.iter().collect();
            v.sort_by_key(|x| std::cmp::Reverse(x.impact));
            for x in v {
                out.push_str(&format!(
                    "| {} | {} | {} | [{}]({}) |\n",
                    x.impact.map(|i| format!("{i:?}")).unwrap_or_default(),
                    x.id,
                    x.node_count,
                    x.help.replace('|', "\\|"),
                    x.help_url
                ));
            }
        }
        out
    }
}

/// Inject axe-core (once per document) and run it.
pub async fn scan(tab: &Tab, opts: &A11yOptions) -> anyhow::Result<A11yReport> {
    let present = tab
        .eval("typeof window.axe === 'object' && typeof window.axe.run === 'function'")
        .await?;
    if present.as_bool() != Some(true) {
        tab.eval(AXE_JS).await?;
    }
    let context = if opts.include.is_empty() && opts.exclude.is_empty() {
        "document".to_string()
    } else {
        let inc: Vec<Vec<&String>> = opts.include.iter().map(|s| vec![s]).collect();
        let exc: Vec<Vec<&String>> = opts.exclude.iter().map(|s| vec![s]).collect();
        let mut o = serde_json::Map::new();
        if !inc.is_empty() {
            o.insert("include".into(), serde_json::to_value(inc)?);
        }
        if !exc.is_empty() {
            o.insert("exclude".into(), serde_json::to_value(exc)?);
        }
        serde_json::Value::Object(o).to_string()
    };
    let mut options = serde_json::json!({ "resultTypes": ["violations", "incomplete"] });
    if !opts.tags.is_empty() {
        options["runOnly"] = serde_json::json!({ "type": "tag", "values": opts.tags });
    }
    if !opts.disable_rules.is_empty() {
        let rules: serde_json::Map<String, serde_json::Value> = opts
            .disable_rules
            .iter()
            .map(|r| (r.clone(), serde_json::json!({ "enabled": false })))
            .collect();
        options["rules"] = serde_json::Value::Object(rules);
    }
    let script = format!(
        r#"(async () => {{
  const r = await axe.run({context}, {options});
  const node = n => ({{ target: n.target, html: (n.html || '').slice(0, 300), failureSummary: n.failureSummary || null }});
  return {{
    url: r.url,
    axeVersion: r.testEngine && r.testEngine.version || '',
    violations: r.violations.map(v => ({{ id: v.id, impact: v.impact || null, description: v.description, help: v.help,
      helpUrl: v.helpUrl, tags: v.tags, nodeCount: v.nodes.length, nodes: v.nodes.slice(0, 20).map(node) }})),
    incomplete: r.incomplete.map(v => ({{ id: v.id, impact: v.impact || null, help: v.help, nodeCount: v.nodes.length }})),
  }};
}})()"#
    );
    let v = tab.eval(&script).await?;
    Ok(serde_json::from_value(v)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_axe_shape_and_asserts() {
        let v = serde_json::json!({
            "url": "http://x", "axeVersion": "4.14.1",
            "violations": [
                {"id": "label", "impact": "critical", "description": "d", "help": "Form elements must have labels",
                 "helpUrl": "https://dequeuniversity.com/rules/axe/4.14/label", "tags": ["wcag2a"], "nodeCount": 2,
                 "nodes": [{"target": ["#name"], "html": "<input id=name>", "failureSummary": "Fix any"}]},
                {"id": "region", "impact": "moderate", "description": "d", "help": "h", "helpUrl": "u", "tags": [], "nodeCount": 1, "nodes": []}
            ],
            "incomplete": [{"id": "color-contrast", "impact": "serious", "help": "h", "nodeCount": 3}]
        });
        let r: A11yReport = serde_json::from_value(v).unwrap();
        assert_eq!(r.count_at_least(Impact::Serious), 1);
        assert!(r.assert_below(Impact::Critical).is_err());
        assert!(r.to_markdown().contains("| Critical | label | 2 |"));
        assert!(AXE_JS.len() > 100_000);
    }
}
