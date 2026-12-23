//! Real-browser check that a run survives a crashed tab and a killed browser.
//!
//! One worker and one browser run four tests in order: one crashes its tab's renderer, the next
//! must pass in the same browser; one kills the browser's process, the next must pass in a
//! browser the pool relaunched. The two that break things must fail within seconds (not their
//! 30 s action timeout) and be reported as `tab_crashed` and `browser_gone`. Exits 0 when all
//! of that holds.
//!
//! ```text
//! cargo run -p pneumatic-runner --example crash_recovery -- --browser msedge
//! ```

use std::time::Duration;

use anyhow::Result;
use pneumatic_test::pneumatic::chromiumoxide::cdp::browser_protocol::page::CrashParams;
use pneumatic_test::pneumatic::report::Outcome;
use pneumatic_test::{Config, Runner, Test, TestContext};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const PAGE: &str = r#"<!doctype html><html><head><title>crashes</title></head><body>
<button id="save" onclick="this.textContent='Saved'">Save</button>
</body></html>"#;

async fn serve(listener: TcpListener) {
    loop {
        let Ok((mut sock, _)) = listener.accept().await else {
            return;
        };
        tokio::spawn(async move {
            let mut buf = vec![0u8; 4096];
            let _ = sock.read(&mut buf).await;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{PAGE}",
                PAGE.len()
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        });
    }
}

/// Wait for something that never comes, while `breaker` breaks things after a moment.
async fn wait_while(
    t: &TestContext,
    breaker: impl Future<Output = ()> + Send + 'static,
) -> Result<()> {
    let page = t.goto("/").await?;
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(500)).await;
        breaker.await;
    });
    page.click("#never-there").await?;
    Ok(())
}

async fn renderer_crashes(t: TestContext) -> Result<()> {
    let page = t.page().await?;
    let raw = page.page().clone();
    wait_while(&t, async move {
        let _ =
            tokio::time::timeout(Duration::from_secs(5), raw.execute(CrashParams::default())).await;
    })
    .await
}

async fn browser_is_killed(t: TestContext) -> Result<()> {
    let pid = t
        .driver()
        .await?
        .chrome_pid()
        .ok_or_else(|| anyhow::anyhow!("no browser process id"))?;
    wait_while(&t, async move { kill_process(pid) }).await
}

async fn passes(t: TestContext) -> Result<()> {
    let page = t.goto("/").await?;
    page.click("#save").await?;
    pneumatic_test::expect(&page, "#save")
        .to_have_text("Saved")
        .await?;
    Ok(())
}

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

fn main() {
    let rt = tokio::runtime::Runtime::new().expect("runtime");
    let code = rt.block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let base = format!("http://{}", listener.local_addr().expect("addr"));
        tokio::spawn(serve(listener));
        let out =
            std::env::temp_dir().join(format!("pneumatic_crash_recovery_{}", std::process::id()));

        let mut args: Vec<String> = std::env::args().skip(1).collect();
        args.extend(
            [
                "--base-url",
                &base,
                "--workers",
                "1",
                "--browsers",
                "1",
                "--retries",
                "0",
                "--memory-aware",
                "off",
                "--timeout",
                "60",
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
            Test::new("renderer_crashes", |t| Box::pin(renderer_crashes(t))),
            Test::new("after_the_crash", |t| Box::pin(passes(t))),
            Test::new("browser_is_killed", |t| Box::pin(browser_is_killed(t))),
            Test::new("after_the_kill", |t| Box::pin(passes(t))),
        ];
        let summary = match Runner::new(tests).run(cfg).await {
            Ok(s) => s,
            Err(e) => {
                eprintln!("run failed: {e:#}");
                return 2;
            }
        };
        let get = |n: &str| summary.run.results.iter().find(|r| r.name == n);
        let failed_fast = |n: &str, kind: &str| {
            get(n).is_some_and(|r| {
                r.outcome == Outcome::Failed
                    && r.duration_s < 15.0
                    && r.notes.iter().any(|note| note.starts_with(kind))
            })
        };
        let passed = |n: &str| get(n).is_some_and(|r| r.outcome == Outcome::Passed);
        let events: Vec<&str> = summary
            .run
            .properties
            .iter()
            .filter(|(k, _)| k == "browser_event")
            .map(|(_, v)| v.as_str())
            .collect();
        let relaunched = events.iter().any(|e| e.contains("stopped running"));
        let mut bad = 0;
        for (ok, what) in [
            (
                failed_fast("renderer_crashes", "tab_crashed"),
                "a crashed renderer fails the test at once, as tab_crashed",
            ),
            (
                passed("after_the_crash"),
                "the same browser runs the next test",
            ),
            (
                failed_fast("browser_is_killed", "browser_gone"),
                "a killed browser fails the test at once, as browser_gone",
            ),
            (passed("after_the_kill"), "the next test passes"),
            (relaunched, "the pool relaunched the dead browser"),
        ] {
            println!("{} {what}", if ok { "ok  " } else { "FAIL" });
            if !ok {
                bad += 1;
            }
        }
        if bad > 0 {
            for r in &summary.run.results {
                println!(
                    "  {} {:?} {:.1}s {}\n    notes: {:?}",
                    r.name, r.outcome, r.duration_s, r.message, r.notes
                );
            }
            println!("  browser events: {events:?}");
        }
        let _ = std::fs::remove_dir_all(&out);
        i32::from(bad > 0)
    });
    std::process::exit(code);
}
