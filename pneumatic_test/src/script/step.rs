//! One line of a script as a step: the plain-English grammar.
//!
//! A line is matched against a short list of sentence shapes (see [`parse_step`]). Text the
//! step types or checks may be in double quotes or bare; quotes are needed only when the text
//! itself contains a joining word such as `into` or `from`.

use std::sync::LazyLock;

use regex::Regex;

use super::office::{FileCheck, OfficeStep};

/// How a click is made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClickKind {
    Single,
    Double,
    Right,
}

/// What a `Remember ... as {name}` line keeps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Remember {
    /// a value written in the script
    Value(String),
    /// the text an element shows
    TextOf(String),
    /// a new name made unique to this run (`Test Patient r20261221-...`)
    Unique(String),
}

/// Which row of a data set `Use ...` picks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pick {
    /// any row (the same test always gets the same one)
    Any,
    /// the row where some column has this value
    Value(String),
    /// a row whose column has this value
    Where(String, String),
}

/// What a check looks at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Check {
    /// the page shows this text somewhere
    PageShows(String),
    /// the element can be seen
    Visible(String),
    /// the element cannot be seen, or is not there
    Hidden(String),
    Enabled(String),
    Disabled(String),
    Ticked(String),
    Empty(String),
    Focused(String),
    /// the element's text contains (or, `exact`, is) this text
    Shows {
        target: String,
        text: String,
        exact: bool,
    },
    /// a field holds this value
    Value {
        target: String,
        value: String,
    },
    Title {
        text: String,
        exact: bool,
    },
    Address(String),
    /// a table or list has this many rows or items
    Count {
        target: String,
        n: usize,
        unit: CountUnit,
    },
    /// a Word, Excel, CSV or PDF file (see [`super::office`])
    File(FileCheck),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CountUnit {
    Rows,
    Items,
}

/// One built-in step. Strings may still hold `{name}` placeholders; they are filled in when
/// the step runs.
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    GoTo(String),
    Back,
    Reload,
    Click {
        target: String,
        kind: ClickKind,
    },
    Hover(String),
    Type {
        text: String,
        target: String,
    },
    Clear(String),
    Press {
        key: String,
        target: Option<String>,
    },
    Select {
        option: String,
        target: String,
    },
    Tick {
        target: String,
        on: bool,
    },
    Upload {
        file: String,
        target: String,
    },
    WaitFor {
        target: String,
        gone: bool,
    },
    WaitSeconds(f64),
    Screenshot(Option<String>),
    Remember {
        what: Remember,
        var: String,
    },
    Use {
        var: String,
        set: String,
        pick: Pick,
    },
    Note(String),
    Check {
        check: Check,
        negate: bool,
    },
    /// a Word, Excel, CSV or PDF line (see [`super::office`])
    Office(OfficeStep),
}

/// Straight quotes for the curly ones word processors put in, and one space between words.
pub fn tidy(line: &str) -> String {
    line.replace(['\u{201C}', '\u{201D}', '\u{201E}'], "\"")
        .replace(['\u{2018}', '\u{2019}'], "'")
        .replace('\u{00A0}', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// The words a line may start with that carry no meaning ("Then I click Save."), and the full
/// stop at the end.
pub fn strip_filler(line: &str) -> String {
    static LEAD: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^(?:(?:and|then|when|given|but|next|now|also|finally|first)\b,?\s+)*(?:i\s+|we\s+)?(?:should\s+)?")
            .unwrap()
    });
    let t = tidy(line);
    let t = t.trim_end_matches(['.', '!']).trim();
    LEAD.replace(t, "").trim().to_string()
}

/// Text from the script with its surrounding quotes taken off (`"Riley"` and `Riley` are the
/// same).
pub fn unquote(s: &str) -> String {
    let s = s.trim();
    for (a, b) in [('"', '"'), ('\'', '\''), ('`', '`')] {
        if s.len() >= 2 && s.starts_with(a) && s.ends_with(b) && (a != '`') {
            let inner = &s[1..s.len() - 1];
            if !inner.contains(a) {
                return inner.to_string();
            }
        }
    }
    s.to_string()
}

fn re(p: &str) -> Regex {
    Regex::new(&format!("(?i)^{p}$")).unwrap()
}

/// Whether `s` reads as an address: `/orders`, `orders.html`, `https://...`.
pub fn looks_like_address(s: &str) -> bool {
    let s = unquote(s);
    s.starts_with('/')
        || s.starts_with("http://")
        || s.starts_with("https://")
        || s.starts_with("file:")
        || s.starts_with("about:")
        || (!s.contains(' ') && (s.ends_with(".html") || s.ends_with(".htm")))
}

/// Key names people write, as the browser calls them (`Esc` is `Escape`, `Ctrl+A` is
/// `Control+a`). `None` when it is not a key.
pub fn key_name(s: &str) -> Option<String> {
    let s = unquote(s);
    let s = s
        .trim()
        .trim_start_matches("the ")
        .trim_end_matches(" key")
        .trim();
    let one = |k: &str| -> Option<String> {
        let low = k.trim().to_ascii_lowercase();
        let named = match low.as_str() {
            "enter" | "return" => "Enter",
            "tab" => "Tab",
            "esc" | "escape" => "Escape",
            "space" | "spacebar" | "space bar" => "Space",
            "backspace" | "back space" => "Backspace",
            "delete" | "del" => "Delete",
            "home" => "Home",
            "end" => "End",
            "page up" | "pageup" => "PageUp",
            "page down" | "pagedown" => "PageDown",
            "up" | "up arrow" | "arrow up" | "arrowup" => "ArrowUp",
            "down" | "down arrow" | "arrow down" | "arrowdown" => "ArrowDown",
            "left" | "left arrow" | "arrow left" | "arrowleft" => "ArrowLeft",
            "right" | "right arrow" | "arrow right" | "arrowright" => "ArrowRight",
            "ctrl" | "control" => "Control",
            "shift" => "Shift",
            "alt" | "option" => "Alt",
            "cmd" | "command" | "meta" | "windows" | "win" => "Meta",
            _ => {
                if let Some(n) = low.strip_prefix('f')
                    && let Ok(n) = n.parse::<u8>()
                    && (1..=12).contains(&n)
                {
                    return Some(format!("F{n}"));
                }
                if low.chars().count() == 1 {
                    return Some(low);
                }
                return None;
            }
        };
        Some(named.to_string())
    };
    if s.contains('+') {
        let parts: Option<Vec<String>> = s.split('+').map(one).collect();
        return parts.map(|p| p.join("+"));
    }
    one(s)
}

