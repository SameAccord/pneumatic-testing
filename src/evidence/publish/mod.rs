//! Publish run results to test-management systems (feature `publish`): Azure DevOps Test Plans
//! ([`ado`]), Jira Xray Cloud and Server/Data Center ([`xray`]) and TestRail ([`testrail`]).
//!
//! Tests are matched to the system's test cases by IDs with a prefix in
//! [`TestResult::requirements`] (`ado:1234`, `xray:PROJ-12`, `testrail:C345`, from
//! `Test::covers`) and by a mapping file (test name to case ID, see [`CaseMap`]). When several
//! tests (or the same test in several browsers) map to one case, the case fails if any failed.
//!
//! Tokens are read from environment variables only ([`Credentials`]), never from arguments or
//! files, are never printed (`--dry-run` shows `Authorization: <redacted>`), and are only sent
//! over HTTPS (plain HTTP is allowed to localhost, for tests). Messages pass through the
//! sensitive-data masker before they leave the machine.

pub mod ado;
pub mod testrail;
pub mod xray;

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use base64::Engine as _;
use serde_json::Value;

use super::{System, external_id, mask, parse_csv};
use crate::report::{Outcome, TestResult, TestRun};

/// How a request authenticates. The secret parts are never printed.
#[derive(Clone, Default)]
pub enum Auth {
    #[default]
    None,
    Basic {
        user: String,
        secret: String,
    },
    Bearer(String),
}

impl std::fmt::Debug for Auth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Auth::None => f.write_str("Auth::None"),
            Auth::Basic { .. } => f.write_str("Auth::Basic(<redacted>)"),
            Auth::Bearer(_) => f.write_str("Auth::Bearer(<redacted>)"),
        }
    }
}

impl Auth {
    fn header(&self) -> Option<String> {
        match self {
            Auth::None => None,
            Auth::Basic { user, secret } => Some(format!(
                "Basic {}",
                base64::engine::general_purpose::STANDARD.encode(format!("{user}:{secret}"))
            )),
            Auth::Bearer(t) => Some(format!("Bearer {t}")),
        }
    }
    fn secrets(&self) -> Vec<String> {
        match self {
            Auth::None => vec![],
            Auth::Basic { secret, .. } => vec![secret.clone()],
            Auth::Bearer(t) => vec![t.clone()],
        }
    }
}

/// Credentials for each system, from environment variables.
pub struct Credentials;

fn env(k: &str) -> Option<String> {
    std::env::var(k).ok().filter(|v| !v.trim().is_empty())
}

impl Credentials {
    /// `AZURE_DEVOPS_EXT_PAT` (a personal access token, sent as Basic) or `SYSTEM_ACCESSTOKEN`
    /// (the pipeline's job token, sent as Bearer).
    pub fn ado() -> Option<Auth> {
        if let Some(pat) = env("AZURE_DEVOPS_EXT_PAT") {
            return Some(Auth::Basic {
                user: String::new(),
                secret: pat,
            });
        }
        env("SYSTEM_ACCESSTOKEN").map(Auth::Bearer)
    }
    /// Xray Cloud API key: `XRAY_CLIENT_ID` and `XRAY_CLIENT_SECRET`.
    pub fn xray_cloud() -> Option<(String, String)> {
        Some((env("XRAY_CLIENT_ID")?, env("XRAY_CLIENT_SECRET")?))
    }
    /// Jira Server/Data Center personal access token: `JIRA_TOKEN` (Bearer).
    pub fn xray_server() -> Option<Auth> {
        env("JIRA_TOKEN").map(Auth::Bearer)
    }
    /// `TESTRAIL_USER` and `TESTRAIL_API_KEY` (Basic).
    pub fn testrail() -> Option<Auth> {
        Some(Auth::Basic {
            user: env("TESTRAIL_USER")?,
            secret: env("TESTRAIL_API_KEY")?,
        })
    }
}

/// One HTTP call.
#[derive(Debug, Clone)]
pub struct Request {
    pub method: &'static str,
    pub url: String,
    pub body: Option<Value>,
    pub auth: Auth,
    /// Body fields shown as `<redacted>` in a dry run (a client secret).
    pub secret_fields: &'static [&'static str],
}

