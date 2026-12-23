//! The project's own test suite, for agents: list it, run it, and debug one failing test on
//! its live page, through the pneumatic_test runner's own flags (`--list`, `--json`, and the debug
//! pause that keeps a failed test's page open).

use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use pneumatic::report::{Outcome, TestResult};
use pneumatic::sensitive::Scanner;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};

/// What the runner prints (on stderr) when it holds a failed test open; see pneumatic_test.
const PAUSED: &str = "PNEUMATIC_DEBUG_PAUSED ";

/// How to run the suite: a command (run in `dir`) that the runner flags are added to.
#[derive(Debug, Clone)]
pub struct Suite {
    pub program: String,
    pub args: Vec<String>,
    pub dir: PathBuf,
    pub base_url: Option<String>,
}

pub struct RunOpts {
    pub tests: Vec<String>,
    pub grep: Option<String>,
    pub retries: u32,
    pub headed: bool,
    pub timeout: Duration,
    pub base_url: Option<String>,
    /// pass `--quarantine`: known-flaky tests are parked
    pub quarantine: bool,
}

/// Split a command line into words; `"..."` and `'...'` group words with spaces. Backslashes
/// are kept as they are (Windows paths).
pub fn split_command(s: &str) -> Result<Vec<String>> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut started = false;
    for c in s.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => cur.push(c),
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                started = true;
            }
            None if c.is_whitespace() => {
                if started || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                    started = false;
                }
            }
            None => cur.push(c),
        }
    }
    if quote.is_some() {
        bail!("unclosed quote in `{s}`");
    }
    if started || !cur.is_empty() {
        out.push(cur);
    }
    if out.is_empty() {
        bail!("empty command");
    }
    Ok(out)
}

impl Suite {
    /// From `--test-cmd`, e.g. `cargo test --test e2e --`: a command that runs a pneumatic_test
    /// suite. `None` when there is no command.
    pub fn detect(cmd: Option<&str>, dir: &Path, base_url: Option<String>) -> Result<Option<Self>> {
        let Some(cmd) = cmd else {
            return Ok(None);
        };
        let mut it = split_command(cmd)?.into_iter();
        let program = it.next().expect("split_command returns at least one word");
        Ok(Some(Self {
            program,
            args: it.collect(),
            dir: dir.to_path_buf(),
            base_url,
        }))
    }

    pub fn describe(&self) -> String {
        format!(
            "`{} {}` in {} (pneumatic_test)",
            self.program,
            self.args.join(" "),
            self.dir.display(),
        )
    }

    fn command(&self, extra: &[String]) -> Command {
        let mut c = Command::new(&self.program);
        c.args(&self.args)
            .args(extra)
            .current_dir(&self.dir)
            .stdin(Stdio::null())
            .env("CARGO_TERM_COLOR", "never")
            .env("NO_COLOR", "1")
            .kill_on_drop(true);
        c
    }

