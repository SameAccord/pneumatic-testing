//! Finding a ticket's acceptance criteria in its Markdown text.
//!
//! In order: a field meant for them (Jira custom field "Acceptance Criteria", set with
//! `JIRA_ACCEPTANCE_FIELD` or found by its name), else a section of the description under a
//! heading like "Acceptance criteria", "AC" or "Definition of done", else Gherkin scenarios
//! (Given / When / Then) anywhere in the description. Each list item, scenario or paragraph is
//! one criterion. When none is found the list is empty and the agent writes criteria from the
//! ticket, marked as its own.

use serde::{Deserialize, Serialize};

/// Where the criteria came from.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "detail")]
pub enum CriteriaSource {
    /// a field of the ticket, by name
    Field(String),
    /// a section of the description, by its heading
    Section(String),
    /// Given/When/Then scenarios in the description
    Gherkin,
    /// nothing found
    #[default]
    None,
}

/// The criteria in `text` taken as a whole (the content of a field meant for them).
pub fn items(text: &str) -> Vec<String> {
    let lines: Vec<&str> = text.lines().collect();
    items_of(&lines)
}

/// The criteria in a description: a section under an acceptance heading, or Gherkin
/// scenarios. `None` when there are none.
pub fn from_description(md: &str) -> Option<(Vec<String>, CriteriaSource)> {
    let lines: Vec<&str> = md.lines().collect();
    for (i, l) in lines.iter().enumerate() {
        let Some((title, level)) = heading(l) else {
            continue;
        };
        if !is_acceptance_title(&title) {
            continue;
        }
        let end = lines[i + 1..]
            .iter()
            .position(|l| heading(l).is_some_and(|(_, lv)| lv <= level))
            .map(|p| i + 1 + p)
            .unwrap_or(lines.len());
        let found = items_of(&lines[i + 1..end]);
        if !found.is_empty() {
            return Some((found, CriteriaSource::Section(title)));
        }
    }
    let g = gherkin(&lines);
    if !g.is_empty() {
        return Some((g, CriteriaSource::Gherkin));
    }
    None
}

/// A heading line: `## Title`, `**Title**` alone on a line, or `Title:` (short, no sentence).
/// Returns its text and level (Markdown level; bold and colon headings count as level 7, so any
/// real heading ends their section, and the next bold/colon heading does too).
fn heading(l: &str) -> Option<(String, usize)> {
    let t = l.trim();
    if t.starts_with('#') {
        let level = t.chars().take_while(|c| *c == '#').count();
        let rest = t[level..].trim();
        if level <= 6 && !rest.is_empty() && t[level..].starts_with(' ') {
            return Some((clean_title(rest), level));
        }
    }
    if t.len() > 4 && t.starts_with("**") && t.ends_with("**") && !t[2..t.len() - 2].contains("**")
    {
        return Some((clean_title(&t[2..t.len() - 2]), 7));
    }
    if let Some(rest) = t.strip_suffix(':')
        && !rest.is_empty()
        && rest.len() <= 40
        && !rest.starts_with(['-', '*', '>', '|'])
        && !rest.chars().next().is_some_and(|c| c.is_ascii_digit())
        && rest.split_whitespace().count() <= 5
    {
        return Some((clean_title(rest), 7));
    }
    None
}

fn clean_title(s: &str) -> String {
    s.trim()
        .trim_matches(|c: char| c == '*' || c == '_' || c == ':')
        .trim()
        .to_string()
}

fn is_acceptance_title(t: &str) -> bool {
    let l = t.to_ascii_lowercase();
    l.contains("acceptance")
        || l == "ac"
        || l == "acs"
        || l.starts_with("ac ")
        || l.contains("definition of done")
        || l == "dod"
        || l.contains("success criteria")
        || l == "expected behaviour"
        || l == "expected behavior"
        || l.contains("requirements")
}

/// List items (with their indented continuation lines), else Gherkin scenarios, else
/// paragraphs.
fn items_of(lines: &[&str]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut list_indent: Option<usize> = None;
    for l in lines {
        let indent = l.len() - l.trim_start().len();
        let t = l.trim();
        if let Some(item) = list_item(t) {
            match list_indent {
                // a nested item belongs to its parent
                Some(base) if indent > base => {
                    if let Some(last) = out.last_mut() {
                        last.push_str("; ");
                        last.push_str(&item);
                    }
                }
                _ => {
                    list_indent = Some(indent);
                    out.push(item);
                }
            }
        } else if !t.is_empty()
            && list_indent.is_some_and(|b| indent > b)
            && let Some(last) = out.last_mut()
        {
            last.push(' ');
            last.push_str(t);
        }
    }
    if !out.is_empty() {
        return out;
    }
    let g = gherkin(lines);
    if !g.is_empty() {
        return g;
    }
    // paragraphs
    let mut para = String::new();
    for l in lines {
        let t = l.trim();
        if t.is_empty() || heading(t).is_some() {
            if !para.is_empty() {
                out.push(std::mem::take(&mut para));
            }
            continue;
        }
        if t.starts_with("```") || t.starts_with('|') || t.starts_with("![") {
            continue;
        }
        if !para.is_empty() {
            para.push(' ');
        }
        para.push_str(t);
    }
    if !para.is_empty() {
        out.push(para);
    }
    out
}

