//! WebKit over classic WebDriver, against the fixture app: the same flows the Firefox tests run.
//!
//! Two drivers:
//! - a real WebKit driver (`WebKitWebDriver`, `WPEWebDriver` or `safaridriver`), when one is
//!   found; skipped with a note otherwise. WebKitGTK needs a display: run under `xvfb-run -a`
//!   (the `webkit` CI job does). `PNEUMATIC_WEBKIT_DRIVER` points at a driver elsewhere.
//! - pneumatic's own WebDriver server (`pneumatic-webdriver`, Chrome behind it), which checks
//!   the same client code against a real browser on machines without WebKit. Skipped when no
//!   Chrome or Edge is installed.

use std::time::Duration;

use pneumatic::LaunchOptions;
use pneumatic::expect::Cond;
use pneumatic::webkit::{WebKit, WebKitDriverKind, find_webkit_driver};
use pneumatic::{BlazorWait, State, TextMatch, by_label, by_role};
use serde_json::json;

fn options() -> LaunchOptions {
    LaunchOptions {
        timeout: Duration::from_secs(10),
        ..LaunchOptions::default()
    }
}

async fn real_webkit() -> Option<(WebKit, String)> {
    // the webkit CI job sets this, so a missing driver fails there instead of skipping
    let required = std::env::var_os("PNEUMATIC_REQUIRE_WEBKIT").is_some();
    let Some(driver) = find_webkit_driver() else {
        assert!(
            !required,
            "PNEUMATIC_REQUIRE_WEBKIT is set but no WebKit driver was found"
        );
        eprintln!("no WebKit WebDriver found: skipping the WebKit checks");
        return None;
    };
    // every Mac has safaridriver, but it only works once remote automation is allowed
    if WebKitDriverKind::of(&driver) == WebKitDriverKind::Safari
        && std::env::var_os("PNEUMATIC_WEBKIT_DRIVER").is_none()
        && !required
    {
        eprintln!(
            "skipping the Safari checks: set PNEUMATIC_WEBKIT_DRIVER=/usr/bin/safaridriver after \
             `safaridriver --enable` to run them"
        );
        return None;
    }
    if WebKitDriverKind::of(&driver) == WebKitDriverKind::Gtk
        && cfg!(target_os = "linux")
        && std::env::var_os("DISPLAY").is_none()
        && std::env::var_os("WAYLAND_DISPLAY").is_none()
    {
        eprintln!("WebKitGTK needs a display: skipping the WebKit checks (run under xvfb-run -a)");
        return None;
    }
    let (addr, _task) = pneumatic::fixture::serve("127.0.0.1:0").await.unwrap();
    let wk = WebKit::launch(options()).await.unwrap();
    eprintln!(
        "WebKit: {} {} ({})",
        wk.browser_name(),
        wk.version(),
        driver.display()
    );
    Some((wk, format!("http://{addr}")))
}

/// The client against pneumatic-webdriver (Chrome), for machines without WebKit.
async fn chrome_behind_webdriver() -> Option<(WebKit, String)> {
    if pneumatic::driver::find_chrome().is_none() {
        eprintln!("no Chrome or Edge found: skipping the WebDriver client checks");
        return None;
    }
    let (addr, _task) = pneumatic::fixture::serve("127.0.0.1:0").await.unwrap();
    let defaults = pneumatic::webdriver::ServerDefaults {
        force_headless: true,
        ..Default::default()
    };
    let (wd, _server, _task) = pneumatic::webdriver::serve("127.0.0.1:0", defaults)
        .await
        .unwrap();
    // Ubuntu's AppArmor rules stop Chrome's sandbox for unprivileged users
    let args: Vec<&str> = if std::env::var_os("CI").is_some() && cfg!(target_os = "linux") {
        vec!["--no-sandbox"]
    } else {
        vec![]
    };
    let wk = WebKit::connect_with(
        &format!("http://{wd}"),
        options(),
        json!({"goog:chromeOptions": {"args": args}}),
    )
    .await
    .unwrap();
    eprintln!(
        "pneumatic-webdriver: {} {}",
        wk.browser_name(),
        wk.version()
    );
    Some((wk, format!("http://{addr}")))
}

