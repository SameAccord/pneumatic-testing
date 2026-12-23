//! `pneumatic-doctor`: check a machine before a test run. Locked-down hospital and company
//! machines fail in ways that look like test bugs (a policy that blocks DevTools, a proxy
//! that swallows the app, a full disk); this finds them first.
//!
//! It reports the browsers installed and their versions, the enterprise policies that affect
//! automation ([`crate::policy`]), proxy settings, whether a headless browser actually starts
//! and runs a page script, write access and free space in the output folder, the Windows OCR
//! engine, and the account the run uses.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::channel::Channel;
use crate::driver::{Driver, LaunchOptions};
use crate::policy::{Impact, PolicyReport};

/// What to check.
#[derive(Debug, Clone)]
pub struct DoctorOptions {
    /// The browser the tests use (`None`: what auto-detect picks).
    pub channel: Option<Channel>,
    pub executable: Option<PathBuf>,
    /// The folder test output goes to (default `test-results`).
    pub out: PathBuf,
    /// The application's address, checked against URL policies.
    pub url: Option<String>,
    /// Start a browser to prove DevTools works (default on).
    pub launch: bool,
    /// Start every browser found, not only the one tests use.
    pub all_browsers: bool,
    /// Start it headless (default) or with a window.
    pub headless: bool,
    /// Chrome's `--no-sandbox` (root in a container, Ubuntu runners).
    pub no_sandbox: bool,
}

impl Default for DoctorOptions {
    fn default() -> Self {
        Self {
            channel: None,
            executable: None,
            out: PathBuf::from("test-results"),
            url: None,
            launch: true,
            all_browsers: false,
            headless: true,
            no_sandbox: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Ok,
    Info,
    Warn,
    Fail,
}

impl Status {
    fn label(self) -> &'static str {
        match self {
            Status::Ok => "ok",
            Status::Info => "info",
            Status::Warn => "WARN",
            Status::Fail => "FAIL",
        }
    }
}

/// One line of the report.
#[derive(Debug, Clone, Serialize)]
pub struct Check {
    pub name: String,
    pub status: Status,
    pub detail: String,
}

fn check(name: &str, status: Status, detail: impl Into<String>) -> Check {
    Check {
        name: name.to_string(),
        status,
        detail: detail.into(),
    }
}

/// A browser found on this machine.
#[derive(Debug, Clone, Serialize)]
pub struct BrowserFound {
    pub channel: String,
    pub path: PathBuf,
    pub version: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DoctorReport {
    pub browsers: Vec<BrowserFound>,
    pub policy: PolicyReport,
    pub checks: Vec<Check>,
}

impl DoctorReport {
    /// 1 when anything failed, else 0.
    pub fn exit_code(&self) -> i32 {
        i32::from(self.checks.iter().any(|c| c.status == Status::Fail))
    }

