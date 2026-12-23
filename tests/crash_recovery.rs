//! Chaos checks: the driver under a crashed renderer, a killed browser, a tab closed under a
//! running wait and a DevTools connection that breaks. Each must end the running call within a
//! couple of seconds with an error of the right [`ErrorKind`], not sit out the timeout, and a
//! browser that is still there must keep working.
//!
//! The timeout is 20 s on purpose: a call that only fails when its timeout runs out takes 20 s,
//! which these checks see as a failure.
//!
//! Skipped (with a note) when no Chrome or Edge is installed.

use std::time::{Duration, Instant};

use pneumatic::{Driver, ErrorExt, ErrorKind, Gone, LaunchOptions, State};

/// Far below the tabs' 20 s timeout, generous for a loaded CI machine.
const FAST: Duration = Duration::from_secs(6);

fn opts() -> LaunchOptions {
    LaunchOptions {
        timeout: Duration::from_secs(20),
        no_sandbox: std::env::var_os("CI").is_some() && cfg!(target_os = "linux"),
        ..LaunchOptions::default()
    }
}

async fn setup() -> Option<(Driver, String)> {
    if pneumatic::driver::find_chrome().is_none() {
        eprintln!("no Chrome or Edge found: skipping the crash checks");
        return None;
    }
    let (addr, _task) = pneumatic::fixture::serve("127.0.0.1:0").await.unwrap();
    let driver = Driver::launch(opts()).await.unwrap();
    Some((driver, format!("http://{addr}")))
}

/// Kill only the browser's main process, as the OS or a person in Task Manager would.
fn kill_process(pid: u32) {
    #[cfg(windows)]
    let _ = std::process::Command::new("taskkill")
        .args(["/F", "/PID", &pid.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    #[cfg(unix)]
    let _ = std::process::Command::new("kill")
        .args(["-9", &pid.to_string()])
        .status();
}

/// A wait that can only end by failing: nothing on the fixture matches it.
async fn endless_wait(tab: &pneumatic::Tab) -> anyhow::Error {
    tab.wait_for("#never-there", State::Visible)
        .await
        .expect_err("nothing matches #never-there")
}

#[tokio::test]
async fn renderer_crash_fails_the_running_wait_and_the_browser_lives_on() {
    let Some((driver, base)) = setup().await else {
        return;
    };
    let tab = driver.new_tab().await.unwrap();
    tab.goto(&base).await.unwrap();
    assert!(tab.is_alive());

    let page = tab.page().clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(400)).await;
        use pneumatic::chromiumoxide::cdp::browser_protocol::page::CrashParams;
        // the renderer dies before it can answer
        let _ = tokio::time::timeout(Duration::from_secs(5), page.execute(CrashParams::default()))
            .await;
    });
    let t = Instant::now();
    let e = endless_wait(&tab).await;
    let took = t.elapsed();
    assert_eq!(e.kind(), ErrorKind::TabCrashed, "{e:#}");
    assert!(took < FAST, "the crash took {took:?} to surface");
    assert_eq!(tab.gone(), Some(Gone::TabCrashed));

    // the next call on the dead tab fails at once, with the same reason
    let t = Instant::now();
    let e = tab.click("#signin").await.unwrap_err();
    assert_eq!(e.kind(), ErrorKind::TabCrashed);
    assert!(t.elapsed() < Duration::from_secs(1));
    let e = tab.eval("1 + 1").await.unwrap_err();
    assert_eq!(e.kind(), ErrorKind::TabCrashed);

    // only the tab died: the browser and a new tab work
    assert!(driver.is_alive());
    let fresh = driver.new_tab().await.unwrap();
    fresh.goto(&base).await.unwrap();
    assert_eq!(fresh.eval("1 + 1").await.unwrap(), 2);
    driver.close().await.unwrap();
}

