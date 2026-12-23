//! Every security check against synthetic fixture pages, with no browser.
//!
//! `tests/fixtures/security/issues/` holds pages with known problems and `clean/` the same
//! pages done right. The raw HTTP responses are served from a local socket and read back over
//! HTTP, then turned into the `Observations` and DOM facts the browser would have recorded, and
//! analysed as if the app lived at `https://app.example.test`. Each check must find its issue
//! on the issue pages and report nothing at all on the clean ones. Finally no finding, report,
//! trace or saved-login summary may contain a full personal-data value.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use pneumatic::leaks::{self, LeakKind, LeakSource};
use pneumatic::observe::{ConsoleEntry, MixedRequest, Observations, ResponseInfo, TlsInfo};
use pneumatic::overshare::{self, EndpointResult};
use pneumatic::report::{TestResult, TestRun};
use pneumatic::security::{self, CookieFact, Finding, PageFacts, SecurityReport, Severity};
use pneumatic::sensitive::{self, Scanner, Source, SourceKind};
use pneumatic::storage_state::{NameValue, OriginState, StateCookie, StorageState};
use pneumatic::trace::{Recorder, StepInput, TraceMode, TraceOptions};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const ORIGIN: &str = "https://app.example.test";
/// Full synthetic values that must never appear unmasked in any output.
const SECRETS: &[&str] = &[
    "123-45-6789",
    "(555) 010-0199",
    "alice.example@example.test",
    "4111 1111 1111 1111",
    "not-a-real-password",
    "synthetic-token",
    "synthetic-session-1",
];
const NOW: f64 = 1_790_000_000.0; // late 2026

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/security")
}

// ------------------------------------------------------------------------------------------
// a tiny HTTP server for the raw responses, and a client to read them back

async fn serve(root: PathBuf) -> std::net::SocketAddr {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = l.accept().await else {
                return;
            };
            let root = root.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let n = s.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req.split_whitespace().nth(1).unwrap_or("/");
                let file = root.join(path.trim_start_matches('/'));
                let body =
                    std::fs::read(&file).unwrap_or_else(|_| b"HTTP/1.1 404 Not Found\n\n".to_vec());
                s.write_all(&body).await.ok();
                s.shutdown().await.ok();
            });
        }
    });
    addr
}

struct Http {
    status: i64,
    headers: BTreeMap<String, String>,
    set_cookies: Vec<String>,
    body: String,
}

