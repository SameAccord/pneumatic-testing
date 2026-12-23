//! The access-control analyzer against the fixture app, with no browser.
//!
//! The fixture has two endpoints done right (`/admin`, `/api/admin/users`: sign-in, then the
//! admin role) and two broken on purpose (`/api/admin/audit` never checks the role,
//! `/api/export` never checks the session). This signs in as `admin` and as `clerk` over plain
//! HTTP, fetches every URL as admin (baseline), with no session and as clerk, turns the answers
//! into the probes a browser would report and runs the analyzer. It must flag exactly the two
//! broken endpoints, stay silent on the correct ones, and never print response content.

use std::net::SocketAddr;

use pneumatic::access::{
    self, ANONYMOUS, AccessRule, AccessSpec, Expect, Kind, Outcome, Probe, Target,
};
use pneumatic::observe::{Observations, ResponseInfo};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

struct Http {
    status: i64,
    location: Option<String>,
    set_cookie: Option<String>,
    body: String,
}

async fn http(addr: SocketAddr, method: &str, path: &str, cookie: &str, body: &str) -> Http {
    let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
    let c = if cookie.is_empty() {
        String::new()
    } else {
        format!("Cookie: {cookie}\r\n")
    };
    s.write_all(
        format!(
            "{method} {path} HTTP/1.1\r\nHost: x\r\n{c}Content-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .as_bytes(),
    )
    .await
    .unwrap();
    let mut raw = String::new();
    s.read_to_string(&mut raw).await.unwrap();
    let (head, body) = raw.split_once("\r\n\r\n").unwrap_or((&raw, ""));
    let header = |name: &str| {
        head.lines().find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.trim()
                .eq_ignore_ascii_case(name)
                .then(|| v.trim().to_string())
        })
    };
    Http {
        status: head
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0),
        location: header("location"),
        set_cookie: header("set-cookie"),
        body: body.to_string(),
    }
}

async fn sign_in(addr: SocketAddr, user: &str) -> String {
    let r = http(addr, "POST", "/api/login", "", &format!("username={user}")).await;
    r.set_cookie
        .expect("session cookie")
        .split(';')
        .next()
        .unwrap()
        .to_string()
}

/// What a browser would report: a page follows redirects and ends somewhere; an API call
/// fetched with `redirect: 'manual'` reports the redirect itself.
async fn probe(addr: SocketAddr, origin: &str, t: &Target, cookie: &str) -> Probe {
    let path = t.url.strip_prefix(origin).unwrap();
    let mut r = http(addr, "GET", path, cookie, "").await;
    let mut final_url = t.url.clone();
    if t.kind == Kind::Api && (300..400).contains(&r.status) {
        return Probe {
            redirected: true,
            ..Default::default()
        };
    }
    for _ in 0..5 {
        let Some(loc) = r
            .location
            .clone()
            .filter(|_| (300..400).contains(&r.status))
        else {
            break;
        };
        final_url = format!("{origin}{loc}");
        r = http(addr, "GET", &loc, cookie, "").await;
    }
    Probe {
        status: r.status,
        final_url,
        text: r.body,
        ..Default::default()
    }
}

#[tokio::test]
async fn flags_the_broken_endpoints_and_only_those() {
    let (addr, _task) = pneumatic::fixture::serve("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{addr}");
    let admin = sign_in(addr, "admin.example").await;
    let clerk = sign_in(addr, "clerk.example").await;

    // what the admin's test run recorded: the admin page, its API calls, a POST and a logout
    let mut obs = Observations::default();
    for (id, path, ty, method) in [
        ("1", "/admin", "Document", "GET"),
        ("2", "/api/admin/users", "Fetch", "GET"),
        ("3", "/api/admin/audit", "Fetch", "GET"),
        ("4", "/api/export", "XHR", "GET"),
        ("5", "/api/login", "Fetch", "POST"),
        ("6", "/logout", "Document", "GET"),
    ] {
        obs.responses.push(ResponseInfo {
            request_id: id.into(),
            url: format!("{origin}{path}"),
            status: 200,
            resource_type: ty.into(),
            ..Default::default()
        });
        obs.record_method(id, method);
    }
    let spec = AccessSpec {
        rules: vec![AccessRule {
            url: "**/admin{,/**}".into(),
            allow: vec!["admin".into()],
        }],
        ..Default::default()
    };
    let (targets, notes) = access::targets(&obs, &format!("{origin}/admin"), &spec).unwrap();
    assert_eq!(targets.len(), 4, "{targets:?}");
    assert!(notes.iter().any(|n| n.contains("not GET")));
    assert!(
        notes.iter().any(|n| n.contains("skip")),
        "logout is never replayed"
    );

    let mut baseline = Vec::new();
    let mut anon = Vec::new();
    let mut as_clerk = Vec::new();
    for t in &targets {
        baseline.push(probe(addr, &origin, t, &admin).await);
        anon.push(probe(addr, &origin, t, "").await);
        as_clerk.push(probe(addr, &origin, t, &clerk).await);
    }
    let r = access::analyze(
        &targets,
        &baseline,
        &[(ANONYMOUS.into(), anon), ("clerk".into(), as_clerk)],
        &spec,
        notes,
        &format!("{origin}/admin"),
    )
    .unwrap();

    let found: Vec<(&str, &str)> = r
        .report
        .findings
        .iter()
        .map(|f| (f.id.as_str(), f.url.trim_start_matches(&origin)))
        .collect();
    assert_eq!(
        found,
        vec![
            ("access-role", "/api/admin/audit"),
            ("access-anonymous", "/api/export"),
            ("access-review", "/admin"),
        ],
        "{}",
        r.to_markdown()
    );

    // the correct endpoints are denied for both, for the right reason
    let row = |url: &str, who: &str| {
        r.rows
            .iter()
            .find(|x| x.url == format!("{origin}{url}") && x.identity == who)
            .unwrap()
            .outcome
            .clone()
    };
    assert_eq!(
        row("/admin", ANONYMOUS),
        Outcome::Denied {
            reason: "sent to /".into()
        }
    );
    assert_eq!(
        row("/admin", "clerk"),
        Outcome::Denied {
            reason: "403".into()
        }
    );
    assert_eq!(
        row("/api/admin/users", ANONYMOUS),
        Outcome::Denied {
            reason: "401".into()
        }
    );
    assert_eq!(
        row("/api/admin/users", "clerk"),
        Outcome::Denied {
            reason: "403".into()
        }
    );
    assert_eq!(
        row("/api/admin/audit", ANONYMOUS),
        Outcome::Denied {
            reason: "401".into()
        }
    );
    // no rule covers the export, so for clerk it is listed for review, not failed
    let export = r
        .rows
        .iter()
        .find(|x| x.url.ends_with("/api/export") && x.identity == "clerk")
        .unwrap();
    assert_eq!(export.expect, Expect::Unknown);
    assert!(matches!(export.outcome, Outcome::Allowed { .. }));

    // no response content in any output, only masked URLs, statuses and how alike
    let out = format!("{}{}", r.to_markdown(), serde_json::to_string(&r).unwrap());
    for secret in [
        "123-45-6789",
        "Example, Alice",
        "changed role of",
        "nurse.example",
    ] {
        assert!(!out.contains(secret), "{secret} leaked into the report");
    }
}

#[test]
fn needs_the_explicit_opt_in() {
    let e = access::gate(false).unwrap_err().to_string();
    assert!(e.contains("--allow-active-checks"));
}
