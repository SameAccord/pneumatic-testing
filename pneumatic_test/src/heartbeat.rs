//! Heartbeat: a dead-man's switch for scheduled runs. A test run that should run every hour
//! and silently stops (the scheduled task disabled, the service account locked, the server
//! rebuilt) sends no failure at all; the heartbeat makes that silence visible.
//!
//! With `--heartbeat FILE` the runner writes a small JSON file when the run starts, every
//! `--heartbeat-every` seconds (default 60) while it runs, and when it ends. With
//! `--zabbix-server HOST[:PORT]` it sends the same JSON to the Zabbix trapper item
//! `pneumatic.runner.heartbeat` on `--zabbix-host` (default this computer's name), the way
//! `zabbix_sender` does. In Zabbix a `nodata()` trigger on that item (or the agent's
//! `vfs.file.time[FILE,modify]` on the file) raises a problem when no run has reported for
//! longer than the schedule allows: see docs/outcomes.md.
//!
//! The JSON: `{"run", "host", "pid", "state": "running"|"finished"|"stopped", "started_at",
//! "updated_at" (Unix seconds), "tests", "done", "failed", "blocked", "last_test", "summary"}`.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pneumatic::report::TestResult;
use pneumatic::zabbix;
use serde::Serialize;

/// The Zabbix trapper key the runner sends its heartbeat to.
pub const ZABBIX_KEY: &str = "pneumatic.runner.heartbeat";
pub const DEFAULT_EVERY: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Beat {
    pub run: String,
    pub host: String,
    pub pid: u32,
    /// `running`, `finished` (every test ran) or `stopped` (the breaker tripped or
    /// `--max-failures` stopped it)
    pub state: String,
    pub started_at: u64,
    pub updated_at: u64,
    pub tests: usize,
    pub done: usize,
    pub failed: usize,
    pub blocked: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_test: Option<String>,
    /// the run's counts, at the end
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

/// Where the heartbeat goes.
#[derive(Debug, Clone, Default)]
pub struct Target {
    pub file: Option<PathBuf>,
    /// `host[:port]` of the Zabbix server or proxy
    pub zabbix_server: Option<String>,
    /// the host name as configured in Zabbix
    pub zabbix_host: Option<String>,
    pub every: Option<Duration>,
}

pub struct Heartbeat {
    target: Target,
    beat: Mutex<Beat>,
    warned: AtomicBool,
    ticker: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn host_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "localhost".into())
}

impl Heartbeat {
    /// Start beating: `None` when there is nowhere to send it. Sends the first beat before it
    /// returns, then one every `target.every`.
    pub async fn start(target: Target, run: &str, tests: usize) -> Option<Arc<Heartbeat>> {
        if target.file.is_none() && target.zabbix_server.is_none() {
            return None;
        }
        let t = now();
        let hb = Arc::new(Heartbeat {
            beat: Mutex::new(Beat {
                run: run.to_string(),
                host: target.zabbix_host.clone().unwrap_or_else(host_name),
                pid: std::process::id(),
                state: "running".into(),
                started_at: t,
                updated_at: t,
                tests,
                done: 0,
                failed: 0,
                blocked: 0,
                last_test: None,
                summary: None,
            }),
            target,
            warned: AtomicBool::new(false),
            ticker: Mutex::new(None),
        });
        hb.send().await;
        let every = hb
            .target
            .every
            .unwrap_or(DEFAULT_EVERY)
            .max(Duration::from_secs(1));
        let weak = Arc::downgrade(&hb);
        let task = tokio::spawn(async move {
            loop {
                tokio::time::sleep(every).await;
                let Some(hb) = weak.upgrade() else { break };
                hb.send().await;
            }
        });
        if let Ok(mut t) = hb.ticker.lock() {
            *t = Some(task);
        }
        Some(hb)
    }

    /// Count a finished test (sent with the next beat).
    pub fn tested(&self, r: &TestResult) {
        if let Ok(mut b) = self.beat.lock() {
            b.done += 1;
            if r.fails_run() {
                b.failed += 1;
            }
            b.last_test = Some(r.name.clone());
        }
    }

    /// The last beat: `finished` or `stopped`, with the run's counts.
    pub async fn finish(&self, state: &str, blocked: usize, summary: String) {
        if let Some(t) = self.ticker.lock().ok().and_then(|mut t| t.take()) {
            t.abort();
        }
        if let Ok(mut b) = self.beat.lock() {
            b.state = state.to_string();
            b.blocked = blocked;
            b.summary = Some(summary);
        }
        self.send().await;
    }

