//! pneumatic-monitor end to end without a browser: the HTTP engine against the fixture app, the
//! Zabbix sender against a fake trapper, time limits against a server that never answers.
//! (Browser checks are covered by the real-browser CI job; see docs/monitor.md.)

use std::time::Duration;

use pneumatic::monitor::{self, Config, RunReport, RunSettings, Status, zabbix};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

async fn fixture() -> String {
    let (addr, _task) = pneumatic::fixture::serve("127.0.0.1:0").await.unwrap();
    format!("http://{addr}/")
}

fn config(base: &str, checks: &str) -> Config {
    let yaml =
        format!("name: test\ndefaults:\n  base_url: {base}\n  timeout: 10s\nchecks:\n{checks}");
    Config::parse(&yaml, false).unwrap_or_else(|e| panic!("{e:#}\n{yaml}"))
}

fn by_name<'a>(r: &'a RunReport, name: &str) -> &'a monitor::CheckResult {
    r.checks
        .iter()
        .find(|c| c.name == name)
        .unwrap_or_else(|| panic!("no result for {name}: {}", r.to_text()))
}

#[tokio::test]
async fn http_checks_pass_and_fail_for_the_right_reasons() {
    let base = fixture().await;
    let cfg = config(
        &base,
        r#"
  - name: home
    kind: http
    url: /
    expect: { status: 200, contains: ["Fixture Records"], not_contains: ["unhandled error"] }
  - name: missing-text
    kind: http
    url: /
    expect: { contains: ["Text that is not there"] }
  - name: not-found
    kind: http
    url: /no-such-page
  - name: not-found-is-a-warning
    kind: http
    url: /no-such-page
    on_fail: warning
  - name: redirect
    kind: http
    url: /app
    follow_redirects: false
    expect: { status: 302, headers: { location: "/" } }
  - name: header-missing
    kind: http
    url: /
    expect: { headers: { strict-transport-security: "" } }
  - name: writes-refused
    kind: http
    url: /api/login
    method: POST
    body: username=x
  - name: hub
    kind: blazor_negotiate
  - name: no-hub
    kind: blazor_negotiate
    url: /not-a-hub
"#,
    );
    let r = monitor::run(&cfg, &RunSettings::default()).await;
    println!("{}", r.to_text());

    let home = by_name(&r, "home");
    assert_eq!(home.status_text, Status::Ok, "{}", home.message);
    assert_eq!(home.details["http_status"], 200);

    let m = by_name(&r, "missing-text");
    assert_eq!(m.status_text, Status::Critical);
    assert!(m.message.contains("does not contain"), "{}", m.message);

    let nf = by_name(&r, "not-found");
    assert_eq!(nf.status_text, Status::Critical);
    assert!(
        nf.message.contains("HTTP 404 (expected 2xx)"),
        "{}",
        nf.message
    );
    assert_eq!(
        by_name(&r, "not-found-is-a-warning").status_text,
        Status::Warning
    );

    assert_eq!(by_name(&r, "redirect").status_text, Status::Ok);
    let hm = by_name(&r, "header-missing");
    assert_eq!(hm.status_text, Status::Critical);
    assert!(hm.message.contains("no strict-transport-security header"));

    let w = by_name(&r, "writes-refused");
    assert_eq!(w.status_text, Status::Critical);
    assert!(w.message.contains("allow_writes"), "{}", w.message);

    let hub = by_name(&r, "hub");
    assert_eq!(hub.status_text, Status::Ok, "{}", hub.message);
    assert!(hub.message.contains("WebSockets"));
    let nohub = by_name(&r, "no-hub");
    assert_eq!(nohub.status_text, Status::Critical);
    assert!(nohub.message.contains("404"), "{}", nohub.message);

    assert_eq!(r.status_text, Status::Critical);
    assert_eq!(r.status, 2);
    assert_eq!(r.counts.ok, 3);
}

