//! Reading `.pn` files into tests, recipes and data sets.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use regex::Regex;

use super::step::{self, Step, strip_filler, tidy, unquote};
use super::target::Target;
use crate::data::Row;

/// Where a line came from.
#[derive(Debug, Clone)]
pub struct Source {
    pub file: Arc<PathBuf>,
    pub line: usize,
    /// the line as written, trimmed
    pub text: String,
}

impl Source {
    pub fn at(&self) -> String {
        format!("{}:{}", self.file.display(), self.line)
    }
}

/// A step line, understood.
#[derive(Debug, Clone)]
pub struct Line {
    pub src: Source,
    pub kind: LineKind,
}

#[derive(Debug, Clone)]
pub enum LineKind {
    /// a call of `recipes[index]` with its words filled in
    Recipe {
        index: usize,
        args: Vec<String>,
    },
    Step(Step),
}

/// `Recipe: Log in as {role}`: steps written once, used by name.
#[derive(Debug, Clone)]
pub struct Recipe {
    pub pattern: String,
    pub params: Vec<String>,
    pub src: Source,
    pub body: Vec<Line>,
    re: Regex,
    /// how many words of the name are not slots (more is more specific)
    literal_words: usize,
}

/// `Data patients: patients.csv`.
#[derive(Debug, Clone)]
pub struct DataSet {
    pub name: String,
    pub path: PathBuf,
    pub rows: Arc<Vec<Row>>,
    pub src: Source,
}

/// One `Test:`.
#[derive(Debug, Clone)]
pub struct TestCase {
    pub title: String,
    pub tags: Vec<String>,
    pub covers: Vec<String>,
    pub skip: Option<String>,
    /// `For each patient in patients`: one test per row
    pub for_each: Option<(String, String)>,
    pub body: Vec<Line>,
    pub src: Source,
}

/// One `.pn` file.
#[derive(Debug, Clone, Default)]
pub struct ScriptFile {
    pub path: PathBuf,
    pub suite: Option<String>,
    /// `Site: http://127.0.0.1:8098`, used when the run has no `--base-url`
    pub site: Option<String>,
    pub before_each: Vec<Line>,
    pub tests: Vec<TestCase>,
    /// false for files loaded only for their recipes and data
    pub run_tests: bool,
}

/// Every file of a run, with the recipes and data sets they share.
#[derive(Debug, Clone, Default)]
pub struct Library {
    pub files: Vec<ScriptFile>,
    pub recipes: Vec<Recipe>,
    pub data: Vec<DataSet>,
}

/// Problems found while reading, each with its file and line.
#[derive(Debug, Clone, Default)]
pub struct Problems(pub Vec<String>);

impl std::fmt::Display for Problems {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (i, p) in self.0.iter().enumerate() {
            if i > 0 {
                writeln!(f)?;
            }
            write!(f, "{p}")?;
        }
        Ok(())
    }
}

impl std::error::Error for Problems {}

static HEADER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(suite|feature|site|address|base address|base url|test|scenario|test case|recipe|tags|covers|skip|before each test|before every test)\s*:\s*(.*)$").unwrap()
});
static DATA: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^data(?: set)?\s+([^:]+?)\s*:\s*(.*)$").unwrap());
static FOR_EACH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^for (?:each|every) ([\w ]+?) in (?:the )?(.+?)(?: set| list| data)?:?$")
        .unwrap()
});
static SLOT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{([^{}]+)\}").unwrap());

/// Raw lines of a block before they are understood (recipes may be defined after use).
#[derive(Default)]
struct RawFile {
    file: ScriptFile,
    before_each: Vec<Source>,
    tests: Vec<(TestCase, Vec<Source>)>,
    recipes: Vec<(Source, Vec<Source>)>,
}

enum Block {
    Top,
    Before,
    Test(usize),
    Recipe(usize),
}

