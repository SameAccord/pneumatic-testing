//! pneumatic-monitor: run the checks in a checks file once and report, for Zabbix or any monitor
//! that reads exit codes. See `docs/monitor.md`.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use pneumatic::monitor::config::SecretMode;
use pneumatic::monitor::install::{self, Account, InboxOp, TaskSpec};
use pneumatic::monitor::{self, Config, RunReport, RunSettings, Status, lock, winsec, zabbix};

const HELP: &str = "\
pneumatic-monitor: synthetic checks for servers, with Zabbix output

USAGE:
  pneumatic-monitor run <checks.yaml> [options]   run the checks once and report
  pneumatic-monitor validate <checks.yaml>        check a site's file before it goes live
  pneumatic-monitor discover <checks.yaml>        Zabbix low-level discovery JSON for the checks
  pneumatic-monitor example                       print an example checks file
  pneumatic-monitor soak <checks.yaml> [options]  run it on a schedule for days and report
                                             leftovers and trends (before a site goes live)

  pneumatic-monitor install --checks <checks.yaml> [options]   Windows: create the account and the
                                             scheduled task (run from an elevated prompt)
  pneumatic-monitor uninstall [--task-name NAME] [--delete-account NAME]
  pneumatic-monitor status [--task-name NAME]     the task's last run and the last report
  pneumatic-monitor credential set <NAME> [--user USER] [--for-task [TASK]] [--stdin]
  pneumatic-monitor credential delete <NAME> [--for-task [TASK]]
  pneumatic-monitor credential show <NAME>        whether NAME is stored for this account (never the secret)

