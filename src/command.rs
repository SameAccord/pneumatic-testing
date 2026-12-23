//! Run a command as a test step: set up data with a script, restart a service, call a CLI the
//! application ships with, then check its exit code and output.
//!
//! ```no_run
//! # async fn demo() -> anyhow::Result<()> {
//! use std::time::Duration;
//! use pneumatic::command::Cmd;
//!
//! let out = Cmd::new("sqlcmd")
//!     .args(["-S", "testsql01", "-Q", "SELECT 1"])
//!     .cwd("C:/qa")
//!     .env("SQLCMDLOGINTIMEOUT", "5")
//!     .timeout(Duration::from_secs(30))
//!     .run()
//!     .await?;
//! out.expect_success()?
//!     .expect_stdout_contains("1 rows affected")?
//!     .expect_stderr_empty()?;
//! # Ok(()) }
//! ```
//!
//! - A command that runs past its timeout is killed with everything it started (a shell's
//!   children too), and [`CmdOutput::timed_out`] is set; [`Cmd::run`] still returns the output
//!   captured so far, so the check that follows can say what it printed.
//! - [`Cmd::run`] fails only when the program cannot be started. Exit codes are checked with
//!   the `expect_*` methods, so a test can also expect a command to fail.
//! - stdout and stderr are each kept up to [`Cmd::max_output`] bytes (default 4 MB); the rest
//!   is counted, not kept.
//! - Messages show the program and its arguments, the names (never the values) of the
//!   environment variables set, and at most the last 400 characters of output, with personal
//!   data and secrets masked (see [`crate::sensitive`] and [`crate::leaks::mask_secrets`]).
//!   [`Cmd::secret_args`] hides the arguments too, for a command that takes a password.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};

use crate::sensitive::Scanner;

/// Default time a command may run.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);
/// Default bytes kept per stream.
pub const DEFAULT_MAX_OUTPUT: usize = 4 * 1024 * 1024;
/// `cmd`'s flags for a [`Cmd::shell`] line: no AutoRun, plain quote handling, run and exit.
const SHELL_FLAGS: [&str; 3] = ["/D", "/S", "/C"];
/// Characters of output quoted in a failure message.
const TAIL: usize = 400;

/// A command to run. Build with [`Cmd::new`] or [`Cmd::shell`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Cmd {
    pub program: String,
    pub args: Vec<String>,
    /// working folder (default: the runner's)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<PathBuf>,
    /// variables to set, on top of the runner's own environment
    pub env: Vec<(String, String)>,
    /// variables to remove from the inherited environment
    pub env_remove: Vec<String>,
    /// start from an empty environment (plus `env`)
    pub clear_env: bool,
    /// text written to the command's stdin, which is then closed (default: no stdin)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stdin: Option<String>,
    #[serde(with = "secs")]
    pub timeout: Duration,
    pub max_output: usize,
    /// hide the arguments in messages and reports
    pub secret_args: bool,
}

impl Default for Cmd {
    fn default() -> Self {
        Self {
            program: String::new(),
            args: Vec::new(),
            cwd: None,
            env: Vec::new(),
            env_remove: Vec::new(),
            clear_env: false,
            stdin: None,
            timeout: DEFAULT_TIMEOUT,
            max_output: DEFAULT_MAX_OUTPUT,
            secret_args: false,
        }
    }
}

mod secs {
    use serde::{Deserialize, Deserializer, Serializer};
    use std::time::Duration;

    pub fn serialize<S: Serializer>(d: &Duration, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_f64(d.as_secs_f64())
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Duration, D::Error> {
        let v = f64::deserialize(d)?;
        if !(v.is_finite() && v > 0.0) {
            return Err(serde::de::Error::custom(
                "timeout must be a positive number of seconds",
            ));
        }
        Ok(Duration::from_secs_f64(v))
    }
}

impl Cmd {
    /// Run `program` directly (no shell): arguments are passed as they are, with no quoting.
    pub fn new(program: impl Into<String>) -> Self {
        Self {
            program: program.into(),
            ..Default::default()
        }
    }

    /// Run a command line through the system shell (`cmd /C` on Windows, `sh -c` elsewhere),
    /// for pipes, redirection and built-ins. Quote it for that shell.
    pub fn shell(line: impl Into<String>) -> Self {
        let line = line.into();
        if cfg!(windows) {
            Self::new("cmd").args(SHELL_FLAGS).arg(line)
        } else {
            Self::new("sh").args(["-c"]).arg(line)
        }
    }

