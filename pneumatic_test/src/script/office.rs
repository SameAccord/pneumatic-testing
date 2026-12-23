//! Word, Excel, CSV and PDF lines of a script: read a file into names, fill a template, change
//! cells, replace text, save a table, keep a download, and check what a file holds.
//!
//! A file is named by its path in quotes (`"letters/template.docx"`, relative to the script)
//! or by a name it was kept as, after a word that says it is a file: `the file {report}`,
//! `the spreadsheet {export}`, `the PDF {lab}`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use anyhow::{Context, Result, anyhow, bail};
use pneumatic::office::{self, Content, Values};
use regex::Regex;

use super::step::unquote;

/// What a file line does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OfficeStep {
    /// read a file and keep its values as `{var.label}`, its path as `{var}`
    Read { file: String, var: String },
    /// fill a template with every name set so far (and a table row per row of `rows`)
    Fill {
        template: String,
        rows: Option<String>,
        output: String,
    },
    SetCell {
        file: String,
        sheet: Option<String>,
        cell: String,
        value: String,
        output: Option<String>,
    },
    Replace {
        file: String,
        find: String,
        with: String,
        output: Option<String>,
    },
    /// save a table of a file (from 1) as a new .xlsx, .csv or .docx
    SaveTable {
        file: String,
        which: usize,
        output: String,
    },
    /// click something that downloads a file and keep the file's path as `{var}`
    Download { target: String, var: String },
}

/// What a file check looks at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileCheck {
    Exists(String),
    /// follows its format's rules (JSON and FHIR, HL7 v2, XML and C-CDA), or at least reads
    Valid(String),
    Contains {
        file: String,
        text: String,
    },
    Pages {
        file: String,
        n: usize,
    },
    Rows {
        file: String,
        n: usize,
    },
    Sheet {
        file: String,
        sheet: String,
    },
    /// no `{{...}}` left
    Filled(String),
    Cell {
        file: String,
        sheet: Option<String>,
        cell: String,
        value: String,
    },
    Value {
        file: String,
        label: String,
        value: String,
    },
    /// the file's first table has the same rows as a table on the page
    MatchesTable {
        file: String,
        target: String,
    },
}

fn re(p: &str) -> Regex {
    Regex::new(&format!("(?i)^{p}$")).unwrap()
}

const EXTS: [&str; 19] = [
    ".docx",
    ".docm",
    ".dotx",
    ".xlsx",
    ".xlsm",
    ".xltx",
    ".csv",
    ".tsv",
    ".pdf",
    ".txt",
    ".json",
    ".md",
    ".markdown",
    ".hl7",
    ".xml",
    ".html",
    ".htm",
    ".log",
    ".fhir",
];

/// Split a file reference off the start of `s`: (the file as written, the rest). The file is
/// a quoted path or a `{name}`; a `{name}`, or a path without a known extension, needs a word
/// like "file" or "spreadsheet" before it.
pub fn take_file(s: &str) -> Option<(String, String)> {
    static FILE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)^(?:the\s+)?(?:(word|excel|csv|pdf|downloaded|exported|filled|hl7|fhir|json|xml|html|markdown|c-cda|cda|text)\s+)?(document|doc|letter|spreadsheet|workbook|sheet|file|download|export|report|pdf|form|template|csv|copy|message|note|bundle|record|resource|json|xml|html|markdown)?\s*("[^"]+"|\{[^}]+\})\s*(.*)$"#).unwrap()
    });
    let c = FILE.captures(s.trim())?;
    let noun = c.get(1).is_some() || c.get(2).is_some();
    let raw = c[3].to_string();
    let path = unquote(&raw);
    let known = EXTS.iter().any(|e| path.to_ascii_lowercase().ends_with(e));
    if !(noun || (raw.starts_with('"') && known)) {
        return None;
    }
    Some((
        if raw.starts_with('{') { raw } else { path },
        c[4].to_string(),
    ))
}

/// A file reference that is the whole text.
fn whole_file(s: &str) -> Option<String> {
    take_file(s).and_then(|(f, rest)| rest.trim().is_empty().then_some(f))
}

fn var_name(s: &str) -> String {
    unquote(s)
        .trim()
        .trim_start_matches('{')
        .trim_end_matches('}')
        .trim()
        .to_string()
}

fn ordinal(s: &str) -> Option<usize> {
    let s = s.trim().to_ascii_lowercase();
    match s.as_str() {
        "first" => Some(1),
        "second" => Some(2),
        "third" => Some(3),
        "fourth" => Some(4),
        "fifth" => Some(5),
        "last" => None,
        _ => s
            .trim_end_matches(|c: char| c.is_ascii_alphabetic())
            .parse()
            .ok(),
    }
}

