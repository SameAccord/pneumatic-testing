# Commands, SQL, files and email in tests

A test often needs more than the browser: turn a setting on, load some data, restart a
service, check what the application saved, check the email it sent. These steps do that from
the test itself, show in the report like any other step, and **put back whatever they changed
when the test ends**, pass, fail or timeout.

| Step | Rust (runner) | Library | Needs |
|---|---|---|---|
| Run a command | `t.run(cmd)`, `t.run_ok(cmd)` | `pneumatic::command::Cmd` | nothing |
| Change a file | `t.files().replace(...)`, `.write`, `.append`, `.remove`, `.temp_copy` | `pneumatic::files::FileSandbox` | nothing |
| Check a file | `t.files().expect(path).to_contain(...)` | `pneumatic::files::expect_file` | nothing |
| Query SQL Server | `t.sql_query(sql, params)`, `t.sql_wait_for(...)` | `pneumatic::sqlsteps::SqlSession` | feature `mssql` |
| Change SQL data | `t.sql_execute`, `t.sql_script`, `t.sql_setup(setup, teardown)` | same | feature `mssql` and `--sql-allow-writes` |
| Check email | `t.wait_for_mail(query, within)`, `t.expect_no_mail`, `t.clear_mail` | `pneumatic::mail::MailCatcher` | a Mailpit |
| Send email | `t.send_mail(mail)` | `pneumatic::mail::SmtpSender` | an SMTP server |
| Your own undo | `t.defer(title, || async { ... })` | | nothing |
| Any of these as data | `t.perform(&action)` | `pneumatic_test::steps::Action` | |

```rust
use std::time::Duration;
use pneumatic_test::{TestContext, steps::{Cmd, MailQuery}};

async fn auto_logoff_sends_a_notice(t: TestContext) -> anyhow::Result<()> {
    // a config switch for this test only
    t.files().replace("C:/inetpub/app/appsettings.json",
                      r#""AutoLogoffMinutes": 15"#, r#""AutoLogoffMinutes": 1"#)?;
    t.run_ok(Cmd::new("iisreset").arg("/restart").timeout(Duration::from_secs(120))).await?;

    // test data in, and out again when the test ends
    t.sql_setup("UPDATE dbo.Users SET Locked = 0 WHERE Login = 'qa.nurse'",
                "UPDATE dbo.Users SET Locked = 1 WHERE Login = 'qa.nurse'").await?;

    let page = t.goto("/").await?;
    // ... sign in and wait out the timer ...

    t.sql_wait_for("SELECT COUNT(*) FROM dbo.AuditLog WHERE Event = 'AutoLogoff'", &[],
                   Duration::from_secs(30), |rows| rows.expect_scalar("1").map(|_| ())).await?;
    let mail = t.wait_for_mail(MailQuery::to("qa.nurse@example.test").subject_contains("signed out"),
                               Duration::from_secs(60)).await?;
    mail.expect_body_contains("for your security")?;
    Ok(())
}
```

SQL steps need the feature on the runner: `pneumatic-runner = { version = "0.1", features = ["mssql"] }`.

## What happens when the test ends

In this order, newest first within each:

1. SQL teardown scripts from `t.sql_setup`, and anything given to `t.defer`.
2. Every file changed through `t.files()` is put back from its backup. A file that did not
   exist is deleted, and folders made for it are removed when empty. Temporary copies are
   deleted.

Each undo is a step in the report (`undo: ...`). If one fails, a test that had passed is
failed with `teardown: ...` (a test that leaves the server changed is not a pass), and a test
that had already failed lists it as a note. Each undo has 60 seconds.

If the run itself dies (power cut, killed process), the backups stay in
`.pneumatic/file-backups/` (`--file-backups DIR`) with a `manifest.json`. The next run puts
those files back before any test starts and says so. The backups are plain copies, so git
ignores the folder.

## Commands

```rust
let out = t.run(Cmd::new("dotnet").args(["MyApp.Cli.dll", "import", "patients.csv"])
    .cwd("C:/qa/tools")
    .env("ASPNETCORE_ENVIRONMENT", "Test")
    .stdin("yes\n")
    .timeout(Duration::from_secs(90))).await?;
out.expect_success()?
   .expect_stdout_contains("Imported 25 records")?
   .expect_stderr_empty()?;
let id = &out.expect_stdout_matches(r"Batch (\d+)")?[1];
```

- `Cmd::new` runs the program directly (no shell). `Cmd::shell("...")` goes through `cmd /C`
  on Windows and `sh -c` elsewhere, for pipes and redirection.
