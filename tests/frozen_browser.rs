//! A browser that is frozen (suspended, still running, not crashed) and a page whose script
//! never yields: each must end the running call with `ErrorKind::Unresponsive` soon after
//! the freeze limit, not after the call's 60 s timeout, and `Driver::close` must still leave
//! nothing running.
//!
//! Skipped (with a note) when no Chrome or Edge is installed.

use std::time::{Duration, Instant};

use pneumatic::{Driver, ErrorExt, ErrorKind, Gone, LaunchOptions, State};

const FREEZE: Duration = Duration::from_secs(4);
/// The freeze limit plus a probe interval and room for a loaded CI machine; far below the
/// 60 s timeout a call would otherwise wait.
const FAST: Duration = Duration::from_secs(15);

fn opts() -> LaunchOptions {
    LaunchOptions {
        timeout: Duration::from_secs(60),
        no_sandbox: std::env::var_os("CI").is_some() && cfg!(target_os = "linux"),
        freeze_timeout: Some(FREEZE),
        page_freeze_timeout: Some(FREEZE),
        ..LaunchOptions::default()
    }
}

async fn setup(opts: LaunchOptions) -> Option<(Driver, String)> {
    if pneumatic::driver::find_chrome().is_none() {
        eprintln!("no Chrome or Edge found: skipping the freeze checks");
        return None;
    }
    let (addr, _task) = pneumatic::fixture::serve("127.0.0.1:0").await.unwrap();
    let driver = Driver::launch(opts).await.unwrap();
    Some((driver, format!("http://{addr}")))
}

/// Suspend (or resume) every thread of a process: it keeps running as far as the OS is
/// concerned, it just never answers. What a hung browser looks like.
#[cfg(windows)]
fn suspend(pid: u32, on: bool) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SUSPEND_RESUME};
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtSuspendProcess(h: windows_sys::Win32::Foundation::HANDLE) -> i32;
        fn NtResumeProcess(h: windows_sys::Win32::Foundation::HANDLE) -> i32;
    }
    unsafe {
        let h = OpenProcess(PROCESS_SUSPEND_RESUME, 0, pid);
        assert!(!h.is_null(), "OpenProcess({pid})");
        let r = if on {
            NtSuspendProcess(h)
        } else {
            NtResumeProcess(h)
        };
        CloseHandle(h);
        assert_eq!(r, 0, "suspend/resume {pid}");
    }
}

#[cfg(unix)]
fn suspend(pid: u32, on: bool) {
    let sig = if on { libc::SIGSTOP } else { libc::SIGCONT };
    unsafe {
        libc::kill(pid as i32, sig);
    }
}

#[tokio::test]
async fn suspended_browser_fails_the_running_wait_as_unresponsive() {
    // the page probe runs out first, and must still blame the browser, not the page
    let o = LaunchOptions {
        page_freeze_timeout: Some(FREEZE / 2),
        ..opts()
    };
    let Some((driver, base)) = setup(o).await else {
        return;
    };
    let tab = driver.new_tab().await.unwrap();
    tab.goto(&base).await.unwrap();
    let pid = driver.chrome_pid().expect("a launched browser has a pid");
    // the freeze probes leave a working browser alone
    tokio::time::sleep(FREEZE + Duration::from_secs(2)).await;
    assert!(driver.is_alive());
    assert!(tab.gone().is_none());

    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(400)).await;
        suspend(pid, true);
    });
    let t = Instant::now();
    let e = tab
        .wait_for("#never-there", State::Visible)
        .await
        .expect_err("nothing matches #never-there");
    let took = t.elapsed();
    assert_eq!(e.kind(), ErrorKind::Unresponsive, "{e:#}");
    assert!(format!("{e:#}").contains("frozen"), "{e:#}");
    assert!(took < FAST, "the frozen browser took {took:?} to surface");
    assert!(
        matches!(driver.gone(), Some(Gone::Frozen(_))),
        "{:?}, {e:#}",
        driver.gone()
    );
    assert!(format!("{e:#}").contains("the browser"), "{e:#}");

    // later calls fail at once
    let t = Instant::now();
    assert_eq!(
        tab.eval("1").await.unwrap_err().kind(),
        ErrorKind::Unresponsive
    );
    assert!(t.elapsed() < Duration::from_secs(1));

    // close kills the frozen browser instead of waiting on it
    let t = Instant::now();
    driver.close().await.unwrap();
    assert!(
        t.elapsed() < Duration::from_secs(8),
        "close took {:?}",
        t.elapsed()
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        !pneumatic::watchdog::process_alive(pid),
        "the frozen browser (pid {pid}) is still there"
    );
}

#[tokio::test]
async fn endless_script_fails_the_tab_and_the_browser_lives_on() {
    let Some((driver, base)) = setup(opts()).await else {
        return;
    };
    let tab = driver.new_tab().await.unwrap();
    tab.goto(&base).await.unwrap();
    tab.eval("setTimeout(() => { for (;;) {} }, 300)")
        .await
        .unwrap();
    let t = Instant::now();
    let e = tab
        .wait_for("#never-there", State::Visible)
        .await
        .expect_err("nothing matches #never-there");
    let took = t.elapsed();
    assert_eq!(e.kind(), ErrorKind::Unresponsive, "{e:#}");
    assert!(format!("{e:#}").contains("the page"), "{e:#}");
    assert!(took < FAST, "the frozen page took {took:?} to surface");

    // only the tab froze: the browser and a new tab work (in its own context, so it cannot
    // share the frozen renderer process)
    assert!(driver.gone().is_none());
    let ctx = driver.new_context().await.unwrap();
    let fresh = driver.new_tab_in(&ctx).await.unwrap();
    fresh.goto(&base).await.unwrap();
    assert_eq!(fresh.eval("1 + 1").await.unwrap(), 2);
    driver.close().await.unwrap();
}
