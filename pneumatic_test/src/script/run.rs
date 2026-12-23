//! Running a script's steps on a page.
//!
//! The runner only needs a few things from the page (see [`ScriptPage`]), so the plain-English
//! layer is tested here without a browser; [`super::page`] maps them onto [`pneumatic::Tab`].

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};

use super::office::{self as office_lines, FileCheck, OfficeStep};
use super::parse::{Library, Line, LineKind, Source};
use super::step::{Check, ClickKind, CountUnit, Pick, Remember, Step};
use super::target::{Purpose, Target};
use crate::data::Row;

/// Does this field or recipe word name something a report must not show?
fn is_private(name: &str) -> bool {
    const PARTS: [&str; 9] = [
        "password",
        "passwd",
        "passcode",
        "passphrase",
        "pwd",
        "secret",
        "token",
        "apikey",
        "ssn",
    ];
    let words: Vec<String> = name
        .split(|c: char| !c.is_alphanumeric())
        .map(str::to_lowercase)
        .collect();
    let joined = words.concat();
    PARTS.iter().any(|p| joined.contains(p)) || words.iter().any(|w| w == "pin")
}

/// `{word}`: filled in when the step runs, so the line does not hold the value.
fn is_placeholder(text: &str) -> bool {
    let t = text.trim();
    t.starts_with('{') && t.ends_with('}') && t.matches('{').count() == 1
}

pub type BoxFut<'a, T> = Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;

/// What to do to an element once it is found.
#[derive(Debug, Clone, PartialEq)]
pub enum Act {
    Click(ClickKind),
    Hover,
    Fill(String),
    Press(String),
    Select(String),
    SetChecked(bool),
    Upload(PathBuf),
}

/// A check the page makes, waiting until it passes or the time is up.
#[derive(Debug, Clone, PartialEq)]
pub enum Expect {
    /// the page's text holds this (any case)
    PageText(String),
    /// the element's text holds this (any case), or is it (`exact`)
    Text {
        text: String,
        exact: bool,
    },
    /// a field's value holds this (any case)
    FieldText(String),
    Value(String),
    Visible,
    Enabled,
    Disabled,
    Ticked,
    Empty,
    Focused,
    Count(usize),
    Title {
        text: String,
        exact: bool,
    },
    Url(String),
}

/// What the steps need from a page.
pub trait ScriptPage: Send + Sync {
    /// how long a step waits for its element
    fn timeout(&self) -> Duration;
    fn goto<'a>(&'a self, url: &'a str) -> BoxFut<'a, ()>;
    fn back(&self) -> BoxFut<'_, ()>;
    fn reload(&self) -> BoxFut<'_, ()>;
    /// how many elements match, now (no waiting)
    fn count<'a>(&'a self, selector: &'a str) -> BoxFut<'a, usize>;
    /// the text of each match, now (for messages)
    fn texts<'a>(&'a self, selector: &'a str) -> BoxFut<'a, Vec<String>>;
    /// the first match's text, or its value when it is a field
    fn read<'a>(&'a self, selector: &'a str, field: bool) -> BoxFut<'a, String>;
    fn act<'a>(&'a self, selector: &'a str, act: &'a Act) -> BoxFut<'a, ()>;
    fn press<'a>(&'a self, key: &'a str) -> BoxFut<'a, ()>;
    /// `selector` is `None` for checks on the whole page
    fn expect<'a>(
        &'a self,
        selector: Option<&'a str>,
        e: &'a Expect,
        negate: bool,
    ) -> BoxFut<'a, ()>;
    fn screenshot<'a>(&'a self, path: &'a Path) -> BoxFut<'a, ()>;
    /// a whole table or grid: headers and rows (for comparing a file with the page)
    fn grid<'a>(&'a self, _selector: &'a str) -> BoxFut<'a, pneumatic::grid::GridData> {
        Box::pin(async { bail!("this page cannot read tables") })
    }
}

/// What the steps need from the test runner.
pub trait Host: Send + Sync {
    fn test_name(&self) -> &str;
    /// an address for `Go to`: absolute, or a path on the run's base address
    fn url(&self, path: &str) -> Result<String>;
    /// a value made unique to this run
    fn unique(&self, prefix: &str) -> String;
    /// a line for the report
    fn note(&self, line: &str);
    fn screenshot_path(&self, name: &str) -> Result<PathBuf>;
    /// run one step under its title (the report lists it)
    fn step<'a>(&'a self, title: &'a str, f: BoxFut<'a, ()>) -> BoxFut<'a, ()>;
    /// click `selector` and wait for the file it downloads; its path
    fn download<'a>(&'a self, _selector: &'a str) -> BoxFut<'a, PathBuf> {
        Box::pin(async { bail!("this run cannot keep downloads") })
    }
}

/// Names every script can use without setting them.
pub fn is_builtin_var(name: &str) -> bool {
    matches!(name, "test" | "test name")
}

/// Selectors for rows and items inside a table or list.
const ROWS: &str = "tr:not(:has(th)), [role=row]:not(:has([role=columnheader]))";
const ITEMS: &str = "li, [role=listitem], [role=option]";
/// how long several matches must stay several before the step gives up on them
const AMBIGUOUS_FOR: Duration = Duration::from_millis(1000);
const POLL: Duration = Duration::from_millis(150);

/// One test's run: the variables it has set so far.
pub struct Exec<'a> {
    lib: &'a Library,
    page: &'a dyn ScriptPage,
    host: &'a dyn Host,
    vars: HashMap<String, String>,
    shots: usize,
}

/// How a phrase was found: the selector to use, and whether it is a field.
struct Found {
    selector: String,
    field: bool,
}

/// Run one test of the library: its file's `Before each test:` lines, then its own, with the
/// data row of a `For each` test bound to its name.
pub async fn run_test(
    lib: &Library,
    file: usize,
    test: usize,
    row: Option<&Row>,
    page: &dyn ScriptPage,
    host: &dyn Host,
) -> Result<()> {
    let f = &lib.files[file];
    let tc = &f.tests[test];
    let mut ex = Exec {
        lib,
        page,
        host,
        vars: HashMap::new(),
        shots: 0,
    };
    ex.vars.insert("test".into(), host.test_name().to_string());
    if let (Some((var, _)), Some(row)) = (&tc.for_each, row) {
        ex.bind_row(var, row);
    }
    ex.run_lines(&f.before_each, 0).await?;
    ex.run_lines(&tc.body, 0).await
}

impl<'a> Exec<'a> {
    fn bind_row(&mut self, var: &str, row: &Row) {
        let var = var.to_ascii_lowercase();
        self.vars.insert(var.clone(), row.label());
        for (k, v) in row.columns() {
            self.vars.insert(
                format!("{var}.{}", k.trim().to_ascii_lowercase()),
                v.to_string(),
            );
        }
    }

