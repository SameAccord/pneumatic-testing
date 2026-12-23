//! Browser lifetime: launch or connect, isolated contexts, tabs, and a shutdown that leaves no
//! Chromium processes behind.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use chromiumoxide::cdp::browser_protocol::browser::{
    BrowserContextId, PermissionDescriptor, PermissionSetting, SetPermissionParams,
};
use chromiumoxide::cdp::browser_protocol::network::ResourceType;
use chromiumoxide::cdp::browser_protocol::target::{
    CreateBrowserContextParams, CreateTargetParams, GetTargetInfoParams, GetTargetsParams, TargetId,
};
use chromiumoxide::{Browser, BrowserConfig};
use tokio::task::JoinHandle;

use crate::observe::{self, Observations};
use crate::tab::Tab;

/// Which resource types to drop before they are downloaded. Saves bandwidth, decode work and
/// renderer memory; turn off for visual checks.
#[derive(Debug, Clone, Default)]
pub struct BlockOptions {
    pub images: bool,
    pub fonts: bool,
    pub media: bool,
    pub stylesheets: bool,
}

impl BlockOptions {
    pub fn any(&self) -> bool {
        self.images || self.fonts || self.media || self.stylesheets
    }
    /// DevTools resource type names (`Image`, `Font`, `Media`, `Stylesheet`).
    pub fn type_names(&self) -> Vec<String> {
        self.types()
            .iter()
            .filter_map(|t| serde_json::to_value(t).ok()?.as_str().map(String::from))
            .collect()
    }
    fn types(&self) -> Vec<ResourceType> {
        let mut v = Vec::new();
        if self.images {
            v.push(ResourceType::Image);
        }
        if self.fonts {
            v.push(ResourceType::Font);
        }
        if self.media {
            v.push(ResourceType::Media);
        }
        if self.stylesheets {
            v.push(ResourceType::Stylesheet);
        }
        v
    }
}

#[derive(Debug, Clone)]
pub struct LaunchOptions {
    /// Browser binary. Wins over `channel`. `None` looks at `PNEUMATIC_CHROME`, then `channel`.
    pub executable: Option<PathBuf>,
    /// Chrome, Edge, Playwright's Chromium or the headless shell (Playwright's `channel`
    /// names). `None` uses `PNEUMATIC_CHANNEL`, then auto-detects; see [`crate::channel`].
    pub channel: Option<crate::channel::Channel>,
    pub headless: bool,
    /// Needed when running as root in a container. Leave off on normal servers.
    pub no_sandbox: bool,
    pub viewport: (u32, u32),
    /// Default timeout for waits and actions (Playwright's default is 30 s).
    pub timeout: Duration,
    pub block: BlockOptions,
    /// Extra flags that trade features nobody uses in a test run for memory: one renderer per
    /// site instead of per frame (site isolation off), no component updates, no GPU. Off by
    /// default so results match stock Playwright behaviour; see README "memory saver".
    pub memory_saver: bool,
    /// Cap renderer processes (only with `memory_saver`). 0 = Chrome's default.
    pub renderer_process_limit: u32,
    /// Run the whole browser in one process (`--single-process`): browser, renderer, GPU and
    /// network service share one address space. The lightest way to run Chromium: about 45%
    /// less memory than the default process model on the headless shell (see
    /// bench/RESULTS.md "Lightest engine"). Implies [`LaunchOptions::memory_saver`]. Chromium
    /// does not support this mode for browsing: a renderer crash takes the whole browser
    /// with it, and nothing is sandboxed, so point it only at your own application. Meant for
    /// short synthetic checks (pneumatic-monitor's `single_process: true`), not long test suites.
    /// Best on the headless shell (one process, about 45% less memory); full Chrome keeps
    /// some helper processes (about 20% less); Microsoft Edge does not load pages in this
    /// mode, so launching Edge with it fails.
    pub single_process: bool,
    /// Turn off browser services a test run never uses ([`lean_args`]: field trials,
    /// translate, media router, optimisation hints, background services...). They change
    /// nothing a page can see; on by default. Off gives chromiumoxide's stock flags only, for
    /// comparing (see bench/RESULTS.md "Lean flags").
    pub lean: bool,
    pub ignore_https_errors: bool,
    pub extra_args: Vec<String>,
    /// Install the Blazor circuit hook in every new document (needed by
    /// [`Tab::wait_for_blazor`] with `require_circuit`). Cheap and harmless on other sites.
    pub blazor_hook: bool,
    /// Wait for Blazor to be ready before every action (click, fill, check...). See
    /// [`crate::blazor`].
    pub blazor: Option<crate::blazor::BlazorWait>,
    /// Send all traffic through this proxy, for example `http://127.0.0.1:8080` for OWASP ZAP
    /// or Burp: the signed-in test run becomes traffic their active scanner can attack.
    /// `None` uses `PNEUMATIC_PROXY` when set. Chrome skips the proxy for localhost unless told
    /// otherwise, so `<-loopback>` is added for you (local apps go through the proxy too).
    /// Install the proxy's CA certificate or set `ignore_https_errors` for HTTPS sites.
    pub proxy: Option<String>,
    /// Hosts that skip the proxy (Chrome's `--proxy-bypass-list` entries, such as
    /// `*.internal` or `10.0.0.0/8`).
    pub proxy_bypass: Vec<String>,
    /// Hosts the browser may sign in to with the Windows account it runs as (Kerberos or
    /// NTLM, "integrated authentication"), so an intranet app signs the test account in without
    /// a prompt. Chrome's `--auth-server-allowlist`: comma-joined, `*` wildcards allowed (for
    /// example `*.corp.example`). Empty: the browser's default (on Windows, sites in the Local
    /// intranet zone). An `AuthServerAllowlist` policy wins over this. Pneumatic never types a
    /// password: run the tests as the test account. See docs/locked-down-machines.md.
    pub auth_server_allowlist: Vec<String>,
    /// Fail every call at once with [`crate::ErrorKind::Unresponsive`] when the browser has
    /// not answered its DevTools endpoint for this long: frozen, not crashed (a hung or
    /// suspended process). Without it such a browser holds each call for its whole timeout.
    /// Default 20 s; `None` turns the probe off. See [`crate::frozen`].
    pub freeze_timeout: Option<Duration>,
    /// The same for each tab's page: fail when its main thread has not answered for this long
    /// (an endless script, a stuck renderer). Paused while a JavaScript dialog is open. Off by
    /// default (a page may legitimately work hard); pneumatic-monitor turns it on.
    pub page_freeze_timeout: Option<Duration>,
}