fn read_file(
    path: &Path,
    run_tests: bool,
    problems: &mut Vec<String>,
    data: &mut Vec<(String, PathBuf, Source)>,
) -> RawFile {
    let file = Arc::new(path.to_path_buf());
    let mut raw = RawFile {
        file: ScriptFile {
            path: path.to_path_buf(),
            suite: None,
            site: None,
            before_each: Vec::new(),
            tests: Vec::new(),
            run_tests,
        },
        ..Default::default()
    };
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) => {
            problems.push(format!("{}: cannot read it: {e}", path.display()));
            return raw;
        }
    };
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let mut block = Block::Top;
    for (i, line) in text.lines().enumerate() {
        let t = tidy(line);
        if t.is_empty() || t.starts_with('#') || t.starts_with("//") {
            continue;
        }
        let src = Source {
            file: file.clone(),
            line: i + 1,
            text: t.clone(),
        };
        if let Some(c) = DATA.captures(&t) {
            let name = unquote(c[1].trim());
            let value = c[2].trim();
            if value.is_empty() {
                problems.push(format!(
                    "{}: say which file holds the data set {name}",
                    src.at()
                ));
            } else {
                let p = path.parent().unwrap_or(Path::new(".")).join(unquote(value));
                data.push((name, p, src.clone()));
            }
            continue;
        }
        if let Some(c) = HEADER.captures(&t) {
            let key = c[1].to_ascii_lowercase();
            let value = c[2].trim().to_string();
            match key.as_str() {
                "suite" | "feature" => raw.file.suite = Some(unquote(&value)),
                "site" | "address" | "base address" | "base url" => {
                    raw.file.site = Some(unquote(&value))
                }
                "test" | "scenario" | "test case" => {
                    let (title, tags) = split_tags(&value);
                    if title.is_empty() {
                        problems.push(format!("{}: the test has no name", src.at()));
                    }
                    raw.tests.push((
                        TestCase {
                            title,
                            tags,
                            covers: Vec::new(),
                            skip: None,
                            for_each: None,
                            body: Vec::new(),
                            src: src.clone(),
                        },
                        Vec::new(),
                    ));
                    block = Block::Test(raw.tests.len() - 1);
                }
                "recipe" => {
                    if value.is_empty() {
                        problems.push(format!("{}: the recipe has no name", src.at()));
                    }
                    raw.recipes.push((
                        Source {
                            text: value,
                            ..src.clone()
                        },
                        Vec::new(),
                    ));
                    block = Block::Recipe(raw.recipes.len() - 1);
                }
                "before each test" | "before every test" => {
                    block = Block::Before;
                    if !value.is_empty() {
                        raw.before_each.push(Source {
                            text: value,
                            ..src.clone()
                        });
                    }
                }
                "tags" | "covers" | "skip" => match block {
                    Block::Test(n) => {
                        let tc = &mut raw.tests[n].0;
                        match key.as_str() {
                            "tags" => {
                                for t in value
                                    .split([',', ' '])
                                    .map(|t| t.trim().trim_start_matches('@'))
                                {
                                    if !t.is_empty() && !tc.tags.iter().any(|x| x == t) {
                                        tc.tags.push(t.to_string());
                                    }
                                }
                            }
                            "covers" => {
                                for r in value.split(',').map(str::trim).filter(|r| !r.is_empty()) {
                                    tc.covers.push(r.to_string());
                                }
                            }
                            _ => {
                                tc.skip = Some(if value.is_empty() {
                                    "skipped in the script".into()
                                } else {
                                    value
                                })
                            }
                        }
                    }
                    _ => problems.push(format!(
                        "{}: \"{}:\" belongs under a Test:",
                        src.at(),
                        &c[1]
                    )),
                },
                _ => {}
            }
            continue;
        }
        match block {
            Block::Top => problems.push(format!(
                "{}: \"{t}\" is not inside a Test: or a Recipe: (start one with a line like \"Test: Search finds an order\")",
                src.at()
            )),
            Block::Before => raw.before_each.push(src),
            Block::Recipe(n) => raw.recipes[n].1.push(src),
            Block::Test(n) => {
                let (tc, lines) = &mut raw.tests[n];
                if lines.is_empty()
                    && tc.for_each.is_none()
                    && let Some(c) = FOR_EACH.captures(&strip_filler(&t))
                {
                    tc.for_each = Some((step::thing_var(&c[1]), unquote(&c[2])));
                    continue;
                }
                lines.push(src);
            }
        }
    }
    raw
}

/// `Search finds one order @smoke @regression` -> the title and the tags.
fn split_tags(s: &str) -> (String, Vec<String>) {
    let mut title = Vec::new();
    let mut tags = Vec::new();
    for w in s.split_whitespace() {
        match w.strip_prefix('@') {
            Some(t) if !t.is_empty() => tags.push(t.to_string()),
            _ => title.push(w),
        }
    }
    (title.join(" "), tags)
}