    pub fn render(&self) -> String {
        let mut out = String::from("Browsers found\n");
        if self.browsers.is_empty() {
            out.push_str("  none (install Chrome or Edge, or set PNEUMATIC_CHROME)\n");
        }
        for b in &self.browsers {
            out.push_str(&format!(
                "  {:<24} {:<18} {}\n",
                b.channel,
                b.version.as_deref().unwrap_or("version unknown"),
                b.path.display()
            ));
        }
        out.push_str("\nEnterprise policies\n");
        for line in self.policy.render().lines() {
            out.push_str("  ");
            out.push_str(line);
            out.push('\n');
        }
        out.push_str("\nChecks\n");
        for c in &self.checks {
            let mut lines = c.detail.lines();
            out.push_str(&format!(
                "  [{:<4}] {:<20} {}\n",
                c.status.label(),
                c.name,
                lines.next().unwrap_or("")
            ));
            for l in lines {
                out.push_str(&format!("  {:<28}{l}\n", ""));
            }
        }
        let fails = self
            .checks
            .iter()
            .filter(|c| c.status == Status::Fail)
            .count();
        let warns = self
            .checks
            .iter()
            .filter(|c| c.status == Status::Warn)
            .count();
        out.push_str(&format!("\n{fails} failed, {warns} warning(s)\n"));
        out
    }
}

/// Run every check.
pub async fn run(o: &DoctorOptions) -> DoctorReport {
    let mut checks = Vec::new();
    let browsers = find_browsers();

    // the browser the tests will use
    let target = crate::channel::resolve(o.executable.as_deref(), o.channel, o.headless);
    let policy = match &target {
        Ok(r) => match r.channel {
            Some(c) => crate::policy::check(Some(c)),
            None => crate::policy::check_executable(&r.path),
        },
        Err(_) => crate::policy::check(None),
    };
    match &target {
        Ok(r) => checks.push(check(
            "browser",
            Status::Ok,
            format!(
                "tests use {} ({})",
                r.channel.map(|c| c.name()).unwrap_or("a browser by path"),
                r.path.display()
            ),
        )),
        Err(e) => checks.push(check("browser", Status::Fail, format!("{e:#}"))),
    }

    // policies
    let blocking = policy.blocking(o.headless);
    if !blocking.is_empty() {
        for f in blocking {
            checks.push(check(
                "policy",
                Status::Fail,
                format!(
                    "{} = {} ({})\n{}\nFix: {}",
                    f.policy, f.value, f.source, f.effect, f.fix
                ),
            ));
        }
    } else if policy.findings.iter().any(|f| f.impact == Impact::MayBreak) {
        checks.push(check(
            "policy",
            Status::Warn,
            "some policies may break parts of a run (see above)",
        ));
    } else {
        checks.push(check(
            "policy",
            Status::Ok,
            "no policy found that blocks automation",
        ));
    }
    if let Some(url) = &o.url {
        match policy.url_blocked(url) {
            Some(f) => checks.push(check(
                "app url",
                Status::Fail,
                format!("{}\nFix: {}", f.effect, f.fix),
            )),
            None => checks.push(check(
                "app url",
                Status::Ok,
                format!("{url} is not blocked by URL policies"),
            )),
        }
    }

    checks.push(proxy_check());

    // DevTools: start a browser and run a page script
    if o.launch {
        let mut to_launch: Vec<(Option<Channel>, Option<PathBuf>)> = Vec::new();
        if o.all_browsers {
            for b in &browsers {
                let c = Channel::parse(&b.channel).ok();
                if o.headless || c.is_none_or(|c| c.supports_headed()) {
                    to_launch.push((c, Some(b.path.clone())));
                }
            }
        } else if let Ok(r) = &target {
            to_launch.push((r.channel, Some(r.path.clone())));
        }
        for (c, exe) in to_launch {
            checks.push(devtools_check(c, exe, o.headless, o.no_sandbox).await);
        }
    } else {
        checks.push(check("devtools", Status::Info, "not tried (--no-launch)"));
    }

    checks.extend(output_checks(&o.out));
    checks.push(ocr_check());
    checks.push(account_check());

    DoctorReport {
        browsers,
        policy,
        checks,
    }
}

/// Every channel installed in the usual places, with its version.
pub fn find_browsers() -> Vec<BrowserFound> {
    Channel::ALL
        .iter()
        .filter_map(|c| {
            crate::channel::find(*c).map(|p| BrowserFound {
                channel: c.name().to_string(),
                version: browser_version(&p),
                path: p,
            })
        })
        .collect()
}

/// A browser binary's version, without starting it on Windows (the file's version resource);
/// elsewhere `--version`.
pub fn browser_version(exe: &Path) -> Option<String> {
    #[cfg(windows)]
    {
        file_version(exe)
    }
    #[cfg(not(windows))]
    {
        let out = std::process::Command::new(exe)
            .arg("--version")
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;
        let s = String::from_utf8_lossy(&out.stdout);
        s.split_whitespace()
            .find(|w| w.chars().next().is_some_and(|c| c.is_ascii_digit()) && w.contains('.'))
            .map(str::to_string)
    }
}

#[cfg(windows)]
fn file_version(exe: &Path) -> Option<String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileVersionInfoSizeW, GetFileVersionInfoW, VS_FIXEDFILEINFO, VerQueryValueW,
    };
    let path: Vec<u16> = exe.as_os_str().encode_wide().chain([0]).collect();
    let mut handle = 0u32;
    // SAFETY: path is NUL-terminated and outlives the calls; the buffer is as large as asked
    unsafe {
        let size = GetFileVersionInfoSizeW(path.as_ptr(), &mut handle);
        if size == 0 {
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        if GetFileVersionInfoW(path.as_ptr(), 0, size, buf.as_mut_ptr().cast()) == 0 {
            return None;
        }
        let root: Vec<u16> = "\\".encode_utf16().chain([0]).collect();
        let mut info: *mut core::ffi::c_void = std::ptr::null_mut();
        let mut len = 0u32;
        if VerQueryValueW(buf.as_ptr().cast(), root.as_ptr(), &mut info, &mut len) == 0
            || info.is_null()
            || (len as usize) < std::mem::size_of::<VS_FIXEDFILEINFO>()
        {
            return None;
        }
        let fi = &*(info as *const VS_FIXEDFILEINFO);
        Some(format!(
            "{}.{}.{}.{}",
            fi.dwFileVersionMS >> 16,
            fi.dwFileVersionMS & 0xffff,
            fi.dwFileVersionLS >> 16,
            fi.dwFileVersionLS & 0xffff
        ))
    }
}

async fn devtools_check(
    channel: Option<Channel>,
    exe: Option<PathBuf>,
    headless: bool,
    no_sandbox: bool,
) -> Check {
    let name = channel.map(|c| c.name()).unwrap_or("browser");
    let opts = LaunchOptions {
        channel,
        executable: exe,
        headless,
        no_sandbox,
        timeout: Duration::from_secs(30),
        ..Default::default()
    };
    let t0 = Instant::now();
    let driver = match Driver::launch(opts).await {
        Ok(d) => d,
        Err(e) => {
            return check("devtools", Status::Fail, format!("{name}: {e:#}"));
        }
    };
    let started = t0.elapsed();
    let product = driver
        .browser()
        .version()
        .await
        .map(|v| v.product)
        .unwrap_or_default();
    let page = async {
        let tab = driver.new_tab().await?;
        let v = tab.eval("6 * 7").await?;
        anyhow::ensure!(v == serde_json::json!(42), "page script returned {v}");
        Ok::<_, anyhow::Error>(())
    }
    .await;
    let _ = driver.close().await;
    match page {
        Ok(()) => check(
            "devtools",
            Status::Ok,
            format!(
                "{name}: {product} started {} in {} ms and ran a page script",
                if headless {
                    "headless"
                } else {
                    "with a window"
                },
                started.as_millis()
            ),
        ),
        Err(e) => check(
            "devtools",
            Status::Fail,
            format!(
                "{name}: {product} started, but a page could not be driven: {e:#}\n(a \
                 DeveloperToolsAvailability policy of 2 does this; see the policies above)"
            ),
        ),
    }
}

fn proxy_check() -> Check {
    let mut lines = Vec::new();
    for k in [
        "PNEUMATIC_PROXY",
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "NO_PROXY",
        "no_proxy",
    ] {
        if let Ok(v) = std::env::var(k)
            && !v.is_empty()
        {
            lines.push(format!("{k}={}", redact_userinfo(&v)));
        }
    }
    #[cfg(windows)]
    {
        use crate::policy::{PolicyValue, Scope};
        let vals = crate::policy::winreg::read_values(
            Scope::User,
            r"Software\Microsoft\Windows\CurrentVersion\Internet Settings",
        );
        let get = |n: &str| vals.iter().find(|(k, _)| k == n).map(|(_, v)| v.clone());
        let enabled = get("ProxyEnable").and_then(|v| v.as_int()) == Some(1);
        if enabled && let Some(PolicyValue::Str(s)) = get("ProxyServer") {
            lines.push(format!(
                "Windows proxy (Internet Options) {}",
                redact_userinfo(&s)
            ));
            if let Some(PolicyValue::Str(b)) = get("ProxyOverride") {
                lines.push(format!("  bypass: {b}"));
            }
        }
        if let Some(PolicyValue::Str(s)) = get("AutoConfigURL") {
            lines.push(format!("proxy auto-config script (PAC): {s}"));
        }
    }
    if lines.is_empty() {
        check(
            "proxy",
            Status::Ok,
            "no proxy set (direct connections; a proxy policy would show above)",
        )
    } else {
        lines.push(
            "Chrome and Edge use the system proxy unless a policy or PNEUMATIC_PROXY says \
             otherwise; add the test application's host to the bypass list if it is internal"
                .into(),
        );
        check("proxy", Status::Info, lines.join("\n"))
    }
}

/// `http://user:pw@host` -> `http://***@host`.
fn redact_userinfo(s: &str) -> String {
    match (s.find("://"), s.rfind('@')) {
        (Some(i), Some(j)) if j > i => format!("{}***{}", &s[..i + 3], &s[j..]),
        (None, Some(j)) => format!("***{}", &s[j..]),
        _ => s.to_string(),
    }
}

fn output_checks(out: &Path) -> Vec<Check> {
    let mut v = Vec::new();
    let shown = std::path::absolute(out).unwrap_or_else(|_| out.to_path_buf());
    let write = (|| -> std::io::Result<()> {
        std::fs::create_dir_all(out)?;
        let probe = out.join(format!(".pneumatic-doctor-{}.tmp", std::process::id()));
        std::fs::write(&probe, b"probe")?;
        std::fs::remove_file(&probe)
    })();
    v.push(match write {
        Ok(()) => check(
            "output folder",
            Status::Ok,
            format!("{} is writable", shown.display()),
        ),
        Err(e) => check(
            "output folder",
            Status::Fail,
            format!("cannot write to {}: {e}", shown.display()),
        ),
    });
    let at = existing_ancestor(&shown);
    v.push(match free_space(&at) {
        Some(b) => {
            let gb = b as f64 / 1e9;
            let status = if b < 500_000_000 {
                Status::Fail
            } else if b < 2_000_000_000 {
                Status::Warn
            } else {
                Status::Ok
            };
            check(
                "free disk",
                status,
                format!(
                    "{gb:.1} GB free at {}{}",
                    at.display(),
                    if status == Status::Ok {
                        ""
                    } else {
                        " (traces, screenshots and browser profiles need room; keep 2 GB or more)"
                    }
                ),
            )
        }
        None => check("free disk", Status::Info, "could not read free space"),
    });
    // browser profiles go to the temp folder
    let tmp = std::env::temp_dir();
    if let Some(b) = free_space(&tmp)
        && b < 1_000_000_000
    {
        v.push(check(
            "temp folder",
            Status::Warn,
            format!(
                "{:.1} GB free at {} (each browser gets a fresh profile there)",
                b as f64 / 1e9,
                tmp.display()
            ),
        ));
    }
    v
}

fn existing_ancestor(p: &Path) -> PathBuf {
    let mut cur = p.to_path_buf();
    while !cur.exists() {
        match cur.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => cur = parent.to_path_buf(),
            _ => return PathBuf::from("."),
        }
    }
    cur
}

