//! Naming an element in plain words: "Search", "the Save button", "the Meds tab", "the row
//! with \"Tylenol\"", "the second View link", "Dose in the Add medication form".
//!
//! A phrase becomes a list of selectors to try, strictest first: an element with that role and
//! exactly that accessible name, then one whose name contains the words, then a field with that
//! label or placeholder, an id or test id spelt like the words (`search-orders`), and visible
//! text. The runner takes the first selector that finds exactly one visible element (see
//! `run.rs`). Writers who know the page can still give a selector in backticks:
//! `` Click `#save-order` ``.

use pneumatic::locator::{
    by_label, by_label_exact, by_placeholder, by_role, by_text, by_text_exact,
};

/// What the step is going to do with the element, which decides the kinds tried first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    /// click, hover
    Click,
    /// type into, clear, press a key in, read a value
    Field,
    /// choose an option
    Choose,
    /// tick, untick
    Tick,
    /// upload a file (file inputs are often hidden)
    Upload,
    /// look at it: checks, waits, remembering its text
    Look,
}

/// A parsed element phrase.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// the words that name it ("Save"), without the kind and the ordinal
    pub name: String,
    /// the name was in quotes: match it exactly first
    pub quoted: bool,
    /// the kind written after the name ("button"): the roles it may have
    pub kind: Option<Kind>,
    /// "the second ...", "the last ...": which match, from 0 (-1 is the last)
    pub nth: Option<i32>,
    /// a selector written in backticks
    pub raw: Option<String>,
    /// "... in the Add medication form"
    pub within: Option<Box<Target>>,
    /// "the row with Tylenol": a row (or list item) holding this text
    pub row_with: Option<String>,
    /// the words with the kind word kept ("Job title"), tried last in case the kind word was
    /// part of the name
    pub full_name: Option<String>,
}

/// The kinds of element a phrase can end with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Button,
    Link,
    Tab,
    Field,
    Checkbox,
    Radio,
    Dropdown,
    MenuItem,
    Menu,
    Option,
    Heading,
    Table,
    List,
    Row,
    Section,
    Dialog,
    Image,
    Message,
    Form,
    Text,
}

impl Kind {
    fn roles(self) -> &'static [&'static str] {
        match self {
            Kind::Button => &["button"],
            Kind::Link => &["link"],
            Kind::Tab => &["tab"],
            Kind::Field => &["textbox", "searchbox", "combobox", "spinbutton"],
            Kind::Checkbox => &["checkbox", "switch"],
            Kind::Radio => &["radio"],
            Kind::Dropdown => &["combobox", "listbox"],
            Kind::MenuItem => &["menuitem", "menuitemcheckbox", "menuitemradio"],
            Kind::Menu => &["menu", "menubar"],
            Kind::Option => &["option"],
            Kind::Heading => &["heading"],
            Kind::Table => &["table", "grid", "treegrid"],
            Kind::List => &["list", "listbox"],
            Kind::Row => &["row"],
            Kind::Section => &["region", "group", "tabpanel", "article", "complementary"],
            Kind::Dialog => &["dialog", "alertdialog"],
            Kind::Image => &["img"],
            Kind::Message => &["alert", "status"],
            Kind::Form => &["form"],
            Kind::Text => &[],
        }
    }

    /// How an error names this kind: "a button", "a field".
    fn noun(self) -> &'static str {
        match self {
            Kind::Button => "a button",
            Kind::Link => "a link",
            Kind::Tab => "a tab",
            Kind::Field => "a field",
            Kind::Checkbox => "a checkbox",
            Kind::Radio => "a radio button",
            Kind::Dropdown => "a dropdown",
            Kind::MenuItem => "a menu item",
            Kind::Menu => "a menu",
            Kind::Option => "an option",
            Kind::Heading => "a heading",
            Kind::Table => "a table",
            Kind::List => "a list",
            Kind::Row => "a row",
            Kind::Section => "a section",
            Kind::Dialog => "a dialog",
            Kind::Image => "a picture",
            Kind::Message => "a message",
            Kind::Form => "a form",
            Kind::Text => "the text",
        }
    }
}

