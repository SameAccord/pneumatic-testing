//! Audit-log checks against a real SQL Server (feature `mssql`).
//!
//! Runs only when `PNEUMATIC_MSSQL_TEST` holds a connection string for a throwaway test server with
//! rights to create a database (see `tests/db_checks.rs` for the container to start). It
//! (re)creates the `PneumaticAudit` database, then plays the app: writes audit rows the way an
//! app would (right, late, with the wrong user, twice...) and checks that `auditlog` passes and
//! fails each one for the right reason. Never point it at a real server: it drops and creates
//! objects.
#![cfg(feature = "mssql")]

use std::time::{Duration, Instant};

use pneumatic::auditlog::{AuditExpect, AuditLog, AuditSpec};
use pneumatic::dbcheck::Status;
use pneumatic::sql::Sql;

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

async fn exec(db: &mut Sql, sql: &str) {
    db.client()
        .simple_query(sql)
        .await
        .unwrap_or_else(|e| panic!("{e}\n{sql}"))
        .into_results()
        .await
        .unwrap_or_else(|e| panic!("{e}\n{sql}"));
}

const SETUP: &[&str] = &[
    "IF DB_ID('PneumaticAudit') IS NULL CREATE DATABASE PneumaticAudit",
    "USE PneumaticAudit; DROP TABLE IF EXISTS dbo.AccessAudit, dbo.LegacyAudit",
    "USE PneumaticAudit; CREATE TABLE dbo.AccessAudit (Id int IDENTITY PRIMARY KEY, \
     UserName nvarchar(100) NOT NULL, PatientId varchar(20) NOT NULL, Action varchar(30) NOT NULL, \
     EventUtc datetime2 NOT NULL, Workstation varchar(30) NULL)",
    // an older table: datetime (3 ms precision), local server time
    "USE PneumaticAudit; CREATE TABLE dbo.LegacyAudit (Id int IDENTITY PRIMARY KEY, \
     Who varchar(100) NOT NULL, Mrn varchar(20) NOT NULL, What varchar(30) NOT NULL, \
     LoggedAt datetime NOT NULL)",
];

fn spec() -> AuditSpec {
    AuditSpec::from_json(
        r#"{"query": "SELECT UserName AS [user], PatientId AS patient, Action AS action, EventUtc AS at, Workstation AS workstation FROM dbo.AccessAudit WHERE EventUtc >= @P1",
            "wait": "3s", "actions": {"view": "PatientViewed", "print": "PatientPrinted"}}"#,
    )
    .unwrap()
}

/// What the app would do: write a row now (database clock).
async fn app_writes(db: &mut Sql, user: &str, patient: &str, action: &str) {
    exec(
        db,
        &format!(
            "USE PneumaticAudit; INSERT dbo.AccessAudit (UserName, PatientId, Action, EventUtc, Workstation) \
             VALUES ('{user}', '{patient}', '{action}', SYSUTCDATETIME(), 'WS-ICU-01')"
        ),
    )
    .await;
}