    /// Fill in `{name}` placeholders.
    fn fill(&self, s: &str) -> std::result::Result<String, String> {
        let mut out = String::new();
        let mut rest = s;
        while let Some(open) = rest.find('{') {
            let Some(close) = rest[open..].find('}') else {
                break;
            };
            out.push_str(&rest[..open]);
            let name = rest[open + 1..open + close].trim().to_ascii_lowercase();
            let name = name.replace(" .", ".").replace(". ", ".");
            match self.vars.get(&name) {
                Some(v) => out.push_str(v),
                None => {
                    let mut known: Vec<String> =
                        self.vars.keys().map(|k| format!("{{{k}}}")).collect();
                    known.sort();
                    return Err(format!(
                        "{{{name}}} has no value here (set ones: {})",
                        known.join(", ")
                    ));
                }
            }
            rest = &rest[open + close + 1..];
        }
        out.push_str(rest);
        Ok(out)
    }

    /// Fill in names in a file path. A path that is only a name (`{report}`, a kept download)
    /// is used as it is; names inside a longer path (`out/{patient.name}.docx`) lose the
    /// characters a file name cannot hold, so a value never makes folders.
    fn fill_path(&self, s: &str) -> std::result::Result<String, String> {
        if is_placeholder(s) {
            return self.fill(s);
        }
        let mut out = String::new();
        let mut rest = s;
        while let Some(open) = rest.find('{') {
            let Some(close) = rest[open..].find('}') else {
                break;
            };
            out.push_str(&rest[..open]);
            let v = self.fill(&rest[open..open + close + 1])?;
            out.push_str(&pneumatic::office::safe_file_name(&v));
            rest = &rest[open + close + 1..];
        }
        out.push_str(rest);
        Ok(out)
    }

    /// The line as reports show it: as written, except for what it types into a password field
    /// (or one like it) and what it gives a recipe's `{password}`. Reports mask values that
    /// look like personal data anyway; a password looks like nothing.
    fn title(&self, line: &Line) -> String {
        match &line.kind {
            LineKind::Step(Step::Type { text, target })
                if !is_placeholder(text) && is_private(&target.to_string()) =>
            {
                format!("Type \"***\" into {target}")
            }
            LineKind::Recipe { index, args } => {
                let recipe = &self.lib.recipes[*index];
                let hide = recipe
                    .params
                    .iter()
                    .zip(args)
                    .any(|(name, value)| is_private(name) && !is_placeholder(value));
                if hide {
                    recipe.pattern.clone()
                } else {
                    line.src.text.clone()
                }
            }
            _ => line.src.text.clone(),
        }
    }

    fn run_lines<'b>(&'b mut self, lines: &'b [Line], depth: usize) -> BoxFut<'b, ()> {
        Box::pin(async move {
            if depth > 20 {
                bail!("recipes call each other more than 20 deep");
            }
            for line in lines {
                let host = self.host;
                let at = line.src.at();
                let title = self.title(line);
                host.step(&title, Box::pin(self.run_line(line, depth)))
                    .await
                    .with_context(|| at.clone())?;
            }
            Ok(())
        })
    }

    async fn run_line(&mut self, line: &Line, depth: usize) -> Result<()> {
        match &line.kind {
            LineKind::Recipe { index, args } => {
                let lib = self.lib;
                let recipe = &lib.recipes[*index];
                let values = args
                    .iter()
                    .map(|a| self.fill(a))
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .map_err(|e| anyhow!(e))?;
                // the recipe's slots for its own steps; what it sets otherwise stays set
                let mut saved = Vec::new();
                for (p, v) in recipe.params.iter().zip(values) {
                    saved.push((p.clone(), self.vars.insert(p.clone(), v)));
                }
                let r = self.run_lines(&recipe.body, depth + 1).await;
                for (p, old) in saved {
                    match old {
                        Some(v) => self.vars.insert(p, v),
                        None => self.vars.remove(&p),
                    };
                }
                r
            }
            LineKind::Step(step) => {
                let step = match step {
                    // file paths get names filled in their own way
                    Step::Office(o) => Step::Office(
                        o.map_text(&mut |s, path| {
                            if path {
                                self.fill_path(s)
                            } else {
                                self.fill(s)
                            }
                        })
                        .map_err(|e| anyhow!(e))?,
                    ),
                    Step::Check {
                        check: Check::File(c),
                        negate,
                    } => Step::Check {
                        check: Check::File(
                            c.map_text(&mut |s, path| {
                                if path {
                                    self.fill_path(s)
                                } else {
                                    self.fill(s)
                                }
                            })
                            .map_err(|e| anyhow!(e))?,
                        ),
                        negate: *negate,
                    },
                    _ => step
                        .map_text(&mut |s| self.fill(s))
                        .map_err(|e| anyhow!(e))?,
                };
                self.do_step(&step, &line.src).await
            }
        }
    }

