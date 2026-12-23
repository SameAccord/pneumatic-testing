//! Database checks against a real SQL Server (feature `mssql`).
//!
//! Runs only when `PNEUMATIC_MSSQL_TEST` holds a connection string for a throwaway test server
//! with rights to create a database, for example the container the `sqlserver` CI job starts:
//!
//! ```text
//! docker run -e ACCEPT_EULA=Y -e MSSQL_SA_PASSWORD=Pneumatic-Test-Only-1 -p 1433:1433 -d mcr.microsoft.com/mssql/server:2022-latest
//! PNEUMATIC_MSSQL_TEST="Server=tcp:127.0.0.1,1433;User Id=sa;Password=Pneumatic-Test-Only-1;TrustServerCertificate=true" \
//!     cargo test --features mssql --test db_checks -- --nocapture
//! ```
//!
//! It (re)creates the `PneumaticTest` database from `tests/fixtures/db/setup.sql`, then runs
//! `clean.json` (every check must pass) and `issues.json` (every check must fail or error in
//! the way listed below). Never point it at a real server: the setup drops and creates objects.
#![cfg(feature = "mssql")]

use std::path::PathBuf;
use std::time::{Duration, Instant};

use pneumatic::dbcheck::{self, DbChecks, Status};
use pneumatic::sql::Sql;

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/db")
        .join(name)
}

