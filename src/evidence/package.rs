//! Tamper-evident evidence packages.
//!
//! [`create`] makes one folder per run inside an evidence folder (`evidence/0003-20261217T093000Z/`)
//! and a `.zip` of it next to it. The folder holds copies of the run results (JSON, JUnit, HTML
//! report, traces, screenshots, videos: everything in the runner's output folder), the
//! requirements file and traceability matrix when given, and `manifest.json`: the SHA-256 and
//! size of every file, who ran it on which machine, the git commit and whether the checkout had
//! uncommitted changes, CI build identifiers, the run's environment, the tool version, start and
//! end times, and the SHA-256 of the previous package's `manifest.json` (a hash chain).
//!
//! [`verify`] re-hashes a package, a zip, or every package in an evidence folder and reports
//! each file that changed, is missing or was added, each broken link in the chain (a package
//! edited, replaced or deleted), and each approval whose signature or manifest hash does not
//! match. What the chain cannot show by itself: that the newest package was deleted, or that the
//! whole folder was rebuilt from scratch. Record the head hash ([`VerifyReport::head`]) somewhere
//! else (the CI log, the test-management system, a change record) to cover that.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use super::approve::{self, Approval, TrustedKeys};
use super::matrix::{Matrix, Risk, RunInput, load_requirements};
use super::{
    Operator, SourceInfo, TOOL_VERSION, ci_info, now, run_started, safe_join, sha256_file,
    sha256_hex, walk_files,
};
use crate::report::Counts;