    pub fn arg(mut self, a: impl Into<String>) -> Self {
        self.args.push(a.into());
        self
    }
    pub fn args<I, S>(mut self, a: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.args.extend(a.into_iter().map(Into::into));
        self
    }
    pub fn cwd(mut self, dir: impl AsRef<Path>) -> Self {
        self.cwd = Some(dir.as_ref().to_path_buf());
        self
    }
    pub fn env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }
    pub fn env_remove(mut self, key: impl Into<String>) -> Self {
        self.env_remove.push(key.into());
        self
    }
    pub fn clear_env(mut self) -> Self {
        self.clear_env = true;
        self
    }
    pub fn stdin(mut self, text: impl Into<String>) -> Self {
        self.stdin = Some(text.into());
        self
    }
    pub fn timeout(mut self, d: Duration) -> Self {
        self.timeout = d;
        self
    }
    pub fn max_output(mut self, bytes: usize) -> Self {
        self.max_output = bytes.max(1);
        self
    }
    pub fn secret_args(mut self) -> Self {
        self.secret_args = true;
        self
    }

    /// The command as messages show it: program, arguments (unless secret), masked.
    pub fn describe(&self) -> String {
        let mut s = self.program.clone();
        if self.secret_args {
            if !self.args.is_empty() {
                s.push_str(&format!(" <{} hidden argument(s)>", self.args.len()));
            }
        } else {
            for a in &self.args {
                s.push(' ');
                if a.is_empty() || a.contains(char::is_whitespace) {
                    s.push_str(&format!("{a:?}"));
                } else {
                    s.push_str(a);
                }
            }
        }
        if !self.env.is_empty() {
            let names: Vec<&str> = self.env.iter().map(|(k, _)| k.as_str()).collect();
            s.push_str(&format!(" (env: {})", names.join(", ")));
        }
        mask(&s)
    }

    /// Start the command and wait for it (or for the timeout). Fails only when it cannot be
    /// started; check the exit code with [`CmdOutput::expect_success`] and friends.
    pub async fn run(&self) -> Result<CmdOutput> {
        if self.program.trim().is_empty() {
            bail!("no program to run");
        }
        let mut c = tokio::process::Command::new(&self.program);
        self.pass_args(&mut c);
        c.stdin(if self.stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
        if self.clear_env {
            c.env_clear();
        }
        for k in &self.env_remove {
            c.env_remove(k);
        }
        for (k, v) in &self.env {
            c.env(k, v);
        }
        if let Some(d) = &self.cwd {
            if !d.is_dir() {
                bail!("working folder {} does not exist", d.display());
            }
            c.current_dir(d);
        }
        let started = Instant::now();
        let mut child = c
            .spawn()
            .with_context(|| format!("starting `{}`", self.describe()))?;
        let pid = child.id();
        let max = self.max_output;
        let out_task = child
            .stdout
            .take()
            .map(|s| tokio::spawn(read_capped(s, max)));
        let err_task = child
            .stderr
            .take()
            .map(|s| tokio::spawn(read_capped(s, max)));
        if let (Some(text), Some(mut w)) = (&self.stdin, child.stdin.take()) {
            let text = text.clone();
            // a command that never reads its stdin must not hold the run up
            tokio::spawn(async move {
                let _ = w.write_all(text.as_bytes()).await;
                let _ = w.shutdown().await;
            });
        }
        let (status, timed_out) = match tokio::time::timeout(self.timeout, child.wait()).await {
            Ok(r) => (Some(r.context("waiting for the command")?), false),
            Err(_) => {
                if let Some(pid) = pid {
                    crate::driver::kill_tree(pid);
                }
                let _ = child.kill().await;
                (None, true)
            }
        };
        let duration = started.elapsed();
        // the pipes close when the process (and what it started) is gone; a grandchild that
        // escaped the kill could keep them open, so the read gets a short grace period only
        let grace = Duration::from_secs(if timed_out { 2 } else { 10 });
        let (stdout, stdout_dropped) = collect(out_task, grace).await;
        let (stderr, stderr_dropped) = collect(err_task, grace).await;
        Ok(CmdOutput {
            command: self.describe(),
            code: status.and_then(|s| s.code()),
            success: status.map(|s| s.success()).unwrap_or(false),
            stdout,
            stderr,
            stdout_dropped,
            stderr_dropped,
            duration,
            timed_out,
            timeout: self.timeout,
        })
    }

    /// Hand the arguments over. `cmd` does not read `\\"` as a quote, which is how Rust would
    /// escape one, so the line of a [`Cmd::shell`] goes to it as written: `/S` makes `cmd` drop
    /// the outer pair of quotes and keep the rest.
    fn pass_args(&self, c: &mut tokio::process::Command) {
        #[cfg(windows)]
        if self.program == "cmd"
            && let [flags @ .., line] = self.args.as_slice()
            && flags == SHELL_FLAGS
        {
            c.args(flags).raw_arg(format!("\"{line}\""));
            return;
        }
        c.args(&self.args);
    }

    /// Run and require exit code 0.
    pub async fn run_ok(&self) -> Result<CmdOutput> {
        let out = self.run().await?;
        out.expect_success()?;
        Ok(out)
    }
}

async fn read_capped<R: AsyncRead + Unpin>(mut r: R, max: usize) -> (Vec<u8>, usize) {
    let mut kept = Vec::new();
    let mut dropped = 0usize;
    let mut buf = [0u8; 8192];
    loop {
        match r.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let room = max.saturating_sub(kept.len());
                let take = room.min(n);
                kept.extend_from_slice(&buf[..take]);
                dropped += n - take;
            }
        }
    }
    (kept, dropped)
}

