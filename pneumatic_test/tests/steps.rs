//! Runs the runner on tests that use the command, file, SQL and mail steps (no browser, no
//! SQL Server, no mail catcher), and checks that what they change is put back: after a pass,
//! a failure, a timeout, and a run that died before it could.

use std::path::{Path, PathBuf};
use std::time::Duration;

use pneumatic_test::pneumatic::report::Outcome;
use pneumatic_test::steps::{Action, Cmd, MailQuery, OutgoingMail};
use pneumatic_test::{Config, Runner, Test, TestContext, TestFuture};

fn work() -> PathBuf {
    std::env::temp_dir().join(format!("pneumatic_steps_selftest_{}", std::process::id()))
}
fn target() -> PathBuf {
    work().join("app/appsettings.json")
}
fn marker() -> PathBuf {
    work().join("teardown-ran.txt")
}
const ORIGINAL: &str = "{\n  \"AutoLogoffMinutes\": 15,\n  \"Mode\": \"live\"\n}\n";

fn edits_and_passes(t: TestContext) -> TestFuture {
    Box::pin(async move {
        let f = target();
        let n = t
            .files()
            .replace(&f, "\"AutoLogoffMinutes\": 15", "\"AutoLogoffMinutes\": 1")?;
        anyhow::ensure!(n == 1, "one replacement");
        t.files()
            .write(work().join("app/new/import.csv"), "MRN\nT0001\n")?;
        t.files()
            .expect(&f)
            .to_contain("\"AutoLogoffMinutes\": 1,")?;
        let out = t.run_ok(Cmd::shell("echo pneumatic-step")).await?;
        out.expect_stdout_contains("pneumatic-step")?;
        Ok(())
    })
}

fn edits_and_fails(t: TestContext) -> TestFuture {
    Box::pin(async move {
        t.files().replace(target(), "live", "test")?;
        t.defer("write the marker", || async {
            std::fs::write(marker(), "ran")?;
            Ok(())
        });
        anyhow::bail!("the page showed the wrong thing")
    })
}

fn teardown_fails(t: TestContext) -> TestFuture {
    Box::pin(async move {
        t.defer("an undo that breaks", || async {
            anyhow::bail!("could not reach the service")
        });
        Ok(())
    })
}

fn edits_and_hangs(t: TestContext) -> TestFuture {
    Box::pin(async move {
        t.files().append(target(), "// hung\n")?;
        tokio::time::sleep(Duration::from_secs(60)).await;
        Ok(())
    })
}

fn command_checks(t: TestContext) -> TestFuture {
    Box::pin(async move {
        let out = t.run(Cmd::shell("exit 4")).await?;
        out.expect_exit(4)?;
        anyhow::ensure!(out.expect_success().is_err(), "exit 4 is not a success");
        let err = t
            .run_ok(Cmd::shell("exit 2"))
            .await
            .expect_err("run_ok fails on a non-zero exit");
        anyhow::ensure!(format!("{err:#}").contains("exited 2"), "{err:#}");
        Ok(())
    })
}

