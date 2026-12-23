//! Convert tests written for other tools into pneumatic steps, so `pneumatic-codegen --convert`
//! can write them out with the same writers as a recording.
//!
//! - Selenium IDE projects (`.side`, JSON): `open`, `click`, `doubleClick`, `mouseOver`, `type`,
//!   `sendKeys` (keys only), `select`, `check`, `uncheck`, `pause`, the `assert*`/`verify*`
//!   text, value, title and element checks, and `waitForElement*`. Locators: `css=`, `id=`,
//!   `name=`, `xpath=` (or a bare `//...`), `linkText=`, `partialLinkText=`.
//! - Scripts written by `playwright codegen` (Python sync or async, pytest, JavaScript or
//!   TypeScript): `goto`, `click`, `dblclick`, `hover`, `fill`, `press`, `check`, `uncheck`,
//!   `set_checked`, `select_option`, `set_input_files`, `drag_to`, `clear`,
//!   `keyboard.press`, `wait_for_timeout`, locators from `locator`, `get_by_role` / `label` /
//!   `text` / `placeholder` / `test_id` / `alt_text` / `title`, `filter(has_text=)`, `first`,
//!   `last`, `nth`, `frame_locator` / `content_frame`, and `expect(...)` with `to_have_text`,
//!   `to_contain_text`, `to_have_value`, `to_be_visible`, `to_be_hidden` and `to_have_title`.
//!   The parser reads one statement at a time, the way codegen writes them.
//!
//! Anything else becomes a `todo` step that the writers turn into a `TODO` comment holding the
//! original text: nothing is dropped without a trace. Values typed into password-like fields,
//! or that look like personal data, become environment variable reads, as in a recording.

use std::sync::OnceLock;

use anyhow::{Context, Result, bail};
use regex::Regex;
use serde_json::Value;

use super::{Action, coalesce, sanitize_ident};
use crate::locator::{
    by_label, by_label_exact, by_placeholder, by_role, by_test_id, by_text, by_text_exact,
};

/// One converted test.
#[derive(Debug, Clone, PartialEq)]
pub struct ConvertedTest {
    /// Unique among the converted tests after [`sanitize_ident`].
    pub name: String,
    /// The first address the test opens (its first `goto`, taken out of `steps`).
    pub start_url: String,
    /// Coalesced steps, secrets already replaced by environment variable names.
    pub steps: Vec<Action>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Converted {
    pub tests: Vec<ConvertedTest>,
    /// The Selenium IDE project's address: pass it as the base URL so the output is relative.
    pub base_url: Option<String>,
}

impl Converted {
    /// Steps that became `TODO` comments, as (test name, original text).
    pub fn todos(&self) -> Vec<(&str, &str)> {
        self.tests
            .iter()
            .flat_map(|t| {
                t.steps
                    .iter()
                    .filter(|a| a.action == "todo")
                    .map(|a| (t.name.as_str(), a.value.as_deref().unwrap_or("")))
            })
            .collect()
    }

    /// Environment variables the output reads, as (test name, variable, step and selector).
    /// Never includes the original value.
    pub fn secrets(&self) -> Vec<(&str, &str, String)> {
        self.tests
            .iter()
            .flat_map(|t| {
                t.steps.iter().filter(|a| a.secret).map(|a| {
                    (
                        t.name.as_str(),
                        a.value.as_deref().unwrap_or(""),
                        format!("{} {}", a.action, a.selector.as_deref().unwrap_or("")),
                    )
                })
            })
            .collect()
    }
}

/// Convert by file name: `.side` is Selenium IDE, anything else a Playwright codegen script.
/// `stem` names a test when the script has no test function (a plain codegen script).
pub fn convert_file(path: &std::path::Path, text: &str) -> Result<Converted> {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("converted");
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "side" | "json" => convert_side(text),
        "py" | "js" | "ts" | "mjs" | "cjs" | "mts" => Ok(convert_playwright(text, stem)),
        _ if text.trim_start().starts_with('{') => convert_side(text),
        _ => Ok(convert_playwright(text, stem)),
    }
}

// ------------------------------------------------------------------------------------------
// shared

fn act(action: &str, selector: Option<String>) -> Action {
    Action {
        action: action.into(),
        selector,
        ..Default::default()
    }
}

fn todo(text: &str) -> Action {
    Action {
        action: "todo".into(),
        value: Some(text.trim().to_string()),
        ..Default::default()
    }
}

/// Field selectors whose typed value is a secret, and values that look like personal data (the
/// same patterns the recorder uses: SSN, card number, email address).
fn secret_selector(sel: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)pass(word|wd|code)?\b|password|pwd|\bpin\b|secret|one-time|\botp\b|cvv|cvc",
        )
        .unwrap()
    })
    .is_match(sel)
}

fn secret_value(v: &str) -> bool {
    static RE: OnceLock<Vec<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        [
            r"\b\d{3}-\d{2}-\d{4}\b",
            r"\b(?:\d[ -]?){13,19}\b",
            r"(?i)[^@\s]+@[^@\s]+\.[a-z]{2,}",
        ]
        .iter()
        .map(|r| Regex::new(r).unwrap())
        .collect()
    })
    .iter()
    .any(|r| r.is_match(v))
}

fn mark_secrets(steps: &mut [Action]) {
    for a in steps {
        let v = a.value.as_deref().unwrap_or("");
        let typed = a.action == "fill"
            && !v.is_empty()
            && (secret_selector(a.selector.as_deref().unwrap_or("")) || secret_value(v));
        let expected = a.action.starts_with("expect_") && secret_value(v);
        if typed || expected {
            a.secret = true;
        }
    }
}

/// Coalesce, take the first `goto` out as the start address, and make names unique.
fn finish(raw: Vec<(String, Vec<Action>)>, base_url: Option<&str>) -> Vec<ConvertedTest> {
    let mut seen: Vec<String> = Vec::new();
    raw.into_iter()
        .map(|(name, mut steps)| {
            mark_secrets(&mut steps);
            let mut steps = coalesce(&steps);
            let start_url = match steps.first() {
                Some(a) if a.action == "goto" => steps.remove(0).url.unwrap_or_default(),
                _ => base_url.unwrap_or("about:blank").to_string(),
            };
            let mut name = if name.trim().is_empty() {
                "converted".to_string()
            } else {
                name
            };
            let mut n = 2;
            let first = name.clone();
            while seen.contains(&sanitize_ident(&name)) {
                name = format!("{first} {n}");
                n += 1;
            }
            seen.push(sanitize_ident(&name));
            ConvertedTest {
                name,
                start_url,
                steps,
            }
        })
        .collect()
}

// ------------------------------------------------------------------------------------------
// Selenium IDE

/// Convert a Selenium IDE project (`.side` JSON). Every test in it becomes one test.
pub fn convert_side(json: &str) -> Result<Converted> {
    let v: Value = serde_json::from_str(json).context("not a Selenium IDE (.side) project")?;
    let base = v["url"]
        .as_str()
        .map(|s| s.trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty());
    let Some(tests) = v["tests"].as_array() else {
        bail!("no `tests` in the .side project");
    };
    let mut raw = Vec::new();
    for t in tests {
        let name = t["name"].as_str().unwrap_or("converted").to_string();
        let mut steps = Vec::new();
        for c in t["commands"].as_array().into_iter().flatten() {
            let s = |k: &str| c[k].as_str().unwrap_or("").to_string();
            let (cmd, target, value) = (s("command"), s("target"), s("value"));
            steps.extend(side_command(&cmd, &target, &value, base.as_deref()));
        }
        raw.push((name, steps));
    }
    Ok(Converted {
        tests: finish(raw, base.as_deref()),
        base_url: base,
    })
}