impl Default for LaunchOptions {
    fn default() -> Self {
        Self {
            executable: None,
            channel: None,
            headless: true,
            no_sandbox: false,
            viewport: (1280, 720),
            timeout: Duration::from_secs(30),
            block: BlockOptions::default(),
            memory_saver: false,
            renderer_process_limit: 0,
            single_process: false,
            lean: true,
            ignore_https_errors: false,
            extra_args: Vec::new(),
            blazor_hook: true,
            blazor: None,
            proxy: None,
            proxy_bypass: Vec::new(),
            auth_server_allowlist: Vec::new(),
            freeze_timeout: Some(Duration::from_secs(20)),
            page_freeze_timeout: None,
        }
    }
}

impl LaunchOptions {
    /// The low-memory profile: [`LaunchOptions::memory_saver`] (no GPU, one renderer per site,
    /// fewer background services) with at most 2 renderer processes. Pages still get their
    /// own isolated contexts; WebGL is unavailable because the GPU is off. Pair it with the
    /// headless shell (`Channel::HeadlessShell`) and one shared browser for the smallest
    /// footprint; see docs/low-memory.md.
    pub fn low_memory(mut self) -> Self {
        self.memory_saver = true;
        if self.renderer_process_limit == 0 {
            self.renderer_process_limit = 2;
        }
        self
    }
}

/// Browser flags for a proxy: the server, and a bypass list that sends loopback through it
/// as well (Chrome bypasses localhost by default, which would hide local apps from ZAP).
/// `proxy` of `None` reads `PNEUMATIC_PROXY`; empty means no proxy.
pub fn proxy_args(proxy: Option<&str>, bypass: &[String]) -> Result<Vec<String>> {
    let env = std::env::var("PNEUMATIC_PROXY").ok();
    let Some(p) = proxy
        .or(env.as_deref())
        .map(str::trim)
        .filter(|p| !p.is_empty())
    else {
        return Ok(Vec::new());
    };
    let with_scheme = if p.contains("://") {
        p.to_string()
    } else {
        format!("http://{p}")
    };
    let u = url::Url::parse(&with_scheme).map_err(|e| anyhow!("proxy `{p}`: {e}"))?;
    if !matches!(u.scheme(), "http" | "https" | "socks4" | "socks5") || u.host_str().is_none() {
        bail!("proxy `{p}`: give host:port, http://host:port or socks5://host:port");
    }
    if !u.username().is_empty() || u.password().is_some() {
        bail!("proxy `{p}`: Chrome does not take a user name or password in the proxy address");
    }
    let mut list: Vec<String> = vec!["<-loopback>".into()];
    list.extend(
        bypass
            .iter()
            .map(|b| b.trim().to_string())
            .filter(|b| !b.is_empty() && !b.contains([',', ';'])),
    );
    Ok(vec![
        format!("--proxy-server={}", with_scheme.trim_end_matches('/')),
        format!("--proxy-bypass-list={}", list.join(";")),
    ])
}

/// The integrated-authentication flag for [`LaunchOptions::auth_server_allowlist`]. Chromium
/// has `--auth-server-allowlist` only (the old `--auth-server-whitelist` is gone); Kerberos
/// delegation has no flag, only the `AuthNegotiateDelegateAllowlist` policy.
pub fn auth_args(allowlist: &[String]) -> Vec<String> {
    let hosts: Vec<&str> = allowlist
        .iter()
        .flat_map(|h| h.split(','))
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .collect();
    if hosts.is_empty() {
        return Vec::new();
    }
    vec![format!("--auth-server-allowlist={}", hosts.join(","))]
}

/// Flags [`LaunchOptions::lean`] adds on top of chromiumoxide's own defaults (which already
/// turn off background networking, sync, extensions, default apps, the hang monitor and
/// crash reporting). Each one stops a browser service that runs whether or not a test needs
/// it; none changes what a page sees, so tests behave the same with or without them.
pub fn lean_args() -> Vec<String> {
    [
        // the field-trial config of Chromium builds (Chrome for Testing, the headless shell)
        // turns experiments on at random; without it every run gets the same features
        "--disable-field-trial-config",
        // no first-run tasks, no Chrome Labs or service auto-start, no search engine prompt
        "--no-service-autorun",
        "--disable-search-engine-choice-screen",
        // `<a ping>` beacons and audio nobody hears
        "--no-pings",
        "--mute-audio",
        // services that download models, lists or keep connections: none matter in a test
        "--disable-features=Translate,OptimizationHints,OptimizationGuideModelDownloading,\
         MediaRouter,DialMediaRouteProvider,GlobalMediaControls,LensOverlay,\
         AutofillServerCommunication,CertificateTransparencyComponentUpdater,\
         InterestFeedContentSuggestions,CalculateNativeWinOcclusion",
    ]
    .into_iter()
    .map(String::from)
    .collect()
}

/// A new, empty profile folder for one browser run: `<temp>/pneumatic-<pid>-<time><seq>`.
/// Parallel workers in one process can read the same clock value, and two browsers given the
/// same profile hand off to each other (the second exits with code 21). The counter keeps every
/// launch's folder unique; it stays digits-only, which `watchdog::profile_owner` relies on.
pub(crate) fn new_profile_dir() -> Result<PathBuf> {
    static LAUNCHES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let seq = LAUNCHES.fetch_add(1, std::sync::atomic::Ordering::Relaxed) % 1_000_000;
    let profile_dir = std::env::temp_dir().join(format!(
        "pneumatic-{}-{}{:06}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0),
        seq
    ));
    std::fs::create_dir_all(&profile_dir)?;
    Ok(profile_dir)
}