- `t.run` returns the output whatever the exit code; `t.run_ok` also requires 0. Other checks:
  `expect_exit(n)`, `expect_failure()`, `expect_faster_than(d)`, `expect_stdout_eq`,
  `expect_stdout_not_contains`, `expect_stderr_contains`, `expect_stderr_matches`.
- Past its timeout (default 60 s) the command is killed **with everything it started**, and
  the step fails saying so, with the end of its output.
- Each stream keeps up to 4 MB (`.max_output(bytes)`).
- Reports show the command and its arguments, only the **names** of environment variables
  set, and at most the last 400 characters of output, with personal data and secrets masked.
  For a command that takes a password on its command line, add `.secret_args()`.

## Files

```rust
t.files().replace("C:/app/web.config", "debug=\"false\"", "debug=\"true\"")?;
t.files().replace_regex("C:/app/app.ini", r"Timeout=\d+", "Timeout=1")?;
t.files().write("C:/qa/import/in.csv", "MRN,Name\nT0001,Test Patient\n")?;
t.files().append("C:/app/hosts.allow", "10.0.0.5\n")?;
t.files().remove("C:/app/maintenance.flag")?;
let upload = t.files().temp_copy("fixtures/discharge.pdf")?;   // a copy to change freely

let f = t.files().expect("C:/app/logs/import.log");
f.to_contain("25 records")?;
f.not_to_contain("ERROR")?;
f.to_have_line("Status=Done")?;
f.to_match(r"Batch \d+ finished")?;
```

- A replace that finds nothing fails and changes nothing.
- Writes go to a temporary file that then replaces the target, so a service watching the file
  never reads half of it. The file's permissions are kept. A UTF-8 byte-order mark is kept.
- Only UTF-8 text is edited; other files are refused with a clear message.
- Messages give the path, never the file's content (a failed check shows a masked form of
  the text it looked for).
- The account running the tests needs rights to change the file, like any other process.

## SQL Server

Queries are read-only: one `SELECT` (or `WITH ... SELECT`), checked before anything is sent.

```rust
let rows = t.sql_query("SELECT Status, Total FROM dbo.Orders WHERE OrderId = @P1", &["1042"]).await?;
rows.expect_count(1)?.expect_scalar("Signed")?;
rows.expect_column("Total", &["12.70"])?;         // 12.7 passes too: numbers compare as numbers
rows.expect_any("Status", "Signed")?;
rows.expect_rows(&expected_json_rows, &["OrderId"])?;   // cell by cell, like the grid check
let status = rows.value(0, "Status")?;
```

Changing data is **off** unless the run turns it on, and can be limited to named servers and
databases, so a test pointed at the wrong connection cannot change it:

```toml
# pneumatic.toml
sql-env = "PNEUMATIC_MSSQL"            # the environment variable with the connection string
sql-allow-writes = true
sql-write-server = ["testsql01"]       # host name as in the connection string
sql-write-database = ["QA_Downtime"]
```

```rust
t.sql_setup(
    "INSERT dbo.Patients (MRN, Name) VALUES ('T0001', 'Test Patient')",
    "DELETE dbo.Patients WHERE MRN = 'T0001'",
).await?;
t.sql_execute("UPDATE dbo.Settings SET Value = @P1 WHERE Name = @P2", &["1", "AutoLogoffMinutes"]).await?;
t.sql_script(&std::fs::read_to_string("fixtures/seed.sql")?).await?;   // GO lines split batches
```

- The policy is checked **before** connecting and before `setup` runs, so a refused setup
  leaves no teardown behind.
- A setup that fails halfway is still undone: its teardown runs when the test ends. Write
  teardowns that also work when the rows were never added (`DELETE ... WHERE` does).
- Writes run with `SET LOCK_TIMEOUT 5000` and every statement has 30 seconds, so a test never
  hangs behind the application's own locks.
- The test's connection opens on first use and closes when the test ends.
- Messages give counts, column names and masked values, never row data, and the SQL is
  masked.
- Use a login that can only do what the tests need. The policy is a second line of defence.

## Email

Point the application's SMTP settings at [Mailpit](https://mailpit.axllent.org) on the test
server instead of a real mail server. It takes the mail on port 1025, keeps it, and shows it on
a web page (port 8025); the tests read it through its API. Nothing reaches a real inbox.
(MailHog, the older tool, has not been updated since 2020. Mailpit replaced it.)

```toml
mail-url = "http://testsql01:8025"     # or PNEUMATIC_MAIL_URL; default http://127.0.0.1:8025
```

