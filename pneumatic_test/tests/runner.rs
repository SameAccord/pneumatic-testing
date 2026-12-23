//! Runs the runner itself on tests that never open a browser, and checks what it reports:
//! pass, fail, panic, timeout, flaky-on-retry, skip, hooks, filters, the report files, the
//! timeout report and the test history.

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use pneumatic_test::pneumatic::report::Outcome;
use pneumatic_test::{Config, Runner, Test, TestContext, TestFuture};

static FLAKY_RUNS: AtomicU32 = AtomicU32::new(0);
static BEFORE: AtomicU32 = AtomicU32::new(0);

async fn passes(t: TestContext) -> anyhow::Result<()> {
    t.annotate("hello from the test");
    anyhow::ensure!(
        t.get::<u32>().map(|v| *v) == Some(7),
        "before_each value missing"
    );
    Ok(())
}
async fn fails(_t: TestContext) -> anyhow::Result<()> {
    anyhow::bail!("expected 1, got 2")
}
async fn panics(_t: TestContext) -> anyhow::Result<()> {
    panic!("index out of range")
}
async fn hangs(_t: TestContext) -> anyhow::Result<()> {
    tokio::time::sleep(Duration::from_secs(60)).await;
    Ok(())
}
async fn flaky(_t: TestContext) -> anyhow::Result<()> {
    if FLAKY_RUNS.fetch_add(1, Ordering::SeqCst) == 0 {
        anyhow::bail!("first run fails");
    }
    Ok(())
}

fn before(t: TestContext) -> TestFuture {
    Box::pin(async move {
        BEFORE.fetch_add(1, Ordering::SeqCst);
        t.set(7u32);
        Ok(())
    })
}

fn tests() -> Vec<Test> {
    vec![
        Test::new("passes", |t| Box::pin(passes(t))).tag("smoke"),
        Test::new("fails", |t| Box::pin(fails(t))).retries(0),
        Test::new("panics", |t| Box::pin(panics(t))).retries(0),
        Test::new("hangs", |t| Box::pin(hangs(t)))
            .timeout(Duration::from_millis(200))
            .retries(0),
        Test::new("flaky", |t| Box::pin(flaky(t))),
        Test::new("skipped", |t| Box::pin(passes(t))).skip("not ready"),
    ]
}

fn check(ok: bool, what: &str, failures: &mut Vec<String>) {
    println!("{} {what}", if ok { "ok  " } else { "FAIL" });
    if !ok {
        failures.push(what.to_string());
    }
}

