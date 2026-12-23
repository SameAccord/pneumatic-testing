//! Sidecar mode: attach to a browser that another tool drives (a Playwright, Selenium,
//! Cypress or Puppeteer suite) and run the passive scans on whatever it does, without changing
//! the suite. See `pneumatic-watch --cdp` and `docs/other-automation.md`.
//!
//! The watcher takes over every page as it opens, without reloading it, and records its
//! traffic. When a page's network has been quiet for a moment after some activity (a load, a
//! click that fetched data), it runs the chosen scans on the live page, keeps the new findings
//! and starts the page's record afresh. A page that closes before it could be scanned is
//! judged from its recorded traffic only, like a HAR file ([`crate::recorded`]).
//!
//! What it changes in the watched browser: nothing in the pages' network or storage. The live
//! scans run scripts in the page (the pneumatic page helpers, and axe-core when `a11y` is chosen), so
//! a `window.__pneumatic` global appears, and a scan can run while the suite acts on the page.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use chromiumoxide::cdp::browser_protocol::network::{
    EventRequestWillBeSent, EventResponseReceived,
};
use chromiumoxide::cdp::browser_protocol::page::EventFrameNavigated;
use chromiumoxide::cdp::browser_protocol::target::EventTargetCreated;
use futures::StreamExt;
use serde::Serialize;

use crate::driver::Driver;
use crate::recorded::{self, RecordedPage};
use crate::report::{TestResult, TestRun};
use crate::scans::{self, ScanFinding, ScanKind, ScanOptions};
use crate::security::Severity;
use crate::tab::Tab;

/// The scans the sidecar runs unless told otherwise: everything passive that does not inject
/// a large script or need rules.
pub const DEFAULT_SCANS: [ScanKind; 5] = [
    ScanKind::Security,
    ScanKind::Sensitive,
    ScanKind::Leaks,
    ScanKind::Overshare,
    ScanKind::Persistence,
];

#[derive(Debug, Clone)]
pub struct WatchOptions {
    pub scans: Vec<ScanKind>,
    pub scan_opts: ScanOptions,
    /// Scan a page once its network has been quiet this long after some activity.
    pub quiet: Duration,
    /// Scan a busy page (polling, streaming) at least this often while it keeps sending.
    pub max_wait: Duration,
    /// Longest one scan of one page may take.
    pub scan_timeout: Duration,
    /// How often to look for new and closed pages.
    pub poll: Duration,
    /// Write `pneumatic-watch.json`, `pneumatic-watch.md` and `pneumatic-watch.junit.xml` here after every
    /// scan, so a run that ends abruptly still leaves a report.
    pub out_dir: Option<PathBuf>,
    /// Print each new finding to stdout as it is found.
    pub print: bool,
    /// Findings at or above this severity fail the run (and the page's JUnit test case).
    pub fail_on: Option<Severity>,
    /// Only pages whose address starts with one of these (empty: every http(s) page).
    pub url_prefixes: Vec<String>,
    /// Pause each new page at its start just long enough to start recording its network (one
    /// round trip), so its first response is never missed. Off: pages are taken over as soon as
    /// they are seen, which can miss the first response of a page the suite navigates at once.
    pub hold_new_pages: bool,
}

impl Default for WatchOptions {
    fn default() -> Self {
        Self {
            scans: DEFAULT_SCANS.to_vec(),
            scan_opts: ScanOptions::default(),
            quiet: Duration::from_millis(1500),
            max_wait: Duration::from_secs(10),
            scan_timeout: Duration::from_secs(20),
            poll: Duration::from_millis(250),
            out_dir: None,
            print: false,
            fail_on: None,
            url_prefixes: Vec::new(),
            hold_new_pages: true,
        }
    }
}

/// A scan the run could not do, and why.
#[derive(Debug, Clone, Serialize)]
pub struct NotRun {
    pub scan: String,
    pub reason: String,
}

