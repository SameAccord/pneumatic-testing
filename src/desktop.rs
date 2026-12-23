//! Windows desktop apps whose UI is a WebView2: Blazor Hybrid (`BlazorWebView` in WinForms,
//! WPF or .NET MAUI) and any other WebView2 app.
//!
//! WebView2 is Chromium, so the same DevTools protocol that drives Chrome and Edge drives the
//! app's UI. [`DesktopApp::launch`] starts the app with WebView2's
//! `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--remote-debugging-port=...`, waits for the port,
//! attaches, and hands back the app's window as a normal [`Tab`]: locators, auto-wait,
//! `expect`, the data checks, the personal-data scan, axe-core and traces all work unchanged.
//!
//! ```no_run
//! # async fn demo() -> anyhow::Result<()> {
//! use pneumatic::desktop::{AppOptions, DesktopApp};
//! let app = DesktopApp::launch(AppOptions::new(r"C:\Program Files\MyApp\MyApp.exe")).await?;
//! let tab = app.main_tab().await?;
//! tab.fill("#record", "REC-0042").await?;
//! tab.click("text=Search").await?;
//! pneumatic::expect(&tab, "#result .name").to_have_text("Example, Alice").await?;
//! app.close().await?;
//! # Ok(()) }
//! ```
//!
//! By default each launch gets a fresh, throwaway WebView2 profile
//! (`WEBVIEW2_USER_DATA_FOLDER` in the temp folder, deleted on close). That keeps runs apart,
//! and it matters for another reason: WebView2 shares one browser process between app
//! instances that use the same profile folder, and a second instance ignores new browser
//! arguments, so the debug port would never open while the app is already running.
//!
//! What does not apply to an app's WebView: response headers, cookies and TLS are made up by
//! the app (it serves its UI from memory, at `https://0.0.0.1/` for Blazor Hybrid), so the
//! header, cookie and transport checks of [`crate::security`] say nothing about it. Calls the
//! app makes from .NET (`HttpClient`, SQL) never pass through the WebView and are not seen.
//! There is no SignalR circuit: wait with [`crate::BlazorWait::hybrid`].
//!
//! **Security:** while the app runs, anything on the machine that can reach `127.0.0.1` can
//! drive it through the debug port. Use this on build and test machines, not on a machine
//! where real users work with real data.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::driver::{Driver, LaunchOptions};
use crate::tab::Tab;

/// How to start a WebView2 app.
#[derive(Debug, Clone)]
pub struct AppOptions {
    /// The app's executable.
    pub exe: PathBuf,
    pub args: Vec<String>,
    /// Working folder (default: the executable's folder, as when started from Explorer).
    pub cwd: Option<PathBuf>,
    /// Extra environment variables for the app.
    pub env: Vec<(String, String)>,
    /// A fresh WebView2 profile per launch, deleted on close (default `true`). Turn off to
    /// test with the profile the app normally uses (saved settings, cached data); then close
    /// every other instance of the app first.
    pub isolate: bool,
    /// Fixed DevTools port. `None` picks one: with `isolate`, Chromium chooses a free port
    /// and reports it in the profile folder, so parallel runs never collide.
    pub port: Option<u16>,
    /// How long to wait for the app to start and show a page (default 60 s).
    pub start_timeout: Duration,
    /// Which window to hand back from [`DesktopApp::main_tab`]: text in its URL or title.
    /// `None`: the first window that has loaded a page.
    pub page: Option<String>,
    /// Reload the page right after attaching, so the network log, the security and personal
    /// data scans and the Blazor hook see the page from its first request. The app's state
    /// in the page (anything not kept in .NET) is lost. Default `false`.
    pub reload: bool,
    /// Extra Chromium flags for the WebView (added to `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS`).
    pub browser_args: Vec<String>,
    /// How long [`DesktopApp::close`] lets the app close its windows and exit by itself before
    /// ending it (default 15 s: WebView2 apps often take 5 to 10 s to shut down, and a clean
    /// exit lets the app save its own state).
    pub close_grace: Duration,
    /// Timeouts, Blazor waits and resource blocking for the tabs. The browser fields
    /// (`executable`, `channel`, `headless`, `viewport`...) do not apply: the app owns its
    /// WebView.
    pub launch: LaunchOptions,
}

