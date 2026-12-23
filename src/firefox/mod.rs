//! Firefox over WebDriver BiDi, the W3C protocol Firefox speaks natively (no geckodriver).
//!
//! ```no_run
//! # async fn demo() -> anyhow::Result<()> {
//! use pneumatic::{LaunchOptions, firefox::Firefox};
//! let ff = Firefox::launch(LaunchOptions::default()).await?;
//! let tab = ff.new_tab().await?;
//! tab.goto("https://example.com").await?;
//! tab.click("text=More information").await?;
//! assert!(tab.url().await?.contains("iana.org"));
//! ff.close().await?;
//! # Ok(()) }
//! ```
//!
//! [`FirefoxTab`] has the core of [`crate::Tab`]: navigation, script, the same selectors
//! (CSS, `text=`, `role=`, `label=`, `testid=`, chains) with the same auto-wait before every
//! action (attached, visible, enabled, still, not covered), click, fill, press, select,
//! web-first assertions, the Blazor wait and screenshots. The page-side helpers are the very
//! script Chrome runs (`pneumatic.js`), so a selector finds the same element in both browsers.
//! Not here yet: network interception and mocks, the passive security scans, tracing, the
//! fake clock, emulation and PDFs. Those use DevTools-only features; run them on Chrome or
//! Edge.
//!
//! Firefox is not the light choice: with the leanest profile it still uses two to three times
//! the memory of Chrome's headless shell (see bench/RESULTS.md "Lightest engine"). Use it to
//! check that the app works in Firefox; use [`LaunchOptions::single_process`] on the headless
//! shell when memory matters most.
//!
//! Which Firefox: [`LaunchOptions::executable`], else `PNEUMATIC_FIREFOX`, else the usual install
//! folders (see [`find_firefox`]). Firefox 129 or later.

mod bidi;
// also used by the WebKit backend (crate::webkit), which sends the same WebDriver key actions
pub(crate) mod keys;
pub mod prefs;
mod tab;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::task::JoinHandle;

pub use tab::FirefoxTab;

use crate::driver::LaunchOptions;
use bidi::Bidi;

/// A Firefox started by pneumatic, with its own throwaway profile.
pub struct Firefox {
    bidi: Arc<Bidi>,
    child: Option<tokio::process::Child>,
    pid: Option<u32>,
    profile_dir: Option<PathBuf>,
    exe: PathBuf,
    version: String,
    opts: LaunchOptions,
    prompts: JoinHandle<()>,
    closed: bool,
}

/// A separate set of cookies and storage (BiDi "user context"), like a Chrome browser context.
#[derive(Debug, Clone)]
pub struct FirefoxContext {
    id: String,
}

impl FirefoxContext {
    pub fn id(&self) -> &str {
        &self.id
    }
}

