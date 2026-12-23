//! Playwright-style locators (`getByRole`, `getByLabel`, `getByText`, `getByPlaceholder`,
//! `getByTestId`) as selector strings, so they work with every [`Tab`](crate::Tab) action and
//! its auto-wait, and in the MCP tools' `selector` argument.
//!
//! | Builder | Selector string |
//! |---|---|
//! | `by_role("button").name("Search")` | `role=button[name=Search]` (contains, any case) |
//! | `by_role("heading").name("Record search").exact().level(1)` | `role=heading[name="Record search"][level=1]` |
//! | `by_role("checkbox").name("Allergies").checked(true)` | `role=checkbox[name=Allergies][checked]` |
//! | `by_role("button").pressed(false)` | `role=button[pressed=false]` |
//! | `by_role("checkbox").checked_mixed()` | `role=checkbox[checked=mixed]` |
//! | `by_label("Email")` | `label=Email` (contains, any case) |
//! | `by_label_exact("Email")` | `label="Email"` |
//! | `by_text("Sign out")` | `text=Sign out` |
//! | `by_placeholder("Email")` | `placeholder=Email` |
//! | `by_test_id("search-button")` | `testid="search-button"` (exact) |
//!
//! Matching: plain text is a case-insensitive "contains" after collapsing whitespace, text in
//! double quotes is exact, and `/pattern/flags` is a JavaScript regular expression. Roles are
//! the ARIA roles, implicit (`<button>` is `button`, `<input type=checkbox>` is `checkbox`, `<h1>`
//! is `heading`...) or from a `role` attribute. Names are accessible names (aria-label,
//! aria-labelledby, `<label>`, then the element's text). Hidden elements are skipped unless
//! `[include-hidden]` is added. Test ids come from `data-testid`, `data-test-id` or `data-test`.
//!
//! ARIA states filter role matches as Playwright's `get_by_role(..., checked=True)` options do:
//! `[checked]` / `[checked=false]` / `[checked=mixed]` (native checkboxes and radios, an
//! indeterminate checkbox is `mixed`, else `aria-checked`), `[pressed]` (`aria-pressed`, buttons
//! only), `[expanded]` (`aria-expanded`; an element without it is neither expanded nor
//! collapsed), `[selected]` (`aria-selected`, or a selected `<option>`) and `[disabled]` (native
//! `disabled`, a disabled `<fieldset>`, or `aria-disabled` on the element or an ancestor). A bare
//! state means `=true`. Asking a role for a state it cannot have (`role=link[pressed]`) is an
//! error, as in Playwright.

/// Quote a value for an exact match inside a locator.
fn quoted(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// A role name for a "contains, any case" match: bare when that parses unambiguously,
/// otherwise a case-insensitive regular expression with every special character escaped.
fn contains_name(s: &str) -> String {
    let s = s.trim();
    let plain = !s.is_empty()
        && !s.starts_with('"')
        && !s.starts_with('/')
        && !s.contains([']', '"', '\\']);
    if plain {
        return s.to_string();
    }
    let mut re = String::from("/");
    for c in s.chars() {
        if "\\^$.|?*+()[]{}/\"".contains(c) {
            re.push('\\');
        }
        re.push(c);
    }
    re.push_str("/i");
    re
}

#[derive(Debug, Clone)]
pub struct RoleLocator {
    role: String,
    name: Option<String>,
    exact: bool,
    level: Option<u8>,
    include_hidden: bool,
    /// `[checked]`, `[pressed]`... in the order given, as `(state, "true" | "false" | "mixed")`
    states: Vec<(&'static str, &'static str)>,
}

impl RoleLocator {
    /// Accessible name (contains, ignoring case, unless [`exact`](Self::exact)).
    pub fn name(mut self, name: &str) -> Self {
        self.name = Some(name.to_string());
        self
    }

    pub fn exact(mut self) -> Self {
        self.exact = true;
        self
    }

    /// Heading level (`<h2>` or `aria-level="2"`).
    pub fn level(mut self, level: u8) -> Self {
        self.level = Some(level);
        self
    }

    pub fn include_hidden(mut self) -> Self {
        self.include_hidden = true;
        self
    }

    fn state(mut self, k: &'static str, v: &'static str) -> Self {
        self.states.retain(|(s, _)| *s != k);
        self.states.push((k, v));
        self
    }

    /// Checked or not (checkboxes, radios, switches, menu item checkboxes and radios, options,
    /// tree items).
    pub fn checked(self, on: bool) -> Self {
        self.state("checked", if on { "true" } else { "false" })
    }

    /// Neither checked nor unchecked: an indeterminate checkbox or `aria-checked="mixed"`.
    pub fn checked_mixed(self) -> Self {
        self.state("checked", "mixed")
    }

    /// A toggle button that is pressed (`aria-pressed="true"`) or not.
    pub fn pressed(self, on: bool) -> Self {
        self.state("pressed", if on { "true" } else { "false" })
    }

    /// `aria-pressed="mixed"`.
    pub fn pressed_mixed(self) -> Self {
        self.state("pressed", "mixed")
    }

    /// Expanded or collapsed (`aria-expanded`, or a `<summary>` of an open `<details>`).
    pub fn expanded(self, on: bool) -> Self {
        self.state("expanded", if on { "true" } else { "false" })
    }

    /// Selected or not (tabs, options, rows, grid cells, tree items).
    pub fn selected(self, on: bool) -> Self {
        self.state("selected", if on { "true" } else { "false" })
    }

    /// Disabled or not.
    pub fn disabled(self, on: bool) -> Self {
        self.state("disabled", if on { "true" } else { "false" })
    }
}

impl std::fmt::Display for RoleLocator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "role={}", self.role)?;
        if let Some(n) = &self.name {
            if self.exact {
                write!(f, "[name={}]", quoted(n))?;
            } else {
                write!(f, "[name={}]", contains_name(n))?;
            }
        }
        if let Some(l) = self.level {
            write!(f, "[level={l}]")?;
        }
        for (k, v) in &self.states {
            if *v == "true" {
                write!(f, "[{k}]")?;
            } else {
                write!(f, "[{k}={v}]")?;
            }
        }
        if self.include_hidden {
            f.write_str("[include-hidden]")?;
        }
        Ok(())
    }
}