impl Request {
    pub fn new(method: &'static str, url: String, auth: &Auth) -> Self {
        Self {
            method,
            url,
            body: None,
            auth: auth.clone(),
            secret_fields: &[],
        }
    }
    pub fn json(mut self, v: Value) -> Self {
        self.body = Some(v);
        self
    }
}

enum Mode {
    Real(reqwest::Client),
    DryRun,
}

/// Sends requests, or in a dry run prints them (token redacted) and answers with a simulated
/// response so the later steps can be shown too.
pub struct Client {
    mode: Mode,
    secrets: Vec<String>,
    /// What a dry run would have sent, one block per request.
    pub log: String,
}

impl Client {
    pub fn real() -> Result<Self> {
        let c = reqwest::Client::builder()
            .timeout(Duration::from_secs(120))
            // only the first address is checked; a redirect could take the body and the
            // credentials in it to another host
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!("pneumatic-evidence/", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(Self {
            mode: Mode::Real(c),
            secrets: Vec::new(),
            log: String::new(),
        })
    }
    pub fn dry_run() -> Self {
        Self {
            mode: Mode::DryRun,
            secrets: Vec::new(),
            log: String::new(),
        }
    }
    pub fn is_dry_run(&self) -> bool {
        matches!(self.mode, Mode::DryRun)
    }
    /// Remember a value that must never be printed (a token obtained at run time).
    pub fn add_secret(&mut self, s: &str) {
        if !s.is_empty() {
            self.secrets.push(s.to_string());
        }
    }
    fn redact(&self, text: &str) -> String {
        let mut t = text.to_string();
        for s in &self.secrets {
            if s.len() >= 4 {
                t = t.replace(s.as_str(), "<redacted>");
            }
        }
        t
    }

    /// Send `req`; returns the JSON response (`Null` for an empty body). In a dry run, prints
    /// it and returns `simulate()`.
    pub async fn send(&mut self, req: Request, simulate: impl FnOnce() -> Value) -> Result<Value> {
        check_url(&req.url)?;
        for s in req.auth.secrets() {
            self.add_secret(&s);
        }
        match &self.mode {
            Mode::DryRun => {
                let _ = writeln!(self.log, "{} {}", req.method, req.url);
                if req.auth.header().is_some() {
                    let kind = match req.auth {
                        Auth::Basic { .. } => "Basic",
                        _ => "Bearer",
                    };
                    let _ = writeln!(self.log, "Authorization: {kind} <redacted>");
                }
                if let Some(b) = &req.body {
                    let mut b = b.clone();
                    if let Some(o) = b.as_object_mut() {
                        for f in req.secret_fields {
                            if o.contains_key(*f) {
                                o.insert((*f).into(), Value::String("<redacted>".into()));
                            }
                        }
                    }
                    let _ = writeln!(self.log, "Content-Type: application/json\n");
                    let pretty = serde_json::to_string_pretty(&b)?;
                    let _ = writeln!(self.log, "{}", self.redact(&pretty));
                }
                let sim = simulate();
                let _ = writeln!(
                    self.log,
                    "-> (dry run, simulated response) {}\n",
                    self.redact(&sim.to_string())
                );
                Ok(sim)
            }
            Mode::Real(c) => {
                let method = reqwest::Method::from_bytes(req.method.as_bytes())?;
                let mut rb = c
                    .request(method, &req.url)
                    .header("Accept", "application/json");
                if let Some(h) = req.auth.header() {
                    rb = rb.header("Authorization", h);
                }
                if let Some(b) = &req.body {
                    rb = rb
                        .header("Content-Type", "application/json")
                        .body(serde_json::to_vec(b)?);
                }
                let resp = rb.send().await.map_err(|e| {
                    anyhow::anyhow!(
                        "{} {}: {}",
                        req.method,
                        req.url,
                        self.redact(&e.without_url().to_string())
                    )
                })?;
                let status = resp.status();
                let text = resp.text().await.unwrap_or_default();
                if !status.is_success() {
                    let mut t = mask(&self.redact(&text));
                    if t.len() > 600 {
                        let mut cut = 600;
                        while !t.is_char_boundary(cut) {
                            cut -= 1;
                        }
                        t.truncate(cut);
                        t.push_str("...");
                    }
                    bail!("{} {} returned {status}: {t}", req.method, req.url);
                }
                if text.trim().is_empty() {
                    return Ok(Value::Null);
                }
                Ok(serde_json::from_str(&text).unwrap_or(Value::String(text)))
            }
        }
    }
}

/// HTTPS only, except to this machine (for tests and local proxies).
fn check_url(u: &str) -> Result<()> {
    let url = url::Url::parse(u).with_context(|| format!("bad URL {u}"))?;
    let local = matches!(
        url.host_str(),
        Some("localhost" | "127.0.0.1" | "[::1]" | "::1")
    );
    match url.scheme() {
        "https" => Ok(()),
        "http" if local => Ok(()),
        s => bail!("refusing to send credentials over {s}: use an https:// address ({u})"),
    }
}

/// Test name to external case IDs. From `.csv` (columns `test` and `case`; a test may appear
/// on several rows), `.json` or `.yaml` (`{"test name": "ado:1234"}` or a list of IDs). An ID
/// without a prefix applies to whichever system is being published to.
#[derive(Debug, Clone, Default)]
pub struct CaseMap {
    pub by_test: BTreeMap<String, Vec<String>>,
}

impl CaseMap {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading case map {}", path.display()))?;
        let ext = path
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        let mut m = CaseMap::default();
        match ext.as_str() {
            "csv" => {
                let rows = parse_csv(&text);
                let Some((head, body)) = rows.split_first() else {
                    return Ok(m);
                };
                let col = |names: &[&str]| {
                    head.iter()
                        .position(|h| names.contains(&h.trim().to_ascii_lowercase().as_str()))
                };
                let t = col(&["test", "test_name", "name"])
                    .context("the case map CSV needs a `test` column")?;
                let c = col(&["case", "case_id", "id", "key"])
                    .context("the case map CSV needs a `case` column")?;
                for r in body {
                    if let (Some(tn), Some(id)) = (r.get(t), r.get(c))
                        && !tn.trim().is_empty()
                        && !id.trim().is_empty()
                    {
                        m.add(tn.trim(), id.trim());
                    }
                }
            }
            "json" | "yaml" | "yml" => {
                let v: Value = if ext == "json" {
                    serde_json::from_str(&text)?
                } else {
                    serde_norway::from_str(&text)?
                };
                let o = v.as_object().context("the case map must be an object")?;
                for (k, v) in o {
                    match v {
                        Value::String(s) => m.add(k, s),
                        Value::Number(n) => m.add(k, &n.to_string()),
                        Value::Array(a) => {
                            for x in a {
                                match x {
                                    Value::String(s) => m.add(k, s),
                                    Value::Number(n) => m.add(k, &n.to_string()),
                                    _ => bail!("case map: {k}: IDs must be strings or numbers"),
                                }
                            }
                        }
                        _ => bail!("case map: {k}: expected an ID or a list of IDs"),
                    }
                }
            }
            _ => bail!("case map must be .csv, .json, .yaml or .yml"),
        }
        Ok(m)
    }
    fn add(&mut self, test: &str, id: &str) {
        self.by_test
            .entry(test.to_string())
            .or_default()
            .push(id.to_string());
    }