```rust
let seen = t.mail()?.seen().await?;     // what is already there (a shared catcher)
// ... the test asks for a password reset ...
let mail = t.wait_for_mail(
    MailQuery::to("qa.nurse@example.test").subject_contains("Reset").newer_than(&seen),
    Duration::from_secs(30),
).await?;
mail.expect_body_contains("expires in 15 minutes")?;
let link = mail.expect_link(r"/reset\?token=")?;
t.goto(&link).await?;
let pdf = t.mail()?.attachment(&mail, "summary.pdf").await?;

t.expect_no_mail(MailQuery::to("charge.nurse@example.test"), Duration::from_secs(10)).await?;
t.clear_mail().await?;                  // empties the whole catcher
```

- `MailQuery` matches To, Cc or Bcc, From, subject text or pattern, and body text.
- Mailpit's API sign-in: `PNEUMATIC_MAIL_USER` and `PNEUMATIC_MAIL_PASSWORD`.
- On a catcher other tests share, prefer `seen()` with `newer_than` over `clear_mail()`.

Sending (test mail into an application that reads a mailbox, or a run summary):

```toml
smtp = "127.0.0.1:1025"                # default
# smtp-allow-remote = true             # needed for any host but this computer
```

```rust
t.send_mail(OutgoingMail::new("qa@example.test", "intake@app.test", "Referral", "See attached.")
    .attach("referral.pdf", "application/pdf", std::fs::read("fixtures/referral.pdf")?)).await?;
```

Plain SMTP only: no TLS and no sign-in. A host other than this computer is refused unless
`--smtp-allow-remote`, so a test cannot mail real people by mistake.

## Steps as data

For tests written in something other than Rust, each step above has a data form,
`pneumatic_test::steps::Action`, run with `t.perform(&action)`:

```json
[
  {"do": "replace_in_file", "path": "C:/app/appsettings.json", "find": "\"Mode\": \"live\"", "with": "\"Mode\": \"test\""},
  {"do": "run", "cmd": {"program": "iisreset", "args": ["/restart"], "timeout": 120}},
  {"do": "sql_setup", "setup": "UPDATE dbo.Users SET Locked = 0 WHERE Login = 'qa.nurse'",
                      "teardown": "UPDATE dbo.Users SET Locked = 1 WHERE Login = 'qa.nurse'"},
  {"do": "sql_query", "sql": "SELECT COUNT(*) FROM dbo.Orders WHERE Status = @P1", "params": ["Signed"], "scalar": "3"},
  {"do": "expect_file", "path": "C:/app/logs/import.log", "contains": ["25 records"], "not_contains": ["ERROR"]},
  {"do": "expect_mail", "query": {"to": "qa.nurse@example.test", "subject_contains": "Reset"}, "within": 60,
                        "link_matches": "/reset\\?token="},
  {"do": "send_mail", "mail": {"from": "qa@example.test", "to": ["intake@app.test"], "subject": "Referral", "text": "Hi"}}
]
```

Every kind: `run` (exits 0 unless `expect_exit` says otherwise; `stdout_contains`,
`stdout_not_contains`, `stderr_empty`), `write_file`, `append_file`, `replace_in_file`
(`regex: true` for a pattern), `delete_file`, `expect_file` (`exists`, `contains`,
`not_contains`, `matches`), `sql_query` (`count`, `at_least`, `scalar`), `sql_execute`,
`sql_setup`, `expect_mail` (`body_contains`, `link_matches`, `attachment`), `expect_no_mail`,
`clear_mail`, `send_mail`. Unknown kinds and fields are refused when the list is read.
`Action::changes_something()` tells checks from changes. The same undo rules apply.

## Runner options

| Option | |
|---|---|
| `--sql-env NAME` | environment variable with the connection string (default `PNEUMATIC_MSSQL`) |
| `--sql-allow-writes` | let SQL steps change data |
| `--sql-write-server H`, `--sql-write-database D` | allow writes only there (repeat or comma-separate) |
| `--mail-url URL` | Mailpit web address (default `http://127.0.0.1:8025`, or `PNEUMATIC_MAIL_URL`) |
| `--smtp HOST:PORT` | SMTP server for `t.send_mail` (default `127.0.0.1:1025`) |
| `--smtp-allow-remote` | allow an SMTP server that is not this computer |
| `--file-backups DIR` | where backups of changed files are kept (default `.pneumatic/file-backups`) |

Each also works in `pneumatic.toml` without the `--`.

## Tests of these steps

- `cargo test --lib -- command:: files:: sqlsteps:: mail::`: the library, including a fake
  Mailpit and a fake SMTP server.
- `cargo test -p pneumatic-runner --test steps`: the runner putting files back after a pass, a
  failure, a timeout and a run that died; undo failures; steps as data; the SQL and SMTP
  refusals.
- `cargo test --features mssql --test sql_steps`: against a real SQL Server when
  `PNEUMATIC_MSSQL_TEST` is set (the `sqlserver` CI job does this).