/// `- x`, `* x`, `1. x`, `1) x`, `- [ ] x` to `x`.
fn list_item(t: &str) -> Option<String> {
    let rest = if let Some(r) = t.strip_prefix("- ").or_else(|| t.strip_prefix("* ")) {
        r
    } else {
        let digits = t.chars().take_while(|c| c.is_ascii_digit()).count();
        if digits == 0 || digits > 3 {
            return None;
        }
        let r = &t[digits..];
        r.strip_prefix(". ").or_else(|| r.strip_prefix(") "))?
    };
    let rest = rest
        .strip_prefix("[ ] ")
        .or_else(|| rest.strip_prefix("[x] "))
        .or_else(|| rest.strip_prefix("[X] "))
        .unwrap_or(rest)
        .trim();
    (!rest.is_empty()).then(|| rest.to_string())
}

const GHERKIN_STEPS: &[&str] = &["given ", "when ", "then ", "and ", "but "];

/// Scenarios: a "Scenario:" line (or a first Given) starts one; its steps follow.
fn gherkin(lines: &[&str]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut cur: Option<String> = None;
    let mut has_then = false;
    let finish = |cur: &mut Option<String>, has_then: &mut bool, out: &mut Vec<String>| {
        if let Some(c) = cur.take()
            && *has_then
        {
            out.push(c);
        }
        *has_then = false;
    };
    for l in lines {
        let t = l
            .trim()
            .trim_start_matches(['-', '*', '>'])
            .trim()
            .replace("**", "");
        let low = t.to_ascii_lowercase();
        if low.starts_with("scenario") && t.contains(':') {
            finish(&mut cur, &mut has_then, &mut out);
            cur = Some(t.to_string());
        } else if GHERKIN_STEPS.iter().any(|s| low.starts_with(s)) {
            if low.starts_with("given ") && cur.as_ref().is_some_and(|_| has_then) {
                finish(&mut cur, &mut has_then, &mut out);
            }
            if low.starts_with("then ") {
                has_then = true;
            }
            match &mut cur {
                Some(c) => {
                    c.push_str(if c.ends_with(':') { " " } else { "; " });
                    c.push_str(&t);
                }
                None if low.starts_with("given ") => cur = Some(t.to_string()),
                None => {}
            }
        }
    }
    finish(&mut cur, &mut has_then, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn section_under_a_heading_with_nested_items() {
        let md = "Intro text.\n\n## Acceptance criteria\n\n- Nurse sees the banner\n  - with the MRN\n- Save is disabled\n  until the form is valid\n\n## Notes\n\n- not a criterion";
        let (items, src) = from_description(md).unwrap();
        assert_eq!(
            items,
            [
                "Nurse sees the banner; with the MRN",
                "Save is disabled until the form is valid"
            ]
        );
        assert_eq!(src, CriteriaSource::Section("Acceptance criteria".into()));
    }

    #[test]
    fn bold_and_colon_headings_and_numbering() {
        let (items, _) =
            from_description("**AC**\n1. one\n2) two\n\n**Out of scope**\n- other").unwrap();
        assert_eq!(items, ["one", "two"]);
        let (items, src) =
            from_description("Definition of Done:\n- [ ] tested\n- [x] reviewed\nOther:\n- x")
                .unwrap();
        assert_eq!(items, ["tested", "reviewed"]);
        assert_eq!(src, CriteriaSource::Section("Definition of Done".into()));
    }

    #[test]
    fn gherkin_scenarios_anywhere() {
        let md = "Story.\n\nScenario: search by MRN\nGiven a signed-in nurse\nWhen she searches REC-1\nThen the record opens\n\nGiven no results\nWhen she searches X\nThen a message says so\nAnd nothing else";
        let (items, src) = from_description(md).unwrap();
        assert_eq!(src, CriteriaSource::Gherkin);
        assert_eq!(items.len(), 2);
        assert!(
            items[0].starts_with("Scenario: search by MRN; Given a signed-in nurse"),
            "{items:?}"
        );
        assert!(items[1].ends_with("Then a message says so; And nothing else"));
    }

    #[test]
    fn a_field_of_paragraphs_and_nothing_found() {
        assert_eq!(
            items("First rule.\n\nSecond\nrule."),
            ["First rule.", "Second rule."]
        );
        assert!(from_description("Just a description.\n\n- a list\n").is_none());
    }
}
