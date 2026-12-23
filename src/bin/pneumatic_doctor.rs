//! pneumatic-doctor: check a machine before a test run (browsers, enterprise policies, proxy,
//! DevTools, output folder, disk, OCR), and save a signed-in state per role.
//!
//! ```text
//! pneumatic-doctor
//! pneumatic-doctor --browser msedge --url https://ehr.test/ --out test-results
//! pneumatic-doctor policies --json
//! pneumatic-doctor signin --role nurse --url https://ehr.test/ --until-url https://ehr.test/home
//! ```

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use pneumatic::doctor::{self, DoctorOptions};
use pneumatic::signin::{self, SignInOptions, SignedIn};
use pneumatic::{Channel, Driver, LaunchOptions};

const HELP: &str = "pneumatic-doctor: check this machine before a test run.

Usage: pneumatic-doctor [options]            every check (exit code 1 if any fails)
       pneumatic-doctor policies [--json]    enterprise browser policies only
       pneumatic-doctor signin --role NAME --url URL [--until-url PREFIX | --until SELECTOR]

Checks: browsers installed and their versions; Chrome/Edge policies that block or change
automation (Group Policy, Intune, /etc/opt/*/policies) and what to set instead; proxy
settings; that a browser starts and runs a page over DevTools; write access and free space in
the output folder; the Windows OCR engine; the account the run uses.

Options:
  --browser CHANNEL  chrome, msedge, chromium... (default: what tests auto-detect)
  --executable PATH  browser binary
  --url URL          the application's address, checked against URL policies
  --out DIR          the test output folder (default test-results)
  --all-browsers     start every browser found, not only the one tests use
  --headed           start the browser with a window (default headless)
  --no-sandbox       Chrome's --no-sandbox (root in a container, Ubuntu CI runners)
  --no-launch        do not start a browser
  --json             print JSON instead of text

signin: open a browser window at URL, wait while a person signs in as ROLE (single sign-on,
multi-factor and all), then save cookies and storage to auth/ROLE.json for tests to reuse
(pneumatic::signin::open_as). Pneumatic never types the password.
  --role NAME           role name, also the file name (nurse, pharmacist, admin...)
  --url URL             the application's address
  --until-url PREFIX    signed in once the address starts with PREFIX
  --until SELECTOR      signed in once SELECTOR is visible
                        (neither: press Enter in this console when signed in)
  --dir DIR             where to save (default auth)
  --timeout SECONDS     how long to wait (default 600)
  --browser, --executable as above
  --auth-server-allowlist HOSTS   hosts that may use Windows sign-in (Kerberos/NTLM)
";

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "-h" || a == "--help") {
        print!("{HELP}");
        return Ok(());
    }
    let rt = tokio::runtime::Runtime::new()?;
    match args.first().map(String::as_str) {
        Some("policies") => policies(&args[1..]),
        Some("signin") => rt.block_on(signin_cmd(&args[1..])),
        _ => {
            let code = rt.block_on(check_cmd(&args))?;
            std::process::exit(code);
        }
    }
}

fn value<'a>(args: &'a [String], i: &mut usize, flag: &str) -> Result<&'a str> {
    *i += 1;
    args.get(*i)
        .map(String::as_str)
        .ok_or_else(|| anyhow!("{flag} needs a value"))
}

async fn check_cmd(args: &[String]) -> Result<i32> {
    let mut o = DoctorOptions::default();
    let mut json = false;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "--browser" => o.channel = Some(Channel::parse(value(args, &mut i, a)?)?),
            "--executable" => o.executable = Some(PathBuf::from(value(args, &mut i, a)?)),
            "--url" => o.url = Some(value(args, &mut i, a)?.to_string()),
            "--out" => o.out = PathBuf::from(value(args, &mut i, a)?),
            "--all-browsers" => o.all_browsers = true,
            "--headed" => o.headless = false,
            "--no-sandbox" => o.no_sandbox = true,
            "--no-launch" => o.launch = false,
            "--json" => json = true,
            other => bail!("unknown option {other} (see --help)"),
        }
        i += 1;
    }
    let report = doctor::run(&o).await;
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print!("{}", report.render());
    }
    Ok(report.exit_code())
}

fn policies(args: &[String]) -> Result<()> {
    let report = pneumatic::policy::check(None);
    if args.iter().any(|a| a == "--json") {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print!("{}", report.render());
        println!("read: {}", report.sources.join(", "));
    }
    Ok(())
}

async fn signin_cmd(args: &[String]) -> Result<()> {
    let mut role = None;
    let mut url = None;
    let mut until = SignedIn::Enter;
    let mut dir = PathBuf::from(signin::DEFAULT_DIR);
    let mut timeout = Duration::from_secs(600);
    let mut launch = LaunchOptions {
        headless: false,
        ..Default::default()
    };
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "--role" => role = Some(value(args, &mut i, a)?.to_string()),
            "--url" => url = Some(value(args, &mut i, a)?.to_string()),
            "--until-url" => until = SignedIn::UrlStartsWith(value(args, &mut i, a)?.into()),
            "--until" => until = SignedIn::Visible(value(args, &mut i, a)?.into()),
            "--dir" => dir = PathBuf::from(value(args, &mut i, a)?),
            "--timeout" => {
                timeout = Duration::from_secs(
                    value(args, &mut i, a)?
                        .parse()
                        .map_err(|_| anyhow!("--timeout takes seconds"))?,
                )
            }
            "--browser" => launch.channel = Some(Channel::parse(value(args, &mut i, a)?)?),
            "--executable" => launch.executable = Some(PathBuf::from(value(args, &mut i, a)?)),
            "--auth-server-allowlist" => {
                launch.auth_server_allowlist = vec![value(args, &mut i, a)?.to_string()]
            }
            other => bail!("unknown option {other} (see --help)"),
        }
        i += 1;
    }
    let role = role.ok_or_else(|| anyhow!("signin needs --role NAME"))?;
    let url = url.ok_or_else(|| anyhow!("signin needs --url URL"))?;
    let mut o = SignInOptions::new(&role, &url, until);
    o.dir = dir;
    o.timeout = timeout;
    signin::state_path(&o.dir, &o.role)?;
    let driver = Driver::launch(launch).await?;
    eprintln!("Sign in as `{role}` in the browser window that opened.");
    let saved = signin::sign_in_and_save(&driver, &o).await;
    let _ = driver.close().await;
    let saved = saved?;
    println!(
        "saved {} ({}). It holds live session tokens: keep it out of git and off shared drives.",
        saved.path.display(),
        saved.summary
    );
    Ok(())
}
