//! Resilience drills against the fixture's ward board (`/board`), through a fault proxy.
//!
//! - The honest board shows a banner while its data cannot load: a blackhole, refused
//!   connections or the browser going offline must pass (error shown, then recovered).
//! - The silent board keeps old data with no sign of trouble: the same blackhole must fail
//!   as "old data as if it were current".
//! - The leaky board piles up DOM nodes: a sped-up shift must catch it, and pass the clean
//!   board.
//! - Dropping the live connection closes the Blazor stand-in's socket (its reconnect dialog
//!   shows).
//!
//! Skipped (with a note) when no Chrome or Edge is installed.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use pneumatic::resilience::{
    self, Drill, Outcome, RunOptions, fault,
    proxy::{FaultProxy, serve_control},
};
use serde_json::json;

fn have_chrome() -> bool {
    if pneumatic::driver::find_chrome().is_none() {
        eprintln!("no Chrome or Edge found: skipping the resilience drills");
        return false;
    }
    true
}

fn opts() -> RunOptions {
    RunOptions {
        headless: std::env::var_os("PNEUMATIC_TEST_HEADED").is_none(),
        no_sandbox: std::env::var_os("CI").is_some() && cfg!(target_os = "linux"),
        ..RunOptions::default()
    }
}

/// The fixture behind a fault proxy with a control port. Returns (proxy address, control URL).
async fn board_behind_proxy() -> (String, String, Arc<FaultProxy>) {
    let (fixture, _task) = pneumatic::fixture::serve("127.0.0.1:0").await.unwrap();
    let p = Arc::new(
        FaultProxy::start("127.0.0.1:0", &fixture.to_string())
            .await
            .unwrap(),
    );
    let (control, _ctl) = serve_control("127.0.0.1:0", p.clone(), None).await.unwrap();
    (p.addr().to_string(), format!("http://{control}"), p)
}

fn drill(app: &str, control: &str, scenarios: serde_json::Value) -> Drill {
    Drill::from_json(
        &json!({
            "name": "ward board",
            "app": app,
            "probe": {
                "data": "#census",
                "as_of": { "selector": "#as-of", "attribute": "datetime", "max_age": "2s" }
            },
            "proxies": [ { "name": "web", "control": control } ],
            "defaults": { "sample_every": "500ms", "recover_within": "15s", "observe": "3s" },
            "scenarios": scenarios
        })
        .to_string(),
    )
    .unwrap()
}

