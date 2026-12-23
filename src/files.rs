//! Change files as a test step (a config switch, a feature flag, an import file) and put every
//! one of them back afterwards.
//!
//! A [`FileSandbox`] copies each file away before the first change to it and restores it on
//! [`FileSandbox::restore`] (the runner does that when the test ends, pass or fail). A file
//! that did not exist is removed again, and folders it had to create are removed when empty.
//!
//! ```no_run
//! # fn demo() -> anyhow::Result<()> {
//! use pneumatic::files::{FileSandbox, expect_file};
//!
//! let mut files = FileSandbox::new(".pneumatic/file-backups/demo")?;
//! files.replace("C:/inetpub/app/appsettings.json", r#""AutoLogoffMinutes": 15"#,
//!                                                 r#""AutoLogoffMinutes": 1"#)?;
//! files.write("C:/qa/import/patients.csv", "MRN,Name\nT0001,Test Patient\n")?;
//! expect_file("C:/inetpub/app/appsettings.json").to_contain(r#""AutoLogoffMinutes": 1"#)?;
//! // ... drive the application ...
//! files.restore()?; // or let the runner do it
//! # Ok(()) }
//! ```
//!
//! Crash safety: the backups and a `manifest.json` that lists them are written before the
//! change, in the sandbox's own folder. If the run dies before restoring, [`restore_leftovers`]
//! (the runner calls it at the start of the next run) puts the files back from there.
//!
//! Writes go to a temporary file in the same folder that then replaces the target, so a
//! service that watches the file never reads half of it. Text is read and written as UTF-8; a
//! UTF-8 byte-order mark at the start of a file is kept.
//!
//! Messages never quote a file's content, only its path and, for a failed check, a masked
//! form of the expected text (see [`crate::sensitive`]).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};

const MANIFEST: &str = "manifest.json";
const BOM: &str = "\u{feff}";

/// What a file was before the sandbox first touched it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Entry {
    path: PathBuf,
    /// the copy in the backup folder; `None`: the file did not exist
    backup: Option<PathBuf>,
    /// folders created to hold it, deepest last
    #[serde(default)]
    created_dirs: Vec<PathBuf>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Manifest {
    /// the process that owns it (a leftover is one whose owner is gone)
    pid: u32,
    entries: Vec<Entry>,
    /// temporary copies to delete
    #[serde(default)]
    temps: Vec<PathBuf>,
}

/// Tracks changed files and puts them back. See the module docs.
#[derive(Debug)]
pub struct FileSandbox {
    dir: PathBuf,
    manifest: Manifest,
    restored: bool,
}

impl FileSandbox {
    /// A sandbox whose backups go in `dir` (created; it should be empty or new).
    pub fn new(dir: impl AsRef<Path>) -> Result<Self> {
        let dir = dir.as_ref().to_path_buf();
        std::fs::create_dir_all(&dir)
            .with_context(|| format!("creating the backup folder {}", dir.display()))?;
        let dir = std::fs::canonicalize(&dir).unwrap_or(dir);
        // the backups are unmasked copies of config files: if the run dies and leaves them
        // here, git must not pick them up
        std::fs::write(dir.join(".gitignore"), "*\n")
            .with_context(|| format!("writing to the backup folder {}", dir.display()))?;
        Ok(Self {
            dir,
            manifest: Manifest {
                pid: std::process::id(),
                ..Default::default()
            },
            restored: false,
        })
    }

    /// The backup folder.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Files changed so far (each once, in the order first touched).
    pub fn changed(&self) -> Vec<PathBuf> {
        self.manifest
            .entries
            .iter()
            .map(|e| e.path.clone())
            .collect()
    }