/// What a watch (or a HAR scan) found.
#[derive(Debug, Clone, Serialize, Default)]
pub struct WatchReport {
    /// `cdp http://127.0.0.1:9222` or `har session.har`
    pub source: String,
    pub scans: Vec<String>,
    pub not_run: Vec<NotRun>,
    /// Pages seen, in order, with the findings on each.
    pub pages: Vec<PageResult>,
    /// Live scans run, and how many of them could not finish (the page navigated or closed
    /// mid-scan); a page's traffic is still judged when its scan fails.
    pub scan_runs: usize,
    pub scan_errors: usize,
    /// Pages judged from recorded traffic only (they closed before a live scan).
    pub offline_pages: usize,
    #[serde(skip)]
    pub fail_on: Option<Severity>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct PageResult {
    /// As the browser had it; masked when written.
    #[serde(serialize_with = "masked_url")]
    pub url: String,
    pub findings: Vec<ScanFinding>,
}

fn masked_url<S: serde::Serializer>(url: &str, s: S) -> std::result::Result<S::Ok, S::Error> {
    s.serialize_str(&crate::trace::mask_url(
        crate::sensitive::Scanner::default_ref(),
        url,
    ))
}

impl WatchReport {
    pub fn new(source: &str, kinds: &[ScanKind], fail_on: Option<Severity>) -> Self {
        Self {
            source: source.to_string(),
            scans: kinds.iter().map(|k| k.name().to_string()).collect(),
            fail_on,
            ..Default::default()
        }
    }

    /// Every finding, page by page.
    pub fn findings(&self) -> impl Iterator<Item = &ScanFinding> {
        self.pages.iter().flat_map(|p| p.findings.iter())
    }

    /// Findings at or above the gate.
    pub fn over_gate(&self) -> Vec<&ScanFinding> {
        self.findings()
            .filter(|f| {
                self.fail_on
                    .is_some_and(|g| f.finding.severity >= g && f.finding.id != "scan-error")
            })
            .collect()
    }

    /// Add findings for a page, leaving out ones already reported for it. Returns the new ones.
    pub fn add(&mut self, url: &str, findings: Vec<ScanFinding>) -> Vec<ScanFinding> {
        let key = page_key(url);
        let i = match self.pages.iter().position(|p| page_key(&p.url) == key) {
            Some(i) => i,
            None => {
                self.pages.push(PageResult {
                    url: url.to_string(),
                    findings: Vec::new(),
                });
                self.pages.len() - 1
            }
        };
        let page = &mut self.pages[i];
        let seen: HashSet<(String, String, String)> = page
            .findings
            .iter()
            .map(|f| {
                (
                    f.scan.name().to_string(),
                    f.finding.id.clone(),
                    f.finding.evidence.clone(),
                )
            })
            .collect();
        let mut new = Vec::new();
        for f in findings {
            if f.finding.id == "scan-error" {
                continue;
            }
            let k = (
                f.scan.name().to_string(),
                f.finding.id.clone(),
                f.finding.evidence.clone(),
            );
            if seen.contains(&k)
                || new.iter().any(|n: &ScanFinding| {
                    n.scan == f.scan
                        && n.finding.id == f.finding.id
                        && n.finding.evidence == f.finding.evidence
                })
            {
                continue;
            }
            new.push(f);
        }
        page.findings.extend(new.iter().cloned());
        page.findings.sort_by(|a, b| {
            b.finding
                .severity
                .cmp(&a.finding.severity)
                .then(a.finding.id.cmp(&b.finding.id))
        });
        new
    }

    pub fn to_markdown(&self) -> String {
        let mut s = String::new();
        let total = self.findings().count();
        s.push_str(&format!("# Passive scan: {}\n\n", self.source));
        s.push_str(&format!(
            "{} page(s), {} finding(s). Scans: {}.\n\n",
            self.pages.len(),
            total,
            self.scans.join(", ")
        ));
        if self.scan_runs > 0 || self.offline_pages > 0 {
            s.push_str(&format!(
                "{} live scan(s), {} cut short by navigation or a closed page; {} page(s) judged from traffic only.\n\n",
                self.scan_runs, self.scan_errors, self.offline_pages
            ));
        }
        for n in &self.not_run {
            s.push_str(&format!("- Not run: **{}**, {}.\n", n.scan, n.reason));
        }
        if !self.not_run.is_empty() {
            s.push('\n');
        }
        if let Some(g) = self.fail_on {
            let bad = self.over_gate().len();
            s.push_str(&format!(
                "Gate: {} finding(s) at or above {}.\n\n",
                bad,
                g.label()
            ));
        }
        let esc = |t: &str| t.replace('|', "\\|").replace('\n', " ");
        for p in &self.pages {
            s.push_str(&format!(
                "## {}\n\n",
                esc(&crate::trace::mask_url(
                    crate::sensitive::Scanner::default_ref(),
                    &p.url
                ))
            ));
            if p.findings.is_empty() {
                s.push_str("No findings.\n\n");
                continue;
            }
            s.push_str("| Severity | Check | Finding | Evidence |\n|---|---|---|---|\n");
            for f in &p.findings {
                s.push_str(&format!(
                    "| {} | {}/{} | {} | {} |\n",
                    f.finding.severity.label(),
                    f.scan.name(),
                    f.finding.id,
                    esc(&f.finding.title),
                    esc(&truncate(&f.finding.evidence, 300))
                ));
            }
            s.push('\n');
        }
        s
    }

