//! WebKit (the Safari engine) over classic W3C WebDriver: `WebKitWebDriver` for WebKitGTK and
//! `WPEWebDriver` for WPE WebKit on Linux, `safaridriver` for Safari on macOS.
//!
//! ```no_run
//! # async fn demo() -> anyhow::Result<()> {
//! use pneumatic::{LaunchOptions, webkit::WebKit};
//! let wk = WebKit::launch(LaunchOptions::default()).await?;
//! let tab = wk.new_tab().await?;
//! tab.goto("https://example.com").await?;
//! tab.click("text=More information").await?;
//! assert!(tab.url().await?.contains("iana.org"));
//! wk.close().await?;
//! # Ok(()) }
//! ```
//!
//! [`WebKitTab`] has the same core as [`crate::firefox::FirefoxTab`]: navigation, script, the
//! same selectors with the same auto-wait before every action, click, fill, type, press,
//! select, checkboxes, web-first assertions, the Blazor wait and screenshots. The page-side
//! helpers are the script Chrome and Firefox run (`pneumatic.js`). Not here: separate cookie
//! contexts (launch a second [`WebKit`] instead), network mocks, the passive scans, tracing,
//! emulation and PDFs.
//!
//! Which driver: [`LaunchOptions::executable`], else `PNEUMATIC_WEBKIT_DRIVER`, else the usual
//! places (see [`find_webkit_driver`]). Each [`WebKit`] starts its own driver on a free
//! loopback port and one session in it; [`WebKit::connect`] uses a driver that is already
//! running instead.
//!
//! Headless:
//! - **WebKitGTK**'s browser (`MiniBrowser`) has no headless mode: it needs a display. On a
//!   server or in CI run under a virtual X server, `xvfb-run -a cargo test`. Without `DISPLAY`
//!   or `WAYLAND_DISPLAY`, [`WebKit::launch`] fails and says so.
//! - **WPE WebKit**'s `MiniBrowser` has `--headless`, which pneumatic passes when
//!   [`LaunchOptions::headless`] is on.
//! - **Safari** always opens a window, and needs "Allow Remote Automation" (Safari's Develop
//!   menu, or `safaridriver --enable` once). It allows one session at a time.
//!
//! `PNEUMATIC_WEBKIT_BROWSER` names the browser the driver starts (the `binary` of
//! `webkitgtk:browserOptions` or `wpe:browserOptions`), for a `MiniBrowser` outside the
//! driver's built-in path. [`LaunchOptions::extra_args`] are passed to that browser.

mod client;
mod tab;

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};

pub use client::WebDriverError;
pub use tab::WebKitTab;

use crate::driver::LaunchOptions;
use client::{Http, Session};

/// How long one in-page script may run (the session's `script` timeout). Waits poll with
/// short scripts; this only stops a script that never finishes from hanging the run.
const SCRIPT_TIMEOUT: Duration = Duration::from_secs(300);

/// Which WebDriver server, from its file name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebKitDriverKind {
    /// `WebKitWebDriver`: WebKitGTK, starts `MiniBrowser` (needs a display).
    Gtk,
    /// `WPEWebDriver`: WPE WebKit, starts `MiniBrowser`, which can run headless.
    Wpe,
    /// `safaridriver`: Safari on macOS.
    Safari,
    /// A driver pneumatic did not start ([`WebKit::connect`]): only standard capabilities.
    Other,
}

impl WebKitDriverKind {
    /// The kind of driver at `path`, by its file name.
    pub fn of(path: &Path) -> Self {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        if name.starts_with("safaridriver") {
            Self::Safari
        } else if name.starts_with("wpe") {
            Self::Wpe
        } else {
            Self::Gtk
        }
    }
}

/// A WebKit browser driven by pneumatic: its WebDriver server and one session in it.
pub struct WebKit {
    session: Arc<Session>,
    child: Option<tokio::process::Child>,
    pid: Option<u32>,
    /// names this run in the driver's environment, for `watchdog::cleanup_leftovers`
    marker_dir: Option<PathBuf>,
    driver: Option<PathBuf>,
    kind: WebKitDriverKind,
    browser_name: String,
    version: String,
    opts: LaunchOptions,
    first_window: std::sync::Mutex<Option<String>>,
    closed: bool,
}