fn side_command(cmd: &str, target: &str, value: &str, base: Option<&str>) -> Vec<Action> {
    let original = || {
        let mut s = format!("Selenium IDE `{cmd}`");
        if !target.is_empty() {
            s.push_str(&format!(" target `{target}`"));
        }
        if !value.is_empty() {
            s.push_str(&format!(" value `{value}`"));
        }
        s
    };
    if cmd.trim().is_empty() {
        return vec![];
    }
    if cmd.starts_with("//") {
        // a disabled command: keep a trace of it
        return vec![todo(&format!("(disabled) {}", original()))];
    }
    let loc = || side_locator(target);
    let with_loc = |action: &str| match loc() {
        Some(sel) => act(action, Some(sel)),
        None => todo(&original()),
    };
    let expect = |action: &str, expected: &str| match loc() {
        Some(sel) => {
            let mut a = act(action, Some(sel));
            a.value = Some(expected.to_string());
            a
        }
        None => todo(&original()),
    };
    let step = match cmd {
        "open" => {
            let mut a = act("goto", None);
            a.url = Some(join_url(base, target));
            a
        }
        "click" | "clickAt" => with_loc("click"),
        "doubleClick" | "doubleClickAt" => with_loc("dblclick"),
        "mouseOver" => with_loc("hover"),
        "type" => {
            let mut a = with_loc("fill");
            if a.action == "fill" {
                a.value = Some(value.to_string());
            }
            a
        }
        "sendKeys" => {
            let Some(keys) = side_keys(value) else {
                return vec![todo(&original())];
            };
            let Some(sel) = loc() else {
                return vec![todo(&original())];
            };
            return keys
                .into_iter()
                .map(|k| {
                    let mut a = act("press", Some(sel.clone()));
                    a.key = Some(k);
                    a
                })
                .collect();
        }
        "select" => {
            let v = value
                .strip_prefix("label=")
                .or_else(|| value.strip_prefix("value="))
                .unwrap_or(value);
            if value.starts_with("index=") || value.starts_with("id=") || loc().is_none() {
                todo(&original())
            } else {
                let mut a = with_loc("select");
                a.values = vec![v.to_string()];
                a
            }
        }
        "check" => with_loc("check"),
        "uncheck" => with_loc("uncheck"),
        "pause" => {
            let ms = if target.trim().parse::<f64>().is_ok() {
                target
            } else {
                value
            };
            let mut a = act("wait", None);
            a.value = Some(ms.trim().to_string());
            a
        }
        "assertText" | "verifyText" | "waitForText" => expect("expect_text", value),
        "assertValue" | "verifyValue" => expect("expect_value", value),
        "assertTitle" | "verifyTitle" => {
            let mut a = act("expect_title", None);
            a.value = Some(target.to_string());
            a
        }
        // "present" is checked as visible, the closest assertion pneumatic writes
        "assertElementPresent"
        | "verifyElementPresent"
        | "waitForElementPresent"
        | "waitForElementVisible"
        | "assertVisible"
        | "verifyVisible" => with_loc("expect_visible"),
        "assertElementNotPresent"
        | "verifyElementNotPresent"
        | "waitForElementNotPresent"
        | "waitForElementNotVisible"
        | "assertNotVisible"
        | "verifyNotVisible" => with_loc("expect_hidden"),
        _ => todo(&original()),
    };
    vec![step]
}

fn join_url(base: Option<&str>, target: &str) -> String {
    let t = target.trim();
    if t.contains("://") || t.starts_with("about:") || t.starts_with("data:") {
        return t.to_string();
    }
    match base {
        Some(b) if t.is_empty() => format!("{b}/"),
        Some(b) => format!("{}/{}", b.trim_end_matches('/'), t.trim_start_matches('/')),
        None => t.to_string(),
    }
}

/// A Selenium IDE locator as a pneumatic selector.
fn side_locator(target: &str) -> Option<String> {
    let t = target.trim();
    if t.is_empty() {
        return None;
    }
    if t.starts_with("//") || t.starts_with("(//") {
        return Some(format!("xpath={t}"));
    }
    let (kind, rest) = t.split_once('=')?;
    let rest = rest.to_string();
    Some(match kind {
        "css" => rest,
        "xpath" => format!("xpath={rest}"),
        "id" => {
            let ident = rest
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                && rest
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
            if ident {
                format!("#{rest}")
            } else {
                format!("[id={}]", css_str(&rest))
            }
        }
        "name" => format!("[name={}]", css_str(&rest)),
        "linkText" | "link" => by_role("link").name(&rest).exact().to_string(),
        "partialLinkText" => by_role("link").name(&rest).to_string(),
        _ => return None,
    })
}

fn css_str(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// `${KEY_ENTER}${KEY_TAB}` as key names; `None` when the value has text (typing is a fill).
fn side_keys(value: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut rest = value;
    while !rest.is_empty() {
        let inner = rest.strip_prefix("${KEY_")?;
        let (name, after) = inner.split_once('}')?;
        let key = match name {
            "ENTER" | "RETURN" => "Enter".to_string(),
            "TAB" => "Tab".into(),
            "ESC" | "ESCAPE" => "Escape".into(),
            "BACKSPACE" | "BKSP" => "Backspace".into(),
            "DELETE" | "DEL" => "Delete".into(),
            "UP" => "ArrowUp".into(),
            "DOWN" => "ArrowDown".into(),
            "LEFT" => "ArrowLeft".into(),
            "RIGHT" => "ArrowRight".into(),
            "HOME" => "Home".into(),
            "END" => "End".into(),
            "PAGE_UP" | "PAGEUP" => "PageUp".into(),
            "PAGE_DOWN" | "PAGEDOWN" => "PageDown".into(),
            "SPACE" => "Space".into(),
            f if f.starts_with('F')
                && f[1..].parse::<u8>().is_ok_and(|n| (1..=12).contains(&n)) =>
            {
                f.to_string()
            }
            _ => return None,
        };
        out.push(key);
        rest = after;
    }
    (!out.is_empty()).then_some(out)
}

// ------------------------------------------------------------------------------------------
// Playwright codegen scripts

/// Convert a script written by `playwright codegen` (Python or JavaScript/TypeScript, test
/// runner or library style). Each `def test_...` / `test('...')` becomes a test; a library
/// script becomes one test named `stem`.
pub fn convert_playwright(src: &str, stem: &str) -> Converted {
    let mut raw: Vec<(String, Vec<Action>)> = Vec::new();
    let mut pending = String::new();
    let mut pending_raw = String::new();
    for line in src.lines() {
        let t = line.trim();
        if pending.is_empty() {
            if t.is_empty() || t.starts_with('#') || t.starts_with("//") {
                continue;
            }
            // test headers open a block, so they are taken before the bracket count
            match header(t, stem) {
                Some(Stmt::Test(name)) => {
                    raw.push((name, Vec::new()));
                    continue;
                }
                Some(_) => continue,
                None => {}
            }
        }
        if !pending.is_empty() {
            pending.push(' ');
            pending_raw.push('\n');
        }
        pending.push_str(t);
        pending_raw.push_str(line);
        if !balanced(&pending) {
            continue;
        }
        let stmt = std::mem::take(&mut pending);
        let original = std::mem::take(&mut pending_raw);
        match statement(&stmt) {
            Stmt::Skip => {}
            Stmt::Test(name) => raw.push((name, Vec::new())),
            Stmt::Steps(steps) => current(&mut raw, stem).extend(steps),
            Stmt::Todo => current(&mut raw, stem).push(todo(&one_line(&original))),
        }
    }
    if !pending.is_empty() {
        current(&mut raw, stem).push(todo(&one_line(&pending_raw)));
    }
    raw.retain(|(_, s)| !s.is_empty());
    Converted {
        tests: finish(raw, None),
        base_url: None,
    }
}

fn one_line(s: &str) -> String {
    s.lines().map(str::trim).collect::<Vec<_>>().join(" ")
}

fn current<'a>(raw: &'a mut Vec<(String, Vec<Action>)>, stem: &str) -> &'a mut Vec<Action> {
    if raw.is_empty() {
        raw.push((stem.to_string(), Vec::new()));
    }
    &mut raw.last_mut().unwrap().1
}

