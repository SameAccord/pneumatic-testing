//! pneumatic-drill: resilience drills from a JSON file (see `src/resilience/mod.rs` and
//! docs/resilience.md).
//!
//! ```text
//! pneumatic-drill run     DRILL.json [--only REGEX] [--out DIR] [--allow-disruptive] [--headed]
//!                    [--no-shift] [--no-restore]
//! pneumatic-drill faults  DRILL.json [--only REGEX] [--out DIR] [--allow-disruptive] [--headed]
//! pneumatic-drill shift   DRILL.json [--hours H] [--speed S] [--out DIR] [--headed]
//! pneumatic-drill restore DRILL.json --allow-disruptive [--out DIR]
//! pneumatic-drill check   DRILL.json
//! pneumatic-drill proxy   --listen ADDR --upstream HOST:PORT [--control ADDR] [--token-env VAR]
//! pneumatic-drill fault   CONTROL_URL status|clear|'{"action":"blackhole","for":"30s"}' [--token-env VAR]
//! ```
//!
//! `run` does every part the file has: the fault scenarios, then the shift, then the restore.
//! Reports (`report.md`, `report.json`, `junit.xml`, `report.html`, `shift.csv`) go to `--out`
//! (default `drill-results/<drill name>`); the Markdown also goes to stdout.
//!
//! Exit code: 0 passed (skipped parts included), 1 something failed, 2 something could not
//! run or the file is invalid.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context as _, Result, bail};
use pneumatic::resilience::{
    self, Drill, DrillReport, RunOptions,
    proxy::{self, FaultProxy},
    report::slug,
};

const USAGE: &str = "usage:
  pneumatic-drill run     DRILL.json [--only REGEX] [--out DIR] [--allow-disruptive] [--headed] [--no-shift] [--no-restore]
  pneumatic-drill faults  DRILL.json [--only REGEX] [--out DIR] [--allow-disruptive] [--headed]
  pneumatic-drill shift   DRILL.json [--hours H] [--speed S] [--out DIR] [--headed]
  pneumatic-drill restore DRILL.json --allow-disruptive [--out DIR]
  pneumatic-drill check   DRILL.json
  pneumatic-drill proxy   --listen ADDR --upstream HOST:PORT [--control ADDR] [--token-env VAR]
  pneumatic-drill fault   CONTROL_URL status|clear|FAULT_JSON [--token-env VAR]";

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("PNEUMATIC_LOG")
                .unwrap_or_else(|_| "pneumatic=info,warn".into()),
        )
        .with_writer(std::io::stderr)
        .init();
    std::process::exit(match run().await {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e:#}");
            2
        }
    });
}

#[derive(Default)]
struct Args {
    file: Option<PathBuf>,
    only: Option<String>,
    out: Option<PathBuf>,
    allow_disruptive: bool,
    headed: bool,
    no_shift: bool,
    no_restore: bool,
    hours: Option<f64>,
    speed: Option<f64>,
    listen: Option<String>,
    upstream: Option<String>,
    control: Option<String>,
    token_env: Option<String>,
    rest: Vec<String>,
}

fn parse(mut it: impl Iterator<Item = String>) -> Result<Args> {
    let mut a = Args::default();
    while let Some(x) = it.next() {
        let mut val = |name: &str| {
            it.next()
                .with_context(|| format!("{name} needs a value\n{USAGE}"))
        };
        match x.as_str() {
            "--only" => a.only = Some(val("--only")?),
            "--out" => a.out = Some(val("--out")?.into()),
            "--allow-disruptive" => a.allow_disruptive = true,
            "--headed" => a.headed = true,
            "--no-shift" => a.no_shift = true,
            "--no-restore" => a.no_restore = true,
            "--hours" => a.hours = Some(val("--hours")?.parse().context("--hours")?),
            "--speed" => a.speed = Some(val("--speed")?.parse().context("--speed")?),
            "--listen" => a.listen = Some(val("--listen")?),
            "--upstream" => a.upstream = Some(val("--upstream")?),
            "--control" => a.control = Some(val("--control")?),
            "--token-env" => a.token_env = Some(val("--token-env")?),
            "-h" | "--help" => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            s if s.starts_with("--") => bail!("unknown option {s}\n{USAGE}"),
            _ if a.file.is_none() && a.rest.is_empty() => a.file = Some(x.into()),
            _ => a.rest.push(x),
        }
    }
    Ok(a)
}

fn token(a: &Args) -> Result<Option<String>> {
    match &a.token_env {
        Some(v) => proxy::token_from_env(v).map(Some),
        None => Ok(None),
    }
}