/// The words for each kind, longest first so "radio button" wins over "button".
const KIND_WORDS: &[(&str, Kind)] = &[
    ("radio button", Kind::Radio),
    ("option button", Kind::Radio),
    ("check box", Kind::Checkbox),
    ("text box", Kind::Field),
    ("text field", Kind::Field),
    ("input box", Kind::Field),
    ("search box", Kind::Field),
    ("drop-down list", Kind::Dropdown),
    ("dropdown list", Kind::Dropdown),
    ("drop down", Kind::Dropdown),
    ("list box", Kind::Dropdown),
    ("menu item", Kind::MenuItem),
    ("menu option", Kind::MenuItem),
    ("menu", Kind::Menu),
    ("pop-up", Kind::Dialog),
    ("button", Kind::Button),
    ("link", Kind::Link),
    ("tab", Kind::Tab),
    ("field", Kind::Field),
    ("box", Kind::Field),
    ("input", Kind::Field),
    ("textbox", Kind::Field),
    ("checkbox", Kind::Checkbox),
    ("toggle", Kind::Checkbox),
    ("switch", Kind::Checkbox),
    ("radio", Kind::Radio),
    ("dropdown", Kind::Dropdown),
    ("drop-down", Kind::Dropdown),
    ("picker", Kind::Dropdown),
    ("select", Kind::Dropdown),
    ("option", Kind::Option),
    ("heading", Kind::Heading),
    ("header", Kind::Heading),
    ("title", Kind::Heading),
    ("table", Kind::Table),
    ("grid", Kind::Table),
    ("list", Kind::List),
    ("row", Kind::Row),
    ("section", Kind::Section),
    ("panel", Kind::Section),
    ("area", Kind::Section),
    ("card", Kind::Section),
    ("tile", Kind::Section),
    ("dialog", Kind::Dialog),
    ("popup", Kind::Dialog),
    ("modal", Kind::Dialog),
    ("window", Kind::Dialog),
    ("image", Kind::Image),
    ("picture", Kind::Image),
    ("icon", Kind::Image),
    ("logo", Kind::Image),
    ("message", Kind::Message),
    ("alert", Kind::Message),
    ("banner", Kind::Message),
    ("error", Kind::Message),
    ("warning", Kind::Message),
    ("notice", Kind::Message),
    ("form", Kind::Form),
    ("text", Kind::Text),
    ("label", Kind::Text),
];

const ORDINALS: &[(&str, i32)] = &[
    ("first", 0),
    ("second", 1),
    ("third", 2),
    ("fourth", 3),
    ("fifth", 4),
    ("sixth", 5),
    ("seventh", 6),
    ("eighth", 7),
    ("ninth", 8),
    ("tenth", 9),
    ("last", -1),
];

fn strip_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() >= prefix.len()
        && s.is_char_boundary(prefix.len())
        && s[..prefix.len()].eq_ignore_ascii_case(prefix)
    {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

fn strip_suffix_ci<'a>(s: &'a str, suffix: &str) -> Option<&'a str> {
    if s.len() >= suffix.len() && s.is_char_boundary(s.len() - suffix.len()) {
        let (head, tail) = s.split_at(s.len() - suffix.len());
        if tail.eq_ignore_ascii_case(suffix) {
            return Some(head);
        }
    }
    None
}

fn strip_article(s: &str) -> &str {
    let s = s.trim();
    for a in ["the ", "a ", "an ", "on ", "on the "] {
        if let Some(r) = strip_ci(s, a) {
            return strip_article(r);
        }
    }
    s
}