pub const MANIFEST: &str = "manifest.json";
pub const APPROVALS: &str = "approvals.jsonl";
pub const FORMAT: &str = "pneumatic-evidence/1";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    /// `/`-separated, relative to the package folder.
    pub path: String,
    pub sha256: String,
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviousLink {
    pub package_id: String,
    pub sequence: u64,
    /// SHA-256 of the previous package's `manifest.json` bytes.
    pub manifest_sha256: String,
    /// How many approval records the previous package had when this one was made, and the
    /// SHA-256 of those lines: approvals removed or edited later are detected (new ones added
    /// later are not an error).
    pub approvals_count: usize,
    pub approvals_sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunFacts {
    pub file: String,
    pub name: String,
    pub started_at: String,
    pub counts: Counts,
    #[serde(default)]
    pub environment: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Manifest {
    pub format: String,
    pub package_id: String,
    /// 1 for the first package in an evidence folder, then +1 each run.
    pub sequence: u64,
    pub created_at: String,
    pub tool: String,
    pub tool_version: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    pub executed_by: Operator,
    pub started_at: String,
    pub finished_at: String,
    /// Where `finished_at` came from: `environment`, `option` or `file time`.
    pub finished_at_source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<SourceInfo>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub ci: BTreeMap<String, String>,
    pub runs: Vec<RunFacts>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub traceability: Option<TraceFacts>,
    pub files: Vec<FileEntry>,
    pub previous: Option<PreviousLink>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TraceFacts {
    pub requirements: usize,
    pub passed: usize,
    pub failed: usize,
    pub not_tested: usize,
    /// Requirements at or above the gate's risk with no passing test.
    pub gate_failures: Vec<String>,
    pub gate: Option<Risk>,
}

#[derive(Debug, Clone, Default)]
pub struct PackageOptions {
    /// The runner's output folder (`test-results`): copied whole into `results/`.
    pub results_dir: Option<PathBuf>,
    /// Run JSON files. Default: `results.json` in `results_dir` if there is one.
    pub runs: Vec<PathBuf>,
    /// Other files to include (a JUnit file or report written elsewhere, a test plan, a SBOM):
    /// copied into `files/`.
    pub files: Vec<PathBuf>,
    pub requirements: Option<PathBuf>,
    /// Risk level for the matrix's gate (recorded, does not stop packaging).
    pub gate: Option<Risk>,
    /// The evidence folder holding the chain of packages.
    pub out: PathBuf,
    pub name: Option<String>,
    /// Folder whose git commit is recorded (default: the current folder).
    pub repo: Option<PathBuf>,
    /// Override the end time (RFC 3339).
    pub finished_at: Option<String>,
    pub zip: bool,
}

#[derive(Debug, Clone)]
pub struct Created {
    pub dir: PathBuf,
    pub zip: Option<PathBuf>,
    pub manifest: Manifest,
    pub manifest_sha256: String,
    pub matrix: Option<Matrix>,
    pub warnings: Vec<String>,
}

/// A package's id from its sequence and time: `0003-20261217T093000Z`.
fn package_id(seq: u64, created: &str) -> String {
    let compact: String = created.chars().filter(|c| *c != '-' && *c != ':').collect();
    format!("{seq:04}-{compact}")
}

/// Packages in an evidence folder: (folder, manifest) sorted by sequence. Unreadable manifests
/// are returned as errors in the second list.
/// A package folder, its manifest and the manifest's bytes.
type Listed = (PathBuf, Manifest, Vec<u8>);

fn list_packages(out: &Path) -> (Vec<Listed>, Vec<(PathBuf, String)>) {
    let mut ok = Vec::new();
    let mut bad = Vec::new();
    let Ok(rd) = std::fs::read_dir(out) else {
        return (ok, bad);
    };
    for e in rd.flatten() {
        let p = e.path();
        if !p.is_dir() {
            continue;
        }
        let m = p.join(MANIFEST);
        if !m.exists() {
            continue;
        }
        match std::fs::read(&m)
            .map_err(anyhow::Error::from)
            .and_then(|b| Ok((serde_json::from_slice::<Manifest>(&b)?, b)))
        {
            Ok((man, bytes)) => ok.push((p, man, bytes)),
            Err(err) => bad.push((p, format!("{err:#}"))),
        }
    }
    ok.sort_by(|a, b| a.1.sequence.cmp(&b.1.sequence).then(a.0.cmp(&b.0)));
    (ok, bad)
}

/// The first `count` lines of an approvals file (each with its `\n`) and their SHA-256.
fn approvals_prefix_hash(text: &str, count: usize) -> Option<String> {
    let mut end = 0;
    let mut n = 0;
    for (i, c) in text.char_indices() {
        if n == count {
            break;
        }
        if c == '\n' {
            n += 1;
            end = i + 1;
        }
    }
    (n == count).then(|| sha256_hex(&text.as_bytes()[..end]))
}

fn count_lines(text: &str) -> usize {
    text.matches('\n').count()
}

/// Saved sign-ins (the runner's `.auth` folder, `*.auth.json`, storage states) hold live session
/// tokens. They are no evidence, and a package cannot be cleaned afterwards.
fn is_signed_in_state(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n == ".auth"
        || n == "auth"
        || n.ends_with(".auth.json")
        || (n.ends_with(".json") && (n.contains("storage-state") || n.contains("storage_state")))
}

fn copy_tree(from: &Path, to: &Path, skip: &[PathBuf]) -> Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from).with_context(|| format!("reading {}", from.display()))? {
        let e = e?;
        let p = e.path();
        let canon = p.canonicalize().unwrap_or_else(|_| p.clone());
        if skip.iter().any(|s| canon.starts_with(s)) {
            continue;
        }
        if is_signed_in_state(&e.file_name().to_string_lossy()) {
            continue;
        }
        let ft = e.file_type()?;
        let dest = to.join(e.file_name());
        if ft.is_dir() {
            copy_tree(&p, &dest, skip)?;
        } else if ft.is_file() {
            std::fs::copy(&p, &dest)
                .with_context(|| format!("copying {} to {}", p.display(), dest.display()))?;
        }
    }
    Ok(())
}

fn file_name(p: &Path) -> Result<String> {
    Ok(p.file_name()
        .with_context(|| format!("{} has no file name", p.display()))?
        .to_string_lossy()
        .into_owned())
}

/// Make a new package at the end of the chain in `opts.out`.
pub fn create(opts: &PackageOptions) -> Result<Created> {
    let mut warnings = Vec::new();
    std::fs::create_dir_all(&opts.out)
        .with_context(|| format!("creating {}", opts.out.display()))?;
    let out_canon = opts.out.canonicalize()?;

    // the chain so far
    let (existing, unreadable) = list_packages(&opts.out);
    for (p, e) in &unreadable {
        warnings.push(format!(
            "{} has a manifest that cannot be read ({e}); it is not part of the chain",
            p.display()
        ));
    }
    let previous = match existing.last() {
        Some((dir, man, bytes)) => {
            let check = verify_dir(dir, man.package_id.as_str());
            if !check.is_empty() {
                warnings.push(format!(
                    "the previous package {} does not verify ({} problem(s)); run `pneumatic-evidence verify {}`",
                    man.package_id,
                    check.len(),
                    opts.out.display()
                ));
            }
            let approvals = std::fs::read_to_string(dir.join(APPROVALS)).unwrap_or_default();
            let count = count_lines(&approvals);
            Some(PreviousLink {
                package_id: man.package_id.clone(),
                sequence: man.sequence,
                manifest_sha256: sha256_hex(bytes),
                approvals_count: count,
                approvals_sha256: approvals_prefix_hash(&approvals, count)
                    .unwrap_or_else(|| sha256_hex(b"")),
            })
        }
        None => None,
    };
    let sequence = previous.as_ref().map(|p| p.sequence + 1).unwrap_or(1);
    let created_at = now();
    let id = package_id(sequence, &created_at);
    let dir = opts.out.join(&id);
    if dir.exists() {
        bail!("{} already exists", dir.display());
    }
    std::fs::create_dir_all(&dir)?;
    let result = fill(opts, &dir, &out_canon, &id, sequence, &created_at, previous);
    let (manifest, matrix) = match result {
        Ok(x) => x,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&dir);
            return Err(e);
        }
    };
    let bytes = serde_json::to_vec_pretty(&manifest)?;
    std::fs::write(dir.join(MANIFEST), &bytes)?;
    let manifest_sha256 = sha256_hex(&bytes);
    let zip = if opts.zip {
        let z = opts.out.join(format!("{id}.zip"));
        write_package_zip(&dir, &id, &z)?;
        Some(z)
    } else {
        None
    };
    Ok(Created {
        dir,
        zip,
        manifest,
        manifest_sha256,
        matrix,
        warnings,
    })
}