/// Brackets outside strings are balanced (a statement that spans lines is complete).
fn balanced(s: &str) -> bool {
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut esc = false;
    for c in s.chars() {
        if let Some(q) = quote {
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '"' | '\'' | '`' => quote = Some(c),
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            _ => {}
        }
    }
    // a lone closing line like `});` is complete on its own
    depth <= 0 && quote.is_none()
}

enum Stmt {
    Skip,
    Test(String),
    Steps(Vec<Action>),
    Todo,
}

/// A line that starts a test (`def test_x(page):`, `test('x', async ({ page }) => {`, a
/// library script's `def run(...)` or `(async () => {`) or another block opener codegen writes.
fn header(line: &str, stem: &str) -> Option<Stmt> {
    static TEST_PY: OnceLock<Regex> = OnceLock::new();
    static TEST_JS: OnceLock<Regex> = OnceLock::new();
    static RUN: OnceLock<Regex> = OnceLock::new();
    static OTHER: OnceLock<Regex> = OnceLock::new();
    let test_py = TEST_PY.get_or_init(|| Regex::new(r"^(async\s+)?def\s+(test_\w+)\s*\(").unwrap());
    let test_js = TEST_JS.get_or_init(|| {
        Regex::new(r#"^test(\.only|\.skip)?\(\s*(['"`])(.*?)['"`]\s*,\s*async\s*\("#).unwrap()
    });
    let run = RUN.get_or_init(|| {
        Regex::new(r"^((async\s+)?def\s+run\s*\(|\(\s*async\s*\(\)\s*=>\s*\{$)").unwrap()
    });
    let other = OTHER.get_or_init(|| {
        Regex::new(r"^(test\.describe(\.\w+)?\(.*\{$|(async\s+)?def\s+main\s*\()").unwrap()
    });
    if let Some(c) = test_py.captures(line) {
        let n = &c[2];
        return Some(Stmt::Test(n.strip_prefix("test_").unwrap_or(n).to_string()));
    }
    if let Some(c) = test_js.captures(line) {
        return Some(Stmt::Test(c[3].to_string()));
    }
    if run.is_match(line) {
        return Some(Stmt::Test(stem.to_string()));
    }
    other.is_match(line).then_some(Stmt::Skip)
}

fn statement(stmt: &str) -> Stmt {
    static BOILER: OnceLock<Vec<Regex>> = OnceLock::new();
    let boiler = BOILER.get_or_init(|| {
        [
            r"^(import|from)\s",
            r"^(const|let|var)\s*\{[^}]*\}\s*=\s*require\(",
            r"^(const|let|var)?\s*(browser|context|page)\s*=\s*(await\s+)?(playwright\.)?\w+\.(launch|new_context|newContext|new_page|newPage)\(.*\)\s*;?$",
            r"^(await\s+)?(context|browser|page)\.close\(\)\s*;?$",
            r"^(async\s+)?with\s+(sync|async)_playwright\(\)\s+as\s+\w+\s*:$",
            r"^(await\s+)?run\(\w+\)\s*;?$",
            r"^asyncio\.run\(main\(\)\)$",
            r"^[})(\];\s]+$",
        ]
        .iter()
        .map(|r| Regex::new(r).unwrap())
        .collect()
    });
    if boiler.iter().any(|r| r.is_match(stmt)) {
        return Stmt::Skip;
    }
    let mut s = stmt.trim().trim_end_matches(';').trim();
    if let Some(r) = s.strip_prefix("await ") {
        s = r.trim_start();
    }
    let Ok(chain) = Parser::new(s).whole() else {
        return Stmt::Todo;
    };
    match playwright_step(&chain) {
        Some(steps) => Stmt::Steps(steps),
        None => Stmt::Todo,
    }
}

/// camelCase to snake_case, so JavaScript and Python names map the same way.
fn snake(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if c.is_ascii_uppercase() {
            if !out.is_empty() {
                out.push('_');
            }
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq)]
enum Val {
    Str(String),
    Num(f64),
    Bool(bool),
    Null,
    List(Vec<Val>),
    Obj(Vec<(String, Val)>),
    /// pattern, flags
    Regex(String, String),
    Chain(Chain),
}

#[derive(Debug, Clone, PartialEq)]
struct Chain {
    root: String,
    segs: Vec<Seg>,
}

#[derive(Debug, Clone, PartialEq)]
enum Seg {
    Prop(String),
    Call(Args),
}

#[derive(Debug, Clone, PartialEq, Default)]
struct Args {
    pos: Vec<Val>,
    kw: Vec<(String, Val)>,
}

impl Args {
    fn kw(&self, k: &str) -> Option<&Val> {
        self.kw.iter().find(|(n, _)| n == k).map(|(_, v)| v)
    }
    /// Only these keyword arguments are present (`timeout` is always allowed and ignored).
    fn only(&self, allowed: &[&str]) -> bool {
        self.kw
            .iter()
            .all(|(k, _)| k == "timeout" || allowed.contains(&k.as_str()))
    }
    fn str(&self, i: usize) -> Option<&str> {
        match self.pos.get(i) {
            Some(Val::Str(s)) => Some(s),
            _ => None,
        }
    }
}

/// A small parser for the expressions codegen writes: call chains, strings, numbers,
/// booleans, lists, JavaScript objects and regular expressions.
struct Parser {
    s: Vec<char>,
    i: usize,
}

type PResult<T> = std::result::Result<T, ()>;

impl Parser {
    fn new(s: &str) -> Self {
        Parser {
            s: s.chars().collect(),
            i: 0,
        }
    }

    fn peek(&self) -> Option<char> {
        self.s.get(self.i).copied()
    }

    fn ws(&mut self) {
        while self.peek().is_some_and(char::is_whitespace) {
            self.i += 1;
        }
    }

    fn eat(&mut self, c: char) -> bool {
        self.ws();
        if self.peek() == Some(c) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    fn whole(mut self) -> PResult<Chain> {
        let v = self.value()?;
        self.ws();
        match v {
            Val::Chain(c) if self.i == self.s.len() => Ok(c),
            _ => Err(()),
        }
    }

    fn ident(&mut self) -> PResult<String> {
        self.ws();
        let start = self.i;
        while self
            .peek()
            .is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '$')
        {
            self.i += 1;
        }
        if self.i == start {
            return Err(());
        }
        Ok(self.s[start..self.i].iter().collect())
    }

    fn value(&mut self) -> PResult<Val> {
        self.ws();
        let c = self.peek().ok_or(())?;
        let next = self.s.get(self.i + 1).copied();
        match c {
            '"' | '\'' | '`' => self.string(false).map(Val::Str),
            'r' | 'R' if matches!(next, Some('"' | '\'')) => {
                self.i += 1;
                self.string(true).map(Val::Str)
            }
            '0'..='9' | '-' | '.' => self.number(),
            '[' => {
                self.i += 1;
                let mut items = Vec::new();
                loop {
                    if self.eat(']') {
                        break;
                    }
                    items.push(self.value()?);
                    if !self.eat(',') {
                        if self.eat(']') {
                            break;
                        }
                        return Err(());
                    }
                }
                Ok(Val::List(items))
            }
            '{' => {
                self.i += 1;
                let mut items = Vec::new();
                loop {
                    if self.eat('}') {
                        break;
                    }
                    self.ws();
                    let key = match self.peek() {
                        Some('"' | '\'') => self.string(false)?,
                        _ => self.ident()?,
                    };
                    if !self.eat(':') {
                        return Err(());
                    }
                    items.push((snake(&key), self.value()?));
                    if !self.eat(',') {
                        if self.eat('}') {
                            break;
                        }
                        return Err(());
                    }
                }
                Ok(Val::Obj(items))
            }
            '/' => self.js_regex(),
            _ => {
                let root = self.ident()?;
                match root.as_str() {
                    "True" | "true" => return Ok(Val::Bool(true)),
                    "False" | "false" => return Ok(Val::Bool(false)),
                    "None" | "null" | "undefined" => return Ok(Val::Null),
                    _ => {}
                }
                let mut segs = Vec::new();
                loop {
                    self.ws();
                    match self.peek() {
                        Some('.') => {
                            self.i += 1;
                            segs.push(Seg::Prop(snake(&self.ident()?)));
                        }
                        Some('(') => {
                            self.i += 1;
                            segs.push(Seg::Call(self.args()?));
                        }
                        _ => break,
                    }
                }
                let chain = Chain { root, segs };
                // re.compile("pattern", re.IGNORECASE)
                if let ("re", [Seg::Prop(f), Seg::Call(a)]) =
                    (chain.root.as_str(), chain.segs.as_slice())
                    && f == "compile"
                {
                    let Some(pat) = a.str(0) else { return Err(()) };
                    let ignore_case = |c: &Chain| {
                        c.segs.iter().any(|s| {
                            matches!(s, Seg::Prop(p) if p == "i" || p.replace('_', "") == "ignorecase")
                        })
                    };
                    let flags = match a.pos.get(1) {
                        Some(Val::Chain(c)) if ignore_case(c) => "i",
                        None => "",
                        _ => return Err(()),
                    };
                    return Ok(Val::Regex(pat.to_string(), flags.into()));
                }
                Ok(Val::Chain(chain))
            }
        }
    }

    fn args(&mut self) -> PResult<Args> {
        let mut a = Args::default();
        loop {
            if self.eat(')') {
                break;
            }
            self.ws();
            // keyword argument: name=value (not ==)
            let save = self.i;
            let kw = match self.ident() {
                Ok(n) if self.eat('=') && self.peek() != Some('=') => Some(n),
                _ => {
                    self.i = save;
                    None
                }
            };
            let v = self.value()?;
            match kw {
                Some(k) => a.kw.push((k, v)),
                None => a.pos.push(v),
            }
            if !self.eat(',') {
                if self.eat(')') {
                    break;
                }
                return Err(());
            }
        }
        // a trailing JavaScript options object is keyword arguments
        if let Some(Val::Obj(_)) = a.pos.last()
            && let Some(Val::Obj(o)) = a.pos.pop()
        {
            a.kw.extend(o);
        }
        Ok(a)
    }

    fn string(&mut self, raw: bool) -> PResult<String> {
        let q = self.peek().ok_or(())?;
        self.i += 1;
        let mut out = String::new();
        loop {
            let c = self.peek().ok_or(())?;
            self.i += 1;
            if c == q {
                break;
            }
            if q == '`' && c == '$' && self.peek() == Some('{') {
                return Err(()); // template with an expression
            }
            if c != '\\' {
                out.push(c);
                continue;
            }
            let e = self.peek().ok_or(())?;
            self.i += 1;
            if raw {
                out.push('\\');
                out.push(e);
                continue;
            }
            match e {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                'r' => out.push('\r'),
                '0' => out.push('\0'),
                'u' => {
                    let hex: String = if self.peek() == Some('{') {
                        let end = self.s[self.i..].iter().position(|&c| c == '}').ok_or(())?;
                        let h = self.s[self.i + 1..self.i + end].iter().collect();
                        self.i += end + 1;
                        h
                    } else {
                        let h = self.s.get(self.i..self.i + 4).ok_or(())?.iter().collect();
                        self.i += 4;
                        h
                    };
                    let n = u32::from_str_radix(&hex, 16).map_err(|_| ())?;
                    out.push(char::from_u32(n).ok_or(())?);
                }
                'x' => {
                    let h: String = self.s.get(self.i..self.i + 2).ok_or(())?.iter().collect();
                    self.i += 2;
                    let n = u32::from_str_radix(&h, 16).map_err(|_| ())?;
                    out.push(char::from_u32(n).ok_or(())?);
                }
                other => out.push(other),
            }
        }
        Ok(out)
    }

    fn number(&mut self) -> PResult<Val> {
        let start = self.i;
        if self.peek() == Some('-') {
            self.i += 1;
        }
        while self
            .peek()
            .is_some_and(|c| c.is_ascii_digit() || c == '.' || c == '_')
        {
            self.i += 1;
        }
        let s: String = self.s[start..self.i]
            .iter()
            .filter(|&&c| c != '_')
            .collect();
        s.parse().map(Val::Num).map_err(|_| ())
    }

    fn js_regex(&mut self) -> PResult<Val> {
        self.i += 1;
        let mut pat = String::new();
        let mut class = false;
        loop {
            let c = self.peek().ok_or(())?;
            self.i += 1;
            match c {
                '\\' => {
                    pat.push(c);
                    pat.push(self.peek().ok_or(())?);
                    self.i += 1;
                }
                '[' => {
                    class = true;
                    pat.push(c);
                }
                ']' => {
                    class = false;
                    pat.push(c);
                }
                '/' if !class => break,
                _ => pat.push(c),
            }
        }
        let mut flags = String::new();
        while self.peek().is_some_and(|c| c.is_ascii_alphabetic()) {
            flags.push(self.peek().unwrap());
            self.i += 1;
        }
        Ok(Val::Regex(pat, flags))
    }
}

/// Text or a regular expression as locator text: `None` for anything else.
fn text_arg(v: Option<&Val>) -> Option<(String, bool)> {
    match v? {
        Val::Str(s) => Some((s.clone(), false)),
        Val::Regex(p, f) => Some((format!("/{p}/{f}"), true)),
        _ => None,
    }
}

fn exact(a: &Args) -> bool {
    matches!(a.kw("exact"), Some(Val::Bool(true)))
}

/// Segments that build a locator, from `page`. `None` when one is not supported.
fn locator(segs: &[Seg]) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    let mut i = 0;
    while i < segs.len() {
        let Seg::Prop(name) = &segs[i] else {
            return None;
        };
        let call = match segs.get(i + 1) {
            Some(Seg::Call(a)) => {
                i += 2;
                Some(a)
            }
            _ => {
                i += 1;
                None
            }
        };
        let empty = Args::default();
        let a = call.unwrap_or(&empty);
        let part = match (name.as_str(), call.is_some()) {
            ("first", _) => "nth=0".to_string(),
            ("last", _) => "nth=-1".to_string(),
            ("nth", true) => match a.pos.first() {
                Some(Val::Num(n)) if n.fract() == 0.0 => format!("nth={n}"),
                _ => return None,
            },
            ("content_frame", _) => "enter-frame".to_string(),
            ("locator", true) | ("frame_locator", true) => {
                let sel = a.str(0)?;
                if sel.starts_with("internal:") || !a.only(&["has_text"]) {
                    return None;
                }
                let mut p = sel.to_string();
                if let Some(t) = a.kw("has_text") {
                    let (t, _) = text_arg(Some(t))?;
                    p.push_str(&format!(" >> has-text={t}"));
                }
                if name == "frame_locator" {
                    p.push_str(" >> enter-frame");
                }
                p
            }
            ("filter", true) => {
                if !a.pos.is_empty() || !a.only(&["has_text"]) {
                    return None;
                }
                let (t, _) = text_arg(a.kw("has_text"))?;
                format!("has-text={t}")
            }
            ("get_by_role", true) => {
                let role = a.str(0)?;
                if !a.only(&["name", "exact", "level", "include_hidden"]) {
                    return None;
                }
                let mut r = by_role(role);
                match a.kw("name") {
                    None => {}
                    Some(Val::Str(n)) => {
                        r = r.name(n);
                        if exact(a) {
                            r = r.exact();
                        }
                    }
                    Some(Val::Regex(..)) => {
                        let (re, _) = text_arg(a.kw("name"))?;
                        // a regular expression goes into the selector as written
                        let mut s = r.to_string();
                        s.push_str(&format!("[name={re}]"));
                        if let Some(Val::Num(l)) = a.kw("level") {
                            s.push_str(&format!("[level={l}]"));
                        }
                        parts.push(s);
                        continue;
                    }
                    _ => return None,
                }
                match a.kw("level") {
                    Some(Val::Num(l)) if *l >= 1.0 && *l <= 6.0 => r = r.level(*l as u8),
                    None => {}
                    _ => return None,
                }
                if let Some(Val::Bool(true)) = a.kw("include_hidden") {
                    r = r.include_hidden();
                }
                r.to_string()
            }
            (
                "get_by_label" | "get_by_text" | "get_by_placeholder" | "get_by_alt_text"
                | "get_by_title",
                true,
            ) => {
                if !a.only(&["exact"]) {
                    return None;
                }
                let (t, re) = text_arg(a.pos.first())?;
                match (name.as_str(), re || !exact(a)) {
                    ("get_by_label", true) if re => format!("label={t}"),
                    ("get_by_label", true) => by_label(&t),
                    ("get_by_label", false) => by_label_exact(&t),
                    ("get_by_text", true) if re => format!("text={t}"),
                    ("get_by_text", true) => by_text(&t),
                    ("get_by_text", false) => by_text_exact(&t),
                    ("get_by_placeholder", true) if re => format!("placeholder={t}"),
                    ("get_by_placeholder", _) => by_placeholder(&t),
                    ("get_by_alt_text", _) => format!("alt={t}"),
                    _ => format!("title={t}"),
                }
            }
            ("get_by_test_id", true) => by_test_id(a.str(0)?),
            _ => return None,
        };
        parts.push(part);
    }
    if parts.is_empty() || parts[0].starts_with("nth=") || parts[0] == "enter-frame" {
        return None;
    }
    Some(parts.join(" >> "))
}