/// A page from markup, for controls the fixture app has no page for.
fn page(html: &str) -> String {
    let mut s = String::from("data:text/html,");
    for b in html.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            s.push(b as char);
        } else {
            s.push_str(&format!("%{b:02X}"));
        }
    }
    s
}

async fn signs_in_searches_and_reads_the_result(wk: &WebKit, base: &str) {
    let tab = wk.new_tab().await.unwrap();
    tab.goto(base).await.unwrap();
    // the login form renders late, like a Blazor component: fill waits for it
    tab.fill("#username", "qa.user").await.unwrap();
    tab.fill("#password", "fixture-password").await.unwrap();
    tab.click("#signin").await.unwrap();
    // a "Please wait..." overlay covers the page: the click waits until it is gone
    tab.fill("#record", "REC-0043").await.unwrap();
    tab.click("#go").await.unwrap();
    assert_eq!(tab.text("#result .name").await.unwrap(), "Sample, Bruno");
    tab.expect(
        "#result .name",
        Cond::Text(TextMatch::Exact("Sample, Bruno".into())),
        false,
    )
    .await
    .unwrap();
    tab.expect_url(&TextMatch::contains("/app")).await.unwrap();
    assert_eq!(tab.input_value("#record").await.unwrap(), "REC-0043");
    let png = tab.screenshot(false).await.unwrap();
    assert_eq!(&png[..4], b"\x89PNG");
    let png = tab.screenshot(true).await.unwrap();
    assert_eq!(&png[..4], b"\x89PNG");

    // the page area is the viewport asked for
    let size = tab.eval("[innerWidth, innerHeight]").await.unwrap();
    assert_eq!(size, json!([1280, 720]), "viewport");

    // a failing assertion names what was there; a second tab has its own page
    let mut short = wk.new_tab().await.unwrap();
    short.set_timeout(Duration::from_millis(600));
    short.goto(&format!("{base}/dialogs")).await.unwrap();
    let e = short
        .expect("#nothing-here", Cond::Visible, false)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        e.contains("to be visible") && e.contains("no element matches"),
        "{e}"
    );
    let e = short.click("#nothing-here").await.unwrap_err().to_string();
    assert!(e.contains("Timeout 600ms"), "{e}");
    // the first tab still shows its page
    assert!(tab.url().await.unwrap().contains("/app"));
    short.close().await.unwrap();
    assert_eq!(tab.text("#result .name").await.unwrap(), "Sample, Bruno");
}

async fn waits_for_the_blazor_circuit_before_acting(wk: &WebKit, base: &str) {
    let tab = wk.new_tab().await.unwrap();
    // the record API needs a session
    tab.goto(base).await.unwrap();
    tab.fill("#username", "qa.user").await.unwrap();
    tab.fill("#password", "fixture-password").await.unwrap();
    tab.click("#signin").await.unwrap();
    tab.wait_for("#record", State::Visible).await.unwrap();

    tab.goto(&format!("{base}/blazor?delay=800")).await.unwrap();
    // the hook went in while the page loaded
    tab.set_blazor_wait(Some(BlazorWait::default()));
    tab.fill(&by_label("Record number"), "REC-0042")
        .await
        .unwrap();
    tab.click(&by_role("button").name("Search").to_string())
        .await
        .unwrap();
    tab.wait_for("#result span", State::Attached).await.unwrap();
    let shown = tab.text("role=status").await.unwrap();
    assert!(shown.contains("Example, Alice"), "page shows {shown:?}");
    let st = tab.blazor_state().await.unwrap();
    assert!(st.hooked && st.connected, "{}", st.summary());
    tab.set_blazor_wait(None);
}