/// A recipe's name as a pattern: words match any case and spacing, `{slot}`s take any words.
fn recipe_regex(pattern: &str) -> Result<(Regex, Vec<String>, usize), String> {
    let p = strip_filler(pattern);
    let mut re = String::from("(?i)^");
    let mut params = Vec::new();
    let mut last = 0;
    let mut literal = String::new();
    for m in SLOT.captures_iter(&p) {
        let whole = m.get(0).unwrap();
        literal.push_str(&p[last..whole.start()]);
        re.push_str(&literal_re(&p[last..whole.start()]));
        re.push_str("(.+?)");
        let name = m[1].trim().to_ascii_lowercase();
        if params.contains(&name) {
            return Err(format!("{{{name}}} is used twice in the name"));
        }
        params.push(name);
        last = whole.end();
    }
    literal.push_str(&p[last..]);
    re.push_str(&literal_re(&p[last..]));
    re.push('$');
    let words = literal.split_whitespace().count();
    if words == 0 {
        return Err("the name needs at least one word besides its {slots}".into());
    }
    Ok((Regex::new(&re).map_err(|e| e.to_string())?, params, words))
}

fn literal_re(s: &str) -> String {
    // quotes around a slot are optional in the call: `Log in as "nurse"` and `Log in as nurse`
    let mut out = String::new();
    for (i, w) in s.split(' ').enumerate() {
        if i > 0 {
            out.push_str(r"\s+");
        }
        let w = w.trim_matches('"');
        out.push_str(&regex::escape(w));
    }
    out.replace(r"\s+\s+", r"\s+")
}

impl Recipe {
    /// The words a line fills the slots with, when it calls this recipe.
    pub fn matches(&self, line: &str) -> Option<Vec<String>> {
        let c = self.re.captures(line)?;
        Some(
            (1..c.len())
                .map(|i| unquote(c.get(i).map_or("", |m| m.as_str())))
                .collect(),
        )
    }
}

/// Understand a step line: a recipe call (the most specific recipe wins) or a built-in step.
fn classify(src: &Source, recipes: &[Recipe]) -> Result<LineKind, String> {
    let text = strip_filler(&src.text);
    let mut hits: Vec<(usize, Vec<String>)> = recipes
        .iter()
        .enumerate()
        .filter_map(|(i, r)| r.matches(&text).map(|a| (i, a)))
        .collect();
    if !hits.is_empty() {
        hits.sort_by_key(|(i, _)| std::cmp::Reverse(recipes[*i].literal_words));
        let best = recipes[hits[0].0].literal_words;
        let tied: Vec<&(usize, Vec<String>)> = hits
            .iter()
            .filter(|(i, _)| recipes[*i].literal_words == best)
            .collect();
        if tied.len() > 1 {
            let names: Vec<String> = tied
                .iter()
                .map(|(i, _)| format!("\"{}\" ({})", recipes[*i].pattern, recipes[*i].src.at()))
                .collect();
            return Err(format!(
                "\"{}\" matches more than one recipe: {}",
                src.text,
                names.join(", ")
            ));
        }
        let (index, args) = hits.swap_remove(0);
        return Ok(LineKind::Recipe { index, args });
    }
    let step = step::parse_step(&text).map_err(|e| {
        match step::did_you_mean(&text, recipes.iter().map(|r| r.pattern.as_str())) {
            Some(r) if !e.contains("Did you mean") => {
                format!("{e}. Did you mean the recipe \"{r}\"?")
            }
            _ => e,
        }
    })?;
    // every element the step names has to read as one
    for t in step.targets() {
        Target::parse(t)?;
    }
    Ok(LineKind::Step(step))
}

fn understand(lines: &[Source], recipes: &[Recipe], problems: &mut Vec<String>) -> Vec<Line> {
    let mut out = Vec::new();
    for src in lines {
        match classify(src, recipes) {
            Ok(kind) => out.push(Line {
                src: src.clone(),
                kind,
            }),
            Err(e) => problems.push(format!("{}: {e}", src.at())),
        }
    }
    out
}

/// The `.pn` files under a path: the file itself, or every `.pn` file below a folder (sorted).
pub fn script_files(path: &Path) -> std::io::Result<Vec<PathBuf>> {
    if path.is_file() {
        return Ok(vec![path.to_path_buf()]);
    }
    let mut out = Vec::new();
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for e in std::fs::read_dir(&dir)? {
            let p = e?.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("pn")) {
                out.push(p);
            }
        }
    }
    out.sort();
    Ok(out)
}