/// Split "Dose in the Add medication form" at the last " in the " / " inside the " /
/// " within the " that is outside quotes and backticks.
fn split_within(s: &str) -> Option<(&str, &str)> {
    let low = s.to_ascii_lowercase();
    let mut best: Option<(usize, usize)> = None;
    for sep in [
        " in the ",
        " inside the ",
        " within the ",
        " on the ",
        " under the ",
    ] {
        let mut from = 0;
        while let Some(i) = low[from..].find(sep) {
            let at = from + i;
            let before = &s[..at];
            let open = before.matches('"').count() % 2 == 1 || before.matches('`').count() % 2 == 1;
            if !open && best.is_none_or(|(b, _)| at > b) {
                best = Some((at, sep.len()));
            }
            from = at + 1;
        }
    }
    best.map(|(at, len)| (&s[..at], &s[at + len - 4..]))
}

impl Target {
    /// Read an element phrase. `Err` when nothing in it names an element.
    pub fn parse(phrase: &str) -> Result<Target, String> {
        let s = phrase.trim();
        if s.starts_with('`') && s.ends_with('`') && s.len() > 2 && !s[1..s.len() - 1].contains('`')
        {
            return Ok(Target::raw(&s[1..s.len() - 1]));
        }
        if let Some((inner, outer)) = split_within(s) {
            let mut t = Target::parse(inner)?;
            t.within = Some(Box::new(Target::parse(outer)?));
            return Ok(t);
        }
        let mut s = strip_article(s).to_string();
        // "the row with Tylenol", "the row for ORD-1002", "the item containing Riley"
        for (kind_word, kind) in [
            ("row", Kind::Row),
            ("line", Kind::Row),
            ("item", Kind::List),
            ("entry", Kind::List),
        ] {
            for joiner in [
                " with ",
                " for ",
                " containing ",
                " that says ",
                " that shows ",
                " showing ",
                " about ",
            ] {
                let head = format!("{kind_word}{joiner}");
                let (nth, rest) = take_ordinal(&s);
                if let Some(text) = strip_ci(rest, &head) {
                    let text = super::step::unquote(text);
                    if text.is_empty() {
                        return Err(format!(
                            "\"{phrase}\": which {kind_word}? Say what it shows"
                        ));
                    }
                    return Ok(Target {
                        name: String::new(),
                        quoted: false,
                        kind: Some(kind),
                        nth,
                        raw: None,
                        within: None,
                        row_with: Some(text),
                        full_name: None,
                    });
                }
            }
        }
        let (nth, rest) = take_ordinal(&s);
        s = rest.to_string();
        // just a kind: "the last row", "the first button" (with an ordinal or a container)
        if let Some((_, k)) = KIND_WORDS
            .iter()
            .find(|(w, _)| w.eq_ignore_ascii_case(&s) || format!("{w}s").eq_ignore_ascii_case(&s))
        {
            return Ok(Target {
                name: String::new(),
                quoted: false,
                kind: Some(*k),
                nth,
                raw: None,
                within: None,
                row_with: None,
                full_name: None,
            });
        }
        let mut kind = None;
        let before_kind = s.clone();
        // a kind word at the end, outside quotes: "the \"Save\" button"
        for (w, k) in KIND_WORDS {
            if let Some(head) = strip_suffix_ci(&s, w)
                && (head.ends_with(' ') || head.ends_with('"'))
                && !head.trim().is_empty()
            {
                kind = Some(*k);
                s = head.trim().to_string();
                break;
            }
        }
        // "the row ORD-1002" is "the ORD-1002 row"
        if kind == Some(Kind::Row) {
            return Ok(Target {
                name: String::new(),
                quoted: false,
                kind,
                nth,
                raw: None,
                within: None,
                row_with: Some(super::step::unquote(&s)),
                full_name: None,
            });
        }
        let quoted = s.starts_with('"') && s.ends_with('"') && s.len() >= 2;
        let name = super::step::unquote(&s);
        if name.trim().is_empty() {
            return Err(format!(
                "\"{phrase}\" does not say which element: name it as it shows on screen, like \
                 \"the Save button\" or \"Customer\""
            ));
        }
        let full_name = kind
            .is_some()
            .then(|| super::step::unquote(&before_kind))
            .filter(|f| !f.contains('"'));
        Ok(Target {
            name,
            quoted,
            kind,
            nth,
            raw: None,
            within: None,
            row_with: None,
            full_name,
        })
    }