/// A file line, or `None` when the line is not about a file.
pub fn parse(line: &str) -> Option<Result<OfficeStep, String>> {
    static READ: LazyLock<Regex> = LazyLock::new(|| {
        re(
            r"(?:read|load|open|pull (?:the )?(?:data|values|fields|text) (?:out of|from))\s+(.+?)\s+(?:as|into)\s+(\{[^}]+\}|[\w][\w .-]*)",
        )
    });
    static FILL: LazyLock<Regex> = LazyLock::new(|| {
        re(
            r"(?:fill(?: in| out)?|complete|merge)\s+(.+?)(?:\s+(?:with|using)\s+(?:each|every|all(?: of)?(?: the)?|the)\s+rows?\s+(?:of|from|in)\s+(.+?))?\s+and\s+save\s+(?:it\s+|the result\s+|a copy\s+)?(?:as|to|in(?:to)?)\s+(.+)",
        )
    });
    static SET_CELL: LazyLock<Regex> = LazyLock::new(|| {
        re(
            r#"(?:set|change|put)\s+(?:the\s+)?cell\s+(\$?[a-z]{1,3}\$?\d+)(?:\s+(?:on|in)\s+(?:the\s+)?sheet\s+("[^"]+"|[^\s"]+))?\s+(?:in|of|on)\s+(.+?)\s+to\s+("[^"]*"|.+?)(?:\s+and\s+save\s+(?:it\s+)?(?:as|to)\s+(.+))?"#,
        )
    });
    static REPLACE: LazyLock<Regex> = LazyLock::new(|| {
        re(
            r#"replace\s+("[^"]*"|.+?)\s+with\s+("[^"]*"|.+?)\s+in\s+(.+?)(?:\s+and\s+save\s+(?:it\s+)?(?:as|to)\s+(.+))?"#,
        )
    });
    static SAVE_TABLE: LazyLock<Regex> = LazyLock::new(|| {
        re(
            r"(?:save|copy|export)\s+(?:the\s+)?(?:(first|second|third|fourth|fifth|\d+(?:st|nd|rd|th)?)\s+)?table\s+(?:of|from|in)\s+(.+?)\s+(?:as|to|into)\s+(.+)",
        )
    });
    static DOWNLOAD: LazyLock<Regex> = LazyLock::new(|| {
        re(
            r"(?:click|press|tap|select|choose)\s+(?:on\s+)?(.+?)\s+and\s+(?:save|keep)\s+the\s+(?:download|downloaded file|file|export)\s+as\s+(\{[^}]+\}|[\w][\w .-]*)",
        )
    });
    let l = line.trim();
    let need = |what: &str, s: &str| -> Result<String, String> {
        whole_file(s).ok_or_else(|| {
            format!(
                "{what} {s:?} is not a file: write its path in quotes, like \"letters/template.docx\", \
                 or a kept name after a word like file: the file {{report}}"
            )
        })
    };
    if let Some(c) = DOWNLOAD.captures(l) {
        return Some(Ok(OfficeStep::Download {
            target: c[1].trim().to_string(),
            var: var_name(&c[2]),
        }));
    }
    if let Some(c) = READ.captures(l)
        && let Some(file) = whole_file(&c[1])
    {
        return Some(Ok(OfficeStep::Read {
            file,
            var: var_name(&c[2]),
        }));
    }
    if let Some(c) = SET_CELL.captures(l) {
        return Some((|| {
            Ok(OfficeStep::SetCell {
                file: need("the workbook", &c[3])?,
                sheet: c.get(2).map(|s| unquote(s.as_str())),
                cell: c[1].replace('$', "").to_ascii_uppercase(),
                value: unquote(&c[4]),
                output: c.get(5).map(|o| need("the copy", o.as_str())).transpose()?,
            })
        })());
    }
    if let Some(c) = FILL.captures(l)
        && let Some(template) = whole_file(&c[1])
    {
        return Some((|| {
            Ok(OfficeStep::Fill {
                template,
                rows: c.get(2).map(|r| {
                    let r = r.as_str().trim();
                    whole_file(r).unwrap_or_else(|| unquote(r))
                }),
                output: need("the filled copy", &c[3])?,
            })
        })());
    }
    if let Some(c) = REPLACE.captures(l)
        && let Some(file) = whole_file(&c[3])
    {
        return Some((|| {
            Ok(OfficeStep::Replace {
                file,
                find: unquote(&c[1]),
                with: unquote(&c[2]),
                output: c.get(4).map(|o| need("the copy", o.as_str())).transpose()?,
            })
        })());
    }
    if let Some(c) = SAVE_TABLE.captures(l)
        && let Some(file) = whole_file(&c[2])
    {
        return Some((|| {
            Ok(OfficeStep::SaveTable {
                file,
                which: match c.get(1) {
                    Some(w) => ordinal(w.as_str()).ok_or("say which table: first, second...")?,
                    None => 1,
                },
                output: need("the new file", &c[3])?,
            })
        })());
    }
    None
}

fn number_word(s: &str) -> Option<usize> {
    let s = s.trim().to_ascii_lowercase();
    if let Ok(n) = s.parse() {
        return Some(n);
    }
    let w = [
        "no", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten",
        "eleven", "twelve",
    ];
    if s == "zero" || s == "none" {
        return Some(0);
    }
    if s == "a" || s == "an" || s == "a single" {
        return Some(1);
    }
    w.iter().position(|x| *x == s)
}

