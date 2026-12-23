//! Is each thing where it should be? Visible, inside its container or the viewport, above or
//! left of another element, not overlapping its neighbours, not cut off by a parent that hides
//! overflow, and text not truncated.
//!
//! The page helper `layoutFacts` measures every element the rules name (bounding boxes,
//! visibility, which ancestor clips it, whether its text overflows); [`evaluate`] then checks
//! the rules against those facts. Keeping the judging in Rust means it is tested without a
//! browser, using facts recorded as JSON.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    pub fn right(&self) -> f64 {
        self.x + self.w
    }
    pub fn bottom(&self) -> f64 {
        self.y + self.h
    }
    pub fn contains(&self, o: &Rect, tol: f64) -> bool {
        o.x >= self.x - tol
            && o.y >= self.y - tol
            && o.right() <= self.right() + tol
            && o.bottom() <= self.bottom() + tol
    }
    /// overlapping area, 0 when they only touch
    pub fn overlap(&self, o: &Rect) -> f64 {
        let w = self.right().min(o.right()) - self.x.max(o.x);
        let h = self.bottom().min(o.bottom()) - self.y.max(o.y);
        if w > 0.0 && h > 0.0 { w * h } else { 0.0 }
    }
}

/// What the page reported for one matched element.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ElementFacts {
    pub rect: Rect,
    pub visible: bool,
    /// css path of an ancestor with `overflow` other than visible that cuts this element off
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clipped_by: Option<String>,
    /// the element's own text is wider or taller than its box (cut off or ellipsised)
    #[serde(default)]
    pub text_overflow: bool,
    /// css path of the element, for reports
    #[serde(default)]
    pub path: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LayoutFacts {
    pub viewport: Rect,
    /// selector -> its matches, in document order
    pub elements: BTreeMap<String, Vec<ElementFacts>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Relation {
    Above,
    Below,
    LeftOf,
    RightOf,
    AlignedLeft,
    AlignedTop,
    AlignedRight,
    AlignedBottom,
}

impl Relation {
    pub fn parse(s: &str) -> Result<Self> {
        Ok(
            match s
                .trim()
                .to_ascii_lowercase()
                .replace(['-', ' '], "_")
                .as_str()
            {
                "above" => Self::Above,
                "below" => Self::Below,
                "left_of" | "left" => Self::LeftOf,
                "right_of" | "right" => Self::RightOf,
                "aligned_left" => Self::AlignedLeft,
                "aligned_top" => Self::AlignedTop,
                "aligned_right" => Self::AlignedRight,
                "aligned_bottom" => Self::AlignedBottom,
                other => bail!(
                    "unknown relation `{other}` (above, below, left_of, right_of, aligned_left, aligned_top, aligned_right, aligned_bottom)"
                ),
            },
        )
    }
    fn words(&self) -> &'static str {
        match self {
            Self::Above => "above",
            Self::Below => "below",
            Self::LeftOf => "left of",
            Self::RightOf => "right of",
            Self::AlignedLeft => "left-aligned with",
            Self::AlignedTop => "top-aligned with",
            Self::AlignedRight => "right-aligned with",
            Self::AlignedBottom => "bottom-aligned with",
        }
    }
    fn holds(&self, a: &Rect, b: &Rect, tol: f64) -> bool {
        match self {
            Self::Above => a.bottom() <= b.y + tol,
            Self::Below => a.y >= b.bottom() - tol,
            Self::LeftOf => a.right() <= b.x + tol,
            Self::RightOf => a.x >= b.right() - tol,
            Self::AlignedLeft => (a.x - b.x).abs() <= tol,
            Self::AlignedTop => (a.y - b.y).abs() <= tol,
            Self::AlignedRight => (a.right() - b.right()).abs() <= tol,
            Self::AlignedBottom => (a.bottom() - b.bottom()).abs() <= tol,
        }
    }
}

fn two() -> f64 {
    2.0
}