impl Library {
    /// Read scripts. A folder means every `.pn` file below it. For a single file, the other
    /// `.pn` files in its folder are read too, for their recipes and data sets only, so a test
    /// file can be run on its own and still use the shared recipes.
    pub fn load(paths: &[PathBuf]) -> Result<Library, Problems> {
        let mut problems = Vec::new();
        let mut want: Vec<(PathBuf, bool)> = Vec::new();
        let mut seen = HashSet::new();
        for p in paths {
            if !p.exists() {
                problems.push(format!("{}: no such file or folder", p.display()));
                continue;
            }
            match script_files(p) {
                Ok(files) => {
                    if files.is_empty() {
                        problems.push(format!("{}: no .pn files in it", p.display()));
                    }
                    for f in files {
                        let key = f.canonicalize().unwrap_or(f.clone());
                        if seen.insert(key) {
                            want.push((f, true));
                        }
                    }
                }
                Err(e) => problems.push(format!("{}: {e}", p.display())),
            }
            if p.is_file()
                && let Some(dir) = p.parent()
                && let Ok(siblings) = script_files(if dir.as_os_str().is_empty() {
                    Path::new(".")
                } else {
                    dir
                })
            {
                for f in siblings {
                    let key = f.canonicalize().unwrap_or(f.clone());
                    if seen.insert(key) {
                        want.push((f, false));
                    }
                }
            }
        }
        let mut data_decls = Vec::new();
        let raws: Vec<RawFile> = want
            .iter()
            .map(|(p, run)| read_file(p, *run, &mut problems, &mut data_decls))
            .collect();
        Self::build(raws, data_decls, problems)
    }

