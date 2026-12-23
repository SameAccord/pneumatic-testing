//! Merge the results of a run split over machines (`--shard 1/4` ... `--shard 4/4`) into one
//! report, like Playwright's `merge-reports`.
//!
//! Each shard runs with `--json DIR/results.json`; collect the shards' output folders (CI
//! artifacts) in one place and run `pneumatic-merge-reports`:
//!
//! ```text
//! pneumatic-merge-reports all-shards/ --html merged/report.html --junit merged/junit.xml --json merged/results.json --copy-assets
//! ```
//!
//! Trace and screenshot links are rewritten so they still work from the merged report;
//! `--copy-assets` copies them next to it so the merged folder can be published alone.

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use pneumatic::report::{TestResult, TestRun};

/// The property the runner writes into `--json`: where the report folder is, relative to the
/// JSON file's folder (trace and screenshot links are relative to the report folder).
pub const REPORT_DIR_PROPERTY: &str = "report_dir";

/// One input file, read.
#[derive(Debug, Clone)]
pub struct Loaded {
    pub path: PathBuf,
    pub run: TestRun,
    /// the folder its links are relative to
    pub base: PathBuf,
}

/// Read a results file: a run object, or (older files) a bare list of results.
pub fn read(path: &Path) -> Result<Loaded> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let v: serde_json::Value =
        serde_json::from_str(&text).with_context(|| format!("{} is not JSON", path.display()))?;
    let run: TestRun = if v.is_array() {
        let results: Vec<TestResult> = serde_json::from_value(v)
            .with_context(|| format!("{}: not a list of test results", path.display()))?;
        let mut r = TestRun::new(
            path.file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("results"),
        );
        r.results = results;
        r
    } else {
        serde_json::from_value(v)
            .with_context(|| format!("{}: not a pneumatic_test results file", path.display()))?
    };
    let dir = path.parent().unwrap_or(Path::new(".")).to_path_buf();
    let base = run
        .properties
        .iter()
        .find(|(k, _)| k == REPORT_DIR_PROPERTY)
        .map(|(_, v)| dir.join(v))
        .unwrap_or(dir);
    Ok(Loaded {
        path: path.to_path_buf(),
        run,
        base,
    })
}

/// Files to merge: each argument is a results file, or a folder searched (recursively) for
/// `*.json` files that are results files. Other JSON files in a folder are skipped.
pub fn collect(inputs: &[PathBuf]) -> Result<Vec<Loaded>> {
    let mut out = Vec::new();
    for i in inputs {
        if i.is_dir() {
            let mut files = Vec::new();
            walk(i, &mut files)?;
            files.sort();
            for f in files {
                if let Ok(l) = read(&f) {
                    out.push(l);
                }
            }
        } else {
            out.push(read(i)?);
        }
    }
    if out.is_empty() {
        bail!("no results files found (run each shard with --json PATH)");
    }
    Ok(out)
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    for e in std::fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let p = e?.path();
        if p.is_dir() {
            // trace folders hold trace.json, which is not a results file; skip them quickly
            if p.join("trace.json").is_file() {
                continue;
            }
            walk(&p, out)?;
        } else if p.extension().is_some_and(|x| x == "json") {
            out.push(p);
        }
    }
    Ok(())
}

/// Options for [`merge`].
#[derive(Debug, Clone, Default)]
pub struct MergeOptions {
    pub name: Option<String>,
    /// the merged report's folder: links are rewritten relative to it
    pub report_dir: PathBuf,
    /// copy traces and screenshots under `report_dir/assets/<n>/`
    pub copy_assets: bool,
}