/// A check on a file (what follows `Check that`), or `None` when it is not about a file.
pub fn parse_check(rest: &str) -> Option<Result<(FileCheck, bool), String>> {
    static CELL: LazyLock<Regex> = LazyLock::new(|| {
        re(
            r#"(?:the\s+)?cell\s+(\$?[a-z]{1,3}\$?\d+)(?:\s+(?:on|in)\s+(?:the\s+)?sheet\s+("[^"]+"|[^\s"]+))?\s+(?:in|of|on)\s+(.+?)\s+(is not|isn't|does not show|doesn't show|is|shows|says|reads|holds)\s+(.+)"#,
        )
    });
    static LABEL: LazyLock<Regex> = LazyLock::new(|| {
        re(
            r#"(?:the\s+)?(?:value\s+(?:of|for)\s+)?("[^"]+"|.+?)\s+in\s+(.+?)\s+(is not|isn't|is|shows|says|reads)\s+(.+)"#,
        )
    });
    let r = rest.trim();
    if let Some(c) = CELL.captures(r) {
        let file = whole_file(&c[3])?;
        let neg = matches!(
            c[4].to_ascii_lowercase().as_str(),
            "is not" | "isn't" | "does not show" | "doesn't show"
        );
        return Some(Ok((
            FileCheck::Cell {
                file,
                sheet: c.get(2).map(|s| unquote(s.as_str())),
                cell: c[1].replace('$', "").to_ascii_uppercase(),
                value: unquote(&c[5]),
            },
            neg,
        )));
    }
    if let Some((file, tail)) = take_file(r)
        && !tail.trim().is_empty()
    {
        let strong =
            file.starts_with('{') || EXTS.iter().any(|e| file.to_ascii_lowercase().ends_with(e));
        let t = file_tail(file, tail.trim());
        // `the form "Sign in" is visible` is about the page, not a file
        if t.is_err() && !strong {
            return None;
        }
        return Some(t);
    }
    if let Some(c) = LABEL.captures(r)
        && let Some(file) = whole_file(&c[2])
    {
        let neg = matches!(c[3].to_ascii_lowercase().as_str(), "is not" | "isn't");
        return Some(Ok((
            FileCheck::Value {
                file,
                label: unquote(&c[1]),
                value: unquote(&c[4]),
            },
            neg,
        )));
    }
    None
}