    async fn do_step(&mut self, step: &Step, src: &Source) -> Result<()> {
        let page = self.page;
        match step {
            Step::GoTo(u) => page.goto(&self.host.url(u)?).await,
            Step::Back => page.back().await,
            Step::Reload => page.reload().await,
            Step::Click { target, kind } => {
                match self.find(target, &[Purpose::Click], true).await {
                    Ok(f) => page.act(&f.selector, &Act::Click(*kind)).await,
                    Err(e) => {
                        // canvas and pictures have no element: read the words off the screen
                        let t = Target::parse(target).map_err(|e| anyhow!(e))?;
                        if cfg!(windows)
                            && t.raw.is_none()
                            && t.row_with.is_none()
                            && !t.name.is_empty()
                        {
                            let ocr = format!("ocr={}", t.name);
                            if page.act(&ocr, &Act::Click(*kind)).await.is_ok() {
                                self.host.note(&format!(
                                    "{}: clicked {:?} by reading the screen (no element had that name)",
                                    src.at(),
                                    t.name
                                ));
                                return Ok(());
                            }
                        }
                        Err(e)
                    }
                }
            }
            Step::Hover(t) => {
                let f = self.find(t, &[Purpose::Click], true).await?;
                page.act(&f.selector, &Act::Hover).await
            }
            Step::Type { text, target } => {
                let f = self.find(target, &[Purpose::Field], true).await?;
                page.act(&f.selector, &Act::Fill(text.clone())).await
            }
            Step::Clear(t) => {
                let f = self.find(t, &[Purpose::Field], true).await?;
                page.act(&f.selector, &Act::Fill(String::new())).await
            }
            Step::Press { key, target } => match target {
                Some(t) => {
                    let f = self
                        .find(t, &[Purpose::Field, Purpose::Click], true)
                        .await?;
                    page.act(&f.selector, &Act::Press(key.clone())).await
                }
                None => page.press(key).await,
            },
            Step::Select { option, target } => {
                let f = self.find(target, &[Purpose::Choose], true).await?;
                page.act(&f.selector, &Act::Select(option.clone())).await
            }
            Step::Tick { target, on } => {
                let f = self.find(target, &[Purpose::Tick], true).await?;
                page.act(&f.selector, &Act::SetChecked(*on)).await
            }
            Step::Upload { file, target } => {
                let dir = src.file.parent().unwrap_or(Path::new("."));
                let path = if Path::new(file).is_absolute() {
                    PathBuf::from(file)
                } else {
                    dir.join(file)
                };
                if !path.exists() {
                    bail!("the file {} is not there", path.display());
                }
                let f = self.find(target, &[Purpose::Upload], false).await?;
                page.act(&f.selector, &Act::Upload(path)).await
            }
            Step::WaitFor { target, gone } => {
                if *gone {
                    self.wait_gone(target).await
                } else {
                    self.find(target, &[Purpose::Look, Purpose::Click], true)
                        .await
                        .map(|_| ())
                }
            }
            Step::WaitSeconds(s) => {
                tokio::time::sleep(Duration::from_secs_f64(s.max(0.0))).await;
                Ok(())
            }
            Step::Screenshot(name) => {
                self.shots += 1;
                let name = name
                    .clone()
                    .unwrap_or_else(|| format!("screenshot-{}", self.shots));
                let path = self.host.screenshot_path(&name)?;
                page.screenshot(&path).await?;
                self.host
                    .note(&format!("screenshot {name}: {}", path.display()));
                Ok(())
            }
            Step::Remember { what, var } => {
                let value = match what {
                    Remember::Value(v) => v.clone(),
                    Remember::Unique(p) => self.host.unique(p),
                    Remember::TextOf(t) => {
                        let f = self.find(t, &[Purpose::Look, Purpose::Field], true).await?;
                        page.read(&f.selector, f.field).await?.trim().to_string()
                    }
                };
                self.vars.insert(var.to_ascii_lowercase(), value);
                Ok(())
            }
            Step::Use { var, set, pick } => {
                let lib = self.lib;
                let ds = lib
                    .data_set(set)
                    .ok_or_else(|| anyhow!("no data set called {set}"))?;
                let rows: Vec<&Row> = match pick {
                    Pick::Any => ds.rows.iter().collect(),
                    Pick::Value(v) => ds
                        .rows
                        .iter()
                        .filter(|r| {
                            r.columns()
                                .any(|(_, x)| x.trim().eq_ignore_ascii_case(v.trim()))
                        })
                        .collect(),
                    Pick::Where(col, v) => {
                        let col_ok = ds.rows.first().is_some_and(|r| {
                            r.columns()
                                .any(|(k, _)| k.trim().eq_ignore_ascii_case(col.trim()))
                        });
                        if !col_ok {
                            let cols: Vec<&str> = ds
                                .rows
                                .first()
                                .map(|r| r.columns().map(|(k, _)| k).collect())
                                .unwrap_or_default();
                            bail!(
                                "the data set {set} has no column {col:?} (its columns: {})",
                                cols.join(", ")
                            );
                        }
                        ds.rows
                            .iter()
                            .filter(|r| {
                                r.columns().any(|(k, x)| {
                                    k.trim().eq_ignore_ascii_case(col.trim())
                                        && x.trim().eq_ignore_ascii_case(v.trim())
                                })
                            })
                            .collect()
                    }
                };
                if rows.is_empty() {
                    bail!("no row of the data set {set} fits ({})", step.describe());
                }
                // the same test always gets the same row; different tests spread over the set
                let row =
                    rows[stable_index(&format!("{}|{set}", self.host.test_name()), rows.len())];
                self.bind_row(var, row);
                self.host
                    .note(&format!("{}: using {} from {set}", src.at(), row.label()));
                Ok(())
            }
            Step::Note(n) => {
                self.host.note(n);
                Ok(())
            }
            Step::Check {
                check: Check::File(c),
                negate,
            } => self.file_check(c, *negate, src).await,
            Step::Check { check, negate } => self.check(check, *negate).await,
            Step::Office(OfficeStep::Download { target, var }) => {
                let f = self.find(target, &[Purpose::Click], true).await?;
                let path = self.host.download(&f.selector).await?;
                self.host.note(&format!(
                    "{}: kept the download {}",
                    src.at(),
                    path.display()
                ));
                self.vars
                    .insert(var.to_ascii_lowercase(), path.display().to_string());
                Ok(())
            }
            Step::Office(o) => {
                let lib = self.lib;
                let dir = src.file.parent().unwrap_or(Path::new("."));
                let data = |name: &str| -> Option<Vec<pneumatic::office::Values>> {
                    lib.data_set(name).map(|d| {
                        d.rows
                            .iter()
                            .map(|r| pneumatic::office::values(r.columns()))
                            .collect()
                    })
                };
                let host = self.host;
                let note = |l: &str| host.note(l);
                let mut cx = office_lines::Ctx {
                    dir,
                    vars: &mut self.vars,
                    data: &data,
                    note: &note,
                };
                office_lines::run(o, &mut cx)
            }
        }
    }

    async fn file_check(&mut self, c: &FileCheck, negate: bool, src: &Source) -> Result<()> {
        let dir = src.file.parent().unwrap_or(Path::new("."));
        let FileCheck::MatchesTable { file, target } = c else {
            return office_lines::check(c, negate, dir);
        };
        let path = office_lines::resolve(dir, file);
        let content = pneumatic::office::open(&path)?;
        let table = content.first_table()?;
        let f = self.find(target, &[Purpose::Look], true).await?;
        let grid = self.page.grid(&f.selector).await?;
        let report = pneumatic::grid::compare_grid(
            &format!("{file} against {target}"),
            &grid,
            &table.json_rows(),
            &pneumatic::grid::GridCompareOptions::default(),
        )?;
        if report.ok() {
            self.host.note(&format!(
                "{file}: {} row(s), the same as {target} on the page",
                table.rows.len()
            ));
            Ok(())
        } else {
            bail!("{}", report.summary(10))
        }
    }