async fn get(addr: std::net::SocketAddr, path: &str) -> Http {
    let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
    s.write_all(format!("GET /{path} HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes())
        .await
        .unwrap();
    let mut raw = String::new();
    s.read_to_string(&mut raw).await.unwrap();
    let raw = raw.replace("\r\n", "\n");
    let (head, body) = raw.split_once("\n\n").unwrap_or((&raw, ""));
    let mut lines = head.lines();
    let status = lines
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let mut headers = BTreeMap::new();
    let mut set_cookies = Vec::new();
    for l in lines {
        let Some((k, v)) = l.split_once(':') else {
            continue;
        };
        let (k, v) = (k.trim().to_ascii_lowercase(), v.trim().to_string());
        if k == "set-cookie" {
            set_cookies.push(v);
        } else {
            headers.insert(k, v);
        }
    }
    Http {
        status,
        headers,
        set_cookies,
        body: body.to_string(),
    }
}

fn cookie(set_cookie: &str) -> CookieFact {
    let mut parts = set_cookie.split(';').map(str::trim);
    let name = parts
        .next()
        .and_then(|p| p.split_once('='))
        .map(|(n, _)| n.to_string())
        .unwrap_or_default();
    let mut c = CookieFact {
        name,
        domain: "app.example.test".into(),
        ..Default::default()
    };
    for p in parts {
        let lower = p.to_ascii_lowercase();
        if lower == "secure" {
            c.secure = true;
        } else if lower == "httponly" {
            c.http_only = true;
        } else if let Some(v) = lower.strip_prefix("samesite=") {
            c.same_site = match v {
                "lax" => "Lax",
                "strict" => "Strict",
                _ => "None",
            }
            .into();
        }
    }
    c
}

/// Visible text and hidden values of a page, a crude stand-in for pneumatic.js's collectors (the
/// jsdom test checks those on the same files).
fn page_text(html: &str) -> (String, Vec<(String, String)>) {
    let no_script = regex::Regex::new(r"(?s)<script.*?</script>").unwrap();
    let html = no_script.replace_all(html, " ");
    let hidden_re =
        regex::Regex::new(r#"<input type="hidden" name="([^"]+)" value="([^"]+)""#).unwrap();
    let attr_re = regex::Regex::new(r#"data-[a-z]+="([^"]+)""#).unwrap();
    let mut hidden: Vec<(String, String)> = hidden_re
        .captures_iter(&html)
        .map(|c| (format!("input[name={}]", &c[1]), c[2].to_string()))
        .collect();
    hidden.extend(
        attr_re
            .captures_iter(&html)
            .map(|c| ("[data-*]".to_string(), c[1].to_string())),
    );
    let tags = regex::Regex::new(r"<[^>]+>").unwrap();
    let text = tags.replace_all(&html, " ");
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    (text, hidden)
}

// ------------------------------------------------------------------------------------------
// one fixture set, run through every scan

struct Run {
    security: Vec<Finding>,
    leaks: Vec<Finding>,
    sensitive: SecurityReport,
    overshare: Vec<Finding>,
    overshare_endpoints: Vec<EndpointResult>,
}

impl Run {
    fn all(&self) -> Vec<&Finding> {
        self.security
            .iter()
            .chain(&self.leaks)
            .chain(&self.sensitive.findings)
            .chain(&self.overshare)
            .collect()
    }
    fn ids(&self) -> BTreeSet<String> {
        self.all().into_iter().map(|f| f.id.clone()).collect()
    }
}

async fn run(set: &str) -> Run {
    let root = fixtures();
    let addr = serve(root.clone()).await;
    let page = get(addr, &format!("{set}/page.http")).await;
    let api = get(addr, &format!("{set}/api.http")).await;
    let error = get(addr, &format!("{set}/error.http")).await;
    assert_eq!(page.status, 200, "fixture server");
    let browser: Value = serde_json::from_str(
        &std::fs::read_to_string(root.join(set).join("browser.json")).unwrap(),
    )
    .unwrap();
    let mut facts: PageFacts =
        serde_json::from_str(&std::fs::read_to_string(root.join(set).join("facts.json")).unwrap())
            .unwrap();
    let url = format!(
        "{ORIGIN}/records{}",
        browser["query"].as_str().unwrap_or("")
    );
    facts.url = url.clone();

    let tls = &browser["tls"];
    let mut obs = Observations::default();
    obs.responses.push(ResponseInfo {
        url: url.clone(),
        status: page.status,
        mime: "text/html".into(),
        resource_type: "Document".into(),
        headers: page.headers.clone(),
        security_state: browser["security_state"].as_str().unwrap_or("").into(),
        tls: Some(TlsInfo {
            protocol: tls["protocol"].as_str().unwrap().into(),
            cipher: tls["cipher"].as_str().unwrap().into(),
            subject: tls["subject"].as_str().unwrap().into(),
            issuer: tls["issuer"].as_str().unwrap().into(),
            valid_to: tls["valid_to"].as_f64().unwrap(),
        }),
        ..Default::default()
    });
    obs.responses.push(ResponseInfo {
        url: format!("{ORIGIN}/api/records/REC-0042"),
        status: api.status,
        mime: "application/json".into(),
        resource_type: "Fetch".into(),
        headers: api.headers.clone(),
        security_state: "secure".into(),
        ..Default::default()
    });
    obs.responses.push(ResponseInfo {
        url: format!("{ORIGIN}/records/broken"),
        status: error.status,
        mime: "text/html".into(),
        resource_type: "Document".into(),
        headers: error.headers.clone(),
        security_state: "secure".into(),
        ..Default::default()
    });
    // the record page loaded last
    obs.responses.swap(0, 2);
    for m in browser["mixed_content"].as_array().unwrap() {
        obs.mixed_content.push(MixedRequest {
            url: m["url"].as_str().unwrap().into(),
            kind: m["kind"].as_str().unwrap().into(),
            resource_type: m["resource_type"].as_str().unwrap().into(),
        });
    }
    for c in browser["console"].as_array().unwrap() {
        obs.console.push(ConsoleEntry {
            time: NOW,
            level: c["level"].as_str().unwrap().into(),
            source: c["source"].as_str().unwrap().into(),
            text: c["text"].as_str().unwrap().into(),
            url: url.clone(),
        });
    }
    let cookies: Vec<CookieFact> = page.set_cookies.iter().map(|c| cookie(c)).collect();

    // headers, cookies, forms, storage, URLs, console, TLS
    let security_findings = security::analyze(&facts, &obs, &cookies, NOW);

    // leaky errors: headers and console from the observations, plus the bodies
    let mut leak_sources = leaks::sources_from(&obs);
    for (r, body) in [
        ("Document 200 /records", &page.body),
        ("Fetch 200 /api/records/REC-0042", &api.body),
        ("Document 500 /records/broken", &error.body),
    ] {
        leak_sources.push(LeakSource {
            kind: LeakKind::Body,
            location: r.into(),
            name: String::new(),
            text: body.clone(),
        });
    }
    let leak_findings = leaks::analyze(&url, &leak_sources, 3);

    // personal data in the page and the API
    let (visible, hidden) = page_text(&page.body);
    let page_arc = std::sync::Arc::new(visible.clone());
    let mut sources = vec![Source {
        kind: SourceKind::Visible,
        location: "body".into(),
        text: visible.clone(),
        page_text: None,
    }];
    for (loc, v) in &hidden {
        sources.push(Source {
            kind: if loc.starts_with("input") {
                SourceKind::Hidden
            } else {
                SourceKind::Attribute
            },
            location: loc.clone(),
            text: v.clone(),
            page_text: None,
        });
    }
    sources.push(Source {
        kind: SourceKind::Network,
        location: "GET /api/records/REC-0042".into(),
        text: api.body.clone(),
        page_text: Some(page_arc),
    });
    let sc = Scanner::default_ref();
    let hits = sc.scan(&sources);
    let sensitive_report = sensitive::to_report(&url, &hits, 3);

    // over-sharing APIs
    let body: Value = serde_json::from_str(api.body.trim()).unwrap();
    let (fields, shown, not_judged, not_shown) = overshare::analyze_body(sc, &visible, &body);
    let endpoints = vec![EndpointResult {
        url: format!("{ORIGIN}/api/records/REC-0042"),
        status: api.status,
        fields,
        shown,
        not_judged,
        not_shown,
    }];
    let overshare_findings = overshare::findings_for(&url, &endpoints);

    Run {
        security: security_findings,
        leaks: leak_findings,
        sensitive: sensitive_report,
        overshare: overshare_findings,
        overshare_endpoints: endpoints,
    }
}

fn assert_has(r: &Run, expected: &[&str]) {
    let ids = r.ids();
    let missing: Vec<&&str> = expected.iter().filter(|e| !ids.contains(**e)).collect();
    assert!(missing.is_empty(), "missing {missing:?}; found {ids:?}");
}

fn assert_masked(label: &str, text: &str) {
    for s in SECRETS {
        assert!(
            !text.contains(s),
            "{label} shows the full value {s:?}:\n{text}"
        );
    }
}

// ------------------------------------------------------------------------------------------
// tests

#[tokio::test]
async fn issue_pages_trip_every_check() {
    let r = run("issues").await;
    // headers
    assert_has(
        &r,
        &[
            "header.csp_missing",
            "header.clickjacking",
            "header.hsts_missing",
            "header.nosniff",
            "header.referrer_policy",
            "header.permissions_policy",
            "header.version_disclosure",
            "header.cache",
        ],
    );
    // transport and TLS
    assert_has(
        &r,
        &[
            "tls.old_protocol",
            "tls.cert_expired",
            "tls.state",
            "transport.mixed_content",
        ],
    );
    // cookies and CORS
    assert_has(
        &r,
        &[
            "cookie.httponly",
            "cookie.secure",
            "cookie.samesite_missing",
            "cookie.samesite_none",
            "cors.wildcard_credentials",
        ],
    );
    // forms, storage, URLs, console
    assert_has(
        &r,
        &[
            "form.password_autocomplete",
            "form.password_http_action",
            "form.password_get",
            "form.http_action",
            "storage.tokens",
            "link.noopener",
            "disclosure.url",
            "disclosure.console",
            "disclosure.stack_trace",
            "csp.violation",
            "console.errors",
        ],
    );
    // leaky errors
    assert_has(
        &r,
        &[
            "leak-sql-error",
            "leak-connection-string",
            "leak-error-page",
            "leak-stack-dotnet",
            "leak-blazor-unhandled",
            "leak-internal-path",
            "leak-private-ip",
            "leak-version-header",
            "leak-debug-header",
            "leak-source-map",
        ],
    );
    // personal data: hidden SSN, attribute email, API values
    assert_has(
        &r,
        &[
            "sensitive-ssn-hidden",
            "sensitive-email-attribute",
            "sensitive-ssn-network",
            "sensitive-card-network",
            "api-overshare-sensitive",
        ],
    );
    let e = &r.overshare_endpoints[0];
    assert_eq!(e.fields, 6);
    assert!(e.shown >= 2, "id and name are on the page: {e:?}");
    // the worst issues are high severity, so the default gate fails the test
    let high: Vec<&Finding> = r
        .all()
        .into_iter()
        .filter(|f| f.severity == Severity::High)
        .collect();
    for id in [
        "cors.wildcard_credentials",
        "form.password_get",
        "tls.cert_expired",
        "leak-sql-error",
        "sensitive-ssn-hidden",
    ] {
        assert!(high.iter().any(|f| f.id == id), "{id} should be HIGH");
    }
}

#[tokio::test]
async fn clean_pages_report_nothing() {
    let r = run("clean").await;
    let all: Vec<String> = r
        .all()
        .iter()
        .map(|f| format!("{} {:?}: {} [{}]", f.id, f.severity, f.title, f.evidence))
        .collect();
    assert!(
        all.is_empty(),
        "clean pages must produce no findings:\n{}",
        all.join("\n")
    );
    assert!(r.overshare_endpoints[0].not_shown.is_empty());
}

#[tokio::test]
async fn findings_and_reports_never_show_full_values() {
    let r = run("issues").await;
    for f in r.all() {
        assert_masked(
            &format!("finding {}", f.id),
            &format!("{} {} {} {}", f.title, f.detail, f.evidence, f.url),
        );
    }
    let mut report = SecurityReport {
        url: format!("{ORIGIN}/records"),
        findings: r.all().into_iter().cloned().collect(),
        note: security::NOTE.into(),
    };
    report
        .findings
        .sort_by_key(|f| std::cmp::Reverse(f.severity));
    assert_masked("security markdown", &report.to_markdown());
    assert_masked(
        "overshare markdown",
        &serde_json::to_string(&r.overshare_endpoints).unwrap(),
    );

    // JUnit and HTML reports carry the finding lines as notes
    let mut run = TestRun::new("security");
    let mut t = TestResult::failed("records", 1.0, "3 findings at or above HIGH");
    for f in r.all() {
        t = t.with_note(&format!(
            "{:?} {}: {} [{}]",
            f.severity, f.id, f.title, f.evidence
        ));
    }
    run.add(t);
    assert_masked("junit", &run.junit_xml());
    assert_masked("html", &run.html());
}

#[test]
fn traces_mask_urls_typed_text_and_snapshots() {
    let dir = std::env::temp_dir().join(format!("pneumatic-sec-trace-{}", std::process::id()));
    let opts = TraceOptions {
        mode: TraceMode::On,
        dir: dir.clone(),
        name: "masking".into(),
        screenshots: false,
        snapshots: true,
        quality: 50,
    };
    let mut rec = Recorder::new(opts, NOW).unwrap();
    let mut obs = Observations::default();
    obs.console.push(ConsoleEntry {
        time: NOW,
        level: "log".into(),
        source: "console".into(),
        text: "customer ssn 123-45-6789 phone (555) 010-0199".into(),
        url: String::new(),
    });
    rec.push(
        StepInput {
            action: "fill".into(),
            target: "#password".into(),
            detail: "not-a-real-password".into(),
            start: NOW,
            end: NOW + 0.1,
            error: None,
            url: format!("{ORIGIN}/records?ssn=123-45-6789&access_token=synthetic-token"),
            screenshot: None,
            snapshot: Some(
                "heading \"Alice\" text \"SSN 123-45-6789\" text \"alice.example@example.test\""
                    .into(),
            ),
        },
        &obs,
    )
    .unwrap();
    let folder = rec.finish(Some(false), &obs, NOW + 1.0).unwrap().unwrap();
    let mut all = String::new();
    for e in std::fs::read_dir(&folder).unwrap() {
        let p = e.unwrap().path();
        if p.is_file() {
            all.push_str(&std::fs::read_to_string(&p).unwrap_or_default());
        }
    }
    std::fs::remove_dir_all(&dir).ok();
    assert!(!all.is_empty(), "trace written");
    // the viewer's own sample text is fine; the recorded values must be masked
    let data_start = all.find("masking").unwrap_or(0);
    assert_masked("trace", &all[data_start..]);
}

#[test]
fn retain_on_failure_deletes_passing_traces() {
    let dir = std::env::temp_dir().join(format!("pneumatic-sec-retain-{}", std::process::id()));
    let opts = TraceOptions {
        mode: TraceMode::RetainOnFailure,
        dir: dir.clone(),
        name: "passing".into(),
        screenshots: false,
        snapshots: false,
        quality: 50,
    };
    let rec = Recorder::new(opts, NOW).unwrap();
    let out = rec
        .finish(Some(true), &Observations::default(), NOW)
        .unwrap();
    assert!(out.is_none());
    assert!(
        !dir.join("passing").exists(),
        "a passing trace leaves nothing behind"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn saved_login_is_private_and_never_printed() {
    let dir = std::env::temp_dir().join(format!("pneumatic-sec-state-{}", std::process::id()));
    let path = dir.join("login.json");
    let st = StorageState {
        cookies: vec![StateCookie {
            name: "SessionId".into(),
            value: "synthetic-session-1".into(),
            domain: "app.example.test".into(),
            path: "/".into(),
            expires: -1.0,
            http_only: true,
            secure: true,
            same_site: "Lax".into(),
        }],
        origins: vec![OriginState {
            origin: ORIGIN.into(),
            local_storage: vec![NameValue {
                name: "auth_token".into(),
                value: "synthetic-token".into(),
            }],
            session_storage: vec![],
        }],
    };
    st.save(&path).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "login state readable by its owner only");
    }
    assert_eq!(StorageState::load(&path).unwrap(), st);
    let summary = st.summary();
    assert!(
        summary.contains("SessionId") && summary.contains("1 localStorage"),
        "{summary}"
    );
    assert_masked("login summary", &summary);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn active_session_checks_need_an_explicit_opt_in() {
    assert!(pneumatic::session::gate(false).is_err());
    assert!(pneumatic::session::gate(true).is_ok());
}

#[test]
fn custom_patterns_are_found_and_masked() {
    let opts: sensitive::SensitiveOptions = serde_json::from_value(serde_json::json!({
        "patterns": [{"name": "member_id", "regex": "\\bMBR-\\d{6}\\b", "severity": "high"}]
    }))
    .unwrap();
    let sc = Scanner::new(&opts).unwrap();
    let found = sc.find("member MBR-123456 on file", "body");
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].0, "member_id");
    assert!(!found[0].1.contains("123456"), "masked: {}", found[0].1);
    assert!(!sc.mask_text("MBR-123456").contains("123456"));
}

/// Rule variants the fixture pages do not cover, each with a passing counterpart.
#[test]
fn rule_variants_and_their_fixes() {
    let doc = |url: &str, headers: &[(&str, &str)], kind: &str| ResponseInfo {
        url: url.into(),
        status: 200,
        resource_type: kind.into(),
        headers: headers
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
        security_state: "secure".into(),
        ..Default::default()
    };
    let ids = |obs: &Observations, url: &str| -> BTreeSet<String> {
        let facts = PageFacts {
            url: url.into(),
            ..Default::default()
        };
        security::analyze(&facts, obs, &[], NOW)
            .into_iter()
            .map(|f| f.id)
            .collect()
    };
    let page = format!("{ORIGIN}/records");
    let mut obs = Observations::default();
    obs.responses.push(doc(
        &page,
        &[
            (
                "content-security-policy",
                "script-src 'self' 'unsafe-inline' 'unsafe-eval'",
            ),
            ("strict-transport-security", "max-age=600"),
        ],
        "Document",
    ));
    obs.responses.push(doc(
        &format!("{ORIGIN}/api/a"),
        &[("access-control-allow-origin", "null")],
        "Fetch",
    ));
    obs.responses.push(doc(
        &format!("{ORIGIN}/api/b"),
        &[("access-control-allow-origin", "*")],
        "Fetch",
    ));
    let got = ids(&obs, &page);
    for id in [
        "header.csp_unsafe_inline",
        "header.csp_unsafe_eval",
        "header.hsts_short",
        "cors.null_origin",
        "cors.wildcard",
    ] {
        assert!(got.contains(id), "missing {id}: {got:?}");
    }
    // fixed: nonce-based CSP, a year of HSTS, a named origin
    let mut fixed = Observations::default();
    fixed.responses.push(doc(
        &page,
        &[
            ("content-security-policy", "script-src 'self' 'nonce-abc'"),
            ("strict-transport-security", "max-age=31536000"),
        ],
        "Document",
    ));
    fixed.responses.push(doc(
        &format!("{ORIGIN}/api/a"),
        &[("access-control-allow-origin", ORIGIN)],
        "Fetch",
    ));
    let got = ids(&fixed, &page);
    for id in [
        "header.csp_unsafe_inline",
        "header.csp_unsafe_eval",
        "header.hsts_short",
        "cors.null_origin",
        "cors.wildcard",
    ] {
        assert!(!got.contains(id), "{id} on the fixed page");
    }

    // plain HTTP and a certificate close to expiry
    let http_page = "http://app.example.test/records";
    let mut o = Observations::default();
    let mut d = doc(http_page, &[], "Document");
    d.tls = Some(TlsInfo {
        protocol: "TLS 1.3".into(),
        valid_to: NOW + 5.0 * 86400.0,
        ..Default::default()
    });
    o.responses.push(d);
    let got = ids(&o, http_page);
    assert!(
        got.contains("transport.http") && got.contains("tls.cert_expiring"),
        "{got:?}"
    );

    // stack traces from other platforms, and a clean error page
    let src = |text: &str| LeakSource {
        kind: LeakKind::Body,
        location: "Document 500 /x".into(),
        name: String::new(),
        text: text.into(),
    };
    let leak_ids = |s: &[LeakSource]| -> BTreeSet<String> {
        leaks::analyze(&page, s, 3)
            .into_iter()
            .map(|f| f.id)
            .collect()
    };
    let got = leak_ids(&[
        src("java.lang.NullPointerException\n\tat com.example.Records.find(Records.java:42)"),
        src("Traceback (most recent call last):\n  File \"app.py\", line 3"),
        src("TypeError: x is undefined\n    at find (/srv/app/records.js:10:5)"),
    ]);
    for id in ["leak-stack-java", "leak-stack-python", "leak-stack-node"] {
        assert!(got.contains(id), "missing {id}: {got:?}");
    }
    assert!(leak_ids(&[src("Something went wrong. Reference 7f3a.")]).is_empty());

    // over-sharing of fields that are not sensitive by name or pattern
    let sc = Scanner::default_ref();
    let body: Value = serde_json::json!({"id": "REC-0042", "ward": "North", "bed": "12B"});
    let (fields, shown, not_judged, not_shown) =
        overshare::analyze_body(sc, "Record REC-0042", &body);
    let e = EndpointResult {
        url: format!("{ORIGIN}/api/records/REC-0042"),
        status: 200,
        fields,
        shown,
        not_judged,
        not_shown,
    };
    let f = overshare::findings_for(&page, &[e]);
    assert!(
        f.iter()
            .any(|f| f.id == "api-overshare-fields" && f.severity == Severity::Info),
        "{f:?}"
    );
    assert!(!f.iter().any(|f| f.id == "api-overshare-sensitive"));
}