impl From<RoleLocator> for String {
    fn from(r: RoleLocator) -> String {
        r.to_string()
    }
}

/// `getByRole`: `by_role("button").name("Search").to_string()`.
pub fn by_role(role: &str) -> RoleLocator {
    RoleLocator {
        role: role.to_ascii_lowercase(),
        name: None,
        exact: false,
        level: None,
        include_hidden: false,
        states: Vec::new(),
    }
}

/// `getByLabel`, contains (case-insensitive).
pub fn by_label(text: &str) -> String {
    format!("label={}", text.trim())
}

pub fn by_label_exact(text: &str) -> String {
    format!("label={}", quoted(text))
}

/// `getByText`, contains (case-insensitive); the smallest matching element.
pub fn by_text(text: &str) -> String {
    format!("text={}", text.trim())
}

pub fn by_text_exact(text: &str) -> String {
    format!("text={}", quoted(text))
}

pub fn by_placeholder(text: &str) -> String {
    format!("placeholder={}", text.trim())
}

/// `getByTestId`: exact `data-testid` (or `data-test-id`, `data-test`).
pub fn by_test_id(id: &str) -> String {
    format!("testid={}", quoted(id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_selectors() {
        assert_eq!(by_role("Button").to_string(), "role=button");
        assert_eq!(
            by_role("button").name("Search").to_string(),
            "role=button[name=Search]"
        );
        assert_eq!(
            by_role("button").name("Save [draft]").to_string(),
            r"role=button[name=/Save \[draft\]/i]"
        );
        assert_eq!(
            by_role("heading")
                .name("Say \"hi\"")
                .exact()
                .level(1)
                .to_string(),
            r#"role=heading[name="Say \"hi\""][level=1]"#
        );
        assert_eq!(
            by_role("checkbox")
                .name("Allergies")
                .checked(true)
                .to_string(),
            "role=checkbox[name=Allergies][checked]"
        );
        assert_eq!(
            by_role("button")
                .pressed(false)
                .expanded(true)
                .disabled(false)
                .to_string(),
            "role=button[pressed=false][expanded][disabled=false]"
        );
        // the last call for a state wins
        assert_eq!(
            by_role("checkbox")
                .checked(true)
                .checked_mixed()
                .include_hidden()
                .to_string(),
            "role=checkbox[checked=mixed][include-hidden]"
        );
        assert_eq!(
            by_role("tab").selected(true).pressed_mixed().to_string(),
            "role=tab[selected][pressed=mixed]"
        );
        assert_eq!(by_label("Email"), "label=Email");
        assert_eq!(by_label_exact("Email"), r#"label="Email""#);
        assert_eq!(by_test_id("go"), r#"testid="go""#);
        assert_eq!(by_placeholder(" Email "), "placeholder=Email");
        assert_eq!(by_text_exact("Sign out"), r#"text="Sign out""#);
    }
}