RUN OPTIONS:
  --format text|json        output (default text; json is what Zabbix reads)
  --out FILE                also write the JSON report to FILE
  --only NAME[,NAME...]     run only these checks (even if disabled)
  --timeout DURATION        limit for the whole run (overrides run.timeout), e.g. 2m
  --zabbix-server HOST[:PORT]   push the report to a Zabbix server or proxy (trapper, port 10051)
  --zabbix-host NAME        host name as configured in Zabbix (default: this computer's name)
  --zabbix-key KEY          trapper item key (default pneumatic.monitor.json)
  --lock FILE               lock file that stops runs overlapping (default: in the temp folder)
  --no-lock                 allow overlapping runs
  --exit-zero               always exit 0 (some agents discard output on a non-zero exit)
  --event-log [changes|all] also write to the Windows Application log (source pneumatic-monitor):
                            changes (default) writes status changes only, all also every run

SOAK OPTIONS:
  --every DURATION          time between runs (default 5m, as the task)
  --duration DURATION       stop after this long (default 7d), e.g. 48h
  --iterations N            or stop after N runs
  --out FILE                the CSV, one line per run (default soak.csv; appended to);
                            the verdict goes to FILE with .summary.json
  --exe PATH                the pneumatic-monitor.exe to run (default: this one)
  Exit code: 0 PASS, 1 WARN (something grows, or UNKNOWN runs), 2 FAIL (leftovers, killed runs).

VALIDATE OPTIONS:
  --strict                  warnings fail too (exit 1)
  --format json             machine-readable result

INSTALL OPTIONS:
  --checks FILE             the site's checks file (required; validated first)
  --every DURATION          how often (default 5m); must be longer than run.timeout
  --create-account [NAME]   create a local account for the task (default, named pneumatic-monitor):
                            random password nobody sees, batch logon only, no console or RDP
  --account ACCOUNT         or run as: DOMAIN\\gmsa$ (no password), DOMAIN\\user (password asked,
                            or --password-stdin), NETWORK SERVICE, LOCAL SERVICE or SYSTEM
  --task-name NAME          scheduled task name (default pneumatic-monitor)
  --zabbix-server, --zabbix-host, --zabbix-key   passed to each run
  --out FILE                report file (default C:\\ProgramData\\pneumatic-monitor\\state\\last.json)
  --exe PATH                the pneumatic-monitor.exe the task runs (default: this one)
  --run-now                 start the task once after installing and show its result
  --no-event-log            do not register the Event Log source or pass --event-log to the task
  --event-log all           pass --event-log all (a run event every run) instead of changes
  --dry-run                 print what would be done and the task XML; change nothing

CREDENTIALS (Windows Credential Manager):
  In the checks file write ${cred:NAME} for the secret and ${cred-user:NAME} for its user name.
  credential set NAME --for-task  stores it for the account the scheduled task runs as: the
                            secret is handed over encrypted and the task stores it on its next run.
  Without --for-task it is stored for the account you are signed in as.

EXIT CODES: 0 OK, 1 WARNING, 2 CRITICAL, 3 UNKNOWN (worst check wins).

Secrets: write ${cred:NAME}, ${env:NAME} or ${file:PATH} in the checks file; values read
that way are masked in all output. Logs go to stderr (PNEUMATIC_LOG=debug for more).
";

const EXAMPLE: &str = include_str!("../../examples/monitor/checks.yaml");

#[derive(Default)]
struct Args {
    cmd: String,
    /// positional arguments after the command
    pos: Vec<String>,
    config: Option<PathBuf>,
    json: bool,
    out: Option<PathBuf>,
    only: Vec<String>,
    timeout: Option<Duration>,
    zabbix_server: Option<String>,
    zabbix_host: Option<String>,
    zabbix_key: Option<String>,
    lock: Option<PathBuf>,
    no_lock: bool,
    exit_zero: bool,
    strict: bool,
    quiet: bool,
    every: Option<Duration>,
    account: Option<String>,
    create_account: Option<String>,
    task_name: Option<String>,
    exe: Option<PathBuf>,
    password_stdin: bool,
    run_now: bool,
    dry_run: bool,
    delete_account: Option<String>,
    user: Option<String>,
    for_task: Option<String>,
    stdin: bool,
    wait: Option<Duration>,
    event_log: Option<monitor::eventlog::Mode>,
    no_event_log: bool,
    duration: Option<Duration>,
    iterations: Option<u64>,
}

fn parse_args() -> Result<Args, String> {
    let mut a = Args::default();
    let mut it = std::env::args().skip(1).peekable();
    let need = |it: &mut std::iter::Peekable<std::iter::Skip<std::env::Args>>, f: &str| {
        it.next().ok_or_else(|| format!("{f} needs a value"))
    };
    while let Some(x) = it.next() {
        match x.as_str() {
            "-h" | "--help" | "help" => {
                a.cmd = "help".into();
                return Ok(a);
            }
            "-V" | "--version" => {
                a.cmd = "version".into();
                return Ok(a);
            }
            "--format" => match need(&mut it, "--format")?.as_str() {
                "json" => a.json = true,
                "text" => a.json = false,
                o => return Err(format!("--format {o}: use text or json")),
            },
            "--json" => a.json = true,
            "--out" => a.out = Some(need(&mut it, "--out")?.into()),
            "--only" => a.only.extend(
                need(&mut it, "--only")?
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty()),
            ),
            "--timeout" => {
                let v = need(&mut it, "--timeout")?;
                a.timeout = Some(
                    monitor::Dur::parse(&v)
                        .map_err(|e| format!("--timeout: {e}"))?
                        .0,
                );
            }
            "--zabbix-server" => a.zabbix_server = Some(need(&mut it, "--zabbix-server")?),
            "--zabbix-host" => a.zabbix_host = Some(need(&mut it, "--zabbix-host")?),
            "--zabbix-key" => a.zabbix_key = Some(need(&mut it, "--zabbix-key")?),
            "--lock" => a.lock = Some(need(&mut it, "--lock")?.into()),
            "--no-lock" => a.no_lock = true,
            "--exit-zero" => a.exit_zero = true,
            "--event-log" => {
                let mode = match it.peek().map(|s| s.as_str()) {
                    Some(v @ ("changes" | "all")) => {
                        let m = monitor::eventlog::Mode::parse(v).map_err(|e| e.to_string())?;
                        it.next();
                        m
                    }
                    _ => monitor::eventlog::Mode::Changes,
                };
                a.event_log = Some(mode);
            }
            "--no-event-log" => a.no_event_log = true,
            "--duration" => {
                let v = need(&mut it, "--duration")?;
                a.duration = Some(
                    monitor::Dur::parse(&v)
                        .map_err(|e| format!("--duration: {e}"))?
                        .0,
                );
            }
            "--iterations" => {
                let v = need(&mut it, "--iterations")?;
                a.iterations = Some(
                    v.parse()
                        .map_err(|_| format!("--iterations {v}: give a whole number"))?,
                );
            }
            "--strict" => a.strict = true,
            "--quiet" => a.quiet = true,
            "--checks" => a.config = Some(need(&mut it, "--checks")?.into()),
            "--every" => {
                let v = need(&mut it, "--every")?;
                a.every = Some(
                    monitor::Dur::parse(&v)
                        .map_err(|e| format!("--every: {e}"))?
                        .0,
                );
            }
            "--wait" => {
                let v = need(&mut it, "--wait")?;
                a.wait = Some(
                    monitor::Dur::parse(&v)
                        .map_err(|e| format!("--wait: {e}"))?
                        .0,
                );
            }
            "--account" => a.account = Some(need(&mut it, "--account")?),
            "--task-name" => a.task_name = Some(need(&mut it, "--task-name")?),
            "--exe" => a.exe = Some(need(&mut it, "--exe")?.into()),
            "--password-stdin" => a.password_stdin = true,
            "--run-now" => a.run_now = true,
            "--dry-run" => a.dry_run = true,
            "--delete-account" => a.delete_account = Some(need(&mut it, "--delete-account")?),
            "--user" => a.user = Some(need(&mut it, "--user")?),
            "--stdin" => a.stdin = true,
            // optional values: `--create-account` and `--for-task` take one unless the next
            // argument is another option or missing
            "--create-account" | "--for-task" => {
                let v = match it.peek() {
                    Some(n) if !n.starts_with('-') => it.next().unwrap_or_default(),
                    _ => String::new(),
                };
                if x == "--create-account" {
                    a.create_account = Some(if v.is_empty() {
                        install::ACCOUNT_NAME.into()
                    } else {
                        v
                    });
                } else {
                    a.for_task = Some(if v.is_empty() {
                        install::TASK_NAME.into()
                    } else {
                        v
                    });
                }
            }
            s if s.starts_with('-') => return Err(format!("unknown option {s} (see --help)")),
            s if a.cmd.is_empty() => a.cmd = s.to_string(),
            s => a.pos.push(s.to_string()),
        }
    }
    // `run`, `validate` and `discover` take the checks file as their first positional
    if matches!(a.cmd.as_str(), "run" | "validate" | "discover" | "soak")
        && a.config.is_none()
        && !a.pos.is_empty()
    {
        a.config = Some(a.pos.remove(0).into());
    }
    if matches!(
        a.cmd.as_str(),
        "run" | "validate" | "discover" | "soak" | "example" | "status" | "uninstall" | "install"
    ) && let Some(p) = a.pos.first()
    {
        return Err(format!("unexpected argument {p:?} (see --help)"));
    }
    if a.cmd.is_empty() {
        a.cmd = "help".into();
    }
    Ok(a)
}