/// Flags [`LaunchOptions::single_process`] adds: one process for everything. The network
/// service would otherwise still start as a utility process, and on Linux the zygote would
/// fork one regardless.
pub fn single_process_args() -> Vec<String> {
    let mut a: Vec<String> = [
        "--single-process",
        "--in-process-gpu",
        "--enable-features=NetworkServiceInProcess",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    if cfg!(target_os = "linux") {
        a.push("--no-zygote".into());
    }
    a
}

/// A page that is open in the browser (a tab, or a window of a desktop app).
#[derive(Debug, Clone, serde::Serialize)]
pub struct PageInfo {
    pub target_id: String,
    pub url: String,
    pub title: String,
}

impl PageInfo {
    /// Whether `text` (case-insensitive) is in the URL or the title. The title is the page's
    /// `<title>`, which for a desktop app is not always the window caption. Empty `text`
    /// matches any page that has loaded something (not `about:blank`).
    pub fn matches(&self, text: &str) -> bool {
        if text.is_empty() {
            return !self.url.is_empty() && self.url != "about:blank";
        }
        let needle = text.to_lowercase();
        self.url.to_lowercase().contains(&needle) || self.title.to_lowercase().contains(&needle)
    }
}

/// An isolated browser context: its own cookies, storage and cache, like a Playwright
/// `BrowserContext`. Many contexts share one Chromium process, which is far cheaper than
/// launching a browser per test.
#[derive(Debug, Clone)]
pub struct BrowserContext {
    pub id: BrowserContextId,
}

pub struct Driver {
    browser: Browser,
    handler: JoinHandle<()>,
    /// whether the browser is still there (see [`crate::liveness`]); each tab has a child
    liveness: Arc<crate::liveness::Liveness>,
    /// watches the launched browser's process (`None` when connected)
    process_watch: Option<JoinHandle<()>>,
    /// probes the browser for a freeze ([`LaunchOptions::freeze_timeout`])
    freeze_watch: Option<JoinHandle<()>>,
    profile_dir: Option<PathBuf>,
    chrome_pid: Option<u32>,
    channel: Option<crate::channel::Channel>,
    exe: Option<PathBuf>,
    opts: LaunchOptions,
    closed: bool,
    /// a browser that runs as a separate CDP server we started (Lightpanda)
    server: Option<std::process::Child>,
    /// put on every page this driver opens or adopts
    gate: Mutex<Option<crate::route::RequestGate>>,
}

impl Driver {
    /// Launch a fresh Chromium with a throwaway profile.
    pub async fn launch(opts: LaunchOptions) -> Result<Self> {
        let resolved =
            crate::channel::resolve(opts.executable.as_deref(), opts.channel, opts.headless)?;
        let exe = resolved.path.clone();
        if resolved.channel == Some(crate::channel::Channel::Lightpanda) {
            return Self::launch_lightpanda(exe, opts).await;
        }
        if opts.single_process && is_edge(&exe) {
            // measured: Edge starts, then never finishes its first navigation
            bail!(
                "single_process does not work with Microsoft Edge (pages never load); use the \
                 headless shell (chromium-headless-shell) or Chrome"
            );
        }
        let profile_dir = new_profile_dir()?;

        let mut b = BrowserConfig::builder()
            .chrome_executable(&exe)
            .user_data_dir(&profile_dir)
            .window_size(opts.viewport.0, opts.viewport.1)
            .viewport(None)
            .launch_timeout(Duration::from_secs(30))
            .request_timeout(opts.timeout.max(Duration::from_secs(10)))
            // port 0: Chrome picks a free port, so parallel runs never collide
            .port(0);
        if !opts.headless {
            b = b.with_head();
        } else if resolved.channel != Some(crate::channel::Channel::HeadlessShell) {
            // full Chrome and Edge: the new headless mode renders like the headed browser
            b = b.new_headless_mode();
        }
        if opts.no_sandbox {
            b = b.no_sandbox();
        }
        if opts.ignore_https_errors {
            // chromiumoxide respects HTTPS errors only when asked; default is to ignore them
        } else {
            b = b.respect_https_errors();
        }
        let mut args: Vec<String> = vec![
            "--no-default-browser-check".into(),
            "--disable-component-update".into(),
            "--disable-domain-reliability".into(),
            "--disable-notifications".into(),
            // Official Chrome builds keep a crash reporter on in headless mode, apart from the
            // one --disable-breakpad turns off. It can write a dump of a crashed renderer
            // before the browser hears of the crash, the likely reason a renderer crash took
            // about 25 s to reach the driver on the Ubuntu CI runner.
            "--disable-crash-reporter".into(),
            // No window at start: full Chrome and Edge would open the New Tab Page (several
            // renderers, about 90 MB) that no test uses; pages are opened with new_tab.
            "--no-startup-window".into(),
            // Every window pre-builds the address bar's WebUI pop-up in a renderer of its own
            // (about 20 MB per context) that headless runs never show. Measured with
            // bench/compare.py: 4 contexts on Chrome 159 went from 12 renderers and 318 MB to 5
            // and 140 MB (Playwright: 9 and 226 MB).
            "--disable-features=WebUIOmniboxPopup".into(),
            // Screenshots from a fresh surface instead of waiting for the next frame: 50 ms to
            // 34 ms in the headless shell (Playwright passes it too).
            "--enable-features=CDPScreenshotNewSurface".into(),
        ];
        if is_edge(&exe) {
            // On Windows, msedge.exe may start a second copy of itself (to leave an app-compat
            // layer) and exit with status 0. The driver is waiting on the first process's stderr
            // for the DevTools address, so the launch fails while a browser keeps running.
            args.push("--edge-skip-compat-layer-relaunch".into());
        }
        if opts.lean {
            args.extend(lean_args());
        }
        if opts.single_process {
            args.extend(single_process_args());
        }
        if opts.memory_saver || opts.single_process {
            args.extend([
                "--disable-gpu".into(),
                "--disable-software-rasterizer".into(),
                "--disable-site-isolation-trials".into(),
                "--disable-features=site-per-process,IsolateOrigins,OptimizationHints,MediaRouter,Translate,BackForwardCache".into(),
                "--disable-renderer-accessibility".into(),
            ]);
            if opts.renderer_process_limit > 0 {
                args.push(format!(
                    "--renderer-process-limit={}",
                    opts.renderer_process_limit
                ));
            }
        }
        args.extend(proxy_args(opts.proxy.as_deref(), &opts.proxy_bypass)?);
        args.extend(auth_args(&opts.auth_server_allowlist));
        args.extend(opts.extra_args.iter().cloned());
        // chromiumoxide writes each argument as `--{key}` or `--{key}={value}`, merging values
        // of the same key (so our `disable-features` joins its own). Passing "--flag" as is
        // would reach the browser as "----flag", which Chrome silently ignores.
        for a in &args {
            match split_flag(a) {
                (key, Some(value)) => b = b.arg((key, value)),
                (key, None) => b = b.arg(key),
            }
        }
        let config = b.build().map_err(|e| anyhow!("browser config: {e}"))?;

        // enterprise policy (Group Policy, /etc/opt/*/policies) can stop automation: log it
        // up front, and name it in the error if the launch fails (src/policy.rs)
        crate::policy::warn_once(&exe, opts.headless);
        let (mut browser, handler) = match Browser::launch(config).await {
            Ok(b) => b,
            Err(e) => {
                // nobody else knows this folder: tried again every few minutes, a launch that
                // fails would fill the disk
                let _ = std::fs::remove_dir_all(&profile_dir);
                let text = e.to_string();
                if let Some(m) = crate::policy::explain_launch_failure(&exe, opts.headless, &text) {
                    return Err(crate::error::Error::new(crate::error::ErrorKind::Launch, m).into());
                }
                return Err(anyhow::Error::new(e).context(format!("launching {}", exe.display())));
            }
        };
        let chrome_pid = browser.get_mut_child().and_then(|c| c.as_mut_inner().id());
        let liveness = crate::liveness::Liveness::root();
        let handler = crate::liveness::spawn_handler(handler, liveness.clone());
        let process_watch =
            chrome_pid.map(|pid| crate::liveness::spawn_process_watch(pid, liveness.clone()));
        let freeze_watch = spawn_freeze_watch(&browser, &opts, &liveness);
        Ok(Self {
            browser,
            handler,
            liveness,
            process_watch,
            freeze_watch,
            profile_dir: Some(profile_dir),
            chrome_pid,
            channel: resolved.channel,
            exe: Some(exe),
            opts,
            closed: false,
            gate: Mutex::new(None),
            server: None,
        })
    }

    /// Start Lightpanda as a CDP server on a free local port and connect to it (the trial
    /// `lightpanda` channel; see docs/low-memory.md). Its telemetry is turned off, and its log
    /// goes to a file in a throwaway folder that is shown if it fails to start.
    async fn launch_lightpanda(exe: PathBuf, opts: LaunchOptions) -> Result<Self> {
        if !opts.headless {
            bail!("lightpanda is headless only; pick chrome or msedge for a visible window");
        }
        let launch_err = |m: String| {
            anyhow::Error::new(crate::error::Error::new(crate::error::ErrorKind::Launch, m))
        };
        let dir = new_profile_dir()?;
        let log_path = dir.join("lightpanda.log");
        let log = std::fs::File::create(&log_path)?;
        let port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0")?;
            l.local_addr()?.port()
        };
        let mut child = std::process::Command::new(&exe)
            .args(["serve", "--host", "127.0.0.1", "--port", &port.to_string()])
            .args(&opts.extra_args)
            .env("LIGHTPANDA_DISABLE_TELEMETRY", "true")
            .stdin(std::process::Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            .spawn()
            .map_err(|e| launch_err(format!("starting {}: {e}", exe.display())))?;
        let pid = child.id();
        let tail = |p: &Path| {
            let t = std::fs::read_to_string(p).unwrap_or_default();
            let lines: Vec<&str> = t.lines().rev().take(10).collect();
            lines.into_iter().rev().collect::<Vec<_>>().join("\n")
        };
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            if let Ok(Some(status)) = child.try_wait() {
                let msg = format!("lightpanda exited at start ({status}): {}", tail(&log_path));
                let _ = std::fs::remove_dir_all(&dir);
                return Err(launch_err(msg));
            }
            if tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .is_ok()
            {
                break;
            }
            if Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                let msg = format!(
                    "lightpanda did not listen on port {port} within 15 s: {}",
                    tail(&log_path)
                );
                let _ = std::fs::remove_dir_all(&dir);
                return Err(launch_err(msg));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let ws = format!("ws://127.0.0.1:{port}/");
        let (browser, handler) = match Browser::connect(ws.clone()).await {
            Ok(b) => b,
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                let msg = format!("connecting to lightpanda at {ws}: {e}; {}", tail(&log_path));
                let _ = std::fs::remove_dir_all(&dir);
                return Err(launch_err(msg));
            }
        };
        let liveness = crate::liveness::Liveness::root();
        let handler = crate::liveness::spawn_handler(handler, liveness.clone());
        let process_watch = Some(crate::liveness::spawn_process_watch(pid, liveness.clone()));
        Ok(Self {
            browser,
            handler,
            liveness,
            process_watch,
            // Lightpanda's server is not Chromium's: its /json/version is not a liveness signal
            freeze_watch: None,
            profile_dir: Some(dir),
            chrome_pid: Some(pid),
            channel: Some(crate::channel::Channel::Lightpanda),
            exe: Some(exe),
            opts,
            closed: false,
            gate: Mutex::new(None),
            server: Some(child),
        })
    }

    /// Attach to a browser that is already running with `--remote-debugging-port`, e.g. one
    /// shared Chromium per server. `ws_url` is the `webSocketDebuggerUrl` from
    /// `http://127.0.0.1:9222/json/version`, or the `http://127.0.0.1:9222` address itself.
    pub async fn connect(ws_url: &str, opts: LaunchOptions) -> Result<Self> {
        let (browser, handler) = Browser::connect(ws_url.to_string()).await.map_err(|e| {
            anyhow::Error::new(crate::error::Error::new(
                crate::error::ErrorKind::Launch,
                format!("connecting to the browser at {ws_url}: {e}"),
            ))
        })?;
        let liveness = crate::liveness::Liveness::root();
        let handler = crate::liveness::spawn_handler(handler, liveness.clone());
        let freeze_watch = spawn_freeze_watch(&browser, &opts, &liveness);
        Ok(Self {
            browser,
            handler,
            liveness,
            process_watch: None,
            freeze_watch,
            profile_dir: None,
            chrome_pid: None,
            channel: None,
            exe: None,
            opts,
            closed: false,
            gate: Mutex::new(None),
            server: None,
        })
    }

    /// Why the browser can no longer be used (its process exited or was killed, the DevTools
    /// connection closed, or [`Driver::close`] ran), `None` while it works. Calls on its tabs
    /// fail at once with [`crate::ErrorKind::BrowserGone`] from then on.
    pub fn gone(&self) -> Option<crate::liveness::Gone> {
        self.liveness.gone()
    }

    /// The browser still works: not [`Driver::gone`], and its process (when launched) runs.
    pub fn is_alive(&self) -> bool {
        self.gone().is_none() && self.chrome_pid.is_none_or(crate::watchdog::process_alive)
    }

    pub fn options(&self) -> &LaunchOptions {
        &self.opts
    }

    /// The channel that was launched (`None` when connected, or for an unknown binary).
    pub fn channel(&self) -> Option<crate::channel::Channel> {
        self.channel
    }

    /// The browser binary that was launched (`None` when connected).
    pub fn executable(&self) -> Option<&Path> {
        self.exe.as_deref()
    }

    pub fn chrome_pid(&self) -> Option<u32> {
        self.chrome_pid
    }

    /// This run's throwaway profile folder (`None` when attached with [`Driver::connect`]).
    pub fn profile_dir(&self) -> Option<&Path> {
        self.profile_dir.as_deref()
    }

    pub fn browser(&self) -> &Browser {
        &self.browser
    }

    /// The browser's DevTools WebSocket address, for [`Driver::connect`] from another process
    /// (pneumatic-mcp's `test_debug` uses it to take over a failed test's page).
    pub fn ws_url(&self) -> &str {
        self.browser.websocket_address()
    }

    /// Take over a tab that is already open in this browser (one this driver did not open,
    /// typically after [`Driver::connect`]), by its DevTools target id (see
    /// [`Tab::target_id`]). Network and console are recorded from now on, not before. Works
    /// the same after [`Driver::launch`] (pop-ups, the start-up tab) and the same as
    /// [`Driver::adopt`].
    ///
    /// It does not call chromiumoxide's `Browser::fetch_targets`: that rebuilds the handler's
    /// record of every open target, which drops the channel each existing page handle sends
    /// on, so every [`Tab`] already held fails with "send failed because receiver is gone".
    /// It is not needed either: the handler turns on target discovery when it starts, in
    /// launched and connected browsers alike, so every open page is known to it already.
    pub async fn attach_tab(&self, target_id: &str) -> Result<Tab> {
        self.adopt(target_id).await
    }

    /// Put `gate` on every page opened or adopted from now on (see [`Tab::set_request_gate`]).
    /// The checks that open pages of their own (access control, sign-out, SignalR) are then held
    /// to the same addresses as the page they were started from.
    pub fn set_request_gate(&self, gate: Option<crate::route::RequestGate>) {
        *self.gate.lock().unwrap_or_else(|e| e.into_inner()) = gate;
    }

    /// New isolated context (cookies/storage of its own) in the same browser process.
    pub async fn new_context(&self) -> Result<BrowserContext> {
        let id = self
            .liveness
            .guard(async {
                Ok(self
                    .browser
                    .create_browser_context(CreateBrowserContextParams::default())
                    .await?)
            })
            .await?;
        Ok(BrowserContext { id })
    }

    /// Close a context and every tab in it.
    pub async fn close_context(&self, ctx: BrowserContext) -> Result<()> {
        self.browser.dispose_browser_context(ctx.id).await?;
        Ok(())
    }

    /// New tab in the default context.
    pub async fn new_tab(&self) -> Result<Tab> {
        self.open_tab(None).await
    }

    /// New tab inside an isolated context.
    pub async fn new_tab_in(&self, ctx: &BrowserContext) -> Result<Tab> {
        self.open_tab(Some(ctx.id.clone())).await
    }

    async fn open_tab(&self, ctx: Option<BrowserContextId>) -> Result<Tab> {
        let mut p = CreateTargetParams::builder().url("about:blank");
        if let Some(id) = ctx {
            p = p.browser_context_id(id);
        }
        let params = p.build().map_err(|e| anyhow!(e))?;
        let page = self
            .liveness
            .guard(async { Ok(self.browser.new_page(params).await?) })
            .await?;
        self.wrap_page(page).await
    }

    /// Pages open right now: tabs, or the windows of a desktop app attached with
    /// [`Driver::connect`] or [`crate::desktop::DesktopApp`]. DevTools' own pages are left out.
    pub async fn open_pages(&self) -> Result<Vec<PageInfo>> {
        let r = self.browser.execute(GetTargetsParams::default()).await?;
        Ok(r.result
            .target_infos
            .iter()
            .filter(|t| t.r#type == "page" && !t.url.starts_with("devtools://"))
            .map(|t| PageInfo {
                target_id: t.target_id.inner().clone(),
                url: t.url.clone(),
                title: t.title.clone(),
            })
            .collect())
    }

    /// Take over a page that is already open (an app window, a tab someone else opened), by
    /// its `target_id` from [`Driver::open_pages`]. The page is not reloaded: the network log
    /// and the Blazor hook start from now (the hook is in place from the next navigation).
    pub async fn adopt(&self, target_id: &str) -> Result<Tab> {
        let id = TargetId::new(target_id);
        let deadline = Instant::now() + Duration::from_secs(5);
        // a page that opened a moment ago may not be attached yet
        let page = loop {
            match self.browser.get_page(id.clone()).await {
                Ok(p) => break p,
                Err(_) if std::time::Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(50)).await
                }
                Err(e) => return Err(anyhow!("page {target_id} is not available: {e}")),
            }
        };
        self.wrap_page(page).await
    }

    /// Close an open page by its target id (from [`Driver::open_pages`]). A [`Tab`] for it
    /// stops working.
    pub async fn close_page(&self, target_id: &str) -> Result<()> {
        use chromiumoxide::cdp::browser_protocol::target::CloseTargetParams;
        self.browser
            .execute(CloseTargetParams::new(TargetId::new(target_id)))
            .await?;
        Ok(())
    }

    /// Target ids of the pages open now (to tell a new pop-up apart, see
    /// [`Driver::wait_for_popup`]).
    pub async fn page_ids(&self) -> Result<Vec<String>> {
        Ok(self
            .open_pages()
            .await?
            .into_iter()
            .map(|p| p.target_id)
            .collect())
    }

    /// Wait for a page that `opener` opened (`window.open`, a `target="_blank"` link) and that
    /// is not in `before` (from [`Driver::page_ids`], taken before the action), and take it
    /// over. A page opened with `noopener` still names its opener to DevTools.
    pub async fn wait_for_popup(
        &self,
        opener: &Tab,
        before: &[String],
        timeout: Duration,
    ) -> Result<Tab> {
        let me = opener.target_id();
        let start = std::time::Instant::now();
        loop {
            let r = self.browser.execute(GetTargetsParams::default()).await?;
            let found = r.result.target_infos.iter().find(|t| {
                t.r#type == "page"
                    && !before.contains(t.target_id.inner())
                    && t.opener_id.as_ref().is_some_and(|o| o.inner() == &me)
            });
            if let Some(t) = found {
                return self.adopt(t.target_id.inner()).await;
            }
            if start.elapsed() >= timeout {
                bail!(
                    "the page opened no new window within {} ms",
                    timeout.as_millis()
                );
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Run `action` on `opener` and take over the window it opens, like Playwright's
    /// `page.expect_popup()`.
    pub async fn expect_popup<T>(
        &self,
        opener: &Tab,
        action: impl std::future::Future<Output = Result<T>>,
    ) -> Result<(T, Tab)> {
        let before = self.page_ids().await?;
        let out = action.await?;
        let tab = self
            .wait_for_popup(opener, &before, opener.timeout())
            .await?;
        Ok((out, tab))
    }

    /// Grant permissions (`geolocation`, `notifications`, `clipboard-read`,
    /// `clipboard-write`, `camera`, `microphone`...) to `origin` (e.g.
    /// `https://app.example.test`; `None`: every origin) in a context (`None`: the default
    /// one). Like Playwright's `context.grant_permissions`; [`Driver::clear_permissions`]
    /// undoes it.
    pub async fn grant_permissions(
        &self,
        ctx: Option<&BrowserContext>,
        permissions: &[&str],
        origin: Option<&str>,
    ) -> Result<()> {
        let id = ctx.map(|c| c.id.clone());
        self.set_permissions(id, permissions, origin, PermissionSetting::Granted)
            .await
    }

    /// [`Driver::grant_permissions`] in whichever context `tab` belongs to.
    pub async fn grant_permissions_for(
        &self,
        tab: &Tab,
        permissions: &[&str],
        origin: &str,
    ) -> Result<()> {
        let info = self
            .browser
            .execute(
                GetTargetInfoParams::builder()
                    .target_id(TargetId::new(tab.target_id()))
                    .build(),
            )
            .await?;
        let id = info.result.target_info.browser_context_id.clone();
        self.set_permissions(id, permissions, Some(origin), PermissionSetting::Granted)
            .await
    }

    /// Put these permissions back to "ask" for `origin`.
    pub async fn clear_permissions(
        &self,
        ctx: Option<&BrowserContext>,
        permissions: &[&str],
        origin: Option<&str>,
    ) -> Result<()> {
        let id = ctx.map(|c| c.id.clone());
        self.set_permissions(id, permissions, origin, PermissionSetting::Prompt)
            .await
    }

    async fn set_permissions(
        &self,
        ctx: Option<BrowserContextId>,
        permissions: &[&str],
        origin: Option<&str>,
        setting: PermissionSetting,
    ) -> Result<()> {
        if let Some(o) = origin
            && !(o.starts_with("http://") || o.starts_with("https://"))
        {
            bail!("permissions need an origin like https://app.example.test (got `{o}`)");
        }
        for name in permissions {
            let mut p = SetPermissionParams::new(PermissionDescriptor::new(*name), setting.clone());
            p.origin = origin.map(|o| o.trim_end_matches('/').to_string());
            p.browser_context_id = ctx.clone();
            self.browser
                .execute(p)
                .await
                .map_err(|e| anyhow!("permission `{name}`: {e}"))?;
        }
        Ok(())
    }

    /// Wait for an open page whose URL or title contains `text` (case-insensitive) and take it
    /// over, for example a second window the app opens. An empty `text` takes the first page
    /// that has loaded something (not `about:blank`).
    pub async fn wait_for_page(&self, text: &str, timeout: Duration) -> Result<Tab> {
        self.wait_for_page_while(text, timeout, || Ok(())).await
    }

    /// [`Driver::wait_for_page`], calling `check` on every poll (an `Err` stops the wait).
    pub(crate) async fn wait_for_page_while(
        &self,
        text: &str,
        timeout: Duration,
        check: impl Fn() -> Result<()>,
    ) -> Result<Tab> {
        let start = std::time::Instant::now();
        loop {
            check()?;
            let pages = self.open_pages().await?;
            if let Some(p) = pages.iter().find(|p| p.matches(text)) {
                return self.adopt(&p.target_id).await;
            }
            if start.elapsed() >= timeout {
                let open = pages
                    .iter()
                    .map(|p| format!("\"{}\" {}", p.title, p.url))
                    .collect::<Vec<_>>()
                    .join(", ");
                bail!(
                    "no page {} after {} ms (open pages, by <title> and URL: {})",
                    if text.is_empty() {
                        "has loaded".to_string()
                    } else {
                        format!("matching \"{text}\"")
                    },
                    timeout.as_millis(),
                    if open.is_empty() { "none".into() } else { open }
                );
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Give a CDP page the driver's observers, Blazor hook, blocking and waits.
    async fn wrap_page(&self, page: chromiumoxide::Page) -> Result<Tab> {
        let liveness = crate::liveness::Liveness::child(&self.liveness);
        let obs = Arc::new(Mutex::new(Observations::default()));
        let mut tasks = crate::liveness::watch_page(&page, liveness.clone()).await?;
        if let Some(limit) = self.opts.page_freeze_timeout {
            let browser = crate::frozen::http_addr(self.ws_url())
                .filter(|_| self.channel != Some(crate::channel::Channel::Lightpanda))
                .map(|a| (a, self.liveness.clone()));
            tasks.extend(
                crate::frozen::spawn_page_probe(&page, liveness.clone(), browser, limit).await?,
            );
        }
        // Lightpanda (trial) lacks parts of the protocol: what it cannot record is left out
        // instead of failing every page, so the trial shows which flows still work
        let partial = self.channel == Some(crate::channel::Channel::Lightpanda);
        let soft = |what: &str, e: anyhow::Error| -> Result<()> {
            if partial {
                tracing::warn!("lightpanda: {what} unavailable: {e:#}");
                Ok(())
            } else {
                Err(e)
            }
        };
        match observe::attach(&page, obs.clone()).await {
            Ok(t) => tasks.extend(t),
            Err(e) => soft("network and console recording", e)?,
        }
        let events = Arc::new(crate::events::PageEvents::default());
        match crate::events::attach(&page, events.clone()).await {
            Ok(t) => tasks.extend(t),
            Err(e) => soft("page events", e)?,
        }
        if self.opts.blazor_hook
            && let Err(e) = page.evaluate_on_new_document(crate::blazor::HOOK_JS).await
        {
            soft("the Blazor hook", e.into())?;
        }
        // A page behind another tab of its window (the opener after a target=_blank pop-up)
        // is hidden: requestAnimationFrame stops, so the "stable" check before a click never
        // finishes. Focus emulation keeps every page we drive visible and focused, as
        // Playwright does. Best effort: a browser without it still works as before.
        if let Err(e) = page
            .execute(chromiumoxide::cdp::browser_protocol::emulation::SetFocusEmulationEnabledParams::new(true))
            .await
        {
            tracing::debug!("focus emulation: {e}");
        }
        let tab = Tab::new(page, obs, events, tasks, self.opts.timeout, liveness);
        tab.set_browser_pid(self.chrome_pid);
        let gate = self.gate.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if gate.is_some() {
            tab.set_request_gate(gate).await?;
        }
        tab.frames.set_ws_url(self.ws_url());
        if self.opts.block.any() {
            tab.set_blocked_types(self.opts.block.type_names()).await?;
        }
        tab.set_blazor_wait(self.opts.blazor.clone());
        Ok(tab)
    }

    /// Clean shutdown: ask Chrome to quit, wait, kill if it hangs, then kill any process that
    /// still uses this run's profile folder and delete the folder.
    pub async fn close(mut self) -> Result<()> {
        self.closed = true;
        self.liveness.mark_closed(crate::liveness::Gone::Browser(
            "the driver was closed".into(),
        ));
        if let Some(w) = self.process_watch.take() {
            w.abort();
        }
        if let Some(w) = self.freeze_watch.take() {
            w.abort();
        }
        if self.profile_dir.is_none() {
            // connected to someone else's browser: just detach
            self.handler.abort();
            return Ok(());
        }
        if let Some(mut child) = self.server.take() {
            // a CDP server we started (Lightpanda): it has no Browser.close, so stop it
            self.handler.abort();
            let _ = child.kill();
            let _ = tokio::task::spawn_blocking(move || child.wait()).await;
            if let Some(dir) = self.profile_dir.take() {
                remove_dir_retry(&dir).await;
            }
            return Ok(());
        }
        // a frozen browser cannot answer a request to quit: kill it straight away
        let frozen = matches!(self.gone(), Some(crate::liveness::Gone::Frozen(_)));
        let exited = !frozen && {
            let _ = tokio::time::timeout(Duration::from_secs(5), self.browser.close()).await;
            matches!(
                tokio::time::timeout(Duration::from_secs(5), self.browser.wait()).await,
                Ok(Ok(_))
            )
        };
        if !exited {
            if let Some(pid) = self.chrome_pid {
                kill_tree(pid);
            }
            let _ = self.browser.kill().await;
            let _ = tokio::time::timeout(Duration::from_secs(5), self.browser.wait()).await;
        }
        self.handler.abort();
        if let Some(dir) = self.profile_dir.take() {
            let left = reap_by_profile(&dir);
            if left > 0 {
                tracing::warn!("killed {left} leftover Chromium process(es)");
            }
            remove_dir_retry(&dir).await;
        }
        Ok(())
    }
}

/// Start the freeze probe for a browser reached on a local DevTools port.
fn spawn_freeze_watch(
    browser: &Browser,
    opts: &LaunchOptions,
    liveness: &Arc<crate::liveness::Liveness>,
) -> Option<JoinHandle<()>> {
    let limit = opts.freeze_timeout?;
    let addr = crate::frozen::http_addr(browser.websocket_address())?;
    Some(crate::frozen::spawn_browser_probe(
        addr,
        liveness.clone(),
        limit,
    ))
}

impl Drop for Driver {
    fn drop(&mut self) {
        if self.closed {
            return;
        }
        // Not closed with `close()` (panic, early return): make sure nothing is left running.
        if let Some(w) = self.freeze_watch.take() {
            w.abort();
        }
        if let Some(mut child) = self.server.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(pid) = self.chrome_pid {
            kill_tree(pid);
        }
        if let Some(dir) = self.profile_dir.take() {
            reap_by_profile(&dir);
            let _ = std::fs::remove_dir_all(&dir);
        }
        self.handler.abort();
        if let Some(w) = self.process_watch.take() {
            w.abort();
        }
    }
}

/// `--name=value` -> (`name`, Some(`value`)), `--name` -> (`name`, None). Leading dashes are
/// optional, so `extra_args` may be written either way.
fn split_flag(arg: &str) -> (&str, Option<&str>) {
    let a = arg.trim().trim_start_matches('-');
    match a.split_once('=') {
        Some((k, v)) => (k, Some(v)),
        None => (a, None),
    }
}

/// Microsoft Edge, by its binary name (`msedge.exe`, `msedge`, `microsoft-edge*`, or the macOS
/// app's `Microsoft Edge`), so a path from `--executable` is recognised too.
fn is_edge(exe: &Path) -> bool {
    // the last part after either slash, so a Windows path reads right on any OS
    let full = exe.to_string_lossy();
    let name = full
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    name.starts_with("msedge") || name.starts_with("microsoft-edge") || name == "microsoft edge"
}

/// Find a browser the way [`Driver::launch`] does with no executable or channel set:
/// `PNEUMATIC_CHROME`, `PNEUMATIC_CHANNEL`, then auto-detect (see [`crate::channel::auto_order`]).
pub fn find_chrome() -> Option<PathBuf> {
    crate::channel::resolve(None, None, true)
        .ok()
        .map(|r| r.path)
}

/// Kill a process and its children.
pub(crate) fn kill_tree(pid: u32) {
    #[cfg(windows)]
    {
        // Not taskkill.exe: starting one more process is slowest on an overloaded server,
        // which is where browsers freeze.
        for p in win::tree(pid) {
            win::terminate(p);
        }
    }
    #[cfg(unix)]
    {
        for child in unix_children(pid) {
            kill_tree(child);
        }
        unsafe {
            libc::kill(pid as i32, libc::SIGKILL);
        }
    }
}

#[cfg(windows)]
mod win {
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
        TerminateProcess,
    };

    /// `pid` and its descendants, parents first (so a parent cannot start a new child after
    /// its children are gone).
    pub fn tree(pid: u32) -> Vec<u32> {
        let mut all: Vec<(u32, u32)> = Vec::new();
        // SAFETY: the snapshot handle is checked and closed here; the entry's size is set
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snap != INVALID_HANDLE_VALUE {
                let mut e: PROCESSENTRY32W = std::mem::zeroed();
                e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
                let mut more = Process32FirstW(snap, &mut e);
                while more != 0 {
                    all.push((e.th32ProcessID, e.th32ParentProcessID));
                    more = Process32NextW(snap, &mut e);
                }
                CloseHandle(snap);
            }
        }
        let mut out = vec![pid];
        let mut i = 0;
        while i < out.len() {
            let parent = out[i];
            let born = started(parent);
            for &(p, pp) in &all {
                // Windows reuses process ids and keeps a dead parent's: a "child" older than
                // its parent belongs to someone else
                if pp == parent && p != 0 && !out.contains(&p) && started(p) >= born {
                    out.push(p);
                }
            }
            i += 1;
        }
        out
    }

    /// When a process started (100 ns units); 0 when it cannot be read.
    fn started(pid: u32) -> u64 {
        // SAFETY: the handle is checked and closed here; the outputs are valid
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h.is_null() {
                return 0;
            }
            let mut t: [FILETIME; 4] = std::mem::zeroed();
            let [a, b, c, d] = &mut t;
            let ok = GetProcessTimes(h, a, b, c, d);
            CloseHandle(h);
            if ok == 0 {
                return 0;
            }
            u64::from(t[0].dwHighDateTime) << 32 | u64::from(t[0].dwLowDateTime)
        }
    }

    pub fn terminate(pid: u32) {
        // SAFETY: the handle is checked and closed here
        unsafe {
            let h = OpenProcess(PROCESS_TERMINATE, 0, pid);
            if !h.is_null() {
                TerminateProcess(h, 1);
                CloseHandle(h);
            }
        }
    }
}

#[cfg(unix)]
fn unix_children(pid: u32) -> Vec<u32> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir("/proc") else {
        return out;
    };
    for e in rd.flatten() {
        let Some(p) = e.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        if let Ok(stat) = std::fs::read_to_string(format!("/proc/{p}/stat")) {
            // pid (comm) state ppid ...
            if let Some(rest) = stat.rsplit_once(')').map(|x| x.1) {
                let ppid = rest
                    .split_whitespace()
                    .nth(1)
                    .and_then(|s| s.parse::<u32>().ok());
                if ppid == Some(pid) {
                    out.push(p);
                }
            }
        }
    }
    out
}

/// Kill every process whose command line names this run's profile folder (Chromium passes
/// `--user-data-dir` to all its helpers). Returns how many were killed.
pub(crate) fn reap_by_profile(dir: &Path) -> usize {
    #[cfg(unix)]
    {
        let needle = dir.display().to_string();
        let me = std::process::id();
        let mut n = 0;
        let Ok(rd) = std::fs::read_dir("/proc") else {
            return 0;
        };
        for e in rd.flatten() {
            let Some(p) = e.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else {
                continue;
            };
            if p == me {
                continue;
            }
            if let Ok(cmd) = std::fs::read(format!("/proc/{p}/cmdline")) {
                let cmd = String::from_utf8_lossy(&cmd);
                if cmd.contains(&needle) {
                    unsafe {
                        libc::kill(p as i32, libc::SIGKILL);
                    }
                    n += 1;
                }
            }
        }
        n
    }
    #[cfg(windows)]
    {
        crate::watchdog::kill_by_profile(dir)
    }
}

pub(crate) async fn remove_dir_retry(dir: &Path) {
    for _ in 0..10 {
        match std::fs::remove_dir_all(dir) {
            Ok(()) => return,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(_) => tokio::time::sleep(Duration::from_millis(200)).await,
        }
    }
    tracing::warn!("could not delete profile folder {}", dir.display());
}

#[cfg(test)]
mod tests {
    use super::{PageInfo, auth_args, is_edge, lean_args, proxy_args, split_flag};

    #[cfg(windows)]
    #[test]
    fn kill_tree_takes_the_children_too() {
        use std::process::{Command, Stdio};
        use std::time::{Duration, Instant};
        // cmd starts ping and waits for it
        let mut parent = Command::new("cmd")
            .args(["/c", "ping -n 60 127.0.0.1"])
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let limit = Instant::now() + Duration::from_secs(20);
        let tree = loop {
            let t = super::win::tree(parent.id());
            if t.len() > 1 || Instant::now() > limit {
                break t;
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        assert!(tree.len() > 1, "ping did not start: {tree:?}");
        assert_eq!(tree[0], parent.id());
        assert!(!tree.contains(&std::process::id()));
        super::kill_tree(parent.id());
        parent.wait().unwrap();
        while tree.iter().any(|p| crate::watchdog::process_alive(*p)) {
            assert!(Instant::now() < limit, "still running: {tree:?}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    #[test]
    fn integrated_auth_flag() {
        assert!(auth_args(&[]).is_empty());
        assert_eq!(
            auth_args(&["*.corp.example".into(), " ehr.test, ,lab.test".into()]),
            vec!["--auth-server-allowlist=*.corp.example,ehr.test,lab.test".to_string()]
        );
        assert_eq!(
            split_flag(&auth_args(&["a.test".into()])[0]),
            ("auth-server-allowlist", Some("a.test"))
        );
    }

    #[test]
    fn proxy_flags_send_loopback_through_the_proxy() {
        let a = proxy_args(Some("127.0.0.1:8080"), &["*.internal".into(), "a,b".into()]).unwrap();
        assert_eq!(
            a,
            vec![
                "--proxy-server=http://127.0.0.1:8080".to_string(),
                "--proxy-bypass-list=<-loopback>;*.internal".to_string(),
            ]
        );
        let s = proxy_args(Some("socks5://proxy.test:1080/"), &[]).unwrap();
        assert_eq!(s[0], "--proxy-server=socks5://proxy.test:1080");
        assert!(proxy_args(Some("http://user:pw@proxy.test:8080"), &[]).is_err());
        assert!(proxy_args(Some("ftp://proxy.test"), &[]).is_err());
    }
    use std::path::Path;

    #[test]
    fn lean_flags_reach_the_browser_whole() {
        let a = lean_args();
        assert!(
            a.iter().all(|f| f.starts_with("--") && !f.contains(' ')),
            "{a:?}"
        );
        let features = a
            .iter()
            .find_map(|f| {
                split_flag(f)
                    .1
                    .filter(|_| f.starts_with("--disable-features"))
            })
            .unwrap();
        assert!(features.split(',').any(|f| f == "Translate"), "{features}");
        assert!(features.split(',').all(|f| !f.is_empty()));
        // site isolation and the back/forward cache change what pages see: memory_saver's
        assert!(!features.contains("site-per-process") && !features.contains("BackForwardCache"));
    }

    fn page(url: &str, title: &str) -> PageInfo {
        PageInfo {
            target_id: "T".into(),
            url: url.into(),
            title: title.into(),
        }
    }

    #[test]
    fn page_matching() {
        let main = page("https://0.0.0.1/", "Pneumatic Hybrid Fixture");
        let blank = page("about:blank", "");
        assert!(main.matches(""), "empty text takes any loaded page");
        assert!(!blank.matches(""), "about:blank has not loaded anything");
        assert!(main.matches("hybrid fixture"), "title, case-insensitive");
        assert!(main.matches("0.0.0.1"), "URL");
        assert!(!main.matches("Record details"));
    }

    #[test]
    fn flags_lose_their_dashes_and_split_on_the_first_equals() {
        assert_eq!(split_flag("--no-first-run"), ("no-first-run", None));
        assert_eq!(split_flag("no-first-run"), ("no-first-run", None));
        assert_eq!(
            split_flag("--disable-features=A,B"),
            ("disable-features", Some("A,B"))
        );
        assert_eq!(
            split_flag("--js-flags=--max-old-space-size=256"),
            ("js-flags", Some("--max-old-space-size=256"))
        );
    }

    #[tokio::test]
    async fn single_process_refuses_edge_before_starting_it() {
        let opts = super::LaunchOptions {
            executable: Some(r"C:\nowhere\msedge.exe".into()),
            single_process: true,
            ..Default::default()
        };
        let e = super::Driver::launch(opts).await.err().unwrap().to_string();
        assert!(e.contains("does not work with Microsoft Edge"), "{e}");
    }

    #[test]
    fn edge_is_recognised_by_binary_name() {
        assert!(is_edge(Path::new(
            r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe"
        )));
        assert!(is_edge(Path::new("/usr/bin/microsoft-edge-stable")));
        assert!(is_edge(Path::new(
            "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge"
        )));
        assert!(!is_edge(Path::new(
            r"C:\Program Files\Google\Chrome\Application\chrome.exe"
        )));
        assert!(!is_edge(Path::new("/usr/bin/chromium")));
    }
}
