//! Browser checks for history navigation and tab handles, against the fixture app.
//!
//! - `back` / `forward` must not wait for a load event: a page restored from the back-forward
//!   cache fires none, and the old wait sat out the whole tab timeout.
//! - `Driver::attach_tab` on a pop-up must leave the tabs the caller already holds working.
//! - The browser's start-up tab, adopted right after launch, must navigate normally.
//!
//! Skipped (with a note) when no Chrome or Edge is installed. Headless Chrome never uses the
//! back-forward cache (`BackForwardCacheDisabledForDelegate`), so the cache case itself only
//! runs headed: `PNEUMATIC_TEST_HEADED=1 cargo test --test tab_navigation`.

use std::time::{Duration, Instant};

use pneumatic::{Driver, LaunchOptions};

async fn setup() -> Option<(Driver, String)> {
    if pneumatic::driver::find_chrome().is_none() {
        eprintln!("no Chrome or Edge found: skipping the browser checks");
        return None;
    }
    let (addr, _task) = pneumatic::fixture::serve("127.0.0.1:0").await.unwrap();
    let opts = LaunchOptions {
        // short, so a regression fails in seconds instead of hanging the suite
        timeout: Duration::from_secs(8),
        no_sandbox: std::env::var_os("CI").is_some() && cfg!(target_os = "linux"),
        headless: std::env::var_os("PNEUMATIC_TEST_HEADED").is_none(),
        ..LaunchOptions::default()
    };
    let driver = Driver::launch(opts).await.unwrap();
    Some((driver, format!("http://{addr}")))
}

async fn path(tab: &pneumatic::Tab) -> String {
    tab.eval("location.pathname")
        .await
        .unwrap()
        .as_str()
        .unwrap_or_default()
        .to_string()
}

#[tokio::test]
async fn back_and_forward_do_not_wait_for_a_load_event() {
    let Some((driver, base)) = setup().await else {
        return;
    };
    let tab = driver.new_tab().await.unwrap();
    tab.goto(&format!("{base}/frames")).await.unwrap();
    tab.eval("window.__restored = false; addEventListener('pageshow', e => window.__restored = e.persisted); 0")
        .await
        .unwrap();
    tab.goto(&format!("{base}/mouse")).await.unwrap();

    let t = Instant::now();
    tab.back().await.unwrap();
    let took = t.elapsed();
    assert_eq!(path(&tab).await, "/frames");
    assert!(took < Duration::from_secs(2), "back took {took:?}");
    // true when the page came from the back-forward cache (headed only); either way is fine
    let restored = tab.eval("window.__restored === true").await.unwrap();
    eprintln!("back took {took:?}, restored from the back-forward cache: {restored}");

    let t = Instant::now();
    tab.forward().await.unwrap();
    let took = t.elapsed();
    assert_eq!(path(&tab).await, "/mouse");
    assert!(took < Duration::from_secs(2), "forward took {took:?}");

    // nothing further forward: a no-op, not an error or a wait
    let t = Instant::now();
    tab.forward().await.unwrap();
    assert!(t.elapsed() < Duration::from_secs(1));
    assert_eq!(path(&tab).await, "/mouse");

    // the page is usable after coming back
    tab.back().await.unwrap();
    assert_eq!(tab.eval("1 + 1").await.unwrap(), 2);
    driver.close().await.unwrap();
}

#[tokio::test]
async fn attaching_a_popup_keeps_held_tabs_working() {
    let Some((driver, base)) = setup().await else {
        return;
    };
    let first = driver.new_tab().await.unwrap();
    first.goto(&format!("{base}/popup")).await.unwrap();

    let before = driver.page_ids().await.unwrap();
    first.click("#link").await.unwrap();
    let id = {
        let t = Instant::now();
        loop {
            let ids = driver.page_ids().await.unwrap();
            if let Some(id) = ids.into_iter().find(|i| !before.contains(i)) {
                break id;
            }
            assert!(t.elapsed() < Duration::from_secs(5), "no pop-up opened");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    let popup = driver.attach_tab(&id).await.unwrap();
    popup
        .wait_for("#via", pneumatic::tab::State::Visible)
        .await
        .unwrap();
    assert_eq!(path(&popup).await, "/popup/child");

    // the tab held from before the attach still answers
    assert_eq!(path(&first).await, "/popup");
    first.goto(&format!("{base}/mouse")).await.unwrap();
    assert_eq!(path(&first).await, "/mouse");
    driver.close().await.unwrap();
}

#[tokio::test]
async fn attach_tab_on_a_connected_browser_keeps_held_tabs_working() {
    let Some((driver, base)) = setup().await else {
        return;
    };
    let held = driver.new_tab().await.unwrap();
    held.goto(&format!("{base}/popup")).await.unwrap();

    // a second client on the same browser (what pneumatic-mcp's test_debug does)
    let other = Driver::connect(driver.ws_url(), driver.options().clone())
        .await
        .unwrap();
    let theirs = other.attach_tab(&held.target_id()).await.unwrap();
    assert_eq!(path(&theirs).await, "/popup");
    let second = other.new_tab().await.unwrap();
    second.goto(&format!("{base}/mouse")).await.unwrap();
    let again = other.attach_tab(&second.target_id()).await.unwrap();
    assert_eq!(path(&again).await, "/mouse");
    // tabs held from before still answer, on both clients
    assert_eq!(path(&theirs).await, "/popup");
    assert_eq!(path(&second).await, "/mouse");
    assert_eq!(path(&held).await, "/popup");
    other.close().await.unwrap();
    driver.close().await.unwrap();
}

#[tokio::test]
async fn startup_tab_attached_after_launch_navigates() {
    let Some((driver, base)) = setup().await else {
        return;
    };
    // Headless Chrome opens no start-up tab; a headed one lists `chrome://newtab/` a moment
    // after launch returns. Taken over with `attach_tab`, which used to refetch the targets
    // and could leave this tab's `goto` waiting out the whole timeout.
    let t = Instant::now();
    let start = loop {
        if let Some(p) = driver.open_pages().await.unwrap().into_iter().next() {
            break p;
        }
        if t.elapsed() > Duration::from_secs(3) {
            eprintln!("the browser opened no start-up tab (headless): nothing to check");
            driver.close().await.unwrap();
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    let tab = driver.attach_tab(&start.target_id).await.unwrap();
    for page in ["/frames", "/mouse", "/popup"] {
        let t = Instant::now();
        tab.goto(&format!("{base}{page}")).await.unwrap();
        assert!(
            t.elapsed() < Duration::from_secs(5),
            "goto took {:?}",
            t.elapsed()
        );
        assert_eq!(path(&tab).await, page);
    }
    tab.back().await.unwrap();
    assert_eq!(path(&tab).await, "/mouse");
    driver.close().await.unwrap();
}