    fn raw(sel: &str) -> Target {
        Target {
            name: String::new(),
            quoted: false,
            kind: None,
            nth: None,
            raw: Some(sel.to_string()),
            within: None,
            row_with: None,
            full_name: None,
        }
    }

    /// The selectors to try, strictest first (without the container or the visible filter).
    pub fn candidates(&self, purpose: Purpose) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let mut add = |s: String| {
            if !out.contains(&s) {
                out.push(s);
            }
        };
        if let Some(raw) = &self.raw {
            add(raw.clone());
            return out;
        }
        if let Some(text) = &self.row_with {
            let t = has_text(text);
            if self.kind == Some(Kind::List) {
                add(format!("role=listitem >> has-text={t}"));
                add(format!("role=option >> has-text={t}"));
            } else {
                add(format!("role=row >> has-text={t}"));
                add(format!("tr >> has-text={t}"));
                add(format!("role=listitem >> has-text={t}"));
            }
            return out;
        }
        let n = self.name.trim();
        if n.is_empty() {
            // a kind with no name: every element of that kind
            match self.kind {
                Some(Kind::Row) => {
                    add("tr:not(:has(th))".into());
                    add("[role=row]:not(:has([role=columnheader]))".into());
                }
                Some(k) => {
                    for r in k.roles() {
                        add(by_role(r).to_string());
                    }
                }
                None => {}
            }
            return out;
        }
        let roles: Vec<&str> = match self.kind {
            Some(k) => k.roles().to_vec(),
            None => match purpose {
                Purpose::Click => vec![
                    "button", "link", "tab", "menuitem", "option", "radio", "checkbox", "treeitem",
                    "switch",
                ],
                Purpose::Field => vec!["textbox", "searchbox", "combobox", "spinbutton"],
                Purpose::Choose => vec!["combobox", "listbox"],
                Purpose::Tick => vec!["checkbox", "switch", "radio"],
                Purpose::Upload => vec![],
                Purpose::Look => vec![],
            },
        };
        let fieldish = matches!(
            purpose,
            Purpose::Field | Purpose::Choose | Purpose::Tick | Purpose::Upload
        ) || matches!(
            self.kind,
            Some(Kind::Field | Kind::Dropdown | Kind::Checkbox | Kind::Radio)
        );
        // 1. exact accessible name with a role, and an exact label for fields
        for r in &roles {
            add(by_role(r).name(n).exact().to_string());
        }
        if fieldish {
            add(by_label_exact(n));
        }
        // 2. names that contain the words
        if !self.quoted || roles.is_empty() {
            for r in &roles {
                add(by_role(r).name(n).to_string());
            }
        }
        if fieldish {
            add(by_label(n));
            add(by_placeholder(n));
        }
        // 3. ids, test ids and names spelt like the words
        for slug in slugs(n) {
            add(format!("[id=\"{slug}\" i]"));
            add(format!("[data-testid=\"{slug}\" i]"));
            if fieldish {
                add(format!("[name=\"{slug}\" i]"));
            }
        }
        add(format!("[aria-label=\"{}\" i]", css_str(n)));
        // 4. visible text, for clicks and looks without a kind (and kinds that are text)
        let texty = matches!(
            self.kind,
            None | Some(Kind::Text | Kind::Message | Kind::Heading)
        );
        if texty && matches!(purpose, Purpose::Click | Purpose::Look) {
            add(by_text_exact(n));
            add(by_text(n));
        }
        // 5. looks: the box around a caption ("the Open orders tile" is the tile that holds
        // the caption "Open orders" and its value)
        if purpose == Purpose::Look
            && (self.kind.is_none() || matches!(self.kind, Some(Kind::Section)))
        {
            add(format!(
                "xpath=//*[normalize-space(text())={}]/..",
                xpath_str(n)
            ));
        }
        if purpose == Purpose::Upload && roles.is_empty() && n.is_empty() {
            add("input[type=file]".into());
        }
        // last: the kind word may have been part of the name ("Job title", "Free text")
        if let Some(full) = &self.full_name {
            let plain = Target {
                name: full.clone(),
                quoted: false,
                kind: None,
                nth: None,
                raw: None,
                within: None,
                row_with: None,
                full_name: None,
            };
            for c in plain.candidates(purpose) {
                add(c);
            }
        }
        out
    }

    /// The phrase as an error names it: `a button called "Save"`.
    pub fn describe(&self) -> String {
        let base = if let Some(r) = &self.raw {
            format!("the element `{r}`")
        } else if let Some(t) = &self.row_with {
            format!(
                "{} with {t:?}",
                if self.kind == Some(Kind::List) {
                    "an item"
                } else {
                    "a row"
                }
            )
        } else {
            match self.kind {
                Some(k) if self.name.is_empty() => k.noun().to_string(),
                Some(k) => format!("{} called {:?}", k.noun(), self.name),
                None => format!("anything called {:?}", self.name),
            }
        };
        let base = match self.nth {
            Some(-1) => format!("the last of {base}"),
            Some(i) => format!("match {} of {base}", i + 1),
            None => base,
        };
        match &self.within {
            Some(w) => format!("{base} inside {}", w.describe()),
            None => base,
        }
    }
}