    /// Back a file up before changing it (done for you by every change below). Safe to call
    /// again: only the first call copies.
    pub fn track(&mut self, path: impl AsRef<Path>) -> Result<PathBuf> {
        let path = absolute(path.as_ref())?;
        if self.manifest.entries.iter().any(|e| e.path == path) {
            return Ok(path);
        }
        if path.starts_with(&self.dir) {
            bail!("{} is inside the backup folder", path.display());
        }
        let entry = if path.is_file() {
            let n = self.manifest.entries.len() + 1;
            let name = path
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "file".into());
            let backup = self.dir.join(format!("{n:03}-{name}"));
            std::fs::copy(&path, &backup)
                .with_context(|| format!("backing up {}", path.display()))?;
            Entry {
                path: path.clone(),
                backup: Some(backup),
                created_dirs: Vec::new(),
            }
        } else if path.exists() {
            bail!("{} is not a file", path.display());
        } else {
            Entry {
                path: path.clone(),
                backup: None,
                created_dirs: Vec::new(),
            }
        };
        self.manifest.entries.push(entry);
        self.restored = false;
        self.save()?;
        Ok(path)
    }

    /// Read a file as text.
    pub fn read(&self, path: impl AsRef<Path>) -> Result<String> {
        read_text(path.as_ref())
    }

    /// Replace a file's content (creating it, and its folder, if needed).
    pub fn write(&mut self, path: impl AsRef<Path>, content: &str) -> Result<()> {
        let path = self.track(path)?;
        self.make_parent(&path)?;
        write_atomic(&path, content.as_bytes())
    }

    /// Add text at the end of a file (created if missing).
    pub fn append(&mut self, path: impl AsRef<Path>, text: &str) -> Result<()> {
        let path = self.track(path)?;
        let mut s = if path.is_file() {
            read_raw(&path)?
        } else {
            String::new()
        };
        s.push_str(text);
        self.make_parent(&path)?;
        write_atomic(&path, s.as_bytes())
    }

    /// Replace every `from` with `to`. Fails, changing nothing, when `from` is not there.
    /// Returns how many were replaced.
    pub fn replace(&mut self, path: impl AsRef<Path>, from: &str, to: &str) -> Result<usize> {
        if from.is_empty() {
            bail!("nothing to replace: the text to find is empty");
        }
        let p = absolute(path.as_ref())?;
        let s = read_raw(&p)?;
        let n = s.matches(from).count();
        if n == 0 {
            bail!(
                "{}: did not find {} to replace",
                p.display(),
                crate::command::mask(&format!("{from:?}"))
            );
        }
        let out = s.replace(from, to);
        self.track(&p)?;
        write_atomic(&p, out.as_bytes())?;
        Ok(n)
    }

    /// Replace every match of a regular expression (`$1` in `to` is the first group). Fails,
    /// changing nothing, when nothing matches. Returns how many were replaced.
    pub fn replace_regex(
        &mut self,
        path: impl AsRef<Path>,
        pattern: &str,
        to: &str,
    ) -> Result<usize> {
        let re = regex::Regex::new(pattern)
            .with_context(|| format!("bad regular expression {pattern:?}"))?;
        let p = absolute(path.as_ref())?;
        let s = read_raw(&p)?;
        let n = re.find_iter(&s).count();
        if n == 0 {
            bail!(
                "{}: nothing matched /{}/",
                p.display(),
                crate::command::mask(pattern)
            );
        }
        let out = re.replace_all(&s, to).into_owned();
        self.track(&p)?;
        write_atomic(&p, out.as_bytes())?;
        Ok(n)
    }

    /// Delete a file (it comes back on restore). Deleting a file that is not there is fine.
    pub fn remove(&mut self, path: impl AsRef<Path>) -> Result<()> {
        let p = self.track(path)?;
        if p.is_file() {
            std::fs::remove_file(&p).with_context(|| format!("deleting {}", p.display()))?;
        }
        Ok(())
    }

    /// Copy a file into the sandbox and return the copy's path, to change freely (an upload,
    /// a file to import) without touching the original. Deleted on restore.
    pub fn temp_copy(&mut self, path: impl AsRef<Path>) -> Result<PathBuf> {
        let src = absolute(path.as_ref())?;
        let name = src
            .file_name()
            .ok_or_else(|| anyhow!("{} has no file name", src.display()))?;
        let tmp = self.dir.join("tmp");
        std::fs::create_dir_all(&tmp)?;
        let dst = tmp.join(format!(
            "{}-{}",
            self.manifest.temps.len() + 1,
            name.to_string_lossy()
        ));
        std::fs::copy(&src, &dst).with_context(|| format!("copying {}", src.display()))?;
        self.manifest.temps.push(dst.clone());
        self.restored = false;
        self.save()?;
        Ok(dst)
    }

    /// Put every file back, newest change first, and remove the backups. Keeps going past a
    /// file it cannot restore and fails at the end naming each one (the backups of those
    /// stay, with the manifest, for the next run to retry). Returns a line per file restored.
    pub fn restore(&mut self) -> Result<Vec<String>> {
        let (lines, problems) = restore_entries(&mut self.manifest);
        self.restored = problems.is_empty();
        if problems.is_empty() {
            let _ = std::fs::remove_dir_all(&self.dir);
            Ok(lines)
        } else {
            let _ = self.save();
            Err(anyhow!(
                "could not restore {} file(s): {} (backups kept in {})",
                problems.len(),
                problems.join("; "),
                self.dir.display()
            ))
        }
    }

    fn make_parent(&mut self, path: &Path) -> Result<()> {
        let Some(parent) = path.parent() else {
            return Ok(());
        };
        if parent.is_dir() {
            return Ok(());
        }
        // remember each folder we create, outermost first
        let mut missing = Vec::new();
        let mut p = parent;
        while !p.exists() {
            missing.push(p.to_path_buf());
            match p.parent() {
                Some(up) => p = up,
                None => break,
            }
        }
        missing.reverse();
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating folder {}", parent.display()))?;
        if let Some(e) = self.manifest.entries.iter_mut().find(|e| e.path == path) {
            e.created_dirs.extend(missing);
        }
        self.save()
    }

    fn save(&self) -> Result<()> {
        let json = serde_json::to_vec_pretty(&self.manifest)?;
        write_atomic(&self.dir.join(MANIFEST), &json)
    }
}