#[tokio::test]
async fn killed_browser_fails_every_tab_and_new_tabs() {
    let Some((driver, base)) = setup().await else {
        return;
    };
    let a = driver.new_tab().await.unwrap();
    let b = driver.new_tab().await.unwrap();
    a.goto(&base).await.unwrap();
    b.goto(&base).await.unwrap();
    let pid = driver.chrome_pid().expect("a launched browser has a pid");

    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(400)).await;
        kill_process(pid);
    });
    let t = Instant::now();
    let e = endless_wait(&a).await;
    let took = t.elapsed();
    assert_eq!(e.kind(), ErrorKind::BrowserGone, "{e:#}");
    assert!(took < FAST, "the lost browser took {took:?} to surface");

    // every tab of it, and the driver, know
    assert!(matches!(b.gone(), Some(Gone::Browser(_))), "{:?}", b.gone());
    assert!(!driver.is_alive());
    let t = Instant::now();
    let e = match driver.new_tab().await {
        Ok(_) => panic!("a new tab in a killed browser"),
        Err(e) => e,
    };
    assert_eq!(e.kind(), ErrorKind::BrowserGone, "{e:#}");
    assert!(t.elapsed() < Duration::from_secs(1));
    // closing a dead browser still cleans up and does not hang
    let t = Instant::now();
    driver.close().await.unwrap();
    assert!(t.elapsed() < Duration::from_secs(15));
}

#[tokio::test]
async fn tab_closed_under_a_wait_fails_it() {
    let Some((driver, base)) = setup().await else {
        return;
    };
    let tab = driver.new_tab().await.unwrap();
    tab.goto(&base).await.unwrap();
    let page = tab.page().clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(400)).await;
        use pneumatic::chromiumoxide::cdp::browser_protocol::page::CloseParams;
        let _ = tokio::time::timeout(Duration::from_secs(5), page.execute(CloseParams::default()))
            .await;
    });
    let t = Instant::now();
    let e = endless_wait(&tab).await;
    let took = t.elapsed();
    assert!(
        e.kind().tab_is_gone() && e.kind() != ErrorKind::BrowserGone,
        "{:?}: {e:#}",
        e.kind()
    );
    assert!(took < FAST, "the closed tab took {took:?} to surface");
    assert!(driver.is_alive());
    driver.close().await.unwrap();
}

#[tokio::test]
async fn broken_connection_is_noticed_without_a_process_to_watch() {
    let Some((owner, base)) = setup().await else {
        return;
    };
    // a second driver on the same browser has no process to watch: only its socket tells
    let attached = Driver::connect(owner.ws_url(), opts()).await.unwrap();
    let tab = attached.new_tab().await.unwrap();
    tab.goto(&base).await.unwrap();

    let pid = owner.chrome_pid().unwrap();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(400)).await;
        kill_process(pid);
    });
    let t = Instant::now();
    let e = endless_wait(&tab).await;
    let took = t.elapsed();
    assert_eq!(e.kind(), ErrorKind::BrowserGone, "{e:#}");
    assert!(
        took < FAST,
        "the broken connection took {took:?} to surface"
    );
    assert!(attached.gone().is_some());
    attached.close().await.unwrap();
    owner.close().await.unwrap();
}

#[tokio::test]
async fn cross_origin_navigation_and_closing_are_not_crashes() {
    let Some((driver, base)) = setup().await else {
        return;
    };
    let tab = driver.new_tab().await.unwrap();
    tab.goto(&base).await.unwrap();
    // 127.0.0.1 and localhost are different sites: the page moves to a new renderer process
    let other = base.replace("127.0.0.1", "localhost");
    tab.goto(&other).await.unwrap();
    tab.goto(&format!("{base}/frames")).await.unwrap();
    assert!(tab.is_alive(), "{:?}", tab.gone());
    assert_eq!(tab.eval("2 * 3").await.unwrap(), 6);

    // a timeout is still a timeout, with its diagnosis
    let short = tab.wait_for_within("#never-there", State::Visible, Duration::from_millis(300));
    let e = short.await.unwrap_err();
    assert_eq!(e.kind(), ErrorKind::Timeout);
    assert!(pneumatic::diagnosis_of(&e).is_some());

    // and the other kinds a caller may branch on
    let e = tab.eval("throw new Error('boom')").await.unwrap_err();
    assert_eq!(e.kind(), ErrorKind::PageScript);
    let e = tab.click("div[[[").await.unwrap_err();
    assert_eq!(e.kind(), ErrorKind::Selector, "{e:#}");
    let e = tab.goto("http://127.0.0.1:9/").await.unwrap_err();
    assert_eq!(e.kind(), ErrorKind::Navigation, "{e:#}");

    // a closed driver is gone for its own reason, not a crash
    let t2 = driver.new_tab().await.unwrap();
    driver.close().await.unwrap();
    assert_eq!(
        t2.gone(),
        Some(Gone::Browser("the driver was closed".into()))
    );
}