impl WebKit {
    /// Start the WebKit driver and open a session. Chrome-only options fail here instead of
    /// being ignored: `channel`, `single_process` and resource blocking.
    pub async fn launch(opts: LaunchOptions) -> Result<Self> {
        check_options(&opts)?;
        let exe = match &opts.executable {
            Some(p) => p.clone(),
            None => find_webkit_driver().ok_or_else(|| {
                anyhow!(
                    "no WebKit WebDriver found: install WebKitWebDriver (Debian and Ubuntu: \
                     `apt install webkit2gtk-driver`), WPEWebDriver, or use safaridriver on \
                     macOS; or set PNEUMATIC_WEBKIT_DRIVER to the driver"
                )
            })?,
        };
        let kind = WebKitDriverKind::of(&exe);
        if kind == WebKitDriverKind::Gtk && cfg!(target_os = "linux") && !has_display() {
            bail!(
                "WebKitGTK needs a display: its MiniBrowser has no headless mode. Run under a \
                 virtual X server (`xvfb-run -a ...`), set DISPLAY, or use WPE WebKit \
                 (WPEWebDriver), which runs headless"
            );
        }
        if kind == WebKitDriverKind::Safari && opts.headless {
            tracing::info!("Safari has no headless mode: a Safari window opens");
        }
        let browser = std::env::var_os("PNEUMATIC_WEBKIT_BROWSER")
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                (kind == WebKitDriverKind::Wpe)
                    .then(find_wpe_minibrowser)
                    .flatten()
            });
        let caps = capabilities(kind, &opts, browser.as_deref(), Some(&exe))?;
        let marker_dir = crate::driver::new_profile_dir()?;

        let mut last_err = None;
        for _ in 0..3 {
            match start_driver(&exe, &marker_dir).await {
                Ok((child, host)) => {
                    let pid = child.id();
                    let http = Http::new(
                        host,
                        String::new(),
                        SCRIPT_TIMEOUT + Duration::from_secs(30),
                    );
                    match Self::open(http, &caps, kind, opts.clone()).await {
                        Ok(mut wk) => {
                            wk.child = Some(child);
                            wk.pid = pid;
                            wk.marker_dir = Some(marker_dir);
                            wk.driver = Some(exe);
                            if let Err(e) = wk.size_first_window().await {
                                tracing::warn!("WebKit: could not size the window: {e:#}");
                            }
                            return Ok(wk);
                        }
                        Err(e) => {
                            stop_driver(child, pid).await;
                            crate::driver::remove_dir_retry(&marker_dir).await;
                            return Err(
                                e.context(format!("starting WebKit with {}", exe.display()))
                            );
                        }
                    }
                }
                // most often the port was taken between choosing and binding it: try another
                Err(e) => last_err = Some(e),
            }
        }
        crate::driver::remove_dir_retry(&marker_dir).await;
        Err(last_err.unwrap_or_else(|| anyhow!("the WebKit driver did not start")))
    }

    /// Use a WebDriver server that is already running, such as `safaridriver -p 4444` on a
    /// Mac or a `WebKitWebDriver` started by hand: `http://127.0.0.1:4444` (a path prefix such
    /// as `/wd/hub` is kept). Only standard capabilities are sent; closing ends the session
    /// and leaves the server running.
    pub async fn connect(url: &str, opts: LaunchOptions) -> Result<Self> {
        Self::connect_with(url, opts, json!({})).await
    }

    /// [`WebKit::connect`] with more capabilities, merged over pneumatic's own (an object):
    /// for example `{"platformName": "iOS", "safari:useSimulator": true}` for safaridriver
    /// and Safari on an iOS simulator, or vendor options another driver needs.
    pub async fn connect_with(url: &str, opts: LaunchOptions, extra: Value) -> Result<Self> {
        check_options(&opts)?;
        let Value::Object(extra) = extra else {
            bail!("extra capabilities must be a JSON object");
        };
        let u = url::Url::parse(url).map_err(|e| anyhow!("WebDriver URL `{url}`: {e}"))?;
        if u.scheme() != "http" {
            bail!("WebDriver URL `{url}`: only http:// is supported");
        }
        let host = u
            .host_str()
            .ok_or_else(|| anyhow!("WebDriver URL `{url}` has no host"))?;
        let port = u.port_or_known_default().unwrap_or(80);
        let host = if host.contains(':') && !host.starts_with('[') {
            format!("[{host}]:{port}")
        } else {
            format!("{host}:{port}")
        };
        let http = Http::new(
            host,
            u.path().to_string(),
            SCRIPT_TIMEOUT + Duration::from_secs(30),
        );
        let mut caps = capabilities(WebKitDriverKind::Other, &opts, None, None)?;
        if let Some(m) = caps["capabilities"]["alwaysMatch"].as_object_mut() {
            m.extend(extra);
        }
        let wk = Self::open(http, &caps, WebKitDriverKind::Other, opts).await?;
        if let Err(e) = wk.size_first_window().await {
            tracing::warn!("WebDriver: could not size the window: {e:#}");
        }
        Ok(wk)
    }

    async fn open(
        http: Http,
        caps: &Value,
        kind: WebKitDriverKind,
        opts: LaunchOptions,
    ) -> Result<Self> {
        let (session, got) = Session::create(http, caps).await?;
        let first = session.cmd("GET", "/window", None).await;
        let first = match first {
            Ok(v) => v.as_str().map(String::from),
            Err(e) => {
                let _ = session.cmd("DELETE", "", None).await;
                return Err(e.context("reading the first window"));
            }
        };
        if let Some(h) = &first {
            session.set_current(h).await;
        }
        Ok(Self {
            session,
            child: None,
            pid: None,
            marker_dir: None,
            driver: None,
            kind,
            browser_name: got["browserName"].as_str().unwrap_or("").to_string(),
            version: got["browserVersion"].as_str().unwrap_or("").to_string(),
            opts,
            first_window: std::sync::Mutex::new(first),
            closed: false,
        })
    }

    async fn size_first_window(&self) -> Result<()> {
        let Some(h) = self.first_window.lock().unwrap().clone() else {
            return Ok(());
        };
        let (w, hgt) = self.opts.viewport;
        self.tab_for(h).set_viewport(w, hgt).await
    }

    fn tab_for(&self, handle: String) -> WebKitTab {
        let tab = WebKitTab::new(
            self.session.clone(),
            handle,
            self.opts.timeout,
            self.opts.blazor_hook,
        );
        tab.set_blazor_wait(self.opts.blazor.clone());
        tab
    }

    /// Process id of the WebDriver server pneumatic started (the browser is its child on
    /// Linux). `None` after [`WebKit::connect`].
    pub fn pid(&self) -> Option<u32> {
        self.pid
    }

    /// The driver binary pneumatic started.
    pub fn driver_executable(&self) -> Option<&Path> {
        self.driver.as_deref()
    }

    pub fn kind(&self) -> WebKitDriverKind {
        self.kind
    }

    /// The browser's name as the driver reports it (`MiniBrowser`, `Safari`...).
    pub fn browser_name(&self) -> &str {
        &self.browser_name
    }

    /// The browser's version as the driver reports it, such as `2.48.3` for WebKitGTK.
    pub fn version(&self) -> &str {
        &self.version
    }

    pub fn options(&self) -> &LaunchOptions {
        &self.opts
    }

    /// The WebDriver session id.
    pub fn session_id(&self) -> &str {
        &self.session.id
    }

    /// A tab. The first call returns the window the session opened with; later calls open
    /// new tabs (WebDriver `New Window`). All tabs share one set of cookies and storage.
    pub async fn new_tab(&self) -> Result<WebKitTab> {
        let first = self.first_window.lock().unwrap().take();
        if let Some(h) = first {
            return Ok(self.tab_for(h));
        }
        let v = self
            .session
            .cmd("POST", "/window/new", Some(json!({"type": "tab"})))
            .await
            .context("opening a tab")?;
        let h = v["handle"]
            .as_str()
            .ok_or_else(|| anyhow!("New Window gave no handle: {v}"))?
            .to_string();
        let tab = self.tab_for(h);
        let (w, hgt) = self.opts.viewport;
        if let Err(e) = tab.set_viewport(w, hgt).await {
            tracing::warn!("WebKit: could not size the new tab: {e:#}");
        }
        Ok(tab)
    }

    /// End the session (the browser quits), then stop the driver pneumatic started.
    pub async fn close(mut self) -> Result<()> {
        self.closed = true;
        let _ = tokio::time::timeout(
            Duration::from_secs(10),
            self.session.cmd("DELETE", "", None),
        )
        .await;
        if let Some(child) = self.child.take() {
            stop_driver(child, self.pid).await;
        }
        if let Some(dir) = self.marker_dir.take() {
            crate::driver::remove_dir_retry(&dir).await;
        }
        Ok(())
    }
}