fn actions(t: TestContext) -> TestFuture {
    Box::pin(async move {
        let path = work().join("data/flags.ini");
        let json = serde_json::json!([
            {"do": "write_file", "path": path, "content": "Feature=off\n"},
            {"do": "replace_in_file", "path": path, "find": "Feature=(\\w+)", "with": "Feature=on", "regex": true},
            {"do": "append_file", "path": path, "text": "Extra=1\n"},
            {"do": "expect_file", "path": path, "contains": ["Feature=on", "Extra=1"], "not_contains": ["off"]},
            {"do": "run", "cmd": {"program": if cfg!(windows) { "cmd" } else { "sh" },
                                  "args": if cfg!(windows) { vec!["/C", "echo ok"] } else { vec!["-c", "echo ok"] }},
             "stdout_contains": ["ok"]},
            {"do": "run", "cmd": {"program": if cfg!(windows) { "cmd" } else { "sh" },
                                  "args": if cfg!(windows) { vec!["/C", "exit 3"] } else { vec!["-c", "exit 3"] }},
             "expect_exit": 3}
        ]);
        let list = Action::list_from_json(&json.to_string())?;
        anyhow::ensure!(list.len() == 6, "six actions");
        anyhow::ensure!(list[0].changes_something() && !list[3].changes_something());
        for a in &list {
            t.perform(a).await?;
        }
        // a bad step names what went wrong
        let bad = Action::list_from_json(r#"[{"do": "launch_rockets"}]"#).unwrap_err();
        anyhow::ensure!(format!("{bad}").contains("launch_rockets"), "{bad}");
        Ok(())
    })
}

/// Writes are allowed but the setup fails (nothing listens on that port): whatever part of it
/// had run must still be undone.
#[cfg(feature = "mssql")]
fn sql_setup_fails(t: TestContext) -> TestFuture {
    Box::pin(async move {
        t.sql_setup("UPDATE dbo.T SET A = 1", "UPDATE dbo.T SET A = 0")
            .await
            .map(|_| ())
    })
}

fn sql_writes_refused(t: TestContext) -> TestFuture {
    Box::pin(async move {
        // a connection string that would never connect: the refusal must come first
        // SAFETY of set_var: this test target sets it before anything reads it
        unsafe {
            std::env::set_var(
                "PNEUMATIC_STEPS_SELFTEST_SQL",
                "Server=tcp:127.0.0.1,9;Database=Nope;User Id=x;Password=y",
            )
        };
        let err = t
            .sql_setup("UPDATE dbo.T SET A = 1", "UPDATE dbo.T SET A = 0")
            .await
            .expect_err("writes are off by default");
        let msg = format!("{err:#}");
        anyhow::ensure!(
            msg.contains("SQL writes are off") || msg.contains("`mssql` feature"),
            "{msg}"
        );
        let err = t
            .sql_query("DELETE FROM dbo.T", &[])
            .await
            .expect_err("a query must be a SELECT");
        let msg = format!("{err:#}");
        anyhow::ensure!(
            msg.contains("only SELECT") || msg.contains("`mssql` feature"),
            "{msg}"
        );
        Ok(())
    })
}

fn mail_safety(t: TestContext) -> TestFuture {
    Box::pin(async move {
        let err = t
            .send_mail(OutgoingMail::new(
                "qa@example.test",
                "someone@example.test",
                "hi",
                "text",
            ))
            .await
            .expect_err("no SMTP server and a remote host refused");
        let msg = format!("{err:#}");
        anyhow::ensure!(msg.contains("smtp-allow-remote"), "{msg}");
        let err = t
            .wait_for_mail(MailQuery::to("qa@example.test"), Duration::from_millis(50))
            .await
            .expect_err("nothing listens there");
        anyhow::ensure!(format!("{err:#}").contains("mail catcher at"), "{err:#}");
        Ok(())
    })
}

fn tests() -> Vec<Test> {
    vec![
        Test::new("edits_and_passes", edits_and_passes),
        Test::new("edits_and_fails", edits_and_fails),
        Test::new("teardown_fails", teardown_fails),
        Test::new("command_checks", command_checks),
        Test::new("actions", actions),
        Test::new("sql_writes_refused", sql_writes_refused),
        Test::new("mail_safety", mail_safety),
    ]
}

fn check(ok: bool, what: &str, failures: &mut Vec<String>) {
    println!("{} {what}", if ok { "ok  " } else { "FAIL" });
    if !ok {
        failures.push(what.to_string());
    }
}

fn args(extra: &str) -> Vec<String> {
    format!(
        "--workers 1 --quiet --output {0}/results --test-data {0}/ledger.jsonl \
         --file-backups {0}/backups --sql-env PNEUMATIC_STEPS_SELFTEST_SQL \
         --smtp mail.example.com:25 --mail-url http://127.0.0.1:9 {extra}",
        work().display()
    )
    .split_whitespace()
    .map(String::from)
    .collect()
}

fn read(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap_or_else(|_| "<missing>".into())
}

fn main() {
    let _ = std::fs::remove_dir_all(work());
    std::fs::create_dir_all(target().parent().unwrap()).unwrap();
    std::fs::write(target(), ORIGINAL).unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut failures = Vec::new();

    // a run that died with the file changed: its backup is restored at the next start
    let dead = work().join("backups/r-dead-test-0");
    std::fs::create_dir_all(&dead).unwrap();
    std::fs::write(dead.join("001-appsettings.json"), ORIGINAL).unwrap();
    std::fs::write(
        dead.join("manifest.json"),
        serde_json::json!({
            "pid": 4_294_967_000u32,
            "entries": [{"path": target(), "backup": dead.join("001-appsettings.json")}],
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(target(), "half-changed by a run that died").unwrap();

    let summary = rt
        .block_on(Runner::new(tests()).run(Config::parse(&args("")).unwrap()))
        .unwrap();
    let get = |n: &str| summary.run.results.iter().find(|r| r.name == n).unwrap();

    check(
        !dead.exists(),
        "a dead run's backups are used and removed",
        &mut failures,
    );
    check(
        get("edits_and_passes").outcome == Outcome::Passed,
        "file edit, new file and command pass",
        &mut failures,
    );
    check(
        read(&target()) == ORIGINAL,
        "edited file put back",
        &mut failures,
    );
    check(
        !work().join("app/new").exists(),
        "new file and its new folder removed",
        &mut failures,
    );
    let steps: Vec<&str> = get("edits_and_passes")
        .steps
        .iter()
        .map(|s| s.title.as_str())
        .collect();
    check(
        steps.iter().any(|s| s.starts_with("edit "))
            && steps.iter().any(|s| s.starts_with("run `"))
            && steps.contains(&"undo: put changed files back"),
        "steps in the report",
        &mut failures,
    );
    check(
        get("edits_and_fails").outcome == Outcome::Failed
            && get("edits_and_fails").message.contains("wrong thing"),
        "a failing test keeps its own message",
        &mut failures,
    );
    check(
        read(&marker()) == "ran",
        "defer runs after a failure",
        &mut failures,
    );
    let tf = get("teardown_fails");
    check(
        tf.outcome == Outcome::Failed
            && tf.message.contains("teardown")
            && tf.message.contains("could not reach the service"),
        "a failed undo fails a passing test",
        &mut failures,
    );
    check(
        get("command_checks").outcome == Outcome::Passed,
        "exit codes checked",
        &mut failures,
    );
    if get("command_checks").outcome != Outcome::Passed {
        println!("     {}", get("command_checks").message);
    }
    check(
        get("actions").outcome == Outcome::Passed,
        "steps as data run",
        &mut failures,
    );
    if get("actions").outcome != Outcome::Passed {
        println!("     {}", get("actions").message);
    }
    check(
        !work().join("data").exists(),
        "files written by data steps removed",
        &mut failures,
    );
    let sw = get("sql_writes_refused");
    check(
        sw.outcome == Outcome::Passed && !sw.steps.iter().any(|s| s.title.contains("SQL teardown")),
        "SQL writes refused, no teardown left behind",
        &mut failures,
    );
    if sw.outcome != Outcome::Passed {
        println!("     {}", sw.message);
    }
    check(
        get("mail_safety").outcome == Outcome::Passed,
        "remote SMTP refused, unreachable catcher named",
        &mut failures,
    );
    if get("mail_safety").outcome != Outcome::Passed {
        println!("     {}", get("mail_safety").message);
    }
    check(
        !work()
            .join("backups")
            .read_dir()
            .map(|mut d| d.next().is_some())
            .unwrap_or(false),
        "no backups left after the run",
        &mut failures,
    );

    #[cfg(feature = "mssql")]
    {
        let s = rt
            .block_on(
                Runner::new(vec![Test::new("sql_setup_fails", sql_setup_fails)])
                    .run(Config::parse(&args("--sql-allow-writes")).unwrap()),
            )
            .unwrap();
        let r = &s.run.results[0];
        check(
            r.outcome == Outcome::Failed
                && r.steps.iter().any(|s| s.title.contains("SQL teardown")),
            "a setup that fails halfway is still undone",
            &mut failures,
        );
    }

    // a test that times out still gets its files back
    let hang = rt
        .block_on(
            Runner::new(vec![Test::new("edits_and_hangs", edits_and_hangs)])
                .run(Config::parse(&args("--timeout 1")).unwrap()),
        )
        .unwrap();
    check(
        hang.run.results[0].outcome != Outcome::Passed,
        "the hanging test times out",
        &mut failures,
    );
    check(
        read(&target()) == ORIGINAL,
        "file put back after a timeout",
        &mut failures,
    );

    let _ = std::fs::remove_dir_all(work());
    if failures.is_empty() {
        println!("\nall step checks passed");
    } else {
        eprintln!("\n{} check(s) failed: {failures:?}", failures.len());
        std::process::exit(1);
    }
}
