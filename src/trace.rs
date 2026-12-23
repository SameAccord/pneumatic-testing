//! Trace capture: for each action (goto, click, fill, wait_for...) record the time, outcome,
//! URL, a masked page outline, an optional screenshot, and the network responses and console
//! messages since the previous action. Written to a folder with `trace.json`, `shots/*.jpg` and
//! a static `index.html` viewer you open in any browser (no server needed).
//!
//! Modes: `off`, `on`, `retain-on-failure` (record, delete the folder if the test passed) and
//! `on-first-retry` (record only on attempt 2 and later, see [`TraceMode::active_for`]).
//!
//! Text in traces (outline, typed values, URLs, console) goes through the sensitive-data
//! masking. **Screenshots are not masked**: they show the screen as it was. Turn them off with
//! `screenshots: false`, and keep trace folders out of git (`.gitignore` has `traces/`).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::observe::Observations;
use crate::sensitive::{Scanner, mask_for_report, sensitive_key};

const VIEWER: &str = include_str!("trace_viewer.html");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TraceMode {
    Off,
    On,
    RetainOnFailure,
    OnFirstRetry,
}

impl TraceMode {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s.to_ascii_lowercase().replace('_', "-").as_str() {
            "off" => TraceMode::Off,
            "on" => TraceMode::On,
            "retain-on-failure" | "on-failure" => TraceMode::RetainOnFailure,
            "on-first-retry" | "on-retry" => TraceMode::OnFirstRetry,
            _ => return None,
        })
    }

    /// Should attempt `attempt` (0 = first run) be traced?
    pub fn active_for(self, attempt: u32) -> bool {
        match self {
            TraceMode::Off => false,
            TraceMode::On | TraceMode::RetainOnFailure => true,
            TraceMode::OnFirstRetry => attempt >= 1,
        }
    }
}

#[derive(Debug, Clone)]
pub struct TraceOptions {
    pub mode: TraceMode,
    /// parent folder; the trace goes in `<dir>/<name>/`
    pub dir: PathBuf,
    pub name: String,
    pub screenshots: bool,
    /// page outline after each action (masked)
    pub snapshots: bool,
    /// JPEG quality for screenshots
    pub quality: i64,
}

