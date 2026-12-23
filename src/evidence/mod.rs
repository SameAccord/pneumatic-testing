//! Validation evidence for regulated software (feature `evidence`): what auditors of hospital,
//! laboratory and pharmacy systems ask for after a test run.
//!
//! - [`matrix`]: a traceability matrix from a requirements file and run results (which tests
//!   cover which requirement, their latest outcome, links to traces and screenshots), with a
//!   gate on high-risk requirements that have no passing test.
//! - [`package`]: a tamper-evident evidence package per run: the results, reports, traces,
//!   screenshots and the matrix, a `manifest.json` with the SHA-256 of every file, who ran it
//!   where, and the hash of the previous package's manifest (a hash chain), plus `verify`.
//! - [`approve`]: signed approval records (who, role, meaning, when) bound to a manifest hash.
//! - `publish` (feature `publish`): results to Azure DevOps Test Plans, Jira Xray and TestRail.
//!
//! The command line is `pneumatic-evidence`; see docs/validation-evidence.md.

pub mod approve;
pub mod matrix;
pub mod package;
#[cfg(feature = "publish")]
pub mod publish;
mod zip;

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::report::{TestResult, TestRun};

/// Version of this tool, recorded in manifests and approvals.
pub const TOOL_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Read a run file written by the test runner's `--json`: a whole [`TestRun`] object (also a
/// merged report from several shards), or a bare array of [`TestResult`] (older files). Fields
/// a file lacks (environment, requirements) are left empty.
pub fn load_run(path: &Path) -> Result<TestRun> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("reading run results {}", path.display()))?;
    let name = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "run".into());
    let mut run = parse_run(&text, &name).with_context(|| format!("in {}", path.display()))?;
    if run.timestamp.is_empty() {
        // a bare array has no start time: the file's own time is the best there is
        run.timestamp = std::fs::metadata(path)
            .and_then(|m| m.modified())
            .map(rfc3339)
            .unwrap_or_default();
    }
    Ok(run)
}

/// [`load_run`] on text already read. A bare array gets `name` and an empty timestamp.
pub fn parse_run(text: &str, name: &str) -> Result<TestRun> {
    #[derive(Deserialize)]
    struct Lenient {
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        timestamp: Option<String>,
        #[serde(default)]
        hostname: Option<String>,
        results: Vec<TestResult>,
        #[serde(default)]
        properties: Vec<(String, String)>,
        #[serde(default)]
        environment: BTreeMap<String, String>,
    }
    let text = text.trim_start_matches('\u{feff}');
    let v: serde_json::Value = serde_json::from_str(text).context("not JSON")?;
    let mut run = TestRun::new(name);
    match v {
        serde_json::Value::Array(_) => {
            run.results = serde_json::from_value(v).context("reading the array of results")?;
            run.timestamp = String::new();
            run.hostname = String::new();
        }
        serde_json::Value::Object(_) => {
            let l: Lenient = serde_json::from_value(v).context("reading the test run")?;
            run.name = l.name.unwrap_or_else(|| name.to_string());
            run.timestamp = l.timestamp.unwrap_or_default();
            run.hostname = l.hostname.unwrap_or_default();
            run.results = l.results;
            run.properties = l.properties;
            run.environment = l.environment;
        }
        _ => bail!("expected a test run object or an array of test results"),
    }
    Ok(run)
}

/// When the run started: `environment.started_at` if set, else the run's timestamp.
pub fn run_started(run: &TestRun) -> String {
    run.environment
        .get("started_at")
        .filter(|s| !s.is_empty())
        .cloned()
        .unwrap_or_else(|| run.timestamp.clone())
}

/// Test-management systems whose case IDs can sit in [`TestResult::requirements`] with a
/// prefix: `ado:1234`, `xray:PROJ-12`, `testrail:C345`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum System {
    Ado,
    Xray,
    Testrail,
}

impl System {
    pub fn prefix(self) -> &'static str {
        match self {
            System::Ado => "ado",
            System::Xray => "xray",
            System::Testrail => "testrail",
        }
    }
    pub fn parse(s: &str) -> Option<System> {
        match s.trim().to_ascii_lowercase().as_str() {
            "ado" | "azure" | "azure-devops" | "azdo" => Some(System::Ado),
            "xray" | "jira" => Some(System::Xray),
            "testrail" | "tr" => Some(System::Testrail),
            _ => None,
        }
    }
}

