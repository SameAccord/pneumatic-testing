//! Test steps beyond the browser: run commands, check and set up SQL Server data, change
//! files, and check or send email. Each one shows in the report as a step, and whatever a test
//! changes is put back when it ends, pass or fail.
//!
//! ```no_run
//! use std::time::Duration;
//! use pneumatic_test::{TestContext, steps::{Cmd, MailQuery}};
//!
//! async fn auto_logoff_mail(t: TestContext) -> anyhow::Result<()> {
//!     // a config switch for this test only: put back when the test ends
//!     t.files().replace("C:/inetpub/app/appsettings.json",
//!                       r#""AutoLogoffMinutes": 15"#, r#""AutoLogoffMinutes": 1"#)?;
//!     t.run_ok(Cmd::new("iisreset").arg("/restart").timeout(Duration::from_secs(120))).await?;
//!
//!     // SQL: read-only checks always; changes only with --sql-allow-writes
//!     t.sql_setup("UPDATE dbo.Users SET Locked = 0 WHERE Login = 'qa.nurse'",
//!                 "UPDATE dbo.Users SET Locked = 1 WHERE Login = 'qa.nurse'").await?;
//!
//!     let page = t.goto("/").await?;
//!     // ... sign in, wait for the auto log-off ...
//!     # let _ = page;
//!     t.sql_query("SELECT COUNT(*) FROM dbo.AuditLog WHERE Event = 'AutoLogoff'", &[]).await?
//!         .expect_scalar("1")?;
//!     let mail = t.wait_for_mail(MailQuery::to("qa.nurse@example.test")
//!                                    .subject_contains("signed out"),
//!                                Duration::from_secs(60)).await?;
//!     mail.expect_body_contains("for your security")?;
//!     Ok(())
//! }
//! ```
//!
//! What runs when the test ends, newest first: SQL teardown statements from
//! [`TestContext::sql_setup`], anything given to [`TestContext::defer`], then every file
//! changed through [`TestContext::files`] is put back. A failure there fails a test that had
//! passed (a test that leaves the server changed is not a pass) and is listed on one that had
//! already failed. Files a run that died never put back are restored at the start of the next
//! run (see [`pneumatic::files::restore_leftovers`]).
//!
//! The same steps as data, for test scripts that are not Rust (a plain-English test language
//! compiles to these): [`Action`] and [`TestContext::perform`].
//!
//! Safety: SQL queries are read-only; writes need `--sql-allow-writes`, and with
//! `--sql-write-server` only those servers. SMTP sends only to this computer unless
//! `--smtp-allow-remote`. Reports mask personal data and secrets in every message.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};

pub use pneumatic::command::{Cmd, CmdOutput};
pub use pneumatic::files::{FileExpect, expect_file};
pub use pneumatic::mail::{Mail, MailCatcher, MailQuery, OutgoingMail, SmtpSender};
pub use pneumatic::sqlsteps::{Rows, WritePolicy};

use pneumatic::report::StepRecord;

use crate::TestContext;

/// Default folder for the backups of files tests change.
pub const DEFAULT_FILE_BACKUPS: &str = ".pneumatic/file-backups";
/// Longest one piece of undo work may run.
const UNDO_LIMIT: Duration = Duration::from_secs(60);

type UndoFuture = Pin<Box<dyn Future<Output = Result<()>> + Send>>;

/// Undo work registered by a step, run when the attempt ends.
pub struct Deferred {
    title: String,
    run: Box<dyn FnOnce() -> UndoFuture + Send>,
}