    /// Test titles (`name @tag`).
    pub async fn list(&self) -> Result<Vec<String>> {
        let extra: Vec<String> = vec!["--list".into()];
        let out = tokio::time::timeout(Duration::from_secs(900), self.command(&extra).output())
            .await
            .context("listing the tests took more than 15 minutes")?
            .with_context(|| format!("running {}", self.describe()))?;
        let stdout = String::from_utf8_lossy(&out.stdout);
        let count_line = regex::Regex::new(r"^\d+ tests?(\(s\))?$").expect("regex");
        let tests: Vec<String> = stdout
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !count_line.is_match(l))
            .map(String::from)
            .collect();
        if !out.status.success() && tests.is_empty() {
            bail!(
                "listing the tests failed ({}):\n{}",
                out.status,
                tail_of(&out.stderr, &out.stdout, 40)
            );
        }
        Ok(tests)
    }

    /// Run tests and describe the result: counts, then each failure with its message, trace
    /// and screenshot.
    pub async fn run(&self, o: &RunOpts, out_dir: &Path) -> Result<String> {
        check_test_ids(&o.tests)?;
        std::fs::create_dir_all(out_dir)?;
        let base = o.base_url.clone().or_else(|| self.base_url.clone());
        let s = |p: &Path| p.display().to_string();
        let json = out_dir.join("results.json");
        let _ = std::fs::remove_file(&json);
        let mut extra: Vec<String> = vec![
            "--json".into(),
            s(&json),
            "--output".into(),
            s(out_dir),
            "--html".into(),
            s(&out_dir.join("report.html")),
            "--trace".into(),
            "retain-on-failure".into(),
            "--screenshot".into(),
            "only-on-failure".into(),
            "--retries".into(),
            o.retries.to_string(),
        ];
        if let Some(g) = rust_grep(&o.tests, o.grep.as_deref()) {
            extra.extend(["--grep".into(), g]);
        }
        if o.headed {
            extra.push("--headed".into());
        }
        if o.quarantine {
            extra.push("--quarantine".into());
        }
        if let Some(b) = &base {
            extra.extend(["--base-url".into(), b.clone()]);
        }
        let out = tokio::time::timeout(o.timeout, self.command(&extra).output())
            .await
            .with_context(|| {
                format!(
                    "the run took more than {} s and was stopped",
                    o.timeout.as_secs()
                )
            })?
            .with_context(|| format!("running {}", self.describe()))?;
        let code = out
            .status
            .code()
            .map(|c| c.to_string())
            .unwrap_or_else(|| "none".into());
        let mask = |s: &str| Scanner::default_ref().mask_text(s);
        let Ok(text) = std::fs::read_to_string(&json) else {
            return Ok(format!(
                "The run produced no results (exit code {code}); it may not have compiled.\n\n{}",
                mask(&tail_of(&out.stderr, &out.stdout, 60))
            ));
        };
        let results = parse_results(&text)?;
        Ok(format!(
            "{}\nHTML report: {}",
            rust_report(&results, out_dir),
            out_dir.join("report.html").display()
        ))
    }

    /// Run one pneumatic_test test with the debug pause on. Returns once the test has failed and its
    /// page is held open ([`DebugStart::Paused`]), or once the run ended without that.
    pub async fn debug(
        &self,
        test: &str,
        out_dir: &Path,
        hold: Duration,
        wait: Duration,
    ) -> Result<DebugStart> {
        let mut extra: Vec<String> = vec![
            "--grep".into(),
            format!("^{}(?: @|$)", regex::escape(test)),
            "--workers".into(),
            "1".into(),
            "--retries".into(),
            "0".into(),
            "--trace".into(),
            "retain-on-failure".into(),
            "--output".into(),
            out_dir.display().to_string(),
        ];
        if let Some(b) = &self.base_url {
            extra.extend(["--base-url".into(), b.clone()]);
        }
        let mut cmd = self.command(&extra);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env("PNEUMATIC_DEBUG_HOLD", hold.as_secs().max(1).to_string());
        let mut child = cmd
            .spawn()
            .with_context(|| format!("starting {}", self.describe()))?;
        let log: Log = Arc::new(Mutex::new(Vec::new()));
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Value>(1);
        if let Some(o) = child.stdout.take() {
            let log = log.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(o).lines();
                while let Ok(Some(l)) = lines.next_line().await {
                    push(&log, l);
                }
            });
        }
        if let Some(e) = child.stderr.take() {
            let log = log.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(e).lines();
                while let Ok(Some(l)) = lines.next_line().await {
                    if let Some(rest) = l.strip_prefix(PAUSED)
                        && let Ok(v) = serde_json::from_str::<Value>(rest)
                    {
                        let _ = tx.send(v).await;
                        continue;
                    }
                    push(&log, l);
                }
            });
        }
        let stdin = child.stdin.take();
        enum Event {
            Paused(Value),
            Exited(ExitStatus),
        }
        let first = tokio::time::timeout(wait, async {
            tokio::select! {
                Some(v) = rx.recv() => Ok::<_, std::io::Error>(Event::Paused(v)),
                st = child.wait() => st.map(Event::Exited),
            }
        })
        .await;
        match first {
            Err(_) => {
                let _ = child.kill().await;
                bail!(
                    "the test neither failed nor finished within {} s; stopped it.\n{}",
                    wait.as_secs(),
                    tail(&log, 30)
                )
            }
            Ok(Err(e)) => Err(e.into()),
            Ok(Ok(Event::Paused(info))) => Ok(DebugStart::Paused(Box::new(DebugRun {
                test: test.to_string(),
                info,
                child,
                stdin,
                log,
            }))),
            Ok(Ok(Event::Exited(st))) => {
                // let the readers finish
                tokio::time::sleep(Duration::from_millis(200)).await;
                Ok(DebugStart::Finished(format!(
                    "The run ended ({st}) without a failure to debug: the test passed, did not \
                     match `{test}`, or failed before opening a page.\n\n{}",
                    tail(&log, 40)
                )))
            }
        }
    }
}

type Log = Arc<Mutex<Vec<String>>>;