impl Drop for WebKit {
    fn drop(&mut self) {
        if self.closed {
            return;
        }
        // not closed with close() (panic, early return): end the session so the browser
        // quits (Safari is not the driver's child), then leave nothing running
        let path = format!("{}/session/{}", self.session.http.base(), self.session.id);
        client::delete_blocking(self.session.http.host(), &path);
        if let Some(pid) = self.pid {
            crate::driver::kill_tree(pid);
        }
        if let Some(dir) = self.marker_dir.take() {
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

fn check_options(opts: &LaunchOptions) -> Result<()> {
    if let Some(c) = opts.channel {
        bail!(
            "WebKit: `channel` {} names a Chrome or Edge build; leave it empty",
            c.name()
        );
    }
    if opts.single_process {
        bail!("WebKit has no single-process mode; leave single_process off");
    }
    if opts.block.any() {
        bail!(
            "WebKit: blocking images, fonts, media or stylesheets needs DevTools; use Chrome or Edge"
        );
    }
    Ok(())
}

fn has_display() -> bool {
    ["DISPLAY", "WAYLAND_DISPLAY"]
        .iter()
        .any(|v| std::env::var_os(v).is_some_and(|d| !d.is_empty()))
}

/// Start the driver on a free loopback port and wait until it answers `/status`. Returns the
/// process and the `host:port` it answered on (drivers listen on IPv4 or IPv6 loopback).
async fn start_driver(exe: &Path, marker: &Path) -> Result<(tokio::process::Child, String)> {
    let port = free_port()?;
    let mut child = tokio::process::Command::new(exe)
        .arg("-p")
        .arg(port.to_string())
        // marks the driver and the browser it starts, so watchdog::cleanup_leftovers can find
        // them if this process dies first
        .env("PNEUMATIC_PROFILE", marker)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("starting {}", exe.display()))?;
    let tail = Arc::new(std::sync::Mutex::new(VecDeque::<String>::new()));
    if let Some(stderr) = child.stderr.take() {
        let tail = tail.clone();
        // keep reading so a full pipe never stalls the driver
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(l)) = lines.next_line().await {
                tracing::debug!("webkit driver: {l}");
                let mut t = tail.lock().unwrap();
                if t.len() == 10 {
                    t.pop_front();
                }
                t.push_back(l);
            }
        });
    }
    let hosts = [format!("127.0.0.1:{port}"), format!("[::1]:{port}")];
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        if let Ok(Some(status)) = child.try_wait() {
            let last: Vec<String> = tail.lock().unwrap().iter().cloned().collect();
            bail!(
                "{} exited ({status}) before answering. Last output: {}",
                exe.display(),
                last.join(" | ")
            );
        }
        for h in &hosts {
            let http = Http::new(h.clone(), String::new(), Duration::from_secs(2));
            if http.call("GET", "/status", None).await.is_ok() {
                return Ok((child, h.clone()));
            }
        }
        if tokio::time::Instant::now() >= deadline {
            let pid = child.id();
            stop_driver(child, pid).await;
            bail!(
                "{} did not answer on port {port} within 30 s",
                exe.display()
            );
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn stop_driver(mut child: tokio::process::Child, pid: Option<u32>) {
    if let Some(pid) = pid {
        crate::driver::kill_tree(pid);
    }
    let _ = child.kill().await;
    let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
}

fn free_port() -> Result<u16> {
    let l = std::net::TcpListener::bind("127.0.0.1:0").context("finding a free port")?;
    Ok(l.local_addr()?.port())
}

/// The New Session body for this driver and these options.
pub(crate) fn capabilities(
    kind: WebKitDriverKind,
    opts: &LaunchOptions,
    browser: Option<&Path>,
    driver: Option<&Path>,
) -> Result<Value> {
    let mut m = Map::new();
    if kind != WebKitDriverKind::Safari {
        // pneumatic waits for the page itself, which lets the Blazor hook in early
        m.insert("pageLoadStrategy".into(), json!("none"));
    }
    // dialogs are dismissed, like Playwright, so a stray alert() never hangs a check
    m.insert("unhandledPromptBehavior".into(), json!("dismiss"));
    m.insert(
        "timeouts".into(),
        json!({
            "implicit": 0,
            "pageLoad": opts.timeout.as_millis().max(1) as u64,
            "script": SCRIPT_TIMEOUT.as_millis() as u64,
        }),
    );
    if opts.ignore_https_errors {
        m.insert("acceptInsecureCerts".into(), json!(true));
    }
    if let Some(p) = proxy_capability(opts.proxy.as_deref(), &opts.proxy_bypass)? {
        m.insert("proxy".into(), p);
    }
    match kind {
        WebKitDriverKind::Gtk | WebKitDriverKind::Wpe => {
            let key = if kind == WebKitDriverKind::Gtk {
                "webkitgtk:browserOptions"
            } else {
                "wpe:browserOptions"
            };
            // MiniBrowser of WPE knows --headless; WebKitGTK's has no such mode
            let headless = kind == WebKitDriverKind::Wpe
                && opts.headless
                && browser.is_none_or(|b| {
                    b.file_name()
                        .is_some_and(|n| n.to_string_lossy().contains("MiniBrowser"))
                });
            let mut o = Map::new();
            if let Some(b) = browser {
                o.insert("binary".into(), json!(b.to_string_lossy()));
            }
            // giving args (or a binary) replaces the driver's default `--automation`
            if browser.is_some() || headless || !opts.extra_args.is_empty() {
                let mut args = vec!["--automation".to_string()];
                if headless {
                    args.push("--headless".into());
                }
                args.extend(opts.extra_args.iter().cloned());
                o.insert("args".into(), json!(args));
            }
            if !o.is_empty() {
                m.insert(key.into(), Value::Object(o));
            }
        }
        WebKitDriverKind::Safari => {
            let stp = driver.is_some_and(|d| d.to_string_lossy().contains("Technology Preview"));
            m.insert(
                "browserName".into(),
                json!(if stp {
                    "Safari Technology Preview"
                } else {
                    "safari"
                }),
            );
            if !opts.extra_args.is_empty() {
                bail!("Safari takes no command-line arguments; leave extra_args empty");
            }
        }
        WebKitDriverKind::Other => {}
    }
    Ok(json!({"capabilities": {"alwaysMatch": Value::Object(m)}}))
}

/// The W3C `proxy` capability: `None` reads `PNEUMATIC_PROXY`, empty means none.
pub(crate) fn proxy_capability(proxy: Option<&str>, bypass: &[String]) -> Result<Option<Value>> {
    let env = std::env::var("PNEUMATIC_PROXY").ok();
    let Some(p) = proxy
        .or(env.as_deref())
        .map(str::trim)
        .filter(|p| !p.is_empty())
    else {
        return Ok(None);
    };
    let with_scheme = if p.contains("://") {
        p.to_string()
    } else {
        format!("http://{p}")
    };
    let u = url::Url::parse(&with_scheme).map_err(|e| anyhow!("proxy `{p}`: {e}"))?;
    if !u.username().is_empty() || u.password().is_some() {
        bail!("proxy `{p}`: give the address without a user name or password");
    }
    let host = u
        .host_str()
        .ok_or_else(|| anyhow!("proxy `{p}`: no host"))?;
    let port = u
        .port_or_known_default()
        .ok_or_else(|| anyhow!("proxy `{p}`: no port"))?;
    let addr = format!("{host}:{port}");
    let mut c = json!({"proxyType": "manual"});
    match u.scheme() {
        "http" | "https" => {
            c["httpProxy"] = json!(addr);
            c["sslProxy"] = json!(addr);
        }
        s @ ("socks4" | "socks5") => {
            c["socksProxy"] = json!(addr);
            c["socksVersion"] = json!(if s == "socks4" { 4 } else { 5 });
        }
        _ => bail!("proxy `{p}`: give host:port, http://host:port or socks5://host:port"),
    }
    let no: Vec<&str> = bypass
        .iter()
        .map(|b| b.trim())
        .filter(|b| !b.is_empty())
        .collect();
    if !no.is_empty() {
        c["noProxy"] = json!(no);
    }
    Ok(Some(c))
}

/// Find a WebKit WebDriver server: `PNEUMATIC_WEBKIT_DRIVER`, then `WebKitWebDriver` and
/// `WPEWebDriver` on the `PATH` and in the usual library folders (Linux), then `safaridriver`
/// (macOS, `/usr/bin/safaridriver`, then Safari Technology Preview's).
pub fn find_webkit_driver() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("PNEUMATIC_WEBKIT_DRIVER").filter(|p| !p.is_empty()) {
        return Some(PathBuf::from(p));
    }
    driver_candidates(
        std::env::var_os("PATH").as_deref(),
        cfg!(target_os = "macos"),
        cfg!(windows),
    )
    .into_iter()
    .find(|p| p.is_file())
}

