//! The `browser` check: start a headless browser (Chrome, Edge or the headless shell, or
//! Firefox), run a few steps (sign in, open a screen, check what it shows), optionally run the
//! passive scans, then close the browser. Nothing stays running between checks; peak memory is
//! reported so you can see what the check costs the server.

use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde_json::json;

use super::config::{BrowserCheck, Check, Config, Step};
use super::{Outcome, Problems, Status};
use crate::blazor::BlazorWait;
use crate::channel::Channel;
use crate::driver::{BlockOptions, Driver, LaunchOptions};
use crate::error::ErrorKind;
use crate::expect::{Cond, TextMatch, expect, expect_page};
use crate::firefox::{Firefox, FirefoxTab};
use crate::scans::{self, ScanFinding, ScanKind, ScanOptions};
use crate::security::Severity;
use crate::tab::{State, Tab};
use crate::watchdog::{TestUsage, Watchdog};

/// Which browser engine runs the check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Engine {
    /// Chrome, Edge, Chromium or the headless shell, over DevTools
    Chromium(Option<Channel>),
    /// Firefox, over WebDriver BiDi
    Firefox,
}

/// `executable` wins (a Firefox binary means Firefox), then the check's `browser`, then
/// `defaults.browser`.
fn engine(cfg: &Config, b: &BrowserCheck) -> Result<Engine> {
    if let Some(exe) = &b.executable {
        return Ok(if crate::firefox::is_firefox(&exe.to_string_lossy()) {
            Engine::Firefox
        } else {
            Engine::Chromium(None)
        });
    }
    match b.browser.as_deref().or(cfg.defaults.browser.as_deref()) {
        Some(s) if crate::firefox::is_firefox(s.trim()) => Ok(Engine::Firefox),
        Some(s) if !s.trim().is_empty() => Ok(Engine::Chromium(Some(Channel::parse(s)?))),
        _ => Ok(Engine::Chromium(None)),
    }
}