#[tokio::test]
async fn an_honest_page_shows_an_error_and_recovers() {
    if !have_chrome() {
        return;
    }
    let (addr, control, proxy) = board_behind_proxy().await;
    let d = drill(
        &format!("http://{addr}/board?every=500"),
        &control,
        json!([
            { "name": "web server unreachable", "fault": { "kind": "proxy", "proxy": "web", "action": "blackhole", "for": "4s" } },
            { "name": "connections refused", "fault": { "kind": "proxy", "proxy": "web", "action": "refuse", "for": "3s" } },
            { "name": "connections cut", "fault": { "kind": "proxy", "proxy": "web", "action": "cut" } },
            { "name": "browser offline", "fault": { "kind": "offline", "for": "3s" } },
            { "name": "server restart", "fault": { "kind": "sql_kill", "program_name": "App" } }
        ]),
    );
    let results = resilience::run_scenarios(&d, &opts()).await.unwrap();
    let by: HashMap<&str, &resilience::ScenarioResult> =
        results.iter().map(|r| (r.name.as_str(), r)).collect();
    for name in [
        "web server unreachable",
        "connections refused",
        "browser offline",
    ] {
        let r = by[name];
        assert_eq!(
            r.outcome,
            Outcome::Passed,
            "{name}: {} {:?} timeline {}",
            r.summary,
            r.failures,
            r.timeline
        );
        assert!(
            r.time_to_error_s.is_some(),
            "{name} showed no error: {}",
            r.timeline
        );
        assert!(r.timeline.contains('!'), "{}", r.timeline);
    }
    assert_eq!(
        by["connections cut"].outcome,
        Outcome::Passed,
        "{:?}",
        by["connections cut"]
    );
    // disruptive faults wait for --allow-disruptive
    assert_eq!(by["server restart"].outcome, Outcome::Skipped);
    assert!(
        proxy.status().fault.is_none(),
        "the drill left a fault behind"
    );

    let mut rep = resilience::DrillReport::new(&d);
    rep.scenarios = results;
    rep.finish();
    assert_eq!(rep.exit_code(), 0);
    let md = rep.markdown();
    assert!(md.contains("| web server unreachable |"), "{md}");
    let dir = std::env::temp_dir().join(format!("pneumatic-drill-test-{}", std::process::id()));
    rep.write_all(&dir).unwrap();
    assert!(dir.join("junit.xml").exists() && dir.join("report.json").exists());
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn a_page_that_keeps_old_data_quietly_fails() {
    if !have_chrome() {
        return;
    }
    let (addr, control, _proxy) = board_behind_proxy().await;
    let d = drill(
        &format!("http://{addr}/board?every=500&silent=1"),
        &control,
        json!([
            { "name": "web server unreachable", "fault": { "kind": "proxy", "proxy": "web", "action": "blackhole", "for": "5s" } }
        ]),
    );
    let r = &resilience::run_scenarios(&d, &opts()).await.unwrap()[0];
    assert_eq!(r.outcome, Outcome::Failed, "{r:?}");
    assert!(
        r.failures[0].contains("old data as if it were current"),
        "{:?}",
        r.failures
    );
    assert!(r.timeline.contains('S'), "{}", r.timeline);
    assert!(r.silent_s.is_some());
}

fn shift_drill(app: &str) -> Drill {
    Drill::from_json(
        &json!({
            "name": "night shift",
            "app": app,
            "probe": {
                "data": "#census",
                "as_of": { "selector": "#as-of", "attribute": "datetime", "max_age": "30s" }
            },
            "shift": {
                "hours": 1, "speed": 360, "sample_every": "5m",
                "limits": { "dom_growth": 150, "heap_growth_mb": 200, "browser_growth_mb": 2000 }
            }
        })
        .to_string(),
    )
    .unwrap()
}

#[tokio::test]
async fn a_sped_up_shift_catches_a_leaking_page() {
    if !have_chrome() {
        return;
    }
    let (fixture, _task) = pneumatic::fixture::serve("127.0.0.1:0").await.unwrap();
    // timeout=0: no request timeout on the page's (sped-up) clock
    let leaky = shift_drill(&format!(
        "http://{fixture}/board?every=1000&timeout=0&leak=1"
    ));
    let r = resilience::shift::run(&leaky, leaky.shift.as_ref().unwrap(), &opts())
        .await
        .unwrap();
    assert_eq!(r.outcome, Outcome::Failed, "{}", r.markdown());
    assert!(
        r.failures.iter().any(|f| f.starts_with("DOM nodes grew")),
        "{:?}",
        r.failures
    );
    assert!(r.page_hours >= 0.99, "{}", r.page_hours);
    assert!(r.samples.len() >= 12, "{}", r.samples.len());

    let clean = shift_drill(&format!("http://{fixture}/board?every=1000&timeout=0"));
    let r = resilience::shift::run(&clean, clean.shift.as_ref().unwrap(), &opts())
        .await
        .unwrap();
    assert_eq!(r.outcome, Outcome::Passed, "{}", r.markdown());
    assert_eq!(r.silent, 0);
}

#[tokio::test]
async fn dropping_the_live_connection_closes_the_circuit() {
    if !have_chrome() {
        return;
    }
    let (fixture, _task) = pneumatic::fixture::serve("127.0.0.1:0").await.unwrap();
    let d = Drill::from_json(
        &json!({ "name": "blazor", "app": format!("http://{fixture}/blazor?delay=100") })
            .to_string(),
    )
    .unwrap();
    let (driver, tab) = resilience::open_session(&d, &opts()).await.unwrap();
    tab.wait_for_blazor(&pneumatic::BlazorWait::default())
        .await
        .unwrap();
    let proxies = HashMap::new();
    let resolve = |_: &str| -> anyhow::Result<String> { anyhow::bail!("no SQL here") };
    let env = fault::Env {
        tab: &tab,
        proxies: &proxies,
        connection: &resolve,
        lasts: Duration::from_secs(10),
    };
    let inj = fault::inject(&resilience::Fault::DropLiveConnection, &env)
        .await
        .unwrap();
    assert!(inj.note.starts_with("1 WebSocket"), "{}", inj.note);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let st = tab.blazor_state().await.unwrap();
    assert!(!st.connected && st.closes >= 1, "{st:?}");
    assert!(st.reconnect, "the reconnect dialog should show: {st:?}");
    // nothing left to drop
    assert!(
        fault::inject(&resilience::Fault::DropLiveConnection, &env)
            .await
            .is_err()
    );
    driver.close().await.unwrap();
}