impl Drop for FileSandbox {
    fn drop(&mut self) {
        if !self.restored && (!self.manifest.entries.is_empty() || !self.manifest.temps.is_empty())
        {
            let _ = self.restore();
        }
    }
}

fn restore_entries(m: &mut Manifest) -> (Vec<String>, Vec<String>) {
    let mut lines = Vec::new();
    let mut problems = Vec::new();
    let mut left = Vec::new();
    for e in m.entries.drain(..).rev() {
        let r = match &e.backup {
            Some(b) => std::fs::copy(b, &e.path)
                .map(|_| format!("restored {}", e.path.display()))
                .with_context(|| format!("{}", e.path.display())),
            None => {
                let r = if e.path.is_file() {
                    std::fs::remove_file(&e.path)
                        .map(|_| format!("removed {} (it did not exist before)", e.path.display()))
                        .with_context(|| format!("{}", e.path.display()))
                } else {
                    Ok(String::new())
                };
                for d in e.created_dirs.iter().rev() {
                    // only when empty: something else may have put files there
                    let _ = std::fs::remove_dir(d);
                }
                r
            }
        };
        match r {
            Ok(l) if l.is_empty() => {}
            Ok(l) => lines.push(l),
            Err(err) => {
                problems.push(format!("{err:#}"));
                left.push(e);
            }
        }
    }
    left.reverse();
    m.entries = left;
    for t in m.temps.drain(..) {
        let _ = std::fs::remove_file(t);
    }
    (lines, problems)
}

/// Restore what earlier runs changed and never put back: every sandbox folder under `root`
/// whose owning process is gone. Returns a line per file restored or problem met.
pub fn restore_leftovers(root: impl AsRef<Path>) -> Vec<String> {
    let mut out = Vec::new();
    let Ok(dirs) = std::fs::read_dir(root.as_ref()) else {
        return out;
    };
    for d in dirs.flatten() {
        let dir = d.path();
        let man = dir.join(MANIFEST);
        let Ok(text) = std::fs::read(&man) else {
            continue;
        };
        let Ok(mut m) = serde_json::from_slice::<Manifest>(&text) else {
            out.push(format!(
                "{}: unreadable manifest, left alone",
                man.display()
            ));
            continue;
        };
        let alive =
            m.pid != 0 && (m.pid == std::process::id() || crate::watchdog::process_alive(m.pid));
        if alive {
            continue;
        }
        let (lines, problems) = restore_entries(&mut m);
        out.extend(
            lines
                .into_iter()
                .map(|l| format!("left by an earlier run: {l}")),
        );
        if problems.is_empty() {
            let _ = std::fs::remove_dir_all(&dir);
        } else {
            out.extend(
                problems
                    .into_iter()
                    .map(|p| format!("could not restore {p}")),
            );
            if let Ok(json) = serde_json::to_vec_pretty(&m) {
                let _ = write_atomic(&man, &json);
            }
        }
    }
    out
}

fn absolute(p: &Path) -> Result<PathBuf> {
    if p.as_os_str().is_empty() {
        bail!("empty file path");
    }
    Ok(std::path::absolute(p)?)
}

/// Text of a file, BOM kept (for rewriting).
fn read_raw(p: &Path) -> Result<String> {
    let bytes = std::fs::read(p).with_context(|| format!("reading {}", p.display()))?;
    String::from_utf8(bytes).map_err(|_| {
        anyhow!(
            "{} is not UTF-8 text; use the bytes yourself or save it as UTF-8",
            p.display()
        )
    })
}