async fn collect(
    task: Option<tokio::task::JoinHandle<(Vec<u8>, usize)>>,
    grace: Duration,
) -> (String, usize) {
    let Some(mut t) = task else {
        return (String::new(), 0);
    };
    match tokio::time::timeout(grace, &mut t).await {
        Ok(Ok((bytes, dropped))) => (String::from_utf8_lossy(&bytes).into_owned(), dropped),
        _ => {
            t.abort();
            (String::new(), 0)
        }
    }
}

/// What a command did.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CmdOutput {
    /// the command as messages show it (masked)
    pub command: String,
    /// exit code (`None` when it timed out or was ended by a signal)
    pub code: Option<i32>,
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
    /// bytes not kept because of the output limit
    pub stdout_dropped: usize,
    pub stderr_dropped: usize,
    #[serde(with = "secs")]
    pub duration: Duration,
    pub timed_out: bool,
    #[serde(with = "secs")]
    pub timeout: Duration,
}

impl CmdOutput {
    /// One line for a report: `` `prog args` exited 0 in 1.2 s ``.
    pub fn summary(&self) -> String {
        format!(
            "`{}` {} in {:.1} s",
            self.command,
            self.how_it_ended(),
            self.duration.as_secs_f64()
        )
    }

    fn how_it_ended(&self) -> String {
        if self.timed_out {
            format!(
                "was stopped after its {:.0} s timeout",
                self.timeout.as_secs_f64()
            )
        } else {
            match self.code {
                Some(c) => format!("exited {c}"),
                None => "was ended by a signal".into(),
            }
        }
    }

    fn fail(&self, what: &str) -> anyhow::Error {
        let mut msg = format!("`{}` {}: {what}", self.command, self.how_it_ended());
        for (name, text) in [("stderr", &self.stderr), ("stdout", &self.stdout)] {
            let t = text.trim();
            if !t.is_empty() {
                msg.push_str(&format!("\n{name} (end): {}", mask(&tail(t, TAIL))));
            }
        }
        anyhow::anyhow!(msg)
    }

    /// Exit code 0, within the timeout.
    pub fn expect_success(&self) -> Result<&Self> {
        self.expect_exit(0)
    }

    /// This exit code, within the timeout.
    pub fn expect_exit(&self, code: i32) -> Result<&Self> {
        if self.timed_out || self.code != Some(code) {
            return Err(self.fail(&format!("expected exit code {code}")));
        }
        Ok(self)
    }

    /// Any exit code but 0 (it ran to the end and reported failure).
    pub fn expect_failure(&self) -> Result<&Self> {
        if self.timed_out || self.code.is_none() || self.success {
            return Err(self.fail("expected it to fail"));
        }
        Ok(self)
    }