fn exit(code: i32, zero: bool) -> ExitCode {
    ExitCode::from(if zero { 0 } else { code as u8 })
}

/// Windows gives the main thread 1 MB of stack, and a browser check's futures need more than
/// that in a debug build. An overflow ends the process with no report and leaves its browser
/// running, so the work runs on a thread with room to spare.
const STACK: usize = 16 * 1024 * 1024;

fn main() -> ExitCode {
    match std::thread::Builder::new()
        .name("monitor".into())
        .stack_size(STACK)
        .spawn(monitor_main)
        .map(std::thread::JoinHandle::join)
    {
        Ok(Ok(code)) => code,
        // the panic has already been printed; 3 is UNKNOWN
        Ok(Err(_)) => ExitCode::from(3),
        Err(e) => {
            eprintln!("pneumatic-monitor: starting: {e}");
            ExitCode::from(3)
        }
    }
}

fn monitor_main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("PNEUMATIC_LOG")
                .unwrap_or_else(|_| // the certificate verifier logs every untrusted certificate (the tls check reports it);
                // chromiumoxide warns about CDP events it does not model
                tracing_subscriber::EnvFilter::new("warn,rustls_platform_verifier=off,rustls=off,chromiumoxide=error")),
        )
        .with_writer(std::io::stderr)
        .with_target(false)
        .init();

    let a = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("pneumatic-monitor: {e}");
            return ExitCode::from(3);
        }
    };
    match a.cmd.as_str() {
        "help" => {
            print!("{HELP}");
            ExitCode::SUCCESS
        }
        "version" => {
            println!("pneumatic-monitor {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        "example" => {
            print!("{EXAMPLE}");
            ExitCode::SUCCESS
        }
        "soak" => match cmd_soak(&a) {
            Ok(code) => code,
            Err(e) => {
                eprintln!("pneumatic-monitor: {e:#}");
                ExitCode::from(3)
            }
        },
        "validate" | "discover" | "run" => {
            let Some(path) = a.config.clone() else {
                eprintln!(
                    "pneumatic-monitor: {} needs a checks file (see --help)",
                    a.cmd
                );
                return ExitCode::from(3);
            };
            // Secrets handed over by `credential set --for-task` go into this account's vault
            // before the checks file (which may read them) is loaded.
            if a.cmd == "run" {
                for line in install::import_inbox(&install::inbox_dir()) {
                    eprintln!("pneumatic-monitor: credential {line}");
                }
            }
            let cfg = if a.cmd == "validate" {
                Err(anyhow::anyhow!("unused"))
            } else {
                Config::load(&path)
            };
            match a.cmd.as_str() {
                "validate" => validate(&a, &path),
                "discover" => match cfg {
                    Ok(cfg) => {
                        println!("{}", monitor::discovery(&cfg));
                        ExitCode::SUCCESS
                    }
                    Err(e) => {
                        eprintln!(
                            "pneumatic-monitor: {}",
                            monitor::mask_text(&format!("{e:#}"))
                        );
                        ExitCode::from(3)
                    }
                },
                _ => run(a, path, cfg),
            }
        }
        "install" | "uninstall" | "status" | "credential" => {
            let r = match a.cmd.as_str() {
                "install" => cmd_install(&a),
                "uninstall" => cmd_uninstall(&a),
                "status" => cmd_status(&a),
                _ => cmd_credential(&a),
            };
            match r {
                Ok(code) => code,
                Err(e) => {
                    eprintln!("pneumatic-monitor: {e:#}");
                    ExitCode::from(3)
                }
            }
        }
        other => {
            eprintln!("pneumatic-monitor: unknown command {other:?} (see --help)");
            ExitCode::from(3)
        }
    }
}