async fn connect_with_retry(conn: &str) -> Sql {
    let start = Instant::now();
    loop {
        match Sql::connect(conn).await {
            Ok(db) => return db,
            Err(e) if start.elapsed() < Duration::from_secs(120) => {
                eprintln!("waiting for SQL Server: {e:#}");
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
            Err(e) => panic!("could not connect to the test SQL Server: {e:#}"),
        }
    }
}

async fn setup(base: &str) -> String {
    let mut db = connect_with_retry(base).await;
    let script = std::fs::read_to_string(fixture("setup.sql")).unwrap();
    let mut batch = String::new();
    let mut batches = Vec::new();
    for line in script.lines() {
        if line.trim().eq_ignore_ascii_case("GO") {
            batches.push(std::mem::take(&mut batch));
        } else {
            batch.push_str(line);
            batch.push('\n');
        }
    }
    batches.push(batch);
    for b in batches.iter().filter(|b| !b.trim().is_empty()) {
        let run = async {
            db.client()
                .simple_query(b.as_str())
                .await?
                .into_results()
                .await
        };
        run.await
            .unwrap_or_else(|e| panic!("setup batch failed: {e}\n{b}"));
    }
    format!("{};Database=PneumaticTest", base.trim_end_matches(';'))
}

async fn audit_rows(conn: &str) -> String {
    let mut db = Sql::connect(conn).await.unwrap();
    db.scalar_string("SELECT COUNT(*) FROM dbo.AuditLog", &[])
        .await
        .unwrap()
}

#[tokio::test]
async fn sql_server_checks() {
    let Ok(base) = std::env::var("PNEUMATIC_MSSQL_TEST") else {
        eprintln!("PNEUMATIC_MSSQL_TEST is not set: skipping the SQL Server checks");
        return;
    };
    let conn = setup(&base).await;
    let resolve = |_: &str| Ok(conn.clone());

    // Everything in clean.json passes, and the write inside the rolled-back transaction is gone.
    let clean = DbChecks::load(&fixture("clean.json")).unwrap();
    let report = dbcheck::run_with(&clean, resolve).await;
    println!("{}", report.to_markdown());
    report.assert_passed().unwrap();
    assert_eq!(report.results.len(), clean.checks.len());
    assert_eq!(
        audit_rows(&conn).await,
        "0",
        "the rollback left a row behind"
    );
    let fresh = report
        .results
        .iter()
        .find(|r| r.name == "last OK sync, UTC column")
        .unwrap();
    let age = fresh.value.unwrap();
    assert!(
        (60.0..=600.0).contains(&age),
        "age {age}s, expected about 2 minutes"
    );

    // Every check in issues.json fails (or cannot run) for the listed reason.
    let issues = DbChecks::load(&fixture("issues.json")).unwrap();
    let report = dbcheck::run_with(&issues, resolve).await;
    println!("{}", report.to_markdown());
    let expected: &[(&str, Status, &str)] = &[
        ("timeout", Status::Error, "timed out after 1s"),
        ("too slow", Status::Fail, "limit 1s"),
        ("sql error", Status::Error, "synthetic failure for the test"),
        (
            "wrong return status",
            Status::Fail,
            "returned 3, expected 0",
        ),
        (
            "breaks the rollback transaction",
            Status::Error,
            "\"transaction\": \"none\"",
        ),
        ("missing column", Status::Fail, "missing column MRN"),
        (
            "wrong type",
            Status::Fail,
            "column PatientId is int, expected string",
        ),
        ("no rows", Status::Fail, "0 row(s), expected at least 1"),
        (
            "nulls",
            Status::Fail,
            "column Name has 1 NULL(s) in 2 row(s)",
        ),
        ("row count", Status::Fail, "1 row(s), expected 2"),
        ("stale", Status::Fail, "3d"),
        ("never recorded", Status::Fail, "NULL"),
        (
            "count differs",
            Status::Fail,
            "left 3 and right 2 differ by -1, allowed 0",
        ),
        ("text differs", Status::Fail, "text values are not shown"),
    ];
    assert_eq!(report.results.len(), expected.len());
    for (name, status, text) in expected {
        let r = report
            .results
            .iter()
            .find(|r| r.name == *name)
            .unwrap_or_else(|| panic!("no result for {name}"));
        assert_eq!(r.status, *status, "{name}: {r:?}");
        let all = format!("{}\n{}", r.message, r.problems.join("\n"));
        assert!(all.contains(text), "{name}: expected {text:?} in {all:?}");
    }
    assert_eq!(report.exit_code(), 2);

    // Reports carry shapes, counts and timings, never row data.
    for out in [report.to_markdown(), report.to_json()] {
        for name in ["Example, Alice", "Sample, Bob", "Sample, Robert"] {
            assert!(!out.contains(name), "a report shows {name:?}");
        }
    }

    #[cfg(feature = "monitor")]
    monitor_checks(&conn).await;
}

/// The same engine through pneumatic-monitor's checks file: statuses, warn_age, the rollback,
/// and that neither the connection string nor row data reach the report.
#[cfg(feature = "monitor")]
async fn monitor_checks(conn: &str) {
    use pneumatic::monitor::{self, Config, Status};

    // SAFETY: the only test in this binary; nothing else reads the variable.
    unsafe { std::env::set_var("PNEUMATIC_MON_DB_TEST", conn) };
    let cfg = Config::parse(
        r#"
name: database
defaults:
  connection: ${env:PNEUMATIC_MON_DB_TEST}
  timeout: 30s
run:
  allow_procs: [dbo.usp_Census, dbo.usp_WritesAudit, dbo.usp_Slow]
checks:
  - name: fresh-but-past-warn-age
    kind: sql_freshness
    query: SELECT MAX(FinishedUtc) FROM dbo.SyncLog WHERE Status = 'OK'
    warn_age: 1m
    max_age: 15m
  - name: fresh
    kind: sql_freshness
    query: SELECT MAX(FinishedOffset) FROM dbo.SyncLog WHERE Status = @P1
    params: [OK]
    max_age: 15m
  - name: stale
    kind: sql_freshness
    query: SELECT MAX(FinishedUtc) FROM dbo.SyncLog WHERE Status = 'FAILED'
    max_age: 1h
  - name: stale-only-warns
    kind: sql_freshness
    query: SELECT MAX(FinishedUtc) FROM dbo.SyncLog WHERE Status = 'FAILED'
    max_age: 1h
    on_fail: warning
  - name: census
    kind: sql_proc
    proc: usp_Census
    params: { Unit: ICU }
    return_status: 0
    result_sets: [ { columns: ["PatientId:int", "Name:string"], rows: 2, not_null: [PatientId] } ]
    max_ms: 10000
  - name: census-wrong-shape
    kind: sql_proc
    proc: dbo.usp_Census
    params: { Unit: ICU }
    result_sets: [ { columns: ["MRN"] } ]
  - name: writes-rolled-back
    kind: sql_proc
    proc: dbo.usp_WritesAudit
    params: { Note: monitor }
  - name: too-slow
    kind: sql_proc
    proc: dbo.usp_Slow
    timeout: 1s
  - name: copy-within-one
    kind: sql_compare
    left: { query: "SELECT COUNT(*) FROM dbo.Patients" }
    right: { query: "SELECT COUNT(*) FROM dbo.PatientsCopy" }
    tolerance: 1
  - name: copy-differs
    kind: sql_compare
    left: { query: "SELECT COUNT(*) FROM dbo.Patients" }
    right: { query: "SELECT COUNT(*) FROM dbo.PatientsCopy" }
  - name: bad-login
    kind: sql_freshness
    connection: "Server=tcp:127.0.0.1,1;User Id=x;Password=not-a-real-password-zz;TrustServerCertificate=true"
    query: SELECT SYSUTCDATETIME()
    max_age: 1m
"#,
        false,
    )
    .unwrap_or_else(|e| panic!("{e:#}"));
    let report = monitor::run(&cfg, &Default::default()).await;
    println!("{}", report.to_text());
    let expected: &[(&str, Status, &str)] = &[
        (
            "fresh-but-past-warn-age",
            Status::Warning,
            "warning above 1m",
        ),
        ("fresh", Status::Ok, "ago (limit 15m)"),
        ("stale", Status::Critical, "3d"),
        ("stale-only-warns", Status::Warning, "3d"),
        ("census", Status::Ok, "1 result set(s), 2 row(s)"),
        ("census-wrong-shape", Status::Critical, "missing column MRN"),
        ("writes-rolled-back", Status::Ok, "result set"),
        ("too-slow", Status::Critical, "timed out"),
        ("copy-within-one", Status::Ok, "difference -1"),
        ("copy-differs", Status::Critical, "differ by -1"),
        ("bad-login", Status::Critical, "connecting"),
    ];
    for (name, status, text) in expected {
        let r = report
            .checks
            .iter()
            .find(|c| c.name == *name)
            .unwrap_or_else(|| panic!("no result for {name}"));
        assert_eq!(r.status_text, *status, "{name}: {r:?}");
        assert!(
            r.message.contains(text),
            "{name}: expected {text:?} in {:?}",
            r.message
        );
    }
    let fresh = report.checks.iter().find(|c| c.name == "fresh").unwrap();
    let age = fresh.details["value"].as_f64().unwrap();
    assert!((60.0..=600.0).contains(&age), "age {age}");
    assert_eq!(
        audit_rows(conn).await,
        "0",
        "the rollback left a row behind"
    );

    let json = report.to_json();
    let password = conn
        .split(';')
        .find_map(|p| p.trim().strip_prefix("Password="))
        .unwrap();
    for leak in [
        password,
        "not-a-real-password-zz",
        "Example, Alice",
        "Sample, Bob",
    ] {
        assert!(!json.contains(leak), "the report shows {leak:?}");
    }
}