/// Bytes free for this user on the volume that holds `path`.
pub fn free_space(path: &Path) -> Option<u64> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        let w: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let mut free = 0u64;
        // SAFETY: w is NUL-terminated; the other outputs may be null
        let ok = unsafe {
            GetDiskFreeSpaceExW(
                w.as_ptr(),
                &mut free,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        (ok != 0).then_some(free)
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
        // SAFETY: statvfs is plain data; all zeroes is a valid value
        let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
        // SAFETY: c is NUL-terminated; s is a valid out-pointer
        let rc = unsafe { libc::statvfs(c.as_ptr(), &mut s) };
        // the field types differ between Linux and macOS
        #[allow(clippy::unnecessary_cast)]
        let bytes = (s.f_bavail as u64).saturating_mul(s.f_frsize as u64);
        (rc == 0).then_some(bytes)
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = path;
        None
    }
}

fn ocr_check() -> Check {
    match crate::ocr::check_available(None) {
        Ok(()) => check(
            "ocr",
            Status::Ok,
            "Windows OCR engine available (ocr= selectors work)",
        ),
        Err(e) => check(
            "ocr",
            Status::Info,
            format!("{e:#} (only ocr= selectors need it)"),
        ),
    }
}

fn account_check() -> Check {
    let user = std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_else(|_| "unknown".into());
    let domain = std::env::var("USERDOMAIN").ok();
    let who = match domain {
        Some(d) if !d.is_empty() => format!(r"{d}\{user}"),
        _ => user,
    };
    check(
        "account",
        Status::Info,
        format!(
            "running as {who}: integrated Windows sign-in (Kerberos/NTLM) signs in as this \
             account"
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn userinfo_is_hidden() {
        assert_eq!(
            redact_userinfo("http://bob:pw@proxy.test:8080"),
            "http://***@proxy.test:8080"
        );
        assert_eq!(redact_userinfo("bob:pw@proxy.test"), "***@proxy.test");
        assert_eq!(
            redact_userinfo("http://proxy.test:8080"),
            "http://proxy.test:8080"
        );
    }

    #[test]
    fn output_folder_and_disk() {
        let dir = std::env::temp_dir().join(format!("pneumatic-doctor-{}", std::process::id()));
        let c = output_checks(&dir.join("results"));
        assert_eq!(c[0].status, Status::Ok, "{:?}", c[0]);
        assert!(dir.join("results").is_dir());
        assert!(
            std::fs::read_dir(dir.join("results"))
                .unwrap()
                .next()
                .is_none(),
            "probe removed"
        );
        assert!(free_space(&dir).is_some_and(|b| b > 0));
        assert_eq!(
            existing_ancestor(&dir.join("a").join("b")),
            dir.to_path_buf()
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn report_renders_and_exit_code() {
        let r = DoctorReport {
            browsers: vec![BrowserFound {
                channel: "msedge".into(),
                path: "msedge.exe".into(),
                version: Some("143.0.1.2".into()),
            }],
            policy: crate::policy::evaluate(&[crate::policy::Vendor::Edge], &[]),
            checks: vec![
                check("proxy", Status::Ok, "none"),
                check("devtools", Status::Fail, "line one\nline two"),
            ],
        };
        let t = r.render();
        assert!(t.contains("143.0.1.2"));
        assert!(t.contains("[FAIL] devtools"));
        assert!(t.contains("line two"));
        assert!(t.contains("1 failed"));
        assert_eq!(r.exit_code(), 1);
    }

    #[test]
    fn versions_of_found_browsers() {
        // whatever is installed here: reading versions must not hang or panic
        for b in find_browsers() {
            // Chrome and Edge carry a version resource; Playwright's headless shell does not
            if cfg!(windows) && (b.channel.starts_with("chrome") || b.channel.starts_with("msedge"))
            {
                assert!(b.version.is_some(), "{b:?}");
            }
        }
    }
}