/// `validate`: parse the file without reading secrets, list the checks, say which secret
/// references this account can read, and warn about risky settings.
fn validate(a: &Args, path: &std::path::Path) -> ExitCode {
    let cfg = match Config::load_with(path, SecretMode::Check) {
        Ok(c) => c,
        Err(e) => {
            let msg = monitor::mask_text(&format!("{e:#}"));
            if a.json {
                println!("{}", serde_json::json!({ "valid": false, "error": msg }));
            } else {
                eprintln!("pneumatic-monitor: INVALID: {msg}");
            }
            return ExitCode::from(3);
        }
    };
    let account = whoami();
    if a.json {
        let checks: Vec<_> = cfg
            .checks
            .iter()
            .map(|c| {
                serde_json::json!({ "name": c.name, "kind": c.kind.name(), "enabled": c.enabled,
                    "description": c.description })
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "valid": true, "name": cfg.name, "checks": checks, "secrets": cfg.refs,
                "checked_as": account, "warnings": cfg.warnings,
            }))
            .unwrap_or_default()
        );
    } else {
        println!(
            "{}: valid, {} check(s){}",
            path.display(),
            cfg.checks.len(),
            cfg.name
                .as_deref()
                .map(|n| format!(" for {n}"))
                .unwrap_or_default()
        );
        for c in &cfg.checks {
            println!(
                "  {:<16} {:<32} {}{}",
                c.kind.name(),
                c.name,
                if c.enabled { "" } else { "(disabled) " },
                c.description
            );
        }
        if !cfg.refs.is_empty() {
            println!(
                "secrets (looked up as {account}; the scheduled task reads them as its own account):"
            );
            for r in &cfg.refs {
                let state = match (r.found, &r.problem) {
                    (Some(true), _) => "found".to_string(),
                    (_, Some(p)) => format!("NOT FOUND: {p}"),
                    _ => "not looked up".into(),
                };
                println!(
                    "  ${{{}:{}}}  {}",
                    r.kind,
                    r.name,
                    monitor::mask_text(&state)
                );
            }
        }
        for w in &cfg.warnings {
            println!("WARNING: {w}");
        }
    }
    if a.strict && !cfg.warnings.is_empty() {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

fn whoami() -> String {
    match (std::env::var("USERDOMAIN"), std::env::var("USERNAME")) {
        (Ok(d), Ok(u)) => format!("{d}\\{u}"),
        (_, Ok(u)) => u,
        _ => std::env::var("USER").unwrap_or_else(|_| "this account".into()),
    }
}

fn read_password_stdin() -> anyhow::Result<String> {
    let mut s = String::new();
    std::io::stdin().read_line(&mut s)?;
    let s = s.trim_end_matches(['\r', '\n']).to_string();
    if s.is_empty() {
        anyhow::bail!("no password on standard input");
    }
    Ok(s)
}

fn need_windows(what: &str) -> anyhow::Result<()> {
    if !cfg!(windows) {
        anyhow::bail!(
            "{what} sets up Windows Task Scheduler; on Linux schedule `pneumatic-monitor run` with cron or a systemd timer (see docs/monitor.md)"
        );
    }
    Ok(())
}

fn need_admin(what: &str) -> anyhow::Result<()> {
    if !install::is_elevated() {
        anyhow::bail!("{what} needs an elevated prompt (Run as administrator)");
    }
    Ok(())
}

/// Deletes the account this installation made if a later step fails: nobody has its password,
/// so the next attempt could not use it.
struct UndoAccount(Option<String>);

impl Drop for UndoAccount {
    fn drop(&mut self) {
        if let Some(n) = &self.0
            && let Ok(true) = winsec::delete_local_user(n)
        {
            eprintln!("pneumatic-monitor: the installation failed; removed local account {n}");
        }
    }
}

fn cmd_install(a: &Args) -> anyhow::Result<ExitCode> {
    use anyhow::{Context, bail};
    need_windows("install")?;
    let Some(checks) = &a.config else {
        bail!("install needs --checks <checks.yaml>");
    };
    let checks = std::path::absolute(checks)?;
    let cfg = Config::load_with(&checks, SecretMode::Check).with_context(
        || "the checks file is not valid; fix it first (pneumatic-monitor validate)",
    )?;
    let every = a.every.unwrap_or(Duration::from_secs(300));
    if every < Duration::from_secs(60) {
        bail!("--every must be at least 1m");
    }
    if cfg.run.timeout.0 >= every {
        bail!(
            "run.timeout ({}) must be shorter than --every ({}), or a run would still be going when the next one is due",
            pneumatic::dbcheck::fmt_duration(cfg.run.timeout.0),
            pneumatic::dbcheck::fmt_duration(every)
        );
    }
    if a.account.is_some() && a.create_account.is_some() {
        bail!("give --account or --create-account, not both");
    }
    let (account, create) = match (&a.account, &a.create_account) {
        (Some(acc), None) => (Account::parse(acc), None),
        (None, name) => {
            let n = name.clone().unwrap_or_else(|| install::ACCOUNT_NAME.into());
            let host = monitor::hostname();
            (Account::User(format!("{host}\\{n}")), Some(n))
        }
        _ => unreachable!(),
    };
    let task_name = a
        .task_name
        .clone()
        .unwrap_or_else(|| install::TASK_NAME.into());
    let exe = match &a.exe {
        Some(e) => std::path::absolute(e)?,
        None => std::env::current_exe()?,
    };
    let out = a
        .out
        .clone()
        .unwrap_or_else(|| install::state_dir().join("last.json"));
    let mut args = vec![
        "run".to_string(),
        checks.display().to_string(),
        "--out".into(),
        out.display().to_string(),
    ];
    if let Some(z) = &a.zabbix_server {
        args.extend(["--zabbix-server".into(), z.clone()]);
    }
    if let Some(h) = &a.zabbix_host {
        args.extend(["--zabbix-host".into(), h.clone()]);
    }
    if let Some(k) = &a.zabbix_key {
        args.extend(["--zabbix-key".into(), k.clone()]);
    }
    if !a.no_event_log {
        args.push("--event-log".into());
        if a.event_log == Some(monitor::eventlog::Mode::All) {
            args.push("all".into());
        }
    }
    let spec = TaskSpec {
        name: task_name.clone(),
        exe: exe.clone(),
        args,
        working_dir: install::data_dir(),
        every,
        limit: cfg.run.timeout.0 + Duration::from_secs(120),
        account: account.clone(),
        description: format!(
            "pneumatic-monitor{}: runs the checks in {} every {}",
            cfg.name
                .as_deref()
                .map(|n| format!(" ({n})"))
                .unwrap_or_default(),
            checks.display(),
            pneumatic::dbcheck::fmt_duration(every)
        ),
    };

    let exe_text = exe.display().to_string().to_ascii_lowercase();
    let mut notes = Vec::new();
    if exe_text.contains("\\users\\")
        || exe_text.contains("\\temp\\")
        || exe_text.contains("\\target\\")
    {
        notes.push(format!(
            "the task will run {} (a user, temp or build folder); install pneumatic-monitor under Program Files (the MSI does) and pass --exe",
            exe.display()
        ));
    }
    let checks_text = checks.display().to_string().to_ascii_lowercase();
    if checks_text.contains("\\users\\") || checks_text.contains("\\temp\\") {
        notes.push(format!(
            "the checks file {} is in a user or temp folder the task's account may not be able to read; keep it in {}",
            checks.display(),
            install::data_dir().display()
        ));
    }
    if account == Account::System {
        notes.push(
            "SYSTEM can do anything on this server; a dedicated account (the default) is safer"
                .to_string(),
        );
    }
    for w in &cfg.warnings {
        notes.push(format!("checks file: {w}"));
    }

    if a.dry_run {
        println!("pneumatic-monitor install (dry run, nothing changed)");
        match &create {
            Some(n) => println!(
                "  create local account {n}: random password, may log on as a batch job, denied console, RDP and network logon"
            ),
            None => println!("  account: {}", account.name()),
        }
        if let Account::Gmsa(g) = &account {
            println!(
                "  the task is registered as SYSTEM (below), then switched to {g} with logon type Password (no password is stored)"
            );
        }
        println!(
            "  folders: {} (administrators may change it, the account may read it), {} and {} (SYSTEM, Administrators and the account only)",
            install::data_dir().display(),
            install::inbox_dir().display(),
            install::state_dir().display()
        );
        if !a.no_event_log {
            println!(
                "  register the Event Log source {} (HKLM\\{})",
                monitor::eventlog::SOURCE,
                monitor::eventlog::SOURCE_KEY
            );
        }
        println!("  scheduled task {task_name}:");
        println!("{}", spec.xml());
        for n in &notes {
            println!("NOTE: {n}");
        }
        return Ok(ExitCode::SUCCESS);
    }
    need_admin("install")?;

    let password = match (&create, account.needs_password()) {
        (Some(n), _) => {
            let pw = install::create_account(n)?;
            println!("created local account {n} (password generated and not kept)");
            Some(pw)
        }
        (None, true) => Some(if a.password_stdin {
            read_password_stdin()?
        } else {
            winsec::read_secret(&format!("password for {}: ", account.name()))?
        }),
        (None, false) => None,
    };
    let mut undo = UndoAccount(create.clone());
    let sid = install::sid_of(&account)?;
    if matches!(account, Account::User(_) | Account::Gmsa(_)) && create.is_none() {
        // Task Scheduler needs "log on as a batch job"; a Group Policy that sets this right
        // replaces local grants, so say so if it fails.
        if let Err(e) = winsec::add_rights(&sid, &["SeBatchLogonRight"]) {
            notes.push(format!("could not grant {} 'Log on as a batch job' ({e:#}); if a Group Policy sets that right, add the account there", account.name()));
        }
    }
    install::secure_data(&install::data_dir(), &checks, &sid)?;
    install::private_dir(&install::inbox_dir(), &sid)?;
    install::private_dir(&install::state_dir(), &sid)?;
    if !a.no_event_log {
        match monitor::eventlog::register_source() {
            Ok(()) => println!(
                "Event Log: source {} in the Application log (status changes; --no-event-log to turn off)",
                monitor::eventlog::SOURCE
            ),
            Err(e) => notes.push(format!(
                "{e:#}; runs still write their events, shown with a 'description cannot be found' note"
            )),
        }
    }
    for path in [&exe, &checks] {
        match install::writable_by_others(path) {
            Ok(who) => notes.extend(who.iter().map(|w| {
                format!("SECURITY: {w}, and with it decide what the task does as {}; only administrators should be able to", account.name())
            })),
            Err(e) => notes.push(format!("could not check who may change {}: {e:#}", path.display())),
        }
    }
    install::register(&spec, password.as_deref())?;
    println!(
        "scheduled task {task_name}: every {} as {}",
        pneumatic::dbcheck::fmt_duration(every),
        account.name()
    );
    println!(
        "  runs: {} {}",
        exe.display(),
        spec.args
            .iter()
            .map(|x| install::quote_arg(x))
            .collect::<Vec<_>>()
            .join(" ")
    );
    undo.0 = None;
    for n in &notes {
        println!("NOTE: {n}");
    }
    let creds: Vec<_> = cfg
        .refs
        .iter()
        .filter(|r| r.kind.starts_with("cred"))
        .map(|r| r.name.clone())
        .collect();
    let mut creds = creds;
    creds.sort();
    creds.dedup();
    if !creds.is_empty() {
        println!("store the secrets the checks file reads, for the task's account:");
        for c in &creds {
            println!("  pneumatic-monitor credential set {c} --for-task {task_name}");
        }
    }
    if a.run_now {
        install::start_task(&task_name)?;
        println!("started; waiting for the report in {} ...", out.display());
        let before = std::fs::metadata(&out).and_then(|m| m.modified()).ok();
        let start = std::time::Instant::now();
        let limit = cfg.run.timeout.0 + Duration::from_secs(30);
        loop {
            let now = std::fs::metadata(&out).and_then(|m| m.modified()).ok();
            if now.is_some() && now != before {
                std::thread::sleep(Duration::from_millis(300));
                break;
            }
            if start.elapsed() > limit {
                bail!(
                    "no report after {} s; see `pneumatic-monitor status --task-name {task_name}`",
                    limit.as_secs()
                );
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        return cmd_status(a);
    }
    println!("check it: schtasks /Run /TN {task_name}, then pneumatic-monitor status");
    Ok(ExitCode::SUCCESS)
}

/// `soak`: run the real binary on a schedule and judge what the runs leave behind.
fn cmd_soak(a: &Args) -> anyhow::Result<ExitCode> {
    use monitor::soak::{self, Baseline, SoakOptions};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    let Some(checks) = &a.config else {
        anyhow::bail!("soak needs a checks file (see --help)");
    };
    let checks = std::path::absolute(checks)?;
    // the file must at least parse; its secrets are read by each run
    Config::load_with(&checks, SecretMode::Check)?;
    let exe = match &a.exe {
        Some(e) => std::path::absolute(e)?,
        None => std::env::current_exe()?,
    };
    let every = a.every.unwrap_or(Duration::from_secs(300));
    let o = SoakOptions {
        exe,
        checks,
        every,
        duration: if a.iterations.is_some() && a.duration.is_none() {
            None
        } else {
            Some(a.duration.unwrap_or(Duration::from_secs(7 * 86_400)))
        },
        iterations: a.iterations,
        csv: a.out.clone().unwrap_or_else(|| "soak.csv".into()),
    };
    let baseline = Baseline::now()?;
    let (bp, bf) = baseline.len();
    if bp + bf > 0 {
        eprintln!(
            "note: {bp} leftover browser process(es) and {bf} profile folder(s) were there before the soak; they are not counted"
        );
    }
    eprintln!(
        "soak: {} {} every {}{}; CSV {}  (Ctrl+C stops and reports)",
        o.exe.display(),
        o.checks.display(),
        pneumatic::dbcheck::fmt_duration(every),
        match (o.duration, o.iterations) {
            (_, Some(n)) => format!(", {n} run(s)"),
            (Some(d), None) => format!(" for {}", pneumatic::dbcheck::fmt_duration(d)),
            _ => String::new(),
        },
        o.csv.display()
    );
    let stop = Arc::new(AtomicBool::new(false));
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let s2 = stop.clone();
    rt.spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            s2.store(true, Ordering::SeqCst);
        }
    });
    let samples = std::thread::scope(|sc| {
        let h = sc.spawn(|| {
            soak::run(&o, &baseline, &stop, |s| {
                if !a.quiet {
                    eprintln!(
                        "run {:>5}  {:<8} {:>6} ms  monitor {:>5.0} MB {:>5} handles  browser {:>5.0} MB  left {} proc / {} dir  temp {:.1} MB  disk {:.0} MB free",
                        s.iteration,
                        s.status,
                        s.run_ms,
                        s.peak_mb,
                        s.peak_handles,
                        s.browser_peak_mb,
                        s.leftover_browsers,
                        s.orphan_profiles,
                        s.temp_mb,
                        s.free_disk_mb
                    );
                }
            })
        });
        // keep the runtime turning (for Ctrl+C) until the soak ends
        while !h.is_finished() {
            // the timer has to be made inside the runtime, so not `block_on(sleep(..))`
            rt.block_on(async { tokio::time::sleep(Duration::from_millis(200)).await });
        }
        h.join().expect("soak thread")
    })?;
    let summary = soak::summarize(&samples);
    let path = o.csv.with_extension("summary.json");
    std::fs::write(&path, serde_json::to_string_pretty(&summary)?)?;
    print!("{}", summary.to_text());
    println!(
        "  samples: {}  summary: {}",
        o.csv.display(),
        path.display()
    );
    Ok(ExitCode::from(summary.exit_code()))
}