impl Firefox {
    /// Start Firefox and open a BiDi session. Chrome-only options fail here instead of being
    /// ignored: `channel` (Chrome and Edge builds) and `single_process` (Firefox has no such
    /// mode; `memory_saver` is the nearest).
    pub async fn launch(opts: LaunchOptions) -> Result<Self> {
        if let Some(c) = opts.channel {
            bail!(
                "Firefox: `channel` {} names a Chrome or Edge build; leave it empty",
                c.name()
            );
        }
        if opts.single_process {
            bail!("Firefox has no single-process mode; use memory_saver instead");
        }
        let exe = match &opts.executable {
            Some(p) => p.clone(),
            None => find_firefox().ok_or_else(|| {
                anyhow!(
                    "Firefox not found: install it, or set PNEUMATIC_FIREFOX to firefox{}",
                    std::env::consts::EXE_SUFFIX
                )
            })?,
        };
        let profile_dir = crate::driver::new_profile_dir()?;
        let prefs = prefs::for_options(&opts)?;
        std::fs::write(profile_dir.join("user.js"), prefs::user_js(&prefs))
            .context("writing the Firefox profile")?;

        let mut cmd = tokio::process::Command::new(&exe);
        if opts.headless {
            cmd.arg("--headless");
        }
        cmd.args(["--no-remote", "--new-instance", "--profile"])
            .arg(&profile_dir)
            .arg("--remote-debugging-port=0")
            .args(&opts.extra_args)
            .arg("about:blank")
            // marks every Firefox process of this run (children inherit it), so
            // watchdog::cleanup_leftovers can find them if this process dies first
            .env("PNEUMATIC_PROFILE", &profile_dir)
            .env("MOZ_CRASHREPORTER_DISABLE", "1")
            .env("MOZ_DISABLE_AUTO_SAFE_MODE", "1")
            .env_remove("MOZ_HEADLESS")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        if opts.headless {
            cmd.env("MOZ_HEADLESS_WIDTH", opts.viewport.0.to_string())
                .env("MOZ_HEADLESS_HEIGHT", opts.viewport.1.to_string());
        }
        let mut child = cmd
            .spawn()
            .with_context(|| format!("starting {}", exe.display()))?;
        let pid = child.id();

        let started = async {
            let stderr = child.stderr.take().ok_or_else(|| anyhow!("no stderr"))?;
            let ws = tokio::time::timeout(
                Duration::from_secs(30),
                wait_for_endpoint(stderr, &profile_dir),
            )
            .await
            .map_err(|_| anyhow!("Firefox did not open its WebDriver BiDi port within 30 s"))??;
            let bidi = Arc::new(Bidi::connect(&format!("{ws}/session")).await?);
            let caps = json!({"alwaysMatch": {
                "acceptInsecureCerts": opts.ignore_https_errors,
                "webSocketUrl": true,
            }});
            let s = bidi
                .send("session.new", json!({"capabilities": caps}))
                .await
                .context("opening the BiDi session")?;
            let version = s["capabilities"]["browserVersion"]
                .as_str()
                .unwrap_or("")
                .to_string();
            anyhow::Ok((bidi, version))
        };
        let (bidi, version) = match started.await {
            Ok(x) => x,
            Err(e) => {
                if let Some(pid) = pid {
                    crate::driver::kill_tree(pid);
                }
                let _ = child.kill().await;
                crate::driver::remove_dir_retry(&profile_dir).await;
                return Err(e);
            }
        };

        // Dialogs: dismissed, like Playwright, so a stray alert() never hangs a check.
        bidi.send(
            "session.subscribe",
            json!({"events": ["browsingContext.userPromptOpened"]}),
        )
        .await?;
        let mut ev = bidi.events();
        let b = Arc::downgrade(&bidi);
        let prompts = tokio::spawn(async move {
            while let Ok(e) = ev.recv().await {
                if e["method"] != "browsingContext.userPromptOpened" {
                    continue;
                }
                let Some(b) = b.upgrade() else { break };
                let ctx = e["params"]["context"].clone();
                tracing::info!(
                    // not its text: a page may ask "Discharge Jane Doe?"
                    "dismissing a {} dialog ({} characters)",
                    e["params"]["type"].as_str().unwrap_or("?"),
                    e["params"]["message"]
                        .as_str()
                        .unwrap_or("")
                        .chars()
                        .count()
                );
                let _ = b
                    .send(
                        "browsingContext.handleUserPrompt",
                        json!({"context": ctx, "accept": false}),
                    )
                    .await;
            }
        });
        if opts.blazor_hook {
            let f = format!("() => {{ {} }}", crate::blazor::HOOK_JS);
            bidi.send("script.addPreloadScript", json!({"functionDeclaration": f}))
                .await
                .context("installing the Blazor hook")?;
        }

        Ok(Self {
            bidi,
            child: Some(child),
            pid,
            profile_dir: Some(profile_dir),
            exe,
            version,
            opts,
            prompts,
            closed: false,
        })
    }

    /// Process id of Firefox (for [`crate::watchdog::Watchdog`]).
    pub fn pid(&self) -> Option<u32> {
        self.pid
    }

    pub fn executable(&self) -> &Path {
        &self.exe
    }

    /// Firefox's version, such as `162.0.1`.
    pub fn version(&self) -> &str {
        &self.version
    }

    pub fn options(&self) -> &LaunchOptions {
        &self.opts
    }

    pub fn profile_dir(&self) -> Option<&Path> {
        self.profile_dir.as_deref()
    }

    /// A new, empty set of cookies and storage.
    pub async fn new_context(&self) -> Result<FirefoxContext> {
        let r = self
            .bidi
            .send("browser.createUserContext", json!({}))
            .await?;
        let id = r["userContext"]
            .as_str()
            .ok_or_else(|| anyhow!("browser.createUserContext gave no id"))?;
        Ok(FirefoxContext { id: id.into() })
    }