/// A whole statement as steps, or `None` to keep it as a TODO.
fn playwright_step(c: &Chain) -> Option<Vec<Action>> {
    match c.root.as_str() {
        "page" => page_step(&c.segs).map(|a| vec![a]),
        "expect" => expect_step(&c.segs).map(|a| vec![a]),
        _ => None,
    }
}

fn page_step(segs: &[Seg]) -> Option<Action> {
    let props: Vec<&str> = segs
        .iter()
        .filter_map(|s| match s {
            Seg::Prop(p) => Some(p.as_str()),
            _ => None,
        })
        .collect();
    let (Some(Seg::Prop(method)), Some(Seg::Call(args))) =
        (segs.len().checked_sub(2).map(|i| &segs[i]), segs.last())
    else {
        return None;
    };
    // page-level calls
    match (props.as_slice(), segs.len()) {
        (["goto"], 2) => {
            if !args.only(&["wait_until"]) {
                return None;
            }
            let mut a = act("goto", None);
            a.url = Some(args.str(0)?.to_string());
            return Some(a);
        }
        (["keyboard", "press"], 3) => {
            let mut a = act("press", None);
            a.key = Some(args.str(0)?.to_string());
            return Some(a);
        }
        (["wait_for_timeout"], 2) => {
            let Some(Val::Num(n)) = args.pos.first() else {
                return None;
            };
            let mut a = act("wait", None);
            a.value = Some(n.to_string());
            return Some(a);
        }
        _ => {}
    }
    // page.click("#sel") and friends: the selector is the first argument
    let (sel, args) = if segs.len() == 2 {
        let sel = args.str(0)?;
        if sel.starts_with("internal:") {
            return None;
        }
        let rest = Args {
            pos: args.pos[1..].to_vec(),
            kw: args.kw.clone(),
        };
        (sel.to_string(), rest)
    } else {
        (locator(&segs[..segs.len() - 2])?, args.clone())
    };
    element_action(method, &sel, &args)
}