fn push(log: &Log, line: String) {
    if let Ok(mut l) = log.lock() {
        if l.len() > 2000 {
            l.drain(..1000);
        }
        l.push(line);
    }
}

/// The last `n` lines of a run's output, masked.
fn tail(log: &Log, n: usize) -> String {
    let l = log.lock().map(|l| l.clone()).unwrap_or_default();
    let start = l.len().saturating_sub(n);
    Scanner::default_ref().mask_text(&l[start..].join("\n"))
}

fn tail_of(stderr: &[u8], stdout: &[u8], n: usize) -> String {
    let mut lines: Vec<String> = String::from_utf8_lossy(stderr)
        .lines()
        .map(String::from)
        .collect();
    lines.extend(String::from_utf8_lossy(stdout).lines().map(String::from));
    let start = lines.len().saturating_sub(n);
    lines[start..].join("\n")
}

/// Test ids come from the agent, so they must be ids: not empty, not an option (a leading
/// "-", which a test command could read as a flag such as `--base-url`) and on one line.
pub fn check_test_ids(tests: &[String]) -> Result<()> {
    for t in tests {
        if t.trim().is_empty() {
            bail!("a test id is empty");
        }
        if t.trim_start().starts_with('-') {
            bail!(
                "test id {t:?} starts with \"-\"; test ids can't be command-line options \
                 (use grep to filter, base_url for the address)"
            );
        }
        if t.chars().any(|c| c.is_control()) {
            bail!("test id {t:?} has a control character");
        }
    }
    Ok(())
}

/// `--grep` for pneumatic_test: exact test names (titles are `name @tag...`), or the given regex.
pub fn rust_grep(tests: &[String], grep: Option<&str>) -> Option<String> {
    if tests.is_empty() {
        return grep.map(String::from);
    }
    let names: Vec<String> = tests
        .iter()
        .map(|t| t.split(" @").next().unwrap_or(t).trim())
        .filter(|t| !t.is_empty())
        .map(regex::escape)
        .collect();
    Some(format!("^(?:{})(?: @|$)", names.join("|")))
}

/// Counts, then each failed and flaky test with its message, trace and screenshot.
/// The runner's results file: the whole run (current runners) or a bare list (older ones).
pub fn parse_results(text: &str) -> Result<Vec<TestResult>> {
    if let Ok(run) = serde_json::from_str::<pneumatic::report::TestRun>(text) {
        return Ok(run.results);
    }
    serde_json::from_str(text).context("reading the runner's results.json")
}

pub fn rust_report(results: &[TestResult], out_dir: &Path) -> String {
    let mask = |s: &str| Scanner::default_ref().mask_text(s);
    let (mut passed, mut failed, mut flaky, mut skipped) = (0, 0, 0, 0);
    let mut parked = 0;
    let mut known = 0;
    let mut details = Vec::new();
    for r in results {
        match (r.status(), &r.known_issue) {
            (pneumatic::report::Status::KnownIssue, Some(k)) => {
                known += 1;
                let mut d = format!(
                    "KNOWN {} (known issue {}, not failing the run{})",
                    r.name,
                    k.ticket,
                    if k.summary.is_empty() {
                        String::new()
                    } else {
                        format!(": {}", mask(&k.summary))
                    }
                );
                for l in mask(&r.message).lines().take(4) {
                    d.push_str(&format!("\n    {l}"));
                }
                details.push(d);
                continue;
            }
            (pneumatic::report::Status::Fixed, Some(k)) => {
                passed += 1;
                details.push(format!(
                    "FIXED {} (known issue {} passes: close it and remove its entry)",
                    r.name, k.ticket
                ));
                continue;
            }
            (pneumatic::report::Status::Blocked, _) => {
                skipped += 1;
                details.push(format!(
                    "BLOCKED {} ({})",
                    r.name,
                    mask(r.blocked.as_deref().unwrap_or(""))
                ));
                continue;
            }
            _ => {}
        }
        if let Some(why) = &r.quarantined
            && !r.fails_run()
            && matches!(r.outcome, Outcome::Failed | Outcome::Error)
        {
            parked += 1;
            let mut d = format!(
                "PARKED {} (quarantined, not failing the run: {why})",
                r.name
            );
            for l in mask(&r.message).lines().take(4) {
                d.push_str(&format!("\n    {l}"));
            }
            details.push(d);
            continue;
        }
        match r.outcome {
            Outcome::Passed if r.attempts > 1 => {
                flaky += 1;
                details.push(format!(
                    "FLAKY {} (passed on attempt {})",
                    r.name, r.attempts
                ));
            }
            Outcome::Passed => passed += 1,
            Outcome::Skipped => skipped += 1,
            Outcome::Failed | Outcome::Error => {
                failed += 1;
                let mut d = format!("FAIL {} ({:.2} s)", r.name, r.duration_s);
                for l in mask(&r.message).lines().take(12) {
                    d.push_str(&format!("\n    {l}"));
                }
                let abs = |p: &str| {
                    let p = Path::new(p);
                    if p.is_absolute() {
                        p.to_path_buf()
                    } else {
                        out_dir.join(p)
                    }
                };
                if let Some(t) = &r.trace {
                    d.push_str(&format!("\n    trace: {}", abs(t).display()));
                }
                if let Some(s) = &r.screenshot {
                    d.push_str(&format!("\n    screenshot: {}", abs(s).display()));
                }
                details.push(d);
            }
        }
    }
    let mut s = format!("{passed} passed, {failed} failed, {flaky} flaky, {skipped} skipped");
    if parked > 0 {
        s.push_str(&format!(
            ", {parked} quarantined (release with test_quarantine action release)"
        ));
    }
    if known > 0 {
        s.push_str(&format!(", {known} known issue(s) (not failing the run)"));
    }
    for d in details {
        s.push_str("\n\n");
        s.push_str(&d);
    }
    if failed > 0 {
        s.push_str(
            "\n\nTo look at a failure on its live page: test_debug with the test's name. If a \
             selector no longer matches, the message lists similar elements; locator_heal ranks them.",
        );
    }
    s
}

