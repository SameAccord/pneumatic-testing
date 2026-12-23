//! A lock file so two runs of the same checks never overlap (a slow run plus the next
//! scheduled one would double the load on a small server). The file holds the pid of the run
//! that owns it; a lock left by a run that no longer exists is taken over.

use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

pub struct RunLock {
    path: PathBuf,
}

/// The default lock path for a checks file: in the temp folder, named after the file's full
/// path, so different checks files can run at the same time.
pub fn default_path(config: &Path) -> PathBuf {
    let full = std::fs::canonicalize(config).unwrap_or_else(|_| config.to_path_buf());
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in full.to_string_lossy().to_ascii_lowercase().bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    std::env::temp_dir().join(format!("pneumatic-monitor-{h:016x}.lock"))
}

/// Whether the run that wrote the lock is still going: `pid` exists and started before the
/// lock was written. A later process was given a dead run's number, which happens after a
/// restart; taking it for the run would stop the monitoring for as long as it lives.
fn alive(pid: u32, locked_at: Option<u64>) -> bool {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
    // If the process table cannot be read, take the lock over rather than block every run.
    let Ok(mut sys) = System::new() else {
        return false;
    };
    let p = Pid::from_u32(pid);
    sys.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[p]),
        true,
        ProcessRefreshKind::nothing(),
    );
    sys.process(p)
        .is_some_and(|p| locked_at.is_none_or(|at| p.start_time() <= at))
}

impl RunLock {
    /// Take the lock, or fail with the pid of the run that holds it.
    pub fn acquire(path: &Path) -> Result<Self> {
        for _ in 0..2 {
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(path)
            {
                Ok(mut f) => {
                    write!(f, "{}", std::process::id())?;
                    return Ok(RunLock {
                        path: path.to_path_buf(),
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    let owner = std::fs::read_to_string(path)
                        .ok()
                        .and_then(|s| s.trim().parse::<u32>().ok());
                    let locked_at = std::fs::metadata(path)
                        .and_then(|m| m.modified())
                        .ok()
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|d| d.as_secs());
                    match owner {
                        Some(pid) if pid != std::process::id() && alive(pid, locked_at) => bail!(
                            "the previous run (pid {pid}) is still going; skipped this one (lock file {})",
                            path.display()
                        ),
                        _ => {
                            // stale: its run is gone
                            let _ = std::fs::remove_file(path);
                        }
                    }
                }
                Err(e) => {
                    return Err(e)
                        .with_context(|| format!("creating lock file {}", path.display()));
                }
            }
        }
        bail!("could not take the lock file {}", path.display())
    }
}

impl Drop for RunLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_run_is_refused_and_stale_lock_is_taken() {
        let dir = std::env::temp_dir().join(format!(
            "pneumatic-monitor-lock-test-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.lock");
        let _ = std::fs::remove_file(&path);

        let a = RunLock::acquire(&path).unwrap();
        drop(a);
        assert!(!path.exists(), "lock removed on drop");

        // stale: a pid that cannot exist
        std::fs::write(&path, "4294967294").unwrap();
        let b = RunLock::acquire(&path).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            std::process::id().to_string()
        );
        drop(b);

        // live owner: a real other process
        let mut child = std::process::Command::new(if cfg!(windows) { "cmd" } else { "sleep" })
            .args(if cfg!(windows) {
                vec!["/C", "ping -n 30 127.0.0.1 >NUL"]
            } else {
                vec!["30"]
            })
            .spawn()
            .unwrap();
        std::fs::write(&path, child.id().to_string()).unwrap();
        let e = RunLock::acquire(&path).err().expect("refused");
        assert!(format!("{e:#}").contains("still going"));

        // the same process, but the lock is older than it: a reused number, so not the owner
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(old)
            .unwrap();
        drop(RunLock::acquire(&path).unwrap());
        let _ = child.kill();
        let _ = child.wait();
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir(&dir);
    }
}