    /// The case IDs of `test` in `sys`, normalised (TestRail without its `C`).
    pub fn ids(&self, test: &TestResult, sys: System) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let mut push = |raw: &str| {
            let id = normalise(raw, sys);
            if !id.is_empty() && !out.contains(&id) {
                out.push(id);
            }
        };
        for r in &test.requirements {
            if let Some((s, id)) = external_id(r)
                && s == sys
            {
                push(id);
            }
        }
        for id in self.by_test.get(&test.name).into_iter().flatten() {
            match external_id(id) {
                Some((s, rest)) if s == sys => push(rest),
                Some(_) => {}
                None => push(id),
            }
        }
        out
    }
}

fn normalise(id: &str, sys: System) -> String {
    let id = id.trim();
    match sys {
        System::Testrail => id.trim_start_matches(['C', 'c']).to_string(),
        _ => id.to_string(),
    }
}

/// The combined result for one external case.
#[derive(Debug, Clone, PartialEq)]
pub struct CaseResult {
    pub case_id: String,
    pub outcome: Outcome,
    pub duration_s: f64,
    /// Masked: one line per test, then the first failure message.
    pub comment: String,
    /// First failure message (masked), for systems with an error field.
    pub error: String,
    pub tests: Vec<String>,
}

/// Facts about the run(s), for run names and descriptions.
#[derive(Debug, Clone, Default)]
pub struct RunInfo {
    pub name: String,
    pub started_at: String,
    pub finished_at: String,
    pub environments: Vec<String>,
    pub description: String,
}