#[tokio::test]
async fn security_check_flags_the_plain_page_and_passes_the_hardened_one() {
    let base = fixture().await;
    let cfg = config(
        &base,
        r#"
  - name: plain
    kind: security
    url: /
    fail_on: high
    warn_on: low
    ignore: [transport.http]
  - name: hardened
    kind: security
    url: /secure
    fail_on: high
    warn_on: medium
    ignore: [transport.http]
  - name: error-page
    kind: security
    url: /error
    fail_on: high
    warn_on: medium
"#,
    );
    let r = monitor::run(&cfg, &RunSettings::default()).await;
    println!("{}", r.to_text());
    let plain = by_name(&r, "plain");
    let ids: Vec<&str> = plain.details["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["id"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&"header.csp_missing"), "{ids:?}");
    assert!(ids.contains(&"header.clickjacking"), "{ids:?}");
    assert_ne!(plain.status_text, Status::Ok);

    let hardened = by_name(&r, "hardened");
    let hids: Vec<&str> = hardened.details["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["id"].as_str().unwrap())
        .collect();
    assert!(!hids.contains(&"header.csp_missing"), "{hids:?}");
    assert!(hids.len() < ids.len(), "{hids:?} vs {ids:?}");

    // the error page leaks its stack and version headers
    let e = by_name(&r, "error-page");
    let eids: Vec<&str> = e.details["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["id"].as_str().unwrap())
        .collect();
    assert!(
        eids.iter().any(|i| i.starts_with("leak-")),
        "error page leaks: {eids:?}"
    );
}

#[tokio::test]
async fn slow_checks_time_out_and_the_run_limit_reports_unknown() {
    // accepts connections and never answers
    let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = silent.local_addr().unwrap();
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((s, _)) = silent.accept().await {
            held.push(s);
        }
    });
    let base = format!("http://{addr}/");
    let cfg = config(
        &base,
        r#"
  - name: slow
    kind: http
    url: /
    timeout: 300ms
"#,
    );
    let r = monitor::run(&cfg, &RunSettings::default()).await;
    let slow = by_name(&r, "slow");
    assert_eq!(slow.status_text, Status::Critical);
    assert!(
        slow.message.contains("timed out after 300 ms"),
        "{}",
        slow.message
    );
    assert!(slow.duration_ms < 2000);

    let cfg = config(
        &base,
        r#"
  - name: slow-a
    kind: http
    url: /
    timeout: 30s
  - name: slow-b
    kind: http
    url: /
    timeout: 30s
"#,
    );
    let t = std::time::Instant::now();
    let r = monitor::run(
        &cfg,
        &RunSettings {
            timeout: Some(Duration::from_millis(400)),
            ..Default::default()
        },
    )
    .await;
    assert!(t.elapsed() < Duration::from_secs(3));
    assert_eq!(r.status_text, Status::Unknown, "{}", r.to_text());
    assert_eq!(r.counts.unknown, 2);
    assert!(by_name(&r, "slow-a").message.contains("run.timeout"));
}

#[tokio::test]
async fn only_runs_named_checks_and_flags_unknown_names() {
    let base = fixture().await;
    let cfg = config(
        &base,
        r#"
  - name: home
    kind: http
    url: /
  - name: off
    kind: http
    url: /no-such-page
    enabled: false
"#,
    );
    // disabled checks are skipped by default
    let r = monitor::run(&cfg, &RunSettings::default()).await;
    assert_eq!(r.checks.len(), 1);
    assert_eq!(r.status_text, Status::Ok);
    // --only runs a disabled check and reports a misspelled one
    let r = monitor::run(
        &cfg,
        &RunSettings {
            only: vec!["off".into(), "hom".into()],
            ..Default::default()
        },
    )
    .await;
    assert_eq!(by_name(&r, "off").status_text, Status::Critical);
    assert_eq!(by_name(&r, "hom").status_text, Status::Unknown);
    // discovery lists enabled checks only
    let d = monitor::discovery(&cfg);
    assert_eq!(d.as_array().unwrap().len(), 1);
    assert_eq!(d[0]["{#CHECK}"], "home");
}

#[tokio::test]
async fn secrets_and_personal_data_never_reach_the_report() {
    // SAFETY: only this test reads this variable.
    unsafe { std::env::set_var("PNEUMATIC_MON_IT_SECRET", "Pa55-word-xyz") };
    let base = fixture().await;
    let cfg = config(
        &base,
        r#"
  - name: secret-in-expectation
    kind: http
    url: /
    expect: { contains: ["${env:PNEUMATIC_MON_IT_SECRET}", "123-45-6789"] }
"#,
    );
    let r = monitor::run(&cfg, &RunSettings::default()).await;
    let json = r.to_json();
    assert!(!json.contains("Pa55-word-xyz"), "{json}");
    assert!(!json.contains("123-45-6789"), "{json}");
    assert!(json.contains("***"), "{json}");
}

/// A fake Zabbix trapper: reads one framed request, answers with `info`.
/// Answers every request with `answer` and hands over what it was sent.
async fn answering(answer: String) -> (String, tokio::sync::mpsc::UnboundedReceiver<String>) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            let mut b = vec![0u8; 4096];
            let n = s.read(&mut b).await.unwrap_or(0);
            let _ = tx.send(String::from_utf8_lossy(&b[..n]).into_owned());
            let _ = s.write_all(answer.as_bytes()).await;
        }
    });
    (format!("http://{addr}/"), rx)
}