#[tokio::test]
async fn audit_rows_against_sql_server() {
    let Ok(base) = std::env::var("PNEUMATIC_MSSQL_TEST") else {
        eprintln!("PNEUMATIC_MSSQL_TEST is not set: skipping the audit-log checks");
        return;
    };
    let mut app = connect_with_retry(&base).await;
    for s in SETUP {
        exec(&mut app, s).await;
    }
    let conn = format!("{};Database=PneumaticAudit", base.trim_end_matches(';'));
    let mut log = AuditLog::connect_with(spec(), &conn).await.unwrap();
    let view = || AuditExpect::new("view", "nurse.example", "REC-0042");

    // 1. the right row
    let mark = log.mark().await.unwrap();
    app_writes(&mut app, "nurse.example", "REC-0042", "PatientViewed").await;
    let r = log.expect(&mark, &view()).await;
    assert_eq!(r.status, Status::Pass, "{}", r.message);

    // 2. nothing written: fails after the wait
    let mark = log.mark().await.unwrap();
    let t = Instant::now();
    let r = log.expect(&mark, &view()).await;
    assert_eq!(r.status, Status::Fail);
    assert!(
        r.message.contains("no `PatientViewed` audit row"),
        "{}",
        r.message
    );
    assert!(
        t.elapsed() >= Duration::from_secs(3),
        "waits the whole window"
    );

    // 3. written late (a queued audit writer): found while polling
    let mark = log.mark().await.unwrap();
    let late = {
        let conn = conn.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(1200)).await;
            let mut db = Sql::connect(&conn).await.unwrap();
            app_writes(&mut db, "nurse.example", "REC-0042", "PatientViewed").await;
        })
    };
    let r = log.expect(&mark, &view()).await;
    late.await.unwrap();
    assert_eq!(r.status, Status::Pass, "{}", r.message);

    // 4. the service account instead of the user, and the previous patient
    let mark = log.mark().await.unwrap();
    app_writes(&mut app, "svc_downtime", "REC-0042", "PatientViewed").await;
    let r = log.expect(&mark, &view()).await;
    assert_eq!(r.status, Status::Fail);
    assert!(
        r.message.contains("user is `svc_downtime`"),
        "{}",
        r.message
    );
    let mark = log.mark().await.unwrap();
    app_writes(&mut app, "nurse.example", "REC-0099", "PatientViewed").await;
    let r = log.expect(&mark, &view()).await;
    assert!(
        r.message.contains("patient is a different one"),
        "{}",
        r.message
    );
    assert!(
        !r.message.contains("REC-0099"),
        "patients from the database are never shown"
    );

    // 5. a print written twice, and at the right workstation
    let mark = log.mark().await.unwrap();
    app_writes(&mut app, "nurse.example", "REC-0042", "PatientPrinted").await;
    app_writes(&mut app, "nurse.example", "REC-0042", "PatientPrinted").await;
    let once = AuditExpect::new("print", "nurse.example", "REC-0042").count(1);
    let r = log.expect(&mark, &once).await;
    assert_eq!(r.status, Status::Fail);
    assert!(r.message.contains("2 matching"), "{}", r.message);
    let at_ws =
        AuditExpect::new("print", "nurse.example", "REC-0042").field("workstation", "ws-icu-01");
    assert_eq!(log.expect(&mark, &at_ws).await.status, Status::Pass);

    // 6. around(): mark, act, check
    let r = log
        .around(&view(), || async {
            let mut db = Sql::connect(&conn).await?;
            app_writes(&mut db, "nurse.example", "REC-0042", "PatientViewed").await;
            anyhow::Ok(())
        })
        .await
        .unwrap();
    assert_eq!(r.status, Status::Pass, "{}", r.message);

    // 7. a datetime column in server time: @P1 converts, and clock=server reads it right
    let legacy = AuditSpec::from_json(
        r#"{"query": "SELECT Who AS [user], Mrn AS patient, What AS action, LoggedAt AS at FROM dbo.LegacyAudit WHERE LoggedAt >= @P1",
            "clock": "server", "wait": "2s"}"#,
    )
    .unwrap();
    let mut old = AuditLog::connect_with(legacy, &conn).await.unwrap();
    let mark = old.mark().await.unwrap();
    exec(
        &mut app,
        "USE PneumaticAudit; INSERT dbo.LegacyAudit (Who, Mrn, What, LoggedAt) \
         VALUES ('nurse.example', 'REC-0042', 'view', GETDATE())",
    )
    .await;
    let r = old.expect(&mark, &view()).await;
    assert_eq!(r.status, Status::Pass, "{}", r.message);

    // 8. the query is read-only
    assert!(
        AuditSpec::from_json(r#"{"query": "DELETE dbo.AccessAudit WHERE EventUtc >= @P1"}"#)
            .is_err()
    );
}