impl RunInfo {
    pub fn of(runs: &[TestRun]) -> Self {
        let started_at = runs
            .iter()
            .map(super::run_started)
            .filter(|s| !s.is_empty())
            .min()
            .unwrap_or_default();
        let finished_at = runs
            .iter()
            .filter_map(|r| r.environment.get("finished_at").cloned())
            .max()
            .unwrap_or_else(super::now);
        let mut environments: Vec<String> = Vec::new();
        for r in runs {
            for k in ["browser", "project"] {
                if let Some(v) = r.environment.get(k)
                    && !environments.contains(v)
                {
                    environments.push(v.clone());
                }
            }
        }
        let mut description = String::new();
        for r in runs {
            let c = r.counts();
            let _ = writeln!(
                description,
                "{}: {} test(s), {} passed, {} failed, {} errors, {} skipped{}{}",
                r.name,
                c.tests,
                c.passed,
                c.failed,
                c.errors,
                c.skipped,
                r.environment
                    .get("base_url")
                    .map(|u| format!("; {}", mask(u)))
                    .unwrap_or_default(),
                r.environment
                    .get("pneumatic_version")
                    .map(|v| format!("; pneumatic {v}"))
                    .unwrap_or_default(),
            );
        }
        Self {
            name: runs
                .first()
                .map(|r| r.name.clone())
                .unwrap_or_else(|| "pneumatic run".into()),
            started_at,
            finished_at,
            environments,
            description: description.trim_end().to_string(),
        }
    }
}

/// Group the runs' results by external case ID. Returns the cases (in ID order) and the
/// tests that map to no case.
pub fn collect(runs: &[TestRun], map: &CaseMap, sys: System) -> (Vec<CaseResult>, Vec<String>) {
    let mut cases: BTreeMap<String, Vec<(&TestResult, String)>> = BTreeMap::new();
    let mut unmapped = Vec::new();
    for run in runs {
        let project = run
            .environment
            .get("project")
            .or_else(|| run.environment.get("browser"))
            .cloned()
            .unwrap_or_default();
        for r in &run.results {
            let ids = map.ids(r, sys);
            let label = if project.is_empty() {
                r.name.clone()
            } else {
                format!("{} [{project}]", r.name)
            };
            if ids.is_empty() {
                unmapped.push(label);
                continue;
            }
            for id in ids {
                cases.entry(id).or_default().push((r, label.clone()));
            }
        }
    }
    let out = cases
        .into_iter()
        .map(|(case_id, rs)| {
            let any = |o: Outcome| rs.iter().any(|(r, _)| r.outcome == o);
            let outcome = if any(Outcome::Failed) {
                Outcome::Failed
            } else if any(Outcome::Error) {
                Outcome::Error
            } else if any(Outcome::Passed) {
                Outcome::Passed
            } else {
                Outcome::Skipped
            };
            let mut comment = String::new();
            let mut error = String::new();
            for (r, label) in &rs {
                let first = r.message.lines().next().unwrap_or("");
                let _ = writeln!(
                    comment,
                    "{label}: {}{}",
                    format!("{:?}", r.outcome).to_ascii_lowercase(),
                    if first.is_empty() || r.outcome == Outcome::Passed {
                        String::new()
                    } else {
                        format!(": {}", mask(first))
                    }
                );
                if error.is_empty() && matches!(r.outcome, Outcome::Failed | Outcome::Error) {
                    error = mask(&r.message);
                }
            }
            CaseResult {
                case_id,
                outcome,
                duration_s: rs.iter().map(|(r, _)| r.duration_s).sum(),
                comment: comment.trim_end().to_string(),
                error,
                tests: rs.iter().map(|(_, l)| l.clone()).collect(),
            }
        })
        .collect();
    (out, unmapped)
}

