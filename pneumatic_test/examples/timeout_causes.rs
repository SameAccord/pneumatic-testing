//! Real-browser check of the timeout causes for whole tests and of the shared browser pool.
//!
//! Serves its own tiny page and runs tests that time out on purpose, with four workers sharing
//! one browser: a test whose time runs out while that browser is still starting, a click
//! behind an overlay while a request never comes back, a click behind a modal, a missing
//! element, a page that never finishes loading, and a test stuck in its own code. It checks
//! the runner names each cause and saves `timeout.json`. Exits 0 when every cause is right.
//!
//! ```text
//! cargo run -p pneumatic-runner --example timeout_causes -- --browser msedge
//! ```

use std::time::Duration;

use anyhow::Result;
use pneumatic_test::pneumatic::report::Outcome;
use pneumatic_test::{Config, Runner, Test, TestContext};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const PAGE: &str = r#"<!doctype html><html><head><title>timeouts</title></head><body>
<button id="save">Save</button>
<div id="overlay" style="position:fixed;inset:0;background:rgba(0,0,0,.3)">Loading...</div>
<script>
  if (location.search.includes('slow')) fetch('/api/hang');
  if (location.search.includes('ok')) document.getElementById('overlay').remove();
</script>
</body></html>"#;

/// `/api/hang` and `/never` never answer; everything else gets the page. One task per
/// connection, so a browser's idle pre-opened connection cannot hold up the others.
async fn serve(listener: TcpListener) {
    loop {
        let Ok((mut sock, _)) = listener.accept().await else {
            return;
        };
        tokio::spawn(async move {
            let mut buf = vec![0u8; 4096];
            let n = sock.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            if req.starts_with("GET /api/hang") || req.starts_with("GET /never") {
                // keep it open, never answer
                tokio::time::sleep(Duration::from_secs(3600)).await;
                return;
            }
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{PAGE}",
                PAGE.len()
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        });
    }
}

// The runner's 15 s test timeout fires before the actions' own 30 s timeout, so each of these
// is diagnosed by the runner while the action is still waiting.
async fn browser_still_starting(t: TestContext) -> Result<()> {
    t.goto("/?ok").await?;
    Ok(())
}
async fn waits_on_the_server(t: TestContext) -> Result<()> {
    let page = t.goto("/?slow").await?;
    page.click("#save").await?;
    Ok(())
}
async fn covered_by_a_modal(t: TestContext) -> Result<()> {
    let page = t.goto("/").await?;
    page.click("#save").await?;
    Ok(())
}
async fn missing_element(t: TestContext) -> Result<()> {
    let page = t.goto("/?ok").await?;
    page.click("#does-not-exist").await?;
    Ok(())
}
async fn page_never_loads(t: TestContext) -> Result<()> {
    t.goto("/never").await?;
    Ok(())
}
async fn stuck_in_test_code(t: TestContext) -> Result<()> {
    t.goto("/?ok").await?;
    tokio::time::sleep(Duration::from_secs(120)).await;
    Ok(())
}
async fn passes(t: TestContext) -> Result<()> {
    let page = t.goto("/?ok").await?;
    page.click("#save").await?;
    Ok(())
}

fn main() {
    let rt = tokio::runtime::Runtime::new().expect("runtime");
    let code = rt.block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let base = format!("http://{}", listener.local_addr().expect("addr"));
        tokio::spawn(serve(listener));
        let out =
            std::env::temp_dir().join(format!("pneumatic_timeout_causes_{}", std::process::id()));

        let mut args: Vec<String> = std::env::args().skip(1).collect();
        args.extend(
            [
                "--base-url",
                &base,
                "--workers",
                "4",
                "--browsers",
                "1",
                "--memory-aware",
                "off",
                "--timeout",
                "15",
                "--output",
                &out.to_string_lossy(),
                "--history",
                "none",
                "--html",
                "none",
                "--trace",
                "off",
                "--screenshot",
                "off",
            ]
            .iter()
            .map(|s| s.to_string()),
        );
        let cfg = Config::parse(&args).expect("options");
        let tests = vec![
            // first in the queue, with less time than a browser takes to start
            Test::new("browser_still_starting", |t| {
                Box::pin(browser_still_starting(t))
            })
            .timeout(Duration::from_millis(150)),
            Test::new("waits_on_the_server", |t| Box::pin(waits_on_the_server(t))),
            Test::new("covered_by_a_modal", |t| Box::pin(covered_by_a_modal(t))),
            Test::new("missing_element", |t| Box::pin(missing_element(t))),
            Test::new("page_never_loads", |t| Box::pin(page_never_loads(t))),
            Test::new("stuck_in_test_code", |t| Box::pin(stuck_in_test_code(t))),
            Test::new("passes", |t| Box::pin(passes(t))),
        ];
        let summary = match Runner::new(tests).run(cfg).await {
            Ok(s) => s,
            Err(e) => {
                eprintln!("run failed: {e:#}");
                return 2;
            }
        };
        // (test, cause it must name first, cause it must also name). A busy or short machine
        // (`high_cpu`, `low_memory`) is listed before the page's own causes when it happens, so
        // the order is checked without them.
        let machine = ["high_cpu", "low_memory"];
        let want = [
            ("browser_still_starting", "browser_startup", None),
            (
                "waits_on_the_server",
                "requests_in_flight",
                Some("element_covered"),
            ),
            ("covered_by_a_modal", "element_covered", None),
            ("missing_element", "element_missing", None),
            (
                "page_never_loads",
                "requests_in_flight",
                Some("slow_navigation"),
            ),
            ("stuck_in_test_code", "test_code", None),
        ];
        let mut bad = 0;
        for (name, first, also) in want {
            let r = summary.run.results.iter().find(|r| r.name == name);
            let kinds = r
                .and_then(|r| r.cause.as_ref())
                .map(|d| d.kinds())
                .unwrap_or_else(|| "(none)".into());
            let own: Vec<&str> = kinds.split(',').filter(|k| !machine.contains(k)).collect();
            let saved = std::fs::read_to_string(out.join(name).join("timeout.json"))
                .ok()
                .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
                .is_some_and(|v| v["summary"].as_str().is_some() && v["test"] == name);
            let ok = own.first() == Some(&first) && also.is_none_or(|a| own.contains(&a)) && saved;
            println!(
                "{} {name}: expected {first}{}, got {kinds}{}",
                if ok { "ok  " } else { "FAIL" },
                also.map(|a| format!(" then {a}")).unwrap_or_default(),
                if saved {
                    ""
                } else {
                    " (timeout.json missing or different)"
                }
            );
            if !ok {
                bad += 1;
                if let Some(r) = r {
                    println!("{}", r.details);
                }
            }
        }
        let passed = summary
            .run
            .results
            .iter()
            .any(|r| r.name == "passes" && r.outcome == Outcome::Passed);
        let browsers = summary
            .run
            .properties
            .iter()
            .find(|(k, _)| k == "browsers")
            .map(|(_, v)| v.as_str());
        for (ok, what) in [
            (passed, "passing test passes".to_string()),
            (
                browsers == Some("1"),
                format!("four workers shared one browser (browsers = {browsers:?})"),
            ),
        ] {
            println!("{} {what}", if ok { "ok  " } else { "FAIL" });
            if !ok {
                bad += 1;
            }
        }
        let _ = std::fs::remove_dir_all(&out);
        i32::from(bad > 0)
    });
    std::process::exit(code);
}