/// Text of a file without a leading BOM.
pub fn read_text(p: &Path) -> Result<String> {
    let s = read_raw(p)?;
    Ok(s.strip_prefix(BOM).map(str::to_string).unwrap_or(s))
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    let name = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = dir.join(format!(".{name}.pneumatic-{}.tmp", std::process::id()));
    std::fs::write(&tmp, bytes).with_context(|| format!("writing {}", path.display()))?;
    // keep the original's permissions (a script that must stay executable)
    if let Ok(meta) = std::fs::metadata(path) {
        let _ = std::fs::set_permissions(&tmp, meta.permissions());
    }
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        anyhow!("writing {}: {e}", path.display())
    })
}

/// Checks on a file, as test steps. Start with [`expect_file`].
pub struct FileExpect {
    path: PathBuf,
}

/// Check a file: `expect_file(path).to_contain("Enabled=true")?`.
pub fn expect_file(path: impl AsRef<Path>) -> FileExpect {
    FileExpect {
        path: path.as_ref().to_path_buf(),
    }
}

impl FileExpect {
    fn text(&self) -> Result<String> {
        if !self.path.is_file() {
            bail!("expected {} to exist", self.path.display());
        }
        read_text(&self.path)
    }

    fn fail(&self, what: &str, shown: &str) -> anyhow::Error {
        anyhow!(
            "{}: expected it {what} {}",
            self.path.display(),
            crate::command::mask(shown)
        )
    }

    pub fn to_exist(&self) -> Result<()> {
        if !self.path.is_file() {
            bail!("expected {} to exist", self.path.display());
        }
        Ok(())
    }

    pub fn not_to_exist(&self) -> Result<()> {
        if self.path.exists() {
            bail!("expected {} not to exist", self.path.display());
        }
        Ok(())
    }

    pub fn to_contain(&self, text: &str) -> Result<()> {
        if !self.text()?.contains(text) {
            return Err(self.fail("to contain", &format!("{text:?}")));
        }
        Ok(())
    }

    pub fn not_to_contain(&self, text: &str) -> Result<()> {
        if self.text()?.contains(text) {
            return Err(self.fail("not to contain", &format!("{text:?}")));
        }
        Ok(())
    }

    /// Matches a regular expression; returns the first match's captures (0 = whole match).
    pub fn to_match(&self, pattern: &str) -> Result<Vec<String>> {
        let re = regex::Regex::new(pattern)
            .with_context(|| format!("bad regular expression {pattern:?}"))?;
        let s = self.text()?;
        match re.captures(&s) {
            Some(c) => Ok(c
                .iter()
                .map(|m| m.map(|m| m.as_str().to_string()).unwrap_or_default())
                .collect()),
            None => Err(self.fail("to match", &format!("/{pattern}/"))),
        }
    }

    /// The whole file is this text (line endings and a final newline ignored).
    pub fn to_equal(&self, text: &str) -> Result<()> {
        let norm = |s: &str| s.replace("\r\n", "\n").trim_end_matches('\n').to_string();
        if norm(&self.text()?) != norm(text) {
            return Err(self.fail("to equal", &format!("{:?}", short(text))));
        }
        Ok(())
    }

    /// Has a line that is exactly this (surrounding whitespace ignored).
    pub fn to_have_line(&self, line: &str) -> Result<()> {
        if !self.text()?.lines().any(|l| l.trim() == line.trim()) {
            return Err(self.fail("to have the line", &format!("{line:?}")));
        }
        Ok(())
    }

    /// Number of lines (a final newline does not start another).
    pub fn to_have_lines(&self, n: usize) -> Result<()> {
        let got = self.text()?.lines().count();
        if got != n {
            bail!("{}: expected {n} line(s), found {got}", self.path.display());
        }
        Ok(())
    }
}