async fn keys_selects_checkboxes_dialogs_and_history(
    wk: &WebKit,
    base: &str,
    modifier_keydown: bool,
) {
    let tab = wk.new_tab().await.unwrap();
    tab.goto(&page(
        r#"<title>Controls</title>
        <select id="ward"><option value="a">North</option><option value="b">South</option></select>
        <input id="agree" type="checkbox">
        <input id="q"><p id="keys"></p>
        <script>
        document.getElementById('q').addEventListener('keydown', e =>
          document.getElementById('keys').textContent += e.key + (e.ctrlKey ? '(ctrl)' : '') + ' ');
        </script>"#,
    ))
    .await
    .unwrap();
    assert_eq!(tab.title().await.unwrap(), "Controls");
    tab.select_option("#ward", &["South"]).await.unwrap();
    assert_eq!(tab.input_value("#ward").await.unwrap(), "b");
    tab.set_checked("#agree", true).await.unwrap();
    assert_eq!(
        tab.eval("document.getElementById('agree').checked")
            .await
            .unwrap(),
        true
    );
    tab.type_text("#q", "ab", Duration::ZERO).await.unwrap();
    tab.press("Control+a").await.unwrap();
    tab.press("Enter").await.unwrap();
    let keys = tab.text("#keys").await.unwrap();
    if modifier_keydown {
        // the Control keydown itself has ctrlKey set, as in every browser
        assert_eq!(keys.trim(), "a b Control(ctrl) a(ctrl) Enter");
    } else {
        // pneumatic-webdriver sends a pressed modifier with the next key only
        assert_eq!(keys.trim(), "a b a(ctrl) Enter");
    }
    // fill replaces the selected text
    tab.fill("#q", "new text").await.unwrap();
    assert_eq!(tab.input_value("#q").await.unwrap(), "new text");

    // a dialog never hangs the tab: it is dismissed
    tab.goto(&format!("{base}/dialogs")).await.unwrap();
    tab.click("#confirm").await.unwrap();
    tab.expect(
        "#result",
        Cond::Text(TextMatch::Exact("confirm:false".into())),
        false,
    )
    .await
    .unwrap();

    tab.back().await.unwrap();
    assert_eq!(tab.title().await.unwrap(), "Controls");
    tab.forward().await.unwrap();
    assert!(tab.url().await.unwrap().ends_with("/dialogs"));
    tab.reload().await.unwrap();
    assert!(tab.url().await.unwrap().ends_with("/dialogs"));

    // values JSON can carry come back as JSON
    let v = tab
        .eval("({a: [1, 'x', null, undefined], b: {c: true}, n: NaN, p: Promise.resolve(2)})")
        .await
        .unwrap();
    assert_eq!(v["a"], json!([1, "x", null, null]));
    assert_eq!(v["b"]["c"], true);
    assert!(v["n"].is_null());
    assert_eq!(tab.eval("Promise.resolve(42)").await.unwrap(), 42);
    // several statements: the value of the last one
    assert_eq!(tab.eval("const x = 20; x + 1").await.unwrap(), 21);
    let e = tab.eval("nope()").await.unwrap_err().to_string();
    assert!(e.contains("nope"), "{e}");
    assert_eq!(
        tab.wait_for_function("document.readyState === 'complete' && 7")
            .await
            .unwrap(),
        7
    );
}

#[tokio::test]
async fn webkit_runs_the_fixture_flows() {
    let Some((wk, base)) = real_webkit().await else {
        return;
    };
    assert!(!wk.session_id().is_empty());
    signs_in_searches_and_reads_the_result(&wk, &base).await;
    waits_for_the_blazor_circuit_before_acting(&wk, &base).await;
    keys_selects_checkboxes_dialogs_and_history(&wk, &base, true).await;
    let pid = wk.pid().unwrap();
    wk.close().await.unwrap();
    assert!(!pneumatic::watchdog::process_alive(pid));
}

#[tokio::test]
async fn webkit_dropped_without_close_still_cleans_up() {
    let Some((wk, _base)) = real_webkit().await else {
        return;
    };
    let pid = wk.pid().unwrap();
    drop(wk); // a panic or early return in a test
    // the driver is killed at once; give the OS a moment to reap it
    for _ in 0..50 {
        if !pneumatic::watchdog::process_alive(pid) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(!pneumatic::watchdog::process_alive(pid));
}

#[tokio::test]
async fn webdriver_client_runs_the_fixture_flows_on_pneumatic_webdriver() {
    let Some((wk, base)) = chrome_behind_webdriver().await else {
        return;
    };
    signs_in_searches_and_reads_the_result(&wk, &base).await;
    waits_for_the_blazor_circuit_before_acting(&wk, &base).await;
    keys_selects_checkboxes_dialogs_and_history(&wk, &base, false).await;
    wk.close().await.unwrap();
}