/// One layout rule. In JSON: `{"check":"inside","target":"#save","container":"#toolbar"}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "check", rename_all = "snake_case")]
pub enum LayoutRule {
    /// every match is visible (displayed, not hidden, non-zero size, not transparent)
    Visible { target: String },
    /// every match lies inside the viewport
    InViewport { target: String },
    /// every match lies inside the (first) container
    Inside {
        target: String,
        container: String,
        #[serde(default = "two")]
        tolerance: f64,
    },
    /// every match stands in this relation to the (first) other element
    Position {
        target: String,
        relation: Relation,
        other: String,
        #[serde(default = "two")]
        tolerance: f64,
    },
    /// no two elements among all matches of these selectors overlap
    NoOverlap {
        targets: Vec<String>,
        #[serde(default = "two")]
        tolerance: f64,
    },
    /// no match is cut off by an ancestor or has overflowing text
    NotClipped { target: String },
}

impl LayoutRule {
    /// Every selector the page must measure.
    pub fn selectors(&self) -> Vec<String> {
        match self {
            Self::Visible { target }
            | Self::InViewport { target }
            | Self::NotClipped { target } => vec![target.clone()],
            Self::Inside {
                target, container, ..
            } => vec![target.clone(), container.clone()],
            Self::Position { target, other, .. } => vec![target.clone(), other.clone()],
            Self::NoOverlap { targets, .. } => targets.clone(),
        }
    }
}

pub fn all_selectors(rules: &[LayoutRule]) -> Vec<String> {
    let mut seen = BTreeSet::new();
    rules
        .iter()
        .flat_map(|r| r.selectors())
        .filter(|s| seen.insert(s.clone()))
        .collect()
}