#[allow(clippy::too_many_arguments)]
fn fill(
    opts: &PackageOptions,
    dir: &Path,
    out_canon: &Path,
    id: &str,
    sequence: u64,
    created_at: &str,
    previous: Option<PreviousLink>,
) -> Result<(Manifest, Option<Matrix>)> {
    let skip = vec![out_canon.to_path_buf()];
    let mut results_canon = None;
    if let Some(rd) = &opts.results_dir {
        if !rd.is_dir() {
            bail!("results folder {} not found", rd.display());
        }
        copy_tree(rd, &dir.join("results"), &skip)?;
        results_canon = Some(rd.canonicalize()?);
    }
    // where each input file ended up inside the package
    let place = |src: &Path, sub: &str| -> Result<PathBuf> {
        let canon = src
            .canonicalize()
            .with_context(|| format!("{} not found", src.display()))?;
        if let Some(rc) = &results_canon
            && let Ok(rel) = canon.strip_prefix(rc)
        {
            return Ok(dir.join("results").join(rel));
        }
        let dest_dir = dir.join(sub);
        std::fs::create_dir_all(&dest_dir)?;
        let mut dest = dest_dir.join(file_name(src)?);
        let mut n = 2;
        while dest.exists() {
            dest = dest_dir.join(format!("{n}-{}", file_name(src)?));
            n += 1;
        }
        std::fs::copy(src, &dest)
            .with_context(|| format!("copying {} into the package", src.display()))?;
        Ok(dest)
    };
    let mut run_paths = opts.runs.clone();
    if run_paths.is_empty()
        && let Some(rd) = &opts.results_dir
        && rd.join("results.json").is_file()
    {
        run_paths.push(rd.join("results.json"));
    }
    if run_paths.is_empty() {
        bail!(
            "no run results: pass --run FILE (the runner's --json output), or put results.json in the results folder"
        );
    }
    let mut inputs = Vec::new();
    for r in &run_paths {
        let placed = place(r, "runs")?;
        inputs.push(RunInput::load(&placed)?);
    }
    for f in &opts.files {
        place(f, "files")?;
    }
    let mut matrix = None;
    let mut trace_facts = None;
    if let Some(req) = &opts.requirements {
        let placed = place(req, "requirements")?;
        let reqs = load_requirements(&placed)?;
        let mdir = dir.join("traceability");
        let m = Matrix::build(&reqs, &inputs, &mdir);
        m.write(
            &mdir,
            &format!(
                "Traceability: {}",
                opts.name.as_deref().unwrap_or(&inputs[0].run.name)
            ),
            opts.gate,
        )?;
        trace_facts = Some(TraceFacts {
            requirements: m.rows.len(),
            passed: m.count(super::matrix::Status::Passed),
            failed: m.count(super::matrix::Status::Failed),
            not_tested: m.count(super::matrix::Status::NotTested),
            gate_failures: m
                .gate(opts.gate)
                .iter()
                .map(|r| r.requirement.id.clone())
                .collect(),
            gate: opts.gate,
        });
        matrix = Some(m);
    }

    let runs: Vec<RunFacts> = inputs
        .iter()
        .map(|i| RunFacts {
            file: i
                .file
                .strip_prefix(dir)
                .unwrap_or(&i.file)
                .to_string_lossy()
                .replace('\\', "/"),
            name: i.run.name.clone(),
            started_at: run_started(&i.run),
            counts: i.run.counts(),
            environment: i
                .run
                .environment
                .iter()
                .map(|(k, v)| (k.clone(), super::mask(v)))
                .collect(),
        })
        .collect();
    let started_at = runs
        .iter()
        .map(|r| r.started_at.clone())
        .filter(|s| !s.is_empty())
        .min()
        .unwrap_or_default();
    let env_end = inputs
        .iter()
        .filter_map(|i| i.run.environment.get("finished_at").cloned())
        .max();
    let (finished_at, finished_at_source) = if let Some(f) = &opts.finished_at {
        (f.clone(), "option".to_string())
    } else if let Some(f) = env_end {
        (f, "environment".into())
    } else {
        let t = run_paths
            .iter()
            .filter_map(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok())
            .max()
            .map(super::rfc3339)
            .unwrap_or_default();
        (t, "file time of the run results".into())
    };

    let mut files = Vec::new();
    for rel in walk_files(dir)? {
        if rel == MANIFEST || rel == APPROVALS {
            continue;
        }
        let (sha256, bytes) = sha256_file(&safe_join(dir, &rel)?)?;
        files.push(FileEntry {
            path: rel,
            sha256,
            bytes,
        });
    }
    let repo = opts.repo.clone().unwrap_or_else(|| PathBuf::from("."));
    Ok((
        Manifest {
            format: FORMAT.into(),
            package_id: id.into(),
            sequence,
            created_at: created_at.into(),
            tool: "pneumatic-evidence".into(),
            tool_version: TOOL_VERSION.into(),
            name: opts.name.clone().unwrap_or_default(),
            executed_by: Operator::current(),
            started_at,
            finished_at,
            finished_at_source,
            source: SourceInfo::of(&repo),
            ci: ci_info(),
            runs,
            traceability: trace_facts,
            files,
            previous,
        },
        matrix,
    ))
}

