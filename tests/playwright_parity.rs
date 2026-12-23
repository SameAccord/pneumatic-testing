//! Browser checks for the Playwright-parity features: role state filters, aria snapshots,
//! in-memory uploads, live network events, HAR replay and recording, WebSocket mocking and
//! proxying (with a SignalR-style JSON exchange), and video.
//!
//! Pages are served by the fixture app, or answered by a route on its origin. Skipped (with a
//! note) when no Chrome or Edge is installed. `PNEUMATIC_CHANNEL=msedge` runs them in Edge.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pneumatic::expect::expect;
use pneumatic::har_replay::{HarOptions, NotFound};
use pneumatic::netevents::NetworkEvent;
use pneumatic::route::Route;
use pneumatic::websocket::{WsMessage, signalr};
use pneumatic::{AriaSnapshotOptions, Driver, FilePayload, InputFile, LaunchOptions, by_role};

async fn setup() -> Option<(Driver, String)> {
    if pneumatic::driver::find_chrome().is_none() {
        eprintln!("no Chrome or Edge found: skipping the browser checks");
        return None;
    }
    let (addr, _task) = pneumatic::fixture::serve("127.0.0.1:0").await.unwrap();
    let opts = LaunchOptions {
        timeout: Duration::from_secs(8),
        no_sandbox: std::env::var_os("CI").is_some() && cfg!(target_os = "linux"),
        headless: std::env::var_os("PNEUMATIC_TEST_HEADED").is_none(),
        ..LaunchOptions::default()
    };
    let driver = Driver::launch(opts).await.unwrap();
    Some((driver, format!("http://{addr}")))
}

/// Serve `html` at `base + path` on the tab.
async fn page(tab: &pneumatic::Tab, base: &str, path: &str, html: &str) {
    let url = format!("{base}{path}");
    tab.route(
        Route::new(&url)
            .unwrap()
            .fulfill(200, "text/html; charset=utf-8", html.to_string()),
    )
    .await
    .unwrap();
    tab.goto(&url).await.unwrap();
}