    async fn check(&mut self, check: &Check, negate: bool) -> Result<()> {
        let page = self.page;
        match check {
            Check::PageShows(t) => {
                page.expect(None, &Expect::PageText(t.clone()), negate)
                    .await
            }
            Check::Visible(t) if !negate => {
                let f = self
                    .find(t, &[Purpose::Look, Purpose::Click, Purpose::Field], true)
                    .await?;
                page.expect(Some(&f.selector), &Expect::Visible, false)
                    .await
            }
            Check::Visible(t) | Check::Hidden(t) => {
                if matches!(check, Check::Hidden(_)) && !negate {
                    self.wait_gone(t).await
                } else {
                    self.find(t, &[Purpose::Look, Purpose::Click, Purpose::Field], true)
                        .await
                        .map(|_| ())
                }
            }
            Check::Enabled(t) | Check::Disabled(t) | Check::Focused(t) => {
                let f = self
                    .find(t, &[Purpose::Click, Purpose::Field], true)
                    .await?;
                let e = match check {
                    Check::Enabled(_) => Expect::Enabled,
                    Check::Disabled(_) => Expect::Disabled,
                    _ => Expect::Focused,
                };
                page.expect(Some(&f.selector), &e, negate).await
            }
            Check::Ticked(t) => {
                let f = self.find(t, &[Purpose::Tick], true).await?;
                page.expect(Some(&f.selector), &Expect::Ticked, negate)
                    .await
            }
            Check::Empty(t) => {
                let f = self.find(t, &[Purpose::Field, Purpose::Look], true).await?;
                page.expect(Some(&f.selector), &Expect::Empty, negate).await
            }
            Check::Shows {
                target,
                text,
                exact,
            } => {
                let f = self
                    .find(target, &[Purpose::Look, Purpose::Field], true)
                    .await?;
                let e = if f.field && !exact {
                    Expect::FieldText(text.clone())
                } else if f.field {
                    Expect::Value(text.clone())
                } else {
                    Expect::Text {
                        text: text.clone(),
                        exact: *exact,
                    }
                };
                page.expect(Some(&f.selector), &e, negate).await
            }
            Check::Value { target, value } => {
                let f = self.find(target, &[Purpose::Field], true).await?;
                page.expect(Some(&f.selector), &Expect::Value(value.clone()), negate)
                    .await
            }
            Check::Title { text, exact } => {
                page.expect(
                    None,
                    &Expect::Title {
                        text: text.clone(),
                        exact: *exact,
                    },
                    negate,
                )
                .await
            }
            Check::Address(a) => page.expect(None, &Expect::Url(a.clone()), negate).await,
            // run_line sends these to file_check, which knows the script's folder
            Check::File(c) => office_lines::check(c, negate, Path::new(".")),
            Check::Count { target, n, unit } => {
                let inner = match unit {
                    CountUnit::Rows => ROWS,
                    CountUnit::Items => ITEMS,
                };
                let low = target.trim().to_ascii_lowercase();
                let container =
                    if matches!(low.as_str(), "the page" | "page" | "the screen" | "screen") {
                        "body".to_string()
                    } else {
                        self.find(target, &[Purpose::Look], true).await?.selector
                    };
                let sel = format!("{container} >> {inner} >> visible=true");
                page.expect(Some(&sel), &Expect::Count(*n), negate).await
            }
        }
    }

    /// Find the one visible element a phrase names, waiting for it as long as the page's
    /// timeout. The first selector (strictest first) that finds anything decides: one match is
    /// the element; several that stay several are an error that asks the writer to say which.
    async fn find(&self, phrase: &str, purposes: &[Purpose], visible: bool) -> Result<Found> {
        let t = Target::parse(phrase).map_err(|e| anyhow!(e))?;
        self.find_target(&t, purposes, visible).await
    }

    fn find_target<'b>(
        &'b self,
        t: &'b Target,
        purposes: &'b [Purpose],
        visible: bool,
    ) -> BoxFut<'b, Found> {
        Box::pin(async move {
            let page = self.page;
            let prefix = match &t.within {
                Some(w) => Some(self.find_target(w, &[Purpose::Look], true).await?.selector),
                None => None,
            };
            let cands = merged_candidates(t, purposes);
            let full = |c: &str| -> String {
                let mut s = match &prefix {
                    Some(p) => format!("{p} >> {c}"),
                    None => c.to_string(),
                };
                if visible {
                    s.push_str(" >> visible=true");
                }
                s
            };
            let timeout = page.timeout();
            let started = Instant::now();
            let mut several: Option<(Instant, String, usize)> = None;
            loop {
                let mut this_round: Option<(String, usize)> = None;
                for c in &cands {
                    let sel = full(c);
                    let n = page.count(&sel).await.unwrap_or(0);
                    if n == 0 {
                        continue;
                    }
                    match t.nth {
                        Some(i) => {
                            let ok = if i < 0 {
                                n as i32 + i >= 0
                            } else {
                                (i as usize) < n
                            };
                            if ok {
                                return Ok(Found {
                                    selector: format!("{sel} >> nth={i}"),
                                    field: is_field(c),
                                });
                            }
                        }
                        None if n == 1 => {
                            return Ok(Found {
                                selector: sel,
                                field: is_field(c),
                            });
                        }
                        None => {
                            this_round = Some((sel, n));
                            break;
                        }
                    }
                }
                match (this_round, &several) {
                    (Some((sel, n)), Some((since, prev, _))) if *prev == sel => {
                        if since.elapsed() >= AMBIGUOUS_FOR {
                            let texts = page.texts(&sel).await.unwrap_or_default();
                            let shown: Vec<String> = texts
                                .iter()
                                .take(5)
                                .map(|s| {
                                    format!(
                                        "{:?}",
                                        s.split_whitespace().collect::<Vec<_>>().join(" ")
                                    )
                                })
                                .collect();
                            bail!(
                                "{} matches {n} elements ({}{}). Say which one: add more of its words, \
                                 name its kind (\"the Save button\"), say \"the first ...\", or say \
                                 where it is (\"... in the Orders table\")",
                                t.describe(),
                                shown.join(", "),
                                if n > 5 { ", ..." } else { "" }
                            );
                        }
                        let _ = n;
                    }
                    (Some((sel, n)), _) => several = Some((Instant::now(), sel, n)),
                    (None, _) => several = None,
                }
                if started.elapsed() >= timeout {
                    let tried: Vec<String> = cands.iter().take(6).map(|c| full(c)).collect();
                    bail!(
                        "could not find {} on the page within {:.0} s. Write it as it shows on \
                         screen, name its kind (\"the Save button\"), or give a selector in \
                         backticks. Tried: {}{}",
                        t.describe(),
                        timeout.as_secs_f64(),
                        tried.join(" | "),
                        if cands.len() > 6 { " | ..." } else { "" }
                    );
                }
                tokio::time::sleep(POLL).await;
            }
        })
    }

    /// Wait until nothing the phrase could name is visible.
    async fn wait_gone(&self, phrase: &str) -> Result<()> {
        let t = Target::parse(phrase).map_err(|e| anyhow!(e))?;
        let page = self.page;
        let prefix = match &t.within {
            Some(w) => match self.find_target(w, &[Purpose::Look], true).await {
                Ok(f) => Some(f.selector),
                // the container itself is gone
                Err(_) => return Ok(()),
            },
            None => None,
        };
        let cands = t.candidates(Purpose::Look);
        let started = Instant::now();
        loop {
            let mut shown = None;
            for c in &cands {
                let sel = match &prefix {
                    Some(p) => format!("{p} >> {c} >> visible=true"),
                    None => format!("{c} >> visible=true"),
                };
                if page.count(&sel).await.unwrap_or(0) > 0 {
                    shown = Some(sel);
                    break;
                }
            }
            match shown {
                None => return Ok(()),
                Some(sel) if started.elapsed() >= page.timeout() => {
                    bail!(
                        "{} is still shown after {:.0} s ({sel})",
                        t.describe(),
                        page.timeout().as_secs_f64()
                    )
                }
                Some(_) => tokio::time::sleep(POLL).await,
            }
        }
    }
}

/// The candidates of several purposes in one list. Matches on visible text and on the box
/// around a caption go last, so "Check New note is focused" finds the field labelled "New
/// note" before the label's own text.
fn merged_candidates(t: &Target, purposes: &[Purpose]) -> Vec<String> {
    let mut strict: Vec<String> = Vec::new();
    let mut loose: Vec<String> = Vec::new();
    for p in purposes {
        for c in t.candidates(*p) {
            let list = if c.starts_with("text=") || c.starts_with("xpath=") {
                &mut loose
            } else {
                &mut strict
            };
            if !list.contains(&c) {
                list.push(c);
            }
        }
    }
    for c in loose {
        if !strict.contains(&c) {
            strict.push(c);
        }
    }
    strict
}