#[tokio::test]
async fn a_secret_header_is_not_taken_along_to_another_server() {
    let ok = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
    let (other, mut seen) = answering(ok.into()).await;
    let (base, _first) = answering(format!(
        "HTTP/1.1 302 Found\r\nLocation: {other}?ticket=zqzq1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    ))
    .await;
    // SAFETY: only this test uses the variable
    unsafe { std::env::set_var("PNEUMATIC_T_API_KEY", "k3y-zqzq2") };
    let cfg = config(
        &base,
        r#"
  - name: with-key
    kind: http
    url: /
    headers: { X-Api-Key: "${env:PNEUMATIC_T_API_KEY}" }
"#,
    );
    let r = monitor::run(&cfg, &RunSettings::default()).await;
    let c = by_name(&r, "with-key");
    assert_eq!(c.status_text, Status::Critical, "{}", c.message);
    assert!(c.message.contains("302"), "{}", c.message);
    assert!(seen.try_recv().is_err(), "the other server was asked");
    assert!(!serde_json::to_string(&r).unwrap().contains("zqzq"));

    // the same for a secret in `defaults`, which the hub and security checks send too
    for check in [
        "  - { name: hub, kind: blazor, url: /_blazor }\n",
        "  - { name: headers, kind: security, url: / }\n",
    ] {
        let cfg = Config::parse(
            &format!(
                "name: test\ndefaults:\n  base_url: {base}\n  headers: {{ X-Api-Key: \"${{env:PNEUMATIC_T_API_KEY}}\" }}\nchecks:\n{check}"
            ),
            false,
        )
        .unwrap();
        let r = monitor::run(&cfg, &RunSettings::default()).await;
        assert_eq!(r.checks.len(), 1);
        assert!(
            seen.try_recv().is_err(),
            "the other server was asked: {check}"
        );
    }

    // without a secret the redirect is followed as before
    let cfg = config(&base, "  - { name: plain, kind: http, url: / }\n");
    let r = monitor::run(&cfg, &RunSettings::default()).await;
    assert_eq!(by_name(&r, "plain").status_text, Status::Ok);
    assert!(seen.try_recv().is_ok());
    assert!(!serde_json::to_string(&r).unwrap().contains("zqzq"));
}

async fn fake_zabbix(info: &'static str) -> (String, tokio::task::JoinHandle<serde_json::Value>) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap().to_string();
    let h = tokio::spawn(async move {
        let (mut s, _) = l.accept().await.unwrap();
        let body = zabbix::read_frame(&mut s).await.unwrap();
        let req: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let resp = serde_json::json!({ "response": "success", "info": info });
        s.write_all(&zabbix::frame(resp.to_string().as_bytes()))
            .await
            .unwrap();
        let mut rest = Vec::new();
        let _ = s.read_to_end(&mut rest).await;
        req
    });
    (addr, h)
}

#[tokio::test]
async fn zabbix_sender_sends_the_report_and_reports_rejections() {
    let base = fixture().await;
    let cfg = config(&base, "  - name: home\n    kind: http\n    url: /\n");
    let report = monitor::run(&cfg, &RunSettings::default()).await;

    let (addr, server) =
        fake_zabbix("processed: 1; failed: 0; total: 1; seconds spent: 0.0001").await;
    let item = zabbix::Item {
        host: "downtime-web-01".into(),
        key: zabbix::DEFAULT_KEY.into(),
        value: serde_json::to_string(&report).unwrap(),
        clock: Some(report.started),
    };
    let r = zabbix::send(&addr, std::slice::from_ref(&item), Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!((r.processed, r.failed, r.total), (1, 0, 1));
    let req = server.await.unwrap();
    assert_eq!(req["request"], "sender data");
    assert_eq!(req["data"][0]["host"], "downtime-web-01");
    assert_eq!(req["data"][0]["key"], "pneumatic.monitor.json");
    let sent: RunReport = serde_json::from_str(req["data"][0]["value"].as_str().unwrap()).unwrap();
    assert_eq!(sent.checks[0].name, "home");
    assert_eq!(sent.status, 0);

    let (addr, _server) =
        fake_zabbix("processed: 0; failed: 1; total: 1; seconds spent: 0.0001").await;
    let e = zabbix::send(&addr, &[item], Duration::from_secs(5))
        .await
        .unwrap_err();
    assert!(format!("{e:#}").contains("rejected 1 of 1"), "{e:#}");
}

#[test]
fn the_example_checks_file_is_valid() {
    let cfg = Config::load("examples/monitor/checks.yaml".as_ref()).unwrap();
    assert!(cfg.checks.len() >= 5);
    assert!(cfg.checks.iter().any(|c| c.kind.name() == "browser"));
}

/// Needs the internet: `cargo test --features monitor --test monitor -- --ignored`.
#[tokio::test]
#[ignore]
async fn tls_check_reads_a_public_certificate() {
    let cfg = Config::parse(
        "checks:\n  - name: cert\n    kind: tls\n    url: https://example.com\n    warn_days: 1\n    crit_days: 0\n",
        false,
    )
    .unwrap();
    let r = monitor::run(&cfg, &RunSettings::default()).await;
    println!("{}", r.to_json());
    let c = by_name(&r, "cert");
    assert_eq!(c.status_text, Status::Ok, "{}", c.message);
    assert!(c.details["days_left"].as_f64().unwrap() > 0.0);
}