/// (Re)write `<id>.zip` from a package folder: every file under `<id>/`.
pub fn write_package_zip(dir: &Path, id: &str, zip: &Path) -> Result<()> {
    let entries: Vec<(String, PathBuf)> = walk_files(dir)?
        .into_iter()
        .map(|rel| {
            let p = safe_join(dir, &rel)?;
            Ok((format!("{id}/{rel}"), p))
        })
        .collect::<Result<_>>()?;
    super::zip::write_zip(zip, &entries)
}

// ---------------------------------------------------------------- verify

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Info,
    Warning,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Finding {
    pub level: Level,
    /// Package id (or folder/zip name).
    pub package: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub what: String,
}

impl std::fmt::Display for Finding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let lvl = match self.level {
            Level::Info => "info",
            Level::Warning => "warning",
            Level::Error => "ERROR",
        };
        match &self.path {
            Some(p) => write!(f, "{lvl}: {}: {p}: {}", self.package, self.what),
            None => write!(f, "{lvl}: {}: {}", self.package, self.what),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct PackageCheck {
    pub package_id: String,
    pub sequence: u64,
    pub manifest_sha256: String,
    pub files: usize,
    pub approvals: Vec<approve::ApprovalCheck>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct VerifyReport {
    pub packages: Vec<PackageCheck>,
    pub findings: Vec<Finding>,
    /// The newest package and its manifest hash: keep this somewhere outside the evidence
    /// folder to detect the newest package being deleted.
    pub head: Option<(String, String)>,
}

impl VerifyReport {
    pub fn errors(&self) -> usize {
        self.findings
            .iter()
            .filter(|f| f.level == Level::Error)
            .count()
    }
    pub fn ok(&self) -> bool {
        self.errors() == 0
    }
}

#[derive(Debug, Clone, Default)]
pub struct VerifyOptions {
    pub trusted: Option<TrustedKeys>,
    /// The head hash recorded elsewhere at the last run: the newest package's manifest must
    /// have this hash, or a later package must link back to it.
    pub expect_head: Option<String>,
}

/// What a package's files are read from.
enum Source<'a> {
    Dir(&'a Path),
    Zip(&'a BTreeMap<String, Vec<u8>>, String),
}

impl Source<'_> {
    fn list(&self) -> Result<Vec<String>> {
        match self {
            Source::Dir(d) => walk_files(d),
            // what lies beside the package's folder is listed under its full name, which the
            // manifest does not have
            Source::Zip(m, prefix) => Ok(m
                .keys()
                .map(|k| k.strip_prefix(prefix.as_str()).unwrap_or(k).to_string())
                .collect()),
        }
    }
    fn hash(&self, rel: &str) -> Result<Option<(String, u64)>> {
        match self {
            Source::Dir(d) => {
                let p = safe_join(d, rel)?;
                if !p.is_file() {
                    return Ok(None);
                }
                sha256_file(&p).map(Some)
            }
            Source::Zip(m, prefix) => Ok(m
                .get(&format!("{prefix}{rel}"))
                .map(|b| (sha256_hex(b), b.len() as u64))),
        }
    }
    fn read(&self, rel: &str) -> Option<Vec<u8>> {
        match self {
            Source::Dir(d) => std::fs::read(d.join(rel)).ok(),
            Source::Zip(m, prefix) => m.get(&format!("{prefix}{rel}")).cloned(),
        }
    }
}

fn finding(level: Level, package: &str, path: Option<&str>, what: impl Into<String>) -> Finding {
    Finding {
        level,
        package: package.into(),
        path: path.map(str::to_string),
        what: what.into(),
    }
}

/// Check one package's files against its manifest; returns the problems.
fn check_files(src: &Source, man: &Manifest, label: &str) -> Vec<Finding> {
    let mut out = Vec::new();
    let mut listed = BTreeSet::new();
    for f in &man.files {
        listed.insert(f.path.clone());
        match src.hash(&f.path) {
            Err(e) => out.push(finding(
                Level::Error,
                label,
                Some(&f.path),
                format!("{e:#}"),
            )),
            Ok(None) => out.push(finding(
                Level::Error,
                label,
                Some(&f.path),
                "missing (listed in the manifest)",
            )),
            Ok(Some((h, n))) if h != f.sha256 => out.push(finding(
                Level::Error,
                label,
                Some(&f.path),
                format!(
                    "changed: SHA-256 {h} ({n} bytes), manifest says {} ({} bytes)",
                    f.sha256, f.bytes
                ),
            )),
            Ok(Some(_)) => {}
        }
    }
    match src.list() {
        Ok(all) => {
            for rel in all {
                if rel != MANIFEST && rel != APPROVALS && !listed.contains(&rel) {
                    out.push(finding(
                        Level::Error,
                        label,
                        Some(&rel),
                        "added after packaging (not in the manifest)",
                    ));
                }
            }
        }
        Err(e) => out.push(finding(Level::Error, label, None, format!("{e:#}"))),
    }
    out
}

fn verify_dir(dir: &Path, label: &str) -> Vec<Finding> {
    match std::fs::read(dir.join(MANIFEST))
        .map_err(anyhow::Error::from)
        .and_then(|b| Ok(serde_json::from_slice::<Manifest>(&b)?))
    {
        Ok(man) => check_files(&Source::Dir(dir), &man, label),
        Err(e) => vec![finding(
            Level::Error,
            label,
            Some(MANIFEST),
            format!("unreadable: {e:#}"),
        )],
    }
}

/// Verify one package (from a folder or a zip): files, approvals. Returns the manifest bytes
/// and parsed manifest when readable.
fn verify_one(
    src: &Source,
    label: &str,
    trusted: Option<&TrustedKeys>,
    report: &mut VerifyReport,
) -> Option<(Manifest, Vec<u8>, String)> {
    let Some(bytes) = src.read(MANIFEST) else {
        report.findings.push(finding(
            Level::Error,
            label,
            Some(MANIFEST),
            "missing: not an evidence package, or its manifest was deleted",
        ));
        return None;
    };
    let man: Manifest = match serde_json::from_slice(&bytes) {
        Ok(m) => m,
        Err(e) => {
            report.findings.push(finding(
                Level::Error,
                label,
                Some(MANIFEST),
                format!("cannot be read: {e}"),
            ));
            return None;
        }
    };
    if man.format != FORMAT {
        report.findings.push(finding(
            Level::Warning,
            label,
            Some(MANIFEST),
            format!("format {} (this tool reads {FORMAT})", man.format),
        ));
    }
    report.findings.extend(check_files(src, &man, label));
    let hash = sha256_hex(&bytes);
    let approvals_text = src
        .read(APPROVALS)
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default();
    let mut checks = Vec::new();
    for (i, line) in approvals_text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let where_ = format!("{APPROVALS} line {}", i + 1);
        match serde_json::from_str::<Approval>(line) {
            Ok(a) => {
                let c = approve::check(&a, &man.package_id, &hash, trusted);
                for p in &c.problems {
                    report
                        .findings
                        .push(finding(Level::Error, label, Some(&where_), p.clone()));
                }
                for w in &c.warnings {
                    report
                        .findings
                        .push(finding(Level::Warning, label, Some(&where_), w.clone()));
                }
                checks.push(c);
            }
            Err(e) => report.findings.push(finding(
                Level::Error,
                label,
                Some(&where_),
                format!("cannot be read: {e}"),
            )),
        }
    }
    report.packages.push(PackageCheck {
        package_id: man.package_id.clone(),
        sequence: man.sequence,
        manifest_sha256: hash.clone(),
        files: man.files.len(),
        approvals: checks,
    });
    Some((man, bytes, approvals_text))
}

/// Verify a package folder, a package `.zip`, or an evidence folder holding a chain of
/// packages (folders and/or zips).
pub fn verify(path: &Path, opts: &VerifyOptions) -> Result<VerifyReport> {
    let mut report = VerifyReport::default();
    let trusted = opts.trusted.as_ref();
    if path.is_file() {
        let label = file_name(path)?;
        let entries = super::zip::read_zip(path)?;
        let prefix = zip_prefix(&entries)?;
        let src = Source::Zip(&entries, prefix);
        if let Some((man, bytes, _)) = verify_one(&src, &label, trusted, &mut report) {
            report.head = Some((man.package_id, sha256_hex(&bytes)));
        }
        report.findings.push(finding(
            Level::Info,
            &label,
            None,
            "one package checked on its own: the chain to earlier packages was not checked",
        ));
        check_head(&mut report, opts);
        return Ok(report);
    }
    if path.join(MANIFEST).is_file() {
        let label = file_name(path).unwrap_or_else(|_| path.display().to_string());
        if let Some((man, bytes, _)) = verify_one(&Source::Dir(path), &label, trusted, &mut report)
        {
            report.head = Some((man.package_id, sha256_hex(&bytes)));
        }
        report.findings.push(finding(
            Level::Info,
            &label,
            None,
            "one package checked on its own: verify the evidence folder to check the chain",
        ));
        check_head(&mut report, opts);
        return Ok(report);
    }
    if !path.is_dir() {
        bail!("{} not found", path.display());
    }
    // a chain: package folders, and zips (checked against their folder, or alone if the
    // folder is gone)
    struct Item {
        label: String,
        man: Manifest,
        bytes: Vec<u8>,
        approvals: String,
    }
    let mut items: Vec<Item> = Vec::new();
    let mut folder_ids = BTreeSet::new();
    let mut entries: Vec<PathBuf> = std::fs::read_dir(path)?
        .flatten()
        .map(|e| e.path())
        .collect();
    entries.sort();
    for p in entries.iter().filter(|p| p.is_dir()) {
        if !p.join(MANIFEST).exists() {
            continue;
        }
        let label = file_name(p)?;
        folder_ids.insert(label.clone());
        if let Some((man, bytes, approvals)) =
            verify_one(&Source::Dir(p), &label, trusted, &mut report)
        {
            if man.package_id != label {
                report.findings.push(finding(
                    Level::Error,
                    &label,
                    None,
                    format!("folder name differs from its package id {}", man.package_id),
                ));
            }
            items.push(Item {
                label,
                man,
                bytes,
                approvals,
            });
        }
    }
    for z in entries.iter().filter(|p| {
        p.is_file()
            && p.extension()
                .is_some_and(|e| e.to_string_lossy().eq_ignore_ascii_case("zip"))
    }) {
        let label = file_name(z)?;
        let stem = label.trim_end_matches(".zip").to_string();
        let zentries = match super::zip::read_zip(z) {
            Ok(e) => e,
            Err(e) => {
                report
                    .findings
                    .push(finding(Level::Error, &label, None, format!("{e:#}")));
                continue;
            }
        };
        let prefix = match zip_prefix(&zentries) {
            Ok(p) => p,
            Err(e) => {
                report
                    .findings
                    .push(finding(Level::Error, &label, None, format!("{e:#}")));
                continue;
            }
        };
        let src = Source::Zip(&zentries, prefix);
        if folder_ids.contains(&stem) {
            // compare with the folder: same manifest, files as listed
            let folder = items.iter().find(|i| i.label == stem);
            let zman = src.read(MANIFEST);
            match (folder, zman) {
                (Some(f), Some(zb)) if zb == f.bytes => {
                    let mut tmp = VerifyReport::default();
                    if let Some((_, _, zappr)) = verify_one(&src, &label, trusted, &mut tmp) {
                        report
                            .findings
                            .extend(tmp.findings.into_iter().filter(|x| x.level != Level::Info));
                        if zappr != f.approvals {
                            report.findings.push(finding(
                                Level::Warning,
                                &label,
                                Some(APPROVALS),
                                "differs from the folder's approvals (rebuild the zip with `approve` or re-zip the folder)",
                            ));
                        }
                    }
                }
                (Some(_), Some(_)) => report.findings.push(finding(
                    Level::Error,
                    &label,
                    Some(MANIFEST),
                    "differs from the manifest in the package folder",
                )),
                (Some(_), None) => report.findings.push(finding(
                    Level::Error,
                    &label,
                    Some(MANIFEST),
                    "missing from the zip",
                )),
                (None, _) => {} // folder manifest unreadable: already reported
            }
        } else if let Some((man, bytes, approvals)) = verify_one(&src, &label, trusted, &mut report)
        {
            report.findings.push(finding(
                Level::Info,
                &label,
                None,
                "checked from the zip (no package folder)",
            ));
            items.push(Item {
                label,
                man,
                bytes,
                approvals,
            });
        }
    }
    if items.is_empty() {
        bail!("no evidence packages in {}", path.display());
    }
    items.sort_by_key(|a| a.man.sequence);
    // the chain
    let first = &items[0];
    if first.man.sequence != 1 || first.man.previous.is_some() {
        report.findings.push(finding(
            Level::Error,
            &first.label,
            None,
            format!(
                "the chain starts at sequence {}: earlier package(s) are missing",
                first.man.sequence
            ),
        ));
    }
    for w in items.windows(2) {
        let (a, b) = (&w[0], &w[1]);
        if a.man.sequence == b.man.sequence {
            report.findings.push(finding(
                Level::Error,
                &b.label,
                None,
                format!("same sequence {} as {}", b.man.sequence, a.label),
            ));
            continue;
        }
        if b.man.sequence != a.man.sequence + 1 {
            report.findings.push(finding(
                Level::Error,
                &b.label,
                None,
                format!(
                    "sequence {} follows {}: {} package(s) missing from the chain",
                    b.man.sequence,
                    a.man.sequence,
                    b.man.sequence - a.man.sequence - 1
                ),
            ));
            continue;
        }
        let Some(prev) = &b.man.previous else {
            report.findings.push(finding(
                Level::Error,
                &b.label,
                None,
                "has no link to the previous package",
            ));
            continue;
        };
        let actual = sha256_hex(&a.bytes);
        if prev.package_id != a.man.package_id {
            report.findings.push(finding(
                Level::Error,
                &b.label,
                None,
                format!(
                    "links to package {} but the previous package is {}",
                    prev.package_id, a.man.package_id
                ),
            ));
        }
        if prev.manifest_sha256 != actual {
            report.findings.push(finding(
                Level::Error,
                &a.label,
                Some(MANIFEST),
                format!(
                    "edited or replaced after the next package was made: SHA-256 {actual}, package {} recorded {}",
                    b.label, prev.manifest_sha256
                ),
            ));
        }
        match approvals_prefix_hash(&a.approvals, prev.approvals_count) {
            Some(h) if h == prev.approvals_sha256 => {}
            _ => report.findings.push(finding(
                Level::Error,
                &a.label,
                Some(APPROVALS),
                format!(
                    "the {} approval record(s) present when package {} was made were removed or edited",
                    prev.approvals_count, b.label
                ),
            )),
        }
    }
    let last = items.last().expect("not empty");
    report.head = Some((last.man.package_id.clone(), sha256_hex(&last.bytes)));
    if let Some(expect) = &opts.expect_head {
        let e = expect.trim().to_ascii_lowercase();
        let known = items.iter().any(|i| sha256_hex(&i.bytes) == e);
        if !known {
            report.findings.push(finding(
                Level::Error,
                &last.label,
                None,
                format!(
                    "no package has the expected head hash {e}: the package it names was deleted or changed"
                ),
            ));
        }
    }
    Ok(report)
}

fn check_head(report: &mut VerifyReport, opts: &VerifyOptions) {
    if let (Some(expect), Some((id, h))) = (&opts.expect_head, &report.head)
        && !expect.trim().eq_ignore_ascii_case(h)
    {
        let id = id.clone();
        report.findings.push(finding(
            Level::Error,
            &id,
            Some(MANIFEST),
            format!("SHA-256 {h}, expected {}", expect.trim()),
        ));
    }
}

/// The `<id>/` folder at the top of a package zip.
fn zip_prefix(entries: &BTreeMap<String, Vec<u8>>) -> Result<String> {
    let m = entries
        .keys()
        .filter(|k| k.ends_with(&format!("/{MANIFEST}")) && k.matches('/').count() == 1)
        .collect::<Vec<_>>();
    match m.as_slice() {
        [one] => Ok(one.trim_end_matches(MANIFEST).to_string()),
        [] if entries.contains_key(MANIFEST) => Ok(String::new()),
        [] => bail!("no {MANIFEST} in the zip"),
        _ => bail!("more than one package in the zip"),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::report::{TestResult, TestRun};

    pub(crate) fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "pneumatic-evidence-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    pub(crate) fn sample_results(dir: &Path) -> PathBuf {
        let rd = dir.join("test-results");
        std::fs::create_dir_all(rd.join("traces/banner")).unwrap();
        std::fs::write(rd.join("traces/banner/index.html"), "<html>trace</html>").unwrap();
        std::fs::write(rd.join("traces/banner/shot.png"), [1u8, 2, 3]).unwrap();
        let mut run = TestRun::new("Smoke");
        run.environment.insert("browser".into(), "chrome".into());
        run.environment
            .insert("started_at".into(), "2026-12-17T09:00:00Z".into());
        run.add(
            TestResult::passed("banner", 1.0)
                .with_requirements(&["REQ-1"])
                .with_trace("traces/banner/index.html"),
        );
        run.add(TestResult::failed("print", 1.0, "boom").with_requirements(&["REQ-2"]));
        std::fs::write(
            rd.join("results.json"),
            serde_json::to_string(&run).unwrap(),
        )
        .unwrap();
        std::fs::write(rd.join("junit.xml"), run.junit_xml()).unwrap();
        std::fs::write(rd.join("report.html"), run.html()).unwrap();
        let req = dir.join("requirements.csv");
        std::fs::write(
            &req,
            "id,title,risk\nREQ-1,Banner,high\nREQ-2,Print,high\nREQ-3,Untested,low\n",
        )
        .unwrap();
        rd
    }

    pub(crate) fn opts(dir: &Path, rd: &Path) -> PackageOptions {
        PackageOptions {
            results_dir: Some(rd.to_path_buf()),
            requirements: Some(dir.join("requirements.csv")),
            gate: Some(Risk::High),
            out: dir.join("evidence"),
            zip: true,
            ..Default::default()
        }
    }

    #[test]
    fn saved_sign_ins_are_not_packaged() {
        let dir = scratch("signins");
        let rd = sample_results(&dir);
        std::fs::create_dir_all(rd.join(".auth")).unwrap();
        for f in [".auth/nurse.json", "nurse.auth.json", "storage-state.json"] {
            std::fs::write(rd.join(f), r#"{"cookies":[]}"#).unwrap();
        }
        let p = create(&opts(&dir, &rd)).unwrap();
        let paths: Vec<&str> = p.manifest.files.iter().map(|f| f.path.as_str()).collect();
        assert!(paths.contains(&"results/results.json"));
        assert!(
            !paths
                .iter()
                .any(|p| p.contains("auth") || p.contains("storage")),
            "{paths:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_beside_the_package_in_its_zip_is_listed() {
        let m = BTreeMap::from([
            ("pkg/manifest.json".to_string(), vec![]),
            ("extra.exe".to_string(), vec![]),
        ]);
        let listed = Source::Zip(&m, "pkg/".into()).list().unwrap();
        assert_eq!(listed, ["extra.exe", "manifest.json"]);
    }

    #[test]
    fn package_chain_and_tampering() {
        let dir = scratch("chain");
        let rd = sample_results(&dir);
        let o = opts(&dir, &rd);
        let p1 = create(&o).unwrap();
        assert!(p1.warnings.is_empty(), "{:?}", p1.warnings);
        assert_eq!(p1.manifest.sequence, 1);
        assert!(p1.manifest.previous.is_none());
        let paths: Vec<&str> = p1.manifest.files.iter().map(|f| f.path.as_str()).collect();
        for want in [
            "results/results.json",
            "results/junit.xml",
            "results/report.html",
            "results/traces/banner/index.html",
            "results/traces/banner/shot.png",
            "requirements/requirements.csv",
            "traceability/traceability.html",
            "traceability/traceability.csv",
            "traceability/traceability.json",
        ] {
            assert!(paths.contains(&want), "{want} missing from {paths:?}");
        }
        assert_eq!(p1.manifest.runs[0].file, "results/results.json");
        assert_eq!(p1.manifest.started_at, "2026-12-17T09:00:00Z");
        assert_eq!(
            p1.manifest.traceability.as_ref().unwrap().gate_failures,
            ["REQ-2"]
        );
        // the matrix links into the copied results
        let html = std::fs::read_to_string(p1.dir.join("traceability/traceability.html")).unwrap();
        assert!(
            html.contains("href=\"../results/traces/banner/index.html\""),
            "{html}"
        );

        let p2 = create(&o).unwrap();
        assert_eq!(p2.manifest.sequence, 2);
        let link = p2.manifest.previous.as_ref().unwrap();
        assert_eq!(link.manifest_sha256, p1.manifest_sha256);

        let ev = dir.join("evidence");
        let r = verify(&ev, &VerifyOptions::default()).unwrap();
        assert!(r.ok(), "{:#?}", r.findings);
        assert_eq!(r.packages.len(), 2); // the zips are compared with their folders
        assert_eq!(r.head.as_ref().unwrap().1, p2.manifest_sha256);
        let r = verify(
            &ev,
            &VerifyOptions {
                expect_head: Some(p2.manifest_sha256.clone()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(r.ok());
        // single package and zip on their own
        assert!(verify(&p1.dir, &VerifyOptions::default()).unwrap().ok());
        assert!(
            verify(p1.zip.as_ref().unwrap(), &VerifyOptions::default())
                .unwrap()
                .ok()
        );

        // edit a screenshot, delete a trace, add a file
        std::fs::write(p1.dir.join("results/traces/banner/shot.png"), [9u8]).unwrap();
        std::fs::remove_file(p1.dir.join("results/report.html")).unwrap();
        std::fs::write(p1.dir.join("results/extra.txt"), "x").unwrap();
        let r = verify(&ev, &VerifyOptions::default()).unwrap();
        let errs: Vec<String> = r.findings.iter().map(|f| f.to_string()).collect();
        assert!(
            errs.iter()
                .any(|e| e.contains("results/traces/banner/shot.png: changed")),
            "{errs:#?}"
        );
        assert!(
            errs.iter()
                .any(|e| e.contains("results/report.html: missing"))
        );
        assert!(errs.iter().any(|e| e.contains("results/extra.txt: added")));
        // the zip still holds the original: it verifies
        assert!(!errs.iter().any(|e| e.contains(".zip")), "{errs:#?}");

        // rewrite package 1's manifest to match the edits: the chain catches it
        let mut man: Manifest =
            serde_json::from_slice(&std::fs::read(p1.dir.join(MANIFEST)).unwrap()).unwrap();
        man.files.retain(|f| f.path != "results/report.html");
        for f in &mut man.files {
            if f.path == "results/traces/banner/shot.png" {
                f.sha256 = sha256_hex(&[9u8]);
                f.bytes = 1;
            }
        }
        std::fs::remove_file(p1.dir.join("results/extra.txt")).unwrap();
        std::fs::write(
            p1.dir.join(MANIFEST),
            serde_json::to_vec_pretty(&man).unwrap(),
        )
        .unwrap();
        let r = verify(&ev, &VerifyOptions::default()).unwrap();
        let errs: Vec<String> = r.findings.iter().map(|f| f.to_string()).collect();
        assert!(
            errs.iter()
                .any(|e| e.contains("edited or replaced after the next package")),
            "{errs:#?}"
        );
        assert!(
            errs.iter()
                .any(|e| e.contains("differs from the manifest in the package folder"))
        );

        // delete package 1 (folder and zip): the chain starts at 2
        std::fs::remove_dir_all(&p1.dir).unwrap();
        std::fs::remove_file(p1.zip.as_ref().unwrap()).unwrap();
        let r = verify(&ev, &VerifyOptions::default()).unwrap();
        assert!(
            r.findings
                .iter()
                .any(|f| f.what.contains("earlier package(s) are missing")),
            "{:#?}",
            r.findings
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn gap_in_the_middle_and_zip_only_packages() {
        let dir = scratch("gap");
        let rd = sample_results(&dir);
        let o = opts(&dir, &rd);
        let _p1 = create(&o).unwrap();
        let p2 = create(&o).unwrap();
        let p3 = create(&o).unwrap();
        // package 1 kept only as a zip: still part of the chain
        std::fs::remove_dir_all(&_p1.dir).unwrap();
        let ev = dir.join("evidence");
        let r = verify(&ev, &VerifyOptions::default()).unwrap();
        assert!(r.ok(), "{:#?}", r.findings);
        std::fs::remove_dir_all(&p2.dir).unwrap();
        std::fs::remove_file(p2.zip.as_ref().unwrap()).unwrap();
        let r = verify(&ev, &VerifyOptions::default()).unwrap();
        assert!(
            r.findings
                .iter()
                .any(|f| f.what.contains("1 package(s) missing")),
            "{:#?}",
            r.findings
        );
        // a deleted newest package is only caught with the recorded head
        let head = p3.manifest_sha256.clone();
        std::fs::remove_dir_all(&p3.dir).unwrap();
        std::fs::remove_file(p3.zip.as_ref().unwrap()).unwrap();
        let r = verify(
            &ev,
            &VerifyOptions {
                expect_head: Some(head),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            r.findings
                .iter()
                .any(|f| f.what.contains("expected head hash"))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn needs_run_results_and_cleans_up() {
        let dir = scratch("norun");
        std::fs::create_dir_all(dir.join("empty")).unwrap();
        let o = PackageOptions {
            results_dir: Some(dir.join("empty")),
            out: dir.join("evidence"),
            ..Default::default()
        };
        assert!(create(&o).is_err());
        assert_eq!(std::fs::read_dir(dir.join("evidence")).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