fn file_tail(file: String, t: &str) -> Result<(FileCheck, bool), String> {
    static EXISTS: LazyLock<Regex> = LazyLock::new(|| {
        re(
            r"(?:(?:does not|doesn't) exist|(?:is|was) not (?:there|made|saved)|exists|is there|was (?:made|saved|created))",
        )
    });
    static CONTAINS: LazyLock<Regex> = LazyLock::new(|| {
        re(
            r"(does not|doesn't|should not|must not)?\s*(?:contains?|has the (?:text|words?)|includes?|says|shows|mentions?)\s+(.+)",
        )
    });
    static COUNT: LazyLock<Regex> = LazyLock::new(|| {
        re(
            r"(?:has|holds|contains)\s+(\d+|no|one|two|three|four|five|six|seven|eight|nine|ten|eleven|twelve|a|an)\s+(pages?|rows?|lines?|records?|patients?|entries)",
        )
    });
    static SHEET: LazyLock<Regex> = LazyLock::new(|| {
        re(r#"(?:has|holds|contains)\s+(?:a|the)\s+sheet(?:\s+(?:called|named))?\s+(.+)"#)
    });
    static FILLED: LazyLock<Regex> = LazyLock::new(|| {
        re(
            r"(?:has nothing left to fill(?: in)?|has no (?:empty )?placeholders(?: left)?|is (?:completely |fully |all )?filled(?: in)?)",
        )
    });
    static VALID: LazyLock<Regex> = LazyLock::new(|| {
        re(r"(?:is (not )?(?:a )?(?:valid|well-formed)(?: [\w -]+)?|has no (?:problems|errors))")
    });
    static MATCHES: LazyLock<Regex> = LazyLock::new(|| {
        re(r"(?:matches|has the same rows as|agrees with)\s+(.+?)(?:\s+on the (?:page|screen))?")
    });
    if let Some(c) = COUNT.captures(t) {
        let n = number_word(&c[1]).ok_or("not a number")?;
        let unit = c[2].to_ascii_lowercase();
        return Ok((
            if unit.starts_with("page") {
                FileCheck::Pages { file, n }
            } else {
                FileCheck::Rows { file, n }
            },
            false,
        ));
    }
    if let Some(c) = SHEET.captures(t) {
        return Ok((
            FileCheck::Sheet {
                file,
                sheet: unquote(&c[1]),
            },
            false,
        ));
    }
    if FILLED.is_match(t) {
        return Ok((FileCheck::Filled(file), false));
    }
    if let Some(c) = VALID.captures(t) {
        return Ok((FileCheck::Valid(file), c.get(1).is_some()));
    }
    if let Some(c) = MATCHES.captures(t) {
        return Ok((
            FileCheck::MatchesTable {
                file,
                target: c[1].trim().to_string(),
            },
            false,
        ));
    }
    if EXISTS.is_match(t) {
        let low = t.to_ascii_lowercase();
        let neg = low.contains("not");
        return Ok((FileCheck::Exists(file), neg));
    }
    if let Some(c) = CONTAINS.captures(t) {
        return Ok((
            FileCheck::Contains {
                file,
                text: unquote(&c[2]),
            },
            c.get(1).is_some(),
        ));
    }
    Err(format!(
        "I don't know how to check \"{t}\" on a file. File checks read like: the file \
         \"out/letter.docx\" contains \"Dear\"; the PDF {{lab}} has 2 pages; cell B2 in \
         \"totals.xlsx\" is 15; Potassium in the PDF {{lab}} is 4.1; the spreadsheet {{report}} \
         matches the Orders table; the file \"out/letter.docx\" has nothing left to fill"
    ))
}

impl OfficeStep {
    /// Fill in names. `f` gets each text and whether it is a file path (a name filled into a
    /// path must not make folders).
    pub fn map_text(
        &self,
        f: &mut dyn FnMut(&str, bool) -> Result<String, String>,
    ) -> Result<OfficeStep, String> {
        Ok(match self {
            OfficeStep::Read { file, var } => OfficeStep::Read {
                file: f(file, true)?,
                var: var.clone(),
            },
            OfficeStep::Fill {
                template,
                rows,
                output,
            } => OfficeStep::Fill {
                template: f(template, true)?,
                rows: match rows {
                    Some(r) => Some(f(r, true)?),
                    None => None,
                },
                output: f(output, true)?,
            },
            OfficeStep::SetCell {
                file,
                sheet,
                cell,
                value,
                output,
            } => OfficeStep::SetCell {
                file: f(file, true)?,
                sheet: match sheet {
                    Some(s) => Some(f(s, false)?),
                    None => None,
                },
                cell: f(cell, false)?,
                value: f(value, false)?,
                output: match output {
                    Some(o) => Some(f(o, true)?),
                    None => None,
                },
            },
            OfficeStep::Replace {
                file,
                find,
                with,
                output,
            } => OfficeStep::Replace {
                file: f(file, true)?,
                find: f(find, false)?,
                with: f(with, false)?,
                output: match output {
                    Some(o) => Some(f(o, true)?),
                    None => None,
                },
            },
            OfficeStep::SaveTable {
                file,
                which,
                output,
            } => OfficeStep::SaveTable {
                file: f(file, true)?,
                which: *which,
                output: f(output, true)?,
            },
            OfficeStep::Download { target, var } => OfficeStep::Download {
                target: f(target, false)?,
                var: var.clone(),
            },
        })
    }

    pub fn describe(&self) -> String {
        match self {
            OfficeStep::Read { file, var } => {
                format!("read the file {file} and keep its values as {{{var}.<label>}}")
            }
            OfficeStep::Fill {
                template,
                rows: None,
                output,
            } => format!("fill the template {template} and save it as {output}"),
            OfficeStep::Fill {
                template,
                rows: Some(r),
                output,
            } => format!(
                "fill the template {template}, a table row per row of {r}, and save it as {output}"
            ),
            OfficeStep::SetCell {
                file,
                sheet,
                cell,
                value,
                output,
            } => format!(
                "set cell {cell}{} in {file} to {value:?}{}",
                sheet
                    .as_ref()
                    .map(|s| format!(" on sheet {s:?}"))
                    .unwrap_or_default(),
                output
                    .as_ref()
                    .map(|o| format!(" and save it as {o}"))
                    .unwrap_or_default()
            ),
            OfficeStep::Replace {
                file,
                find,
                with,
                output,
            } => format!(
                "replace {find:?} with {with:?} in {file}{}",
                output
                    .as_ref()
                    .map(|o| format!(" and save it as {o}"))
                    .unwrap_or_default()
            ),
            OfficeStep::SaveTable {
                file,
                which,
                output,
            } => format!("save table {which} of {file} as {output}"),
            OfficeStep::Download { target, var } => {
                format!("click {target} and keep the downloaded file as {{{var}}}")
            }
        }
    }

    /// The name this line sets, if any.
    pub fn sets(&self) -> Option<&str> {
        match self {
            OfficeStep::Read { var, .. } | OfficeStep::Download { var, .. } => Some(var),
            _ => None,
        }
    }
}

impl FileCheck {
    pub fn map_text(
        &self,
        f: &mut dyn FnMut(&str, bool) -> Result<String, String>,
    ) -> Result<FileCheck, String> {
        Ok(match self {
            FileCheck::Exists(p) => FileCheck::Exists(f(p, true)?),
            FileCheck::Filled(p) => FileCheck::Filled(f(p, true)?),
            FileCheck::Valid(p) => FileCheck::Valid(f(p, true)?),
            FileCheck::Contains { file, text } => FileCheck::Contains {
                file: f(file, true)?,
                text: f(text, false)?,
            },
            FileCheck::Pages { file, n } => FileCheck::Pages {
                file: f(file, true)?,
                n: *n,
            },
            FileCheck::Rows { file, n } => FileCheck::Rows {
                file: f(file, true)?,
                n: *n,
            },
            FileCheck::Sheet { file, sheet } => FileCheck::Sheet {
                file: f(file, true)?,
                sheet: f(sheet, false)?,
            },
            FileCheck::Cell {
                file,
                sheet,
                cell,
                value,
            } => FileCheck::Cell {
                file: f(file, true)?,
                sheet: match sheet {
                    Some(s) => Some(f(s, false)?),
                    None => None,
                },
                cell: f(cell, false)?,
                value: f(value, false)?,
            },
            FileCheck::Value { file, label, value } => FileCheck::Value {
                file: f(file, true)?,
                label: f(label, false)?,
                value: f(value, false)?,
            },
            FileCheck::MatchesTable { file, target } => FileCheck::MatchesTable {
                file: f(file, true)?,
                target: f(target, false)?,
            },
        })
    }

    pub fn describe(&self, negate: bool) -> String {
        let not = if negate { "not " } else { "" };
        match self {
            FileCheck::Exists(p) => format!("check the file {p} is {not}there"),
            FileCheck::Filled(p) => format!("check {p} has nothing left to fill"),
            FileCheck::Valid(p) => format!("check {p} is {not}valid for its kind"),
            FileCheck::Contains { file, text } => {
                format!(
                    "check {file} {}contains {text:?}",
                    if negate { "does not " } else { "" }
                )
            }
            FileCheck::Pages { file, n } => format!("check {file} has {n} page(s)"),
            FileCheck::Rows { file, n } => {
                format!("check {file} has {n} row(s) in its first table")
            }
            FileCheck::Sheet { file, sheet } => format!("check {file} has a sheet {sheet:?}"),
            FileCheck::Cell {
                file,
                sheet,
                cell,
                value,
            } => format!(
                "check cell {cell}{} in {file} is {not}{value:?}",
                sheet
                    .as_ref()
                    .map(|s| format!(" on sheet {s:?}"))
                    .unwrap_or_default()
            ),
            FileCheck::Value { file, label, value } => {
                format!("check {label} in {file} is {not}{value:?}")
            }
            FileCheck::MatchesTable { file, target } => {
                format!("check {file} has the same rows as {target} on the page")
            }
        }
    }
}

/// Does this file line need a browser?
pub fn step_needs_browser(s: &OfficeStep) -> bool {
    matches!(s, OfficeStep::Download { .. })
}
pub fn check_needs_browser(c: &FileCheck) -> bool {
    matches!(c, FileCheck::MatchesTable { .. })
}

// ---------------------------------------------------------------------------------------------
// running

/// What a file line needs from the test it runs in.
pub struct Ctx<'a> {
    /// the script's folder: relative paths start here
    pub dir: &'a Path,
    pub vars: &'a mut HashMap<String, String>,
    /// data sets by name, as rows of values (for `with each row of patients`)
    pub data: &'a dyn Fn(&str) -> Option<Vec<Values>>,
    pub note: &'a dyn Fn(&str),
}