pub enum DebugStart {
    Paused(Box<DebugRun>),
    Finished(String),
}

/// A test runner paused on a failed test, with its page held open.
pub struct DebugRun {
    pub test: String,
    /// `{"test", "ws", "target", "url", "error"}` from the runner
    pub info: Value,
    child: Child,
    stdin: Option<ChildStdin>,
    log: Log,
}

impl DebugRun {
    /// Let the runner finish (it cleans up its browser), then return the end of its output.
    pub async fn end(mut self) -> String {
        if let Some(mut s) = self.stdin.take() {
            let _ = s.write_all(b"\n").await;
            let _ = s.flush().await;
        }
        let how = match tokio::time::timeout(Duration::from_secs(60), self.child.wait()).await {
            Ok(Ok(st)) => format!("The runner finished ({st})."),
            _ => {
                let _ = self.child.kill().await;
                "The runner did not finish within 60 s and was stopped.".to_string()
            }
        };
        tokio::time::sleep(Duration::from_millis(200)).await;
        format!("{how}\n{}", tail(&self.log, 25))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_whole_runs_and_bare_lists() {
        let mut run = pneumatic::report::TestRun::new("x");
        run.add(TestResult::passed("a", 1.0));
        let whole = serde_json::to_string(&run).unwrap();
        let bare = serde_json::to_string(&run.results).unwrap();
        assert_eq!(super::parse_results(&whole).unwrap()[0].name, "a");
        assert_eq!(super::parse_results(&bare).unwrap()[0].name, "a");
        assert!(super::parse_results("{}").is_err());
    }

    use super::*;

    #[test]
    fn splits_commands() {
        assert_eq!(
            split_command("cargo test --test e2e --").unwrap(),
            ["cargo", "test", "--test", "e2e", "--"]
        );
        assert_eq!(
            split_command(r#"cargo test --manifest-path "C:\my tests\Cargo.toml" --"#).unwrap(),
            [
                "cargo",
                "test",
                "--manifest-path",
                r"C:\my tests\Cargo.toml",
                "--"
            ]
        );
        assert_eq!(split_command("a '' b").unwrap(), ["a", "", "b"]);
        assert!(split_command("a \"b").is_err());
        assert!(split_command("   ").is_err());
    }

    #[test]
    fn detects_the_suite() {
        let dir = std::env::temp_dir();
        assert!(Suite::detect(None, &dir, None).unwrap().is_none());
        let r = Suite::detect(Some("cargo test --test e2e --"), &dir, None)
            .unwrap()
            .unwrap();
        assert_eq!(r.program, "cargo");
        assert_eq!(r.args, ["test", "--test", "e2e", "--"]);
        assert!(r.describe().ends_with("(pneumatic_test)"));
    }

    #[test]
    fn test_ids_cannot_be_options() {
        let ids = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(check_test_ids(&ids(&["record_search", "sign_in @smoke"])).is_ok());
        for bad in [
            "--base-url=http://elsewhere",
            "-p",
            " -pevil",
            "-k",
            "",
            "a\nb",
        ] {
            assert!(
                check_test_ids(&ids(&[bad])).is_err(),
                "{bad:?} was accepted"
            );
        }
    }

    #[tokio::test]
    async fn test_ids_only_reach_the_grep_regex() {
        // a fake runner that writes its arguments, one per line
        let dir =
            std::env::temp_dir().join(format!("pneumatic-runner-args-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("fake_runner.sh");
        let args_file = dir.join("args.txt");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n",
                args_file.display()
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let suite = Suite {
            program: "sh".into(),
            args: vec![script.display().to_string()],
            dir: dir.clone(),
            base_url: Some("http://127.0.0.1:8099".into()),
        };
        let mut o = RunOpts {
            tests: vec!["sign in (x)".into()],
            grep: None,
            retries: 0,
            headed: false,
            timeout: Duration::from_secs(30),
            base_url: None,
            quarantine: false,
        };
        let out = dir.join("out");
        if cfg!(unix) {
            suite.run(&o, &out).await.unwrap();
            let args = std::fs::read_to_string(&args_file).unwrap();
            let args: Vec<&str> = args.lines().collect();
            let g = args.iter().position(|a| *a == "--grep").expect("no --grep");
            assert_eq!(args[g + 1], r"^(?:sign in \(x\))(?: @|$)", "{args:?}");
            let b = args
                .iter()
                .position(|a| *a == "--base-url")
                .expect("no --base-url");
            assert_eq!(args[b + 1], "http://127.0.0.1:8099", "{args:?}");
        }
        o.tests = vec!["--base-url=https://prod.example".into()];
        let e = suite.run(&o, &out).await.unwrap_err();
        assert!(format!("{e:#}").contains("starts with"), "{e:#}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn grep_for_named_tests() {
        assert_eq!(rust_grep(&[], Some("smoke")), Some("smoke".into()));
        assert_eq!(rust_grep(&[], None), None);
        let g = rust_grep(&["login_works @smoke".into(), "a.b".into()], Some("x")).unwrap();
        assert_eq!(g, r"^(?:login_works|a\.b)(?: @|$)");
        let re = regex::Regex::new(&g).unwrap();
        assert!(re.is_match("login_works @smoke @auth"));
        assert!(re.is_match("a.b"));
        assert!(!re.is_match("login_works_too"));
        assert!(!re.is_match("axb"));
    }

    #[test]
    fn report_lists_failures_with_paths() {
        let mut f = TestResult::failed(
            "search",
            1.5,
            "Timeout 30000ms waiting for `#go`: SSN 123-45-6789",
        );
        f.trace = Some("traces/search-0/index.html".into());
        let mut flaky = TestResult::passed("login", 0.5);
        flaky.attempts = 2;
        let parked = TestResult::failed("slow", 1.0, "timed out").with_quarantine("known flaky");
        let r = rust_report(
            &[TestResult::passed("a", 0.1), f, flaky, parked],
            Path::new("/out"),
        );
        assert!(r.contains("1 quarantined"), "{r}");
        assert!(r.contains("PARKED slow"), "{r}");
        assert!(
            r.starts_with("1 passed, 1 failed, 1 flaky, 0 skipped"),
            "{r}"
        );
        assert!(r.contains("FAIL search (1.50 s)"));
        assert!(r.contains("FLAKY login"));
        assert!(!r.contains("123-45"), "{r}");
        assert!(r.contains("traces/search-0/index.html"));
        assert!(r.contains("test_debug"));
    }

    #[test]
    fn report_shows_known_issues_fixed_and_blocked() {
        let known =
            TestResult::failed("search", 1.0, "Timeout").with_known_issue("PNE-1", "slow search");
        let fixed = TestResult::passed("login", 0.5).with_known_issue("PNE-2", "");
        let blocked = TestResult::blocked("print", "the application is down");
        let r = rust_report(&[known, fixed, blocked], Path::new("/out"));
        assert!(
            r.starts_with("1 passed, 0 failed, 0 flaky, 1 skipped"),
            "{r}"
        );
        assert!(r.contains("1 known issue(s)"), "{r}");
        assert!(r.contains("KNOWN search (known issue PNE-1"), "{r}");
        assert!(r.contains("FIXED login (known issue PNE-2"), "{r}");
        assert!(r.contains("BLOCKED print (the application is down)"), "{r}");
        assert!(!r.contains("test_debug"), "nothing failed: {r}");
    }
}