fn cmd_uninstall(a: &Args) -> anyhow::Result<ExitCode> {
    need_windows("uninstall")?;
    let quiet = a.quiet;
    let task_name = a
        .task_name
        .clone()
        .unwrap_or_else(|| install::TASK_NAME.into());
    need_admin("uninstall")?;
    if install::delete_task(&task_name)? {
        println!("deleted scheduled task {task_name}");
    } else if !quiet {
        println!("no scheduled task {task_name}");
    }
    // the Event Log source goes with the default task (the events already written stay)
    if task_name == install::TASK_NAME && monitor::eventlog::unregister_source()? && !quiet {
        println!("removed the Event Log source {}", monitor::eventlog::SOURCE);
    }
    if let Some(n) = &a.delete_account {
        if winsec::delete_local_user(n)? {
            println!(
                "deleted local account {n} (its profile folder under C:\\Users stays until removed)"
            );
        } else {
            println!("no local account {n}");
        }
    }
    let _ = std::fs::remove_dir_all(install::inbox_dir());
    Ok(ExitCode::SUCCESS)
}

fn cmd_status(a: &Args) -> anyhow::Result<ExitCode> {
    let task_name = a
        .task_name
        .clone()
        .unwrap_or_else(|| install::TASK_NAME.into());
    if cfg!(windows) {
        match install::task_status(&task_name)? {
            Some(rows) => {
                println!("scheduled task {task_name}:");
                for (k, v) in rows {
                    println!("  {k:<14} {v}");
                }
            }
            None => println!("no scheduled task {task_name}"),
        }
    }
    let out = a
        .out
        .clone()
        .unwrap_or_else(|| install::state_dir().join("last.json"));
    match std::fs::read_to_string(&out) {
        Ok(text) => {
            let r: RunReport = serde_json::from_str(&text)?;
            let age = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs().saturating_sub(r.started))
                .unwrap_or(0);
            println!(
                "last report ({}, {} ago):",
                out.display(),
                pneumatic::dbcheck::fmt_duration(Duration::from_secs(age))
            );
            print!("{}", r.to_text());
            Ok(exit(r.status().code(), false))
        }
        Err(e) => {
            println!("no report at {} ({e})", out.display());
            Ok(ExitCode::from(3))
        }
    }
}

