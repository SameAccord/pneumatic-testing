//! Locators inside iframes from another origin, against the fixture app's `/frames/cross`:
//! `#pay` is served from the other loopback name (another site), `#receipt` inside it comes
//! from the first origin again, and `#note` (in the page) and `#memo` (in `#pay`) are `data:`
//! frames (another origin, same process as their parent). Same-origin frames (`/frames`) must
//! keep working as before.
//!
//! Whether Chrome gives `#pay` a process of its own depends on its site isolation settings (a
//! stock Chrome 14x on Windows kept `localhost` in the page's process), so the scenario runs
//! twice: as the browser decides, and with `--site-per-process`, where `#pay` and `#receipt`
//! are out-of-process frames reached through sessions of their own.
//!
//! Skipped (with a note) when no Chrome or Edge is installed. Headed:
//! `PNEUMATIC_TEST_HEADED=1 cargo test --test cross_origin_frames`.

use std::time::Duration;

use pneumatic::expect::expect;
use pneumatic::{Driver, LaunchOptions, State};

async fn setup(site_per_process: bool) -> Option<(Driver, String)> {
    if pneumatic::driver::find_chrome().is_none() {
        eprintln!("no Chrome or Edge found: skipping the browser checks");
        return None;
    }
    let (addr, _task) = pneumatic::fixture::serve("127.0.0.1:0").await.unwrap();
    let opts = LaunchOptions {
        timeout: Duration::from_secs(10),
        no_sandbox: std::env::var_os("CI").is_some() && cfg!(target_os = "linux"),
        headless: std::env::var_os("PNEUMATIC_TEST_HEADED").is_none(),
        extra_args: if site_per_process {
            vec!["--site-per-process".into()]
        } else {
            Vec::new()
        },
        ..LaunchOptions::default()
    };
    let driver = Driver::launch(opts).await.unwrap();
    Some((driver, format!("http://{addr}")))
}

const PAY: &str = "#pay >> enter-frame >> ";
const RECEIPT: &str = "#pay >> enter-frame >> #receipt >> enter-frame >> ";

#[tokio::test]
async fn frames_from_another_origin_as_the_browser_runs_them() {
    let Some((driver, base)) = setup(false).await else {
        return;
    };
    scenario(&driver, &base, false).await;
    driver.close().await.unwrap();
}

#[tokio::test]
async fn frames_from_another_origin_out_of_process() {
    let Some((driver, base)) = setup(true).await else {
        return;
    };
    scenario(&driver, &base, true).await;
    driver.close().await.unwrap();
}

async fn scenario(driver: &Driver, base: &str, out_of_process: bool) {
    let mut tab = driver.new_tab().await.unwrap();
    tab.goto(&format!("{base}/frames/cross")).await.unwrap();

    // the page script can't see inside: the frame really is from another origin
    let opaque = tab
        .eval("(() => { try { return document.querySelector('#pay').contentDocument === null } catch (e) { return true } })()")
        .await
        .unwrap();
    assert_eq!(opaque, true);

    // fill and click (the button is below the fold of the page and of the frame)
    tab.fill(&format!("{PAY}#card"), "4242 4242").await.unwrap();
    tab.click(&format!("{PAY}role=button[name=Pay]"))
        .await
        .unwrap();
    expect(&tab, &format!("{PAY}#status"))
        .to_have_text("Paid with 4242 4242")
        .await
        .unwrap();
    assert_eq!(
        tab.text(&format!("{PAY}#status")).await.unwrap(),
        "Paid with 4242 4242"
    );
    assert_eq!(
        tab.input_value(&format!("{PAY}#card")).await.unwrap(),
        "4242 4242"
    );
    assert!(tab.is_visible(&format!("{PAY}#pay-btn")).await.unwrap());
    assert!(!tab.is_visible(&format!("{PAY}#missing")).await.unwrap());
    expect(&tab, &format!("{PAY}#pay-btn"))
        .to_be_visible()
        .await
        .unwrap();

    // Chrome runs #pay in a process of its own (site isolation): an "iframe" target
    let targets = driver
        .browser()
        .execute(chromiumoxide::cdp::browser_protocol::target::GetTargetsParams::default())
        .await
        .unwrap()
        .result
        .target_infos;
    let oopifs = targets.iter().filter(|t| t.r#type == "iframe").count();
    eprintln!("out-of-process frames: {oopifs}");
    if out_of_process {
        assert!(
            oopifs >= 2,
            "expected #pay and #receipt to run out of process"
        );
    }

    // auto-wait: #late is added inside the frame after a moment
    tab.click(&format!("{PAY}#late")).await.unwrap();
    expect(&tab, &format!("{PAY}#late"))
        .to_have_text("Late clicked")
        .await
        .unwrap();
    assert_eq!(tab.count(&format!("{PAY}button")).await.unwrap(), 2);

    // a frame from another origin inside one: typing and clicking
    tab.type_text(
        &format!("{RECEIPT}#email"),
        "a@example.test",
        Duration::ZERO,
    )
    .await
    .unwrap();
    tab.click(&format!("{RECEIPT}#print")).await.unwrap();
    expect(&tab, &format!("{RECEIPT}#printed"))
        .to_have_text("Printed for a@example.test")
        .await
        .unwrap();
    tab.wait_for(&format!("{RECEIPT}label=Email"), State::Editable)
        .await
        .unwrap();

    // another origin in the same process as its parent (data: frames)
    tab.click("#note >> enter-frame >> #nb").await.unwrap();
    expect(&tab, "#note >> enter-frame >> #nb")
        .to_have_text("Noted")
        .await
        .unwrap();
    tab.click(&format!("{PAY}#memo >> enter-frame >> #mb"))
        .await
        .unwrap();
    expect(&tab, &format!("{PAY}#memo >> enter-frame >> #mb"))
        .to_have_text("Memo saved")
        .await
        .unwrap();

    // element screenshots crop the element inside the frame
    let png = tab
        .element_screenshot(&format!("{PAY}#pay-btn"))
        .await
        .unwrap();
    assert!(png.starts_with(b"\x89PNG"));

    // something covering the frame: the click waits, then says what is in the way
    tab.eval("document.getElementById('cover').style.display = 'block'")
        .await
        .unwrap();
    tab.set_timeout(Duration::from_millis(1500));
    let err = tab
        .click(&format!("{PAY}#pay-btn"))
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("covers the frame"), "{err}");
    tab.set_timeout(Duration::from_secs(10));

    // the snapshot says how to reach the frame's content
    let snap = tab.snapshot().await.unwrap();
    assert!(snap.contains("enter-frame"), "{snap}");
    tab.close().await.unwrap();
}

#[tokio::test]
async fn same_origin_frames_work_as_before() {
    let Some((driver, base)) = setup(false).await else {
        return;
    };
    let tab = driver.new_tab().await.unwrap();
    tab.goto(&format!("{base}/frames")).await.unwrap();
    tab.fill("#editor >> enter-frame >> #name", "Sample")
        .await
        .unwrap();
    tab.click("#editor >> enter-frame >> #save").await.unwrap();
    expect(&tab, "#editor >> enter-frame >> #out")
        .to_have_text("Saved Sample")
        .await
        .unwrap();
    let deep = "#editor >> enter-frame >> iframe.preview >> enter-frame >> #deep";
    tab.click(deep).await.unwrap();
    expect(&tab, deep)
        .to_have_text("Deep clicked")
        .await
        .unwrap();
    driver.close().await.unwrap();
}