    pub fn snapshot(&self) -> Option<Beat> {
        self.beat.lock().ok().map(|b| b.clone())
    }

    async fn send(&self) {
        let beat = match self.beat.lock() {
            Ok(mut b) => {
                b.updated_at = now();
                b.clone()
            }
            Err(_) => return,
        };
        let Ok(json) = serde_json::to_string(&beat) else {
            return;
        };
        if let Some(path) = &self.target.file
            && let Err(e) = write_atomic(path, &json)
        {
            self.warn(&format!("writing {}: {e}", path.display()));
        }
        if let Some(server) = &self.target.zabbix_server {
            let item = zabbix::Item {
                host: beat.host.clone(),
                key: ZABBIX_KEY.into(),
                value: json,
                clock: Some(beat.updated_at),
            };
            match zabbix::send(server, &[item], Duration::from_secs(10)).await {
                Ok(r) if r.failed > 0 || r.processed == 0 => self.warn(&format!(
                    "Zabbix {server} did not take {ZABBIX_KEY} for host {:?} ({}); check that a \
                     trapper item with that key exists on that host",
                    beat.host, r.info
                )),
                Ok(_) => {}
                Err(e) => self.warn(&format!("sending to Zabbix {server}: {e:#}")),
            }
        }
    }

    fn warn(&self, what: &str) {
        if !self.warned.swap(true, Ordering::SeqCst) {
            eprintln!("warning: heartbeat: {what} (said once; the run goes on)");
        }
    }
}

fn write_atomic(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    if let Some(d) = path.parent()
        && !d.as_os_str().is_empty()
    {
        std::fs::create_dir_all(d)?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(p: &std::path::Path) -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
    }

    #[tokio::test]
    async fn nothing_to_do_without_a_target() {
        assert!(Heartbeat::start(Target::default(), "r", 1).await.is_none());
    }

    #[tokio::test]
    async fn the_file_says_running_then_finished() {
        let dir = std::env::temp_dir().join(format!("pneumatic-hb-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join("heartbeat.json");
        let hb = Heartbeat::start(
            Target {
                file: Some(file.clone()),
                every: Some(Duration::from_secs(1)),
                ..Target::default()
            },
            "nightly",
            2,
        )
        .await
        .unwrap();
        let v = read(&file);
        assert_eq!(
            (v["state"].as_str(), v["tests"].as_u64()),
            (Some("running"), Some(2))
        );
        hb.tested(&TestResult::passed("a", 0.1));
        hb.tested(&TestResult::failed("b", 0.1, "x"));
        // the ticker writes the counts without waiting for the end
        tokio::time::sleep(Duration::from_millis(1300)).await;
        let v = read(&file);
        assert_eq!(
            (v["done"].as_u64(), v["failed"].as_u64()),
            (Some(2), Some(1))
        );
        assert_eq!(v["last_test"], "b");
        hb.finish("finished", 0, "1 passed, 1 failed".into()).await;
        let v = read(&file);
        assert_eq!(v["state"], "finished");
        assert_eq!(v["summary"], "1 passed, 1 failed");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn sends_to_a_zabbix_trapper() {
        use tokio::io::AsyncWriteExt;
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<serde_json::Value>();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                let req = zabbix::read_frame(&mut s).await.unwrap();
                tx.send(serde_json::from_slice(&req).unwrap()).unwrap();
                let ok = br#"{"response":"success","info":"processed: 1; failed: 0; total: 1; seconds spent: 0.0001"}"#;
                s.write_all(&zabbix::frame(ok)).await.unwrap();
            }
        });
        let hb = Heartbeat::start(
            Target {
                zabbix_server: Some(addr.to_string()),
                zabbix_host: Some("ward-server-1".into()),
                every: Some(Duration::from_secs(3600)),
                ..Target::default()
            },
            "nightly",
            1,
        )
        .await
        .unwrap();
        let first = rx.recv().await.unwrap();
        let item = &first["data"][0];
        assert_eq!(item["host"], "ward-server-1");
        assert_eq!(item["key"], ZABBIX_KEY);
        let beat: serde_json::Value =
            serde_json::from_str(item["value"].as_str().unwrap()).unwrap();
        assert_eq!(beat["state"], "running");
        hb.finish("stopped", 3, "the application was down".into())
            .await;
        let last = rx.recv().await.unwrap();
        let beat: serde_json::Value =
            serde_json::from_str(last["data"][0]["value"].as_str().unwrap()).unwrap();
        assert_eq!(
            (beat["state"].as_str(), beat["blocked"].as_u64()),
            (Some("stopped"), Some(3))
        );
    }
}