    /// One JUnit test case per page, failed when it has findings at or above the gate.
    pub fn to_test_run(&self) -> TestRun {
        let mut run = TestRun::new("pneumatic-watch");
        for p in &self.pages {
            let name = crate::trace::mask_url(crate::sensitive::Scanner::default_ref(), &p.url);
            let bad: Vec<&ScanFinding> = p
                .findings
                .iter()
                .filter(|f| self.fail_on.is_some_and(|g| f.finding.severity >= g))
                .collect();
            let mut t = if bad.is_empty() {
                TestResult::passed(&name, 0.0)
            } else {
                let g = self.fail_on.map(|g| g.label()).unwrap_or("");
                TestResult::failed(
                    &name,
                    0.0,
                    &format!(
                        "{} finding(s) at or above {g}:\n{}",
                        bad.len(),
                        bad.iter().map(|f| f.line()).collect::<Vec<_>>().join("\n")
                    ),
                )
            };
            for f in &p.findings {
                t = t.with_note(&f.line());
            }
            run.add(t);
        }
        run
    }

    /// Write `pneumatic-watch.json`, `pneumatic-watch.md` and `pneumatic-watch.junit.xml` into `dir`.
    pub fn write(&self, dir: &Path) -> Result<()> {
        std::fs::create_dir_all(dir)?;
        let json = serde_json::to_string_pretty(self)?;
        write_atomic(&dir.join("pneumatic-watch.json"), json.as_bytes())?;
        write_atomic(
            &dir.join("pneumatic-watch.md"),
            self.to_markdown().as_bytes(),
        )?;
        self.to_test_run()
            .write_junit(dir.join("pneumatic-watch.junit.xml"))?;
        Ok(())
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes)?;
    if std::fs::rename(&tmp, path).is_err() {
        // Windows: the target may be open in a viewer
        std::fs::write(path, bytes)?;
        let _ = std::fs::remove_file(&tmp);
    }
    Ok(())
}

fn truncate(s: &str, n: usize) -> String {
    if s.len() <= n {
        return s.to_string();
    }
    let mut end = n;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

/// A page's address without query and fragment, for grouping findings.
fn page_key(url: &str) -> String {
    url.split(['?', '#'])
        .next()
        .unwrap_or(url)
        .trim_end_matches('/')
        .to_string()
}

/// Scan recorded pages (from a HAR file) into a report.
pub fn report_for_recorded(
    source: &str,
    pages: &[RecordedPage],
    kinds: &[ScanKind],
    opts: &ScanOptions,
    fail_on: Option<Severity>,
) -> WatchReport {
    let mut report = WatchReport::new(source, kinds, fail_on);
    report.not_run = recorded::unsupported(kinds)
        .into_iter()
        .map(|(k, r)| NotRun {
            scan: k.name().into(),
            reason: r.into(),
        })
        .collect();
    for p in pages {
        let f = recorded::run(p, kinds, opts);
        report.add(&p.url, f);
        report.offline_pages += 1;
    }
    report
}

// ------------------------------------------------------------------------------------------
// the sidecar

struct Shared {
    report: Mutex<WatchReport>,
    opts: WatchOptions,
}

impl Shared {
    fn record(&self, url: &str, findings: Vec<ScanFinding>, live: Option<bool>) {
        let mut r = self.report.lock().unwrap_or_else(|e| e.into_inner());
        match live {
            Some(ok) => {
                r.scan_runs += 1;
                if !ok {
                    r.scan_errors += 1;
                }
            }
            None => r.offline_pages += 1,
        }
        let new = r.add(url, findings);
        if self.opts.print {
            for f in &new {
                println!("{}", f.line());
            }
        }
        if let Some(dir) = &self.opts.out_dir
            && let Err(e) = r.write(dir)
        {
            tracing::warn!("writing the report to {}: {e}", dir.display());
        }
    }
}

struct Watched {
    tab: Arc<Tab>,
    task: tokio::task::JoinHandle<()>,
    /// a live scan is running: the closing page's traffic is judged by it
    busy: Arc<std::sync::atomic::AtomicBool>,
}

fn wanted(url: &str, prefixes: &[String]) -> bool {
    if prefixes.is_empty() {
        url.starts_with("http://")
            || url.starts_with("https://")
            || url == "about:blank"
            || url.is_empty()
    } else {
        url == "about:blank"
            || url.is_empty()
            || prefixes.iter().any(|p| url.starts_with(p.as_str()))
    }
}

fn in_scope(url: &str, prefixes: &[String]) -> bool {
    (url.starts_with("http://") || url.starts_with("https://"))
        && (prefixes.is_empty() || prefixes.iter().any(|p| url.starts_with(p.as_str())))
}

/// Watch the browser `driver` is connected to (see [`Driver::connect`]) until `stop` resolves
/// or the browser goes away (the suite closed it), then return what was found.
pub async fn watch(
    driver: &Driver,
    source: &str,
    opts: WatchOptions,
    stop: impl std::future::Future<Output = ()>,
) -> Result<WatchReport> {
    let report = WatchReport::new(source, &opts.scans, opts.fail_on);
    if let Some(dir) = &opts.out_dir {
        report.write(dir)?;
    }
    let shared = Arc::new(Shared {
        report: Mutex::new(report),
        opts: opts.clone(),
    });
    let mut watched: BTreeMap<String, Watched> = BTreeMap::new();
    let mut ignored: BTreeSet<String> = BTreeSet::new();
    // Take a new page over the moment it is created, so its first navigation is recorded:
    // waiting for the next poll would miss a suite that opens a page and navigates at once.
    let mut created = driver
        .browser()
        .event_listener::<EventTargetCreated>()
        .await?;
    let mut holder = if opts.hold_new_pages {
        match Holder::start(driver.ws_url()).await {
            Ok(h) => Some(h),
            Err(e) => {
                tracing::warn!("cannot hold new pages (their first response may be missed): {e:#}");
                None
            }
        }
    } else {
        None
    };
    let mut tick = tokio::time::interval(opts.poll);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut failures = 0;
    // pages that closed while a scan of them was running
    let mut finishing: Vec<tokio::task::JoinHandle<()>> = Vec::new();
    tokio::pin!(stop);
    let browser_gone = loop {
        tokio::select! {
            _ = &mut stop => break false,
            ev = created.next() => match ev {
                // the connection ended: the suite closed its browser
                None => break true,
                Some(ev) => {
                    let t = &ev.target_info;
                    if t.r#type == "page" {
                        take_over(driver, &shared, &mut watched, &mut ignored, t.target_id.inner(), &t.url).await;
                    }
                    continue;
                }
            },
            held = next_held(&mut holder) => {
                match held {
                    Some(h) => {
                        take_over(driver, &shared, &mut watched, &mut ignored, &h.target_id, &h.url).await;
                        if let Some(holder) = &holder {
                            let events = holder.take_events(&h.session_id).await;
                            if let Some(w) = watched.get(&h.target_id) {
                                let n = w.tab.update_observations(|o| o.replay(&events)).unwrap_or(0);
                                tracing::debug!("{n} early network event(s) added for a new page");
                            }
                        }
                    }
                    // the holding connection ended; carry on without it
                    None => holder = None,
                }
                continue;
            }
            _ = tick.tick() => {}
        }
        // a closed connection can leave commands hanging rather than failing
        let pages = match tokio::time::timeout(Duration::from_secs(3), driver.open_pages()).await {
            Ok(Ok(p)) => {
                failures = 0;
                p
            }
            other => {
                failures += 1;
                if let Ok(Err(e)) = other {
                    tracing::debug!("listing pages: {e}");
                }
                if failures >= 3 {
                    break true;
                }
                continue;
            }
        };
        let open: BTreeSet<String> = pages.iter().map(|p| p.target_id.clone()).collect();
        // pages that closed: judge what they sent since their last scan
        let closed: Vec<String> = watched
            .keys()
            .filter(|k| !open.contains(*k))
            .cloned()
            .collect();
        for id in closed {
            if let Some(w) = watched.remove(&id) {
                finishing.push(close_watched(w, shared.clone()));
            }
        }
        finishing.retain(|h| !h.is_finished());
        ignored.retain(|k| open.contains(k));
        for p in pages {
            take_over(
                driver,
                &shared,
                &mut watched,
                &mut ignored,
                &p.target_id,
                &p.url,
            )
            .await;
        }
    };
    for h in finishing {
        let _ = h.await;
    }
    // last look at the pages still open
    for (_, w) in std::mem::take(&mut watched) {
        if browser_gone {
            close_watched(w, shared.clone()).await.ok();
            continue;
        }
        w.task.abort();
        if has_traffic(&w.tab) {
            scan_live(&w.tab, &shared).await;
        }
        judge_offline(&w.tab, &shared);
    }
    let report = shared
        .report
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    if let Some(dir) = &opts.out_dir {
        report.write(dir)?;
    }
    Ok(report)
}

/// Start watching a page, unless it is watched already or out of scope.
async fn take_over(
    driver: &Driver,
    shared: &Arc<Shared>,
    watched: &mut BTreeMap<String, Watched>,
    ignored: &mut BTreeSet<String>,
    target_id: &str,
    url: &str,
) {
    if watched.contains_key(target_id) || ignored.contains(target_id) {
        return;
    }
    if !wanted(url, &shared.opts.url_prefixes) {
        ignored.insert(target_id.to_string());
        return;
    }
    match driver.adopt(target_id).await {
        Ok(tab) => {
            // the adopted page keeps its own focus behaviour
            let _ = tab
                .page()
                .execute(chromiumoxide::cdp::browser_protocol::emulation::SetFocusEmulationEnabledParams::new(false))
                .await;
            // network events flow before a held page is let go (the driver's own setup may
            // still be on its way)
            let _ = tokio::time::timeout(
                Duration::from_secs(2),
                tab.page().execute(
                    chromiumoxide::cdp::browser_protocol::network::EnableParams::default(),
                ),
            )
            .await;
            let tab = Arc::new(tab);
            let busy = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
            let task = tokio::spawn(follow(tab.clone(), shared.clone(), busy.clone(), ready_tx));
            let _ = tokio::time::timeout(Duration::from_secs(2), ready_rx).await;
            tracing::info!(
                "watching {}",
                if url.is_empty() {
                    "a new page".to_string()
                } else {
                    crate::trace::mask_url(crate::sensitive::Scanner::default_ref(), url)
                }
            );
            watched.insert(target_id.to_string(), Watched { tab, task, busy });
        }
        Err(e) => {
            tracing::debug!("could not take over {url}: {e}");
            ignored.insert(target_id.to_string());
        }
    }
}

// ------------------------------------------------------------------------------------------
// holding new pages

/// A new page the browser paused at its start for the watcher.
struct Held {
    session_id: String,
    target_id: String,
    url: String,
}

/// Raw network events: method, params, seconds since the Unix epoch when received.
type RawEvents = Vec<(String, serde_json::Value, f64)>;

/// A raw CDP event with the session it came on (chromiumoxide's own JSON event type does not
/// read `sessionId`).
#[derive(Debug, serde::Deserialize)]
struct RawEvent {
    method: chromiumoxide::types::MethodId,
    #[serde(rename = "sessionId")]
    session_id: Option<String>,
    #[serde(default)]
    params: serde_json::Value,
}

impl chromiumoxide::types::Method for RawEvent {
    fn identifier(&self) -> chromiumoxide::types::MethodId {
        self.method.clone()
    }
}

impl chromiumoxide::types::EventMessage for RawEvent {
    fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }
}