fn main() {
    let out = std::env::temp_dir().join(format!("pneumatic_test_selftest_{}", std::process::id()));
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut failures = Vec::new();

    let args: Vec<String> = format!(
        "--workers 3 --retries 1 --quiet --output {0} --junit {0}/junit.xml --json {0}/results.json \
         --history {0}/history.json --browsers 1",
        out.display()
    )
    .split_whitespace()
    .map(String::from)
    .collect();
    let cfg = Config::parse(&args).unwrap();
    let summary = rt
        .block_on(Runner::new(tests()).before_each(before).run(cfg))
        .unwrap();
    let get = |n: &str| summary.run.results.iter().find(|r| r.name == n).unwrap();
    check(
        get("passes").outcome == Outcome::Passed,
        "passing test passes",
        &mut failures,
    );
    check(
        get("passes")
            .notes
            .iter()
            .any(|n| n == "hello from the test"),
        "annotation kept",
        &mut failures,
    );
    check(
        get("fails").outcome == Outcome::Failed && get("fails").message.contains("expected 1"),
        "Err fails the test with its message",
        &mut failures,
    );
    check(
        get("panics").outcome == Outcome::Failed
            && get("panics").message.contains("index out of range"),
        "panic is caught and reported",
        &mut failures,
    );
    check(
        get("hangs").outcome == Outcome::Failed && get("hangs").message.contains("timed out"),
        "timeout fails the test",
        &mut failures,
    );
    check(
        get("flaky").outcome == Outcome::Passed && get("flaky").attempts == 2,
        "pass on retry is flaky",
        &mut failures,
    );
    check(
        get("skipped").outcome == Outcome::Skipped,
        "skip is reported",
        &mut failures,
    );
    check(
        summary.flaky == 1 && summary.failed == 3,
        "counts",
        &mut failures,
    );
    check(
        summary.exit_code() == 1,
        "exit code 1 on failure",
        &mut failures,
    );
    check(
        BEFORE.load(Ordering::SeqCst) == 6,
        "before_each ran per attempt",
        &mut failures,
    );
    let order: Vec<&str> = summary
        .run
        .results
        .iter()
        .map(|r| r.name.as_str())
        .collect();
    check(
        order == ["passes", "fails", "panics", "hangs", "flaky", "skipped"],
        "results keep declared order",
        &mut failures,
    );
    let junit = std::fs::read_to_string(out.join("junit.xml")).unwrap_or_default();
    check(
        junit.contains("tests=\"6\"") && junit.contains("failures=\"3\""),
        "JUnit written",
        &mut failures,
    );
    check(
        out.join("report.html").exists(),
        "HTML written",
        &mut failures,
    );
    check(
        out.join("results.json").exists(),
        "JSON written",
        &mut failures,
    );

    // a test stuck in its own code (no page, no browser action) is blamed on the test code
    check(
        get("hangs").message.contains("in the test's own code"),
        "timeout cause: test code",
        &mut failures,
    );
    let report: serde_json::Value = std::fs::read_to_string(out.join("hangs").join("timeout.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    check(
        report["cause"] == "test_code" && report["test"] == "hangs",
        "timeout.json written",
        &mut failures,
    );
    let history: serde_json::Value = std::fs::read_to_string(out.join("history.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let runs = |n: &str| history["tests"][n].as_array().cloned().unwrap_or_default();
    check(
        runs("passes").len() == 1
            && runs("flaky")[0]["outcome"] == "flaky"
            && runs("hangs")[0]["cause"] == "test_code"
            && runs("skipped")[0]["outcome"] == "skipped",
        "history recorded",
        &mut failures,
    );
    check(
        out.join("flaky.md").exists(),
        "flaky.md written",
        &mut failures,
    );
    // two more runs of the same tests: the always-failing ones become broken
    for _ in 0..2 {
        let cfg = Config::parse(&args).unwrap();
        rt.block_on(Runner::new(tests()).before_each(before).run(cfg))
            .unwrap();
    }
    let md = std::fs::read_to_string(out.join("flaky.md")).unwrap_or_default();
    check(
        md.contains("`fails` | broken") && md.contains("`hangs` | broken"),
        "history marks broken tests",
        &mut failures,
    );

    // filters and max-failures
    let cfg = Config::parse(&["--tag".into(), "smoke".into(), "--quiet".into()]).unwrap();
    let s = rt
        .block_on(Runner::new(tests()).before_each(before).run(Config {
            html: None,
            history: None,
            ..cfg
        }))
        .unwrap();
    check(
        s.run.results.len() == 1 && s.exit_code() == 0,
        "--tag filters",
        &mut failures,
    );
    let cfg = Config::parse(&[
        "--workers".into(),
        "1".into(),
        "-x".into(),
        "--quiet".into(),
    ])
    .unwrap();
    let s = rt
        .block_on(Runner::new(tests()).before_each(before).run(Config {
            html: None,
            history: None,
            retries: 0,
            ..cfg
        }))
        .unwrap();
    check(
        s.interrupted && s.run.results.len() == 2,
        "-x stops after the first failure",
        &mut failures,
    );

    let _ = std::fs::remove_dir_all(&out);
    if failures.is_empty() {
        println!("runner self-test: all checks passed");
    } else {
        eprintln!("runner self-test failed: {failures:?}");
        std::process::exit(1);
    }
}