/// Library folders where Linux distributions put WebKit's helper programs.
const LIB_DIRS: [&str; 6] = [
    "/usr/lib",
    "/usr/lib64",
    "/usr/libexec",
    "/usr/lib/x86_64-linux-gnu",
    "/usr/lib/aarch64-linux-gnu",
    "/usr/local/libexec",
];

pub(crate) fn driver_candidates(
    path: Option<&std::ffi::OsStr>,
    macos: bool,
    windows: bool,
) -> Vec<PathBuf> {
    let mut c: Vec<PathBuf> = Vec::new();
    let names: &[&str] = if macos {
        &["safaridriver"]
    } else if windows {
        &["WebKitWebDriver.exe"]
    } else {
        &["WebKitWebDriver", "WPEWebDriver"]
    };
    if let Some(path) = path {
        for dir in std::env::split_paths(path) {
            for n in names {
                c.push(dir.join(n));
            }
        }
    }
    if macos {
        c.push("/usr/bin/safaridriver".into());
        c.push("/Applications/Safari Technology Preview.app/Contents/MacOS/safaridriver".into());
    } else if !windows {
        for n in names {
            c.push(Path::new("/usr/bin").join(n));
        }
        for lib in LIB_DIRS {
            for (api, n) in [
                ("webkitgtk-6.0", "WebKitWebDriver"),
                ("webkit2gtk-4.1", "WebKitWebDriver"),
                ("webkit2gtk-4.0", "WebKitWebDriver"),
                ("wpe-webkit-2.0", "WPEWebDriver"),
                ("wpe-webkit-1.1", "WPEWebDriver"),
                ("wpe-webkit-1.0", "WPEWebDriver"),
            ] {
                c.push(Path::new(lib).join(api).join(n));
            }
        }
    }
    c
}