/// Run the attempt's undo work (newest first) and put its files back. Returns the problems.
pub(crate) async fn finish(t: &TestContext) -> Vec<String> {
    let mut problems = Vec::new();
    let undo: Vec<Deferred> =
        t.0.teardown
            .lock()
            .map(|mut v| std::mem::take(&mut *v))
            .unwrap_or_default();
    for d in undo.into_iter().rev() {
        let started = Instant::now();
        let r = match tokio::time::timeout(UNDO_LIMIT, (d.run)()).await {
            Ok(r) => r,
            Err(_) => Err(anyhow!("did not finish within {} s", UNDO_LIMIT.as_secs())),
        };
        t.record(&format!("undo: {}", d.title), started, &r);
        if let Err(e) = r {
            problems.push(format!("{}: {e:#}", d.title));
        }
    }
    #[cfg(feature = "mssql")]
    {
        // closes the connection before the next test opens its own
        *t.0.sql.lock().await = None;
    }
    let sandbox = t.0.files.lock().ok().and_then(|mut f| f.take());
    if let Some(mut sb) = sandbox {
        let started = Instant::now();
        let r = sb.restore();
        match &r {
            Ok(lines) => {
                for l in lines {
                    t.annotate(&format!("files: {l}"));
                }
            }
            Err(e) => problems.push(format!("{e:#}")),
        }
        t.record("undo: put changed files back", started, &r.map(|_| ()));
    }
    problems
}

impl TestContext {
    /// Record a finished step that did not run under [`TestContext::step`] (a synchronous
    /// one, or undo work after the test).
    fn record<T>(&self, title: &str, started: Instant, r: &Result<T>) {
        let depth = self.0.depth.load(std::sync::atomic::Ordering::SeqCst);
        if let Ok(mut s) = self.0.steps.lock() {
            s.push(StepRecord {
                title: title.to_string(),
                depth,
                start_s: self
                    .0
                    .started
                    .elapsed()
                    .saturating_sub(started.elapsed())
                    .as_secs_f64(),
                duration_s: started.elapsed().as_secs_f64(),
                passed: r.is_ok(),
                error: r.as_ref().err().map(|e| format!("{e:#}")),
                soft: false,
            });
        }
    }

