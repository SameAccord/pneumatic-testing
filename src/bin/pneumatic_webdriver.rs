//! pneumatic-webdriver: a W3C WebDriver (HTTP) server backed by pneumatic, so Selenium suites
//! run on it unchanged.
//!
//! ```text
//! pneumatic-webdriver --port 4444
//! # Python: webdriver.Remote("http://127.0.0.1:4444", options=ChromeOptions())
//! ```

use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use pneumatic::Channel;
use pneumatic::webdriver::{ServerDefaults, serve};

const HELP: &str =
    "pneumatic-webdriver: a W3C WebDriver server for Chrome and Edge, backed by pneumatic.

Usage: pneumatic-webdriver [options]

Options:
  --port N              port to listen on (default 4444; 0 picks a free one)
  --host ADDR           address to listen on (default 127.0.0.1)
  --allow-remote        needed to listen on anything but loopback: a WebDriver client can
                        start browsers and run scripts on this machine, and there is no
                        password: let only the test machines reach the port
  --allow-client-binary let sessions name the browser program to run (the `binary` option).
                        Always allowed on loopback without --browser; elsewhere it lets any
                        client run any program on this machine
  --browser CHANNEL     use this browser for every session, whatever the client asks
                        (chrome, msedge, chromium, chrome-beta...)
  --headless            run every session headless
  --action-timeout MS   how long clicks and typing wait for their element (default 5000;
                        a session can set pneumatic:options.actionTimeout)

Logs go to stderr; RUST_LOG=pneumatic=debug shows every request.
See docs/webdriver.md for the supported commands.
";

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "pneumatic=info,pneumatic_webdriver=info".into()),
        )
        .with_writer(std::io::stderr)
        .init();
    let mut port: u16 = 4444;
    let mut host = "127.0.0.1".to_string();
    let mut allow_remote = false;
    let mut allow_client_binary = false;
    let mut defaults = ServerDefaults::default();
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let (flag, inline) = match a.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f.to_string(), Some(v.to_string())),
            _ => (a.clone(), None),
        };
        let mut val = |n: &str| {
            inline
                .clone()
                .or_else(|| args.next())
                .ok_or_else(|| anyhow!("{n} needs a value"))
        };
        match flag.as_str() {
            "--port" => port = val("--port")?.parse()?,
            "--host" => host = val("--host")?,
            "--allow-remote" => allow_remote = true,
            "--allow-client-binary" => allow_client_binary = true,
            "--browser" | "--channel" => {
                defaults.force_channel = Some(Channel::parse(&val("--browser")?)?)
            }
            "--headless" => defaults.force_headless = true,
            "--action-timeout" => {
                defaults.action_timeout =
                    Some(Duration::from_millis(val("--action-timeout")?.parse()?))
            }
            "-h" | "--help" => {
                print!("{HELP}");
                return Ok(());
            }
            other => bail!("unknown option {other}\n\n{HELP}"),
        }
    }
    let addr = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    let loopback = matches!(host.as_str(), "127.0.0.1" | "localhost" | "::1" | "[::1]");
    if !loopback && !allow_remote {
        bail!(
            "--host {host} would let other machines start browsers and run scripts here; add --allow-remote if that is what you want"
        );
    }
    defaults.refuse_client_binary =
        !allow_client_binary && (!loopback || defaults.force_channel.is_some());
    let (bound, server, task) = serve(&addr, defaults).await?;
    // the line tools wait for
    println!("pneumatic-webdriver listening on http://{bound}");
    tokio::select! {
        r = task => { r?; }
        _ = tokio::signal::ctrl_c() => {}
    }
    eprintln!("pneumatic-webdriver: closing sessions");
    server.shutdown().await;
    Ok(())
}
