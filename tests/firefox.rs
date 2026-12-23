//! Firefox over WebDriver BiDi, against the fixture app: the same flows the Chrome tests run.
//!
//! Skipped (with a note) when no Firefox is installed; `PNEUMATIC_FIREFOX` points at one that is not
//! in the usual places.

use std::time::Duration;

use pneumatic::LaunchOptions;
use pneumatic::expect::Cond;
use pneumatic::firefox::{Firefox, find_firefox};
use pneumatic::{BlazorWait, State, TextMatch, by_label, by_role};

async fn setup() -> Option<(Firefox, String)> {
    if find_firefox().is_none() {
        eprintln!("no Firefox found: skipping the Firefox checks");
        return None;
    }
    let (addr, _task) = pneumatic::fixture::serve("127.0.0.1:0").await.unwrap();
    let opts = LaunchOptions {
        timeout: Duration::from_secs(10),
        memory_saver: true,
        ..LaunchOptions::default()
    };
    let ff = Firefox::launch(opts).await.unwrap();
    Some((ff, format!("http://{addr}")))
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

#[tokio::test]
async fn signs_in_searches_and_reads_the_result() {
    let Some((ff, base)) = setup().await else {
        return;
    };
    assert!(!ff.version().is_empty());
    let ctx = ff.new_context().await.unwrap();
    let tab = ff.new_tab_in(&ctx).await.unwrap();
    tab.goto(&base).await.unwrap();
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

    // a failing assertion names what was there
    let mut short = ff.new_tab_in(&ctx).await.unwrap();
    short.set_timeout(Duration::from_millis(600));
    short.goto(&base).await.unwrap();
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
    ff.close().await.unwrap();
}

#[tokio::test]
async fn waits_for_the_blazor_circuit_before_acting() {
    let Some((ff, base)) = setup().await else {
        return;
    };
    let tab = ff.new_tab().await.unwrap();
    // the record API needs a session
    tab.goto(&base).await.unwrap();
    tab.fill("#username", "qa.user").await.unwrap();
    tab.fill("#password", "fixture-password").await.unwrap();
    tab.click("#signin").await.unwrap();
    tab.wait_for("#record", State::Visible).await.unwrap();

    tab.goto(&format!("{base}/blazor?delay=800")).await.unwrap();
    // the hook (a BiDi preload script) saw the SignalR socket open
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
    ff.close().await.unwrap();
}

#[tokio::test]
async fn keys_selects_checkboxes_dialogs_and_history() {
    let Some((ff, base)) = setup().await else {
        return;
    };
    let tab = ff.new_tab().await.unwrap();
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
    assert_eq!(
        tab.text("#keys").await.unwrap().trim(),
        // the Control keydown itself has ctrlKey set, as in every browser
        "a b Control(ctrl) a(ctrl) Enter"
    );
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

    // values JSON can carry come back as JSON
    let v = tab
        .eval("({a: [1, 'x', null, undefined], b: {c: true}, n: NaN, p: Promise.resolve(2)})")
        .await
        .unwrap();
    assert_eq!(v["a"], serde_json::json!([1, "x", null, null]));
    assert_eq!(v["b"]["c"], true);
    assert!(v["n"].is_null());
    assert_eq!(tab.eval("Promise.resolve(42)").await.unwrap(), 42);
    let e = tab.eval("nope()").await.unwrap_err().to_string();
    assert!(e.contains("nope"), "{e}");
    ff.close().await.unwrap();
}

#[tokio::test]
async fn contexts_keep_cookies_apart_and_close_leaves_nothing() {
    let Some((ff, base)) = setup().await else {
        return;
    };
    let a = ff.new_context().await.unwrap();
    let b = ff.new_context().await.unwrap();
    let ta = ff.new_tab_in(&a).await.unwrap();
    let tb = ff.new_tab_in(&b).await.unwrap();
    ta.goto(&base).await.unwrap();
    ta.fill("#username", "qa.user").await.unwrap();
    ta.fill("#password", "fixture-password").await.unwrap();
    ta.click("#signin").await.unwrap();
    ta.wait_for("#record", State::Visible).await.unwrap();
    // the other context has no session: /app sends it back to the sign-in page
    tb.goto(&format!("{base}/app")).await.unwrap();
    tb.wait_for("#username", State::Visible).await.unwrap();
    assert!(!tb.url().await.unwrap().contains("/app"));
    ff.close_context(b).await.unwrap();

    let pid = ff.pid().unwrap();
    let dir = ff.profile_dir().unwrap().to_path_buf();
    assert!(dir.join("user.js").is_file());
    ff.close().await.unwrap();
    assert!(!pneumatic::watchdog::process_alive(pid));
    assert!(!dir.exists(), "profile left behind: {}", dir.display());
}

#[tokio::test]
async fn dropping_without_close_still_cleans_up() {
    let Some((ff, _base)) = setup().await else {
        return;
    };
    let pid = ff.pid().unwrap();
    let dir = ff.profile_dir().unwrap().to_path_buf();
    drop(ff); // a panic or early return in a test
    assert!(!pneumatic::watchdog::process_alive(pid));
    assert!(!dir.exists(), "profile left behind: {}", dir.display());
}