    /// Run `f` when the test ends, pass or fail (newest first, before files are put back):
    /// undo work for something the test changed. A failure fails a test that had passed.
    pub fn defer<F, Fut>(&self, title: &str, f: F)
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        if let Ok(mut v) = self.0.teardown.lock() {
            v.push(Deferred {
                title: title.to_string(),
                run: Box::new(move || Box::pin(f())),
            });
        }
    }

    // ---------- commands ----------

    /// Run a command as a step and return what it did, whatever its exit code (check it
    /// with [`CmdOutput::expect_success`] and friends). Fails only when it cannot start.
    pub async fn run(&self, cmd: Cmd) -> Result<CmdOutput> {
        let title = format!("run `{}`", cmd.describe());
        let out = self.step(&title, cmd.run()).await?;
        self.annotate(&out.summary());
        Ok(out)
    }

    /// Run a command as a step and require exit code 0.
    pub async fn run_ok(&self, cmd: Cmd) -> Result<CmdOutput> {
        let title = format!("run `{}`", cmd.describe());
        self.step(&title, async {
            let out = cmd.run().await?;
            out.expect_success()?;
            Ok(out)
        })
        .await
    }

    // ---------- files ----------

    /// Change files for this test: every change is backed up first and put back when the
    /// test ends.
    pub fn files(&self) -> Files<'_> {
        Files { t: self }
    }

    fn with_sandbox<T>(
        &self,
        f: impl FnOnce(&mut pneumatic::files::FileSandbox) -> Result<T>,
    ) -> Result<T> {
        let mut g = self
            .0
            .files
            .lock()
            .map_err(|_| anyhow!("the file sandbox lock is poisoned"))?;
        if g.is_none() {
            let dir = self.config().file_backups.join(format!(
                "{}-{}-{}",
                self.run_id(),
                crate::file_name(self.name()),
                self.attempt()
            ));
            *g = Some(pneumatic::files::FileSandbox::new(dir)?);
        }
        f(g.as_mut().expect("set above"))
    }

    // ---------- SQL ----------

    /// A read-only query (one `SELECT`, `@P1`... parameters) on the `--sql-env` connection,
    /// as a step. Check the rows with [`Rows::expect_count`], [`Rows::expect_scalar`]...
    pub async fn sql_query(&self, sql: &str, params: &[&str]) -> Result<Rows> {
        let title = format!("SQL query {}", short_sql(sql));
        self.step(&title, self.sql_query_inner(sql, params)).await
    }

    /// Ask a query again until `check` passes (the application saves in the background).
    pub async fn sql_wait_for(
        &self,
        sql: &str,
        params: &[&str],
        limit: Duration,
        check: impl Fn(&Rows) -> Result<()>,
    ) -> Result<Rows> {
        let title = format!("SQL wait for {}", short_sql(sql));
        self.step(&title, async {
            let start = Instant::now();
            loop {
                let rows = self.sql_query_inner(sql, params).await?;
                match check(&rows) {
                    Ok(()) => return Ok(rows),
                    Err(e) if start.elapsed() >= limit => {
                        return Err(
                            e.context(format!("still failing after {:.0} s", limit.as_secs_f64()))
                        );
                    }
                    Err(_) => tokio::time::sleep(Duration::from_millis(500)).await,
                }
            }
        })
        .await
    }

    /// Change data (one statement). Needs `--sql-allow-writes`. Returns rows affected.
    pub async fn sql_execute(&self, sql: &str, params: &[&str]) -> Result<u64> {
        let title = format!("SQL execute {}", short_sql(sql));
        self.step(&title, self.sql_execute_inner(sql, params)).await
    }

    /// Run a script that changes data, batch by batch on `GO` lines. Needs
    /// `--sql-allow-writes`. Returns rows affected.
    pub async fn sql_script(&self, script: &str) -> Result<u64> {
        self.step("SQL script", self.sql_script_inner(script)).await
    }

    /// Set data up for this test and register how to undo it: `setup` runs now, `teardown`
    /// when the test ends (pass or fail). Both are scripts (`GO` lines split batches). Needs
    /// `--sql-allow-writes`; the policy is checked first, so a refused setup leaves no
    /// teardown behind. A setup that fails halfway is still undone: the teardown must cope
    /// with rows that were never added.
    pub async fn sql_setup(&self, setup: &str, teardown: &str) -> Result<u64> {
        self.step("SQL setup", async {
            self.sql_writes_allowed()?;
            if !teardown.trim().is_empty() {
                let t = self.clone();
                let script = teardown.to_string();
                self.defer("SQL teardown", move || async move {
                    t.sql_script_inner(&script).await.map(|_| ())
                });
            }
            self.sql_script_inner(setup).await
        })
        .await
    }

    #[cfg(feature = "mssql")]
    fn sql_writes_allowed(&self) -> Result<()> {
        self.config().sql_write.check(&self.sql_conn_string()?)
    }
    #[cfg(not(feature = "mssql"))]
    fn sql_writes_allowed(&self) -> Result<()> {
        Err(no_mssql())
    }

    #[cfg(feature = "mssql")]
    fn sql_conn_string(&self) -> Result<String> {
        let var = &self.config().sql_env;
        std::env::var(var).with_context(|| {
            format!("{var} is not set: it holds the SQL Server connection string (--sql-env)")
        })
    }

    #[cfg(feature = "mssql")]
    async fn session(
        &self,
    ) -> Result<tokio::sync::MappedMutexGuard<'_, pneumatic::sqlsteps::SqlSession>> {
        let mut g = self.0.sql.lock().await;
        if g.is_none() {
            let conn = self.sql_conn_string()?;
            let policy = self.config().sql_write.clone();
            *g = Some(pneumatic::sqlsteps::SqlSession::connect(&conn, policy).await?);
        }
        Ok(tokio::sync::MutexGuard::map(g, |s| {
            s.as_mut().expect("set above")
        }))
    }

    #[cfg(feature = "mssql")]
    async fn sql_query_inner(&self, sql: &str, params: &[&str]) -> Result<Rows> {
        // refuse a write before opening a connection for it
        pneumatic::sql::check_read_only(sql)?;
        self.session().await?.query(sql, params).await
    }
    #[cfg(feature = "mssql")]
    async fn sql_execute_inner(&self, sql: &str, params: &[&str]) -> Result<u64> {
        self.sql_writes_allowed()?;
        self.session().await?.execute(sql, params).await
    }
    #[cfg(feature = "mssql")]
    async fn sql_script_inner(&self, script: &str) -> Result<u64> {
        self.sql_writes_allowed()?;
        self.session().await?.execute_script(script).await
    }

    #[cfg(not(feature = "mssql"))]
    async fn sql_query_inner(&self, _: &str, _: &[&str]) -> Result<Rows> {
        Err(no_mssql())
    }
    #[cfg(not(feature = "mssql"))]
    async fn sql_execute_inner(&self, _: &str, _: &[&str]) -> Result<u64> {
        Err(no_mssql())
    }
    #[cfg(not(feature = "mssql"))]
    async fn sql_script_inner(&self, _: &str) -> Result<u64> {
        Err(no_mssql())
    }

    // ---------- mail ----------

    /// The mail catcher (`--mail-url`, default a Mailpit on this computer).
    pub fn mail(&self) -> Result<&MailCatcher> {
        if let Some(m) = self.0.mail.get() {
            return Ok(m);
        }
        let url = self
            .config()
            .mail_url
            .clone()
            .unwrap_or_else(|| pneumatic::mail::DEFAULT_MAILPIT.to_string());
        let mut m = MailCatcher::mailpit(&url)?;
        if let (Ok(u), Ok(p)) = (
            std::env::var("PNEUMATIC_MAIL_USER"),
            std::env::var("PNEUMATIC_MAIL_PASSWORD"),
        ) {
            m = m.basic_auth(&u, &p);
        }
        Ok(self.0.mail.get_or_init(|| m))
    }

    /// Wait for a mail, as a step.
    pub async fn wait_for_mail(&self, q: MailQuery, limit: Duration) -> Result<Mail> {
        let title = format!("wait for {}", q.describe());
        self.step(&title, async { self.mail()?.wait_for(&q, limit).await })
            .await
    }

    /// Expect no matching mail for `quiet`, as a step.
    pub async fn expect_no_mail(&self, q: MailQuery, quiet: Duration) -> Result<()> {
        let title = format!("expect no {}", q.describe());
        self.step(&title, async { self.mail()?.expect_none(&q, quiet).await })
            .await
    }

    /// Empty the mail catcher, as a step.
    pub async fn clear_mail(&self) -> Result<()> {
        self.step("clear the mail catcher", async {
            self.mail()?.delete_all().await
        })
        .await
    }

    /// Send a mail over SMTP (`--smtp`, default `127.0.0.1:1025`), as a step.
    pub async fn send_mail(&self, mail: OutgoingMail) -> Result<String> {
        let addr = self
            .config()
            .smtp
            .clone()
            .unwrap_or_else(|| pneumatic::mail::DEFAULT_SMTP.to_string());
        let sender = SmtpSender::new(&addr)?.allow_remote(self.config().smtp_allow_remote);
        self.step("send a mail", async { sender.send(&mail).await })
            .await
    }

    // ---------- Word, Excel, CSV and PDF files ----------

    /// Read a Word, Excel, CSV or PDF file, as a step: its text, tables and labelled values.
    pub fn read_document(&self, path: impl AsRef<Path>) -> Result<pneumatic::office::Content> {
        let p = path.as_ref().to_path_buf();
        let started = Instant::now();
        let r = pneumatic::office::open(&p);
        self.record(&format!("read {}", p.display()), started, &r);
        if let Ok(c) = &r {
            self.annotate(&c.summary());
        }
        r
    }

    /// Fill a template (Word, Excel or a PDF form) and save the copy, as a step. `rows`
    /// repeat a Word table row that holds `{{row.x}}`. Fails, naming them, when a placeholder
    /// has no value.
    pub fn fill_template(
        &self,
        template: impl AsRef<Path>,
        output: impl AsRef<Path>,
        values: &pneumatic::office::Values,
        rows: &[pneumatic::office::Values],
    ) -> Result<pneumatic::office::FillReport> {
        let (t, o) = (template.as_ref(), output.as_ref());
        let started = Instant::now();
        let v = pneumatic::office::values(values.iter().map(|(k, v)| (k.as_str(), v.clone())));
        let rows: Vec<_> = rows
            .iter()
            .map(|r| pneumatic::office::values(r.iter().map(|(k, v)| (k.as_str(), v.clone()))))
            .collect();
        let r = pneumatic::office::fill_template(t, o, &v, &rows);
        self.record(
            &format!("fill {} into {}", t.display(), o.display()),
            started,
            &r,
        );
        r
    }

    // ---------- steps as data ----------

    /// Run one [`Action`] (a step written as data) as a step of this test.
    pub async fn perform(&self, a: &Action) -> Result<()> {
        match a {
            Action::Run {
                cmd,
                expect_exit,
                stdout_contains,
                stdout_not_contains,
                stderr_empty,
            } => {
                let out = self.run(cmd.clone()).await?;
                if let Some(code) = expect_exit {
                    out.expect_exit(*code)?;
                }
                for s in stdout_contains {
                    out.expect_stdout_contains(s)?;
                }
                for s in stdout_not_contains {
                    out.expect_stdout_not_contains(s)?;
                }
                if *stderr_empty {
                    out.expect_stderr_empty()?;
                }
            }
            Action::WriteFile { path, content } => self.files().write(path, content)?,
            Action::AppendFile { path, text } => self.files().append(path, text)?,
            Action::ReplaceInFile {
                path,
                find,
                with,
                regex,
            } => {
                if *regex {
                    self.files().replace_regex(path, find, with)?;
                } else {
                    self.files().replace(path, find, with)?;
                }
            }
            Action::DeleteFile { path } => self.files().remove(path)?,
            Action::ExpectFile {
                path,
                exists,
                contains,
                not_contains,
                matches,
            } => {
                let started = Instant::now();
                let r = (|| {
                    let f = expect_file(path);
                    match exists {
                        Some(true) => f.to_exist()?,
                        Some(false) => f.not_to_exist()?,
                        None => {}
                    }
                    for s in contains {
                        f.to_contain(s)?;
                    }
                    for s in not_contains {
                        f.not_to_contain(s)?;
                    }
                    if let Some(p) = matches {
                        f.to_match(p)?;
                    }
                    Ok(())
                })();
                self.record(&format!("check file {}", path.display()), started, &r);
                r?;
            }
            Action::SqlQuery {
                sql,
                params,
                count,
                at_least,
                scalar,
            } => {
                let p: Vec<&str> = params.iter().map(String::as_str).collect();
                let rows = self.sql_query(sql, &p).await?;
                if let Some(n) = count {
                    rows.expect_count(*n)?;
                }
                if let Some(n) = at_least {
                    rows.expect_at_least(*n)?;
                }
                if let Some(v) = scalar {
                    rows.expect_scalar(v)?;
                }
            }
            Action::SqlExecute { sql, params } => {
                let p: Vec<&str> = params.iter().map(String::as_str).collect();
                self.sql_execute(sql, &p).await?;
            }
            Action::SqlSetup { setup, teardown } => {
                self.sql_setup(setup, teardown).await?;
            }
            Action::ExpectMail {
                query,
                within,
                body_contains,
                link_matches,
                attachment,
            } => {
                let m = self
                    .wait_for_mail(query.clone(), Duration::from_secs_f64(within.max(0.1)))
                    .await?;
                for b in body_contains {
                    m.expect_body_contains(b)?;
                }
                if let Some(l) = link_matches {
                    m.expect_link(l)?;
                }
                if let Some(a) = attachment {
                    m.expect_attachment(a)?;
                }
            }
            Action::ExpectNoMail { query, within } => {
                self.expect_no_mail(query.clone(), Duration::from_secs_f64(within.max(0.1)))
                    .await?
            }
            Action::ClearMail => self.clear_mail().await?,
            Action::FillTemplate {
                template,
                output,
                values,
                rows,
            } => {
                self.fill_template(template, output, values, rows)?;
            }
            Action::SetCells {
                path,
                sheet,
                cells,
                save_as,
            } => {
                let started = Instant::now();
                let cells: Vec<(String, String)> =
                    cells.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
                let out = save_as.clone().unwrap_or_else(|| path.clone());
                let r = pneumatic::office::set_cells(
                    path,
                    sheet.as_deref().unwrap_or(""),
                    &cells,
                    &out,
                );
                self.record(&format!("set cells in {}", path.display()), started, &r);
                r?;
            }
            Action::ExpectDocument {
                path,
                contains,
                not_contains,
                pages,
                rows,
                values,
                cells,
                sheet,
                filled,
            } => {
                let started = Instant::now();
                let r = (|| {
                    let c = pneumatic::office::open(path)?;
                    let name = path.display();
                    for t in contains {
                        if !c.contains(t) {
                            anyhow::bail!("{name} does not contain {t:?}");
                        }
                    }
                    for t in not_contains {
                        if c.contains(t) {
                            anyhow::bail!("{name} contains {t:?}");
                        }
                    }
                    if let Some(n) = pages {
                        let got = c.pages.context("only PDFs have pages here")?;
                        if got as usize != *n {
                            anyhow::bail!("{name} has {got} page(s), not {n}");
                        }
                    }
                    if let Some(n) = rows {
                        let got = c.first_table()?.rows.len();
                        if got != *n {
                            anyhow::bail!("{name}'s first table has {got} row(s), not {n}");
                        }
                    }
                    for (label, want) in values {
                        let got = c
                            .value(label)
                            .with_context(|| format!("{name} has no value labelled {label:?}"))?;
                        if !crate::script::office::same_value(&got, want) {
                            anyhow::bail!("{label} in {name} is {got:?}, expected {want:?}");
                        }
                    }
                    if !cells.is_empty() {
                        let wb = pneumatic::office::xlsx::Workbook::open(path)?;
                        let s = wb.sheet(sheet.as_deref().unwrap_or(""))?;
                        for (at, want) in cells {
                            let got = s.text(at)?;
                            if !crate::script::office::same_value(&got, want) {
                                anyhow::bail!("cell {at} in {name} is {got:?}, expected {want:?}");
                            }
                        }
                    }
                    if *filled && !c.placeholders.is_empty() {
                        anyhow::bail!(
                            "{name} still has placeholders: {}",
                            c.placeholders.join(", ")
                        );
                    }
                    Ok(())
                })();
                self.record(&format!("check {}", path.display()), started, &r);
                r?;
            }
            Action::SendMail { mail } => {
                self.send_mail(mail.clone()).await?;
            }
        }
        Ok(())
    }
}