/// Split `ado:1234` into the system and the ID; `None` for a plain requirement ID.
pub fn external_id(id: &str) -> Option<(System, &str)> {
    let (p, rest) = id.split_once(':')?;
    let sys = match p.trim().to_ascii_lowercase().as_str() {
        "ado" => System::Ado,
        "xray" => System::Xray,
        "testrail" => System::Testrail,
        _ => return None,
    };
    Some((sys, rest.trim()))
}

/// The plain requirement IDs of a test (external case IDs left out).
pub fn requirement_ids(r: &TestResult) -> impl Iterator<Item = &str> {
    r.requirements
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty() && external_id(s).is_none())
}

/// Mask personal-data-like values with the process-wide sensitive-data scanner.
pub fn mask(s: &str) -> String {
    crate::sensitive::mask_for_report(s)
}

pub fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

pub fn unhex(s: &str) -> Result<Vec<u8>> {
    let s = s.trim();
    if !s.len().is_multiple_of(2) {
        bail!("odd number of hex digits");
    }
    (0..s.len())
        .step_by(2)
        .map(|i| {
            u8::from_str_radix(s.get(i..i + 2).unwrap_or("zz"), 16)
                .map_err(|_| anyhow::anyhow!("not hex: {s}"))
        })
        .collect()
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

/// SHA-256 and size of a file, read in blocks.
pub fn sha256_file(path: &Path) -> Result<(String, u64)> {
    let mut f = std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    let mut n = 0u64;
    loop {
        let k = f.read(&mut buf)?;
        if k == 0 {
            break;
        }
        h.update(&buf[..k]);
        n += k as u64;
    }
    Ok((hex(&h.finalize()), n))
}

/// RFC 3339 in UTC with a `Z`: `2026-12-17T09:30:00Z`.
pub fn rfc3339(t: std::time::SystemTime) -> String {
    let secs = t
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let (y, m, d, hh, mm, ss) = civil(secs);
    format!("{y:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}Z")
}

pub fn now() -> String {
    rfc3339(std::time::SystemTime::now())
}

/// (year, month, day, hour, minute, second) of a Unix time, UTC.
pub(crate) fn civil(secs: i64) -> (i64, i64, i64, i64, i64, i64) {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d, rem / 3600, rem % 3600 / 60, rem % 60)
}

/// Who is running this: the signed-in account and the machine.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Operator {
    pub user: String,
    /// Windows domain (or the machine name for a local account); empty elsewhere.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub domain: String,
    pub machine: String,
}