/// Whether a candidate selector finds a form field (its text is its value).
fn is_field(candidate: &str) -> bool {
    candidate.starts_with("label=")
        || candidate.starts_with("placeholder=")
        || candidate.starts_with("[name=")
        || ["textbox", "searchbox", "combobox", "spinbutton"]
            .iter()
            .any(|r| candidate.starts_with(&format!("role={r}[")))
}

/// FNV-1a: a row index that does not change between runs or machines.
fn stable_index(key: &str, len: usize) -> usize {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in key.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    (h % len.max(1) as u64) as usize
}

#[cfg(test)]
pub mod fake {
    //! A page made of canned answers, recording what the steps do to it.

    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    pub struct FakePage {
        /// how many elements a selector finds
        pub counts: Mutex<HashMap<String, usize>>,
        pub texts: Mutex<HashMap<String, String>>,
        /// what happened, in order: `goto URL`, `click SEL`, `fill SEL = TEXT`, `expect ...`
        pub log: Mutex<Vec<String>>,
        /// counts that change: each look takes the next one, the last one stays
        pub changing: Mutex<HashMap<String, Vec<usize>>>,
        pub timeout: Duration,
    }

    impl FakePage {
        pub fn new() -> Self {
            FakePage {
                timeout: Duration::from_millis(400),
                ..Default::default()
            }
        }
        pub fn has(&self, selector: &str, n: usize) -> &Self {
            self.counts.lock().unwrap().insert(selector.to_string(), n);
            self
        }
        pub fn log(&self) -> Vec<String> {
            self.log.lock().unwrap().clone()
        }
        fn push(&self, s: String) {
            self.log.lock().unwrap().push(s);
        }
    }