fn element_action(method: &str, sel: &str, args: &Args) -> Option<Action> {
    let s = Some(sel.to_string());
    let simple = |name: &str| (args.pos.is_empty() && args.only(&[])).then(|| act(name, s.clone()));
    match method {
        "click" => {
            if !args.pos.is_empty() || !args.only(&["button", "click_count"]) {
                return None;
            }
            let right = match args.kw("button") {
                None => false,
                Some(Val::Str(b)) if b == "left" => false,
                Some(Val::Str(b)) if b == "right" => true,
                _ => return None,
            };
            let double = match args.kw("click_count") {
                None => false,
                Some(Val::Num(n)) if *n == 1.0 => false,
                Some(Val::Num(n)) if *n == 2.0 && !right => true,
                _ => return None,
            };
            Some(act(
                if right {
                    "right_click"
                } else if double {
                    "dblclick"
                } else {
                    "click"
                },
                s,
            ))
        }
        "dblclick" => simple("dblclick"),
        "hover" => simple("hover"),
        "check" => simple("check"),
        "uncheck" => simple("uncheck"),
        "set_checked" => match args.pos.first() {
            Some(Val::Bool(b)) if args.only(&[]) => {
                Some(act(if *b { "check" } else { "uncheck" }, s))
            }
            _ => None,
        },
        "clear" => {
            let mut a = simple("fill")?;
            a.value = Some(String::new());
            Some(a)
        }
        "fill" => {
            if !args.only(&[]) {
                return None;
            }
            let mut a = act("fill", s);
            a.value = Some(args.str(0)?.to_string());
            Some(a)
        }
        "press" => {
            if !args.only(&[]) {
                return None;
            }
            let mut a = act("press", s);
            a.key = Some(args.str(0)?.to_string());
            Some(a)
        }
        "select_option" => {
            let mut values = Vec::new();
            let one = |v: &Val, out: &mut Vec<String>| -> Option<()> {
                match v {
                    Val::Str(x) => out.push(x.clone()),
                    Val::Obj(o) => {
                        let [(k, Val::Str(x))] = o.as_slice() else {
                            return None;
                        };
                        if k != "label" && k != "value" {
                            return None;
                        }
                        out.push(x.clone());
                    }
                    _ => return None,
                }
                Some(())
            };
            match args.pos.first() {
                Some(Val::List(l)) => {
                    for v in l {
                        one(v, &mut values)?;
                    }
                }
                Some(v) => one(v, &mut values)?,
                None => {}
            }
            for k in ["label", "value"] {
                match args.kw(k) {
                    Some(Val::Str(x)) => values.push(x.clone()),
                    Some(Val::List(l)) => {
                        for v in l {
                            let Val::Str(x) = v else { return None };
                            values.push(x.clone());
                        }
                    }
                    None => {}
                    _ => return None,
                }
            }
            if values.is_empty() || !args.only(&["label", "value"]) {
                return None;
            }
            let mut a = act("select", s);
            a.values = values;
            Some(a)
        }
        "set_input_files" => {
            if !args.only(&[]) {
                return None;
            }
            let files = match args.pos.first()? {
                Val::Str(f) => vec![f.clone()],
                Val::List(l) => l
                    .iter()
                    .map(|v| match v {
                        Val::Str(f) => Some(f.clone()),
                        _ => None,
                    })
                    .collect::<Option<Vec<_>>>()?,
                _ => return None,
            };
            let mut a = act("upload", s);
            a.values = files;
            Some(a)
        }
        "drag_to" => {
            let Some(Val::Chain(c)) = args.pos.first() else {
                return None;
            };
            if c.root != "page" || !args.only(&[]) {
                return None;
            }
            let mut a = act("drag", s);
            a.value = Some(locator(&c.segs)?);
            Some(a)
        }
        _ => None,
    }
}