fn number_word(s: &str) -> Option<usize> {
    let s = s.trim().to_ascii_lowercase();
    if let Ok(n) = s.parse() {
        return Some(n);
    }
    let words = [
        "no", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten",
        "eleven", "twelve",
    ];
    if s == "zero" || s == "none" {
        return Some(0);
    }
    if s == "a" || s == "an" || s == "a single" {
        return Some(1);
    }
    words.iter().position(|w| *w == s)
}

/// The variable a `Remember`/`Make up` line names: `{order}`, `order`, `"order"`.
fn var_name(s: &str) -> String {
    unquote(s)
        .trim()
        .trim_start_matches('{')
        .trim_end_matches('}')
        .trim()
        .to_string()
}

/// The name `Use a test patient from ...` gives the row: the last word of the thing
/// (`patient`), so its columns are `{patient.name}`, `{patient.mrn}`...
pub fn thing_var(thing: &str) -> String {
    thing
        .split_whitespace()
        .last()
        .unwrap_or("row")
        .to_ascii_lowercase()
}

/// Parse a check (what follows `Check that` / `Verify` / `Make sure` ...).
pub fn parse_check(rest: &str) -> Result<(Check, bool), String> {
    static PAGE_NOT: LazyLock<Regex> = LazyLock::new(|| {
        re(
            r"(?:the )?(?:page|screen) (?:does not|doesn't|should not|shouldn't|must not) (?:show|contain|have|say|display)(?: the text)? (.+)",
        )
    });
    static PAGE: LazyLock<Regex> = LazyLock::new(|| {
        re(
            r"(?:the )?(?:page|screen) (?:shows|contains|has|says|displays|reads)(?: the text)? (.+)",
        )
    });
    static TITLE: LazyLock<Regex> = LazyLock::new(|| {
        re(
            r"(?:the )?(?:page |window |tab )?title (is|contains|says|reads|includes)( exactly)? (.+)",
        )
    });
    static URL: LazyLock<Regex> = LazyLock::new(|| {
        re(
            r"(?:the )?(?:url|address|web address|location|link) (?:is|contains|includes|ends with|has) (.+)",
        )
    });
    static QUOTED_SHOWN: LazyLock<Regex> = LazyLock::new(|| {
        re(
            r#"("[^"]+") is (not |no longer )?(?:shown|visible|displayed|on (?:the )?(?:page|screen))"#,
        )
    });
    static COUNT: LazyLock<Regex> = LazyLock::new(|| {
        re(
            r"(.+?) (?:has|have|shows|lists|contains) (\d+|no|zero|none|one|two|three|four|five|six|seven|eight|nine|ten|eleven|twelve|a|an|a single) ((?:\w+ )?)(rows?|lines?|items?|entries|entry|results?|records?|orders?|patients?)",
        )
    });
    static SHOWS_NOT: LazyLock<Regex> = LazyLock::new(|| {
        re(
            r"(.+?) (?:does not|doesn't|should not|shouldn't|must not) (?:show|say|read|contain|display)(?: as)? (.+)",
        )
    });
    static SHOWS: LazyLock<Regex> = LazyLock::new(|| {
        re(r"(.+?) (?:shows|says|reads|contains|displays|is showing)(?: as)?( exactly)? (.+)")
    });
    static VALUE: LazyLock<Regex> =
        LazyLock::new(|| re(r"(.+?) (?:has|holds) (?:the )?value (.+)"));
    static STATE: LazyLock<Regex> = LazyLock::new(|| {
        re(
            r"(.+?) (?:is|are|should be|must be) (not |no longer )?(visible|shown|displayed|on (?:the )?(?:page|screen)|hidden|gone|enabled|disabled|greyed out|grayed out|checked|ticked|selected|unchecked|unticked|empty|blank|focused)",
        )
    });

    let r = rest.trim();
    if let Some(f) = super::office::parse_check(r) {
        return f.map(|(c, n)| (Check::File(c), n));
    }
    if let Some(c) = COUNT.captures(r) {
        let n = number_word(&c[2]).ok_or("not a number")?;
        let unit = match c[4].to_ascii_lowercase().as_str() {
            u if u.starts_with("row") || u.starts_with("line") || u.starts_with("record") => {
                CountUnit::Rows
            }
            u if u.starts_with("order") || u.starts_with("patient") => CountUnit::Rows,
            _ => CountUnit::Items,
        };
        return Ok((
            Check::Count {
                target: c[1].trim().to_string(),
                n,
                unit,
            },
            false,
        ));
    }
    if let Some(c) = PAGE_NOT.captures(r) {
        return Ok((Check::PageShows(unquote(&c[1])), true));
    }
    if let Some(c) = PAGE.captures(r) {
        return Ok((Check::PageShows(unquote(&c[1])), false));
    }
    if let Some(c) = TITLE.captures(r) {
        let exact = c[1].eq_ignore_ascii_case("is") || c.get(2).is_some();
        return Ok((
            Check::Title {
                text: unquote(&c[3]),
                exact,
            },
            false,
        ));
    }
    if let Some(c) = URL.captures(r) {
        return Ok((Check::Address(unquote(&c[1])), false));
    }
    if let Some(c) = QUOTED_SHOWN.captures(r) {
        return Ok((Check::PageShows(unquote(&c[1])), c.get(2).is_some()));
    }
    if let Some(c) = VALUE.captures(r) {
        return Ok((
            Check::Value {
                target: c[1].trim().to_string(),
                value: unquote(&c[2]),
            },
            false,
        ));
    }
    if let Some(c) = STATE.captures(r) {
        let target = c[1].trim().to_string();
        let not = c.get(2).is_some();
        let state = c[3].to_ascii_lowercase();
        let (check, negate) = match state.as_str() {
            "hidden" | "gone" => (Check::Hidden(target), not),
            "enabled" => (Check::Enabled(target), not),
            "disabled" | "greyed out" | "grayed out" => (Check::Disabled(target), not),
            "checked" | "ticked" | "selected" => (Check::Ticked(target), not),
            "unchecked" | "unticked" => (Check::Ticked(target), !not),
            "empty" | "blank" => (Check::Empty(target), not),
            "focused" => (Check::Focused(target), not),
            _ => (Check::Visible(target), not),
        };
        // "is not visible" reads as "is hidden", which also passes when it is not there at all
        return Ok(match (check, negate) {
            (Check::Visible(t), true) => (Check::Hidden(t), false),
            (Check::Hidden(t), true) => (Check::Visible(t), false),
            other => other,
        });
    }
    if let Some(c) = SHOWS_NOT.captures(r) {
        return Ok((
            Check::Shows {
                target: c[1].trim().to_string(),
                text: unquote(&c[2]),
                exact: false,
            },
            true,
        ));
    }
    if let Some(c) = SHOWS.captures(r) {
        return Ok((
            Check::Shows {
                target: c[1].trim().to_string(),
                text: unquote(&c[3]),
                exact: c.get(2).is_some(),
            },
            false,
        ));
    }
    Err(format!(
        "I don't know how to check \"{r}\". Checks read like: the page shows \"Saved\"; \
         the Save button is visible; the Status field shows \"Pending\"; the Orders table has 3 rows"
    ))
}

