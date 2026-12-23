//! pneumatic-codegen: open a browser window, record what you click and type, and write a Rust
//! test for the `pneumatic_test` runner.
//!
//! ```text
//! pneumatic-codegen http://127.0.0.1:8080/ --out tests/recorded.rs
//! ```
//!
//! The script is rewritten after every step, so closing the window or pressing Ctrl+C keeps
//! everything recorded so far. Password fields and values that look like personal data are
//! replaced with environment variable reads. Drags (HTML5 drag and drop, and pointer drags of
//! sortable lists and sliders) and file uploads are recorded too; an upload keeps only the file
//! names, read in the test from an uploads folder (`--upload-dir`, default `fixtures/uploads`).
//!
//! `--convert FILE` turns a Selenium IDE project (`.side`) or a `playwright codegen` script
//! (Python, JavaScript or TypeScript) into the same kind of test, without opening a browser.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use chromiumoxide::cdp::js_protocol::runtime::{AddBindingParams, EventBindingCalled};
use futures::StreamExt;
use pneumatic::codegen::{self, Action, RECORDER_JS};
use pneumatic::{Channel, Driver, LaunchOptions};

const HELP: &str = "pneumatic-codegen: record clicks, typing, drags and uploads into a Rust test
(pneumatic_test).

Usage: pneumatic-codegen URL [options]
       pneumatic-codegen --convert FILE [options]

Options:
  --out FILE        where to write the test (default: print it when done)
  --name NAME       test name (default: recorded)
  --browser CHANNEL chrome, msedge or chromium (default: auto-detect a browser with a window)
  --executable PATH browser binary
  --viewport WxH    window size (default 1280x720)
  --upload-dir DIR  folder the test reads uploaded files from (default fixtures/uploads); only
                    the names of the files you pick are recorded, so copy test files there

Converting (no browser is opened):
  --convert FILE    a Selenium IDE project (.side) or a script written by `playwright codegen`
                    (.py, .js, .ts); steps it cannot translate become TODO comments
  --base-url URL    write addresses under URL relative to it (a .side file's own URL is the
                    default)
  --test NAME       convert only this test (default: every test in the file)
";

#[tokio::main]
async fn main() -> Result<()> {
    let mut url = None;
    let mut out: Option<PathBuf> = None;
    let mut name = "recorded".to_string();
    let mut convert: Option<PathBuf> = None;
    let mut base_url: Option<String> = None;
    let mut only: Option<String> = None;
    let mut upload_dir = codegen::UPLOAD_DIR.to_string();
    let mut opts = LaunchOptions {
        headless: false,
        ..Default::default()
    };
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let mut val = |n: &str| args.next().ok_or_else(|| anyhow!("{n} needs a value"));
        match a.as_str() {
            "--out" => out = Some(PathBuf::from(val("--out")?)),
            "--name" => name = val("--name")?,
            "--convert" => convert = Some(PathBuf::from(val("--convert")?)),
            "--base-url" => base_url = Some(val("--base-url")?),
            "--test" => only = Some(val("--test")?),
            "--upload-dir" => upload_dir = val("--upload-dir")?.replace('\\', "/"),
            "--browser" | "--channel" => opts.channel = Some(Channel::parse(&val("--browser")?)?),
            "--executable" => opts.executable = Some(PathBuf::from(val("--executable")?)),
            "--viewport" => {
                let v = val("--viewport")?;
                let (w, h) = v.split_once('x').ok_or_else(|| anyhow!("--viewport WxH"))?;
                opts.viewport = (w.parse()?, h.parse()?);
            }
            "-h" | "--help" => {
                print!("{HELP}");
                return Ok(());
            }
            s if !s.starts_with('-') && url.is_none() => url = Some(s.to_string()),
            other => bail!("unknown option {other}\n\n{HELP}"),
        }
    }
    if let Some(file) = convert {
        return convert_file(&file, out.as_deref(), base_url, only.as_deref());
    }
    let Some(url) = url else {
        bail!("give the start URL\n\n{HELP}");
    };
    opts.timeout = Duration::from_secs(60);

    let driver = Driver::launch(opts).await?;
    let tab = driver.new_tab().await?;
    let page = tab.page().clone();
    let mut events = page.event_listener::<EventBindingCalled>().await?;
    page.execute(AddBindingParams::new("__pneumaticRecord"))
        .await?;
    page.evaluate_on_new_document(pneumatic::tab::pneumatic_js())
        .await?;
    page.evaluate_on_new_document(RECORDER_JS).await?;
    tab.goto(&url).await?;

    let raw: Arc<Mutex<Vec<Action>>> = Arc::default();
    let write = |raw: &[Action]| -> Result<String> {
        let code = codegen::generate(&url, &codegen::coalesce(raw), &name);
        if let Some(p) = &out {
            if let Some(d) = p.parent().filter(|d| !d.as_os_str().is_empty()) {
                std::fs::create_dir_all(d)?;
            }
            std::fs::write(p, &code)?;
        }
        Ok(code)
    };
    eprintln!(
        "Recording. Use the browser window; press Ctrl+C here (or close the window) to finish.\n\
         Add checks with the toolbar at the top of the page: Text, Visible or Value, then click\n\
         the element; Title checks the page title."
    );
    write(&raw.lock().unwrap())?;
    loop {
        tokio::select! {
            ev = events.next() => {
                let Some(ev) = ev else { break };
                if ev.name != "__pneumaticRecord" {
                    continue;
                }
                match serde_json::from_str::<Action>(&ev.payload) {
                    Ok(mut a) => {
                        if a.action == "upload" {
                            codegen::upload_from(&mut a, &upload_dir);
                        }
                        eprintln!("  {} {}", a.action, a.selector.as_deref().unwrap_or(""));
                        if a.action == "upload" && !a.values.is_empty() {
                            eprintln!(
                                "    put {} in {upload_dir} for the test",
                                a.values.join(", ")
                            );
                        }
                        let mut g = raw.lock().unwrap();
                        g.push(a);
                        write(&g)?;
                    }
                    Err(e) => eprintln!("  (ignored a malformed step: {e})"),
                }
            }
            _ = tokio::signal::ctrl_c() => break,
            _ = tokio::time::sleep(Duration::from_secs(1)) => {
                // the user closed the window
                if page.url().await.is_err() {
                    break;
                }
            }
        }
    }
    let code = write(&raw.lock().unwrap())?;
    match &out {
        Some(p) => eprintln!("Wrote {}", p.display()),
        None => println!("{code}"),
    }
    let _ = driver.close().await;
    Ok(())
}