/// Most events kept for one page before the watcher takes it over.
const MAX_HELD_EVENTS: usize = 5000;

/// A second DevTools connection that has the browser pause every new page at its start
/// (`Target.setAutoAttach` with `waitForDebuggerOnStart`, as the suite's own driver does), turns
/// on network recording for it, and lets it go again at once. The page's first requests and
/// responses are kept until the watcher has taken the page over, then handed to it, so a suite
/// that opens a page and navigates straight away loses nothing. The pause lasts one round trip.
///
/// It is a separate connection so the driver's own bookkeeping of pages is not involved (the
/// driver cannot set a page up while it is paused). If the watcher exits, the connection closes
/// and the browser drops its sessions.
struct Holder {
    held: tokio::sync::mpsc::UnboundedReceiver<Held>,
    hand_over:
        tokio::sync::mpsc::UnboundedSender<(String, tokio::sync::oneshot::Sender<RawEvents>)>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Holder {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Holder {
    async fn start(ws_url: &str) -> Result<Self> {
        use chromiumoxide::Connection;
        use chromiumoxide::types::Message;
        let mut conn = Connection::<RawEvent>::connect(ws_url).await?;
        let attach_id = conn.submit_command(
            "Target.setAutoAttach".into(),
            None,
            serde_json::json!({"autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true}),
        )?;
        // wait for the browser to accept it, so pages opened from now on are caught
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match tokio::time::timeout(left, conn.next()).await {
                Ok(Some(Ok(Message::Response(r)))) if r.id == attach_id => {
                    if let Some(e) = r.error {
                        anyhow::bail!("the browser refused auto-attach: {}", e.message);
                    }
                    break;
                }
                Ok(Some(_)) => {}
                Ok(None) => anyhow::bail!("the connection closed"),
                Err(_) => anyhow::bail!("no answer to auto-attach"),
            }
        }
        let (held_tx, held_rx) = tokio::sync::mpsc::unbounded_channel();
        let (hand_tx, mut hand_rx) = tokio::sync::mpsc::unbounded_channel::<(
            String,
            tokio::sync::oneshot::Sender<RawEvents>,
        )>();
        let task = tokio::spawn(async move {
            let send = |conn: &mut Connection<RawEvent>,
                        method: &'static str,
                        session: Option<&str>,
                        params: serde_json::Value| {
                let _ = conn.submit_command(
                    method.into(),
                    session.map(|s| s.to_string().into()),
                    params,
                );
            };
            let detach = |conn: &mut Connection<RawEvent>, session: &str| {
                let _ = conn.submit_command(
                    "Target.detachFromTarget".into(),
                    None,
                    serde_json::json!({ "sessionId": session }),
                );
            };
            // session -> (events so far, since)
            let mut recording: BTreeMap<String, (RawEvents, Instant)> = BTreeMap::new();
            let mut tick = tokio::time::interval(Duration::from_secs(5));
            loop {
                tokio::select! {
                    msg = conn.next() => {
                        let Some(msg) = msg else { break };
                        let Ok(Message::Event(ev)) = msg else { continue };
                        if let Some(sid) = ev.session_id.as_deref()
                            && let Some((events, _)) = recording.get_mut(sid)
                        {
                            if ev.method.starts_with("Network.") && events.len() < MAX_HELD_EVENTS {
                                events.push((ev.method.to_string(), ev.params, crate::observe::now()));
                            }
                            continue;
                        }
                        if ev.method != "Target.attachedToTarget" {
                            continue;
                        }
                        let p = &ev.params;
                        let session = p["sessionId"].as_str().unwrap_or("").to_string();
                        if session.is_empty() {
                            continue;
                        }
                        let waiting = p["waitingForDebugger"].as_bool().unwrap_or(false);
                        let info = &p["targetInfo"];
                        if info["type"].as_str() != Some("page") || !waiting {
                            // pages that were already open, workers and the like: not ours
                            if waiting {
                                send(&mut conn, "Runtime.runIfWaitingForDebugger", Some(&session), serde_json::json!({}));
                            }
                            detach(&mut conn, &session);
                            continue;
                        }
                        // commands run in order: recording is on before the page goes on
                        send(&mut conn, "Network.enable", Some(&session), serde_json::json!({}));
                        send(&mut conn, "Runtime.runIfWaitingForDebugger", Some(&session), serde_json::json!({}));
                        recording.insert(session.clone(), (Vec::new(), Instant::now()));
                        let h = Held {
                            session_id: session.clone(),
                            target_id: info["targetId"].as_str().unwrap_or("").to_string(),
                            url: info["url"].as_str().unwrap_or("").to_string(),
                        };
                        if held_tx.send(h).is_err() {
                            recording.remove(&session);
                            detach(&mut conn, &session);
                        }
                    }
                    Some((session, reply)) = hand_rx.recv() => {
                        let events = recording.remove(&session).map(|(e, _)| e).unwrap_or_default();
                        let _ = reply.send(events);
                        detach(&mut conn, &session);
                    }
                    _ = tick.tick() => {
                        // pages nobody took over
                        let stale: Vec<String> = recording
                            .iter()
                            .filter(|(_, (_, since))| since.elapsed() > Duration::from_secs(60))
                            .map(|(s, _)| s.clone())
                            .collect();
                        for s in stale {
                            recording.remove(&s);
                            detach(&mut conn, &s);
                        }
                    }
                }
            }
        });
        Ok(Self {
            held: held_rx,
            hand_over: hand_tx,
            task,
        })
    }

    /// The events recorded for a held page so far; the holder stops recording it.
    async fn take_events(&self, session_id: &str) -> RawEvents {
        let (tx, rx) = tokio::sync::oneshot::channel();
        if self.hand_over.send((session_id.to_string(), tx)).is_err() {
            return Vec::new();
        }
        tokio::time::timeout(Duration::from_secs(2), rx)
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default()
    }
}

/// The next held page, or never when there is no holder.
async fn next_held(holder: &mut Option<Holder>) -> Option<Held> {
    match holder {
        Some(h) => h.held.recv().await,
        None => std::future::pending().await,
    }
}

/// A watched page closed: stop following it, but let a scan that is running finish (it judges
/// the traffic itself when the page went away under it), then judge whatever is left.
fn close_watched(w: Watched, shared: Arc<Shared>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        if w.busy.load(std::sync::atomic::Ordering::SeqCst) {
            let deadline = Instant::now() + shared.opts.scan_timeout;
            while w.busy.load(std::sync::atomic::Ordering::SeqCst) && Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
        w.task.abort();
        judge_offline(&w.tab, &shared);
    })
}

fn has_traffic(tab: &Tab) -> bool {
    !tab.observations().requests.is_empty()
}

/// Follow one page: scan it whenever its network goes quiet after activity.
async fn follow(
    tab: Arc<Tab>,
    shared: Arc<Shared>,
    busy: Arc<std::sync::atomic::AtomicBool>,
    ready: tokio::sync::oneshot::Sender<()>,
) {
    let page = tab.page().clone();
    let (Ok(reqs), Ok(resps)) = (
        page.event_listener::<EventRequestWillBeSent>().await,
        page.event_listener::<EventResponseReceived>().await,
    ) else {
        return;
    };
    let Ok(navs) = page.event_listener::<EventFrameNavigated>().await else {
        return;
    };
    // main-frame navigations carry the new address; other events only mark activity
    let navs = navs.map(|ev| (ev.frame.parent_id.is_none()).then(|| ev.frame.url.clone()));
    let mut events = futures::stream::select(
        futures::stream::select(reqs.map(|_| None), resps.map(|_| None)),
        navs,
    );
    let _ = ready.send(());
    let mut current = tab.url().await.unwrap_or_default();
    let opts = &shared.opts;
    let mut last_activity = Instant::now();
    // Look at every page at least once, even when its first navigation finished before it
    // was taken over (then nothing was recorded and no event will come).
    let mut first_activity: Option<Instant> = Some(last_activity);
    let mut scanned = false;
    loop {
        let wait = match first_activity {
            None => Duration::from_secs(3600),
            Some(first) => {
                let quiet_at = last_activity + opts.quiet;
                let forced_at = first + opts.max_wait;
                quiet_at
                    .min(forced_at)
                    .saturating_duration_since(Instant::now())
            }
        };
        tokio::select! {
            ev = events.next() => {
                let Some(nav) = ev else {
                    return;
                };
                if let Some(next) = nav {
                    // the page moved on before it went quiet (a sign-in that goes straight to
                    // the app): judge the page it left from its recorded traffic
                    if first_activity.is_some()
                        && page_key(&next) != page_key(&current)
                        && in_scope(&current, &opts.url_prefixes)
                    {
                        judge_left_page(&tab, &shared, &current).await;
                    }
                    current = next;
                }
                last_activity = Instant::now();
                first_activity.get_or_insert(last_activity);
            }
            _ = tokio::time::sleep(wait) => {
                if first_activity.is_some() {
                    busy.store(true, std::sync::atomic::Ordering::SeqCst);
                    let did = scan_live(&tab, &shared).await;
                    busy.store(false, std::sync::atomic::Ordering::SeqCst);
                    scanned |= did;
                    // a page still on about:blank is looked at again until it has an address
                    first_activity = (!scanned).then(Instant::now);
                    last_activity = Instant::now();
                }
            }
        }
    }
}

/// Scan the live page and start its record afresh. False when the page is out of scope (or
/// still blank) and was left alone.
async fn scan_live(tab: &Tab, shared: &Shared) -> bool {
    let opts = &shared.opts;
    let url = tab.url().await.unwrap_or_default();
    if !in_scope(&url, &opts.url_prefixes) {
        return false;
    }
    let res = tokio::time::timeout(
        opts.scan_timeout,
        scans::run(tab, &opts.scans, &opts.scan_opts),
    )
    .await;
    match res {
        Ok(findings) => {
            let failed = findings.iter().any(|f| f.finding.id == "scan-error");
            if failed {
                // the page moved on mid-scan: still judge the traffic
                judge_offline(tab, shared);
            } else {
                tab.clear_observations();
            }
            shared.record(&url, findings, Some(!failed));
        }
        Err(_) => {
            judge_offline(tab, shared);
            shared.record(&url, Vec::new(), Some(false));
        }
    }
    true
}

/// The headers and DOM facts of a page the tab just left, from its document response (the
/// rest of its traffic is judged with the next page's scan). Nothing is cleared.
async fn judge_left_page(tab: &Tab, shared: &Shared, url: &str) {
    if !shared.opts.scans.contains(&ScanKind::Security) {
        return;
    }
    let obs = tab.observations();
    let Some(doc) = obs
        .responses
        .iter()
        .rev()
        .find(|r| r.resource_type == "Document" && page_key(&r.url) == page_key(url))
        .cloned()
    else {
        return;
    };
    let mut bodies = BTreeMap::new();
    if let Ok(Some(html)) = tab.response_body(&doc.request_id).await {
        bodies.insert(doc.request_id.clone(), html);
    }
    let page = RecordedPage {
        url: doc.url.clone(),
        time: doc.time,
        obs,
        bodies,
        ..Default::default()
    };
    let findings = recorded::run(&page, &[ScanKind::Security], &shared.opts.scan_opts);
    shared.record(&doc.url, findings, None);
}

/// Judge a page's recorded traffic with no live page (it closed, or a live scan failed), then
/// clear it.
fn judge_offline(tab: &Tab, shared: &Shared) {
    let obs = tab.observations();
    tab.clear_observations();
    if obs.requests.is_empty() && obs.responses.is_empty() {
        return;
    }
    let url = obs
        .last_document()
        .map(|d| d.url.clone())
        .or_else(|| obs.requests.first().map(|r| r.url.clone()))
        .unwrap_or_default();
    if !in_scope(&url, &shared.opts.url_prefixes) {
        return;
    }
    let time = obs.responses.first().map(|r| r.time).unwrap_or(0.0);
    let page = RecordedPage {
        url: url.clone(),
        time,
        obs,
        ..Default::default()
    };
    let kinds: Vec<ScanKind> = shared
        .opts
        .scans
        .iter()
        .copied()
        .filter(|k| recorded::SUPPORTED.contains(k))
        .collect();
    let findings = recorded::run(&page, &kinds, &shared.opts.scan_opts);
    shared.record(&url, findings, None);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::security::Finding;

    fn sf(scan: ScanKind, id: &str, sev: Severity, ev: &str) -> ScanFinding {
        ScanFinding {
            scan,
            finding: Finding {
                id: id.into(),
                severity: sev,
                title: format!("title {id}"),
                detail: String::new(),
                evidence: ev.into(),
                url: String::new(),
            },
        }
    }

    #[test]
    fn findings_are_kept_once_per_page() {
        let mut r = WatchReport::new("test", &[ScanKind::Security], Some(Severity::High));
        let a = sf(ScanKind::Security, "cookie.secure", Severity::High, "sid");
        let b = sf(ScanKind::Security, "cookie.secure", Severity::High, "other");
        let e = sf(ScanKind::Security, "scan-error", Severity::Info, "");
        assert_eq!(
            r.add("https://a.test/x?q=1", vec![a.clone(), b.clone(), e])
                .len(),
            2
        );
        assert_eq!(r.add("https://a.test/x?q=2", vec![a.clone()]).len(), 0);
        assert_eq!(r.add("https://a.test/y", vec![a.clone()]).len(), 1);
        assert_eq!(r.pages.len(), 2);
        assert_eq!(r.findings().count(), 3);
        assert_eq!(r.over_gate().len(), 3);
        let md = r.to_markdown();
        assert!(md.contains("Gate: 3 finding(s) at or above HIGH"), "{md}");
        assert!(md.contains("security/cookie.secure"), "{md}");
        let run = r.to_test_run();
        let dir = std::env::temp_dir().join(format!("pneumatic-watch-test-{}", std::process::id()));
        r.write(&dir).unwrap();
        let junit = std::fs::read_to_string(dir.join("pneumatic-watch.junit.xml")).unwrap();
        assert!(junit.contains("failure"), "{junit}");
        let _ = std::fs::remove_dir_all(&dir);
        drop(run);
    }

    #[test]
    fn page_scope() {
        assert!(wanted("about:blank", &[]));
        assert!(wanted("https://x.test/", &[]));
        assert!(!wanted("chrome://newtab/", &[]));
        let p = vec!["https://app.test/".to_string()];
        assert!(wanted("https://app.test/a", &p));
        assert!(!wanted("https://other.test/a", &p));
        assert!(!in_scope("about:blank", &[]));
        assert!(in_scope("http://127.0.0.1:8080/", &[]));
    }
}