fn take_ordinal(s: &str) -> (Option<i32>, &str) {
    for (w, i) in ORDINALS {
        if let Some(r) = strip_ci(s, &format!("{w} ")) {
            return (Some(*i), r.trim());
        }
    }
    // "2nd", "3rd", "10th"
    let mut it = s.splitn(2, ' ');
    if let (Some(head), Some(rest)) = (it.next(), it.next()) {
        let low = head.to_ascii_lowercase();
        for suf in ["st", "nd", "rd", "th"] {
            if let Some(num) = low.strip_suffix(suf)
                && let Ok(n) = num.parse::<i32>()
                && n > 0
            {
                return (Some(n - 1), rest.trim());
            }
        }
    }
    (None, s)
}

/// `has-text=` value: quotes are kept for an exact match, so the text is used bare (contains,
/// any case) unless it has characters the matcher reads specially.
fn has_text(t: &str) -> String {
    let t = t.trim();
    if t.starts_with('"') || t.starts_with('/') {
        format!("/{}/i", regex::escape(t).replace('/', "\\/"))
    } else {
        t.to_string()
    }
}

/// Spellings of the words as an id: "Search orders" is `search-orders`, `search_orders`,
/// `searchorders`. Empty when the words have no letters or digits.
fn slugs(name: &str) -> Vec<String> {
    let words: Vec<String> = name
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| w.to_ascii_lowercase())
        .collect();
    if words.is_empty() {
        return Vec::new();
    }
    let mut v = vec![words.join("-")];
    if words.len() > 1 {
        v.push(words.join("_"));
        v.push(words.concat());
    }
    v
}