fn cmd_credential(a: &Args) -> anyhow::Result<ExitCode> {
    use anyhow::bail;
    let (Some(action), Some(target)) = (a.pos.first(), a.pos.get(1)) else {
        bail!(
            "usage: pneumatic-monitor credential set|delete|show <NAME> [--user USER] [--for-task [TASK]]"
        );
    };
    if a.pos.len() > 2 {
        bail!("unexpected argument {:?}", a.pos[2]);
    }
    let secret = |prompt: &str| -> anyhow::Result<String> {
        let s = if a.stdin {
            read_password_stdin()?
        } else {
            winsec::read_secret(prompt)?
        };
        if s.is_empty() {
            bail!("empty secret");
        }
        Ok(s)
    };
    match (action.as_str(), &a.for_task) {
        ("show", Some(_)) => bail!(
            "show reads this account's vault only; the task's run reports a missing ${{cred:..}} by name"
        ),
        ("show", None) => match winsec::cred_read(target)? {
            Some(c) => println!(
                "{target}: stored for {}, user {:?}, secret {} characters",
                whoami(),
                c.user,
                c.secret.chars().count()
            ),
            None => {
                println!("{target}: not stored for {}", whoami());
                return Ok(ExitCode::from(1));
            }
        },
        ("set", None) => {
            let user = a.user.clone().unwrap_or_default();
            winsec::cred_write(target, &user, &secret(&format!("secret for {target}: "))?)?;
            println!("{target}: stored for {}", whoami());
        }
        ("delete", None) => {
            if winsec::cred_delete(target)? {
                println!("{target}: deleted for {}", whoami());
            } else {
                println!("{target}: was not stored for {}", whoami());
            }
        }
        ("set" | "delete", Some(task)) => {
            need_windows("credential --for-task")?;
            need_admin("credential --for-task")?;
            let Some(user_id) = install::task_user(task)? else {
                bail!(
                    "no scheduled task {task} (run pneumatic-monitor install first, or give --for-task NAME)"
                );
            };
            let sid = if user_id.starts_with("S-1-") {
                user_id.clone()
            } else {
                winsec::account_sid(&user_id)?
            };
            let (op, value) = if action == "set" {
                (
                    InboxOp::Set,
                    secret(&format!("secret for {target} (for {user_id}): "))?,
                )
            } else {
                (InboxOp::Delete, String::new())
            };
            let dir = install::inbox_dir();
            let id = install::queue(
                &dir,
                &sid,
                op,
                target,
                a.user.as_deref().unwrap_or(""),
                &value,
            )?;
            install::start_task(task)?;
            let wait = a.wait.unwrap_or(Duration::from_secs(120));
            println!(
                "handed to task {task} (runs as {user_id}); waiting up to {} ...",
                pneumatic::dbcheck::fmt_duration(wait)
            );
            match install::wait_result(&dir, &id, wait)? {
                Some(r) if r.ok => println!("{target}: {} for {user_id}", r.message),
                Some(r) => bail!("{target}: the task could not store it: {}", r.message),
                None => println!(
                    "{target}: not picked up yet (a run may still be going); the task stores it on its next run. \
                     The item waits, encrypted, in {}",
                    dir.display()
                ),
            }
        }
        (other, _) => bail!("unknown credential action {other:?}: use set, delete or show"),
    }
    Ok(ExitCode::SUCCESS)
}