/// WPE's `MiniBrowser`, which distributions keep out of the `PATH` (the driver looks for it
/// on the `PATH` by default).
fn find_wpe_minibrowser() -> Option<PathBuf> {
    LIB_DIRS
        .iter()
        .flat_map(|lib| {
            ["wpe-webkit-2.0", "wpe-webkit-1.1", "wpe-webkit-1.0"]
                .map(|api| Path::new(lib).join(api).join("MiniBrowser"))
        })
        .find(|p| p.is_file())
}

/// Whether a browser path or name means WebKit: `webkit`, `safari`, `wpe`, `minibrowser`, or
/// one of the drivers (`WebKitWebDriver`, `WPEWebDriver`, `safaridriver`).
pub fn is_webkit(name_or_path: &str) -> bool {
    let last = name_or_path
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let last = last.strip_suffix(".exe").unwrap_or(&last);
    matches!(
        last,
        "webkit" | "safari" | "wpe" | "minibrowser" | "safaridriver"
    ) || last.starts_with("webkitwebdriver")
        || last.starts_with("wpewebdriver")
        || name_or_path.to_ascii_lowercase().contains("safari.app/")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts() -> LaunchOptions {
        LaunchOptions {
            // the tests must not read the machine's PNEUMATIC_PROXY
            proxy: Some(String::new()),
            ..LaunchOptions::default()
        }
    }

    #[test]
    fn capabilities_per_driver() {
        let c = capabilities(WebKitDriverKind::Gtk, &opts(), None, None).unwrap();
        let m = &c["capabilities"]["alwaysMatch"];
        assert_eq!(m["pageLoadStrategy"], "none");
        assert_eq!(m["unhandledPromptBehavior"], "dismiss");
        assert_eq!(m["timeouts"]["implicit"], 0);
        assert_eq!(m["timeouts"]["pageLoad"], 30_000);
        assert!(m.get("acceptInsecureCerts").is_none());
        // the driver's own MiniBrowser and --automation unless something is changed
        assert!(m.get("webkitgtk:browserOptions").is_none());
        assert!(m.get("browserName").is_none());

        let o = LaunchOptions {
            ignore_https_errors: true,
            extra_args: vec!["--enable-write-console-messages-to-stdout=true".into()],
            ..opts()
        };
        let c = capabilities(
            WebKitDriverKind::Gtk,
            &o,
            Some(Path::new("/opt/MiniBrowser")),
            None,
        )
        .unwrap();
        let m = &c["capabilities"]["alwaysMatch"];
        assert_eq!(m["acceptInsecureCerts"], true);
        assert_eq!(
            m["webkitgtk:browserOptions"],
            json!({
                "binary": "/opt/MiniBrowser",
                "args": ["--automation", "--enable-write-console-messages-to-stdout=true"],
            })
        );

        // WPE runs headless
        let c = capabilities(WebKitDriverKind::Wpe, &opts(), None, None).unwrap();
        assert_eq!(
            c["capabilities"]["alwaysMatch"]["wpe:browserOptions"],
            json!({"args": ["--automation", "--headless"]})
        );
        let headed = LaunchOptions {
            headless: false,
            ..opts()
        };
        let c = capabilities(WebKitDriverKind::Wpe, &headed, None, None).unwrap();
        assert!(
            c["capabilities"]["alwaysMatch"]
                .get("wpe:browserOptions")
                .is_none()
        );
        // another browser (cog...) is not given MiniBrowser's flag
        let c = capabilities(
            WebKitDriverKind::Wpe,
            &opts(),
            Some(Path::new("/usr/bin/cog")),
            None,
        )
        .unwrap();
        assert_eq!(
            c["capabilities"]["alwaysMatch"]["wpe:browserOptions"]["args"],
            json!(["--automation"])
        );

        let c = capabilities(
            WebKitDriverKind::Safari,
            &opts(),
            None,
            Some(Path::new("/usr/bin/safaridriver")),
        )
        .unwrap();
        let m = &c["capabilities"]["alwaysMatch"];
        assert_eq!(m["browserName"], "safari");
        assert!(m.get("pageLoadStrategy").is_none());
        let c = capabilities(
            WebKitDriverKind::Safari,
            &opts(),
            None,
            Some(Path::new(
                "/Applications/Safari Technology Preview.app/Contents/MacOS/safaridriver",
            )),
        )
        .unwrap();
        assert_eq!(
            c["capabilities"]["alwaysMatch"]["browserName"],
            "Safari Technology Preview"
        );
        let with_args = LaunchOptions {
            extra_args: vec!["--x".into()],
            ..opts()
        };
        assert!(capabilities(WebKitDriverKind::Safari, &with_args, None, None).is_err());

        let c = capabilities(WebKitDriverKind::Other, &opts(), None, None).unwrap();
        let m = c["capabilities"]["alwaysMatch"].as_object().unwrap();
        let mut keys: Vec<&str> = m.keys().map(String::as_str).collect();
        keys.sort();
        assert_eq!(
            keys,
            ["pageLoadStrategy", "timeouts", "unhandledPromptBehavior"]
        );
    }

    #[test]
    fn proxies_become_the_w3c_capability() {
        assert_eq!(proxy_capability(Some(""), &[]).unwrap(), None);
        assert_eq!(
            proxy_capability(Some("127.0.0.1:8080"), &["*.internal".into(), " ".into()])
                .unwrap()
                .unwrap(),
            json!({
                "proxyType": "manual",
                "httpProxy": "127.0.0.1:8080",
                "sslProxy": "127.0.0.1:8080",
                "noProxy": ["*.internal"],
            })
        );
        assert_eq!(
            proxy_capability(Some("socks5://10.0.0.1:1080"), &[])
                .unwrap()
                .unwrap(),
            json!({"proxyType": "manual", "socksProxy": "10.0.0.1:1080", "socksVersion": 5})
        );
        assert!(proxy_capability(Some("ftp://x:1"), &[]).is_err());
        assert!(proxy_capability(Some("http://u:pw@x:1"), &[]).is_err());
        let o = LaunchOptions {
            proxy: Some("http://proxy.test:3128".into()),
            ..LaunchOptions::default()
        };
        let c = capabilities(WebKitDriverKind::Gtk, &o, None, None).unwrap();
        assert_eq!(
            c["capabilities"]["alwaysMatch"]["proxy"]["httpProxy"],
            "proxy.test:3128"
        );
    }

    #[test]
    fn chrome_only_options_fail_clearly() {
        let o = LaunchOptions {
            channel: Some(crate::channel::Channel::Msedge),
            ..opts()
        };
        assert!(
            check_options(&o)
                .unwrap_err()
                .to_string()
                .contains("channel")
        );
        let o = LaunchOptions {
            single_process: true,
            ..opts()
        };
        assert!(
            check_options(&o)
                .unwrap_err()
                .to_string()
                .contains("single-process")
        );
        let o = LaunchOptions {
            block: crate::driver::BlockOptions {
                images: true,
                ..Default::default()
            },
            ..opts()
        };
        assert!(check_options(&o).is_err());
        assert!(check_options(&opts()).is_ok());
    }

    #[test]
    fn drivers_are_found_on_the_path_and_in_library_folders() {
        let path = std::env::join_paths(["/opt/wk/bin"]).unwrap();
        let linux = driver_candidates(Some(&path), false, false);
        assert_eq!(linux[0], Path::new("/opt/wk/bin/WebKitWebDriver"));
        assert_eq!(linux[1], Path::new("/opt/wk/bin/WPEWebDriver"));
        assert!(linux.contains(&PathBuf::from("/usr/bin/WebKitWebDriver")));
        assert!(linux.contains(&PathBuf::from(
            "/usr/lib/x86_64-linux-gnu/webkit2gtk-4.1/WebKitWebDriver"
        )));
        assert!(linux.contains(&PathBuf::from("/usr/libexec/wpe-webkit-2.0/WPEWebDriver")));
        let mac = driver_candidates(None, true, false);
        assert_eq!(mac[0], Path::new("/usr/bin/safaridriver"));
        assert_eq!(mac.len(), 2);
        assert!(driver_candidates(None, false, true).is_empty());

        assert_eq!(
            WebKitDriverKind::of(Path::new("/usr/bin/WebKitWebDriver")),
            WebKitDriverKind::Gtk
        );
        assert_eq!(
            WebKitDriverKind::of(Path::new("/usr/libexec/wpe-webkit-2.0/WPEWebDriver")),
            WebKitDriverKind::Wpe
        );
        assert_eq!(
            WebKitDriverKind::of(Path::new("/usr/bin/safaridriver")),
            WebKitDriverKind::Safari
        );
    }

    // ---------- a fake WebDriver server, in-process ----------

    type Seen = Arc<std::sync::Mutex<Vec<(String, String, Value)>>>;

    /// Serve WebDriver answers from `answer` on a loopback port; every request is recorded.
    async fn fake_driver(
        answer: impl Fn(&str, &str, &Value) -> (u16, Value) + Send + Sync + 'static,
    ) -> (String, Seen) {
        use crate::webdriver::http::{read_request, write_json};
        let answer = Arc::new(answer);
        let seen: Seen = Arc::default();
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        let s = seen.clone();
        tokio::spawn(async move {
            while let Ok((sock, _)) = l.accept().await {
                let (answer, seen) = (answer.clone(), s.clone());
                tokio::spawn(async move {
                    let mut sock = tokio::io::BufReader::new(sock);
                    while let Ok(Some(req)) = read_request(&mut sock, false).await {
                        let body: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
                        seen.lock().unwrap().push((
                            req.method.clone(),
                            req.path.clone(),
                            body.clone(),
                        ));
                        let (status, v) = answer(&req.method, &req.path, &body);
                        let out = serde_json::to_vec(&v).unwrap();
                        if write_json(sock.get_mut(), status, &out, req.keep_alive)
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                });
            }
        });
        (url, seen)
    }

    fn ok(v: Value) -> (u16, Value) {
        (200, json!({ "value": v }))
    }

    fn err(status: u16, code: &str, msg: &str) -> (u16, Value) {
        (
            status,
            json!({"value": {"error": code, "message": msg, "stacktrace": ""}}),
        )
    }

    /// A driver with one session, `s1`, and a page that answers like WebKit would.
    fn webkit_like() -> impl Fn(&str, &str, &Value) -> (u16, Value) + Send + Sync + 'static {
        let alerts = std::sync::atomic::AtomicU32::new(0);
        move |m, p, body| {
            let script = body["script"].as_str().unwrap_or("");
            match (m, p) {
                ("GET", "/status") => ok(json!({"ready": true, "message": "No sessions"})),
                ("POST", "/session") => ok(json!({
                    "sessionId": "s1",
                    "capabilities": {"browserName": "MiniBrowser", "browserVersion": "2.48.0"},
                })),
                ("GET", "/session/s1/window") => ok(json!("w1")),
                ("POST", "/session/s1/window") => ok(Value::Null),
                ("POST", "/session/s1/window/rect") => ok(json!({"x": 0, "y": 0})),
                ("POST", "/session/s1/window/new") => ok(json!({"handle": "w2", "type": "tab"})),
                ("DELETE", "/session/s1/window") => ok(json!(["w1"])),
                ("POST", "/session/s1/url") | ("POST", "/session/s1/actions") => ok(Value::Null),
                ("POST", "/session/s1/alert/dismiss") => ok(Value::Null),
                ("GET", "/session/s1/url") => ok(json!("http://fake.test/a")),
                ("GET", "/session/s1/title") => ok(json!("Fake")),
                ("GET", "/session/s1/screenshot") => ok(json!("iVBORw0KGgo=")),
                ("DELETE", "/session/s1") => ok(Value::Null),
                ("POST", "/session/s1/execute/sync") => {
                    if script.contains("__pneumaticNav ===") {
                        ok(json!(["new", "complete", "http://fake.test/a", false]))
                    } else {
                        ok(json!(true))
                    }
                }
                ("POST", "/session/s1/execute/async") => {
                    if script.contains("innerWidth") {
                        // 15 px of window frame: pneumatic grows the window to make up for it
                        ok(json!(["ok", "[1265,705]"]))
                    } else if script.contains("nope()") {
                        ok(json!(["err", "ReferenceError: Can't find variable: nope"]))
                    } else if script.contains("\nlet x = 1; x + 1\n") {
                        err(
                            500,
                            "javascript error",
                            "SyntaxError: Unexpected keyword 'let'",
                        )
                    } else if script.contains("(0, eval)") {
                        assert_eq!(body["args"], json!(["let x = 1; x + 1"]));
                        ok(json!(["ok", "2"]))
                    } else if script.contains("boom-alert")
                        && alerts.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 0
                    {
                        err(500, "unexpected alert open", "Dialog text: are you sure?")
                    } else {
                        ok(json!(["ok", "{\"answer\":42}"]))
                    }
                }
                _ => err(404, "unknown command", &format!("{m} {p}")),
            }
        }
    }

    fn requests(seen: &Seen) -> Vec<(String, String, Value)> {
        seen.lock().unwrap().clone()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn drives_a_webdriver_session_and_switches_between_tabs() {
        let (url, seen) = fake_driver(webkit_like()).await;
        let wk = WebKit::connect(&url, opts()).await.unwrap();
        assert_eq!(wk.session_id(), "s1");
        assert_eq!(wk.browser_name(), "MiniBrowser");
        assert_eq!(wk.version(), "2.48.0");
        assert_eq!(wk.kind(), WebKitDriverKind::Other);
        let r = requests(&seen);
        assert_eq!(r[0].1, "/session");
        assert_eq!(
            r[0].2["capabilities"]["alwaysMatch"]["pageLoadStrategy"],
            "none"
        );
        // the window is sized, then grown by the frame so the page gets 1280 x 720
        let rects: Vec<&Value> = r
            .iter()
            .filter(|x| x.1 == "/session/s1/window/rect")
            .map(|x| &x.2)
            .collect();
        assert_eq!(
            rects,
            [
                &json!({"width": 1280, "height": 720}),
                &json!({"width": 1295, "height": 735})
            ]
        );

        let t1 = wk.new_tab().await.unwrap();
        assert_eq!(t1.window_handle(), "w1");
        t1.goto("http://fake.test/a").await.unwrap();
        assert_eq!(t1.title().await.unwrap(), "Fake");
        assert_eq!(t1.eval("1 + 1").await.unwrap(), json!({"answer": 42}));
        let e = t1.eval("nope()").await.unwrap_err().to_string();
        assert!(e.contains("Can't find variable: nope"), "{e}");
        // several statements: retried as a program
        assert_eq!(t1.eval("let x = 1; x + 1").await.unwrap(), json!(2));
        // a dialog in the way is dismissed and the command sent again
        assert_eq!(
            t1.eval("'boom-alert'").await.unwrap(),
            json!({"answer": 42})
        );
        t1.press("Control+a").await.unwrap();
        let png = t1.screenshot(false).await.unwrap();
        assert_eq!(&png[..4], b"\x89PNG");

        let n = requests(&seen).len();
        let t2 = wk.new_tab().await.unwrap();
        assert_eq!(t2.window_handle(), "w2");
        assert_eq!(t2.url().await.unwrap(), "http://fake.test/a");
        assert_eq!(t1.title().await.unwrap(), "Fake");
        t2.close().await.unwrap();
        wk.close().await.unwrap();

        let r = requests(&seen);
        let after = &r[n..];
        // new tab, switched to and sized; then each command goes to its own tab, switching
        // only when another tab was current
        let switch = |h: &str| {
            (
                "POST".to_string(),
                "/session/s1/window".to_string(),
                json!({ "handle": h }),
            )
        };
        assert_eq!(after[0].1, "/session/s1/window/new");
        assert_eq!(after[1], switch("w2"));
        assert_eq!(after[2].1, "/session/s1/window/rect");
        let i = after.iter().position(|x| x.1 == "/session/s1/url").unwrap();
        assert_ne!(
            after[i - 1].1,
            "/session/s1/window",
            "w2 was current already"
        );
        assert_eq!(after[i + 1], switch("w1"));
        assert_eq!(after[i + 2].1, "/session/s1/title");
        assert_eq!(after[i + 3], switch("w2"));
        assert_eq!(
            (after[i + 4].0.as_str(), after[i + 4].1.as_str()),
            ("DELETE", "/session/s1/window")
        );
        let last = after.last().unwrap();
        assert_eq!(
            (last.0.as_str(), last.1.as_str()),
            ("DELETE", "/session/s1")
        );

        // goto: mark the old page, navigate, wait for the new document
        let urls: Vec<&Value> = r
            .iter()
            .filter(|x| x.1 == "/session/s1/url" && x.0 == "POST")
            .map(|x| &x.2)
            .collect();
        assert_eq!(urls, [&json!({"url": "http://fake.test/a"})]);
        assert!(r.iter().any(|x| x.1 == "/session/s1/alert/dismiss"));
        let keys = r
            .iter()
            .find(|x| x.1 == "/session/s1/actions")
            .map(|x| x.2.clone())
            .unwrap();
        assert_eq!(keys["actions"][0]["type"], "key");
        assert_eq!(keys["actions"][0]["actions"][0]["value"], "\u{E009}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn errors_come_back_with_their_webdriver_code() {
        let (url, _) = fake_driver(|m, p, b| match (m, p) {
            ("POST", "/session") => {
                if b["capabilities"]["alwaysMatch"]["platformName"] == "iOS" {
                    err(
                        500,
                        "session not created",
                        "Could not create a session: Allow remote automation is off",
                    )
                } else {
                    ok(json!({"sessionId": "s2", "capabilities": {}}))
                }
            }
            ("GET", "/session/s2/window") => ok(json!("w")),
            ("POST", "/session/s2/window/rect") => err(500, "unsupported operation", "no"),
            ("GET", "/session/s2/url") => err(404, "no such window", "the window was closed"),
            _ => ok(Value::Null),
        })
        .await;
        let e = WebKit::connect_with(&url, opts(), json!({"platformName": "iOS"}))
            .await
            .err()
            .unwrap();
        let shown = format!("{e:#}");
        assert!(shown.contains("session not created"), "{shown}");
        assert!(shown.contains("Allow remote automation"), "{shown}");
        assert!(
            WebKit::connect_with(&url, opts(), json!([1]))
                .await
                .is_err()
        );

        // a window that cannot be sized is only a warning
        let wk = WebKit::connect(&url, opts()).await.unwrap();
        let tab = wk.new_tab().await.unwrap();
        let e = tab.url().await.unwrap_err();
        assert_eq!(client::error_code(&e), Some("no such window"));
        assert_eq!(
            e.downcast_ref::<WebDriverError>().map(|w| w.status),
            Some(404)
        );
        wk.close().await.unwrap();
        assert!(
            WebKit::connect("https://127.0.0.1:1", opts())
                .await
                .is_err()
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dropping_without_close_still_ends_the_session() {
        let (url, seen) = fake_driver(webkit_like()).await;
        let wk = WebKit::connect(&format!("{url}/wd/hub"), opts()).await;
        // the path prefix is kept: the fake server knows no /wd/hub, so this fails
        assert!(wk.is_err());
        let wk = WebKit::connect(&url, opts()).await.unwrap();
        drop(wk);
        let r = requests(&seen);
        assert_eq!(
            (r.last().unwrap().0.as_str(), r.last().unwrap().1.as_str()),
            ("DELETE", "/session/s1")
        );
    }

    #[tokio::test]
    async fn a_dropped_keep_alive_connection_is_reopened() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host = l.local_addr().unwrap().to_string();
        let conns = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let c = conns.clone();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                c.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf).await;
                // promises keep-alive, then hangs up anyway
                let _ = s
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\n\r\n{\"value\":7}")
                    .await;
                drop(s);
            }
        });
        let http = Http::new(host, String::new(), Duration::from_secs(5));
        assert_eq!(http.call("GET", "/status", None).await.unwrap(), json!(7));
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(http.call("GET", "/status", None).await.unwrap(), json!(7));
        assert_eq!(conns.load(std::sync::atomic::Ordering::Relaxed), 2);
    }

    #[tokio::test]
    async fn a_driver_that_cannot_start_is_reported() {
        let o = LaunchOptions {
            executable: Some(PathBuf::from("/no/such/dir/WebKitWebDriver-missing")),
            ..opts()
        };
        let e = match WebKit::launch(o).await {
            Ok(_) => panic!("a missing driver started"),
            Err(e) => format!("{e:#}"),
        };
        // Linux CI without a display stops earlier, at the display check
        assert!(
            e.contains("WebKitWebDriver-missing") || e.contains("needs a display"),
            "{e}"
        );
    }

    #[test]
    fn recognises_webkit_by_name() {
        assert!(is_webkit("webkit"));
        assert!(is_webkit("Safari"));
        assert!(is_webkit("/usr/bin/WebKitWebDriver"));
        assert!(is_webkit("/usr/libexec/wpe-webkit-2.0/WPEWebDriver"));
        assert!(is_webkit("/usr/bin/safaridriver"));
        assert!(is_webkit("/Applications/Safari.app/Contents/MacOS/Safari"));
        assert!(is_webkit(r"C:\wk\WebKitWebDriver.exe"));
        assert!(!is_webkit("firefox"));
        assert!(!is_webkit("msedge"));
        assert!(!is_webkit("/opt/google/chrome/chrome"));
    }
}