    impl ScriptPage for FakePage {
        fn timeout(&self) -> Duration {
            self.timeout
        }
        fn goto<'a>(&'a self, url: &'a str) -> BoxFut<'a, ()> {
            self.push(format!("goto {url}"));
            Box::pin(async { Ok(()) })
        }
        fn back(&self) -> BoxFut<'_, ()> {
            self.push("back".into());
            Box::pin(async { Ok(()) })
        }
        fn reload(&self) -> BoxFut<'_, ()> {
            self.push("reload".into());
            Box::pin(async { Ok(()) })
        }
        fn count<'a>(&'a self, selector: &'a str) -> BoxFut<'a, usize> {
            let changing = {
                let mut ch = self.changing.lock().unwrap();
                match ch.get_mut(selector) {
                    Some(v) if v.len() > 1 => Some(v.remove(0)),
                    Some(v) => v.first().copied(),
                    None => None,
                }
            };
            let n = changing.unwrap_or_else(|| {
                self.counts
                    .lock()
                    .unwrap()
                    .get(selector)
                    .copied()
                    .unwrap_or(0)
            });
            Box::pin(async move { Ok(n) })
        }
        fn texts<'a>(&'a self, selector: &'a str) -> BoxFut<'a, Vec<String>> {
            let n = self
                .counts
                .lock()
                .unwrap()
                .get(selector)
                .copied()
                .unwrap_or(0);
            Box::pin(async move { Ok((1..=n).map(|i| format!("match {i}")).collect()) })
        }
        fn read<'a>(&'a self, selector: &'a str, field: bool) -> BoxFut<'a, String> {
            let t = self
                .texts
                .lock()
                .unwrap()
                .get(selector)
                .cloned()
                .unwrap_or_default();
            self.push(format!("read {selector} field={field}"));
            Box::pin(async move { Ok(t) })
        }
        fn act<'a>(&'a self, selector: &'a str, act: &'a Act) -> BoxFut<'a, ()> {
            let line = match act {
                Act::Click(ClickKind::Single) => format!("click {selector}"),
                Act::Click(k) => format!("click({k:?}) {selector}"),
                Act::Hover => format!("hover {selector}"),
                Act::Fill(t) => format!("fill {selector} = {t}"),
                Act::Press(k) => format!("press {k} in {selector}"),
                Act::Select(o) => format!("select {o} in {selector}"),
                Act::SetChecked(b) => format!("checked={b} {selector}"),
                Act::Upload(p) => format!("upload {} to {selector}", p.display()),
            };
            let ocr = selector.starts_with("ocr=");
            self.push(line);
            Box::pin(async move {
                if ocr {
                    bail!("no OCR here")
                }
                Ok(())
            })
        }
        fn press<'a>(&'a self, key: &'a str) -> BoxFut<'a, ()> {
            self.push(format!("press {key}"));
            Box::pin(async { Ok(()) })
        }
        fn expect<'a>(
            &'a self,
            selector: Option<&'a str>,
            e: &'a Expect,
            negate: bool,
        ) -> BoxFut<'a, ()> {
            self.push(format!(
                "expect {}{} {e:?}",
                if negate { "not " } else { "" },
                selector.unwrap_or("page")
            ));
            Box::pin(async { Ok(()) })
        }
        fn screenshot<'a>(&'a self, path: &'a Path) -> BoxFut<'a, ()> {
            self.push(format!("screenshot {}", path.display()));
            Box::pin(async { Ok(()) })
        }
    }

    pub struct FakeHost {
        pub name: String,
        pub notes: Mutex<Vec<String>>,
        pub steps: Mutex<Vec<String>>,
    }

    impl FakeHost {
        pub fn new(name: &str) -> Self {
            FakeHost {
                name: name.into(),
                notes: Mutex::new(Vec::new()),
                steps: Mutex::new(Vec::new()),
            }
        }
    }

    impl Host for FakeHost {
        fn test_name(&self) -> &str {
            &self.name
        }
        fn url(&self, path: &str) -> Result<String> {
            Ok(if path.starts_with('/') {
                format!("http://demo{path}")
            } else {
                path.to_string()
            })
        }
        fn unique(&self, prefix: &str) -> String {
            format!("{prefix} r1-1")
        }
        fn note(&self, line: &str) {
            self.notes.lock().unwrap().push(line.to_string());
        }
        fn screenshot_path(&self, name: &str) -> Result<PathBuf> {
            Ok(PathBuf::from(format!("out/{name}.png")))
        }
        fn step<'a>(&'a self, title: &'a str, f: BoxFut<'a, ()>) -> BoxFut<'a, ()> {
            self.steps.lock().unwrap().push(title.to_string());
            f
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::{FakeHost, FakePage};
    use super::*;

    fn lib(text: &str) -> Library {
        Library::from_text("t.pn", text).unwrap_or_else(|e| panic!("{e}"))
    }

    async fn run(lib: &Library, page: &FakePage, host: &FakeHost) -> Result<()> {
        run_test(lib, 0, 0, None, page, host).await
    }

    #[tokio::test]
    async fn plain_steps_become_actions() {
        let lib = lib(r#"
Suite: Order desk
Test: search finds one order
  Go to /order-desk/
  Type "Riley" into Search orders
  Click Search
  Check the page shows "1 order"
  Check the Orders table has 1 row
"#);
        let page = FakePage::new();
        page.has(r#"label="Search orders" >> visible=true"#, 1)
            .has(r#"role=button[name="Search"] >> visible=true"#, 1)
            .has(r#"[id="orders" i] >> visible=true"#, 1);
        let host = FakeHost::new("Order desk: search finds one order");
        run(&lib, &page, &host).await.unwrap();
        assert_eq!(
            page.log(),
            vec![
                "goto http://demo/order-desk/".to_string(),
                r#"fill label="Search orders" >> visible=true = Riley"#.into(),
                r#"click role=button[name="Search"] >> visible=true"#.into(),
                r#"expect page PageText("1 order")"#.into(),
                format!(
                    r#"expect [id="orders" i] >> visible=true >> {ROWS} >> visible=true Count(1)"#
                ),
            ]
        );
        assert_eq!(
            host.steps.lock().unwrap()[1],
            "Type \"Riley\" into Search orders"
        );
    }

    #[tokio::test]
    async fn recipes_fill_their_slots_and_data_rows_bind() {
        let dir = std::env::temp_dir().join(format!("pn-data-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("patients.csv"),
            "name,mrn,unit\n\"Smith, John\",TEST-1001,Oncology\n\"Nguyen, Linh\",TEST-1003,Cardiology\n",
        )
        .unwrap();
        let path = dir.join("ward.pn");
        std::fs::write(
            &path,
            r#"
Data patients: patients.csv
Recipe: Open patient {name}
  Type "{name}" into Find patient
  Click "{name}"
Test: oncology
  Use a test patient from patients where unit is Oncology
  Open patient {patient.name}
  Check the page shows {patient.mrn}
"#,
        )
        .unwrap();
        let lib = Library::load(&[path]).unwrap_or_else(|e| panic!("{e}"));
        let page = FakePage::new();
        page.has(r#"label="Find patient" >> visible=true"#, 1)
            .has(r#"role=link[name="Smith, John"] >> visible=true"#, 1);
        let host = FakeHost::new("ward: oncology");
        run(&lib, &page, &host).await.unwrap();
        let log = page.log();
        assert_eq!(
            log[0],
            r#"fill label="Find patient" >> visible=true = Smith, John"#
        );
        assert_eq!(
            log[1],
            r#"click role=link[name="Smith, John"] >> visible=true"#
        );
        assert_eq!(log[2], r#"expect page PageText("TEST-1001")"#);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn several_matches_ask_which_one() {
        let lib = lib("Test: t\n  Click View\n");
        let page = FakePage::new();
        page.has(r#"role=link[name="View"] >> visible=true"#, 3);
        let host = FakeHost::new("t");
        let page = FakePage {
            timeout: Duration::from_secs(3),
            ..page
        };
        let e = format!("{:#}", run(&lib, &page, &host).await.unwrap_err());
        assert!(e.contains("matches 3 elements"), "{e}");
        assert!(e.contains("t.pn:2"), "{e}");

        let lib2 = Library::from_text("t.pn", "Test: t\n  Click the second View link\n").unwrap();
        run(&lib2, &page, &host).await.unwrap();
        assert_eq!(
            page.log().last().unwrap(),
            r#"click role=link[name="View"] >> visible=true >> nth=1"#
        );
    }

    #[tokio::test]
    async fn not_found_says_what_it_tried() {
        let lib = lib("Test: t\n  Click the Save button\n");
        let page = FakePage::new();
        let host = FakeHost::new("t");
        let e = format!("{:#}", run(&lib, &page, &host).await.unwrap_err());
        assert!(e.contains("could not find a button called \"Save\""), "{e}");
        assert!(e.contains(r#"role=button[name="Save"]"#), "{e}");
    }

    #[tokio::test]
    async fn strict_name_wins_over_a_looser_one() {
        // "Search" the button, and "Search orders" whose label merely contains it
        let lib = lib("Test: t\n  Click Search\n");
        let page = FakePage::new();
        page.has(r#"role=button[name="Search"] >> visible=true"#, 1)
            .has("role=button[name=Search] >> visible=true", 2);
        run(&lib, &page, &FakeHost::new("t")).await.unwrap();
        assert_eq!(
            page.log(),
            vec![r#"click role=button[name="Search"] >> visible=true"#]
        );
    }

    #[tokio::test]
    async fn remember_and_reuse() {
        let lib = lib(
            "Test: t\n  Remember the text of the Order number as {order}\n  Type {order} into Search\n  Make up a unique name like \"Test Patient\" as {who}\n  Type {who} into Name\n",
        );
        let page = FakePage::new();
        page.has(r#"[aria-label="Order number" i] >> visible=true"#, 1)
            .has(r#"label="Search" >> visible=true"#, 1)
            .has(r#"label="Name" >> visible=true"#, 1);
        page.texts.lock().unwrap().insert(
            r#"[aria-label="Order number" i] >> visible=true"#.into(),
            " ORD-1007 ".into(),
        );
        run(&lib, &page, &FakeHost::new("t")).await.unwrap();
        let log = page.log();
        assert_eq!(log[1], r#"fill label="Search" >> visible=true = ORD-1007"#);
        assert_eq!(
            log[2],
            r#"fill label="Name" >> visible=true = Test Patient r1-1"#
        );
    }

    #[tokio::test]
    async fn hidden_passes_when_it_is_gone() {
        let lib = lib(
            "Test: t\n  Check the Saving message is not shown\n  Wait for the spinner to disappear\n",
        );
        let page = FakePage::new();
        run(&lib, &page, &FakeHost::new("t")).await.unwrap();
        let lib =
            Library::from_text("t.pn", "Test: t\n  Check the Saving message is hidden\n").unwrap();
        let page = FakePage::new();
        page.has(r#"role=alert[name="Saving"] >> visible=true"#, 1);
        let e = format!(
            "{:#}",
            run(&lib, &page, &FakeHost::new("t")).await.unwrap_err()
        );
        assert!(e.contains("is still shown"), "{e}");
    }

    #[tokio::test]
    async fn unknown_names_are_named() {
        let lib = lib("Test: t\n  Type {nobody} into Name\n");
        let e = format!(
            "{:#}",
            run(&lib, &FakePage::new(), &FakeHost::new("t"))
                .await
                .unwrap_err()
        );
        assert!(e.contains("{nobody} has no value here"), "{e}");
    }

    #[test]
    fn rows_spread_but_stay_put() {
        assert_eq!(stable_index("a|set", 5), stable_index("a|set", 5));
        let spread: std::collections::HashSet<usize> = (0..20)
            .map(|i| stable_index(&format!("test {i}|set"), 5))
            .collect();
        assert!(spread.len() > 1);
    }

    const V: &str = " >> visible=true";

    fn vis(s: &str) -> String {
        format!("{s}{V}")
    }

    #[tokio::test]
    async fn every_action() {
        let dir = std::env::temp_dir().join(format!("pn-act-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("files")).unwrap();
        std::fs::write(dir.join("files/scan.txt"), "x").unwrap();
        let script = dir.join("acts.pn");
        std::fs::write(
            &script,
            r#"Test: all
  Go to https://example.test/a
  Go back
  Reload the page
  Hover over the Help button
  Double-click the row with Tylenol
  Right-click the Okafor link
  Type 500 into Dose
  Clear Dose
  Press Escape
  Press Enter in Dose
  Select Doctor from Role
  Tick Urgent
  Untick Urgent
  Upload "files/scan.txt" to Attachment
  Wait 0.01 seconds
  Take a screenshot called "chart"
  Take a screenshot
  Note "done"
"#,
        )
        .unwrap();
        let lib = Library::load(&[script]).unwrap_or_else(|e| panic!("{e}"));
        let page = FakePage::new();
        page.has(&vis(r#"role=button[name="Help"]"#), 1)
            .has(&vis("role=row >> has-text=Tylenol"), 1)
            .has(&vis(r#"role=link[name="Okafor"]"#), 1)
            .has(&vis(r#"label="Dose""#), 1)
            .has(&vis(r#"role=combobox[name="Role"]"#), 1)
            .has(&vis(r#"role=checkbox[name="Urgent"]"#), 1)
            .has(r#"label="Attachment""#, 1);
        let host = FakeHost::new("acts: all");
        run(&lib, &page, &host).await.unwrap();
        let upload = format!(
            "upload {} to label=\"Attachment\"",
            dir.join("files/scan.txt").display()
        );
        assert_eq!(
            page.log(),
            vec![
                "goto https://example.test/a".to_string(),
                "back".into(),
                "reload".into(),
                format!("hover {}", vis(r#"role=button[name="Help"]"#)),
                format!("click(Double) {}", vis("role=row >> has-text=Tylenol")),
                format!("click(Right) {}", vis(r#"role=link[name="Okafor"]"#)),
                format!("fill {} = 500", vis(r#"label="Dose""#)),
                format!("fill {} = ", vis(r#"label="Dose""#)),
                "press Escape".into(),
                format!("press Enter in {}", vis(r#"label="Dose""#)),
                format!("select Doctor in {}", vis(r#"role=combobox[name="Role"]"#)),
                format!("checked=true {}", vis(r#"role=checkbox[name="Urgent"]"#)),
                format!("checked=false {}", vis(r#"role=checkbox[name="Urgent"]"#)),
                upload,
                "screenshot out/chart.png".into(),
                "screenshot out/screenshot-2.png".into(),
            ]
        );
        let notes = host.notes.lock().unwrap().clone();
        assert!(notes.iter().any(|n| n == "done"), "{notes:?}");
        assert!(
            notes.iter().any(|n| n.starts_with("screenshot chart:")),
            "{notes:?}"
        );
        assert_eq!(
            host.steps.lock().unwrap().len(),
            18,
            "every line is a report step"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_missing_upload_file_is_named() {
        let lib = lib("Test: t\n  Upload \"nope.pdf\" to Attachment\n");
        let e = format!(
            "{:#}",
            run(&lib, &FakePage::new(), &FakeHost::new("t"))
                .await
                .unwrap_err()
        );
        assert!(e.contains("nope.pdf is not there"), "{e}");
    }

    #[tokio::test]
    async fn every_check() {
        let lib = lib(r#"Test: all
  Check the page shows Saved
  Check the page does not show Error
  Check the Save button is visible
  Check the Save button is enabled
  Check the Save button is disabled
  Check Dose is focused
  Check Urgent is ticked
  Check Urgent is unticked
  Check Dose is empty
  Check the Status shows Pending
  Check the Status shows exactly "Pending"
  Check the Status does not show Verified
  Check Dose shows 500
  Check Dose shows exactly 500
  Check Dose has the value 500
  Check the title is "Ward desk"
  Check the title contains Ward
  Check the address contains /ward/
  Check the Notes list has 2 items
  Check the page has 3 rows
"#);
        let page = FakePage::new();
        let save = vis(r#"role=button[name="Save"]"#);
        let dose = vis(r#"label="Dose""#);
        let urgent = vis(r#"role=checkbox[name="Urgent"]"#);
        let status = vis(r#"[id="status" i]"#);
        let notes = vis(r#"role=list[name="Notes"]"#);
        for s in [&save, &dose, &urgent, &status, &notes] {
            page.has(s, 1);
        }
        // the label's own text is there too: the field must win for "is focused"
        page.has(&vis(r#"text="Dose""#), 1);
        run(&lib, &page, &FakeHost::new("t")).await.unwrap();
        let want = vec![
            r#"expect page PageText("Saved")"#.to_string(),
            r#"expect not page PageText("Error")"#.into(),
            format!("expect {save} Visible"),
            format!("expect {save} Enabled"),
            format!("expect {save} Disabled"),
            format!("expect {dose} Focused"),
            format!("expect {urgent} Ticked"),
            format!("expect not {urgent} Ticked"),
            format!("expect {dose} Empty"),
            format!(r#"expect {status} Text {{ text: "Pending", exact: false }}"#),
            format!(r#"expect {status} Text {{ text: "Pending", exact: true }}"#),
            format!(r#"expect not {status} Text {{ text: "Verified", exact: false }}"#),
            format!(r#"expect {dose} FieldText("500")"#),
            format!(r#"expect {dose} Value("500")"#),
            format!(r#"expect {dose} Value("500")"#),
            r#"expect page Title { text: "Ward desk", exact: true }"#.into(),
            r#"expect page Title { text: "Ward", exact: false }"#.into(),
            r#"expect page Url("/ward/")"#.into(),
            format!("expect {notes} >> {ITEMS} >> visible=true Count(2)"),
            format!("expect body >> {ROWS} >> visible=true Count(3)"),
        ];
        assert_eq!(page.log(), want);
    }

    #[tokio::test]
    async fn for_each_rows_and_before_each() {
        let dir = std::env::temp_dir().join(format!("pn-each-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("p.csv"), "name,record\nAda,TEST-1\nLars,TEST-2\n").unwrap();
        std::fs::write(
            dir.join("e.pn"),
            "Data patients: p.csv\nBefore each test:\n  Go to /ward/\nTest: each\n  For each patient in patients\n  Type {patient.record} into Find\n  Note {patient} {test}\n",
        )
        .unwrap();
        let lib = std::sync::Arc::new(
            Library::load(&[dir.join("e.pn")]).unwrap_or_else(|e| panic!("{e}")),
        );
        let names: Vec<String> = crate::script::tests_from(lib.clone())
            .iter()
            .map(|t| t.name.clone())
            .collect();
        assert_eq!(names, vec!["e: each [Ada]", "e: each [Lars]"]);
        let row = lib.data_set("patients").unwrap().rows[1].clone();
        let page = FakePage::new();
        page.has(&vis(r#"label="Find""#), 1);
        let host = FakeHost::new("e: each [Lars]");
        run_test(&lib, 0, 0, Some(&row), &page, &host)
            .await
            .unwrap();
        assert_eq!(
            page.log()[0],
            "goto http://demo/ward/",
            "Before each test runs first"
        );
        assert_eq!(
            page.log()[1],
            format!("fill {} = TEST-2", vis(r#"label="Find""#))
        );
        assert_eq!(host.notes.lock().unwrap()[0], "Lars e: each [Lars]");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn recipe_slots_do_not_leak_but_what_they_set_does() {
        let lib = lib(r#"Recipe: Sign in as {role}
  Type {role} into User
  Remember "ORD-9" as {order}
Recipe: Start as {role}
  Sign in as {role}-lead
Test: t
  Remember "outer" as {role}
  Start as nurse
  Type {role} into Notes
  Type {order} into Search
"#);
        let page = FakePage::new();
        page.has(&vis(r#"label="User""#), 1)
            .has(&vis(r#"label="Notes""#), 1)
            .has(&vis(r#"label="Search""#), 1);
        let host = FakeHost::new("t");
        run(&lib, &page, &host).await.unwrap();
        assert_eq!(
            page.log(),
            vec![
                format!("fill {} = nurse-lead", vis(r#"label="User""#)),
                format!("fill {} = outer", vis(r#"label="Notes""#)),
                format!("fill {} = ORD-9", vis(r#"label="Search""#)),
            ]
        );
        // nested recipe lines are report steps inside their caller
        assert_eq!(
            host.steps.lock().unwrap().clone(),
            vec![
                "Remember \"outer\" as {role}",
                "Start as nurse",
                "Sign in as {role}-lead",
                "Type {role} into User",
                "Remember \"ORD-9\" as {order}",
                "Type {role} into Notes",
                "Type {order} into Search",
            ]
        );
    }

    #[tokio::test]
    async fn typed_passwords_stay_out_of_the_report() {
        let lib = lib(r#"Recipe: Sign in with password {password}
  Type {password} into Password

Test: t
  Type "hunter2" into the Password field
  Type "4821" into PIN
  Type Tylenol into Shipping
  Sign in with password hunter3
"#);
        let page = FakePage::new();
        for l in ["Password", "PIN", "Shipping"] {
            page.has(&vis(&format!(r#"label="{l}""#)), 1);
        }
        let host = FakeHost::new("t");
        run(&lib, &page, &host).await.unwrap();
        let steps = host.steps.lock().unwrap().join("\n");
        for typed in ["hunter2", "4821", "hunter3"] {
            assert!(!steps.contains(typed), "{steps}");
        }
        assert!(steps.contains("Type Tylenol into Shipping"), "{steps}");
        assert!(
            steps.contains("Sign in with password {password}"),
            "{steps}"
        );
        assert!(steps.contains("Type {password} into Password"), "{steps}");
    }

    #[tokio::test]
    async fn inside_another_element() {
        let lib = lib("Test: t\n  Click Verify in the row with Ibuprofen\n");
        let page = FakePage::new();
        let row = vis("role=row >> has-text=Ibuprofen");
        page.has(&row, 1)
            .has(&vis(&format!("{row} >> role=button[name=Verify]")), 1);
        run(&lib, &page, &FakeHost::new("t")).await.unwrap();
        assert_eq!(
            page.log(),
            vec![format!(
                "click {}",
                vis(&format!("{row} >> role=button[name=Verify]"))
            )]
        );
    }

    #[tokio::test]
    async fn a_passing_moment_of_two_matches_is_waited_out() {
        // two Save buttons while a dialog fades out, then one
        let lib = lib("Test: t\n  Click the Save button\n");
        let page = FakePage::new();
        page.changing
            .lock()
            .unwrap()
            .insert(vis(r#"role=button[name="Save"]"#), vec![2, 2, 1]);
        run(&lib, &page, &FakeHost::new("t")).await.unwrap();
        assert_eq!(
            page.log(),
            vec![format!("click {}", vis(r#"role=button[name="Save"]"#))]
        );
    }

    #[tokio::test]
    async fn an_element_that_shows_up_late_is_waited_for() {
        let lib = lib("Test: t\n  Click the Save button\n");
        let page = FakePage::new();
        page.changing
            .lock()
            .unwrap()
            .insert(vis(r#"role=button[name="Save"]"#), vec![0, 0, 1]);
        run(&lib, &page, &FakeHost::new("t")).await.unwrap();
        assert_eq!(page.log().len(), 1);
    }

    #[tokio::test]
    async fn using_data_rows() {
        let dir = std::env::temp_dir().join(format!("pn-use-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("p.csv"),
            "name,unit\nAda,Oncology\nLars,Orthopedics\n",
        )
        .unwrap();
        let write = |body: &str| {
            let f = dir.join("u.pn");
            std::fs::write(&f, format!("Data patients: p.csv\nTest: t\n{body}")).unwrap();
            Library::load(&[f]).unwrap_or_else(|e| panic!("{e}"))
        };
        let page = FakePage::new();
        page.has(&vis(r#"label="Find""#), 1);
        let lib =
            write("  Use the patient \"lars\" from patients\n  Type {patient.unit} into Find\n");
        run(&lib, &page, &FakeHost::new("t")).await.unwrap();
        assert_eq!(
            page.log()[0],
            format!("fill {} = Orthopedics", vis(r#"label="Find""#))
        );

        let lib = write("  Use a patient from patients where ward is A\n");
        let e = format!(
            "{:#}",
            run(&lib, &page, &FakeHost::new("t")).await.unwrap_err()
        );
        assert!(
            e.contains("has no column \"ward\" (its columns: name, unit)"),
            "{e}"
        );

        let lib = write("  Use a patient from patients where unit is Cardiology\n");
        let e = format!(
            "{:#}",
            run(&lib, &page, &FakeHost::new("t")).await.unwrap_err()
        );
        assert!(e.contains("no row of the data set patients fits"), "{e}");

        // any row: the same test gets the same one every time
        let lib = write("  Use any patient from patients\n  Note {patient}\n");
        let mut seen = Vec::new();
        for _ in 0..3 {
            let host = FakeHost::new("same test");
            run(&lib, &page, &host).await.unwrap();
            seen.push(host.notes.lock().unwrap().last().unwrap().clone());
        }
        assert!(seen.windows(2).all(|w| w[0] == w[1]), "{seen:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn no_screen_reading_off_windows() {
        let lib = lib("Test: t\n  Click Pay now\n");
        let page = FakePage::new();
        assert!(run(&lib, &page, &FakeHost::new("t")).await.is_err());
        let tried_ocr = page.log().iter().any(|l| l.contains("ocr="));
        assert_eq!(tried_ocr, cfg!(windows));
    }

    #[test]
    fn field_matches_come_before_text_matches() {
        let t = Target::parse("New note").unwrap();
        let c = merged_candidates(&t, &[Purpose::Click, Purpose::Field]);
        let label = c.iter().position(|s| s == r#"label="New note""#).unwrap();
        let text = c.iter().position(|s| s == r#"text="New note""#).unwrap();
        assert!(label < text);
        assert!(is_field(r#"label="Dose""#));
        assert!(is_field("role=spinbutton[name=Dose]"));
        assert!(!is_field(r#"role=button[name="Save"]"#));
    }
}