    /// Read one script from text (tests and tools); `name` stands for its file name.
    pub fn from_text(name: &str, text: &str) -> Result<Library, Problems> {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("pneumatic-script-{}-{n}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join(name);
        std::fs::write(&path, text).map_err(|e| Problems(vec![e.to_string()]))?;
        let mut problems = Vec::new();
        let mut data_decls = Vec::new();
        let raw = read_file(&path, true, &mut problems, &mut data_decls);
        let r = Self::build(vec![raw], data_decls, problems);
        let _ = std::fs::remove_dir_all(&dir);
        r
    }

    fn build(
        raws: Vec<RawFile>,
        data_decls: Vec<(String, PathBuf, Source)>,
        mut problems: Vec<String>,
    ) -> Result<Library, Problems> {
        let mut lib = Library::default();
        // data sets
        for (name, path, src) in data_decls {
            if let Some(other) = lib.data.iter().find(|d| d.name.eq_ignore_ascii_case(&name)) {
                if other.path != path {
                    problems.push(format!(
                        "{}: the data set {name} is already {} ({})",
                        src.at(),
                        other.path.display(),
                        other.src.at()
                    ));
                }
                continue;
            }
            let ext = path
                .extension()
                .map(|e| e.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            let rows = match ext.as_str() {
                "json" => crate::data::json(&path),
                "xlsx" | "xlsm" => crate::data::xlsx(&path),
                _ => crate::data::csv(&path),
            };
            match rows {
                Ok(rows) => lib.data.push(DataSet {
                    name,
                    path,
                    rows: Arc::new(rows),
                    src,
                }),
                Err(e) => problems.push(format!("{}: data set {name}: {e:#}", src.at())),
            }
        }
        // recipe names first, so lines can call recipes defined anywhere
        let mut bodies = Vec::new();
        for raw in &raws {
            for (src, body) in &raw.recipes {
                match recipe_regex(&src.text) {
                    Ok((re, params, literal_words)) => {
                        if let Some(dup) = lib
                            .recipes
                            .iter()
                            .find(|r| r.re.as_str().eq_ignore_ascii_case(re.as_str()))
                        {
                            problems.push(format!(
                                "{}: the recipe \"{}\" is already written at {}",
                                src.at(),
                                src.text,
                                dup.src.at()
                            ));
                            continue;
                        }
                        lib.recipes.push(Recipe {
                            pattern: src.text.clone(),
                            params,
                            src: src.clone(),
                            body: Vec::new(),
                            re,
                            literal_words,
                        });
                        bodies.push(body.clone());
                    }
                    Err(e) => problems.push(format!("{}: recipe \"{}\": {e}", src.at(), src.text)),
                }
            }
        }
        for (i, body) in bodies.iter().enumerate() {
            if body.is_empty() {
                problems.push(format!(
                    "{}: the recipe \"{}\" has no steps",
                    lib.recipes[i].src.at(),
                    lib.recipes[i].pattern
                ));
            }
            let lines = understand(body, &lib.recipes, &mut problems);
            // a recipe's own {slots} and the names its steps set are the only ones it can use
            let recipe = &lib.recipes[i];
            check_slots(&lines, &recipe.params, &mut problems, true);
            lib.recipes[i].body = lines;
        }
        // a recipe that calls itself, directly or not
        for i in 0..lib.recipes.len() {
            if calls(&lib.recipes, i, i, &mut HashSet::new()) {
                problems.push(format!(
                    "{}: the recipe \"{}\" uses itself, so it would never end",
                    lib.recipes[i].src.at(),
                    lib.recipes[i].pattern
                ));
            }
        }
        // tests
        let mut names = HashSet::new();
        for raw in raws {
            let mut file = raw.file;
            file.before_each = understand(&raw.before_each, &lib.recipes, &mut problems);
            for (mut tc, lines) in raw.tests {
                if lines.is_empty() {
                    problems.push(format!(
                        "{}: the test \"{}\" has no steps",
                        tc.src.at(),
                        tc.title
                    ));
                }
                tc.body = understand(&lines, &lib.recipes, &mut problems);
                if let Some((_, set)) = &tc.for_each
                    && !lib.data.iter().any(|d| d.name.eq_ignore_ascii_case(set))
                {
                    problems.push(format!(
                        "{}: \"For each ... in {set}\": no data set called {set} (add a line like \"Data {set}: {set}.csv\")",
                        tc.src.at()
                    ));
                }
                for l in &tc.body {
                    if let LineKind::Step(Step::Use { set, .. }) = &l.kind
                        && !set.contains('{')
                        && !lib.data.iter().any(|d| d.name.eq_ignore_ascii_case(set))
                    {
                        problems.push(format!(
                            "{}: no data set called {set} (add a line like \"Data {set}: {set}.csv\")",
                            l.src.at()
                        ));
                    }
                }
                if file.run_tests {
                    let full = test_name(&file, &tc.title);
                    if !names.insert(full.to_ascii_lowercase()) {
                        problems.push(format!(
                            "{}: there is already a test called \"{full}\"",
                            tc.src.at()
                        ));
                    }
                }
                file.tests.push(tc);
            }
            lib.files.push(file);
        }
        if problems.is_empty() {
            Ok(lib)
        } else {
            Err(Problems(problems))
        }
    }

    /// Whether a test has a line that needs a browser (anything but file lines, data, names
    /// and notes), its file's `Before each test:` lines and the recipes it calls included.
    pub fn needs_browser(&self, file: usize, test: usize) -> bool {
        let f = &self.files[file];
        let t = &f.tests[test];
        let mut seen = Vec::new();
        f.before_each
            .iter()
            .chain(&t.body)
            .any(|l| self.line_needs_browser(l, &mut seen))
    }

    fn line_needs_browser(&self, l: &Line, seen: &mut Vec<usize>) -> bool {
        use super::step::{Check, Remember};
        match &l.kind {
            LineKind::Recipe { index, .. } => {
                if seen.contains(index) {
                    return false;
                }
                seen.push(*index);
                self.recipes[*index]
                    .body
                    .iter()
                    .any(|x| self.line_needs_browser(x, seen))
            }
            LineKind::Step(s) => match s {
                Step::Office(o) => super::office::step_needs_browser(o),
                Step::Check {
                    check: Check::File(c),
                    ..
                } => super::office::check_needs_browser(c),
                Step::Use { .. }
                | Step::Note(_)
                | Step::WaitSeconds(_)
                | Step::Remember {
                    what: Remember::Value(_) | Remember::Unique(_),
                    ..
                } => false,
                _ => true,
            },
        }
    }

    pub fn data_set(&self, name: &str) -> Option<&DataSet> {
        self.data.iter().find(|d| d.name.eq_ignore_ascii_case(name))
    }
}

/// The name a test runs under: `Suite: Title`, or the file's name when it has no `Suite:`.
pub fn test_name(file: &ScriptFile, title: &str) -> String {
    let suite = file.suite.clone().unwrap_or_else(|| {
        file.path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default()
    });
    if suite.is_empty() {
        title.to_string()
    } else {
        format!("{suite}: {title}")
    }
}

fn calls(recipes: &[Recipe], from: usize, target: usize, seen: &mut HashSet<usize>) -> bool {
    if !seen.insert(from) {
        return false;
    }
    recipes[from].body.iter().any(|l| match &l.kind {
        LineKind::Recipe { index, .. } => *index == target || calls(recipes, *index, target, seen),
        _ => false,
    })
}

/// In a recipe, `{name}` must be one of its slots, or set earlier in it (by Remember, Use or
/// a test's data). Unknown names are reported at load time instead of half-way through a run.
fn check_slots(lines: &[Line], params: &[String], problems: &mut Vec<String>, recipe: bool) {
    if !recipe {
        return;
    }
    let mut known: Vec<String> = params.to_vec();
    for l in lines {
        // the name a line sets is not a use of it ("Remember ... as {order}")
        if let LineKind::Step(Step::Remember { var, .. }) | LineKind::Step(Step::Use { var, .. }) =
            &l.kind
        {
            known.push(var.to_ascii_lowercase());
        }
        if let LineKind::Step(Step::Office(o)) = &l.kind
            && let Some(v) = o.sets()
        {
            known.push(v.to_ascii_lowercase());
        }
        for c in SLOT.captures_iter(&l.src.text) {
            let name = c[1].trim().to_ascii_lowercase();
            let base = name.split('.').next().unwrap_or("").trim().to_string();
            if !known.contains(&name)
                && !known.contains(&base)
                && !super::run::is_builtin_var(&name)
            {
                problems.push(format!(
                    "{}: {{{}}} is not one of this recipe's slots ({})",
                    l.src.at(),
                    &c[1],
                    if params.is_empty() {
                        "it has none".to_string()
                    } else {
                        params
                            .iter()
                            .map(|p| format!("{{{p}}}"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    }
                ));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
# A comment
Suite: Ward desk
Site: http://127.0.0.1:8098

Recipe: Log in as {role}
  Go to /ward/
  Type "test.{role}" into User name
  Select "{role}" from Role
  Click Sign in

Recipe: Add {medication}, {dose} {unit}
  Go to the Meds tab
  Type "{medication}" into Medication

Test: A new order is pending @smoke
  Covers: REQ-12, ado:1234
  Log in as nurse.
  Add Tylenol, 500 milligrams.
  Check the row with "Tylenol" shows "Pending"
"#;

    #[test]
    fn reads_a_file() {
        let lib = Library::from_text("ward.pn", SAMPLE).unwrap();
        assert_eq!(lib.recipes.len(), 2);
        let f = &lib.files[0];
        assert_eq!(f.suite.as_deref(), Some("Ward desk"));
        assert_eq!(f.site.as_deref(), Some("http://127.0.0.1:8098"));
        let t = &f.tests[0];
        assert_eq!(t.title, "A new order is pending");
        assert_eq!(t.tags, vec!["smoke"]);
        assert_eq!(t.covers, vec!["REQ-12", "ado:1234"]);
        assert_eq!(test_name(f, &t.title), "Ward desk: A new order is pending");
        match &t.body[0].kind {
            LineKind::Recipe { index, args } => {
                assert_eq!(lib.recipes[*index].pattern, "Log in as {role}");
                assert_eq!(args, &vec!["nurse".to_string()]);
            }
            other => panic!("{other:?}"),
        }
        match &t.body[1].kind {
            LineKind::Recipe { index, args } => {
                assert_eq!(*index, 1);
                assert_eq!(
                    args,
                    &vec!["Tylenol".to_string(), "500".into(), "milligrams".into()]
                );
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(t.body[2].kind, LineKind::Step(Step::Check { .. })));
    }

    #[test]
    fn reports_every_problem_with_its_line() {
        let text = "Click Save\nTest: one\n  Clik Save\n  Log in as nurse\nRecipe: Log in as {role}\n  Type {user} into User\nTest: one\n  Go to /\n";
        let err = Library::from_text("bad.pn", text).unwrap_err().to_string();
        assert!(
            err.contains("bad.pn:1: \"Click Save\" is not inside a Test:"),
            "{err}"
        );
        assert!(
            err.contains("bad.pn:3: I don't know how to \"Clik Save\". Did you mean \"Click"),
            "{err}"
        );
        assert!(
            err.contains("bad.pn:6: {user} is not one of this recipe's slots ({role})"),
            "{err}"
        );
        assert!(
            err.contains("bad.pn:7: there is already a test called \"bad: one\""),
            "{err}"
        );
        assert!(
            !err.contains("bad.pn:4"),
            "a recipe written later in the file still counts: {err}"
        );
    }

    #[test]
    fn more_specific_recipe_wins_and_loops_are_refused() {
        let text = "Recipe: Open patient {name}\n  Click {name}\nRecipe: Open patient {name} on {unit}\n  Click {name}\nTest: t\n  Open patient Smith, John on Oncology\nRecipe: Loop\n  Loop again\nRecipe: Loop again\n  Loop\n";
        let err = Library::from_text("r.pn", text).unwrap_err().to_string();
        assert!(err.contains("uses itself"), "{err}");
        let text = "Recipe: Open patient {name}\n  Click {name}\nRecipe: Open patient {name} on {unit}\n  Click {name}\nTest: t\n  Open patient Smith, John on Oncology\n";
        let lib = Library::from_text("r.pn", text).unwrap();
        match &lib.files[0].tests[0].body[0].kind {
            LineKind::Recipe { index, args } => {
                assert_eq!(*index, 1);
                assert_eq!(args, &vec!["Smith, John".to_string(), "Oncology".into()]);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn for_each_needs_a_data_set() {
        let err = Library::from_text(
            "d.pn",
            "Test: each\n  For each patient in oncology\n  Click {patient.name}\n",
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("no data set called oncology"), "{err}");
    }

    fn dir(name: &str) -> PathBuf {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let d = std::env::temp_dir().join(format!("pn-parse-{}-{name}-{n}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn headers_and_test_settings() {
        let text = "\u{feff}// a comment too\nSuite: Desk\nSite: \"http://127.0.0.1:8098\"\nBefore each test:\n  Go to /ward/\nTest: one @a\n  Tags: b, @c\n  Skip: waiting for WARD-9\n  Click Save\nScenario: two\n  Skip:\n  Click Save\n";
        let lib = Library::from_text("h.pn", text).unwrap_or_else(|e| panic!("{e}"));
        let f = &lib.files[0];
        assert_eq!(f.site.as_deref(), Some("http://127.0.0.1:8098"));
        assert_eq!(f.before_each.len(), 1);
        assert_eq!(f.tests[0].tags, vec!["a", "b", "c"]);
        assert_eq!(f.tests[0].skip.as_deref(), Some("waiting for WARD-9"));
        assert_eq!(f.tests[1].skip.as_deref(), Some("skipped in the script"));
        assert_eq!(f.tests[0].body.len(), 1);
    }

    #[test]
    fn problems_with_blocks() {
        let text = "Tags: smoke\nTest:\nTest: empty\nRecipe: Do nothing\nRecipe: {x}\n  Click {x}\nTest: uses\n  Use a patient from nowhere\n";
        let err = Library::from_text("p.pn", text).unwrap_err().to_string();
        assert!(
            err.contains("p.pn:1: \"Tags:\" belongs under a Test:"),
            "{err}"
        );
        assert!(err.contains("p.pn:2: the test has no name"), "{err}");
        assert!(err.contains("the test \"empty\" has no steps"), "{err}");
        assert!(
            err.contains("the recipe \"Do nothing\" has no steps"),
            "{err}"
        );
        assert!(
            err.contains("needs at least one word besides its {slots}"),
            "{err}"
        );
        assert!(err.contains("p.pn:8: no data set called nowhere"), "{err}");
    }

    #[test]
    fn recipe_ties_and_repeats_are_refused() {
        let text = "Recipe: Open {a}\n  Click {a}\nRecipe: {b} chart\n  Click {b}\nRecipe: Open {name} now\n  Click {name}\nRecipe: open {a} NOW\n  Click {a}\nTest: t\n  Open chart\n";
        let err = Library::from_text("r.pn", text).unwrap_err().to_string();
        assert!(
            err.contains("\"Open chart\" matches more than one recipe"),
            "{err}"
        );
        assert!(err.contains("is already written at"), "{err}");
        let err = Library::from_text("r.pn", "Recipe: Log in as {role} {role}\n  Click {role}\n")
            .unwrap_err()
            .to_string();
        assert!(err.contains("{role} is used twice"), "{err}");
    }

    #[test]
    fn recipes_call_recipes_with_quoted_words() {
        let text = "Recipe: Log in as \"{role}\"\n  Type {role} into User\nRecipe: Start as {who}\n  Log in as {who}\n  Go to /ward/\nTest: t\n  Start as \"head nurse\"\n  Log in as doctor\n";
        let lib = Library::from_text("q.pn", text).unwrap_or_else(|e| panic!("{e}"));
        let body = &lib.files[0].tests[0].body;
        match (&body[0].kind, &body[1].kind) {
            (LineKind::Recipe { index: a, args: x }, LineKind::Recipe { index: b, args: y }) => {
                assert_eq!(
                    (*a, x.as_slice()),
                    (1, ["head nurse".to_string()].as_slice())
                );
                assert_eq!((*b, y.as_slice()), (0, ["doctor".to_string()].as_slice()));
            }
            other => panic!("{other:?}"),
        }
        match &lib.recipes[1].body[0].kind {
            LineKind::Recipe { index, args } => {
                assert_eq!((*index, args[0].as_str()), (0, "{who}"))
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn data_sets_from_csv_and_json() {
        let d = dir("data");
        std::fs::write(d.join("p.csv"), "name,unit\n\"Smith, John\",Oncology\n").unwrap();
        std::fs::write(d.join("o.json"), r#"[{"order":"ORD-1","qty":2}]"#).unwrap();
        std::fs::write(d.join("bad.csv"), "name,unit\nonly-one\n").unwrap();
        std::fs::write(
            d.join("a.pn"),
            "Data patients: p.csv\nData set orders: \"o.json\"\nTest: t\n  For each order in orders\n  Click {order.order}\n",
        )
        .unwrap();
        let lib = Library::load(&[d.join("a.pn")]).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            lib.data_set("PATIENTS").unwrap().rows[0]
                .get("name")
                .unwrap(),
            "Smith, John"
        );
        assert_eq!(
            lib.data_set("orders").unwrap().rows[0].get("qty").unwrap(),
            "2"
        );
        assert_eq!(
            lib.files[0].tests[0].for_each,
            Some(("order".into(), "orders".into()))
        );

        std::fs::write(
            d.join("b.pn"),
            "Data broken: bad.csv\nData gone: missing.csv\nData x:\n",
        )
        .unwrap();
        let err = Library::load(&[d.join("b.pn")]).unwrap_err().to_string();
        assert!(
            err.contains("data set broken:") && err.contains("row 2 has 1 value(s)"),
            "{err}"
        );
        assert!(err.contains("data set gone:"), "{err}");
        assert!(err.contains("say which file holds the data set x"), "{err}");

        std::fs::write(d.join("c.pn"), "Data patients: o.json\n").unwrap();
        let err = Library::load(std::slice::from_ref(&d))
            .unwrap_err()
            .to_string();
        assert!(err.contains("the data set patients is already"), "{err}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn finding_files() {
        let d = dir("files");
        std::fs::create_dir_all(d.join("sub")).unwrap();
        std::fs::write(d.join("b.pn"), "Test: b\n  Click B\n").unwrap();
        std::fs::write(d.join("sub/a.PN"), "Test: a\n  Click A\n").unwrap();
        std::fs::write(d.join("notes.txt"), "Test: no\n").unwrap();
        let files = script_files(&d).unwrap();
        assert_eq!(files.len(), 2);
        let lib = Library::load(&[d.clone(), d.join("b.pn")]).unwrap();
        assert_eq!(lib.files.len(), 2, "a file named twice is read once");
        let err = Library::load(&[d.join("missing")]).unwrap_err().to_string();
        assert!(err.contains("no such file or folder"), "{err}");
        let empty = dir("empty");
        let err = Library::load(std::slice::from_ref(&empty))
            .unwrap_err()
            .to_string();
        assert!(err.contains("no .pn files in it"), "{err}");
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_dir_all(&empty);
    }

    #[test]
    fn targets_are_checked_when_read() {
        let err = Library::from_text("t.pn", "Test: t\n  Click the \"\" button\n")
            .unwrap_err()
            .to_string();
        assert!(err.contains("t.pn:2:"), "{err}");
        assert!(err.contains("does not say which element"), "{err}");
    }
}