fn convert_file(
    file: &std::path::Path,
    out: Option<&std::path::Path>,
    base_url: Option<String>,
    only: Option<&str>,
) -> Result<()> {
    let text = std::fs::read_to_string(file)
        .map_err(|e| anyhow!("cannot read {}: {e}", file.display()))?;
    let mut conv = codegen::convert::convert_file(file, &text)?;
    if let Some(n) = only {
        let want = codegen::sanitize_ident(n);
        conv.tests
            .retain(|t| t.name == n || codegen::sanitize_ident(&t.name) == want);
        if conv.tests.is_empty() {
            bail!("no test named `{n}` in {}", file.display());
        }
    }
    if conv.tests.is_empty() {
        bail!("no test steps found in {}", file.display());
    }
    let base = base_url.or_else(|| conv.base_url.clone());
    let tests: Vec<codegen::TestSteps> = conv
        .tests
        .iter()
        .map(|t| codegen::TestSteps {
            name: &t.name,
            start_url: &t.start_url,
            steps: &t.steps,
        })
        .collect();
    let code = codegen::generate_suite(&tests, base.as_deref());
    let file_name = file
        .file_name()
        .map(|n| n.to_string_lossy())
        .unwrap_or_default();
    let code = code.replacen(
        "Recorded with pneumatic-codegen.",
        &format!("Converted with pneumatic-codegen from {file_name}."),
        1,
    );
    match out {
        Some(p) => {
            if let Some(d) = p.parent().filter(|d| !d.as_os_str().is_empty()) {
                std::fs::create_dir_all(d)?;
            }
            std::fs::write(p, &code)?;
            eprintln!(
                "Wrote {} ({} test{})",
                p.display(),
                tests.len(),
                if tests.len() == 1 { "" } else { "s" }
            );
        }
        None => print!("{code}"),
    }
    for (test, var, step) in conv.secrets() {
        eprintln!("  {test}: set {var} for `{step}` (the original value is not written)");
    }
    let todos = conv.todos();
    if !todos.is_empty() {
        eprintln!(
            "  {} step{} left as TODO comments:",
            todos.len(),
            if todos.len() == 1 { "" } else { "s" }
        );
        for (test, text) in todos {
            eprintln!("    {test}: {text}");
        }
    }
    Ok(())
}