/// What a publish did.
#[derive(Debug, Clone, Default)]
pub struct Summary {
    pub lines: Vec<String>,
    /// Tests with no case ID for this system.
    pub unmapped: Vec<String>,
    /// Cases the system did not accept or know (with why).
    pub not_published: Vec<String>,
}

/// RFC 3339 with an explicit offset (`+00:00`), which Xray and Azure DevOps both accept; run
/// timestamps without a zone are UTC.
pub(crate) fn with_offset(t: &str) -> String {
    let t = t.trim();
    if t.is_empty() {
        return super::now().replace('Z', "+00:00");
    }
    if let Some(s) = t.strip_suffix('Z') {
        return format!("{s}+00:00");
    }
    let tail = t.get(19..).unwrap_or("");
    if tail.contains(['+', '-']) {
        t.to_string()
    } else {
        format!("{t}+00:00")
    }
}

#[cfg(test)]
pub(crate) mod fake {
    //! An in-process HTTP/1.1 server for the publisher tests: records each request and answers
    //! from a routing function.
    use std::sync::{Arc, Mutex};

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[derive(Debug, Clone)]
    pub struct Seen {
        pub method: String,
        pub path: String,
        pub headers: Vec<(String, String)>,
        pub body: String,
    }

    impl Seen {
        pub fn header(&self, k: &str) -> Option<&str> {
            self.headers
                .iter()
                .find(|(n, _)| n.eq_ignore_ascii_case(k))
                .map(|(_, v)| v.as_str())
        }
        pub fn json(&self) -> serde_json::Value {
            serde_json::from_str(&self.body).unwrap()
        }
    }

    pub type Route = Arc<dyn Fn(&Seen) -> (u16, String) + Send + Sync>;