impl Operator {
    pub fn current() -> Self {
        let env = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
        let user = env("USERNAME")
            .or_else(|| env("USER"))
            .or_else(|| env("LOGNAME"))
            .unwrap_or_else(|| "unknown".into());
        let domain = if cfg!(windows) {
            env("USERDOMAIN").unwrap_or_default()
        } else {
            String::new()
        };
        let machine = env("COMPUTERNAME")
            .or_else(|| env("HOSTNAME"))
            .or_else(|| {
                std::fs::read_to_string("/etc/hostname")
                    .ok()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or_else(|| "unknown".into());
        Self {
            user,
            domain,
            machine,
        }
    }

    /// `DOMAIN\user` or `user`.
    pub fn account(&self) -> String {
        if self.domain.is_empty() {
            self.user.clone()
        } else {
            format!("{}\\{}", self.domain, self.user)
        }
    }
}

/// The source the tested build came from, when the folder is a git checkout.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceInfo {
    pub git_commit: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub git_branch: String,
    /// Uncommitted changes were present (the commit alone does not describe what ran).
    pub git_dirty: bool,
}

impl SourceInfo {
    /// `None` when `dir` is not in a git checkout or git is not installed.
    pub fn of(dir: &Path) -> Option<Self> {
        let git = |args: &[&str]| -> Option<String> {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(args)
                .output()
                .ok()?;
            out.status
                .success()
                .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
        };
        let commit = git(&["rev-parse", "HEAD"])?;
        let branch = git(&["rev-parse", "--abbrev-ref", "HEAD"]).unwrap_or_default();
        let dirty = git(&["status", "--porcelain", "--untracked-files=no"])
            .map(|s| !s.is_empty())
            .unwrap_or(false);
        Some(Self {
            git_commit: commit,
            git_branch: if branch == "HEAD" {
                String::new()
            } else {
                branch
            },
            git_dirty: dirty,
        })
    }
}

/// Build facts from the CI system, when running under one (Azure DevOps, GitHub Actions,
/// GitLab, Jenkins). Only identifiers and names, never tokens.
pub fn ci_info() -> BTreeMap<String, String> {
    const KEYS: &[&str] = &[
        // Azure DevOps
        "BUILD_BUILDID",
        "BUILD_BUILDNUMBER",
        "BUILD_DEFINITIONNAME",
        "BUILD_SOURCEVERSION",
        "BUILD_SOURCEBRANCH",
        "BUILD_REQUESTEDFOR",
        "SYSTEM_TEAMPROJECT",
        "SYSTEM_COLLECTIONURI",
        // GitHub Actions
        "GITHUB_REPOSITORY",
        "GITHUB_RUN_ID",
        "GITHUB_RUN_NUMBER",
        "GITHUB_RUN_ATTEMPT",
        "GITHUB_WORKFLOW",
        "GITHUB_SHA",
        "GITHUB_REF",
        "GITHUB_ACTOR",
        // GitLab
        "CI_PIPELINE_ID",
        "CI_JOB_ID",
        "CI_COMMIT_SHA",
        "CI_PROJECT_PATH",
        // Jenkins
        "BUILD_URL",
        "JOB_NAME",
        "BUILD_NUMBER",
    ];
    KEYS.iter()
        .filter_map(|k| {
            std::env::var(k)
                .ok()
                .filter(|v| !v.is_empty())
                .map(|v| (k.to_ascii_lowercase(), v))
        })
        .collect()
}

/// Rows of a CSV file (RFC 4180: quotes, doubled quotes, line breaks inside quotes, CRLF).
pub fn parse_csv(text: &str) -> Vec<Vec<String>> {
    let text = text.trim_start_matches('\u{feff}');
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    let mut any = false;
    while let Some(c) = chars.next() {
        any = true;
        if quoted {
            match c {
                '"' if chars.peek() == Some(&'"') => {
                    chars.next();
                    field.push('"');
                }
                '"' => quoted = false,
                c => field.push(c),
            }
            continue;
        }
        match c {
            '"' => quoted = true,
            ',' => row.push(std::mem::take(&mut field)),
            '\r' => {}
            '\n' => {
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
                any = false;
            }
            c => field.push(c),
        }
    }
    if any {
        row.push(field);
        rows.push(row);
    }
    rows.retain(|r| r.iter().any(|f| !f.trim().is_empty()));
    rows
}

/// One CSV field, quoted when it needs to be. A leading `=`, `+`, `-` or `@` gets a `'` so a
/// spreadsheet does not run it as a formula.
pub fn csv_field(s: &str) -> String {
    let s = if s.starts_with(['=', '+', '-', '@']) {
        format!("'{s}")
    } else {
        s.to_string()
    };
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s
    }
}

pub(crate) fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// `target` relative to the folder `from`, with `/` separators, when both are relative or
/// both absolute; otherwise `target` as given.
pub(crate) fn relative_to(from: &Path, target: &Path) -> String {
    let norm = |p: &Path| -> Vec<String> {
        let mut v: Vec<String> = Vec::new();
        for c in p.components() {
            match c {
                Component::CurDir => {}
                Component::ParentDir => {
                    if v.last().is_some_and(|l| l != "..") {
                        v.pop();
                    } else {
                        v.push("..".into());
                    }
                }
                c => v.push(c.as_os_str().to_string_lossy().into_owned()),
            }
        }
        v
    };
    if from.is_absolute() != target.is_absolute() {
        return target.to_string_lossy().replace('\\', "/");
    }
    let a = norm(from);
    let b = norm(target);
    let same = |x: &String, y: &String| {
        if cfg!(windows) {
            x.eq_ignore_ascii_case(y)
        } else {
            x == y
        }
    };
    let common = a.iter().zip(&b).take_while(|(x, y)| same(x, y)).count();
    if a[common..].iter().any(|c| c == "..") {
        return target.to_string_lossy().replace('\\', "/");
    }
    let mut parts: Vec<String> = vec!["..".to_string(); a.len() - common];
    parts.extend(b[common..].iter().cloned());
    if parts.is_empty() {
        ".".into()
    } else {
        parts.join("/")
    }
}