/// The tab the steps run in, whichever engine opened it.
#[derive(Clone, Copy)]
enum Page<'a> {
    Chromium(&'a Tab),
    Firefox(&'a FirefoxTab),
}

/// What one browser session gave back.
struct Session {
    /// The browser's version as it reports it (`159.0.8154.59`), when known
    version: Option<String>,
    steps: std::result::Result<(), (usize, anyhow::Error)>,
    flow_ms: u64,
    findings: Vec<ScanFinding>,
    url: String,
    launch_ms: u64,
    close_ms: u64,
    usage: Option<TestUsage>,
}

fn blazor_wait(b: &BrowserCheck) -> Result<Option<BlazorWait>> {
    Ok(
        match b.blazor.as_deref().map(str::to_ascii_lowercase).as_deref() {
            None | Some("") | Some("off") | Some("none") => None,
            Some("server") => Some(BlazorWait::default()),
            Some("wasm") | Some("webassembly") => Some(BlazorWait::webassembly()),
            Some(o) => bail!("blazor: {o:?}: use server, wasm or off"),
        },
    )
}

fn block(list: &[String]) -> Result<BlockOptions> {
    let mut b = BlockOptions::default();
    for x in list {
        match x.to_ascii_lowercase().as_str() {
            "images" | "image" => b.images = true,
            "fonts" | "font" => b.fonts = true,
            "media" => b.media = true,
            "stylesheets" | "css" => b.stylesheets = true,
            o => bail!("block: {o:?}: use images, fonts, media or stylesheets"),
        }
    }
    Ok(b)
}

fn state(s: Option<&str>) -> Result<State> {
    Ok(match s.unwrap_or("visible").to_ascii_lowercase().as_str() {
        "visible" => State::Visible,
        "hidden" => State::Hidden,
        "attached" => State::Attached,
        "detached" => State::Detached,
        "enabled" => State::Enabled,
        "editable" => State::Editable,
        o => bail!("state {o:?}: use visible, hidden, attached, detached, enabled or editable"),
    })
}

pub async fn check(cfg: &Config, c: &Check, b: &BrowserCheck) -> Result<Outcome> {
    let fail_on = Severity::parse(&b.fail_on)
        .with_context(|| format!("fail_on {:?}: use info, low, medium or high", b.fail_on))?;
    let warn_on = Severity::parse(&b.warn_on)
        .with_context(|| format!("warn_on {:?}: use info, low, medium or high", b.warn_on))?;
    let kinds: Vec<ScanKind> = if b.scans.is_empty() {
        Vec::new()
    } else {
        ScanKind::parse_list(&b.scans.join(","))?
    };
    let engine = engine(cfg, b)?;
    let pin = b
        .browser_version
        .as_deref()
        .or(cfg.defaults.browser_version.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(p) = pin {
        check_pin(p)?;
        if engine == Engine::Firefox {
            bail!("browser_version: Chrome, Edge and the headless shell only, not Firefox");
        }
    }
    let single_process = b.single_process.unwrap_or(cfg.defaults.single_process);
    if engine == Engine::Firefox {
        if !kinds.is_empty() {
            bail!(
                "scans: the passive scans need Chrome or Edge; remove `scans` or the Firefox browser"
            );
        }
        if b.single_process == Some(true) {
            bail!(
                "single_process: Chrome, Edge and the headless shell only; Firefox has no such mode"
            );
        }
    }
    let blazor = blazor_wait(b)?;
    let freeze = match b.freeze_timeout.map(|d| d.0) {
        None => Some(Duration::from_secs(15)),
        Some(d) if d.is_zero() => None,
        Some(d) => Some(d),
    };
    let opts = LaunchOptions {
        executable: b.executable.clone(),
        channel: match engine {
            Engine::Chromium(c) => c,
            Engine::Firefox => None,
        },
        headless: true,
        timeout: b
            .step_timeout
            .map(|d| d.0)
            .unwrap_or(Duration::from_secs(15)),
        block: block(&b.block)?,
        memory_saver: true,
        // a `defaults.single_process` meant for Chrome does not stop Firefox checks
        single_process: single_process && engine != Engine::Firefox,
        ignore_https_errors: !b.tls_verify.unwrap_or(cfg.defaults.tls_verify),
        blazor: blazor.clone(),
        freeze_timeout: freeze,
        page_freeze_timeout: freeze,
        ..Default::default()
    };

    let s = match engine {
        Engine::Chromium(_) => chromium_session(cfg, c, b, opts, &kinds, blazor.as_ref()).await?,
        Engine::Firefox => firefox_session(cfg, c, b, opts, blazor.as_ref()).await?,
    };
    let Session {
        version,
        steps: step_result,
        flow_ms,
        findings,
        url,
        launch_ms,
        close_ms,
        usage,
    } = s;

    let mut p = Problems::default();
    if let Err((i, e)) = &step_result {
        p.fail(format!("step {} failed: {e:#}", i + 1));
    }
    let failing: Vec<_> = findings
        .iter()
        .filter(|f| f.finding.severity >= fail_on)
        .collect();
    let warning: Vec<_> = findings
        .iter()
        .filter(|f| f.finding.severity >= warn_on && f.finding.severity < fail_on)
        .collect();
    let ids = |v: &[&scans::ScanFinding]| {
        v.iter()
            .take(5)
            .map(|f| f.finding.id.clone())
            .collect::<Vec<_>>()
            .join(", ")
    };
    if !failing.is_empty() {
        p.fail(format!(
            "{} scan finding(s) at or above {}: {}",
            failing.len(),
            b.fail_on,
            ids(&failing)
        ));
    }
    if !warning.is_empty() {
        p.warn(format!(
            "{} scan finding(s) at or above {}: {}",
            warning.len(),
            b.warn_on,
            ids(&warning)
        ));
    }
    if let Some(pin) = pin {
        match &version {
            Some(v) if !version_matches(pin, v) => p.warn(format!(
                "browser {v} is not the pinned version {pin} (browser_version): the browser was \
                 updated, or another one was found"
            )),
            Some(_) => {}
            None => p.warn(format!(
                "could not read the browser's version to compare with {pin} (browser_version)"
            )),
        }
    }
    p.timing(flow_ms, b.warn_ms, b.max_ms);
    let (status, mut message) = p.finish(
        c.on_fail,
        format!(
            "{} step(s) passed in {flow_ms} ms (browser start {launch_ms} ms)",
            b.steps.len() + usize::from(b.url.is_some())
        ),
    );
    if let Some(u) = &usage
        && status == Status::Ok
    {
        message.push_str(&format!(", peak {:.0} MB", u.peak_total_mb));
    }
    Ok(Outcome::new(status, message).with(json!({
        "engine": match engine {
            Engine::Chromium(_) if single_process => "chromium-single-process",
            Engine::Chromium(_) => "chromium",
            Engine::Firefox => "firefox",
        },
        "browser_version": version,
        "url": url.split(['?', '#']).next().unwrap_or(""),
        "flow_ms": flow_ms,
        "launch_ms": launch_ms,
        "close_ms": close_ms,
        "peak_mb": usage.as_ref().map(|u| u.peak_total_mb),
        "browser_processes": usage.as_ref().map(|u| u.peak_browser_processes),
        "findings": findings.iter().map(|f| json!({
            "scan": f.scan, "id": f.finding.id, "severity": f.finding.severity, "title": f.finding.title,
        })).collect::<Vec<_>>(),
    })))
}

/// Chrome, Edge or the headless shell: launch, run the steps and scans in a fresh context,
/// then always close the browser, whatever happened.
async fn chromium_session(
    cfg: &Config,
    c: &Check,
    b: &BrowserCheck,
    opts: LaunchOptions,
    kinds: &[ScanKind],
    blazor: Option<&BlazorWait>,
) -> Result<Session> {
    let t0 = Instant::now();
    let driver = Driver::launch(opts).await.context("starting the browser")?;
    let wd = Watchdog::start(driver.chrome_pid(), Duration::from_millis(250)).ok();
    if let Some(w) = &wd {
        w.begin(&c.name);
    }
    let launch_ms = t0.elapsed().as_millis() as u64;
    let version = browser_version(&driver).await;
    let result = async {
        let ctx = driver.new_context().await?;
        let tab = driver.new_tab_in(&ctx).await?;
        let flow_t = Instant::now();
        let steps = run_steps(cfg, b, Page::Chromium(&tab), blazor).await;
        let flow_ms = flow_t.elapsed().as_millis() as u64;
        let findings = if steps.is_ok() && !kinds.is_empty() {
            scans::run(&tab, kinds, &ScanOptions::default()).await
        } else {
            Vec::new()
        };
        let url = tab.url().await.unwrap_or_default();
        anyhow::Ok((steps, flow_ms, findings, url))
    }
    .await;
    let usage = wd.as_ref().map(|w| w.end());
    drop(wd);
    let close_t = Instant::now();
    let close = driver.close().await;
    let close_ms = close_t.elapsed().as_millis() as u64;
    let (steps, flow_ms, findings, url) = result?;
    if let Err(e) = close {
        tracing::warn!("closing the browser: {e:#}");
    }
    Ok(Session {
        version,
        steps,
        flow_ms,
        findings,
        url,
        launch_ms,
        close_ms,
        usage,
    })
}

/// Firefox over WebDriver BiDi: the same steps, no scans (they need DevTools).
async fn firefox_session(
    cfg: &Config,
    c: &Check,
    b: &BrowserCheck,
    opts: LaunchOptions,
    blazor: Option<&BlazorWait>,
) -> Result<Session> {
    let t0 = Instant::now();
    let ff = Firefox::launch(opts).await.context("starting Firefox")?;
    let wd = Watchdog::start(ff.pid(), Duration::from_millis(250)).ok();
    if let Some(w) = &wd {
        w.begin(&c.name);
    }
    let launch_ms = t0.elapsed().as_millis() as u64;
    let result = async {
        let ctx = ff.new_context().await?;
        let tab = ff.new_tab_in(&ctx).await?;
        let flow_t = Instant::now();
        let steps = run_steps(cfg, b, Page::Firefox(&tab), blazor).await;
        let flow_ms = flow_t.elapsed().as_millis() as u64;
        let url = tab.url().await.unwrap_or_default();
        anyhow::Ok((steps, flow_ms, url))
    }
    .await;
    let usage = wd.as_ref().map(|w| w.end());
    drop(wd);
    let close_t = Instant::now();
    let close = ff.close().await;
    let close_ms = close_t.elapsed().as_millis() as u64;
    let (steps, flow_ms, url) = result?;
    if let Err(e) = close {
        tracing::warn!("closing Firefox: {e:#}");
    }
    Ok(Session {
        version: None,
        steps,
        flow_ms,
        findings: Vec::new(),
        url,
        launch_ms,
        close_ms,
        usage,
    })
}

/// The version a Chromium browser reports (`HeadlessChrome/159.0.8154.59` gives
/// `159.0.8154.59`).
async fn browser_version(driver: &Driver) -> Option<String> {
    let v = tokio::time::timeout(Duration::from_secs(5), driver.browser().version())
        .await
        .ok()?
        .ok()?;
    version_of(&v.product)
}

fn version_of(product: &str) -> Option<String> {
    let v = product.rsplit('/').next()?.trim();
    (v.split('.').next()?.parse::<u32>().is_ok()).then(|| v.to_string())
}

/// A pin is one or more versions or version prefixes, comma-separated: `159`, `159.0.8154`.
fn check_pin(pin: &str) -> Result<()> {
    for p in pin.split(',').map(str::trim) {
        if p.is_empty()
            || !p
                .split('.')
                .all(|x| !x.is_empty() && x.bytes().all(|c| c.is_ascii_digit()))
        {
            bail!("browser_version {pin:?}: give versions like 159 or 159.0.8154, comma-separated");
        }
    }
    Ok(())
}

/// Whether `version` is one of the pinned versions, matching whole parts (`159` matches
/// `159.0.1`, not `1590.0`).
fn version_matches(pin: &str, version: &str) -> bool {
    let have: Vec<&str> = version.split('.').collect();
    pin.split(',').map(str::trim).any(|p| {
        let want: Vec<&str> = p.split('.').collect();
        want.len() <= have.len() && want.iter().zip(&have).all(|(w, h)| w == h)
    })
}

/// Run the steps; on failure, which step (0-based) and why.
async fn run_steps(
    cfg: &Config,
    b: &BrowserCheck,
    tab: Page<'_>,
    blazor: Option<&BlazorWait>,
) -> std::result::Result<(), (usize, anyhow::Error)> {
    let mut steps: Vec<Step> = Vec::new();
    if let Some(u) = &b.url {
        steps.push(Step::Goto(u.clone()));
    }
    steps.extend(b.steps.iter().cloned());
    for (i, s) in steps.iter().enumerate() {
        run_step(cfg, tab, s, blazor)
            .await
            .map_err(|e| (i, reportable(s, &e)))?;
    }
    Ok(())
}

/// A step's failure as the report may show it. Failed assertions and timeouts quote what the
/// page showed, which on a clinical screen is patient data, and the report goes to Zabbix.
/// Masking finds numbers and addresses but not names, so none of the page's text is passed
/// on, only what kind of failure it was. `PNEUMATIC_LOG=debug` prints the whole error, masked,
/// on the server itself.
fn reportable(step: &Step, e: &anyhow::Error) -> anyhow::Error {
    let what = describe(step);
    tracing::debug!("{what}: {}", super::mask_text(&format!("{e:#}")));
    let kind = crate::error::kind_of(e);
    let why = match kind {
        ErrorKind::Timeout => match crate::diagnose::diagnosis_of(e) {
            Some(d) if !d.causes.is_empty() => {
                let causes: Vec<&str> = d.causes.iter().map(|c| c.kind.label()).collect();
                format!("not met in time: {}", causes.join(", "))
            }
            _ => "not met in time".into(),
        },
        ErrorKind::PageScript => "a script on the page failed".into(),
        ErrorKind::Other => "failed".into(),
        // the browser, the connection or the checks file: no page text in these
        _ => return anyhow::anyhow!("{what}: {e:#}"),
    };
    crate::error::Error::new(
        kind,
        format!("{what}: {why} (page text is left out; PNEUMATIC_LOG=debug shows it)"),
    )
    .into()
}

/// A step as the operator wrote it, without values typed into fields.
fn describe(s: &Step) -> String {
    match s {
        Step::Goto(u) => format!("goto {u}"),
        Step::Click(x) => format!("click {x}"),
        Step::Fill { selector, .. } => format!("fill {selector}"),
        Step::Press(k) => format!("press {k}"),
        Step::Select { selector, .. } => format!("select in {selector}"),
        Step::WaitFor { selector, state } => {
            format!(
                "wait for {selector} {}",
                state.as_deref().unwrap_or("visible")
            )
        }
        Step::ExpectText { selector, .. } => format!("expect text in {selector}"),
        Step::ExpectVisible(x) => format!("expect {x} visible"),
        Step::ExpectUrl(u) => format!("expect url {u}"),
        Step::ExpectTitle(t) => format!("expect title {t}"),
        Step::WaitBlazor => "wait for Blazor".into(),
        Step::Wait(d) => format!("wait {} ms", d.0.as_millis()),
    }
}

async fn run_step(
    cfg: &Config,
    page: Page<'_>,
    s: &Step,
    blazor: Option<&BlazorWait>,
) -> Result<()> {
    match page {
        Page::Chromium(tab) => chromium_step(cfg, tab, s, blazor).await,
        Page::Firefox(tab) => firefox_step(cfg, tab, s, blazor).await,
    }
}

async fn firefox_step(
    cfg: &Config,
    tab: &FirefoxTab,
    s: &Step,
    blazor: Option<&BlazorWait>,
) -> Result<()> {
    match s {
        Step::Goto(u) => tab.goto(&cfg.url(u)?).await,
        Step::Click(x) => tab.click(x).await,
        Step::Fill { selector, value } => tab.fill(selector, value).await,
        Step::Press(k) => tab.press(k).await,
        Step::Select { selector, value } => tab.select_option(selector, &[value]).await,
        Step::WaitFor {
            selector,
            state: st,
        } => tab
            .wait_for(selector, state(st.as_deref())?)
            .await
            .map(|_| ()),
        Step::ExpectText {
            selector,
            text,
            exact,
        } => {
            let cond = if *exact {
                Cond::Text(TextMatch::Exact(text.clone()))
            } else {
                Cond::ContainsText(TextMatch::Contains(text.clone()))
            };
            tab.expect(selector, cond, false).await
        }
        Step::ExpectVisible(x) => tab.expect(x, Cond::Visible, false).await,
        Step::ExpectUrl(u) => tab.expect_url(&TextMatch::Contains(u.clone())).await,
        Step::ExpectTitle(t) => tab.expect_title(&TextMatch::Contains(t.clone())).await,
        Step::WaitBlazor => {
            let w = blazor.cloned().unwrap_or_default();
            tab.wait_for_blazor(&w).await.map(|_| ())
        }
        Step::Wait(d) => {
            tokio::time::sleep(d.0).await;
            Ok(())
        }
    }
}

async fn chromium_step(
    cfg: &Config,
    tab: &Tab,
    s: &Step,
    blazor: Option<&BlazorWait>,
) -> Result<()> {
    match s {
        Step::Goto(u) => tab.goto(&cfg.url(u)?).await,
        Step::Click(x) => tab.click(x).await,
        Step::Fill { selector, value } => tab.fill(selector, value).await,
        Step::Press(k) => tab.press(k).await,
        Step::Select { selector, value } => tab.select_option(selector, &[value]).await,
        Step::WaitFor {
            selector,
            state: st,
        } => tab
            .wait_for(selector, state(st.as_deref())?)
            .await
            .map(|_| ()),
        Step::ExpectText {
            selector,
            text,
            exact,
        } => {
            if *exact {
                expect(tab, selector)
                    .to_have_text(TextMatch::Exact(text.clone()))
                    .await
            } else {
                expect(tab, selector)
                    .to_contain_text(TextMatch::Contains(text.clone()))
                    .await
            }
        }
        Step::ExpectVisible(x) => expect(tab, x).to_be_visible().await,
        Step::ExpectUrl(u) => {
            expect_page(tab)
                .to_have_url(TextMatch::Contains(u.clone()))
                .await
        }
        Step::ExpectTitle(t) => {
            expect_page(tab)
                .to_have_title(TextMatch::Contains(t.clone()))
                .await
        }
        Step::WaitBlazor => {
            let w = blazor.cloned().unwrap_or_default();
            tab.wait_for_blazor(&w).await.map(|_| ())
        }
        Step::Wait(d) => {
            tokio::time::sleep(d.0).await;
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::monitor::config::CheckKind;

    fn parse(yaml: &str) -> (Config, BrowserCheck) {
        let cfg = Config::parse(yaml, false).unwrap();
        let CheckKind::Browser(b) = cfg.checks[0].kind.clone() else {
            panic!("not a browser check");
        };
        (cfg, b)
    }

    #[test]
    fn pinned_versions() {
        assert_eq!(
            version_of("HeadlessChrome/159.0.8154.59").as_deref(),
            Some("159.0.8154.59")
        );
        assert_eq!(
            version_of("Edg/159.0.4402.55").as_deref(),
            Some("159.0.4402.55")
        );
        assert_eq!(version_of("weird"), None);
        assert!(version_matches("159", "159.0.8154.59"));
        assert!(version_matches("158, 159.0.8154", "159.0.8154.59"));
        assert!(!version_matches("159", "160.0.1.2"));
        assert!(!version_matches("15", "159.0.1.2"));
        assert!(!version_matches("159.0.8154.59.1", "159.0.8154.59"));
        assert!(check_pin("159, 160.0").is_ok());
        assert!(check_pin("159.x").is_err());
        assert!(check_pin("").is_err());
        // a pin with Firefox is refused before anything starts
        let (cfg, b) = parse(
            "defaults:\n  browser_version: '159'\nchecks:\n  - name: a\n    kind: browser\n    browser: firefox\n    url: /\n",
        );
        assert!(engine(&cfg, &b).is_ok());
        assert_eq!(cfg.defaults.browser_version.as_deref(), Some("159"));
    }

    #[test]
    fn failed_steps_do_not_quote_the_page() {
        let step = Step::ExpectText {
            selector: "#patient".into(),
            text: "ZZTEST, MONITOR".into(),
            exact: false,
        };
        let timeout: anyhow::Error = crate::diagnose::TimeoutError {
            message: "expect(`#patient`) failed\n  actual: \"Example, Alice\"".into(),
            diagnosis: crate::diagnose::Diagnosis {
                causes: vec![crate::diagnose::Cause {
                    kind: crate::diagnose::CauseKind::ElementCovered,
                    detail: "covered by <div>Example, Alice</div>".into(),
                }],
                ..Default::default()
            },
        }
        .into();
        let shown = format!("{:#}", reportable(&step, &timeout));
        assert!(!shown.contains("Alice"), "{shown}");
        assert!(
            shown.contains("#patient") && shown.contains("element covered"),
            "{shown}"
        );

        let other = anyhow::anyhow!("select_option `#p`: options are Example, Alice");
        assert!(!format!("{:#}", reportable(&step, &other)).contains("Alice"));

        // what the network said is not page text, and says what to fix
        let nav: anyhow::Error =
            crate::error::Error::new(ErrorKind::Navigation, "net::ERR_CONNECTION_REFUSED").into();
        let shown = format!("{:#}", reportable(&Step::Goto("/".into()), &nav));
        assert_eq!(shown, "goto /: net::ERR_CONNECTION_REFUSED");
    }

    #[test]
    fn picks_the_engine() {
        let (cfg, b) = parse("checks:\n  - name: a\n    kind: browser\n    url: /\n");
        assert_eq!(engine(&cfg, &b).unwrap(), Engine::Chromium(None));

        let (cfg, b) = parse(
            "defaults:\n  browser: firefox\n  single_process: true\nchecks:\n  - name: a\n    kind: browser\n    url: /\n",
        );
        assert_eq!(engine(&cfg, &b).unwrap(), Engine::Firefox);
        assert!(cfg.defaults.single_process);

        let (cfg, b) = parse(
            "defaults:\n  browser: firefox\nchecks:\n  - name: a\n    kind: browser\n    browser: msedge\n    single_process: true\n",
        );
        assert_eq!(
            engine(&cfg, &b).unwrap(),
            Engine::Chromium(Some(Channel::Msedge))
        );
        assert_eq!(b.single_process, Some(true));

        // a binary wins over `browser`, and a Firefox binary means Firefox
        let (cfg, b) = parse(
            "checks:\n  - name: a\n    kind: browser\n    browser: chrome\n    executable: 'C:\\Program Files\\Mozilla Firefox\\firefox.exe'\n",
        );
        assert_eq!(engine(&cfg, &b).unwrap(), Engine::Firefox);
    }
}