    /// Finished within this long.
    pub fn expect_faster_than(&self, limit: Duration) -> Result<&Self> {
        if self.timed_out || self.duration > limit {
            return Err(self.fail(&format!(
                "expected it to finish within {:.1} s, it took {:.1} s",
                limit.as_secs_f64(),
                self.duration.as_secs_f64()
            )));
        }
        Ok(self)
    }

    pub fn expect_stdout_contains(&self, text: &str) -> Result<&Self> {
        self.contains("stdout", &self.stdout, text, true)
    }
    pub fn expect_stdout_not_contains(&self, text: &str) -> Result<&Self> {
        self.contains("stdout", &self.stdout, text, false)
    }
    pub fn expect_stderr_contains(&self, text: &str) -> Result<&Self> {
        self.contains("stderr", &self.stderr, text, true)
    }
    pub fn expect_stderr_not_contains(&self, text: &str) -> Result<&Self> {
        self.contains("stderr", &self.stderr, text, false)
    }

    /// stdout matches a regular expression; returns the first match's captures as text
    /// (index 0 is the whole match), to use later in the test.
    pub fn expect_stdout_matches(&self, pattern: &str) -> Result<Vec<String>> {
        self.matches("stdout", &self.stdout, pattern)
    }
    pub fn expect_stderr_matches(&self, pattern: &str) -> Result<Vec<String>> {
        self.matches("stderr", &self.stderr, pattern)
    }

    /// Nothing but whitespace on stderr.
    pub fn expect_stderr_empty(&self) -> Result<&Self> {
        if !self.stderr.trim().is_empty() {
            return Err(self.fail("expected nothing on stderr"));
        }
        Ok(self)
    }

    /// stdout, trimmed, is exactly this.
    pub fn expect_stdout_eq(&self, text: &str) -> Result<&Self> {
        if self.stdout.trim() != text.trim() {
            return Err(self.fail(&format!(
                "expected stdout to be {}",
                mask(&format!("{:?}", text.trim()))
            )));
        }
        Ok(self)
    }

    fn contains(&self, name: &str, hay: &str, text: &str, want: bool) -> Result<&Self> {
        if hay.contains(text) != want {
            let shown = mask(&format!("{text:?}"));
            return Err(self.fail(&if want {
                format!("expected {name} to contain {shown}")
            } else {
                format!("expected {name} not to contain {shown}")
            }));
        }
        Ok(self)
    }

    fn matches(&self, name: &str, hay: &str, pattern: &str) -> Result<Vec<String>> {
        let re = regex::Regex::new(pattern)
            .with_context(|| format!("bad regular expression {pattern:?}"))?;
        match re.captures(hay) {
            Some(c) => Ok(c
                .iter()
                .map(|m| m.map(|m| m.as_str().to_string()).unwrap_or_default())
                .collect()),
            None => Err(self.fail(&format!("expected {name} to match /{}/", mask(pattern)))),
        }
    }
}

/// Personal data and secrets masked, as the reports do.
pub(crate) fn mask(s: &str) -> String {
    crate::leaks::mask_secrets(&Scanner::default_ref().mask_text(s))
}