    /// Close a context and every tab in it.
    pub async fn close_context(&self, ctx: FirefoxContext) -> Result<()> {
        self.bidi
            .send("browser.removeUserContext", json!({"userContext": ctx.id}))
            .await?;
        Ok(())
    }

    /// A new tab in the default context.
    pub async fn new_tab(&self) -> Result<FirefoxTab> {
        self.open_tab(None).await
    }

    /// A new tab in `ctx`.
    pub async fn new_tab_in(&self, ctx: &FirefoxContext) -> Result<FirefoxTab> {
        self.open_tab(Some(&ctx.id)).await
    }

    async fn open_tab(&self, user_context: Option<&str>) -> Result<FirefoxTab> {
        let mut p = json!({"type": "tab"});
        if let Some(u) = user_context {
            p["userContext"] = json!(u);
        }
        let r = self.bidi.send("browsingContext.create", p).await?;
        let id = r["context"]
            .as_str()
            .ok_or_else(|| anyhow!("browsingContext.create gave no id"))?
            .to_string();
        let (w, h) = self.opts.viewport;
        self.bidi
            .send(
                "browsingContext.setViewport",
                json!({"context": id, "viewport": {"width": w, "height": h}}),
            )
            .await?;
        let tab = FirefoxTab::new(self.bidi.clone(), id, self.opts.timeout);
        tab.set_blazor_wait(self.opts.blazor.clone());
        Ok(tab)
    }

    /// Clean shutdown: ask Firefox to quit, wait, kill it if it hangs, delete the profile.
    pub async fn close(mut self) -> Result<()> {
        self.closed = true;
        self.prompts.abort();
        let _ = tokio::time::timeout(
            Duration::from_secs(5),
            self.bidi.send("browser.close", json!({})),
        )
        .await;
        if let Some(mut child) = self.child.take() {
            let exited = matches!(
                tokio::time::timeout(Duration::from_secs(10), child.wait()).await,
                Ok(Ok(_))
            );
            if !exited {
                if let Some(pid) = self.pid {
                    crate::driver::kill_tree(pid);
                }
                let _ = child.kill().await;
            }
        }
        if let Some(dir) = self.profile_dir.take() {
            crate::driver::remove_dir_retry(&dir).await;
        }
        Ok(())
    }
}

impl Drop for Firefox {
    fn drop(&mut self) {
        self.prompts.abort();
        if self.closed {
            return;
        }
        // not closed with close() (panic, early return): leave nothing running
        if let Some(pid) = self.pid {
            crate::driver::kill_tree(pid);
        }
        if let Some(dir) = self.profile_dir.take() {
            // Windows keeps a killed process's files locked for a moment: retry briefly
            for _ in 0..20 {
                match std::fs::remove_dir_all(&dir) {
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                        std::thread::sleep(Duration::from_millis(100));
                    }
                    _ => break,
                }
            }
        }
    }
}

/// Read Firefox's stderr until it prints `WebDriver BiDi listening on ws://...`, then keep
/// draining it in the background (a full pipe would stall Firefox). Firefox also writes the
/// port to `WebDriverBiDiServer.json` in the profile, which is checked too.
async fn wait_for_endpoint(stderr: tokio::process::ChildStderr, profile: &Path) -> Result<String> {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        while let Ok(Some(l)) = lines.next_line().await {
            if tx.send(l).is_err() {
                // nobody listens any more; keep reading so the pipe never fills
                continue;
            }
        }
    });
    let file = profile.join("WebDriverBiDiServer.json");
    let mut last = Vec::new();
    loop {
        tokio::select! {
            l = rx.recv() => match l {
                Some(l) => {
                    if let Some(ws) = endpoint_in(&l) {
                        return Ok(ws);
                    }
                    if last.len() == 5 {
                        last.remove(0);
                    }
                    last.push(l);
                }
                None => bail!(
                    "Firefox exited before opening its WebDriver BiDi port. Last output: {}",
                    last.join(" | ")
                ),
            },
            _ = tokio::time::sleep(Duration::from_millis(200)) => {
                if let Some(ws) = std::fs::read_to_string(&file).ok().and_then(|s| endpoint_in_json(&s)) {
                    return Ok(ws);
                }
            }
        }
    }
}