/// A path from the script: relative to the script's folder.
pub fn resolve(dir: &Path, p: &str) -> PathBuf {
    let p = Path::new(p.trim());
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        dir.join(p)
    }
}

/// Files read lately, kept while their size and time stay the same: a test that reads a big
/// spreadsheet and then checks it five times reads it once.
/// A file read lately: its path, size and time, and what it held.
type Cached = (PathBuf, u64, std::time::SystemTime, std::sync::Arc<Content>);

static READ_CACHE: std::sync::Mutex<Vec<Cached>> = std::sync::Mutex::new(Vec::new());

fn open(dir: &Path, p: &str) -> Result<Content> {
    let path = resolve(dir, p);
    if !path.exists() {
        bail!("the file {} is not there", path.display());
    }
    let stamp = std::fs::metadata(&path)
        .ok()
        .and_then(|m| Some((m.len(), m.modified().ok()?)));
    if let Some((len, time)) = stamp
        && let Ok(cache) = READ_CACHE.lock()
        && let Some(hit) = cache
            .iter()
            .find(|c| c.0 == path && c.1 == len && c.2 == time)
    {
        return Ok((*hit.3).clone());
    }
    let c = office::open(&path)?;
    if let Some((len, time)) = stamp
        // a file changed this very second could change again unseen within the same second
        && time.elapsed().is_ok_and(|e| e.as_secs() >= 2)
        && let Ok(mut cache) = READ_CACHE.lock()
    {
        cache.retain(|x| x.0 != path);
        if cache.len() >= 4 {
            cache.remove(0);
        }
        cache.push((path, len, time, std::sync::Arc::new(c.clone())));
    }
    Ok(c)
}

/// The names a template is filled with: every name set so far; and, for a name like
/// `patient.name`, also `name` when no other name ends the same way.
pub fn template_values(vars: &HashMap<String, String>) -> Values {
    let mut v: Values = vars
        .iter()
        .map(|(k, x)| (office::key(k), x.clone()))
        .collect();
    let mut tails: HashMap<String, Vec<String>> = HashMap::new();
    for k in v.keys() {
        if let Some((_, tail)) = k.split_once('.') {
            tails.entry(tail.to_string()).or_default().push(k.clone());
        }
    }
    for (tail, from) in tails {
        if from.len() == 1 && !v.contains_key(&tail) {
            let x = v[&from[0]].clone();
            v.insert(tail, x);
        }
    }
    v
}

/// Same text, ignoring case and spacing; numbers by value (`4.10` is `4.1`).
pub fn same_value(a: &str, b: &str) -> bool {
    let n = |s: &str| {
        s.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase()
    };
    let (x, y) = (n(a), n(b));
    if x == y {
        return true;
    }
    let num = |s: &str| s.replace(',', "").parse::<f64>().ok();
    matches!((num(&x), num(&y)), (Some(p), Some(q)) if (p - q).abs() < 1e-9)
}