/// Merge runs into one. The same test in two inputs (a shard run twice) keeps the later file's
/// result and says so in a note.
pub fn merge(inputs: Vec<Loaded>, o: &MergeOptions) -> Result<TestRun> {
    let name = o
        .name
        .clone()
        .or_else(|| inputs.first().map(|l| l.run.name.clone()))
        .unwrap_or_else(|| "merged".into());
    let mut run = TestRun::new(&name);
    if let Some(ts) = inputs.iter().map(|l| l.run.timestamp.clone()).min() {
        run.timestamp = ts;
    }
    let hosts: BTreeSet<&str> = inputs.iter().map(|l| l.run.hostname.as_str()).collect();
    run.hostname = hosts.into_iter().collect::<Vec<_>>().join(", ");
    let mut props: Vec<(String, String)> = Vec::new();
    for (n, l) in inputs.iter().enumerate() {
        for (k, v) in &l.run.properties {
            if k == REPORT_DIR_PROPERTY {
                continue;
            }
            if !props.iter().any(|(a, b)| a == k && b == v) {
                props.push((k.clone(), v.clone()));
            }
        }
        for r in &l.run.results {
            let mut r = r.clone();
            r.trace = r
                .trace
                .as_deref()
                .map(|t| relink(t, &l.base, o, n))
                .transpose()?;
            r.screenshot = r
                .screenshot
                .as_deref()
                .map(|t| relink(t, &l.base, o, n))
                .transpose()?;
            if let Some(i) = run.results.iter().position(|x| x.name == r.name) {
                r.notes.push(format!(
                    "merged: also in an earlier file; this result is from {}",
                    l.path.display()
                ));
                run.results[i] = r;
            } else {
                run.results.push(r);
            }
        }
    }
    props.push(("merged_from".into(), inputs.len().to_string()));
    run.properties = props;
    Ok(run)
}

/// Rewrite one link (relative to `base`) so it works from the merged report.
fn relink(link: &str, base: &Path, o: &MergeOptions, n: usize) -> Result<String> {
    if link.contains("://") {
        return Ok(link.to_string());
    }
    let src = base.join(link);
    if o.copy_assets {
        // a trace link is `.../index.html` of a folder: copy the whole folder
        let (from, file) = if src.file_name().is_some_and(|f| f == "index.html") {
            let dir = src.parent().ok_or_else(|| anyhow!("bad link {link}"))?;
            (dir.to_path_buf(), Some("index.html"))
        } else {
            (src.clone(), None)
        };
        let leaf = from
            .file_name()
            .ok_or_else(|| anyhow!("bad link {link}"))?
            .to_os_string();
        let rel_dest = Path::new("assets").join(n.to_string()).join(&leaf);
        let dest = o.report_dir.join(&rel_dest);
        if from.is_dir() {
            copy_dir(&from, &dest)?;
        } else if from.is_file() {
            if let Some(p) = dest.parent() {
                std::fs::create_dir_all(p)?;
            }
            std::fs::copy(&from, &dest).with_context(|| format!("copying {}", from.display()))?;
        }
        let rel = match file {
            Some(f) => rel_dest.join(f),
            None => rel_dest,
        };
        return Ok(slashes(&rel));
    }
    Ok(slashes(&relative_to(
        &absolute(&src),
        &absolute(&o.report_dir),
    )))
}

fn copy_dir(from: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        let (s, d) = (e.path(), to.join(e.file_name()));
        if s.is_dir() {
            copy_dir(&s, &d)?;
        } else {
            std::fs::copy(&s, &d).with_context(|| format!("copying {}", s.display()))?;
        }
    }
    Ok(())
}

/// `p` made absolute against the current folder, with `.` and `..` folded (no disk access).
pub fn absolute(p: &Path) -> PathBuf {
    let p = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(p)
    };
    // drop `.` and fold `..` without touching the disk (the files may not exist yet)
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            c => out.push(c),
        }
    }
    out
}

/// `target` relative to the folder `from` (both absolute and normalized).
pub fn relative_to(target: &Path, from: &Path) -> PathBuf {
    let t: Vec<Component> = target.components().collect();
    let f: Vec<Component> = from.components().collect();
    let same = |a: &Component, b: &Component| {
        a.as_os_str()
            .to_string_lossy()
            .eq_ignore_ascii_case(&b.as_os_str().to_string_lossy())
    };
    let common = t.iter().zip(&f).take_while(|(a, b)| same(a, b)).count();
    if common == 0 {
        return target.to_path_buf(); // another drive: keep it absolute
    }
    let mut out = PathBuf::new();
    for _ in common..f.len() {
        out.push("..");
    }
    for c in &t[common..] {
        out.push(c.as_os_str());
    }
    out
}