/// A rules file: a JSON list of [`LayoutRule`] or `{ "rules": [...] }`.
pub fn rules_from_json(s: &str) -> Result<Vec<LayoutRule>> {
    let v: serde_json::Value = serde_json::from_str(s)?;
    let list = match v {
        serde_json::Value::Object(mut o) if o.contains_key("rules") => o.remove("rules").unwrap(),
        other => other,
    };
    Ok(serde_json::from_value(list)?)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LayoutIssue {
    /// `visible`, `in_viewport`, `inside`, `position`, `no_overlap`, `not_clipped`, `missing`
    pub check: String,
    pub target: String,
    /// the matched element (css path), when known
    pub element: String,
    pub problem: String,
}

fn r(rect: &Rect) -> String {
    format!("{:.0},{:.0} {:.0}x{:.0}", rect.x, rect.y, rect.w, rect.h)
}

fn name(sel: &str, i: usize, e: &ElementFacts, n: usize) -> String {
    if !e.path.is_empty() {
        e.path.clone()
    } else if n > 1 {
        format!("{sel} (match {})", i + 1)
    } else {
        sel.to_string()
    }
}

/// Check rules against measured facts.
pub fn evaluate(rules: &[LayoutRule], facts: &LayoutFacts) -> Vec<LayoutIssue> {
    let mut out = Vec::new();
    let get = |sel: &str, out: &mut Vec<LayoutIssue>, check: &str| -> Option<Vec<ElementFacts>> {
        match facts.elements.get(sel) {
            Some(v) if !v.is_empty() => Some(v.clone()),
            _ => {
                out.push(LayoutIssue {
                    check: check.into(),
                    target: sel.into(),
                    element: String::new(),
                    problem: format!("nothing matches {sel}"),
                });
                None
            }
        }
    };
    for rule in rules {
        match rule {
            LayoutRule::Visible { target } => {
                let Some(els) = get(target, &mut out, "visible") else {
                    continue;
                };
                for (i, e) in els.iter().enumerate() {
                    if !e.visible {
                        out.push(LayoutIssue {
                            check: "visible".into(),
                            target: target.clone(),
                            element: name(target, i, e, els.len()),
                            problem: "is not visible".into(),
                        });
                    }
                }
            }
            LayoutRule::InViewport { target } => {
                let Some(els) = get(target, &mut out, "in_viewport") else {
                    continue;
                };
                for (i, e) in els.iter().enumerate() {
                    if !facts.viewport.contains(&e.rect, 0.5) {
                        out.push(LayoutIssue {
                            check: "in_viewport".into(),
                            target: target.clone(),
                            element: name(target, i, e, els.len()),
                            problem: format!(
                                "at {} is outside the viewport {}",
                                r(&e.rect),
                                r(&facts.viewport)
                            ),
                        });
                    }
                }
            }
            LayoutRule::Inside {
                target,
                container,
                tolerance,
            } => {
                let (Some(els), Some(cs)) = (
                    get(target, &mut out, "inside"),
                    get(container, &mut out, "inside"),
                ) else {
                    continue;
                };
                let c = &cs[0];
                for (i, e) in els.iter().enumerate() {
                    if !c.rect.contains(&e.rect, *tolerance) {
                        out.push(LayoutIssue {
                            check: "inside".into(),
                            target: target.clone(),
                            element: name(target, i, e, els.len()),
                            problem: format!(
                                "at {} sticks out of {container} at {}",
                                r(&e.rect),
                                r(&c.rect)
                            ),
                        });
                    }
                }
            }
            LayoutRule::Position {
                target,
                relation,
                other,
                tolerance,
            } => {
                let (Some(els), Some(os)) = (
                    get(target, &mut out, "position"),
                    get(other, &mut out, "position"),
                ) else {
                    continue;
                };
                let o = &os[0];
                for (i, e) in els.iter().enumerate() {
                    if !relation.holds(&e.rect, &o.rect, *tolerance) {
                        out.push(LayoutIssue {
                            check: "position".into(),
                            target: target.clone(),
                            element: name(target, i, e, els.len()),
                            problem: format!(
                                "at {} is not {} {other} at {}",
                                r(&e.rect),
                                relation.words(),
                                r(&o.rect)
                            ),
                        });
                    }
                }
            }
            LayoutRule::NoOverlap { targets, tolerance } => {
                let mut all: Vec<(String, ElementFacts)> = Vec::new();
                for t in targets {
                    let Some(els) = get(t, &mut out, "no_overlap") else {
                        continue;
                    };
                    let n = els.len();
                    for (i, e) in els.into_iter().enumerate() {
                        if e.visible {
                            all.push((name(t, i, &e, n), e));
                        }
                    }
                }
                for a in 0..all.len() {
                    for b in a + 1..all.len() {
                        let (na, ea) = &all[a];
                        let (nb, eb) = &all[b];
                        // a parent and its child overlap by design
                        if na == nb
                            || ea.rect.contains(&eb.rect, 0.0)
                            || eb.rect.contains(&ea.rect, 0.0)
                        {
                            continue;
                        }
                        let area = ea.rect.overlap(&eb.rect);
                        if area > tolerance * tolerance {
                            out.push(LayoutIssue {
                                check: "no_overlap".into(),
                                target: targets.join(", "),
                                element: na.clone(),
                                problem: format!(
                                    "overlaps {nb} by {area:.0} px\u{b2} ({} and {})",
                                    r(&ea.rect),
                                    r(&eb.rect)
                                ),
                            });
                        }
                    }
                }
            }
            LayoutRule::NotClipped { target } => {
                let Some(els) = get(target, &mut out, "not_clipped") else {
                    continue;
                };
                for (i, e) in els.iter().enumerate() {
                    if let Some(by) = &e.clipped_by {
                        out.push(LayoutIssue {
                            check: "not_clipped".into(),
                            target: target.clone(),
                            element: name(target, i, e, els.len()),
                            problem: format!("is cut off by {by}"),
                        });
                    } else if e.text_overflow {
                        out.push(LayoutIssue {
                            check: "not_clipped".into(),
                            target: target.clone(),
                            element: name(target, i, e, els.len()),
                            problem: "text does not fit its box (truncated)".into(),
                        });
                    }
                }
            }
        }
    }
    out
}

pub fn summary(issues: &[LayoutIssue]) -> String {
    let mut s = format!(
        "{} layout issue{}",
        issues.len(),
        if issues.len() == 1 { "" } else { "s" }
    );
    for i in issues {
        s.push_str(&format!(
            "\n  {} {}: {}",
            i.check,
            if i.element.is_empty() {
                &i.target
            } else {
                &i.element
            },
            i.problem
        ));
    }
    s
}

pub fn to_findings(issues: &[LayoutIssue], url: &str) -> Vec<crate::security::Finding> {
    issues
        .iter()
        .map(|i| crate::security::Finding {
            id: format!("layout.{}", i.check),
            severity: crate::security::Severity::Low,
            title: format!(
                "{} {}",
                if i.element.is_empty() {
                    &i.target
                } else {
                    &i.element
                },
                i.problem
            ),
            detail: format!("Layout rule `{}` for {}.", i.check, i.target),
            evidence: i.element.clone(),
            url: url.to_string(),
        })
        .collect()
}

/// Measure what the rules need on a tab.
pub async fn facts(tab: &crate::tab::Tab, selectors: &[String]) -> Result<LayoutFacts> {
    let v = tab
        .helpers(&format!(
            "L.layoutFacts({})",
            serde_json::to_string(selectors)?
        ))
        .await?;
    Ok(serde_json::from_value(v)?)
}

/// Measure and check.
pub async fn check(tab: &crate::tab::Tab, rules: &[LayoutRule]) -> Result<Vec<LayoutIssue>> {
    let f = facts(tab, &all_selectors(rules)).await?;
    Ok(evaluate(rules, &f))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn el(x: f64, y: f64, w: f64, h: f64) -> ElementFacts {
        ElementFacts {
            rect: Rect { x, y, w, h },
            visible: true,
            ..Default::default()
        }
    }

    fn facts(items: &[(&str, Vec<ElementFacts>)]) -> LayoutFacts {
        LayoutFacts {
            viewport: Rect {
                x: 0.0,
                y: 0.0,
                w: 800.0,
                h: 600.0,
            },
            elements: items
                .iter()
                .map(|(k, v)| (k.to_string(), v.clone()))
                .collect(),
        }
    }

    #[test]
    fn each_rule() {
        let mut hidden = el(0.0, 0.0, 10.0, 10.0);
        hidden.visible = false;
        let mut clipped = el(0.0, 0.0, 10.0, 10.0);
        clipped.clipped_by = Some("div.card".into());
        let mut trunc = el(0.0, 0.0, 10.0, 10.0);
        trunc.text_overflow = true;
        let f = facts(&[
            ("#bar", vec![el(0.0, 0.0, 800.0, 50.0)]),
            ("#save", vec![el(10.0, 10.0, 80.0, 30.0)]),
            ("#out", vec![el(780.0, 10.0, 80.0, 30.0)]),
            ("#gone", vec![hidden]),
            ("#title", vec![el(10.0, 60.0, 200.0, 30.0)]),
            ("#a", vec![el(10.0, 100.0, 100.0, 40.0)]),
            ("#b", vec![el(50.0, 120.0, 100.0, 40.0)]),
            ("#clip", vec![clipped, trunc]),
        ]);
        let rules = rules_from_json(
            r##"[{"check":"visible","target":"#save"},
                 {"check":"visible","target":"#gone"},
                 {"check":"in_viewport","target":"#out"},
                 {"check":"inside","target":"#save","container":"#bar"},
                 {"check":"inside","target":"#out","container":"#bar"},
                 {"check":"position","target":"#bar","relation":"above","other":"#title"},
                 {"check":"position","target":"#title","relation":"above","other":"#bar"},
                 {"check":"position","target":"#save","relation":"aligned_left","other":"#title"},
                 {"check":"no_overlap","targets":["#a","#b","#title"]},
                 {"check":"not_clipped","target":"#clip"},
                 {"check":"visible","target":"#missing"}]"##,
        )
        .unwrap();
        let issues = evaluate(&rules, &f);
        let checks: Vec<&str> = issues.iter().map(|i| i.check.as_str()).collect();
        assert_eq!(
            checks,
            [
                "visible",
                "in_viewport",
                "inside",
                "position",
                "no_overlap",
                "not_clipped",
                "not_clipped",
                "visible"
            ],
            "{}",
            summary(&issues)
        );
        assert!(issues[4].problem.contains("overlaps #b"));
        assert!(issues[5].problem.contains("cut off by div.card"));
        assert!(issues[7].problem.contains("nothing matches"));
        assert_eq!(all_selectors(&rules).len(), 9);
    }

    #[test]
    fn parent_child_do_not_count_as_overlap() {
        let f = facts(&[
            ("section", vec![el(0.0, 0.0, 300.0, 300.0)]),
            (
                "button",
                vec![el(10.0, 10.0, 50.0, 20.0), el(70.0, 10.0, 50.0, 20.0)],
            ),
        ]);
        let rules = vec![LayoutRule::NoOverlap {
            targets: vec!["section".into(), "button".into()],
            tolerance: 2.0,
        }];
        assert!(evaluate(&rules, &f).is_empty());
        assert!(Relation::parse("left-of").is_ok());
        assert!(Relation::parse("diagonal").is_err());
    }
}