/// Every file under `dir`, recursively, as `/`-separated paths relative to `dir`, sorted.
pub(crate) fn walk_files(dir: &Path) -> Result<Vec<String>> {
    fn go(base: &Path, dir: &Path, out: &mut Vec<String>) -> Result<()> {
        for e in std::fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
            let e = e?;
            let ft = e.file_type()?;
            let p = e.path();
            if ft.is_dir() {
                go(base, &p, out)?;
            } else if ft.is_file() {
                let rel = p.strip_prefix(base).unwrap_or(&p);
                out.push(
                    rel.components()
                        .map(|c| c.as_os_str().to_string_lossy().into_owned())
                        .collect::<Vec<_>>()
                        .join("/"),
                );
            } else {
                // a link is not evidence, and could point at a file that changes later
                bail!("{} is a link, not a file", p.display());
            }
        }
        Ok(())
    }
    let mut v = Vec::new();
    go(dir, dir, &mut v)?;
    v.sort();
    Ok(v)
}

/// Join a `/`-separated manifest path onto a folder, refusing `..`, roots and drive letters so
/// a crafted manifest cannot point outside the package.
pub(crate) fn safe_join(dir: &Path, rel: &str) -> Result<PathBuf> {
    let mut p = dir.to_path_buf();
    for part in rel.split('/') {
        if part.is_empty()
            || part == "."
            || part == ".."
            || part.contains(['\\', ':'])
            || Path::new(part).is_absolute()
        {
            bail!("unsafe path in manifest: {rel}");
        }
        p.push(part);
    }
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::report::Outcome;

    #[test]
    fn reads_run_objects_and_bare_arrays() {
        let mut run = TestRun::new("Suite");
        run.environment.insert("browser".into(), "edge".into());
        run.add(TestResult::passed("a", 1.0).with_requirements(&["REQ-1", "ado:5"]));
        let obj = serde_json::to_string(&run).unwrap();
        let back = parse_run(&obj, "file").unwrap();
        assert_eq!(back.name, "Suite");
        assert_eq!(back.environment["browser"], "edge");
        assert_eq!(
            requirement_ids(&back.results[0]).collect::<Vec<_>>(),
            ["REQ-1"]
        );
        let arr = serde_json::to_string(&run.results).unwrap();
        let back = parse_run(&arr, "file").unwrap();
        assert_eq!(back.name, "file");
        assert!(back.environment.is_empty());
        assert_eq!(back.results[0].outcome, Outcome::Passed);
        // a minimal object, as a merge tool might write, with steps
        let back = parse_run(
            r#"{"results":[{"name":"x","classname":null,"duration_s":1.0,"outcome":"failed","message":"m","details":"","trace":null,"screenshot":null,"usage":null,"attempts":1,"steps":[{"title":"open","duration_s":0.1,"passed":true}]}]}"#,
            "f",
        )
        .unwrap();
        assert_eq!(back.results[0].outcome, Outcome::Failed);
        assert!(parse_run("42", "f").is_err());
    }

    #[test]
    fn csv_round_trip() {
        let rows = parse_csv(
            "\u{feff}id,title\r\nREQ-1,\"Shows the \"\"banner\"\"\"\r\nREQ-2,\"two\nlines\"\n\n",
        );
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[1][1], "Shows the \"banner\"");
        assert_eq!(rows[2][1], "two\nlines");
        assert_eq!(csv_field("a,b"), "\"a,b\"");
        assert_eq!(csv_field("=cmd()"), "'=cmd()");
    }

    #[test]
    fn paths() {
        assert_eq!(
            relative_to(Path::new("pkg/matrix"), Path::new("pkg/results/a.png")),
            "../results/a.png"
        );
        assert_eq!(relative_to(Path::new("."), Path::new("x/y")), "x/y");
        assert!(safe_join(Path::new("p"), "a/../../b").is_err());
        assert!(safe_join(Path::new("p"), "C:/x").is_err());
        assert!(safe_join(Path::new("p"), "/etc/passwd").is_err());
        assert!(safe_join(Path::new("p"), "a/b.txt").is_ok());
        assert_eq!(external_id("xray:PROJ-1"), Some((System::Xray, "PROJ-1")));
        assert_eq!(external_id("REQ-1"), None);
        assert_eq!(rfc3339(std::time::UNIX_EPOCH), "1970-01-01T00:00:00Z");
        assert_eq!(unhex(&hex(&[0, 255, 16])).unwrap(), vec![0, 255, 16]);
    }
}
