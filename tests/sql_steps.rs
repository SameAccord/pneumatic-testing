//! SQL test steps (`pneumatic::sqlsteps`) against a real SQL Server (feature `mssql`).
//!
//! Runs only when `PNEUMATIC_MSSQL_TEST` holds a connection string for a throwaway server
//! with rights to create a database (see `tests/db_checks.rs`, and the `sqlserver` CI job):
//!
//! ```text
//! PNEUMATIC_MSSQL_TEST="Server=tcp:127.0.0.1,1433;User Id=sa;Password=Pneumatic-Test-Only-1;TrustServerCertificate=true" \
//!     cargo test --features mssql --test sql_steps -- --nocapture
//! ```
//!
//! It creates the `PneumaticStepsTest` database. Never point it at a real server.
#![cfg(feature = "mssql")]

use std::time::{Duration, Instant};

use pneumatic::sqlsteps::{SqlSession, WritePolicy};

const DB: &str = "PneumaticStepsTest";

fn base() -> Option<String> {
    std::env::var("PNEUMATIC_MSSQL_TEST")
        .ok()
        .filter(|s| !s.trim().is_empty())
}

fn with_db(conn: &str, db: &str) -> String {
    let kept: Vec<&str> = conn
        .split(';')
        .filter(|p| {
            let k = p
                .split('=')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            !p.trim().is_empty() && k != "database" && k != "initial catalog"
        })
        .collect();
    format!("{};Database={db}", kept.join(";"))
}

async fn connect(conn: &str, policy: WritePolicy) -> SqlSession {
    let start = Instant::now();
    loop {
        match SqlSession::connect(conn, policy.clone()).await {
            Ok(s) => return s,
            Err(e) if start.elapsed() < Duration::from_secs(120) => {
                eprintln!("waiting for SQL Server: {e:#}");
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
            Err(e) => panic!("could not connect to the test SQL Server: {e:#}"),
        }
    }
}

#[tokio::test]
async fn query_setup_and_teardown_on_a_real_server() {
    let Some(base) = base() else {
        eprintln!("PNEUMATIC_MSSQL_TEST is not set: skipped");
        return;
    };
    let admin = WritePolicy {
        allow_writes: true,
        ..Default::default()
    };
    let mut master = connect(&with_db(&base, "master"), admin.clone()).await;
    master
        .execute_script(&format!(
            "IF DB_ID('{DB}') IS NULL CREATE DATABASE {DB}\nGO\n"
        ))
        .await
        .unwrap();

    let conn = with_db(&base, DB);
    let host = pneumatic::resilience::sqlops::server_host(&conn).unwrap();
    let policy = WritePolicy {
        allow_writes: true,
        servers: vec![host.clone()],
        databases: vec![DB.into()],
        ..Default::default()
    };
    let mut db = connect(&conn, policy).await;
    db.execute_script(
        "IF OBJECT_ID('dbo.Orders') IS NOT NULL DROP TABLE dbo.Orders\nGO\n\
         CREATE TABLE dbo.Orders (OrderId int PRIMARY KEY, Status nvarchar(20), Total decimal(9,2))\nGO\n\
         INSERT dbo.Orders VALUES (1, N'Signed', 12.70), (2, N'Draft', NULL)\nGO\n",
    )
    .await
    .unwrap();

    let rows = db
        .query(
            "SELECT OrderId, Status, Total FROM dbo.Orders ORDER BY OrderId",
            &[],
        )
        .await
        .unwrap();
    rows.expect_count(2)
        .unwrap()
        .expect_column("Status", &["Signed", "Draft"])
        .unwrap()
        .expect_column("Total", &["12.7", ""])
        .unwrap();

    let n = db
        .execute(
            "UPDATE dbo.Orders SET Status = @P1 WHERE OrderId = @P2",
            &["Cancelled", "2"],
        )
        .await
        .unwrap();
    assert_eq!(n, 1);
    db.query("SELECT Status FROM dbo.Orders WHERE OrderId = @P1", &["2"])
        .await
        .unwrap()
        .expect_scalar("Cancelled")
        .unwrap();

    let seen = db
        .wait_for(
            "SELECT COUNT(*) FROM dbo.Orders",
            &[],
            Duration::from_secs(2),
            Duration::from_millis(100),
            |r| r.expect_scalar("2").map(|_| ()),
        )
        .await
        .unwrap();
    assert_eq!(seen.scalar(), "2");

    // the read-only guard and the policy
    assert!(db.query("DELETE FROM dbo.Orders", &[]).await.is_err());
    let mut ro = connect(&conn, WritePolicy::read_only()).await;
    let e = ro
        .execute("DELETE FROM dbo.Orders", &[])
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("SQL writes are off"), "{e}");
    let wrong_db = WritePolicy {
        allow_writes: true,
        databases: vec!["SomethingElse".into()],
        ..Default::default()
    };
    let mut other = connect(&conn, wrong_db).await;
    assert!(other.execute("DELETE FROM dbo.Orders", &[]).await.is_err());
    db.query("SELECT COUNT(*) FROM dbo.Orders", &[])
        .await
        .unwrap()
        .expect_scalar("2")
        .unwrap();

    // a failing batch is named
    let e = db
        .execute_script("SELECT 1\nGO\nSELECT * FROM dbo.NoSuchTable\nGO\n")
        .await
        .unwrap_err();
    assert!(format!("{e:#}").contains("batch 2"), "{e:#}");

    db.execute("DROP TABLE dbo.Orders", &[]).await.unwrap();
}