/// Most `{name.label}` names one Read line keeps.
pub const MAX_NAMES_PER_FILE: usize = 5000;

pub fn run(step: &OfficeStep, cx: &mut Ctx<'_>) -> Result<()> {
    match step {
        OfficeStep::Read { file, var } => {
            let c = open(cx.dir, file)?;
            let v = var.to_ascii_lowercase();
            // the full path, so `the PDF {lab}` finds it from any folder
            let full = resolve(cx.dir, file);
            let full = std::path::absolute(&full).unwrap_or(full);
            cx.vars.insert(v.clone(), full.display().to_string());
            // a name for every value, up to a limit: a 50,000-row sheet has half a million
            // cells, and a name for each would slow every later step for nothing (checks on
            // the file read it themselves)
            let prefix = format!("{}.", office::key(&v));
            let mut seen = std::collections::HashSet::new();
            for (k, val) in &c.values {
                if seen.len() >= MAX_NAMES_PER_FILE {
                    break;
                }
                let name = format!("{prefix}{}", office::key(k.trim_end_matches(':')));
                if seen.insert(name.clone()) {
                    cx.vars.insert(name, val.clone());
                }
            }
            let total = c.values.len();
            if total > MAX_NAMES_PER_FILE {
                (cx.note)(&format!(
                    "{file}: kept the first {MAX_NAMES_PER_FILE} of {total} values as {{{v}.<label>}} \
                     names; check any value with a Check line on the file"
                ));
            }
            if let Some(p) = c.pages {
                cx.vars.insert(format!("{v}.pages"), p.to_string());
            }
            (cx.note)(&format!(
                "{}{}",
                c.summary(),
                if c.warnings.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", c.warnings.join("; "))
                }
            ));
            if c.values.is_empty() && c.tables.is_empty() {
                (cx.note)(&format!(
                    "{file}: no labelled values or tables found; only its text can be checked"
                ));
            }
            Ok(())
        }
        OfficeStep::Fill {
            template,
            rows,
            output,
        } => {
            let t = resolve(cx.dir, template);
            if !t.exists() {
                bail!("the template {} is not there", t.display());
            }
            let rows: Vec<Values> = match rows {
                None => Vec::new(),
                Some(r) => {
                    if let Some(set) = (cx.data)(r) {
                        set
                    } else {
                        let looks_file = EXTS.iter().any(|e| r.to_ascii_lowercase().ends_with(e));
                        if !looks_file {
                            bail!(
                                "\"{r}\" is not a data set (add a line like \"Data {r}: {r}.xlsx\") or a file"
                            );
                        }
                        open(cx.dir, r)?.first_table()?.records()
                    }
                }
            };
            let values = template_values(cx.vars);
            let out = resolve(cx.dir, output);
            let rep = office::fill_template(&t, &out, &values, &rows)?;
            let mut msg = format!(
                "filled {} with {} value(s){} into {}",
                t.display(),
                rep.filled.len(),
                if rep.rows_added > 0 {
                    format!(" and {} table row(s)", rep.rows_added)
                } else {
                    String::new()
                },
                out.display()
            );
            if !rep.left_empty.is_empty() {
                msg.push_str(&format!(
                    "; form fields left as they were: {}",
                    rep.left_empty.join(", ")
                ));
            }
            (cx.note)(&msg);
            Ok(())
        }
        OfficeStep::SetCell {
            file,
            sheet,
            cell,
            value,
            output,
        } => {
            let p = resolve(cx.dir, file);
            let o = output
                .as_ref()
                .map(|o| resolve(cx.dir, o))
                .unwrap_or_else(|| p.clone());
            office::set_cells(
                &p,
                sheet.as_deref().unwrap_or(""),
                &[(cell.clone(), value.clone())],
                &o,
            )
        }
        OfficeStep::Replace {
            file,
            find,
            with,
            output,
        } => {
            let p = resolve(cx.dir, file);
            let o = output
                .as_ref()
                .map(|o| resolve(cx.dir, o))
                .unwrap_or_else(|| p.clone());
            let n = office::replace_in_document(&p, find, with, &o)?;
            (cx.note)(&format!("replaced {n} place(s) in {}", o.display()));
            Ok(())
        }
        OfficeStep::SaveTable {
            file,
            which,
            output,
        } => {
            let c = open(cx.dir, file)?;
            let t = c
                .tables
                .get(which - 1)
                .with_context(|| format!("{file} has {} table(s), not {which}", c.tables.len()))?;
            let o = resolve(cx.dir, output);
            office::save_table(t, &o)?;
            (cx.note)(&format!(
                "saved {} row(s) of {file} as {}",
                t.rows.len(),
                o.display()
            ));
            Ok(())
        }
        OfficeStep::Download { .. } => bail!("a download needs the browser"),
    }
}