fn expect_step(segs: &[Seg]) -> Option<Action> {
    let [Seg::Call(target), rest @ ..] = segs else {
        return None;
    };
    let (negate, rest) = match rest {
        [Seg::Prop(n), rest @ ..] if n == "not" || n == "not_" => (true, rest),
        _ => (false, rest),
    };
    let [Seg::Prop(m), Seg::Call(a)] = rest else {
        return None;
    };
    let (negate, m) = match m.strip_prefix("not_") {
        Some(m) => (!negate, m),
        None => (negate, m.as_str()),
    };
    if target.pos.len() != 1 || !target.kw.is_empty() || !a.only(&[]) {
        return None;
    }
    let Val::Chain(c) = &target.pos[0] else {
        return None;
    };
    if c.root != "page" {
        return None;
    }
    let text = || -> Option<String> {
        match a.pos.as_slice() {
            [Val::Str(s)] => Some(s.clone()),
            _ => None,
        }
    };
    if c.segs.is_empty() {
        // expect(page)
        if m != "to_have_title" || negate {
            return None;
        }
        let mut x = act("expect_title", None);
        x.value = Some(text()?);
        return Some(x);
    }
    let sel = locator(&c.segs)?;
    let (action, value) = match (m, negate) {
        ("to_be_visible", false) | ("to_be_hidden", true) => ("expect_visible", None),
        ("to_be_hidden", false) | ("to_be_visible", true) => ("expect_hidden", None),
        ("to_have_text", false) => ("expect_text", Some(text()?)),
        ("to_contain_text", false) => ("expect_contains", Some(text()?)),
        ("to_have_value", false) => ("expect_value", Some(text()?)),
        _ => return None,
    };
    if value.is_none() && !a.pos.is_empty() {
        return None;
    }
    let mut x = act(action, Some(sel));
    x.value = value;
    Some(x)
}

#[cfg(test)]
mod tests {
    use super::super::{TestSteps, generate_suite};
    use super::*;

    fn steps_of(c: &Converted, i: usize) -> Vec<(String, String, String)> {
        c.tests[i]
            .steps
            .iter()
            .map(|a| {
                let detail = match a.action.as_str() {
                    "press" => a.key.clone().unwrap_or_default(),
                    "select" | "upload" => a.values.join(","),
                    "goto" => a.url.clone().unwrap_or_default(),
                    _ => a.value.clone().unwrap_or_default(),
                };
                (
                    a.action.clone(),
                    a.selector.clone().unwrap_or_default(),
                    detail,
                )
            })
            .collect()
    }

    fn st(a: &str, s: &str, d: &str) -> (String, String, String) {
        (a.into(), s.into(), d.into())
    }

    fn render(c: &Converted) -> String {
        let tests: Vec<TestSteps> = c
            .tests
            .iter()
            .map(|t| TestSteps {
                name: &t.name,
                start_url: &t.start_url,
                steps: &t.steps,
            })
            .collect();
        generate_suite(&tests, c.base_url.as_deref())
    }