#[cfg(not(feature = "mssql"))]
fn no_mssql() -> anyhow::Error {
    anyhow!(
        "SQL steps need the `mssql` feature: pneumatic-runner = {{ ..., features = [\"mssql\"] }}"
    )
}

fn short_sql(sql: &str) -> String {
    let one: String = sql.split_whitespace().collect::<Vec<_>>().join(" ");
    let one = if one.chars().count() > 80 {
        format!("{}...", one.chars().take(77).collect::<String>())
    } else {
        one
    };
    format!(
        "`{}`",
        pneumatic::sensitive::Scanner::default_ref().mask_text(&one)
    )
}

/// File changes for one test; see [`TestContext::files`]. Each call is a step in the report.
pub struct Files<'a> {
    t: &'a TestContext,
}

impl Files<'_> {
    fn act<T>(
        &self,
        title: String,
        f: impl FnOnce(&mut pneumatic::files::FileSandbox) -> Result<T>,
    ) -> Result<T> {
        let started = Instant::now();
        let r = self.t.with_sandbox(f);
        self.t.record(&title, started, &r);
        r.with_context(|| title)
    }

    /// Replace a file's content (created if missing).
    pub fn write(&self, path: impl AsRef<Path>, content: &str) -> Result<()> {
        let p = path.as_ref().to_path_buf();
        self.act(format!("write {}", p.display()), |s| s.write(&p, content))
    }
    /// Add text at the end of a file.
    pub fn append(&self, path: impl AsRef<Path>, text: &str) -> Result<()> {
        let p = path.as_ref().to_path_buf();
        self.act(format!("append to {}", p.display()), |s| s.append(&p, text))
    }
    /// Replace every `from` with `to`; fails when `from` is not there.
    pub fn replace(&self, path: impl AsRef<Path>, from: &str, to: &str) -> Result<usize> {
        let p = path.as_ref().to_path_buf();
        self.act(format!("edit {}", p.display()), |s| s.replace(&p, from, to))
    }
    /// Replace every match of a regular expression; fails when nothing matches.
    pub fn replace_regex(&self, path: impl AsRef<Path>, pattern: &str, to: &str) -> Result<usize> {
        let p = path.as_ref().to_path_buf();
        self.act(format!("edit {}", p.display()), |s| {
            s.replace_regex(&p, pattern, to)
        })
    }
    /// Delete a file (it comes back when the test ends).
    pub fn remove(&self, path: impl AsRef<Path>) -> Result<()> {
        let p = path.as_ref().to_path_buf();
        self.act(format!("delete {}", p.display()), |s| s.remove(&p))
    }
    /// A copy of a file to change freely (deleted when the test ends).
    pub fn temp_copy(&self, path: impl AsRef<Path>) -> Result<PathBuf> {
        let p = path.as_ref().to_path_buf();
        self.act(format!("copy {}", p.display()), |s| s.temp_copy(&p))
    }
    /// Read a file as text.
    pub fn read(&self, path: impl AsRef<Path>) -> Result<String> {
        pneumatic::files::read_text(path.as_ref())
    }
    /// Checks on a file: `t.files().expect(path).to_contain("x")?`.
    pub fn expect(&self, path: impl AsRef<Path>) -> FileExpect {
        expect_file(path)
    }
}