impl AppOptions {
    pub fn new(exe: impl Into<PathBuf>) -> Self {
        Self {
            exe: exe.into(),
            args: Vec::new(),
            cwd: None,
            env: Vec::new(),
            isolate: true,
            port: None,
            start_timeout: Duration::from_secs(60),
            page: None,
            reload: false,
            browser_args: Vec::new(),
            close_grace: Duration::from_secs(15),
            launch: LaunchOptions::default(),
        }
    }
}

/// A running app process with its DevTools port open. Closing it (or dropping it) ends the
/// app with its whole process tree and deletes the throwaway profile.
///
/// On Windows the app runs in a job object from its first instruction, so every process it
/// starts (the WebView2 browser, renderers, the crash handler) belongs to it: closing ends all
/// of them, and if the test runner itself is killed, Windows ends the app too.
pub struct AppProcess {
    child: Mutex<Child>,
    #[cfg(windows)]
    job: Option<win::Job>,
    pid: u32,
    port: u16,
    ws_url: String,
    exe: PathBuf,
    user_data_dir: Option<PathBuf>,
    /// The WebView2 browser's own flags, once seen (for the start error).
    browser: Option<BrowserFlags>,
    closed: bool,
}

impl AppProcess {
    /// Start the app and wait until its WebView2 answers on the DevTools port.
    pub async fn start(opts: &AppOptions) -> Result<Self> {
        if !opts.exe.is_file() {
            bail!("app not found: {}", opts.exe.display());
        }
        // absolute: the app starts in its own folder, and a relative program path next to a
        // working directory is read differently by different platforms (Rust's docs say so)
        let exe = &std::path::absolute(&opts.exe)
            .with_context(|| format!("finding {}", opts.exe.display()))?;
        let user_data_dir = if opts.isolate {
            // named like Driver::launch's profiles, so cleanup_leftovers finds it if this
            // runner is killed
            let dir = std::env::temp_dir().join(format!(
                "pneumatic-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0)
            ));
            std::fs::create_dir_all(&dir)?;
            Some(dir)
        } else {
            None
        };
        let port = match (opts.port, &user_data_dir) {
            (Some(p), _) => p,
            (None, Some(_)) => 0,
            (None, None) => free_port()?,
        };
        let mut browser_args = vec![format!("--remote-debugging-port={port}")];
        browser_args.extend(opts.browser_args.iter().cloned());
        // keep flags the machine already sets for WebView2
        if let Ok(existing) = std::env::var("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS")
            && !existing.trim().is_empty()
        {
            browser_args.insert(0, existing);
        }

        let mut cmd = Command::new(exe);
        cmd.args(&opts.args)
            .env(
                "WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS",
                browser_args.join(" "),
            )
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Some(dir) = &user_data_dir {
            cmd.env("WEBVIEW2_USER_DATA_FOLDER", dir);
        }
        match (&opts.cwd, exe.parent()) {
            (Some(c), _) => {
                cmd.current_dir(c);
            }
            (None, Some(p)) if !p.as_os_str().is_empty() => {
                cmd.current_dir(p);
            }
            _ => {}
        }
        for (k, v) in &opts.env {
            cmd.env(k, v);
        }
        // start suspended, put it in the job, then let it run: nothing it starts can escape
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(win::CREATE_SUSPENDED);
        }
        #[cfg_attr(not(windows), allow(unused_mut))] // killed on Windows only
        let mut child = cmd
            .spawn()
            .with_context(|| format!("starting {}", exe.display()))?;
        let pid = child.id();
        #[cfg(windows)]
        let job = {
            let job = win::Job::new().and_then(|j| j.assign(&child).map(|()| j));
            if let Err(e) = win::resume(pid) {
                let _ = child.kill();
                return Err(e).with_context(|| format!("resuming {}", exe.display()));
            }
            match job {
                Ok(j) => Some(j),
                Err(e) => {
                    tracing::warn!(
                        "app runs without a job object ({e}); cleanup falls back to taskkill"
                    );
                    None
                }
            }
        };
        let mut app = Self {
            child: Mutex::new(child),
            #[cfg(windows)]
            job,
            pid,
            port,
            ws_url: String::new(),
            exe: exe.clone(),
            user_data_dir,
            browser: None,
            closed: false,
        };
        app.wait_for_port(opts.start_timeout).await?;
        Ok(app)
    }

    async fn wait_for_port(&mut self, timeout: Duration) -> Result<()> {
        let start = Instant::now();
        let mut last_look: Option<Instant> = None;
        loop {
            if let Some(status) = self.exit_status() {
                bail!(
                    "{} exited ({}) before its WebView2 opened the DevTools port",
                    self.exe.display(),
                    describe_exit(&status)
                );
            }
            if self.port == 0
                && let Some(dir) = &self.user_data_dir
            {
                self.port = active_port(dir).unwrap_or(0);
            }
            // The app may pass its own profile folder in code (BlazorWebView uses
            // %LOCALAPPDATA%\<app>.WebView2), and then the WebView2 browser does not use ours.
            // So look at the browser's own command line for its profile and port, once a second.
            if self.port == 0 && last_look.is_none_or(|t| t.elapsed() >= Duration::from_secs(1)) {
                last_look = Some(Instant::now());
                self.browser = webview2_browser(self.pid);
                if let Some(b) = &self.browser {
                    if let Some(p) = b.port.filter(|p| *p != 0) {
                        self.port = p;
                    } else if let Some(dir) = &b.user_data_dir {
                        self.port = active_port(dir).unwrap_or(0);
                    }
                }
            }
            if self.port != 0
                && let Ok(Some(ws)) = ws_url(self.port).await
            {
                self.ws_url = ws;
                return Ok(());
            }
            if start.elapsed() >= timeout {
                bail!(
                    "{} did not open a WebView2 DevTools port within {} ms.\n{}\nIs its UI a \
                     WebView2 (Blazor Hybrid, WinForms/WPF WebView2)? Is the WebView2 runtime \
                     installed? With isolate off, close every other instance of the app first: \
                     instances that share a profile folder share one browser process, which \
                     ignores new arguments. An app that sets its own user data folder or \
                     browser arguments in code may also override these settings.",
                    self.exe.display(),
                    timeout.as_millis(),
                    self.start_facts()
                );
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// What can be seen of a start that never opened the port: the app's processes, the
    /// profile folder, the port.
    fn start_facts(&self) -> String {
        let mut facts = Vec::new();
        let names = crate::watchdog::process_tree_names(self.pid);
        facts.push(match names.len() {
            0 => "  processes: unknown (no process information)".to_string(),
            1 => format!(
                "  processes: only {} itself (no WebView2 process, msedgewebview2.exe, started)",
                names[0]
            ),
            _ => format!("  processes: {}", names.join(", ")),
        });
        #[cfg(windows)]
        if let Some(j) = &self.job {
            facts.push(format!("  processes in its job: {}", j.active_processes()));
        }
        if let Some(dir) = &self.user_data_dir {
            facts.push(format!(
                "  profile folder {}: {}",
                dir.display(),
                folder_listing(dir)
            ));
            let eb = dir.join("EBWebView");
            if eb.is_dir() {
                facts.push(format!("  EBWebView: {}", folder_listing(&eb)));
            }
        }
        if let Some(b) = &self.browser {
            facts.push(format!(
                "  WebView2 browser profile: {}",
                b.user_data_dir
                    .as_deref()
                    .map(|d| d.display().to_string())
                    .unwrap_or_else(|| "not on its command line".into())
            ));
            facts.push(match b.port {
                Some(p) => {
                    format!("  WebView2 browser was started with --remote-debugging-port={p}")
                }
                None => "  WebView2 browser was started without --remote-debugging-port \
                         (WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS was not applied)"
                    .to_string(),
            });
        }
        facts.push(if self.port == 0 {
            "  port: none reported (no DevToolsActivePort file)".to_string()
        } else {
            format!(
                "  port: {}, but /json/version did not answer with a WebSocket URL",
                self.port
            )
        });
        facts.join("\n")
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// The DevTools port the app's WebView2 listens on (127.0.0.1 only).
    pub fn port(&self) -> u16 {
        self.port
    }

    /// The browser's DevTools WebSocket URL, for [`Driver::connect`].
    pub fn ws_url(&self) -> &str {
        &self.ws_url
    }

    /// The throwaway WebView2 profile (`None` with `isolate: false`).
    pub fn user_data_dir(&self) -> Option<&Path> {
        self.user_data_dir.as_deref()
    }

    /// `Some` once the app has exited (or crashed), with its exit code.
    pub fn exit_status(&self) -> Option<ExitStatus> {
        self.child.lock().ok()?.try_wait().ok().flatten()
    }

    /// An error if the app is no longer running, with its exit code: call it when an action
    /// fails, to tell "the app crashed" from "the element was not there".
    pub fn ensure_running(&self) -> Result<()> {
        if let Some(status) = self.exit_status() {
            bail!(
                "{} is no longer running ({})",
                self.exe.display(),
                describe_exit(&status)
            );
        }
        Ok(())
    }

    /// Close the app: ask its windows to close, give it `grace` to exit, then end the whole
    /// process tree. Deletes the throwaway profile. Returns how it exited, when it did so by
    /// itself.
    pub async fn close(mut self, grace: Duration) -> Result<Option<ExitStatus>> {
        self.closed = true;
        let t0 = Instant::now();
        let mut status = self.exit_status();
        if status.is_none() {
            let windows = ask_to_close(self.pid);
            tracing::debug!("asked pid {} to close {windows} window(s)", self.pid);
            let start = Instant::now();
            while windows > 0 && start.elapsed() < grace {
                if let Some(s) = self.exit_status() {
                    status = Some(s);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
        match status {
            Some(_) => tracing::debug!(
                "pid {} exited by itself ({} ms)",
                self.pid,
                t0.elapsed().as_millis()
            ),
            None => tracing::debug!(
                "pid {} still running after {} ms: ending it",
                self.pid,
                t0.elapsed().as_millis()
            ),
        }
        // end the app if it is still running, and the WebView2 helpers either way
        self.end_tree(Duration::from_secs(10)).await;
        tracing::debug!("process tree gone ({} ms)", t0.elapsed().as_millis());
        if let Some(dir) = self.user_data_dir.take() {
            let start = Instant::now();
            loop {
                match std::fs::remove_dir_all(&dir) {
                    Ok(()) => break,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
                    Err(e) if start.elapsed() > Duration::from_secs(10) => {
                        tracing::warn!(
                            "could not delete the app profile {}: {e} (cleanup_leftovers removes it later)",
                            dir.display()
                        );
                        break;
                    }
                    Err(_) => {
                        // a helper outside the job (or with no job) may still hold it
                        crate::driver::reap_by_profile(&dir);
                        tokio::time::sleep(Duration::from_millis(200)).await
                    }
                }
            }
        }
        Ok(status)
    }

    /// End the app and everything it started, and wait (up to `wait`) until they are gone.
    async fn end_tree(&self, wait: Duration) {
        #[cfg(windows)]
        if let Some(job) = &self.job {
            job.terminate();
            if let Ok(mut c) = self.child.lock() {
                let _ = c.wait();
            }
            let start = Instant::now();
            while job.active_processes() > 0 && start.elapsed() < wait {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            return;
        }
        if self.exit_status().is_none() {
            crate::driver::kill_tree(self.pid);
        }
        if let Ok(mut c) = self.child.lock() {
            let _ = c.kill();
            let _ = c.wait();
        }
        if let Some(dir) = &self.user_data_dir {
            let start = Instant::now();
            while crate::driver::reap_by_profile(dir) > 0 && start.elapsed() < wait {
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
    }
}

impl Drop for AppProcess {
    fn drop(&mut self) {
        if self.closed {
            return;
        }
        #[cfg(windows)]
        let has_job = match &self.job {
            Some(job) => {
                job.terminate();
                for _ in 0..100 {
                    if job.active_processes() == 0 {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(30));
                }
                true
            }
            None => false,
        };
        #[cfg(not(windows))]
        let has_job = false;
        if !has_job && self.exit_status().is_none() {
            crate::driver::kill_tree(self.pid);
        }
        if let Ok(mut c) = self.child.lock() {
            let _ = c.kill();
            let _ = c.wait();
        }
        if let Some(dir) = self.user_data_dir.take() {
            // a short, blocking retry; cleanup_leftovers removes what is left once this
            // runner has exited
            for _ in 0..15 {
                crate::driver::reap_by_profile(&dir);
                match std::fs::remove_dir_all(&dir) {
                    Ok(()) => break,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
                    Err(_) => std::thread::sleep(Duration::from_millis(200)),
                }
            }
        }
    }
}

/// A WebView2 app started by pneumatic, with a [`Driver`] attached to its WebView.
pub struct DesktopApp {
    process: AppProcess,
    driver: Driver,
    opts: AppOptions,
}

impl DesktopApp {
    /// Start the app and attach to its WebView. Use [`DesktopApp::main_tab`] for its window.
    pub async fn launch(opts: AppOptions) -> Result<Self> {
        let process = AppProcess::start(&opts).await?;
        let driver = Driver::connect(process.ws_url(), opts.launch.clone())
            .await
            .context("attaching to the app's WebView2")?;
        Ok(Self {
            process,
            driver,
            opts,
        })
    }

    /// The app's main window as a [`Tab`]: the window chosen by [`AppOptions::page`], or the
    /// first one that has loaded a page. Waits up to `start_timeout` for it.
    pub async fn main_tab(&self) -> Result<Tab> {
        let page = self.opts.page.as_deref().unwrap_or("");
        let tab = self.wait_for_window(page, self.opts.start_timeout).await?;
        if self.opts.reload {
            tab.reload().await?;
        }
        Ok(tab)
    }

    /// Wait for a window whose URL or title contains `text` (case-insensitive), for example a
    /// second window the app opens, and take it over. The title is the page's `<title>`, not
    /// the window caption the app may set in .NET. Fails at once if the app exits.
    pub async fn wait_for_window(&self, text: &str, timeout: Duration) -> Result<Tab> {
        self.driver
            .wait_for_page_while(text, timeout, || self.ensure_running())
            .await
    }

    /// The windows (pages) the app has open.
    pub async fn windows(&self) -> Result<Vec<crate::driver::PageInfo>> {
        self.driver.open_pages().await
    }

    /// An error if the app is no longer running, with its exit code: call it when an action
    /// fails, to tell "the app crashed" from "the element was not there".
    pub fn ensure_running(&self) -> Result<()> {
        self.process.ensure_running()
    }

    /// `Some` once the app has exited, with its exit code.
    pub fn exit_status(&self) -> Option<ExitStatus> {
        self.process.exit_status()
    }

    pub fn driver(&self) -> &Driver {
        &self.driver
    }

    pub fn process(&self) -> &AppProcess {
        &self.process
    }

    /// The app's process id (the root of its process tree, for [`crate::watchdog`]).
    pub fn pid(&self) -> u32 {
        self.process.pid
    }

    /// Split into the driver and the process, to keep them in separate places (the driver
    /// only detaches when closed; closing the process ends the app).
    pub fn into_parts(self) -> (Driver, AppProcess) {
        (self.driver, self.process)
    }

    /// Detach, then close the app (it gets [`AppOptions::close_grace`] to exit by itself,
    /// then the process tree is ended) and delete its throwaway profile. Returns the exit
    /// status when the app exited by itself.
    pub async fn close(self) -> Result<Option<ExitStatus>> {
        let _ = self.driver.close().await;
        self.process.close(self.opts.close_grace).await
    }
}

fn describe_exit(s: &ExitStatus) -> String {
    match s.code() {
        Some(c) => format!("exit code {c}"),
        None => s.to_string(),
    }
}

/// Ask a GUI app to close: WM_CLOSE to each of its visible top-level windows on Windows
/// (`taskkill` without `/F` reaches only one of them), SIGTERM elsewhere. Returns how many
/// windows were asked (0: nothing to wait for).
fn ask_to_close(pid: u32) -> usize {
    #[cfg(windows)]
    {
        win::close_windows(pid)
    }
    #[cfg(unix)]
    {
        unsafe {
            libc::kill(pid as i32, libc::SIGTERM);
        }
        1
    }
}

/// Job objects, suspended start and window messages (Windows).
#[cfg(windows)]
mod win {
    use std::ffi::c_void;
    use std::io;
    use std::os::windows::io::AsRawHandle;
    use std::process::Child;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND, INVALID_HANDLE_VALUE, LPARAM};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JobObjectBasicAccountingInformation, JobObjectExtendedLimitInformation,
        QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
    };
    use windows_sys::Win32::System::Threading::{OpenThread, ResumeThread, THREAD_SUSPEND_RESUME};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, WM_CLOSE,
    };

    pub use windows_sys::Win32::System::Threading::CREATE_SUSPENDED;

    /// A job object that kills its processes when the last handle closes (this one, or this
    /// process ending for any reason).
    pub struct Job(HANDLE);

    // a job handle may be used from any thread
    unsafe impl Send for Job {}
    unsafe impl Sync for Job {}

    impl Job {
        pub fn new() -> io::Result<Self> {
            let h = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
            if h.is_null() {
                return Err(io::Error::last_os_error());
            }
            let job = Job(h);
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = unsafe {
                SetInformationJobObject(
                    h,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const c_void,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(job)
        }

        pub fn assign(&self, child: &Child) -> io::Result<()> {
            let ok = unsafe { AssignProcessToJobObject(self.0, child.as_raw_handle() as HANDLE) };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }

        /// End every process in the job.
        pub fn terminate(&self) {
            unsafe {
                TerminateJobObject(self.0, 1);
            }
        }

        /// How many processes in the job are still running.
        pub fn active_processes(&self) -> u32 {
            let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = unsafe { std::mem::zeroed() };
            let ok = unsafe {
                QueryInformationJobObject(
                    self.0,
                    JobObjectBasicAccountingInformation,
                    &mut info as *mut _ as *mut c_void,
                    std::mem::size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 { 0 } else { info.ActiveProcesses }
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }

    /// Resume the threads of a process started with `CREATE_SUSPENDED`.
    pub fn resume(pid: u32) -> io::Result<()> {
        let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
        if snap == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
        entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
        let mut resumed = 0;
        let mut more = unsafe { Thread32First(snap, &mut entry) } != 0;
        while more {
            if entry.th32OwnerProcessID == pid {
                let t = unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID) };
                if !t.is_null() {
                    unsafe {
                        ResumeThread(t);
                        CloseHandle(t);
                    }
                    resumed += 1;
                }
            }
            more = unsafe { Thread32Next(snap, &mut entry) } != 0;
        }
        unsafe {
            CloseHandle(snap);
        }
        if resumed == 0 {
            return Err(io::Error::other(format!(
                "no thread of pid {pid} to resume"
            )));
        }
        Ok(())
    }

    /// Post WM_CLOSE to every visible top-level window of `pid`; returns how many.
    pub fn close_windows(pid: u32) -> usize {
        struct Find {
            pid: u32,
            windows: Vec<HWND>,
        }
        unsafe extern "system" fn each(hwnd: HWND, lparam: LPARAM) -> windows_sys::core::BOOL {
            let find = unsafe { &mut *(lparam as *mut Find) };
            let mut owner = 0u32;
            unsafe { GetWindowThreadProcessId(hwnd, &mut owner) };
            if owner == find.pid && unsafe { IsWindowVisible(hwnd) } != 0 {
                find.windows.push(hwnd);
            }
            1
        }
        let mut find = Find {
            pid,
            windows: Vec::new(),
        };
        unsafe {
            EnumWindows(Some(each), &mut find as *mut Find as LPARAM);
        }
        for &w in &find.windows {
            unsafe {
                PostMessageW(w, WM_CLOSE, 0, 0);
            }
        }
        find.windows.len()
    }
}

/// The first few entries of a folder, for a message.
fn folder_listing(dir: &Path) -> String {
    match std::fs::read_dir(dir) {
        Err(e) => format!("not readable ({e})"),
        Ok(rd) => {
            let mut names: Vec<String> = rd
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            if names.is_empty() {
                return "empty".into();
            }
            let n = names.len();
            names.truncate(12);
            let more = if n > 12 {
                format!(" and {} more", n - 12)
            } else {
                String::new()
            };
            format!("{}{more}", names.join(", "))
        }
    }
}

/// A port that is free right now (used only when the profile folder cannot report one).
fn free_port() -> Result<u16> {
    let l = std::net::TcpListener::bind("127.0.0.1:0")?;
    Ok(l.local_addr()?.port())
}

/// What the WebView2 browser process (the one without `--type=`) was started with.
#[derive(Debug, Clone, PartialEq, Eq)]
struct BrowserFlags {
    user_data_dir: Option<PathBuf>,
    port: Option<u16>,
}

/// The flags of the WebView2 browser process in `root`'s tree, if one is running.
fn webview2_browser(root: u32) -> Option<BrowserFlags> {
    crate::watchdog::process_tree_cmdlines(root, "msedgewebview2")
        .iter()
        .find_map(|cmd| browser_flags(cmd))
}

/// `None` for a helper process (renderer, GPU...), which carries `--type=`.
fn browser_flags(cmd: &[String]) -> Option<BrowserFlags> {
    if cmd.iter().any(|a| a.starts_with("--type=")) {
        return None;
    }
    let value = |name: &str| {
        cmd.iter().find_map(|a| {
            a.strip_prefix(name)
                .and_then(|v| v.strip_prefix('='))
                .map(|v| v.trim_matches('"').to_string())
        })
    };
    Some(BrowserFlags {
        user_data_dir: value("--user-data-dir").map(PathBuf::from),
        port: value("--remote-debugging-port").and_then(|v| v.parse().ok()),
    })
}

/// The port Chromium wrote to `DevToolsActivePort` in the profile (WebView2 keeps its
/// Chromium profile in an `EBWebView` subfolder).
fn active_port(user_data_dir: &Path) -> Option<u16> {
    for dir in [user_data_dir.join("EBWebView"), user_data_dir.to_path_buf()] {
        if let Ok(s) = std::fs::read_to_string(dir.join("DevToolsActivePort"))
            && let Some(p) = s.lines().next().and_then(|l| l.trim().parse().ok())
        {
            return Some(p);
        }
    }
    None
}

/// `webSocketDebuggerUrl` from `/json/version`, or `None` while the port is not answering.
async fn ws_url(port: u16) -> Result<Option<String>> {
    let fetch = async {
        let mut s = tokio::net::TcpStream::connect(("127.0.0.1", port)).await?;
        // Chromium builds webSocketDebuggerUrl from the Host header, so it must carry the port
        let req = format!(
            "GET /json/version HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
        );
        s.write_all(req.as_bytes()).await?;
        // Chromium may keep the connection open: stop once Content-Length bytes have come
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            let n = s.read(&mut chunk).await?;
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
            if let Some(body) = complete_body(&buf) {
                return anyhow::Ok(body);
            }
        }
        anyhow::Ok(complete_body(&buf).unwrap_or_default())
    };
    let Ok(Ok(body)) = tokio::time::timeout(Duration::from_secs(2), fetch).await else {
        return Ok(None);
    };
    let v: serde_json::Value = match serde_json::from_str(&body) {
        Ok(v) => v,
        Err(_) => return Ok(None),
    };
    Ok(v["webSocketDebuggerUrl"].as_str().map(String::from))
}

/// The body of an HTTP response once all of it has arrived (by `Content-Length`, or the
/// whole rest when there is none).
fn complete_body(buf: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(buf);
    let (head, body) = text.split_once("\r\n\r\n")?;
    let len = head.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.trim()
            .eq_ignore_ascii_case("content-length")
            .then(|| v.trim().parse::<usize>().ok())?
    });
    match len {
        Some(n) if body.len() >= n => body.get(..n).map(String::from),
        Some(_) => None,
        None => Some(body.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_devtools_active_port() {
        let dir =
            std::env::temp_dir().join(format!("pneumatic-desktop-test-{}", std::process::id()));
        let sub = dir.join("EBWebView");
        std::fs::create_dir_all(&sub).unwrap();
        assert_eq!(active_port(&dir), None);
        std::fs::write(
            sub.join("DevToolsActivePort"),
            "63915\n/devtools/browser/x\n",
        )
        .unwrap();
        assert_eq!(active_port(&dir), Some(63915));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn browser_flags_come_from_the_browser_process_only() {
        let args = |s: &str| s.split(' ').map(String::from).collect::<Vec<_>>();
        assert_eq!(
            browser_flags(&args(
                r#"msedgewebview2.exe --embedded-browser-webview=1 --user-data-dir="C:\Users\a\AppData\Local\App.WebView2\EBWebView" --remote-debugging-port=0 --noerrdialogs"#
            )),
            Some(BrowserFlags {
                user_data_dir: Some(PathBuf::from(
                    r"C:\Users\a\AppData\Local\App.WebView2\EBWebView"
                )),
                port: Some(0),
            })
        );
        assert_eq!(
            browser_flags(&args("msedgewebview2.exe --embedded-browser-webview=1")),
            Some(BrowserFlags {
                user_data_dir: None,
                port: None
            })
        );
        assert_eq!(
            browser_flags(&args(
                "msedgewebview2.exe --type=renderer --user-data-dir=x"
            )),
            None
        );
    }

    #[test]
    fn isolated_profiles_are_found_by_leftover_cleanup() {
        // the folder name must parse as one of ours, or a killed runner's app is never reaped
        let name = format!("pneumatic-{}-1734000000000000000", std::process::id());
        let (owner, folder) = crate::watchdog::profile_owner(&name).unwrap();
        assert_eq!(owner, std::process::id());
        assert_eq!(name, folder);
    }

    #[tokio::test]
    async fn missing_exe_is_a_clear_error() {
        let e = AppProcess::start(&AppOptions::new("does-not-exist.exe"))
            .await
            .err()
            .unwrap();
        assert!(e.to_string().contains("app not found"), "{e}");
    }

    #[test]
    fn http_body_waits_for_content_length() {
        let head =
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 10\r\n\r\n";
        assert_eq!(complete_body(head.as_bytes()), None);
        assert_eq!(complete_body(format!("{head}{{\"a\":").as_bytes()), None);
        assert_eq!(
            complete_body(format!("{head}{{\"a\":true}}").as_bytes()).as_deref(),
            Some("{\"a\":true}")
        );
        assert_eq!(
            complete_body(b"HTTP/1.0 200 OK\r\n\r\n{}").as_deref(),
            Some("{}")
        );
    }

    #[tokio::test]
    async fn port_not_answering_is_none() {
        let port = free_port().unwrap();
        assert!(ws_url(port).await.unwrap().is_none());
    }
}