    const SIDE: &str = r##"{
      "id": "p1", "version": "2.0", "name": "fixture", "url": "http://127.0.0.1:8099/",
      "tests": [{
        "id": "t1", "name": "Sign in and search",
        "commands": [
          {"id": "1", "command": "open", "target": "/", "targets": [], "value": ""},
          {"id": "2", "command": "type", "target": "id=username", "value": "qa.user"},
          {"id": "3", "command": "type", "target": "name=password", "value": "hunter2"},
          {"id": "4", "command": "click", "target": "css=#signin", "value": ""},
          {"id": "5", "command": "waitForElementVisible", "target": "xpath=//input[@id='record']", "value": "30000"},
          {"id": "6", "command": "type", "target": "id=record", "value": "REC-0042"},
          {"id": "7", "command": "sendKeys", "target": "id=record", "value": "${KEY_TAB}${KEY_ENTER}"},
          {"id": "8", "command": "click", "target": "linkText=Search", "value": ""},
          {"id": "9", "command": "assertText", "target": "css=#result .name", "value": "Example, Alice"},
          {"id": "10", "command": "verifyText", "target": "css=#status", "value": "Saved"},
          {"id": "11", "command": "select", "target": "id=status", "value": "label=Open"},
          {"id": "12", "command": "check", "target": "id=agree", "value": ""},
          {"id": "13", "command": "uncheck", "target": "id=agree", "value": ""},
          {"id": "14", "command": "pause", "target": "500", "value": ""},
          {"id": "15", "command": "doubleClick", "target": "//td[1]", "value": ""},
          {"id": "16", "command": "mouseOver", "target": "partialLinkText=More", "value": ""},
          {"id": "17", "command": "assertTitle", "target": "Records", "value": ""},
          {"id": "18", "command": "assertValue", "target": "id=record", "value": "REC-0042"},
          {"id": "19", "command": "waitForElementNotVisible", "target": "css=.spinner", "value": "5000"},
          {"id": "20", "command": "assertElementPresent", "target": "id=go", "value": ""},
          {"id": "21", "command": "storeText", "target": "id=record", "value": "rec"},
          {"id": "22", "command": "//click", "target": "id=old", "value": ""},
          {"id": "23", "command": "click", "target": "identifier=weird", "value": ""},
          {"id": "24", "command": "type", "target": "id=email", "value": "alice@example.com"},
          {"id": "25", "command": "sendKeys", "target": "id=record", "value": "abc"},
          {"id": "26", "command": "select", "target": "id=status", "value": "index=2"},
          {"id": "27", "command": "type", "target": "id=2fa code", "value": "x"}
        ]
      }, {
        "id": "t2", "name": "Sign in and search", "commands": [
          {"id": "1", "command": "open", "target": "https://other.example.test/x", "value": ""}
        ]
      }],
      "suites": []
    }"##;

    #[test]
    fn selenium_ide_commands() {
        let c = convert_side(SIDE).unwrap();
        assert_eq!(c.base_url.as_deref(), Some("http://127.0.0.1:8099"));
        assert_eq!(c.tests.len(), 2);
        let t = &c.tests[0];
        assert_eq!(t.start_url, "http://127.0.0.1:8099/");
        let s = steps_of(&c, 0);
        let link = r#"role=link[name="Search"]"#;
        let expected = vec![
            st("fill", "#username", "qa.user"),
            st("fill", r#"[name="password"]"#, "PNEUMATIC_SECRET"),
            st("click", "#signin", ""),
            st("expect_visible", "xpath=//input[@id='record']", ""),
            st("fill", "#record", "REC-0042"),
            st("press", "#record", "Tab"),
            st("press", "#record", "Enter"),
            st("click", link, ""),
            st("expect_text", "#result .name", "Example, Alice"),
            st("expect_text", "#status", "Saved"),
            st("select", "#status", "Open"),
            st("check", "#agree", ""),
            st("uncheck", "#agree", ""),
            st("wait", "", "500"),
            st("dblclick", "xpath=//td[1]", ""),
            st("hover", "role=link[name=More]", ""),
            st("expect_title", "", "Records"),
            st("expect_value", "#record", "REC-0042"),
            st("expect_hidden", ".spinner", ""),
            st("expect_visible", "#go", ""),
            st(
                "todo",
                "",
                "Selenium IDE `storeText` target `id=record` value `rec`",
            ),
            st(
                "todo",
                "",
                "(disabled) Selenium IDE `//click` target `id=old`",
            ),
            st("todo", "", "Selenium IDE `click` target `identifier=weird`"),
            st("fill", "#email", "PNEUMATIC_SECRET_2"),
            st(
                "todo",
                "",
                "Selenium IDE `sendKeys` target `id=record` value `abc`",
            ),
            st(
                "todo",
                "",
                "Selenium IDE `select` target `id=status` value `index=2`",
            ),
            st("fill", r#"[id="2fa code"]"#, "x"),
        ];
        assert_eq!(s, expected);
        // the second test of the same name gets its own
        assert_eq!(c.tests[1].name, "Sign in and search 2");
        assert_eq!(c.tests[1].start_url, "https://other.example.test/x");
        assert!(c.tests[1].steps.is_empty());
        assert_eq!(c.todos().len(), 5);
        let secrets = c.secrets();
        assert_eq!(secrets[0].1, "PNEUMATIC_SECRET");
        assert!(secrets.iter().all(|s| !s.2.contains("hunter2")));
    }

    #[test]
    fn selenium_ide_to_rust() {
        let c = convert_side(SIDE).unwrap();
        let r = render(&c);
        assert!(!r.contains("hunter2") && !r.contains("alice@"), "{r}");
        assert!(r.contains("PNEUMATIC_SECRET_2"), "{r}");
        assert!(r.contains(r#"let page = t.goto("/").await?;"#), "{r}");
        assert!(r.contains("async fn sign_in_and_search(t: TestContext)"));
        assert!(r.contains("async fn sign_in_and_search_2(t: TestContext)"));
        assert!(r.contains("pneumatic_test::main!(sign_in_and_search, sign_in_and_search_2);"));
        assert!(r.contains("tokio::time::sleep(std::time::Duration::from_millis(500)).await;"));
        assert!(r.contains("    // TODO: Selenium IDE `storeText`"));
    }

    #[test]
    fn bad_side_is_an_error() {
        assert!(convert_side("not json").is_err());
        assert!(convert_side("{}").is_err());
    }

    const PY: &str = r##"import re
from playwright.sync_api import Page, expect


def test_example(page: Page) -> None:
    page.goto("http://127.0.0.1:8099/")
    page.get_by_label("User").click()
    page.get_by_label("User").fill("qa.user")
    page.get_by_placeholder("Password").fill("hunter2")
    page.get_by_role("button", name="Sign in").click()
    page.get_by_role("link", name="Sign out", exact=True).click(button="right")
    page.get_by_test_id("record-input").press("Enter")
    page.get_by_text("Item 3", exact=True).dblclick()
    page.get_by_text(re.compile("item \\d", re.IGNORECASE)).first.hover()
    page.locator("#activity tbody tr").nth(2).click()
    page.locator("tr").filter(has_text="Closed").last.check()
    page.get_by_role("checkbox").set_checked(False)
    page.get_by_label("Status").select_option("open")
    page.get_by_label("Tags").select_option(["a", "b"])
    page.get_by_label("Kind").select_option(label="Paper")
    page.locator("#file").set_input_files("files/report.csv")
    page.locator("#card").drag_to(page.locator("#done"))
    page.frame_locator("#pay").get_by_label("Card").fill("4111 1111 1111 1111")
    page.locator("#q").clear()
    page.keyboard.press("Escape")
    page.wait_for_timeout(250)
    page.get_by_role("heading", name="Record search", level=1).click()
    expect(page.locator("#result .name")).to_have_text("Example, Alice")
    expect(page.get_by_role("status")).to_contain_text("Saved")
    expect(page.get_by_label("Record number")).to_have_value("REC-0042")
    expect(page.get_by_text("Loading")).not_to_be_visible()
    expect(page.locator(".spinner")).to_be_hidden()
    expect(page.locator("#go")).to_be_visible()
    expect(page).to_have_title("Records")
    expect(page).to_have_url(re.compile(".*app"))
    with page.expect_popup() as page1_info:
        page.get_by_role("link", name="Help").click()
    page1 = page1_info.value
    page.mouse.click(10, 20)
    page.get_by_role("button",
                     name="Multi line").click()


def test_second(page: Page) -> None:
    page.goto("http://127.0.0.1:8099/app")
"##;

    #[test]
    fn playwright_python_test() {
        let c = convert_playwright(PY, "recorded");
        assert_eq!(c.tests.len(), 2);
        assert_eq!(c.tests[0].name, "example");
        assert_eq!(c.tests[0].start_url, "http://127.0.0.1:8099/");
        assert_eq!(c.tests[1].name, "second");
        let s = steps_of(&c, 0);
        let expected = vec![
            st("click", "label=User", ""),
            st("fill", "label=User", "qa.user"),
            st("fill", "placeholder=Password", "PNEUMATIC_SECRET"),
            st("click", "role=button[name=Sign in]", ""),
            st("right_click", r#"role=link[name="Sign out"]"#, ""),
            st("press", r#"testid="record-input""#, "Enter"),
            st("dblclick", r#"text="Item 3""#, ""),
            st("hover", r"text=/item \d/i >> nth=0", ""),
            st("click", "#activity tbody tr >> nth=2", ""),
            st("check", "tr >> has-text=Closed >> nth=-1", ""),
            st("uncheck", "role=checkbox", ""),
            st("select", "label=Status", "open"),
            st("select", "label=Tags", "a,b"),
            st("select", "label=Kind", "Paper"),
            st("upload", "#file", "files/report.csv"),
            st("drag", "#card", "#done"),
            st(
                "fill",
                "#pay >> enter-frame >> label=Card",
                "PNEUMATIC_SECRET_2",
            ),
            st("fill", "#q", ""),
            st("press", "", "Escape"),
            st("wait", "", "250"),
            st("click", "role=heading[name=Record search][level=1]", ""),
            st("expect_text", "#result .name", "Example, Alice"),
            st("expect_contains", "role=status", "Saved"),
            st("expect_value", "label=Record number", "REC-0042"),
            st("expect_hidden", "text=Loading", ""),
            st("expect_hidden", ".spinner", ""),
            st("expect_visible", "#go", ""),
            st("expect_title", "", "Records"),
            st(
                "todo",
                "",
                r#"expect(page).to_have_url(re.compile(".*app"))"#,
            ),
            st("todo", "", "with page.expect_popup() as page1_info:"),
            st("click", "role=link[name=Help]", ""),
            st("todo", "", "page1 = page1_info.value"),
            st("todo", "", "page.mouse.click(10, 20)"),
            st("click", "role=button[name=Multi line]", ""),
        ];
        assert_eq!(s, expected);
        let r = render(&c);
        // pytest's `test_` prefix is dropped from the name
        assert!(r.contains("async fn example(t: TestContext)"), "{r}");
        assert!(r.contains("    // TODO: page.mouse.click(10, 20)"));
        assert!(!r.contains("hunter2") && !r.contains("4111"));
    }

    #[test]
    fn playwright_python_library_script() {
        let src = r#"import re
from playwright.sync_api import Playwright, sync_playwright, expect


def run(playwright: Playwright) -> None:
    browser = playwright.chromium.launch(headless=False)
    context = browser.new_context()
    page = context.new_page()
    page.goto("http://127.0.0.1:8099/")
    page.get_by_role("button", name="Sign in").click()

    # ---------------------
    context.close()
    browser.close()


with sync_playwright() as playwright:
    run(playwright)
"#;
        let c = convert_playwright(src, "login flow");
        assert_eq!(c.tests.len(), 1);
        assert_eq!(c.tests[0].name, "login flow");
        assert_eq!(
            steps_of(&c, 0),
            vec![st("click", "role=button[name=Sign in]", "")]
        );
        // async Python
        let src = r#"import asyncio
from playwright.async_api import Playwright, async_playwright, expect


async def run(playwright: Playwright) -> None:
    browser = await playwright.chromium.launch(headless=False)
    context = await browser.new_context()
    page = await context.new_page()
    await page.goto("http://x.test/")
    await page.get_by_label("Name").fill("Alice")
    await expect(page.get_by_text("Hi")).to_be_visible()
    await context.close()
    await browser.close()


async def main() -> None:
    async with async_playwright() as playwright:
        await run(playwright)


asyncio.run(main())
"#;
        let c = convert_playwright(src, "a");
        assert_eq!(
            steps_of(&c, 0),
            vec![
                st("fill", "label=Name", "Alice"),
                st("expect_visible", "text=Hi", "")
            ]
        );
    }

    #[test]
    fn playwright_typescript_test() {
        let src = r#"import { test, expect } from '@playwright/test';

test('sign in', async ({ page }) => {
  await page.goto('http://127.0.0.1:8099/');
  await page.getByLabel('User').fill('qa.user');
  await page.getByPlaceholder('Password').fill('hunter2');
  await page.getByRole('button', { name: 'Sign in' }).click();
  await page.getByTestId('record-input').press('Enter');
  await page.getByRole('link', { name: /sign out/i }).click();
  await page.locator('#status').selectOption({ label: 'Open' });
  await page.getByText(`Item "3"`, { exact: true }).click({ button: 'right' });
  await page.locator('iframe').contentFrame().getByRole('button').click();
  await page.getByAltText('logo').hover();
  await page.getByTitle('Close').click({ clickCount: 2 });
  await expect(page.locator('#result .name')).toHaveText('Example, Alice');
  await expect(page.getByText('Loading')).not.toBeVisible();
  await expect(page).toHaveTitle('Records');
  await expect(page.getByRole('row')).toHaveCount(3);
  await page.locator(`#${id}`).click();
});

test('second', async ({ page }) => {
  await page.goto('/app');
});
"#;
        let c = convert_playwright(src, "x");
        assert_eq!(c.tests.len(), 2);
        assert_eq!(c.tests[0].name, "sign in");
        let s = steps_of(&c, 0);
        assert_eq!(
            s,
            vec![
                st("fill", "label=User", "qa.user"),
                st("fill", "placeholder=Password", "PNEUMATIC_SECRET"),
                st("click", "role=button[name=Sign in]", ""),
                st("press", r#"testid="record-input""#, "Enter"),
                st("click", "role=link[name=/sign out/i]", ""),
                st("select", "#status", "Open"),
                st("right_click", r#"text="Item \"3\"""#, ""),
                st("click", "iframe >> enter-frame >> role=button", ""),
                st("hover", "alt=logo", ""),
                st("dblclick", "title=Close", ""),
                st("expect_text", "#result .name", "Example, Alice"),
                st("expect_hidden", "text=Loading", ""),
                st("expect_title", "", "Records"),
                st(
                    "todo",
                    "",
                    "await expect(page.getByRole('row')).toHaveCount(3);"
                ),
                st("todo", "", "await page.locator(`#${id}`).click();"),
            ]
        );
        assert_eq!(c.tests[1].start_url, "/app");
        let r = render(&c);
        assert!(
            r.contains("// TODO: await page.locator(`#${id}`).click();"),
            "{r}"
        );
    }

    #[test]
    fn playwright_javascript_library_script() {
        let src = r#"const { chromium } = require('playwright');

(async () => {
  const browser = await chromium.launch({
    headless: false
  });
  const context = await browser.newContext();
  const page = await context.newPage();
  await page.goto('http://127.0.0.1:8099/');
  await page.getByRole('checkbox', { name: 'Agree' }).check();
  await page.getByLabel('Upload').setInputFiles(['a.txt', 'b.txt']);

  // ---------------------
  await context.close();
  await browser.close();
})();
"#;
        let c = convert_playwright(src, "js_flow");
        assert_eq!(c.tests.len(), 1);
        assert_eq!(c.tests[0].name, "js_flow");
        assert_eq!(
            steps_of(&c, 0),
            vec![
                st("check", "role=checkbox[name=Agree]", ""),
                st("upload", "label=Upload", "a.txt,b.txt"),
            ]
        );
    }

    #[test]
    fn unfinished_statement_is_kept() {
        let c = convert_playwright("page.goto('http://x/')\npage.click(\n", "t");
        assert_eq!(steps_of(&c, 0), vec![st("todo", "", "page.click(")]);
    }

    #[test]
    fn convert_file_picks_by_extension() {
        let p = std::path::Path::new("flows/login.side");
        assert_eq!(convert_file(p, SIDE).unwrap().tests.len(), 2);
        let p = std::path::Path::new("flows/login_flow.py");
        let c = convert_file(p, "page.goto('http://x/')\npage.click('#a')\n").unwrap();
        assert_eq!(c.tests[0].name, "login_flow");
        assert_eq!(steps_of(&c, 0), vec![st("click", "#a", "")]);
    }

    /// The samples in tests/fixtures/convert (run against the fixture app; see the README)
    /// convert without surprises.
    #[test]
    fn sample_files() {
        let side = include_str!("../../tests/fixtures/convert/fixture_search.side");
        let py = include_str!("../../tests/fixtures/convert/test_fixture_search_codegen.py");
        let ts = include_str!("../../tests/fixtures/convert/fixture_search.spec.ts");
        let c = convert_file(std::path::Path::new("fixture_search.side"), side).unwrap();
        assert_eq!(c.todos().len(), 2, "{:?}", c.todos());
        let p = std::path::Path::new("test_fixture_search_codegen.py");
        let c2 = convert_file(p, py).unwrap();
        assert_eq!(c2.todos().len(), 1, "{:?}", c2.todos());
        let c3 = convert_file(std::path::Path::new("fixture_search.spec.ts"), ts).unwrap();
        assert_eq!(c3.todos().len(), 1, "{:?}", c3.todos());
        for c in [&c, &c2, &c3] {
            assert_eq!(c.secrets().len(), 1);
            assert!(!render(c).contains("not-a-real-password"));
        }
    }

    #[test]
    fn secret_detection() {
        assert!(secret_selector("#password"));
        assert!(secret_selector("label=PIN"));
        assert!(secret_selector("placeholder=Passcode"));
        assert!(!secret_selector("label=Passenger name"));
        assert!(!secret_selector("#record"));
        assert!(secret_value("123-45-6789"));
        assert!(secret_value("a.b@example.org"));
        assert!(!secret_value("REC-0042"));
    }
}