/// Parse one step line (already without filler words). `Err` explains what was not understood.
pub fn parse_step(line: &str) -> Result<Step, String> {
    static GOTO: LazyLock<Regex> =
        LazyLock::new(|| re(r"(?:go to|goto|open|navigate to|visit|browse to)\s+(.+)"));
    static BACK: LazyLock<Regex> =
        LazyLock::new(|| re(r"go back(?: a page| to the previous page)?"));
    static RELOAD: LazyLock<Regex> =
        LazyLock::new(|| re(r"(?:reload|refresh)(?: the page| the screen)?"));
    static CLICK: LazyLock<Regex> = LazyLock::new(|| {
        re(
            r"(double[- ]?click|double[- ]?tap|right[- ]?click|click|tap|press|hit|select|choose)\s+(?:on\s+)?(.+)",
        )
    });
    static HOVER: LazyLock<Regex> =
        LazyLock::new(|| re(r"(?:hover|move the mouse|point)\s+(?:over|on|to|at)\s+(.+)"));
    static TYPE: LazyLock<Regex> = LazyLock::new(|| {
        re(r#"(?:type|enter|write|put|key in|fill in)\s+("[^"]*"|.+?)\s+(?:into|in|on)\s+(.+)"#)
    });
    static FILL: LazyLock<Regex> =
        LazyLock::new(|| re(r"(?:fill|fill in|set)\s+(.+?)\s+(?:with|to)\s+(.+)"));
    static CLEAR: LazyLock<Regex> =
        LazyLock::new(|| re(r"(?:clear|empty|blank)\s+(?:out\s+)?(.+)"));
    static PRESS_IN: LazyLock<Regex> =
        LazyLock::new(|| re(r"press\s+(.+?)\s+(?:in|on|inside)\s+(.+)"));
    static PRESS: LazyLock<Regex> = LazyLock::new(|| re(r"press\s+(.+)"));
    static SELECT: LazyLock<Regex> =
        LazyLock::new(|| re(r#"(?:select|choose|pick)\s+("[^"]*"|.+?)\s+(?:from|in|for)\s+(.+)"#));
    static TICK: LazyLock<Regex> = LazyLock::new(|| {
        re(
            r"(tick|untick|check the box|uncheck the box|uncheck|turn on|turn off|switch on|switch off)\s+(.+)",
        )
    });
    static UPLOAD: LazyLock<Regex> = LazyLock::new(|| {
        re(r#"(?:upload|attach)\s+(?:the file\s+)?("[^"]*"|.+?)\s+(?:to|into|in|on|using)\s+(.+)"#)
    });
    static WAIT_SECS: LazyLock<Regex> = LazyLock::new(|| {
        re(
            r"wait(?: for)? (\d+(?:\.\d+)?|a|one|two|three|four|five|ten) (seconds?|secs?|s|minutes?)",
        )
    });
    static WAIT_FOR: LazyLock<Regex> = LazyLock::new(|| {
        re(
            r"wait (?:for|until)\s+(.+?)(?:\s+(?:to|is|has)\s+(appear|appears|show|shows|be shown|be visible|visible|shown|disappear|disappears|go away|gone away|be hidden|hidden|close|closes|closed|gone))?",
        )
    });
    static SHOT: LazyLock<Regex> = LazyLock::new(|| {
        re(r"take (?:a )?(?:screenshot|screen shot|picture)(?:\s+(?:called|named|as)\s+(.+))?")
    });
    static REMEMBER: LazyLock<Regex> =
        LazyLock::new(|| re(r#"(?:remember|save|note down|keep)\s+("[^"]*"|.+?)\s+as\s+(.+)"#));
    static MAKE_UP: LazyLock<Regex> = LazyLock::new(|| {
        re(
            r"(?:make up|invent|create|pick)\s+(?:a\s+|an\s+)?(?:new\s+)?unique\s+(?:name\s+|value\s+)?(?:like\s+|from\s+|starting with\s+)?(.+?)\s+as\s+(.+)",
        )
    });
    static USE: LazyLock<Regex> = LazyLock::new(|| {
        re(
            r#"use\s+(?:a\s+|an\s+|the\s+|any\s+|one\s+)?([\w][\w -]*?)\s*(?:("[^"]+")\s+)?from\s+(?:the\s+)?(.+?)(?:\s+(?:set|list|data))?(?:\s+where\s+(.+?)\s+(?:is|=|equals)\s+(.+))?"#,
        )
    });
    static NOTE: LazyLock<Regex> = LazyLock::new(|| re(r"(?:note|comment|say)\s*:?\s+(.+)"));
    static CHECK: LazyLock<Regex> = LazyLock::new(|| {
        re(
            r"(?:check|verify|expect|assert|make sure|ensure|confirm|see|validate)\s+(?:that\s+)?(.+)",
        )
    });

    let l = line.trim();
    if l.is_empty() {
        return Err("empty step".into());
    }
    // Word, Excel, CSV and PDF lines name a file, so they never read as a browser step
    if let Some(o) = super::office::parse(l) {
        return o.map(Step::Office);
    }
    if BACK.is_match(l) {
        return Ok(Step::Back);
    }
    if RELOAD.is_match(l) {
        return Ok(Step::Reload);
    }
    if let Some(c) = SHOT.captures(l) {
        return Ok(Step::Screenshot(c.get(1).map(|m| unquote(m.as_str()))));
    }
    if let Some(c) = WAIT_SECS.captures(l) {
        let n = match c[1].to_ascii_lowercase().as_str() {
            "a" | "one" => 1.0,
            w => number_word(w)
                .map(|n| n as f64)
                .or_else(|| w.parse().ok())
                .unwrap_or(1.0),
        };
        let mult = if c[2].to_ascii_lowercase().starts_with("min") {
            60.0
        } else {
            1.0
        };
        return Ok(Step::WaitSeconds(n * mult));
    }
    if let Some(c) = WAIT_FOR.captures(l) {
        let gone = c.get(2).is_some_and(|m| {
            let w = m.as_str().to_ascii_lowercase();
            w.contains("disappear")
                || w.contains("away")
                || w.contains("hidden")
                || w.contains("close")
                || w == "gone"
        });
        return Ok(Step::WaitFor {
            target: c[1].trim().to_string(),
            gone,
        });
    }
    if let Some(c) = CHECK.captures(l) {
        // "Check the box Allergies" ticks; everything else after "Check" is a check
        if !c[1].to_ascii_lowercase().starts_with("the box ") {
            let (check, negate) = parse_check(&c[1])?;
            return Ok(Step::Check { check, negate });
        }
    }
    if let Some(c) = MAKE_UP.captures(l) {
        return Ok(Step::Remember {
            what: Remember::Unique(unquote(&c[1])),
            var: var_name(&c[2]),
        });
    }
    if let Some(c) = REMEMBER.captures(l) {
        let what = c[1].trim();
        let quoted = what.starts_with('"') && what.ends_with('"') && what.len() >= 2;
        let what = if quoted {
            Remember::Value(unquote(what))
        } else {
            let t = what
                .strip_prefix("the text of ")
                .or_else(|| what.strip_prefix("the text in "))
                .or_else(|| what.strip_prefix("the value of "))
                .unwrap_or(what);
            Remember::TextOf(t.to_string())
        };
        return Ok(Step::Remember {
            what,
            var: var_name(&c[2]),
        });
    }
    if let Some(c) = USE.captures(l) {
        let thing = c[1].trim();
        let pick = match (c.get(2), c.get(4), c.get(5)) {
            (Some(v), _, _) => Pick::Value(unquote(v.as_str())),
            (None, Some(col), Some(v)) => Pick::Where(unquote(col.as_str()), unquote(v.as_str())),
            _ => Pick::Any,
        };
        return Ok(Step::Use {
            var: thing_var(thing),
            set: unquote(&c[3]),
            pick,
        });
    }
    if let Some(c) = UPLOAD.captures(l) {
        return Ok(Step::Upload {
            file: unquote(&c[1]),
            target: c[2].trim().to_string(),
        });
    }
    if let Some(c) = TYPE.captures(l) {
        return Ok(Step::Type {
            text: unquote(&c[1]),
            target: c[2].trim().to_string(),
        });
    }
    if let Some(c) = FILL.captures(l) {
        return Ok(Step::Type {
            text: unquote(&c[2]),
            target: c[1].trim().to_string(),
        });
    }
    if let Some(c) = CLEAR.captures(l) {
        return Ok(Step::Clear(c[1].trim().to_string()));
    }
    if let Some(c) = TICK.captures(l) {
        let w = c[1].to_ascii_lowercase();
        let on = !(w.starts_with("un") || w.ends_with("off"));
        return Ok(Step::Tick {
            target: c[2].trim().to_string(),
            on,
        });
    }
    if let Some(c) = PRESS_IN.captures(l)
        && let Some(k) = key_name(&c[1])
    {
        return Ok(Step::Press {
            key: k,
            target: Some(c[2].trim().to_string()),
        });
    }
    if let Some(c) = PRESS.captures(l)
        && let Some(k) = key_name(&c[1])
    {
        return Ok(Step::Press {
            key: k,
            target: None,
        });
    }
    if let Some(c) = SELECT.captures(l) {
        return Ok(Step::Select {
            option: unquote(&c[1]),
            target: c[2].trim().to_string(),
        });
    }
    if let Some(c) = GOTO.captures(l) {
        let what = c[1].trim();
        if looks_like_address(what) {
            return Ok(Step::GoTo(unquote(what)));
        }
        // "Go to the Meds tab": a tab, link or button to click
        return Ok(Step::Click {
            target: what.to_string(),
            kind: ClickKind::Single,
        });
    }
    if let Some(c) = HOVER.captures(l) {
        return Ok(Step::Hover(c[1].trim().to_string()));
    }
    if let Some(c) = CLICK.captures(l) {
        let w = c[1].to_ascii_lowercase().replace([' ', '-'], "");
        let kind = if w.starts_with("double") {
            ClickKind::Double
        } else if w.starts_with("right") {
            ClickKind::Right
        } else {
            ClickKind::Single
        };
        return Ok(Step::Click {
            target: c[2].trim().to_string(),
            kind,
        });
    }
    if let Some(c) = NOTE.captures(l) {
        return Ok(Step::Note(unquote(&c[1])));
    }
    Err(unknown_step(l))
}

/// The words a step can start with, for "did you mean".
pub const VERBS: &[&str] = &[
    "Go to",
    "Open",
    "Go back",
    "Reload",
    "Click",
    "Double-click",
    "Right-click",
    "Hover over",
    "Type",
    "Enter",
    "Fill",
    "Clear",
    "Press",
    "Select",
    "Choose",
    "Tick",
    "Untick",
    "Upload",
    "Wait for",
    "Wait",
    "Take a screenshot",
    "Remember",
    "Make up a unique",
    "Use",
    "Note",
    "Check",
    "Verify",
    "Make sure",
];

/// Edit distance where swapping two neighbouring letters counts as one edit ("Tpye" is one
/// from "Type").
fn distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut d = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    for (i, row) in d.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, cell) in d[0].iter_mut().enumerate() {
        *cell = j;
    }
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            d[i][j] = (d[i - 1][j] + 1)
                .min(d[i][j - 1] + 1)
                .min(d[i - 1][j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                d[i][j] = d[i][j].min(d[i - 2][j - 2] + 1);
            }
        }
    }
    d[a.len()][b.len()]
}

/// The closest of `options` to the start of `line`, when it is close enough to be a typo.
pub fn did_you_mean<'a>(line: &str, options: impl IntoIterator<Item = &'a str>) -> Option<String> {
    let low = line.to_ascii_lowercase();
    let mut best: Option<(usize, &str)> = None;
    for o in options {
        let n = o.split_whitespace().count();
        let head: String = low.split_whitespace().take(n).collect::<Vec<_>>().join(" ");
        let d = distance(&head, &o.to_ascii_lowercase());
        let limit = (o.len() / 3).max(1);
        if d <= limit && best.is_none_or(|(bd, _)| d < bd) {
            best = Some((d, o));
        }
    }
    best.map(|(_, o)| o.to_string())
}

fn unknown_step(l: &str) -> String {
    match did_you_mean(l, VERBS.iter().copied()) {
        Some(v) => format!("I don't know how to \"{l}\". Did you mean \"{v} ...\"?"),
        None => format!(
            "I don't know how to \"{l}\". Steps start with a word like Go to, Click, Type, \
             Select, Tick, Press, Wait for, Use or Check, or are a recipe's name"
        ),
    }
}

impl Step {
    /// Every text field, for filling in `{name}` placeholders.
    pub fn map_text(
        &self,
        f: &mut impl FnMut(&str) -> Result<String, String>,
    ) -> Result<Step, String> {
        let mut g = |s: &String| f(s);
        Ok(match self {
            Step::GoTo(u) => Step::GoTo(g(u)?),
            Step::Back => Step::Back,
            Step::Reload => Step::Reload,
            Step::Click { target, kind } => Step::Click {
                target: g(target)?,
                kind: *kind,
            },
            Step::Hover(t) => Step::Hover(g(t)?),
            Step::Type { text, target } => Step::Type {
                text: g(text)?,
                target: g(target)?,
            },
            Step::Clear(t) => Step::Clear(g(t)?),
            Step::Press { key, target } => Step::Press {
                key: g(key)?,
                target: match target {
                    Some(t) => Some(g(t)?),
                    None => None,
                },
            },
            Step::Select { option, target } => Step::Select {
                option: g(option)?,
                target: g(target)?,
            },
            Step::Tick { target, on } => Step::Tick {
                target: g(target)?,
                on: *on,
            },
            Step::Upload { file, target } => Step::Upload {
                file: g(file)?,
                target: g(target)?,
            },
            Step::WaitFor { target, gone } => Step::WaitFor {
                target: g(target)?,
                gone: *gone,
            },
            Step::WaitSeconds(s) => Step::WaitSeconds(*s),
            Step::Screenshot(n) => Step::Screenshot(match n {
                Some(n) => Some(g(n)?),
                None => None,
            }),
            Step::Remember { what, var } => Step::Remember {
                what: match what {
                    Remember::Value(v) => Remember::Value(g(v)?),
                    Remember::TextOf(t) => Remember::TextOf(g(t)?),
                    Remember::Unique(p) => Remember::Unique(g(p)?),
                },
                var: var.clone(),
            },
            Step::Use { var, set, pick } => Step::Use {
                var: var.clone(),
                set: g(set)?,
                pick: match pick {
                    Pick::Any => Pick::Any,
                    Pick::Value(v) => Pick::Value(g(v)?),
                    Pick::Where(c, v) => Pick::Where(g(c)?, g(v)?),
                },
            },
            Step::Note(n) => Step::Note(g(n)?),
            Step::Check { check, negate } => Step::Check {
                check: match check {
                    Check::PageShows(t) => Check::PageShows(g(t)?),
                    Check::Visible(t) => Check::Visible(g(t)?),
                    Check::Hidden(t) => Check::Hidden(g(t)?),
                    Check::Enabled(t) => Check::Enabled(g(t)?),
                    Check::Disabled(t) => Check::Disabled(g(t)?),
                    Check::Ticked(t) => Check::Ticked(g(t)?),
                    Check::Empty(t) => Check::Empty(g(t)?),
                    Check::Focused(t) => Check::Focused(g(t)?),
                    Check::Shows {
                        target,
                        text,
                        exact,
                    } => Check::Shows {
                        target: g(target)?,
                        text: g(text)?,
                        exact: *exact,
                    },
                    Check::Value { target, value } => Check::Value {
                        target: g(target)?,
                        value: g(value)?,
                    },
                    Check::Title { text, exact } => Check::Title {
                        text: g(text)?,
                        exact: *exact,
                    },
                    Check::Address(a) => Check::Address(g(a)?),
                    Check::Count { target, n, unit } => Check::Count {
                        target: g(target)?,
                        n: *n,
                        unit: *unit,
                    },
                    Check::File(c) => Check::File(c.map_text(&mut |s, _| f(s))?),
                },
                negate: *negate,
            },
            Step::Office(o) => Step::Office(o.map_text(&mut |s, _| f(s))?),
        })
    }

    /// The elements this step names, to check that each reads as a target.
    pub fn targets(&self) -> Vec<&str> {
        match self {
            Step::Click { target, .. }
            | Step::Hover(target)
            | Step::Type { target, .. }
            | Step::Clear(target)
            | Step::Select { target, .. }
            | Step::Tick { target, .. }
            | Step::Upload { target, .. }
            | Step::WaitFor { target, .. } => vec![target],
            Step::Press {
                target: Some(t), ..
            } => vec![t],
            Step::Remember {
                what: Remember::TextOf(t),
                ..
            } => vec![t],
            Step::Check {
                check:
                    Check::Visible(t)
                    | Check::Hidden(t)
                    | Check::Enabled(t)
                    | Check::Disabled(t)
                    | Check::Ticked(t)
                    | Check::Empty(t)
                    | Check::Focused(t)
                    | Check::Shows { target: t, .. }
                    | Check::Value { target: t, .. }
                    | Check::Count { target: t, .. }
                    | Check::File(FileCheck::MatchesTable { target: t, .. }),
                ..
            } => vec![t],
            Step::Office(OfficeStep::Download { target, .. }) => vec![target],
            _ => vec![],
        }
    }

    /// What the step does, in a few words (for `--explain` and error messages).
    pub fn describe(&self) -> String {
        match self {
            Step::GoTo(u) => format!("open the address {u}"),
            Step::Back => "go back a page".into(),
            Step::Reload => "reload the page".into(),
            Step::Click { target, kind } => format!(
                "{} {target}",
                match kind {
                    ClickKind::Single => "click",
                    ClickKind::Double => "double-click",
                    ClickKind::Right => "right-click",
                }
            ),
            Step::Hover(t) => format!("move the mouse over {t}"),
            Step::Type { text, target } => format!("type {text:?} into {target}"),
            Step::Clear(t) => format!("clear {t}"),
            Step::Press { key, target: None } => format!("press the {key} key"),
            Step::Press {
                key,
                target: Some(t),
            } => format!("press the {key} key in {t}"),
            Step::Select { option, target } => format!("choose {option:?} in {target}"),
            Step::Tick { target, on: true } => format!("tick {target}"),
            Step::Tick { target, on: false } => format!("untick {target}"),
            Step::Upload { file, target } => format!("upload the file {file} with {target}"),
            Step::WaitFor {
                target,
                gone: false,
            } => format!("wait until {target} shows"),
            Step::WaitFor { target, gone: true } => format!("wait until {target} goes away"),
            Step::WaitSeconds(s) => format!("wait {s} s"),
            Step::Screenshot(n) => match n {
                Some(n) => format!("take a screenshot called {n:?}"),
                None => "take a screenshot".into(),
            },
            Step::Remember { what, var } => match what {
                Remember::Value(v) => format!("set {{{var}}} to {v:?}"),
                Remember::TextOf(t) => format!("keep the text of {t} as {{{var}}}"),
                Remember::Unique(p) => format!("make up a unique {p:?} as {{{var}}}"),
            },
            Step::Use { var, set, pick } => match pick {
                Pick::Any => format!("pick a row of {set} as {{{var}}}"),
                Pick::Value(v) => format!("pick the row of {set} with {v:?} as {{{var}}}"),
                Pick::Where(c, v) => {
                    format!("pick a row of {set} whose {c} is {v:?} as {{{var}}}")
                }
            },
            Step::Note(n) => format!("add the note {n:?} to the report"),
            Step::Check { check, negate } => {
                let (does, is) = if *negate {
                    ("does not show", "is not")
                } else {
                    ("shows", "is")
                };
                match check {
                    Check::PageShows(t) => format!("check the page {does} {t:?}"),
                    Check::Visible(t) => format!("check {t} {is} visible"),
                    Check::Hidden(t) => format!("check {t} {is} hidden or gone"),
                    Check::Enabled(t) => format!("check {t} {is} enabled"),
                    Check::Disabled(t) => format!("check {t} {is} disabled"),
                    Check::Ticked(t) => format!("check {t} {is} ticked"),
                    Check::Empty(t) => format!("check {t} {is} empty"),
                    Check::Focused(t) => format!("check {t} {is} focused"),
                    Check::Shows {
                        target,
                        text,
                        exact,
                    } => format!(
                        "check {target} {does} {}{text:?}",
                        if *exact { "exactly " } else { "" }
                    ),
                    Check::Value { target, value } => format!(
                        "check {target} {} the value {value:?}",
                        if *negate { "does not hold" } else { "holds" }
                    ),
                    Check::Title { text, exact } => format!(
                        "check the title {}{} {text:?}",
                        if *negate { "does not " } else { "" },
                        match (exact, negate) {
                            (true, false) => "is",
                            (true, true) => "equal",
                            (false, false) => "contains",
                            (false, true) => "contain",
                        }
                    ),
                    Check::Address(a) => format!(
                        "check the address {} {a:?}",
                        if *negate {
                            "does not contain"
                        } else {
                            "contains"
                        }
                    ),
                    Check::Count { target, n, unit } => format!(
                        "check {target} has {n} {}{}",
                        match unit {
                            CountUnit::Rows => "row",
                            CountUnit::Items => "item",
                        },
                        if *n == 1 { "" } else { "s" }
                    ),
                    Check::File(c) => c.describe(*negate),
                }
            }
            Step::Office(o) => o.describe(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> Step {
        parse_step(&strip_filler(s)).unwrap_or_else(|e| panic!("{s}: {e}"))
    }

    #[test]
    fn actions() {
        assert_eq!(p("Go to /order-desk/"), Step::GoTo("/order-desk/".into()));
        assert_eq!(
            p("Open https://example.com"),
            Step::GoTo("https://example.com".into())
        );
        assert_eq!(
            p("Go to the Meds tab."),
            Step::Click {
                target: "the Meds tab".into(),
                kind: ClickKind::Single
            }
        );
        assert_eq!(
            p("Then I click on Search"),
            Step::Click {
                target: "Search".into(),
                kind: ClickKind::Single
            }
        );
        assert_eq!(
            p("Double-click the ORD-1002 row"),
            Step::Click {
                target: "the ORD-1002 row".into(),
                kind: ClickKind::Double
            }
        );
        assert_eq!(
            p(r#"Type "Riley" into Search orders"#),
            Step::Type {
                text: "Riley".into(),
                target: "Search orders".into()
            }
        );
        assert_eq!(
            p("Enter 500 in the Dose field"),
            Step::Type {
                text: "500".into(),
                target: "the Dose field".into()
            }
        );
        assert_eq!(
            p("Fill Customer with \u{201C}Avery Stone\u{201D}"),
            Step::Type {
                text: "Avery Stone".into(),
                target: "Customer".into()
            }
        );
        assert_eq!(
            p("Press Enter"),
            Step::Press {
                key: "Enter".into(),
                target: None
            }
        );
        assert_eq!(
            p("Press ctrl+a in Notes"),
            Step::Press {
                key: "Control+a".into(),
                target: Some("Notes".into())
            }
        );
        // "Press" on something that is not a key is a click
        assert_eq!(
            p("Press the Save button"),
            Step::Click {
                target: "the Save button".into(),
                kind: ClickKind::Single
            }
        );
        assert_eq!(
            p("Select \"Cable kit\" from Item"),
            Step::Select {
                option: "Cable kit".into(),
                target: "Item".into()
            }
        );
        assert_eq!(
            p("Select the Notes tab"),
            Step::Click {
                target: "the Notes tab".into(),
                kind: ClickKind::Single
            }
        );
        assert_eq!(
            p("Tick Allergies reviewed"),
            Step::Tick {
                target: "Allergies reviewed".into(),
                on: true
            }
        );
        assert_eq!(
            p("Untick Allergies reviewed"),
            Step::Tick {
                target: "Allergies reviewed".into(),
                on: false
            }
        );
        assert_eq!(
            p("Check the box Allergies reviewed"),
            Step::Tick {
                target: "Allergies reviewed".into(),
                on: true
            }
        );
        assert_eq!(
            p("Upload \"files/scan.pdf\" to Attachment"),
            Step::Upload {
                file: "files/scan.pdf".into(),
                target: "Attachment".into()
            }
        );
        assert_eq!(
            p("Wait for the Results table to appear"),
            Step::WaitFor {
                target: "the Results table".into(),
                gone: false
            }
        );
        assert_eq!(
            p("Wait for the spinner to disappear"),
            Step::WaitFor {
                target: "the spinner".into(),
                gone: true
            }
        );
        assert_eq!(p("Wait 2 seconds"), Step::WaitSeconds(2.0));
        assert_eq!(
            p("Take a screenshot called \"chart\""),
            Step::Screenshot(Some("chart".into()))
        );
        assert_eq!(
            p("Remember the text of the Order number as {order}"),
            Step::Remember {
                what: Remember::TextOf("the Order number".into()),
                var: "order".into()
            }
        );
        assert_eq!(
            p("Make up a unique name like \"Test Patient\" as {new patient}"),
            Step::Remember {
                what: Remember::Unique("Test Patient".into()),
                var: "new patient".into()
            }
        );
        assert_eq!(
            p("Use a test patient from the oncology set"),
            Step::Use {
                var: "patient".into(),
                set: "oncology".into(),
                pick: Pick::Any
            }
        );
        assert_eq!(
            p("Use a patient from patients where unit is Oncology"),
            Step::Use {
                var: "patient".into(),
                set: "patients".into(),
                pick: Pick::Where("unit".into(), "Oncology".into())
            }
        );
        assert_eq!(
            p("Use the patient \"Smith, John\" from patients"),
            Step::Use {
                var: "patient".into(),
                set: "patients".into(),
                pick: Pick::Value("Smith, John".into())
            }
        );
    }

    #[test]
    fn checks() {
        let c = |s: &str| match p(s) {
            Step::Check { check, negate } => (check, negate),
            other => panic!("{s}: {other:?}"),
        };
        assert_eq!(
            c("Check the page shows \"1 order\""),
            (Check::PageShows("1 order".into()), false)
        );
        assert_eq!(
            c("Make sure the page doesn't show Error"),
            (Check::PageShows("Error".into()), true)
        );
        assert_eq!(
            c("Check \"Saved\" is shown"),
            (Check::PageShows("Saved".into()), false)
        );
        assert_eq!(
            c("Verify the Save button is disabled"),
            (Check::Disabled("the Save button".into()), false)
        );
        assert_eq!(
            c("Check the Save button is not visible"),
            (Check::Hidden("the Save button".into()), false)
        );
        assert_eq!(
            c("Check Allergies reviewed is unticked"),
            (Check::Ticked("Allergies reviewed".into()), true)
        );
        assert_eq!(
            c("Check the order shows as pending"),
            (
                Check::Shows {
                    target: "the order".into(),
                    text: "pending".into(),
                    exact: false
                },
                false
            )
        );
        assert_eq!(
            c("Check the Status field shows exactly \"Pending\""),
            (
                Check::Shows {
                    target: "the Status field".into(),
                    text: "Pending".into(),
                    exact: true
                },
                false
            )
        );
        assert_eq!(
            c("Check the Orders table has 1 row"),
            (
                Check::Count {
                    target: "the Orders table".into(),
                    n: 1,
                    unit: CountUnit::Rows
                },
                false
            )
        );
        assert_eq!(
            c("Check the Orders table has no rows"),
            (
                Check::Count {
                    target: "the Orders table".into(),
                    n: 0,
                    unit: CountUnit::Rows
                },
                false
            )
        );
        assert_eq!(
            c("Check the title is \"Order desk 1.0: Orders\""),
            (
                Check::Title {
                    text: "Order desk 1.0: Orders".into(),
                    exact: true
                },
                false
            )
        );
        assert_eq!(
            c("Check the address contains new.html"),
            (Check::Address("new.html".into()), false)
        );
        assert_eq!(
            c("Check Customer has the value \"Avery Stone\""),
            (
                Check::Value {
                    target: "Customer".into(),
                    value: "Avery Stone".into()
                },
                false
            )
        );
        assert_eq!(
            c("Check the Status does not show Verified"),
            (
                Check::Shows {
                    target: "the Status".into(),
                    text: "Verified".into(),
                    exact: false
                },
                true
            )
        );
    }

    #[test]
    fn explains_what_it_did_not_understand() {
        let e = parse_step("Clik Save").unwrap_err();
        assert!(e.contains("Did you mean \"Click"), "{e}");
        let e = parse_step("Check the weather").unwrap_err();
        assert!(e.contains("don't know how to check"), "{e}");
    }

    #[test]
    fn keys() {
        assert_eq!(key_name("Esc").as_deref(), Some("Escape"));
        assert_eq!(key_name("the down arrow key").as_deref(), Some("ArrowDown"));
        assert_eq!(key_name("Ctrl+Shift+S").as_deref(), Some("Control+Shift+s"));
        assert_eq!(key_name("F5").as_deref(), Some("F5"));
        assert_eq!(key_name("the Save button"), None);
    }

    #[test]
    fn the_other_actions() {
        assert_eq!(p("Go back"), Step::Back);
        assert_eq!(p("Go back to the previous page."), Step::Back);
        assert_eq!(p("Reload the page"), Step::Reload);
        assert_eq!(p("Refresh"), Step::Reload);
        assert_eq!(
            p("Right-click the Okafor, Ada link"),
            Step::Click {
                target: "the Okafor, Ada link".into(),
                kind: ClickKind::Right
            }
        );
        assert_eq!(
            p("Tap Search"),
            Step::Click {
                target: "Search".into(),
                kind: ClickKind::Single
            }
        );
        assert_eq!(
            p("Hover over the Help button"),
            Step::Hover("the Help button".into())
        );
        assert_eq!(p("Clear New note"), Step::Clear("New note".into()));
        assert_eq!(
            p("Turn on Urgent"),
            Step::Tick {
                target: "Urgent".into(),
                on: true
            }
        );
        assert_eq!(
            p("Switch off Dark mode"),
            Step::Tick {
                target: "Dark mode".into(),
                on: false
            }
        );
        assert_eq!(
            p("Choose Doctor in Role"),
            Step::Select {
                option: "Doctor".into(),
                target: "Role".into()
            }
        );
        assert_eq!(p("Wait 1 minute"), Step::WaitSeconds(60.0));
        assert_eq!(p("Wait a second"), Step::WaitSeconds(1.0));
        assert_eq!(
            p("Wait for the Results table"),
            Step::WaitFor {
                target: "the Results table".into(),
                gone: false
            }
        );
        assert_eq!(p("Take a screenshot"), Step::Screenshot(None));
        assert_eq!(
            p("Remember \"Bed rails up\" as {note}"),
            Step::Remember {
                what: Remember::Value("Bed rails up".into()),
                var: "note".into()
            }
        );
        assert_eq!(
            p("Remember the Room as room"),
            Step::Remember {
                what: Remember::TextOf("the Room".into()),
                var: "room".into()
            }
        );
        assert_eq!(
            p("Note \"checked by hand\""),
            Step::Note("checked by hand".into())
        );
        assert_eq!(p("Open orders.html"), Step::GoTo("orders.html".into()));
    }

    #[test]
    fn quotes_keep_joining_words() {
        // "into" inside the quotes is part of the text, not where to type it
        assert_eq!(
            p(r#"Type "log into the app" into Notes"#),
            Step::Type {
                text: "log into the app".into(),
                target: "Notes".into()
            }
        );
        assert_eq!(
            p(r#"Select "Pick from list" from Mode"#),
            Step::Select {
                option: "Pick from list".into(),
                target: "Mode".into()
            }
        );
        assert_eq!(
            p(r#"Upload "a to b.pdf" to Attachment"#),
            Step::Upload {
                file: "a to b.pdf".into(),
                target: "Attachment".into()
            }
        );
    }

    #[test]
    fn filler_words_and_punctuation() {
        assert_eq!(strip_filler("Then I click Save."), "click Save");
        assert_eq!(strip_filler("And then, we should see it!"), "see it");
        assert_eq!(strip_filler("  Given   the   page  "), "the page");
        assert_eq!(tidy("\u{201C}Saved\u{201D}\u{00A0}now"), "\"Saved\" now");
        assert_eq!(unquote("\"Smith, John\""), "Smith, John");
        assert_eq!(unquote("'Riley'"), "Riley");
        assert_eq!(unquote("\"a\" and \"b\""), "\"a\" and \"b\"");
    }

    #[test]
    fn the_other_checks() {
        let c = |s: &str| match p(s) {
            Step::Check { check, negate } => (check, negate),
            other => panic!("{s}: {other:?}"),
        };
        assert_eq!(
            c("Check the Sign in button is enabled"),
            (Check::Enabled("the Sign in button".into()), false)
        );
        assert_eq!(
            c("Check the Save button is greyed out"),
            (Check::Disabled("the Save button".into()), false)
        );
        assert_eq!(
            c("Check New note is focused"),
            (Check::Focused("New note".into()), false)
        );
        assert_eq!(
            c("Check New note is empty"),
            (Check::Empty("New note".into()), false)
        );
        assert_eq!(
            c("Check Notes is not empty"),
            (Check::Empty("Notes".into()), true)
        );
        assert_eq!(
            c("Check the Patient actions menu is visible"),
            (Check::Visible("the Patient actions menu".into()), false)
        );
        assert_eq!(
            c("Check the spinner is hidden"),
            (Check::Hidden("the spinner".into()), false)
        );
        assert_eq!(
            c("Check the spinner is not hidden"),
            (Check::Visible("the spinner".into()), false)
        );
        assert_eq!(
            c("Check Urgent is ticked"),
            (Check::Ticked("Urgent".into()), false)
        );
        assert_eq!(
            c("Check Urgent is not ticked"),
            (Check::Ticked("Urgent".into()), true)
        );
        assert_eq!(
            c("Check the title contains Orders"),
            (
                Check::Title {
                    text: "Orders".into(),
                    exact: false
                },
                false
            )
        );
        assert_eq!(
            c("Check the Notes list has 2 items"),
            (
                Check::Count {
                    target: "the Notes list".into(),
                    n: 2,
                    unit: CountUnit::Items
                },
                false
            )
        );
        assert_eq!(
            c("Check the page has three rows"),
            (
                Check::Count {
                    target: "the page".into(),
                    n: 3,
                    unit: CountUnit::Rows
                },
                false
            )
        );
        assert_eq!(
            c("Check \"Error\" is not shown"),
            (Check::PageShows("Error".into()), true)
        );
        assert_eq!(
            c("Make sure that the Status says Pending"),
            (
                Check::Shows {
                    target: "the Status".into(),
                    text: "Pending".into(),
                    exact: false
                },
                false
            )
        );
    }

    #[test]
    fn placeholders_are_filled_everywhere() {
        let step = p("Check the row with {med} shows {status}");
        let filled = step
            .map_text(&mut |s| Ok(s.replace("{med}", "Tylenol").replace("{status}", "Pending")))
            .unwrap();
        assert_eq!(
            filled,
            Step::Check {
                check: Check::Shows {
                    target: "the row with Tylenol".into(),
                    text: "Pending".into(),
                    exact: false
                },
                negate: false
            }
        );
        let e = p("Type {who} into Name")
            .map_text(&mut |_| Err("no".to_string()))
            .unwrap_err();
        assert_eq!(e, "no");
    }

    #[test]
    fn describes_steps() {
        assert_eq!(p("Click Search").describe(), "click Search");
        assert_eq!(
            p("Check the Orders table has 1 row").describe(),
            "check the Orders table has 1 row"
        );
        assert_eq!(
            p("Check the page does not show Error").describe(),
            "check the page does not show \"Error\""
        );
        assert_eq!(
            p("Use a patient from patients where unit is Oncology").describe(),
            "pick a row of patients whose unit is \"Oncology\" as {patient}"
        );
    }

    #[test]
    fn did_you_mean_only_for_near_misses() {
        assert_eq!(
            did_you_mean("Tpye x into y", VERBS.iter().copied()).as_deref(),
            Some("Type")
        );
        assert_eq!(did_you_mean("Dance wildly", VERBS.iter().copied()), None);
    }
}