fn run(a: Args, path: PathBuf, cfg: anyhow::Result<Config>) -> ExitCode {
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("pneumatic-monitor: starting the runtime: {e}");
            return ExitCode::from(3);
        }
    };
    let report = rt.block_on(async {
        let cfg = match cfg {
            Ok(c) => c,
            Err(e) => return RunReport::failed(None, &format!("checks file: {e:#}")),
        };
        let _lock = if a.no_lock {
            None
        } else {
            let lp = a.lock.clone().unwrap_or_else(|| lock::default_path(&path));
            match lock::RunLock::acquire(&lp) {
                Ok(l) => Some(l),
                Err(e) => return RunReport::failed(cfg.name.clone(), &format!("{e:#}")),
            }
        };
        // A run that was killed or crashed could not close its browser. Holding the lock, clear
        // what it left before starting another, or they pile up on the server.
        if cfg
            .checks
            .iter()
            .any(|c| matches!(c.kind, monitor::config::CheckKind::Browser(_)))
        {
            match tokio::task::spawn_blocking(|| pneumatic::watchdog::cleanup_leftovers(false))
                .await
            {
                Ok(Ok(r)) if !r.processes.is_empty() || !r.profiles_removed.is_empty() => {
                    tracing::warn!("an earlier run did not finish cleanly: {}", r.summary())
                }
                Ok(Err(e)) => tracing::warn!("looking for leftover browsers: {e:#}"),
                _ => {}
            }
        }
        let settings = RunSettings {
            only: a.only.clone(),
            timeout: a.timeout,
        };
        // Ctrl+C or a service stop still reports (and the browser is closed by Driver's Drop).
        tokio::select! {
            r = monitor::run(&cfg, &settings) => r,
            _ = tokio::signal::ctrl_c() => RunReport::failed(cfg.name.clone(), "interrupted"),
        }
    });

    // The previous run's report, read before this run's replaces it: the Event Log gets
    // changes only.
    let state_file = a
        .out
        .clone()
        .unwrap_or_else(|| lock::default_path(&path).with_extension("last.json"));
    let previous: Option<RunReport> = a
        .event_log
        .and_then(|_| std::fs::read_to_string(&state_file).ok())
        .and_then(|t| serde_json::from_str(&t).ok());

    let json = report.to_json();
    if a.json {
        println!("{json}");
    } else {
        print!("{}", report.to_text());
    }
    let mut status = report.status();
    if let Some(out) = &a.out
        && let Err(e) = std::fs::write(out, &json)
    {
        eprintln!("pneumatic-monitor: writing {}: {e}", out.display());
        status = status.worst(Status::Unknown);
    }
    if let Some(mode) = a.event_log {
        if a.out.is_none()
            && let Err(e) = std::fs::write(&state_file, &json)
        {
            eprintln!("pneumatic-monitor: writing {}: {e}", state_file.display());
        }
        let events = monitor::eventlog::events(previous.as_ref(), &report, mode);
        // the checks' own status stands: a log that cannot be written is reported, not counted
        if let Err(e) = monitor::eventlog::write(&events) {
            eprintln!("pneumatic-monitor: {e:#}");
        }
    }
    if let Some(server) = &a.zabbix_server {
        let item = zabbix::Item {
            host: a.zabbix_host.clone().unwrap_or_else(monitor::hostname),
            key: a
                .zabbix_key
                .clone()
                .unwrap_or_else(|| zabbix::DEFAULT_KEY.into()),
            value: serde_json::to_string(&report).unwrap_or_default(),
            clock: Some(report.started),
        };
        match rt.block_on(zabbix::send(server, &[item], Duration::from_secs(15))) {
            Ok(r) => tracing::info!("sent to Zabbix: {}", r.info),
            Err(e) => {
                eprintln!("pneumatic-monitor: {e:#}");
                status = status.worst(Status::Unknown);
            }
        }
    }
    exit(status.code(), a.exit_zero)
}