fn tmp(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("pneumatic-parity-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

async fn wait_until(what: &str, f: impl Fn() -> bool) {
    let t = Instant::now();
    while !f() {
        assert!(
            t.elapsed() < Duration::from_secs(8),
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

const STATES: &str = r#"<!doctype html><title>states</title>
<nav aria-label="Main"><ul><li><a href="/a">Home</a></li><li><a href="/w12">Ward 12</a></li></ul></nav>
<h1>Medication round</h1>
<label><input type="checkbox" id="allergies" checked> Allergies checked</label>
<label><input type="checkbox" id="bloods"> Bloods taken</label>
<label><input type="checkbox" id="all"> All done</label>
<button id="bold" aria-pressed="true">Bold</button><button id="ital" aria-pressed="false">Italic</button>
<button id="menu" aria-expanded="false" onclick="this.setAttribute('aria-expanded','true')">Menu</button>
<div role="tablist"><div role="tab" aria-selected="true">Vitals</div><div role="tab" aria-selected="false">Notes</div></div>
<fieldset disabled><button id="sign">Sign</button></fieldset>
<input aria-label="Dose" value="5 mg">
<script>document.getElementById('all').indeterminate = true;</script>"#;

#[tokio::test]
async fn role_state_filters_and_aria_snapshots() {
    let Some((driver, base)) = setup().await else {
        return;
    };
    let tab = driver.new_tab().await.unwrap();
    page(&tab, &base, "/parity/states", STATES).await;
    eprintln!(
        "browser: {}",
        tab.eval("navigator.userAgent").await.unwrap()
    );

    // role filters, as get_by_role(..., checked=True) etc.
    assert_eq!(tab.count("role=checkbox[checked]").await.unwrap(), 1);
    assert_eq!(
        tab.attribute("role=checkbox[checked]", "id")
            .await
            .unwrap()
            .as_deref(),
        Some("allergies")
    );
    assert_eq!(tab.count("role=checkbox[checked=false]").await.unwrap(), 1);
    assert_eq!(
        tab.attribute("role=checkbox[checked=mixed]", "id")
            .await
            .unwrap()
            .as_deref(),
        Some("all")
    );
    assert_eq!(
        tab.text(&by_role("button").pressed(true).to_string())
            .await
            .unwrap(),
        "Bold"
    );
    assert_eq!(
        tab.text("role=button[pressed=false]").await.unwrap(),
        "Italic"
    );
    assert_eq!(tab.text("role=tab[selected]").await.unwrap(), "Vitals");
    assert_eq!(
        tab.attribute("role=button[disabled]", "id")
            .await
            .unwrap()
            .as_deref(),
        Some("sign")
    );
    tab.click("role=button[name=Menu][expanded=false]")
        .await
        .unwrap();
    expect(&tab, "role=button[name=Menu][expanded]")
        .to_be_visible()
        .await
        .unwrap();
    // clicking a checkbox found by its state, then the state filter follows the page
    tab.click(
        &by_role("checkbox")
            .name("Bloods")
            .checked(false)
            .to_string(),
    )
    .await
    .unwrap();
    expect(&tab, "role=checkbox[checked]")
        .to_have_count(2)
        .await
        .unwrap();
    let e = tab
        .count("role=link[pressed]")
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("only supported for roles button"), "{e}");

    // the outline
    let snap = tab.aria_snapshot("body").await.unwrap();
    eprintln!("{snap}");
    for line in [
        "  - tab \"Vitals\" [selected]",
        "- navigation \"Main\":",
        "      - link \"Home\"",
        "- heading \"Medication round\" [level=1]",
        "- checkbox \"Allergies checked\" [checked]",
        "- checkbox \"All done\" [checked=mixed]",
        "- button \"Bold\" [pressed]",
        "- button \"Menu\" [expanded]",
        "- button \"Sign\" [disabled]",
        "- textbox \"Dose\": 5 mg",
    ] {
        assert!(
            snap.lines().any(|l| l == line),
            "missing `{line}` in\n{snap}"
        );
    }

    // partial matching with a regex name, and a retry while the page changes
    tab.eval("setTimeout(() => { const li = document.createElement('li'); li.innerHTML = '<a href=\"/w14\">Ward 14</a>'; document.querySelector('nav ul').append(li); }, 400); 0")
        .await
        .unwrap();
    expect(&tab, "nav")
        .to_match_aria_snapshot(
            r#"
            - list:
              - listitem:
                - link "Home"
              - listitem:
                - link /Ward 1[4]/
            "#,
        )
        .await
        .unwrap();

    // a failure shows a diff
    let e = expect(&tab, "nav")
        .timeout(Duration::from_millis(500))
        .to_match_aria_snapshot("- list:\n  - listitem:\n    - link \"Discharge\"")
        .await
        .unwrap_err()
        .to_string();
    eprintln!("{e}");
    assert!(e.contains("diff (- expected, + actual)"), "{e}");
    assert!(e.contains("-     - link \"Discharge\""), "{e}");
    assert!(e.contains("+       - link \"Home\""), "{e}");
    expect(&tab, "nav")
        .not()
        .to_match_aria_snapshot("- link \"Discharge\"")
        .await
        .unwrap();

    // snapshot files: written on the first run (which fails), then compared, then updated
    let dir = tmp("aria");
    let mut opts = AriaSnapshotOptions {
        snapshot_dir: dir.join("__screenshots__"),
        results_dir: dir.join("results"),
        update: false,
    };
    let e = expect(&tab, "nav")
        .to_match_aria_snapshot_file("ward-nav", &opts)
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("no aria snapshot `ward-nav` yet"), "{e}");
    let file = dir.join("__screenshots__/ward-nav.aria.yml");
    assert!(
        std::fs::read_to_string(&file)
            .unwrap()
            .contains("link \"Ward 14\"")
    );
    expect(&tab, "nav")
        .to_match_aria_snapshot_file("ward-nav", &opts)
        .await
        .unwrap();
    tab.eval("document.querySelector('a[href=\"/w14\"]').textContent = 'Ward 15'; 0")
        .await
        .unwrap();
    let e = expect(&tab, "nav")
        .timeout(Duration::from_millis(400))
        .to_match_aria_snapshot_file("ward-nav", &opts)
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("+       - link \"Ward 15\""), "{e}");
    assert!(dir.join("results/ward-nav-actual.aria.yml").exists());
    opts.update = true;
    expect(&tab, "nav")
        .to_match_aria_snapshot_file("ward-nav", &opts)
        .await
        .unwrap();
    assert!(
        std::fs::read_to_string(&file)
            .unwrap()
            .contains("link \"Ward 15\"")
    );
    let _ = std::fs::remove_dir_all(&dir);
    driver.close().await.unwrap();
}

const UPLOAD: &str = r#"<!doctype html><title>upload</title>
<input type="file" id="one"><input type="file" id="many" multiple>
<script>
window.__seen = {};
for (const id of ['one', 'many']) {
  document.getElementById(id).addEventListener('change', async e => {
    const out = [];
    for (const f of e.target.files) {
      const head = new Uint8Array(await f.slice(0, 4).arrayBuffer());
      out.push({ name: f.name, type: f.type, size: f.size, head: Array.from(head),
                 text: f.size < 1000 ? await f.text() : '' });
    }
    window.__seen[id] = out;
  });
}
</script>"#;

#[tokio::test]
async fn uploads_from_memory() {
    let Some((driver, base)) = setup().await else {
        return;
    };
    let tab = driver.new_tab().await.unwrap();
    page(&tab, &base, "/parity/upload", UPLOAD).await;

    tab.set_input_file_payloads(
        "#many",
        &[
            FilePayload::new("results.csv", "text/csv", "mrn,value\nTEST-1,4.2\n"),
            // the type given wins over what the extension says
            FilePayload::new("scan.png", "application/pdf", b"%PDF-1.7 fake".to_vec()),
        ],
    )
    .await
    .unwrap();
    tab.wait_for_function("window.__seen.many").await.unwrap();
    let seen = tab.eval("window.__seen.many").await.unwrap();
    assert_eq!(seen[0]["name"], "results.csv");
    assert_eq!(seen[0]["type"], "text/csv");
    assert_eq!(seen[0]["text"], "mrn,value\nTEST-1,4.2\n");
    assert_eq!(seen[1]["name"], "scan.png");
    assert_eq!(seen[1]["type"], "application/pdf");
    assert_eq!(seen[1]["size"], 13);

    // a path and a payload together
    let dir = tmp("upload");
    std::fs::create_dir_all(&dir).unwrap();
    let on_disk = dir.join("notes.txt");
    std::fs::write(&on_disk, "from disk").unwrap();
    tab.set_input_files_from(
        "#many",
        &[
            InputFile::from(on_disk.clone()),
            InputFile::from(FilePayload::new("bytes.bin", "", vec![0u8, 1, 2, 255])),
        ],
    )
    .await
    .unwrap();
    tab.wait_for_function("window.__seen.many && window.__seen.many[0].name === 'notes.txt'")
        .await
        .unwrap();
    let seen = tab.eval("window.__seen.many").await.unwrap();
    assert_eq!(seen[0]["text"], "from disk");
    assert_eq!(seen[0]["type"], "text/plain");
    assert_eq!(seen[1]["head"], serde_json::json!([0, 1, 2, 255]));

    // one-file inputs refuse two
    let e = tab
        .set_input_file_payloads(
            "#one",
            &[
                FilePayload::new("a.txt", "text/plain", "a"),
                FilePayload::new("b.txt", "text/plain", "b"),
            ],
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("takes one file"), "{e}");

    // over the in-memory limit: through the tab's private folder
    // just over the in-memory limit (32 MB)
    let big_len = 32 * 1024 * 1024 + 10;
    let big = vec![7u8; big_len];
    tab.set_input_file_payloads("#one", &[FilePayload::new("big.dat", "", big)])
        .await
        .unwrap();
    tab.wait_for_function("window.__seen.one && window.__seen.one[0].name === 'big.dat'")
        .await
        .unwrap();
    let seen = tab.eval("window.__seen.one").await.unwrap();
    assert_eq!(seen[0]["size"].as_u64().unwrap() as usize, big_len);
    assert_eq!(seen[0]["head"], serde_json::json!([7, 7, 7, 7]));
    let _ = std::fs::remove_dir_all(&dir);
    driver.close().await.unwrap();
}

const NET: &str = r#"<!doctype html><title>net</title><script>
window.__done = (async () => {
  const out = {};
  out.ok = await fetch('/parity/api/ok?mrn=TEST-1').then(r => r.status).catch(e => 'failed');
  out.fail = await fetch('/parity/api/down').then(r => r.status).catch(e => 'failed');
  out.real = await fetch('/api/record?id=REC-0042').then(r => r.status).catch(e => 'failed');
  return out;
})();
</script>"#;

#[tokio::test]
async fn live_network_events() {
    let Some((driver, base)) = setup().await else {
        return;
    };
    let tab = driver.new_tab().await.unwrap();
    tab.route(
        Route::new("**/parity/api/ok*")
            .unwrap()
            .fulfill_json(200, &serde_json::json!({"ok": true})),
    )
    .await
    .unwrap();
    tab.route(Route::new("**/parity/api/down").unwrap().abort())
        .await
        .unwrap();

    let log: Arc<Mutex<Vec<String>>> = Arc::default();
    let l = log.clone();
    let _requests = tab
        .on_request(move |r| {
            l.lock()
                .unwrap()
                .push(format!("request {} {}", r.method, r.url))
        })
        .await
        .unwrap();
    let l = log.clone();
    let _responses = tab
        .on_response(move |r| {
            l.lock()
                .unwrap()
                .push(format!("response {} {}", r.status, r.url))
        })
        .await
        .unwrap();
    let l = log.clone();
    let finished = tab
        .on_request_finished(move |r| l.lock().unwrap().push(format!("requestfinished {}", r.url)))
        .await
        .unwrap();
    let l = log.clone();
    let _failed = tab
        .on_request_failed(move |r| {
            l.lock()
                .unwrap()
                .push(format!("requestfailed {} {}", r.url, r.error))
        })
        .await
        .unwrap();
    let mut stream = tab.network_events().await.unwrap();

    page(&tab, &base, "/parity/net", NET).await;
    let out = tab.eval("window.__done").await.unwrap();
    assert_eq!(
        out,
        serde_json::json!({"ok": 200, "fail": "failed", "real": 401})
    );

    let ok = format!("{base}/parity/api/ok?mrn=TEST-1");
    let down = format!("{base}/parity/api/down");
    let real = format!("{base}/api/record?id=REC-0042");
    wait_until("the last request to finish", || {
        log.lock()
            .unwrap()
            .iter()
            .any(|l| l == &format!("requestfinished {real}"))
    })
    .await;
    let log = log.lock().unwrap().clone();
    eprintln!("{}", log.join("\n"));
    let at = |s: &str| {
        log.iter()
            .position(|l| l == s)
            .unwrap_or_else(|| panic!("no `{s}` in {log:#?}"))
    };
    // in order for each request
    assert!(at(&format!("request GET {ok}")) < at(&format!("response 200 {ok}")));
    assert!(at(&format!("response 200 {ok}")) < at(&format!("requestfinished {ok}")));
    assert!(
        at(&format!("request GET {down}")) < at(&format!("requestfailed {down} net::ERR_FAILED"))
    );
    assert!(at(&format!("response 401 {real}")) < at(&format!("requestfinished {real}")));
    assert!(
        log.iter()
            .any(|l| l.starts_with("request GET") && l.ends_with("/parity/net"))
    );

    // the stream saw the same, and printing an event masks it
    let ev = stream
        .next_matching("response", "/parity/api/ok", Duration::from_secs(2))
        .await
        .expect("a response event on the stream");
    match &ev {
        NetworkEvent::Response(r) => {
            assert_eq!(r.status, 200);
            assert_eq!(
                r.headers.get("content-type").map(String::as_str),
                Some("application/json")
            );
            assert_eq!(r.method, "GET");
        }
        other => panic!("{other:?}"),
    }
    // response bodies are there once finished
    let body = tab.response_body(ev.request_id()).await.unwrap();
    assert_eq!(body.as_deref(), Some(r#"{"ok":true}"#));
    assert!(finished.remove());
    driver.close().await.unwrap();
}

#[tokio::test]
async fn har_record_then_replay() {
    let Some((driver, base)) = setup().await else {
        return;
    };
    let dir = tmp("har");
    let har = dir.join("record.har");
    const SHOW: &str = r#"<!doctype html><title>har</title><p id="out">...</p><script>
      fetch('/api/record?id=' + (new URLSearchParams(location.search).get('id') || 'REC-0042'))
        .then(r => r.text().then(t => document.getElementById('out').textContent = r.status + ' ' + t))
        .catch(e => document.getElementById('out').textContent = 'failed');
    </script>"#;

    // record from the real fixture server
    let tab = driver.new_tab().await.unwrap();
    tab.route(
        Route::new("**/parity/show*")
            .unwrap()
            .fulfill(200, "text/html", SHOW),
    )
    .await
    .unwrap();
    let rec = tab
        .route_from_har(
            &har,
            HarOptions::default().url("**/api/record*").update(true),
        )
        .await
        .unwrap();
    tab.goto(&format!("{base}/parity/show")).await.unwrap();
    expect(&tab, "#out")
        .to_contain_text("sign in first")
        .await
        .unwrap();
    wait_until("the exchange to be recorded", || rec.recorded() >= 1).await;
    assert_eq!(rec.save().await.unwrap().as_deref(), Some(har.as_path()));
    drop(rec);
    let text = std::fs::read_to_string(&har).unwrap();
    assert!(
        text.contains("/api/record?id=REC-0042") && text.contains("sign in first"),
        "{text}"
    );
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        v["log"]["entries"].as_array().unwrap().len(),
        1,
        "only the URL filter's requests are recorded"
    );
    assert!(
        !text.to_ascii_lowercase().contains("\"cookie\""),
        "no cookie header is recorded"
    );
    tab.close().await.unwrap();

    // replay: change the recording, so the answer can only have come from the file
    std::fs::write(&har, text.replace("sign in first", "served from the HAR")).unwrap();
    let tab = driver.new_tab().await.unwrap();
    tab.route(
        Route::new("**/parity/show*")
            .unwrap()
            .fulfill(200, "text/html", SHOW),
    )
    .await
    .unwrap();
    let replay = tab
        .route_from_har(
            &har,
            HarOptions::default()
                .url("**/api/record*")
                .not_found(NotFound::Abort),
        )
        .await
        .unwrap();
    tab.goto(&format!("{base}/parity/show")).await.unwrap();
    expect(&tab, "#out")
        .to_have_text(r#"401 {"error":"served from the HAR"}"#)
        .await
        .unwrap();
    assert_eq!(replay.served(), 1);
    // not in the file: aborted
    tab.goto(&format!("{base}/parity/show?id=REC-0043"))
        .await
        .unwrap();
    expect(&tab, "#out").to_have_text("failed").await.unwrap();
    assert_eq!(
        replay.misses(),
        vec![format!("GET {base}/api/record?id=REC-0043")]
    );
    let _ = std::fs::remove_dir_all(&dir);
    driver.close().await.unwrap();
}

const HUB: &str = r#"<!doctype html><title>hub</title><script>
window.__log = [];
const ws = new WebSocket('ws://' + location.host + '/hubs/ward?id=abc');
window.__facts = { isWs: ws instanceof WebSocket, state0: ws.readyState, url: ws.url };
ws.binaryType = 'arraybuffer';
ws.onopen = () => {
  window.__facts.state1 = ws.readyState;
  ws.send('{"protocol":"json","version":1}\u001e');
};
ws.onmessage = e => {
  if (typeof e.data !== 'string') { window.__binary = Array.from(new Uint8Array(e.data)); return; }
  for (const rec of e.data.split('\u001e').filter(Boolean)) {
    const m = JSON.parse(rec);
    window.__log.push(m);
    if (Object.keys(m).length === 0) {
      ws.send(JSON.stringify({ type: 1, invocationId: '0', target: 'GetBeds', arguments: ['Ward 4'] }) + '\u001e');
      ws.send(new Uint8Array([1, 2, 3]).buffer);
    }
    if (m.type === 3) window.__result = m.result;
    if (m.type === 1 && m.target === 'BedChanged') window.__pushed = m.arguments;
  }
};
ws.onclose = e => { window.__closed = { code: e.code, reason: e.reason, clean: e.wasClean }; };
window.__close = () => ws.close(1000, 'shift over');
</script>"#;

#[tokio::test]
async fn websocket_mock_with_signalr_json() {
    let Some((driver, base)) = setup().await else {
        return;
    };
    let tab = driver.new_tab().await.unwrap();
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    type Closed = Option<(Option<u16>, String)>;
    let closed: Arc<Mutex<Closed>> = Arc::default();
    let (s2, c2) = (seen.clone(), closed.clone());
    tab.route_web_socket("**/hubs/ward*", move |ws| {
        assert!(ws.url().contains("/hubs/ward"));
        let page = ws.clone();
        let s3 = s2.clone();
        ws.on_message(move |m| match m {
            WsMessage::Text(t) => {
                for v in signalr::messages(&t) {
                    s3.lock().unwrap().push(v.to_string());
                    if v.get("protocol").is_some() {
                        page.send(signalr::HANDSHAKE_OK);
                    } else if v["target"] == "GetBeds" {
                        // the reply and a push in one frame, as SignalR servers batch them
                        page.send(format!(
                            "{}{}",
                            signalr::completion(&v["invocationId"], serde_json::json!([12, 14])),
                            signalr::invocation("BedChanged", serde_json::json!([12, "occupied"]))
                        ));
                    }
                }
            }
            WsMessage::Binary(b) => {
                s3.lock().unwrap().push(format!("binary {b:?}"));
                page.send(b.into_iter().rev().collect::<Vec<u8>>());
            }
        });
        let c3 = c2.clone();
        ws.on_close(move |code, reason| *c3.lock().unwrap() = Some((code, reason)));
    })
    .await
    .unwrap();
    page(&tab, &base, "/parity/hub", HUB).await;

    tab.wait_for_function("window.__pushed && window.__binary")
        .await
        .unwrap();
    assert_eq!(
        tab.eval("window.__result").await.unwrap(),
        serde_json::json!([12, 14])
    );
    assert_eq!(
        tab.eval("window.__pushed").await.unwrap(),
        serde_json::json!([12, "occupied"])
    );
    assert_eq!(
        tab.eval("window.__binary").await.unwrap(),
        serde_json::json!([3, 2, 1])
    );
    let facts = tab.eval("window.__facts").await.unwrap();
    assert_eq!(facts["isWs"], true);
    assert_eq!(facts["state0"], 0);
    assert_eq!(facts["state1"], 1);
    assert!(
        facts["url"]
            .as_str()
            .unwrap()
            .starts_with("ws://127.0.0.1:")
    );
    let seen_now = seen.lock().unwrap().clone();
    assert_eq!(seen_now[0], r#"{"protocol":"json","version":1}"#);
    assert!(
        seen_now[1].contains(r#""target":"GetBeds""#),
        "{seen_now:?}"
    );
    assert_eq!(seen_now[2], "binary [1, 2, 3]");
    tab.eval("window.__close(); 0").await.unwrap();
    tab.wait_for_function("window.__closed").await.unwrap();
    assert_eq!(
        tab.eval("window.__closed").await.unwrap(),
        serde_json::json!({"code": 1000, "reason": "shift over", "clean": true})
    );
    wait_until("the route to see the close", || {
        closed.lock().unwrap().is_some()
    })
    .await;
    assert_eq!(
        *closed.lock().unwrap(),
        Some((Some(1000), "shift over".to_string()))
    );

    // a new document gets the interception again, and sockets no route matches are the
    // browser's own (this page comes from the fixture server: a document answered
    // by a route cannot open real WebSockets at all, routed or not; seen in Chromium 148, Chrome 159
    // and Edge 159)
    tab.goto(&format!("{base}/mouse")).await.unwrap();
    let host = base.trim_start_matches("http://");
    let plain = tab
        .eval(&format!(
            "new Promise(r => {{ const w = new WebSocket('ws://{host}/_blazor?id=plain'); \
             w.onopen = () => r('open ' + (w instanceof WebSocket)); w.onclose = e => r('close ' + e.code); }})"
        ))
        .await
        .unwrap();
    assert_eq!(plain, "open true");
    let mocked = tab
        .eval(&format!(
            "new Promise(r => {{ const w = new WebSocket('ws://{host}/hubs/ward'); \
             w.onopen = () => w.send('{{\"protocol\":\"json\",\"version\":1}}\\u001e'); \
             w.onmessage = e => r(e.data); }})"
        ))
        .await
        .unwrap();
    assert_eq!(mocked, signalr::HANDSHAKE_OK);
    driver.close().await.unwrap();
}

#[tokio::test]
async fn websocket_proxy_to_the_real_blazor_circuit() {
    let Some((driver, base)) = setup().await else {
        return;
    };
    let tab = driver.new_tab().await.unwrap();
    let from_page: Arc<Mutex<Vec<String>>> = Arc::default();
    let from_server: Arc<Mutex<Vec<String>>> = Arc::default();
    let (p2, s2) = (from_page.clone(), from_server.clone());
    tab.route_web_socket("**/_blazor*", move |ws| {
        let server = ws.connect_to_server();
        // watch both directions, forwarding each message
        let (srv, p3) = (server.clone(), p2.clone());
        ws.on_message(move |m| {
            p3.lock().unwrap().push(m.text().unwrap_or("").to_string());
            srv.send(m);
        });
        let (page, s3) = (ws.clone(), s2.clone());
        server.on_message(move |m| {
            s3.lock().unwrap().push(m.text().unwrap_or("").to_string());
            page.send(m);
        });
    })
    .await
    .unwrap();
    tab.goto(&format!("{base}/blazor?delay=0")).await.unwrap();
    wait_until("the circuit handshake through the proxy", || {
        from_server
            .lock()
            .unwrap()
            .iter()
            .any(|m| m == signalr::HANDSHAKE_OK)
    })
    .await;
    assert_eq!(
        from_page.lock().unwrap()[0],
        "{\"protocol\":\"json\",\"version\":1}\u{1e}"
    );
    // the page saw the server's answer: its search works only on a live circuit
    tab.fill("#record", "REC-0042").await.unwrap();
    tab.click("#go").await.unwrap();
    expect(&tab, "#result")
        .to_have_text("Not found")
        .await
        .unwrap();
    driver.close().await.unwrap();
}

const ANIMATED: &str = r#"<!doctype html><title>video</title>
<h1 id="n" style="font-size:80px">0</h1>
<script>let i = 0; setInterval(() => { document.getElementById('n').textContent = ++i; document.body.style.background = i % 2 ? '#fee' : '#eef'; }, 100);</script>"#;

#[tokio::test]
async fn video_of_a_run() {
    let Some((driver, base)) = setup().await else {
        return;
    };
    let dir = tmp("video");
    let tab = driver.new_tab().await.unwrap();
    page(&tab, &base, "/parity/video", ANIMATED).await;
    let mode = pneumatic::VideoMode::parse("retain-on-failure").unwrap();

    // a failed test keeps its video
    tab.start_video(pneumatic::VideoOptions::new(&dir, "failed test"))
        .await
        .unwrap();
    assert!(tab.is_recording_video());
    assert!(
        tab.start_video(pneumatic::VideoOptions::new(&dir, "again"))
            .await
            .is_err()
    );
    let started = Instant::now();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let path = tab
        .stop_video(mode.keep(false))
        .await
        .unwrap()
        .expect("a video file");
    let secs = started.elapsed().as_secs_f64();
    let info = pneumatic::video::inspect(&path).unwrap();
    eprintln!(
        "{} {info:?} over {secs:.2}s, {} bytes",
        path.display(),
        std::fs::metadata(&path).unwrap().len()
    );
    assert_eq!(path, dir.join("failed_test.avi"));
    assert_eq!(info.fps, 10);
    assert!(
        info.width > 0 && info.width <= 800 && info.height > 0 && info.height <= 800,
        "{info:?}"
    );
    // frame timing: about 10 frames per second of wall time
    let expected = secs * 10.0;
    assert!(
        (info.frames as f64) >= expected * 0.6 && (info.frames as f64) <= expected * 1.4 + 2.0,
        "{} frames for {secs:.2} s",
        info.frames
    );

    // a passing test's video is deleted
    tab.start_video(pneumatic::VideoOptions::new(&dir, "passed test"))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(tab.stop_video(mode.keep(true)).await.unwrap(), None);
    assert!(!dir.join("passed_test.avi").exists());
    assert_eq!(
        tab.stop_video(true).await.unwrap(),
        None,
        "nothing is recording"
    );

    // keep the file for a manual look when asked
    if std::env::var_os("PNEUMATIC_KEEP_VIDEO").is_none() {
        let _ = std::fs::remove_dir_all(&dir);
    }
    driver.close().await.unwrap();
}