impl Default for TraceOptions {
    fn default() -> Self {
        Self {
            mode: TraceMode::On,
            dir: PathBuf::from("traces"),
            name: "trace".into(),
            screenshots: true,
            snapshots: true,
            quality: 50,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NetEntry {
    pub time: f64,
    pub url: String,
    pub status: i64,
    pub kind: String,
    pub mime: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConsoleLine {
    pub time: f64,
    pub level: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TraceStep {
    pub index: usize,
    pub action: String,
    pub target: String,
    pub detail: String,
    pub start: f64,
    pub end: f64,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screenshot: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<String>,
    pub network: Vec<NetEntry>,
    pub console: Vec<ConsoleLine>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TraceFile {
    pub name: String,
    pub mode: TraceMode,
    pub started: f64,
    pub ended: f64,
    pub passed: Option<bool>,
    pub masked: bool,
    pub screenshots: bool,
    pub steps: Vec<TraceStep>,
    /// Extra facts about the test (resource usage, Blazor state, build...), shown in the viewer.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub meta: std::collections::BTreeMap<String, String>,
}

/// What one action produced, gathered by the tab.
pub struct StepInput {
    pub action: String,
    pub target: String,
    pub detail: String,
    pub start: f64,
    pub end: f64,
    pub error: Option<String>,
    pub url: String,
    pub screenshot: Option<Vec<u8>>,
    pub snapshot: Option<String>,
}

pub struct Recorder {
    pub opts: TraceOptions,
    folder: PathBuf,
    started: f64,
    last_end: f64,
    steps: Vec<TraceStep>,
    meta: std::collections::BTreeMap<String, String>,
}

/// Steps that keep their page outline, network and console lists; older ones keep only their
/// place in the timeline (see [`strip_detail`]).
pub const TRACE_DETAIL_STEPS: usize = 1000;

/// Drop a step's bulky parts (outline, network, console), keeping what it did, when, its
/// result and its screenshot file.
pub fn strip_detail(s: &mut TraceStep) {
    if s.snapshot.take().is_some() || !s.network.is_empty() || !s.console.is_empty() {
        s.network = Vec::new();
        s.console = Vec::new();
        if !s
            .detail
            .ends_with("(details dropped: older than the last 1000 steps)")
        {
            s.detail = format!(
                "{} (details dropped: older than the last 1000 steps)",
                s.detail
            )
            .trim_start()
            .to_string();
        }
    }
}

/// Mask query values that are sensitive by name or by pattern, also when they are
/// percent-encoded, in the path, or behind the `#`, and any `user:password@`; keep everything
/// else readable.
pub fn mask_url(scanner: &Scanner, url: &str) -> String {
    let (rest, fragment) = match url.split_once('#') {
        Some((r, f)) => (r, Some(f)),
        None => (url, None),
    };
    let (base, query) = match rest.split_once('?') {
        Some((b, q)) => (b, Some(q)),
        None => (rest, None),
    };
    let mut out = mask_encoded(scanner, &without_user(base));
    if let Some(q) = query {
        out.push('?');
        out.push_str(&mask_query(scanner, q));
    }
    if let Some(f) = fragment {
        out.push('#');
        // `#access_token=...`, or a client-side route with a query of its own
        match f.split_once('?') {
            Some((route, q)) => {
                out.push_str(&format!(
                    "{}?{}",
                    mask_encoded(scanner, route),
                    mask_query(scanner, q)
                ));
            }
            None => out.push_str(&mask_query(scanner, f)),
        }
    }
    out
}

/// Query names that carry a session or a sign-in, beyond [`sensitive_key`]'s words.
const SESSION_KEYS: &[&str] = &[
    "auth",
    "code",
    "jwt",
    "pwd",
    "session",
    "session_id",
    "sessionid",
    "sid",
    "sig",
    "signature",
];

fn mask_query(scanner: &Scanner, query: &str) -> String {
    query
        .split('&')
        .map(|kv| match kv.split_once('=') {
            Some((k, v))
                if !v.is_empty()
                    && (sensitive_key(k).is_some()
                        || SESSION_KEYS.contains(&k.to_ascii_lowercase().as_str())) =>
            {
                format!("{k}=***")
            }
            Some((k, v)) => format!("{k}={}", mask_encoded(scanner, v)),
            None => mask_encoded(scanner, kv),
        })
        .collect::<Vec<_>>()
        .join("&")
}

/// Part of an address, masked. Decoded only when that is what shows the value.
fn mask_encoded(scanner: &Scanner, part: &str) -> String {
    let decoded = crate::persistence::percent_decode(part);
    let masked = scanner.mask_text(&decoded);
    if masked == decoded {
        scanner.mask_text(part)
    } else {
        masked
    }
}

/// `https://user:password@host/` as `https://***@host/`.
fn without_user(base: &str) -> String {
    let Some((scheme, rest)) = base.split_once("://") else {
        return base.to_string();
    };
    let end = rest.find('/').unwrap_or(rest.len());
    match rest[..end].rfind('@') {
        Some(at) => format!("{scheme}://***{}", &rest[at..]),
        None => base.to_string(),
    }
}

/// What an action was aimed at: an address, or a selector (which may quote page text).
fn mask_target(scanner: &Scanner, target: &str) -> String {
    if target.contains("://") || target.starts_with('/') {
        mask_url(scanner, target)
    } else {
        mask_for_report(target)
    }
}

/// Typed text in a trace: passwords never, other text masked.
pub fn mask_typed(scanner: &Scanner, target: &str, text: &str) -> String {
    let t = target.to_ascii_lowercase();
    if t.contains("pass") || t.contains("pwd") || t.contains("secret") || t.contains("pin") {
        return format!("•••• ({} chars)", text.chars().count());
    }
    scanner.mask_text(text)
}

impl Recorder {
    pub fn new(opts: TraceOptions, now: f64) -> Result<Self> {
        let folder = opts.dir.join(safe(&opts.name));
        if folder.exists() {
            std::fs::remove_dir_all(&folder).ok();
        }
        if opts.screenshots {
            std::fs::create_dir_all(folder.join("shots"))
                .with_context(|| format!("creating {}", folder.display()))?;
        } else {
            std::fs::create_dir_all(&folder)?;
        }
        Ok(Self {
            opts,
            folder,
            started: now,
            last_end: now,
            steps: Vec::new(),
            meta: Default::default(),
        })
    }

    pub fn folder(&self) -> &Path {
        &self.folder
    }

    pub fn len(&self) -> usize {
        self.steps.len()
    }

    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }

    /// Add one step. Network and console entries since the previous step are taken from `obs`.
    pub fn push(&mut self, input: StepInput, obs: &Observations) -> Result<()> {
        let sc = Scanner::default_ref();
        let index = self.steps.len() + 1;
        let screenshot = match input.screenshot {
            Some(bytes) if self.opts.screenshots => {
                let rel = format!("shots/{index:04}.jpg");
                std::fs::write(self.folder.join(&rel), bytes)?;
                Some(rel)
            }
            _ => None,
        };
        let (from, to) = (self.last_end, input.end);
        let network = obs
            .responses
            .iter()
            .filter(|r| r.time > from && r.time <= to)
            .map(|r| NetEntry {
                time: r.time,
                url: mask_url(sc, &r.url),
                status: r.status,
                kind: r.resource_type.clone(),
                mime: r.mime.clone(),
            })
            .collect();
        let console = obs
            .console
            .iter()
            .filter(|c| c.time > from && c.time <= to)
            .map(|c| ConsoleLine {
                time: c.time,
                level: c.level.clone(),
                text: mask_for_report(&c.text),
            })
            .collect();
        // callers mask typed text already (`mask_typed`); mask again here so no caller can put
        // a password or personal data into a trace by mistake
        let detail = if input.detail.starts_with("•••• (") {
            input.detail
        } else {
            mask_typed(sc, &input.target, &input.detail)
        };
        self.steps.push(TraceStep {
            index,
            action: input.action,
            target: mask_target(sc, &input.target),
            detail,
            start: input.start,
            end: input.end,
            ok: input.error.is_none(),
            error: input.error.map(|e| mask_for_report(&e)),
            url: mask_url(sc, &input.url),
            screenshot,
            snapshot: input.snapshot.map(|s| mask_for_report(&s)),
            network,
            console,
        });
        // A trace left on for hours (a pneumatic-mcp session, a soak run) would keep every page
        // outline: older steps keep their place in the timeline and their screenshot file,
        // but drop the outline, network and console lists.
        if self.steps.len() > TRACE_DETAIL_STEPS {
            let old = self.steps.len() - TRACE_DETAIL_STEPS - 1;
            strip_detail(&mut self.steps[old]);
        }
        self.last_end = to;
        Ok(())
    }

    /// Add a key/value shown at the top of the viewer (masked like everything else).
    pub fn set_meta(&mut self, key: &str, value: &str) {
        self.meta.insert(key.to_string(), value.to_string());
    }

    /// Write `trace.json` and `index.html`. In `retain-on-failure` mode a passed test deletes the
    /// folder and returns `None`. `passed: None` means "unknown" and always keeps it.
    pub fn finish(
        mut self,
        passed: Option<bool>,
        obs: &Observations,
        now: f64,
    ) -> Result<Option<PathBuf>> {
        if self.opts.mode == TraceMode::RetainOnFailure && passed == Some(true) {
            std::fs::remove_dir_all(&self.folder).ok();
            return Ok(None);
        }
        // anything recorded after the last action goes on the last step
        let sc = Scanner::default_ref();
        if let Some(last) = self.steps.last_mut() {
            let from = self.last_end;
            last.network.extend(
                obs.responses
                    .iter()
                    .filter(|r| r.time > from)
                    .map(|r| NetEntry {
                        time: r.time,
                        url: mask_url(sc, &r.url),
                        status: r.status,
                        kind: r.resource_type.clone(),
                        mime: r.mime.clone(),
                    }),
            );
            last.console
                .extend(
                    obs.console
                        .iter()
                        .filter(|c| c.time > from)
                        .map(|c| ConsoleLine {
                            time: c.time,
                            level: c.level.clone(),
                            text: sc.mask_text(&c.text),
                        }),
                );
        }
        let file = TraceFile {
            name: self.opts.name.clone(),
            mode: self.opts.mode,
            started: self.started,
            ended: now,
            passed,
            masked: true,
            screenshots: self.opts.screenshots,
            steps: std::mem::take(&mut self.steps),
            meta: std::mem::take(&mut self.meta)
                .into_iter()
                .map(|(k, v)| (k, sc.mask_text(&v)))
                .collect(),
        };
        let json = serde_json::to_string(&file)?;
        std::fs::write(self.folder.join("trace.json"), &json)?;
        // embed the data so index.html opens from disk without a server
        // (`<` only occurs inside strings; `<!--` or `</script>` there would end the script)
        let embedded = json.replace('<', "\\u003c");
        std::fs::write(
            self.folder.join("index.html"),
            VIEWER.replace("/*TRACE_DATA*/null", &embedded),
        )?;
        Ok(Some(self.folder))
    }
}

pub(crate) fn safe(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(80)
        .collect();
    if s.is_empty() { "trace".into() } else { s }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::observe::{ConsoleEntry, ResponseInfo};

    #[test]
    fn old_steps_keep_the_timeline_but_not_the_bulk() {
        let mut s = TraceStep {
            index: 1,
            action: "click".into(),
            target: "#save".into(),
            detail: String::new(),
            start: 1.0,
            end: 2.0,
            ok: true,
            error: None,
            url: "http://app.test/".into(),
            screenshot: Some("shots/1.jpg".into()),
            snapshot: Some("outline".into()),
            network: vec![],
            console: vec![ConsoleLine {
                time: 1.5,
                level: "log".into(),
                text: "x".into(),
            }],
        };
        strip_detail(&mut s);
        assert!(s.snapshot.is_none() && s.console.is_empty());
        assert_eq!(s.screenshot.as_deref(), Some("shots/1.jpg"));
        assert_eq!(s.action, "click");
        let once = s.detail.clone();
        strip_detail(&mut s);
        assert_eq!(s.detail, once, "stripping twice changes nothing");
    }

    fn tmp(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("pneumatic-trace-{name}-{}", std::process::id()))
    }

    fn step(action: &str, start: f64, end: f64, err: Option<&str>) -> StepInput {
        StepInput {
            action: action.into(),
            target: "#record".into(),
            detail: String::new(),
            start,
            end,
            error: err.map(String::from),
            url: "http://127.0.0.1:1/app?id=REC-0042&ssn=123-45-6789&page=2".into(),
            screenshot: Some(vec![0xff, 0xd8, 0xff]),
            snapshot: Some("- text: \"SSN 123-45-6789\"".into()),
        }
    }

    #[test]
    fn records_masks_and_writes_viewer() {
        let dir = tmp("on");
        let obs = Observations {
            responses: vec![ResponseInfo {
                time: 1.5,
                url: "http://127.0.0.1:1/api/record?id=REC-0042".into(),
                status: 200,
                resource_type: "Fetch".into(),
                ..Default::default()
            }],
            console: vec![ConsoleEntry {
                time: 2.5,
                level: "error".into(),
                text: "lookup failed for 123-45-6789".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut r = Recorder::new(
            TraceOptions {
                dir: dir.clone(),
                name: "search test".into(),
                ..Default::default()
            },
            1.0,
        )
        .unwrap();
        r.push(step("click", 1.1, 2.0, None), &obs).unwrap();
        r.push(
            step(
                "wait_for",
                2.0,
                3.0,
                Some("Timeout 5000ms waiting for `#result`"),
            ),
            &obs,
        )
        .unwrap();
        let folder = r.finish(Some(false), &obs, 3.1).unwrap().unwrap();
        let t: TraceFile =
            serde_json::from_str(&std::fs::read_to_string(folder.join("trace.json")).unwrap())
                .unwrap();
        assert_eq!(t.steps.len(), 2);
        assert_eq!(
            t.steps[0].network.len(),
            1,
            "fetch at 1.5 belongs to step 1"
        );
        assert_eq!(
            t.steps[1].console.len(),
            1,
            "console at 2.5 belongs to step 2"
        );
        assert!(!t.steps[1].ok);
        let all = std::fs::read_to_string(folder.join("trace.json")).unwrap();
        assert!(!all.contains("123-45"), "SSNs masked everywhere");
        assert!(all.contains("ssn=***"));
        assert!(folder.join("shots/0001.jpg").exists());
        let html = std::fs::read_to_string(folder.join("index.html")).unwrap();
        assert!(html.contains("\"search test\"") && !html.contains("/*TRACE_DATA*/"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn retain_on_failure_deletes_passing_traces() {
        let dir = tmp("rof");
        let opts = TraceOptions {
            mode: TraceMode::RetainOnFailure,
            dir: dir.clone(),
            name: "t".into(),
            ..Default::default()
        };
        let mut r = Recorder::new(opts, 0.0).unwrap();
        r.push(step("goto", 0.0, 1.0, None), &Observations::default())
            .unwrap();
        assert_eq!(
            r.finish(Some(true), &Observations::default(), 1.0).unwrap(),
            None
        );
        assert!(!dir.join("t").exists());
        assert!(TraceMode::OnFirstRetry.active_for(1) && !TraceMode::OnFirstRetry.active_for(0));
        assert_eq!(
            TraceMode::parse("on-failure"),
            Some(TraceMode::RetainOnFailure)
        );
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn typed_passwords_never_recorded() {
        let sc = Scanner::default_ref();
        for (given, wanted) in [
            ("https://a.test/r?q=1&x=y", "https://a.test/r?q=1&x=y"),
            (
                "https://a.test/r?token=abc&q=1",
                "https://a.test/r?token=***&q=1",
            ),
            (
                "https://a.test/#access_token=eyJ0&state=1",
                "https://a.test/#access_token=***&state=1",
            ),
            (
                "https://a.test/#/list?sid=77",
                "https://a.test/#/list?sid=***",
            ),
            ("https://bob:pw@a.test/x", "https://***@a.test/x"),
        ] {
            assert_eq!(mask_url(sc, given), wanted);
        }
        for hidden in [
            "https://a.test/r?123-45-6789",
            "https://a.test/patients/123-45-6789",
            "https://a.test/r?q=123%2D45%2D6789",
            "/r?ssn=123-45-6789",
        ] {
            let m = mask_url(sc, hidden);
            assert!(!m.contains("123"), "{m}");
        }
        assert!(!mask_url(sc, "https://a.test/r?q=jane%40hospital.org").contains("jane"));
        assert_eq!(mask_typed(sc, "#password", "hunter2"), "•••• (7 chars)");
        assert_eq!(mask_typed(sc, "#ssn", "123-45-6789"), "***-**-6789");
    }
}