fn endpoint_in(line: &str) -> Option<String> {
    let i = line.find("WebDriver BiDi listening on ")?;
    let ws = line[i + "WebDriver BiDi listening on ".len()..].trim();
    ws.starts_with("ws://")
        .then(|| ws.trim_end_matches('/').to_string())
}

fn endpoint_in_json(s: &str) -> Option<String> {
    let v: Value = serde_json::from_str(s).ok()?;
    let host = v["ws_host"].as_str()?;
    let port = v["ws_port"].as_u64()?;
    Some(format!("ws://{host}:{port}"))
}

/// Find Firefox: `PNEUMATIC_FIREFOX`, then the usual install folders (release, ESR, Developer
/// Edition, Nightly), then `firefox` on the `PATH`. A snap or flatpak Firefox is used last:
/// their sandbox may not see the profile folder in the temp directory; set `TMPDIR` to a
/// folder under your home if it fails to start.
pub fn find_firefox() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("PNEUMATIC_FIREFOX").filter(|p| !p.is_empty()) {
        return Some(PathBuf::from(p));
    }
    candidates().into_iter().find(|p| p.is_file())
}

fn candidates() -> Vec<PathBuf> {
    let mut c: Vec<PathBuf> = Vec::new();
    if cfg!(windows) {
        let folders = [
            "Mozilla Firefox",
            "Mozilla Firefox ESR",
            "Firefox Developer Edition",
            "Firefox Nightly",
        ];
        for root in [
            "ProgramFiles",
            "ProgramW6432",
            "ProgramFiles(x86)",
            "LOCALAPPDATA",
        ] {
            if let Some(r) = std::env::var_os(root) {
                for f in folders {
                    c.push(PathBuf::from(&r).join(f).join("firefox.exe"));
                }
            }
        }
    } else if cfg!(target_os = "macos") {
        for app in [
            "Firefox",
            "Firefox ESR",
            "Firefox Developer Edition",
            "Firefox Nightly",
        ] {
            c.push(PathBuf::from(format!(
                "/Applications/{app}.app/Contents/MacOS/firefox"
            )));
        }
    } else {
        for p in [
            "/usr/lib/firefox/firefox",
            "/usr/lib64/firefox/firefox",
            "/usr/lib/firefox-esr/firefox-esr",
            "/opt/firefox/firefox",
        ] {
            c.push(PathBuf::from(p));
        }
    }
    let names: &[&str] = if cfg!(windows) {
        &["firefox.exe"]
    } else {
        &["firefox", "firefox-esr"]
    };
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            for n in names {
                c.push(dir.join(n));
            }
        }
    }
    if cfg!(target_os = "linux") {
        c.push("/snap/bin/firefox".into());
        c.push("/var/lib/flatpak/exports/bin/org.mozilla.firefox".into());
    }
    c
}

/// Whether a browser path or name means Firefox (`firefox`, `firefox.exe`, `firefox-esr`,
/// a macOS `Firefox.app`), so `--executable` and pneumatic-monitor's `browser:` pick the engine.
pub fn is_firefox(name_or_path: &str) -> bool {
    let last = name_or_path
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    last.starts_with("firefox") || name_or_path.to_ascii_lowercase().contains("firefox.app/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_endpoint_from_stderr_or_the_profile_file() {
        assert_eq!(
            endpoint_in("WebDriver BiDi listening on ws://127.0.0.1:54520"),
            Some("ws://127.0.0.1:54520".into())
        );
        assert_eq!(
            endpoint_in("1702 INFO WebDriver BiDi listening on ws://127.0.0.1:9222/"),
            Some("ws://127.0.0.1:9222".into())
        );
        assert_eq!(endpoint_in("*** You are running in headless mode."), None);
        assert_eq!(
            endpoint_in_json(r#"{"ws_host": "127.0.0.1", "ws_port": 54520}"#),
            Some("ws://127.0.0.1:54520".into())
        );
        assert_eq!(endpoint_in_json("{}"), None);
    }

    #[test]
    fn recognises_firefox_by_name() {
        assert!(is_firefox("firefox"));
        assert!(is_firefox(r"C:\Program Files\Mozilla Firefox\firefox.exe"));
        assert!(is_firefox("/usr/lib/firefox-esr/firefox-esr"));
        assert!(is_firefox(
            "/Applications/Firefox.app/Contents/MacOS/firefox"
        ));
        assert!(!is_firefox("msedge"));
        assert!(!is_firefox("/opt/google/chrome/chrome"));
    }
}