/// One step written as data (JSON, YAML or TOML through serde), for tests that are not Rust:
/// `{"do": "replace_in_file", "path": "C:/app/web.config", "find": "a", "with": "b"}`,
/// `{"do": "run", "cmd": {"program": "iisreset", "args": ["/restart"], "timeout": 120}}`,
/// `{"do": "expect_mail", "query": {"to": "qa@example.test"}, "within": 60}`.
/// Run with [`TestContext::perform`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "do", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    /// Run a command; by default it must exit 0.
    Run {
        cmd: Cmd,
        #[serde(default = "zero")]
        expect_exit: Option<i32>,
        #[serde(default)]
        stdout_contains: Vec<String>,
        #[serde(default)]
        stdout_not_contains: Vec<String>,
        #[serde(default)]
        stderr_empty: bool,
    },
    WriteFile {
        path: PathBuf,
        content: String,
    },
    AppendFile {
        path: PathBuf,
        text: String,
    },
    ReplaceInFile {
        path: PathBuf,
        find: String,
        with: String,
        #[serde(default)]
        regex: bool,
    },
    DeleteFile {
        path: PathBuf,
    },
    ExpectFile {
        path: PathBuf,
        #[serde(default)]
        exists: Option<bool>,
        #[serde(default)]
        contains: Vec<String>,
        #[serde(default)]
        not_contains: Vec<String>,
        #[serde(default)]
        matches: Option<String>,
    },
    /// A read-only query and checks on its rows.
    SqlQuery {
        sql: String,
        #[serde(default)]
        params: Vec<String>,
        #[serde(default)]
        count: Option<usize>,
        #[serde(default)]
        at_least: Option<usize>,
        #[serde(default)]
        scalar: Option<String>,
    },
    SqlExecute {
        sql: String,
        #[serde(default)]
        params: Vec<String>,
    },
    SqlSetup {
        setup: String,
        #[serde(default)]
        teardown: String,
    },
    ExpectMail {
        #[serde(default)]
        query: MailQuery,
        /// seconds to wait (default 30)
        #[serde(default = "thirty")]
        within: f64,
        #[serde(default)]
        body_contains: Vec<String>,
        #[serde(default)]
        link_matches: Option<String>,
        #[serde(default)]
        attachment: Option<String>,
    },
    ExpectNoMail {
        #[serde(default)]
        query: MailQuery,
        #[serde(default = "thirty")]
        within: f64,
    },
    ClearMail,
    SendMail {
        mail: OutgoingMail,
    },
    /// Fill a Word, Excel or PDF-form template and save the copy:
    /// `{"do": "fill_template", "template": "letter.docx", "output": "out/a.docx",
    /// "values": {"name": "Example, Alice"}}`.
    FillTemplate {
        template: PathBuf,
        output: PathBuf,
        #[serde(default)]
        values: std::collections::BTreeMap<String, String>,
        /// one table row each, for a Word table row holding `{{row.x}}`
        #[serde(default)]
        rows: Vec<std::collections::BTreeMap<String, String>>,
    },
    /// Change cells of a workbook (`{"B2": "15"}`), in place or into `save_as`.
    SetCells {
        path: PathBuf,
        #[serde(default)]
        sheet: Option<String>,
        cells: std::collections::BTreeMap<String, String>,
        #[serde(default)]
        save_as: Option<PathBuf>,
    },
    /// Checks on a Word, Excel, CSV or PDF file.
    ExpectDocument {
        path: PathBuf,
        #[serde(default)]
        contains: Vec<String>,
        #[serde(default)]
        not_contains: Vec<String>,
        #[serde(default)]
        pages: Option<usize>,
        /// rows of the first table (sheet, CSV, Word or PDF table)
        #[serde(default)]
        rows: Option<usize>,
        /// labelled values (PDF fields and "Label: value" lines, Word, Excel)
        #[serde(default)]
        values: std::collections::BTreeMap<String, String>,
        /// Excel cells (`{"B2": "15"}`) on `sheet` (default the first)
        #[serde(default)]
        cells: std::collections::BTreeMap<String, String>,
        #[serde(default)]
        sheet: Option<String>,
        /// no `{{...}}` placeholders left
        #[serde(default)]
        filled: bool,
    },
}

fn zero() -> Option<i32> {
    Some(0)
}
fn thirty() -> f64 {
    30.0
}

impl Action {
    /// Read a list of actions from JSON.
    pub fn list_from_json(text: &str) -> Result<Vec<Action>> {
        serde_json::from_str(text).map_err(|e| anyhow!("bad step list: {e}"))
    }

    /// Does this step change data, files or send mail (as opposed to only checking)?
    pub fn changes_something(&self) -> bool {
        !matches!(
            self,
            Action::ExpectFile { .. }
                | Action::SqlQuery { .. }
                | Action::ExpectMail { .. }
                | Action::ExpectNoMail { .. }
                | Action::ExpectDocument { .. }
        )
    }
}