async fn run() -> Result<i32> {
    let mut argv = std::env::args().skip(1);
    let Some(cmd) = argv.next() else {
        eprintln!("{USAGE}");
        return Ok(2);
    };
    let a = parse(argv)?;
    match cmd.as_str() {
        "proxy" => return serve_proxy(&a).await,
        "fault" => return send_fault(&a).await,
        "-h" | "--help" | "help" => {
            println!("{USAGE}");
            return Ok(0);
        }
        _ => {}
    }

    let file = a
        .file
        .clone()
        .with_context(|| format!("no drill file\n{USAGE}"))?;
    let mut drill = Drill::load(&file)?;
    if cmd == "check" {
        println!(
            "{}: {} scenario(s){}{}",
            drill.name,
            drill.scenarios.len(),
            if drill.shift.is_some() {
                ", a shift"
            } else {
                ""
            },
            if drill.restore.is_some() {
                ", a restore drill"
            } else {
                ""
            }
        );
        for s in &drill.scenarios {
            println!(
                "- {}: {}{}",
                s.name,
                s.fault.describe(),
                if s.fault.is_disruptive() {
                    " (needs --allow-disruptive)"
                } else {
                    ""
                }
            );
        }
        return Ok(0);
    }
    if let Some(s) = drill.shift.as_mut() {
        if let Some(h) = a.hours {
            s.hours = h;
        }
        if let Some(v) = a.speed {
            s.speed = v;
        }
        s.validate()?;
    }
    let out = a
        .out
        .clone()
        .unwrap_or_else(|| PathBuf::from("drill-results").join(slug(&drill.name)));
    let opts = RunOptions {
        allow_disruptive: a.allow_disruptive,
        headless: !a.headed,
        only: a
            .only
            .as_deref()
            .map(regex::Regex::new)
            .transpose()
            .context("--only")?,
        out_dir: Some(out.clone()),
        no_sandbox: std::env::var_os("PNEUMATIC_NO_SANDBOX").is_some(),
    };

    tokio::spawn(async {
        for _ in 0..2 {
            if tokio::signal::ctrl_c().await.is_err() {
                return;
            }
            if resilience::stop_requested() {
                eprintln!("stopped at once: check the systems the drill was working on");
                std::process::exit(130);
            }
            eprintln!(
                "stopping: putting everything back first (Ctrl+C again to leave it as it is)"
            );
            resilience::request_stop();
        }
    });
    let mut rep = DrillReport::new(&drill);
    match cmd.as_str() {
        "run" => {
            rep.scenarios = resilience::run_scenarios(&drill, &opts).await?;
            if !a.no_shift
                && !resilience::stop_requested()
                && let Some(s) = &drill.shift
            {
                rep.shift = Some(resilience::shift::run(&drill, s, &opts).await?);
            }
            if !a.no_restore
                && !resilience::stop_requested()
                && let Some(r) = &drill.restore
            {
                rep.restore = Some(resilience::restore::run(&drill, r, &opts).await);
            }
        }
        "faults" => rep.scenarios = resilience::run_scenarios(&drill, &opts).await?,
        "shift" => {
            let s = drill
                .shift
                .as_ref()
                .context("the drill file has no `shift` section")?;
            eprintln!(
                "running {:.1} h of page time at {}x: about {}",
                s.hours,
                s.speed,
                pneumatic::dbcheck::fmt_duration(s.real_duration())
            );
            rep.shift = Some(resilience::shift::run(&drill, s, &opts).await?);
        }
        "restore" => {
            let r = drill
                .restore
                .as_ref()
                .context("the drill file has no `restore` section")?;
            rep.restore = Some(resilience::restore::run(&drill, r, &opts).await);
        }
        other => bail!("unknown command {other}\n{USAGE}"),
    }
    rep.finish();
    print!("{}", rep.markdown());
    rep.write_all(&out)?;
    eprintln!("reports in {}", out.display());
    Ok(rep.exit_code())
}

async fn serve_proxy(a: &Args) -> Result<i32> {
    let listen = a.listen.as_deref().context("proxy needs --listen")?;
    let upstream = a.upstream.as_deref().context("proxy needs --upstream")?;
    let p = Arc::new(FaultProxy::start(listen, upstream).await?);
    eprintln!("forwarding {} -> {upstream}", p.addr());
    let _control = match &a.control {
        Some(c) => {
            let tok = token(a)?;
            let (addr, task) = proxy::serve_control(c, p.clone(), tok).await?;
            eprintln!("control port http://{addr} (GET /status, POST /fault, POST /clear)");
            Some(task)
        }
        None => None,
    };
    tokio::signal::ctrl_c().await?;
    eprintln!("stopping: {}", serde_json::to_string(&p.status())?);
    Ok(0)
}

async fn send_fault(a: &Args) -> Result<i32> {
    let url = a
        .file
        .as_ref()
        .map(|p| p.to_string_lossy().to_string())
        .context("fault needs the proxy's control URL")?;
    let what = a.rest.first().map(String::as_str).unwrap_or("status");
    let tok = token(a)?;
    let st = match what {
        "status" => proxy::control(&url, "GET", "/status", None, tok.as_deref()).await?,
        "clear" => proxy::control(&url, "POST", "/clear", None, tok.as_deref()).await?,
        json => {
            let req: proxy::FaultRequest = serde_json::from_str(json)
                .context("the fault must be JSON such as {\"action\":\"cut\"}")?;
            proxy::control(
                &url,
                "POST",
                "/fault",
                Some(&serde_json::to_string(&req)?),
                tok.as_deref(),
            )
            .await?
        }
    };
    println!("{}", serde_json::to_string_pretty(&st)?);
    Ok(0)
}