fn short(s: &str) -> String {
    if s.chars().count() > 80 {
        format!("{}...", s.chars().take(80).collect::<String>())
    } else {
        s.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "pneumatic-files-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn changes_are_restored() {
        let d = scratch("restore");
        let cfg = d.join("app.config");
        std::fs::write(&cfg, "\u{feff}Timeout=15\nMode=live\n").unwrap();
        let mut sb = FileSandbox::new(d.join("backups")).unwrap();

        assert_eq!(sb.replace(&cfg, "Timeout=15", "Timeout=1").unwrap(), 1);
        expect_file(&cfg).to_contain("Timeout=1\n").unwrap();
        expect_file(&cfg).to_have_line("Mode=live").unwrap();
        // the BOM survives the edit, and checks do not see it
        assert!(
            std::fs::read_to_string(&cfg)
                .unwrap()
                .starts_with('\u{feff}')
        );
        assert!(sb.read(&cfg).unwrap().starts_with("Timeout=1"));

        assert_eq!(
            sb.replace_regex(&cfg, r"Mode=(\w+)", "Mode=test-$1")
                .unwrap(),
            1
        );
        expect_file(&cfg).to_have_line("Mode=test-live").unwrap();
        sb.append(&cfg, "Extra=1\n").unwrap();

        let new = d.join("import/sub/patients.csv");
        sb.write(&new, "MRN\nT1\n").unwrap();
        expect_file(&new).to_have_lines(2).unwrap();

        let gone = d.join("delete-me.txt");
        std::fs::write(&gone, "keep me").unwrap();
        sb.remove(&gone).unwrap();
        expect_file(&gone).not_to_exist().unwrap();

        let tmp = sb.temp_copy(&cfg).unwrap();
        assert!(tmp.is_file());
        assert_eq!(sb.changed().len(), 3);

        let lines = sb.restore().unwrap();
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert_eq!(
            std::fs::read_to_string(&cfg).unwrap(),
            "\u{feff}Timeout=15\nMode=live\n"
        );
        assert!(!new.exists());
        assert!(!d.join("import").exists(), "created folders are removed");
        assert_eq!(std::fs::read_to_string(&gone).unwrap(), "keep me");
        assert!(!tmp.exists());
        assert!(!d.join("backups").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_failed_replace_changes_nothing() {
        let d = scratch("noop");
        let f = d.join("a.txt");
        std::fs::write(&f, "abc").unwrap();
        let mut sb = FileSandbox::new(d.join("b")).unwrap();
        let e = sb.replace(&f, "xyz", "q").unwrap_err().to_string();
        assert!(e.contains("did not find"), "{e}");
        assert!(sb.replace_regex(&f, "z+", "q").is_err());
        assert!(sb.changed().is_empty());
        assert!(sb.replace(&f, "", "q").is_err());
        drop(sb);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn drop_restores_and_leftovers_are_swept() {
        let d = scratch("drop");
        let f = d.join("flag.txt");
        std::fs::write(&f, "off").unwrap();
        {
            let mut sb = FileSandbox::new(d.join("b1")).unwrap();
            sb.write(&f, "on").unwrap();
        }
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "off");

        // a run that died: its manifest names a process that is gone
        let root = d.join("backups");
        let mut sb = FileSandbox::new(root.join("run-1")).unwrap();
        sb.write(&f, "on").unwrap();
        let mut m = sb.manifest.clone();
        m.pid = u32::MAX - 7;
        std::fs::write(sb.dir().join(MANIFEST), serde_json::to_vec(&m).unwrap()).unwrap();
        std::mem::forget(sb); // as if the process had died
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "on");
        let lines = restore_leftovers(&root);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].contains("left by an earlier run"));
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "off");
        assert!(!root.join("run-1").exists());

        // a live owner's sandbox is left alone
        let mut live = FileSandbox::new(root.join("run-2")).unwrap();
        live.write(&f, "on").unwrap();
        assert!(restore_leftovers(&root).is_empty());
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "on");
        live.restore().unwrap();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "off");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn checks_mask_what_they_quote() {
        let d = scratch("mask");
        let f = d.join("out.txt");
        std::fs::write(&f, "nothing here").unwrap();
        let e = expect_file(&f)
            .to_contain("SSN 123-45-6789")
            .unwrap_err()
            .to_string();
        assert!(!e.contains("123-45-6789"), "{e}");
        assert!(expect_file(&f).to_match(r"no(th)ing").unwrap()[1] == "th");
        expect_file(&f).to_equal("nothing here\n").unwrap();
        assert!(expect_file(d.join("missing")).to_exist().is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn non_utf8_is_refused() {
        let d = scratch("bin");
        let f = d.join("x.bin");
        std::fs::write(&f, [0xff, 0xfe, 0x00]).unwrap();
        let mut sb = FileSandbox::new(d.join("b")).unwrap();
        let e = sb.replace(&f, "a", "b").unwrap_err().to_string();
        assert!(e.contains("not UTF-8"), "{e}");
        let _ = std::fs::remove_dir_all(&d);
    }
}