pub fn check(c: &FileCheck, negate: bool, dir: &Path) -> Result<()> {
    let fail = |ok: bool, what: String| -> Result<()> {
        if ok != negate {
            Ok(())
        } else {
            Err(anyhow!(what))
        }
    };
    match c {
        FileCheck::Exists(p) => {
            let path = resolve(dir, p);
            fail(
                path.exists(),
                format!(
                    "the file {} {}",
                    path.display(),
                    if negate { "is there" } else { "is not there" }
                ),
            )
        }
        FileCheck::Contains { file, text } => {
            let f = open(dir, file)?;
            fail(
                f.contains(text),
                if negate {
                    format!("{file} contains {text:?}")
                } else {
                    format!(
                        "{file} does not contain {text:?}; it starts: {:?}",
                        f.text.chars().take(200).collect::<String>()
                    )
                },
            )
        }
        FileCheck::Pages { file, n } => {
            let f = open(dir, file)?;
            let pages = f.pages.with_context(|| {
                format!(
                    "{file} is a {}: only PDFs have pages here (Word works out pages when it opens a document)",
                    f.kind.map(|k| k.name()).unwrap_or("file")
                )
            })?;
            fail(
                pages as usize == *n,
                format!("{file} has {pages} page(s), not {n}"),
            )
        }
        FileCheck::Rows { file, n } => {
            let f = open(dir, file)?;
            let t = f.first_table()?;
            fail(
                t.rows.len() == *n,
                format!("{file}'s first table has {} row(s), not {n}", t.rows.len()),
            )
        }
        FileCheck::Sheet { file, sheet } => {
            let f = open(dir, file)?;
            let has = f
                .sheets
                .iter()
                .any(|s| s.eq_ignore_ascii_case(sheet.trim()));
            fail(
                has,
                format!(
                    "{file} has no sheet {sheet:?} (sheets: {})",
                    f.sheets.join(", ")
                ),
            )
        }
        FileCheck::Filled(file) => {
            let f = open(dir, file)?;
            fail(
                f.placeholders.is_empty(),
                format!(
                    "{file} still has {}",
                    f.placeholders
                        .iter()
                        .map(|p| format!("{{{{{p}}}}}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            )
        }
        FileCheck::Cell {
            file,
            sheet,
            cell,
            value,
        } => {
            let path = resolve(dir, file);
            let wb = office::xlsx::Workbook::open(&path)?;
            let got = wb.sheet(sheet.as_deref().unwrap_or(""))?.text(cell)?;
            fail(
                same_value(&got, value),
                format!(
                    "cell {cell} in {file} is {got:?}, {}expected {value:?}",
                    if negate { "not " } else { "" }
                ),
            )
        }
        FileCheck::Value { file, label, value } => {
            let f = open(dir, file)?;
            let got = f.value(label).with_context(|| {
                let mut labels: Vec<&str> = f
                    .values
                    .iter()
                    .map(|(k, _)| k.as_str())
                    .filter(|k| office::xlsx::parse_ref(k).is_none())
                    .take(20)
                    .collect();
                labels.dedup();
                format!(
                    "{file} has no value labelled {label:?} (labels: {})",
                    labels.join(", ")
                )
            })?;
            fail(
                same_value(&got, value),
                format!(
                    "{label} in {file} is {got:?}, {}expected {value:?}",
                    if negate { "not " } else { "" }
                ),
            )
        }
        FileCheck::Valid(file) => {
            let path = resolve(dir, file);
            if !path.exists() {
                bail!("the file {} is not there", path.display());
            }
            let problems = office::validate(&path)?;
            fail(
                problems.is_empty(),
                if negate {
                    format!("{file} is valid")
                } else {
                    format!("{file} is not valid: {}", problems.join("; "))
                },
            )
        }
        FileCheck::MatchesTable { .. } => bail!("comparing with the page needs the browser"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(l: &str) -> OfficeStep {
        parse(l)
            .unwrap_or_else(|| panic!("not a file line: {l}"))
            .unwrap()
    }
    fn c(l: &str) -> (FileCheck, bool) {
        parse_check(l)
            .unwrap_or_else(|| panic!("not a file check: {l}"))
            .unwrap()
    }

    #[test]
    fn reads_file_lines() {
        assert_eq!(
            p("Read \"lab-report.pdf\" as {lab}"),
            OfficeStep::Read {
                file: "lab-report.pdf".into(),
                var: "lab".into()
            }
        );
        assert_eq!(
            p("Pull the values from the PDF {download} into lab"),
            OfficeStep::Read {
                file: "{download}".into(),
                var: "lab".into()
            }
        );
        assert_eq!(
            p(
                "Fill the template \"discharge.docx\" and save it as \"out/Discharge {patient.name}.docx\""
            ),
            OfficeStep::Fill {
                template: "discharge.docx".into(),
                rows: None,
                output: "out/Discharge {patient.name}.docx".into()
            }
        );
        assert_eq!(
            p("Fill \"census.docx\" with every row of patients and save it as \"out/census.docx\""),
            OfficeStep::Fill {
                template: "census.docx".into(),
                rows: Some("patients".into()),
                output: "out/census.docx".into()
            }
        );
        assert_eq!(
            p(
                "Set cell $c2 on sheet \"Totals\" in \"budget.xlsx\" to \"1,200\" and save it as \"out/b.xlsx\""
            ),
            OfficeStep::SetCell {
                file: "budget.xlsx".into(),
                sheet: Some("Totals".into()),
                cell: "C2".into(),
                value: "1,200".into(),
                output: Some("out/b.xlsx".into())
            }
        );
        assert_eq!(
            p("Replace \"home\" with \"rehab\" in the letter {letter}"),
            OfficeStep::Replace {
                file: "{letter}".into(),
                find: "home".into(),
                with: "rehab".into(),
                output: None
            }
        );
        assert_eq!(
            p("Save the second table of the PDF {lab} as \"out/results.xlsx\""),
            OfficeStep::SaveTable {
                file: "{lab}".into(),
                which: 2,
                output: "out/results.xlsx".into()
            }
        );
        assert_eq!(
            p("Click Export to Excel and save the download as {report}"),
            OfficeStep::Download {
                target: "Export to Excel".into(),
                var: "report".into()
            }
        );
        // not file lines: left for the browser steps
        assert!(parse("Open /orders").is_none());
        assert!(parse("Fill Name with Riley").is_none());
        assert!(parse("Set Dose to 5").is_none());
        assert!(parse("Save the text of Order as {order}").is_none());
        let e = parse("Fill \"t.docx\" and save it as {out}")
            .unwrap()
            .unwrap_err();
        assert!(e.contains("is not a file"), "{e}");
    }

    #[test]
    fn reads_file_checks() {
        assert_eq!(
            c("the file \"out/letter.docx\" contains \"Dear Alice\""),
            (
                FileCheck::Contains {
                    file: "out/letter.docx".into(),
                    text: "Dear Alice".into()
                },
                false
            )
        );
        assert_eq!(
            c("\"out/letter.docx\" does not contain {{"),
            (
                FileCheck::Contains {
                    file: "out/letter.docx".into(),
                    text: "{{".into()
                },
                true
            )
        );
        assert_eq!(
            c("the PDF {lab} has 2 pages"),
            (
                FileCheck::Pages {
                    file: "{lab}".into(),
                    n: 2
                },
                false
            )
        );
        assert_eq!(
            c("the spreadsheet {report} has twelve rows"),
            (
                FileCheck::Rows {
                    file: "{report}".into(),
                    n: 12
                },
                false
            )
        );
        assert_eq!(
            c("cell B2 in \"totals.xlsx\" is 15"),
            (
                FileCheck::Cell {
                    file: "totals.xlsx".into(),
                    sheet: None,
                    cell: "B2".into(),
                    value: "15".into()
                },
                false
            )
        );
        assert_eq!(
            c("Potassium in the PDF {lab} is \"4.1\""),
            (
                FileCheck::Value {
                    file: "{lab}".into(),
                    label: "Potassium".into(),
                    value: "4.1".into()
                },
                false
            )
        );
        assert_eq!(
            c("the spreadsheet {report} matches the Orders table"),
            (
                FileCheck::MatchesTable {
                    file: "{report}".into(),
                    target: "the Orders table".into()
                },
                false
            )
        );
        assert_eq!(
            c("\"out/letter.docx\" has nothing left to fill"),
            (FileCheck::Filled("out/letter.docx".into()), false)
        );
        assert_eq!(
            c("the workbook \"a.xlsx\" has a sheet called \"Summary\""),
            (
                FileCheck::Sheet {
                    file: "a.xlsx".into(),
                    sheet: "Summary".into()
                },
                false
            )
        );
        assert_eq!(
            c("the file \"out/x.pdf\" exists"),
            (FileCheck::Exists("out/x.pdf".into()), false)
        );
        // page checks are not file checks
        assert!(parse_check("the page shows \"Saved\"").is_none());
        assert!(parse_check("the Status field shows \"Pending\"").is_none());
        assert!(parse_check("\"Saved\" is visible").is_none());
        assert!(
            parse_check("the file \"a.pdf\" smells nice")
                .unwrap()
                .is_err()
        );
        assert!(parse_check("the form \"Sign in\" is visible").is_none());
        assert_eq!(
            c("the HL7 message {msg} is valid"),
            (FileCheck::Valid("{msg}".into()), false)
        );
        assert_eq!(
            c("the FHIR bundle \"p.json\" is not a valid FHIR resource"),
            (FileCheck::Valid("p.json".into()), true)
        );
        assert_eq!(
            c("PID-5 in the HL7 message {msg} is \"Example^Alice\""),
            (
                FileCheck::Value {
                    file: "{msg}".into(),
                    label: "PID-5".into(),
                    value: "Example^Alice".into()
                },
                false
            )
        );
        assert_eq!(
            c("the Markdown note \"out/handoff.md\" has 4 rows"),
            (
                FileCheck::Rows {
                    file: "out/handoff.md".into(),
                    n: 4
                },
                false
            )
        );
    }

    #[test]
    fn values_and_templates() {
        assert!(same_value("4.10", "4.1"));
        assert!(same_value("Example,  Alice", "example, alice"));
        assert!(!same_value("4.2", "4.1"));
        let mut vars = HashMap::new();
        vars.insert("patient.name".to_string(), "Alice".to_string());
        vars.insert("patient.unit".to_string(), "4 West".to_string());
        vars.insert("lab.unit".to_string(), "mmol/L".to_string());
        let v = template_values(&vars);
        assert_eq!(v["name"], "Alice");
        assert!(
            !v.contains_key("unit"),
            "two things have a unit: no short name"
        );
    }
}