/// The last `n` characters of `s`.
pub(crate) fn tail(s: &str, n: usize) -> String {
    let count = s.chars().count();
    if count <= n {
        return s.to_string();
    }
    let t: String = s.chars().skip(count - n).collect();
    format!("...{t}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn echo(text: &str) -> Cmd {
        if cfg!(windows) {
            Cmd::shell(format!("echo {text}"))
        } else {
            Cmd::new("echo").arg(text)
        }
    }

    #[tokio::test]
    async fn captures_output_and_exit_code() {
        let out = echo("hello").run().await.unwrap();
        out.expect_success()
            .unwrap()
            .expect_stdout_contains("hello")
            .unwrap()
            .expect_stdout_not_contains("goodbye")
            .unwrap()
            .expect_stderr_empty()
            .unwrap();
        assert_eq!(out.code, Some(0));
        assert!(!out.timed_out);
        let caps = out.expect_stdout_matches(r"h(el)lo").unwrap();
        assert_eq!(caps, vec!["hello".to_string(), "el".to_string()]);
    }

    /// `cmd` gets the line exactly as written: its quotes are not escaped as `\\"`.
    #[cfg(windows)]
    #[tokio::test]
    async fn a_shell_line_keeps_its_quotes() {
        let dir = std::env::temp_dir().join(format!("pn cmd {}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a b.txt");
        std::fs::write(&file, "found it").unwrap();
        let out = Cmd::shell(format!(
            r#"type "{}" & echo "x y" | findstr /C:"x y""#,
            file.display()
        ))
        .run()
        .await
        .unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        out.expect_success()
            .unwrap()
            .expect_stdout_contains("found it")
            .unwrap()
            .expect_stdout_contains("\"x y\"")
            .unwrap()
            .expect_stdout_not_contains("\\")
            .unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn non_zero_exit_cwd_env_and_stdin() {
        let dir = std::env::temp_dir();
        let out = Cmd::shell("cat; echo \"$PN_TEST_VAR\"; pwd; echo oops >&2; exit 3")
            .cwd(&dir)
            .env("PN_TEST_VAR", "from-env")
            .stdin("from-stdin\n")
            .run()
            .await
            .unwrap();
        assert_eq!(out.code, Some(3));
        out.expect_exit(3).unwrap();
        out.expect_failure().unwrap();
        out.expect_stdout_contains("from-stdin").unwrap();
        out.expect_stdout_contains("from-env").unwrap();
        out.expect_stderr_contains("oops").unwrap();
        let canon = std::fs::canonicalize(&dir).unwrap();
        assert!(
            out.stdout.contains(&*canon.to_string_lossy())
                || out
                    .stdout
                    .contains(dir.to_string_lossy().trim_end_matches('/'))
        );
        let e = out.expect_success().unwrap_err().to_string();
        assert!(
            e.contains("exited 3") && e.contains("expected exit code 0"),
            "{e}"
        );
        assert!(e.contains("stderr (end): oops"), "{e}");
        // env values never show up in the command line
        assert!(
            e.contains("env: PN_TEST_VAR") && !e.contains("from-env`"),
            "{e}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn timeout_kills_the_whole_tree() {
        let started = Instant::now();
        // the shell starts a child that would outlive a plain kill of the shell
        let out = Cmd::shell("echo started; sleep 30 & wait")
            .timeout(Duration::from_millis(500))
            .run()
            .await
            .unwrap();
        assert!(out.timed_out);
        assert_eq!(out.code, None);
        assert!(
            started.elapsed() < Duration::from_secs(8),
            "{:?}",
            started.elapsed()
        );
        assert!(out.stdout.contains("started"));
        let e = out.expect_success().unwrap_err().to_string();
        assert!(e.contains("timeout"), "{e}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn output_is_capped() {
        let out = Cmd::shell("head -c 10000 /dev/zero")
            .max_output(1000)
            .run()
            .await
            .unwrap();
        assert_eq!(out.stdout.len(), 1000);
        assert_eq!(out.stdout_dropped, 9000);
    }

    #[tokio::test]
    async fn missing_program_and_folder_are_errors() {
        assert!(
            Cmd::new("pneumatic-no-such-program-xyz")
                .run()
                .await
                .is_err()
        );
        let e = echo("x")
            .cwd("/no/such/folder/pneumatic")
            .run()
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("does not exist"), "{e}");
        assert!(Cmd::new("  ").run().await.is_err());
    }

    #[test]
    fn messages_mask_secrets_and_personal_data() {
        let c = Cmd::new("tool").args(["--password=hunter22", "--ssn", "123-45-6789"]);
        let d = c.describe();
        assert!(!d.contains("hunter22"), "{d}");
        assert!(!d.contains("123-45-6789"), "{d}");
        let s = Cmd::new("tool").args(["a", "b"]).secret_args().describe();
        assert_eq!(s, "tool <2 hidden argument(s)>");
    }

    #[test]
    fn serde_round_trip_and_bad_timeout() {
        let c: Cmd = serde_json::from_str(
            r#"{"program":"dotnet","args":["--info"],"timeout":2.5,"env":[["A","1"]]}"#,
        )
        .unwrap();
        assert_eq!(c.timeout, Duration::from_millis(2500));
        assert_eq!(c.max_output, DEFAULT_MAX_OUTPUT);
        let back: Cmd = serde_json::from_str(&serde_json::to_string(&c).unwrap()).unwrap();
        assert_eq!(back, c);
        assert!(serde_json::from_str::<Cmd>(r#"{"program":"x","timeout":0}"#).is_err());
    }

    #[test]
    fn tail_keeps_the_end() {
        assert_eq!(tail("abcdef", 3), "...def");
        assert_eq!(tail("ab", 3), "ab");
    }
}