fn slashes(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

#[cfg(test)]
mod tests {
    use super::*;
    use pneumatic::report::TestResult;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pneumatic-merge-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn shard(dir: &Path, n: u32, tests: &[(&str, bool)]) -> PathBuf {
        let out = dir.join(format!("shard-{n}"));
        let mut run = TestRun::new("suite");
        for (name, ok) in tests {
            let r = if *ok {
                TestResult::passed(name, 1.0)
            } else {
                let tdir = out.join("traces").join(name);
                std::fs::create_dir_all(&tdir).unwrap();
                std::fs::write(tdir.join("index.html"), "trace").unwrap();
                std::fs::write(tdir.join("trace.json"), "{}").unwrap();
                TestResult::failed(name, 1.0, "boom")
                    .with_trace(&format!("traces/{name}/index.html"))
            };
            run.add(r);
        }
        run.property(REPORT_DIR_PROPERTY, ".");
        std::fs::create_dir_all(&out).unwrap();
        let p = out.join("results.json");
        std::fs::write(&p, serde_json::to_string(&run).unwrap()).unwrap();
        p
    }

    #[test]
    fn merges_shards_and_rewrites_links() {
        let d = tmp("links");
        shard(&d, 1, &[("a", true), ("b", false)]);
        shard(&d, 2, &[("c", true)]);
        std::fs::write(d.join("other.json"), "{\"x\":1}").unwrap(); // not a results file
        let inputs = collect(std::slice::from_ref(&d)).unwrap();
        assert_eq!(inputs.len(), 2);
        let out = d.join("merged");
        let run = merge(
            inputs,
            &MergeOptions {
                report_dir: out.clone(),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(run.results.len(), 3);
        let b = run.results.iter().find(|r| r.name == "b").unwrap();
        assert_eq!(b.trace.as_deref(), Some("../shard-1/traces/b/index.html"));
        assert!(
            run.properties
                .iter()
                .any(|(k, v)| k == "merged_from" && v == "2")
        );
        assert!(!run.properties.iter().any(|(k, _)| k == REPORT_DIR_PROPERTY));
    }

    #[test]
    fn copies_assets_and_reads_old_arrays() {
        let d = tmp("copy");
        shard(&d, 1, &[("b", false)]);
        let old = d.join("old.json");
        std::fs::write(
            &old,
            serde_json::to_string(&vec![TestResult::passed("b", 2.0)]).unwrap(),
        )
        .unwrap();
        let mut inputs = collect(&[d.join("shard-1")]).unwrap();
        inputs.push(read(&old).unwrap());
        let out = d.join("merged");
        let run = merge(
            inputs,
            &MergeOptions {
                report_dir: out.clone(),
                copy_assets: true,
                ..Default::default()
            },
        )
        .unwrap();
        // the same test twice: the later file wins, with a note
        assert_eq!(run.results.len(), 1);
        assert!(run.results[0].notes[0].starts_with("merged:"));
        let d2 = tmp("copy2");
        shard(&d2, 1, &[("x", false)]);
        let run = merge(
            collect(std::slice::from_ref(&d2)).unwrap(),
            &MergeOptions {
                report_dir: d2.join("m"),
                copy_assets: true,
                ..Default::default()
            },
        )
        .unwrap();
        let link = run.results[0].trace.clone().unwrap();
        assert_eq!(link, "assets/0/x/index.html");
        assert!(d2.join("m").join(&link).is_file());
    }

    #[test]
    fn relative_paths() {
        let r = relative_to(Path::new("/a/b/c/x.html"), Path::new("/a/d"));
        assert_eq!(slashes(&r), "../b/c/x.html");
    }
}