    /// Start the server; returns its base URL (`http://127.0.0.1:port`) and the requests seen.
    pub async fn start(route: Route) -> (String, Arc<Mutex<Vec<Seen>>>) {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s2 = seen.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = l.accept().await else {
                    return;
                };
                let seen = s2.clone();
                let route = route.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    let head_end = loop {
                        let n = sock.read(&mut tmp).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            break i + 4;
                        }
                    };
                    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
                    let mut lines = head.lines();
                    let first = lines.next().unwrap_or("");
                    let mut parts = first.split(' ');
                    let method = parts.next().unwrap_or("").to_string();
                    let path = parts.next().unwrap_or("").to_string();
                    let headers: Vec<(String, String)> = lines
                        .filter_map(|l| l.split_once(':'))
                        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
                        .collect();
                    let len: usize = headers
                        .iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                        .and_then(|(_, v)| v.parse().ok())
                        .unwrap_or(0);
                    while buf.len() < head_end + len {
                        let n = sock.read(&mut tmp).await.unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    let body =
                        String::from_utf8_lossy(&buf[head_end..(head_end + len).min(buf.len())])
                            .into_owned();
                    let s = Seen {
                        method,
                        path,
                        headers,
                        body,
                    };
                    let (code, resp) = route(&s);
                    seen.lock().unwrap().push(s);
                    let out = format!(
                        "HTTP/1.1 {code} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp}",
                        resp.len()
                    );
                    let _ = sock.write_all(out.as_bytes()).await;
                    let _ = sock.shutdown().await;
                });
            }
        });
        (format!("http://{addr}"), seen)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn runs() -> Vec<TestRun> {
        let mut chrome = TestRun::new("Smoke");
        chrome.timestamp = "2026-12-17T09:00:00".into();
        chrome.environment.insert("browser".into(), "chrome".into());
        chrome.add(TestResult::passed("banner", 1.5).with_requirements(&[
            "REQ-1",
            "ado:101",
            "xray:MED-1",
            "testrail:C501",
        ]));
        chrome.add(
            TestResult::failed("print", 2.0, "MRN 12345678 SSN 123-45-6789 missing")
                .with_requirements(&["ado:102", "xray:MED-2"]),
        );
        chrome.add(TestResult::skipped("later", "not ready").with_requirements(&["ado:103"]));
        chrome.add(TestResult::passed("mapped", 1.0));
        chrome.add(TestResult::passed("stray", 1.0));
        let mut edge = TestRun::new("Smoke");
        edge.timestamp = "2026-12-17T09:05:00".into();
        edge.environment.insert("browser".into(), "edge".into());
        edge.add(
            TestResult::error("banner", 0.5, "browser crashed").with_requirements(&["ado:101"]),
        );
        vec![chrome, edge]
    }

    pub(crate) fn map() -> CaseMap {
        let mut m = CaseMap::default();
        m.add("mapped", "ado:104");
        m.add("mapped", "testrail:C502");
        m.add("mapped", "xray:MED-3");
        m
    }

    #[test]
    fn collects_cases_worst_outcome_and_masks() {
        let (cases, unmapped) = collect(&runs(), &map(), System::Ado);
        let ids: Vec<&str> = cases.iter().map(|c| c.case_id.as_str()).collect();
        assert_eq!(ids, ["101", "102", "103", "104"]);
        assert_eq!(cases[0].outcome, Outcome::Error);
        assert_eq!(cases[0].tests, ["banner [chrome]", "banner [edge]"]);
        assert_eq!(cases[1].outcome, Outcome::Failed);
        assert!(!cases[1].comment.contains("123-45-6789"));
        assert!(!cases[1].error.contains("123-45-6789"));
        assert_eq!(cases[2].outcome, Outcome::Skipped);
        assert_eq!(unmapped, ["stray [chrome]"]);
        let (tr, _) = collect(&runs(), &map(), System::Testrail);
        let ids: Vec<&str> = tr.iter().map(|c| c.case_id.as_str()).collect();
        assert_eq!(ids, ["501", "502"]);
    }

    #[test]
    fn case_map_files() {
        let d = std::env::temp_dir().join(format!("pneumatic-casemap-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("m.csv"), "test,case\nlogin,ado:7\nlogin,xray:P-1\n").unwrap();
        std::fs::write(d.join("m.json"), r#"{"login": ["ado:7", 8], "x": "C9"}"#).unwrap();
        std::fs::write(d.join("m.yaml"), "login: ado:7\n").unwrap();
        let t = TestResult::passed("login", 1.0);
        let c = CaseMap::load(&d.join("m.csv")).unwrap();
        assert_eq!(c.ids(&t, System::Ado), ["7"]);
        assert_eq!(c.ids(&t, System::Xray), ["P-1"]);
        let j = CaseMap::load(&d.join("m.json")).unwrap();
        assert_eq!(j.ids(&t, System::Ado), ["7", "8"]);
        assert_eq!(
            j.ids(&TestResult::passed("x", 1.0), System::Testrail),
            ["9"]
        );
        let y = CaseMap::load(&d.join("m.yaml")).unwrap();
        assert_eq!(y.ids(&t, System::Ado), ["7"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn urls_and_offsets() {
        assert!(check_url("https://dev.azure.com/x").is_ok());
        assert!(check_url("http://127.0.0.1:9/x").is_ok());
        assert!(check_url("http://dev.azure.com/x").is_err());
        assert_eq!(
            with_offset("2026-12-17T09:00:00"),
            "2026-12-17T09:00:00+00:00"
        );
        assert_eq!(
            with_offset("2026-12-17T09:00:00Z"),
            "2026-12-17T09:00:00+00:00"
        );
        assert_eq!(
            with_offset("2026-12-17T09:00:00-05:00"),
            "2026-12-17T09:00:00-05:00"
        );
        assert_eq!(
            format!("{:?}", Auth::Bearer("sekrit".into())),
            "Auth::Bearer(<redacted>)"
        );
    }
}