fn css_str(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

fn xpath_str(s: &str) -> String {
    if !s.contains('"') {
        format!("\"{s}\"")
    } else if !s.contains('\'') {
        format!("'{s}'")
    } else {
        let parts: Vec<String> = s.split('"').map(|p| format!("\"{p}\"")).collect();
        format!("concat({})", parts.join(", '\"', "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_phrases() {
        let t = Target::parse("the Save button").unwrap();
        assert_eq!((t.name.as_str(), t.kind), ("Save", Some(Kind::Button)));
        let t = Target::parse("the \"Add order\" button").unwrap();
        assert!(t.quoted);
        assert_eq!(t.name, "Add order");
        let t = Target::parse("Search orders").unwrap();
        assert_eq!((t.name.as_str(), t.kind), ("Search orders", None));
        let t = Target::parse("the second View link").unwrap();
        assert_eq!(
            (t.name.as_str(), t.kind, t.nth),
            ("View", Some(Kind::Link), Some(1))
        );
        let t = Target::parse("the last row").unwrap();
        assert_eq!(
            (t.kind, t.nth, t.name.as_str()),
            (Some(Kind::Row), Some(-1), "")
        );
        let t = Target::parse("the \"\" button").unwrap_err();
        assert!(t.contains("does not say"), "{t}");
        let t = Target::parse("the row with \"Tylenol\"").unwrap();
        assert_eq!(t.row_with.as_deref(), Some("Tylenol"));
        let t = Target::parse("the ORD-1002 row").unwrap();
        assert_eq!(t.row_with.as_deref(), Some("ORD-1002"));
        let t = Target::parse("View in the row with ORD-1002").unwrap();
        assert_eq!(t.name, "View");
        assert_eq!(t.within.unwrap().row_with.as_deref(), Some("ORD-1002"));
        let t = Target::parse("`#save-order`").unwrap();
        assert_eq!(t.raw.as_deref(), Some("#save-order"));
        // "in" inside quotes is part of the name
        let t = Target::parse("the \"Sign in the app\" button").unwrap();
        assert_eq!(t.name, "Sign in the app");
        assert!(t.within.is_none());
    }

    #[test]
    fn candidates_strictest_first() {
        let c = Target::parse("Search").unwrap().candidates(Purpose::Click);
        assert_eq!(c[0], r#"role=button[name="Search"]"#);
        assert!(c.contains(&"role=link[name=Search]".to_string()));
        assert!(c.contains(&r#"[id="search" i]"#.to_string()));
        assert!(c.contains(&r#"text="Search""#.to_string()));
        let exact = c
            .iter()
            .position(|s| s == r#"role=tab[name="Search"]"#)
            .unwrap();
        let loose = c
            .iter()
            .position(|s| s == "role=button[name=Search]")
            .unwrap();
        assert!(exact < loose, "exact names come before contains");

        let c = Target::parse("Search orders")
            .unwrap()
            .candidates(Purpose::Field);
        assert!(c.contains(&r#"label="Search orders""#.to_string()));
        assert!(c.contains(&"placeholder=Search orders".to_string()));
        assert!(c.contains(&r#"[id="search-orders" i]"#.to_string()));
        assert!(
            !c.iter().any(|s| s.starts_with("text=")),
            "fields are not found by text"
        );

        let c = Target::parse("the Meds tab")
            .unwrap()
            .candidates(Purpose::Click);
        assert_eq!(c[0], r#"role=tab[name="Meds"]"#);
        assert_eq!(c[1], "role=tab[name=Meds]");
        // other kinds only for the whole words ("Meds tab"), after every tab
        let first_button = c.iter().position(|s| s.starts_with("role=button")).unwrap();
        assert!(c[..first_button].iter().all(|s| !s.contains("Meds tab")));
        assert!(c[first_button].contains("Meds tab"));

        let c = Target::parse("the row with Tylenol")
            .unwrap()
            .candidates(Purpose::Look);
        assert_eq!(c[0], "role=row >> has-text=Tylenol");

        let c = Target::parse("the Open orders tile")
            .unwrap()
            .candidates(Purpose::Look);
        assert!(
            c.contains(&"xpath=//*[normalize-space(text())=\"Open orders\"]/..".to_string()),
            "{c:?}"
        );
    }

    #[test]
    fn describes() {
        assert_eq!(
            Target::parse("the Save button").unwrap().describe(),
            "a button called \"Save\""
        );
        assert_eq!(
            Target::parse("Dose in the Add medication form")
                .unwrap()
                .describe(),
            "anything called \"Dose\" inside a form called \"Add medication\""
        );
    }

    #[test]
    fn every_purpose_tries_its_kinds() {
        let c = Target::parse("Role").unwrap().candidates(Purpose::Choose);
        assert_eq!(c[0], r#"role=combobox[name="Role"]"#);
        assert!(c.contains(&r#"label="Role""#.to_string()));
        let c = Target::parse("Urgent").unwrap().candidates(Purpose::Tick);
        assert_eq!(c[0], r#"role=checkbox[name="Urgent"]"#);
        assert!(c.contains(&r#"role=radio[name="Urgent"]"#.to_string()));
        let c = Target::parse("Attachment")
            .unwrap()
            .candidates(Purpose::Upload);
        assert_eq!(c[0], r#"label="Attachment""#);
        assert!(c.contains(&r#"[name="attachment" i]"#.to_string()));
        let c = Target::parse("the Patient actions menu")
            .unwrap()
            .candidates(Purpose::Look);
        assert_eq!(c[0], r#"role=menu[name="Patient actions"]"#);
    }

    #[test]
    fn a_kind_word_can_be_part_of_the_name() {
        // "Job title" is a field, not a heading called "Job": the whole words are tried last
        let t = Target::parse("Job title").unwrap();
        assert_eq!(t.kind, Some(Kind::Heading));
        let c = t.candidates(Purpose::Field);
        assert!(c.contains(&r#"label="Job title""#.to_string()), "{c:?}");
        let heading = c
            .iter()
            .position(|s| s.contains(r#"heading[name="Job"]"#))
            .unwrap();
        let field = c.iter().position(|s| s == r#"label="Job title""#).unwrap();
        assert!(heading < field);
    }

    #[test]
    fn quoted_names_skip_the_loose_match() {
        let c = Target::parse("the \"Save\" button")
            .unwrap()
            .candidates(Purpose::Click);
        assert!(c.contains(&r#"role=button[name="Save"]"#.to_string()));
        assert!(!c.contains(&"role=button[name=Save]".to_string()));
    }

    #[test]
    fn ordinals_items_and_containers() {
        assert_eq!(Target::parse("the 3rd Edit button").unwrap().nth, Some(2));
        assert_eq!(Target::parse("the tenth row").unwrap().nth, Some(9));
        let t = Target::parse("the item with Riley").unwrap();
        assert_eq!(t.row_with.as_deref(), Some("Riley"));
        let c = t.candidates(Purpose::Look);
        assert_eq!(c[0], "role=listitem >> has-text=Riley");
        let t = Target::parse("the last row").unwrap();
        assert_eq!(t.candidates(Purpose::Look)[0], "tr:not(:has(th))");
        let t = Target::parse("the first button in the Add medication form").unwrap();
        assert_eq!(t.nth, Some(0));
        assert_eq!(
            t.candidates(Purpose::Click),
            vec!["role=button".to_string()]
        );
        assert_eq!(t.within.as_ref().unwrap().kind, Some(Kind::Form));
        assert_eq!(
            Target::parse("the second View link").unwrap().describe(),
            "match 2 of a link called \"View\""
        );
        assert_eq!(
            Target::parse("`#save`").unwrap().describe(),
            "the element `#save`"
        );
        let t = Target::parse("Save on the \"in the box\" panel").unwrap();
        assert_eq!(t.within.unwrap().name, "in the box");
    }

    #[test]
    fn text_with_special_characters() {
        // quotes and slashes in a row's text become an escaped, any-case pattern
        let t = Target::parse(r#"the row with "/x""#).unwrap();
        assert_eq!(t.row_with.as_deref(), Some("/x"));
        assert!(t.candidates(Purpose::Look)[0].starts_with("role=row >> has-text=/"));
        assert_eq!(
            slugs("Search orders"),
            vec!["search-orders", "search_orders", "searchorders"]
        );
        assert!(slugs("!!").is_empty());
        assert_eq!(xpath_str("O'Brien"), "\"O'Brien\"");
        assert_eq!(xpath_str("say \"hi\""), "'say \"hi\"'");
        assert_eq!(xpath_str("a\"b'c"), "concat(\"a\", '\"', \"b'c\")");
    }
}
