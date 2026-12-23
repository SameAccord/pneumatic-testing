//! Every active security check, and the third-party script scan, against the fixture app in a
//! real browser, then all findings as one SARIF file.
//!
//! The fixture has a hole for each check and, for most, the same thing done right next to it
//! (see `src/fixture/active.rs`). The run fails when a check misses a hole or flags the part
//! that is done right.
//!
//! `cargo run --example active_checks` (needs Chrome or Edge; PNEUMATIC_CHROME picks one).

use std::time::Duration;

use anyhow::{Result, bail, ensure};
use pneumatic::access::Identity;
use pneumatic::sarif::Sarif;
use pneumatic::security::SecurityReport;
use pneumatic::{
    Driver, LaunchOptions, State, Tab, csrf, domxss, idor, lockout, redirect, signalr, thirdparty,
};

fn expect(problems: &mut Vec<String>, name: &str, r: &SecurityReport, want: &[&str], not: &[&str]) {
    let got = ids(r);
    println!("{name}: {got:?}");
    for w in want {
        if !got.iter().any(|g| g == w) {
            problems.push(format!("{name}: expected {w}"));
        }
    }
    for n in not {
        if r.findings
            .iter()
            .any(|f| f.url.contains(n) || f.title.contains(n))
        {
            problems.push(format!("{name}: should not flag {n}"));
        }
    }
}

fn ids(r: &SecurityReport) -> Vec<String> {
    r.findings
        .iter()
        .map(|f| format!("{}:{}", f.id, f.severity.label()))
        .collect()
}

async fn sign_in(tab: &Tab, base: &str, user: &str) -> Result<()> {
    tab.goto(&format!("{base}/")).await?;
    let ok = tab
        .eval(&format!(
            "fetch('/api/login', {{ method: 'POST', body: 'username={user}' }}).then(r => r.ok)"
        ))
        .await?;
    ensure!(
        ok == serde_json::Value::Bool(true),
        "sign-in as {user} failed"
    );
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let (addr, server) = pneumatic::fixture::serve("127.0.0.1:0").await?;
    let base = format!("http://{addr}");
    let mut sarif = Sarif::new();
    let mut problems: Vec<String> = Vec::new();

    // 0. the proxy flags reach the browser: a dead proxy makes even loopback fail
    {
        let d = Driver::launch(LaunchOptions {
            proxy: Some("127.0.0.1:9".into()),
            timeout: Duration::from_secs(10),
            ..Default::default()
        })
        .await?;
        let t = d.new_tab().await?;
        let r = t.goto(&format!("{base}/")).await;
        let title = t.title().await.unwrap_or_default();
        println!(
            "proxy: navigation through a dead proxy -> {:?} / title {title:?}",
            r.as_ref()
                .err()
                .map(|e| e.to_string().lines().next().unwrap_or("").to_string())
        );
        ensure!(
            r.is_err() || !title.contains("Sign in"),
            "the page loaded around the proxy"
        );
        d.close().await?;
    }

    let driver = Driver::launch(LaunchOptions::default()).await?;
    let tab = driver.new_tab().await?;
    sign_in(&tab, &base, "admin.example").await?;

    // a lower-privilege account for the SignalR check
    let clerk = {
        let ctx = driver.new_context().await?;
        let t = driver.new_tab_in(&ctx).await?;
        sign_in(&t, &base, "clerk.example").await?;
        let st = t.storage_state().await?;
        driver.close_context(ctx).await?;
        Identity::new("clerk", st)
    };

    // 1. IDOR
    tab.clear_observations();
    tab.goto(&format!("{base}/app")).await?;
    tab.eval("fetch('/api/record?id=REC-0042').then(r => r.status)")
        .await?;
    let r = idor::check(
        &driver,
        &tab,
        &idor::IdorCheck {
            allow_active: true,
            spec: idor::IdorSpec {
                swaps: vec![idor::Swap {
                    from: "REC-0042".into(),
                    to: "REC-0044".into(),
                }],
                ..Default::default()
            },
        },
    )
    .await?;
    println!("{}", r.to_markdown());
    expect(
        &mut problems,
        "idor",
        &r.report,
        &[
            "idor-swap:HIGH",
            "idor-server-error:LOW",
            "idor-review:INFO",
        ],
        &[],
    );
    sarif.add_report("idor", &r.report);

    // 2. CSRF
    tab.clear_observations();
    tab.goto(&format!("{base}/csrf")).await?;
    tab.fill("#note", "synthetic note").await?;
    tab.click("#save").await?;
    tab.wait_for("text=save 200", State::Visible).await?;
    tab.click("#add").await?;
    tab.wait_for("text=add 201", State::Visible).await?;
    let r = csrf::check(
        &driver,
        &tab,
        &csrf::CsrfCheck {
            allow_active: true,
            spec: Default::default(),
        },
    )
    .await?;
    println!("{}", r.to_markdown());
    // the session cookie is SameSite=Lax, so the forged write is MEDIUM rather than HIGH
    expect(
        &mut problems,
        "csrf",
        &r.report,
        &["csrf:MEDIUM", "csrf-origin-not-checked:INFO"],
        &[],
    );
    if r.report
        .findings
        .iter()
        .any(|f| f.id == "csrf" && f.url.contains("/csrf/save"))
    {
        problems.push("csrf: the token-checked /csrf/save was flagged".into());
    }
    sarif.add_report("csrf", &r.report);

    // 3. open redirect
    let r = redirect::check(
        &driver,
        &tab,
        &redirect::RedirectCheck {
            allow_active: true,
            spec: redirect::RedirectSpec {
                urls: vec![
                    "/redirect-login?ReturnUrl=%2Fapp".into(),
                    "/redirect-safe?ReturnUrl=%2Fapp".into(),
                ],
                ..Default::default()
            },
        },
    )
    .await?;
    println!("{}", r.to_markdown());
    expect(
        &mut problems,
        "redirect",
        &r.report,
        &["open-redirect:MEDIUM"],
        &["/redirect-safe"],
    );
    sarif.add_report("redirect", &r.report);

    // 4. DOM XSS
    tab.clear_observations();
    tab.goto(&format!("{base}/xss?q=books&s=maps")).await?;
    let r = domxss::check(
        &driver,
        &tab,
        &domxss::XssCheck {
            allow_active: true,
            spec: domxss::XssSpec {
                max_pages: 1,
                ..Default::default()
            },
        },
    )
    .await?;
    println!("{}", r.to_markdown());
    expect(
        &mut problems,
        "domxss",
        &r.report,
        &["xss-html-injection:HIGH", "dom-xss-code-sink:HIGH"],
        &["`s`", "`city`"],
    );
    for want in ["query parameter `q`", "field `name`", "URL fragment"] {
        if !r.report.findings.iter().any(|f| f.title.contains(want)) {
            problems.push(format!("domxss: expected a finding for the {want}"));
        }
    }
    sarif.add_report("domxss", &r.report);

    // 5. third-party scripts (passive)
    tab.goto(&format!("{base}/scripts")).await?;
    let _ = tab.wait_for("text=jQuery 1.12.4", State::Visible).await;
    let r = thirdparty::scan(&tab).await?;
    println!("{}", r.to_markdown());
    expect(
        &mut problems,
        "scripts",
        &r,
        &[
            "sri-missing:MEDIUM",
            "vulnerable-library:MEDIUM",
            "third-party-script:INFO",
        ],
        &["site.js"],
    );
    sarif.add_report("scripts", &r);

    // 6. SignalR
    tab.clear_observations();
    tab.goto(&format!("{base}/hub")).await?;
    tab.wait_for("body[data-ready='1']", State::Attached)
        .await?;
    let r = signalr::check(
        &driver,
        &tab,
        &signalr::SignalrCheck {
            allow_active: true,
            spec: signalr::SignalrSpec {
                rules: vec![
                    signalr::HubRule {
                        method: "**/AdminStats".into(),
                        allow: vec!["admin".into()],
                    },
                    signalr::HubRule {
                        method: "**/ExportAll".into(),
                        allow: vec!["admin".into()],
                    },
                ],
                ..Default::default()
            },
            identities: vec![clerk],
        },
    )
    .await?;
    println!("{}", r.to_markdown());
    expect(
        &mut problems,
        "signalr",
        &r.report,
        &[
            "signalr-method-access:HIGH",
            "signalr-cross-origin:MEDIUM",
            "signalr-method-review:INFO",
        ],
        &["ExportAll"],
    );
    sarif.add_report("signalr", &r.report);

    // 7. login lockout: never locks, then locks after three
    for (path, want) in [
        ("/login-pw", "login-no-throttling:MEDIUM"),
        ("/login-pw?lock=1", "login-throttled:INFO"),
    ] {
        let mut o = lockout::LockoutCheck::new(&format!("{base}{path}"), "clerk.example");
        o.allow_active = true;
        o.username_selector = "#user".into();
        o.password_selector = "#pw".into();
        o.submit_selector = "#signin".into();
        o.attempts = 6;
        o.settle = Duration::from_millis(400);
        let r = lockout::check(&driver, &o).await?;
        println!("{}", r.to_markdown());
        expect(&mut problems, "lockout", &r.report, &[want], &[]);
        sarif.add_report("lockout", &r.report);
    }

    // 8. Blazor-style circuit after logout (last: it ends the session). The safe page asks
    // the server again on navigation; the broken one keeps rendering.
    for (path, want) in [
        ("/circuit", Some("blazor-circuit-after-logout:MEDIUM")),
        ("/circuit-safe", None),
    ] {
        sign_in(&tab, &base, "clerk.example").await?;
        let r = signalr::circuit_after_logout(
            &driver,
            &tab,
            &signalr::CircuitCheck {
                allow_active: true,
                protected_url: format!("{base}{path}"),
                signed_in_marker: "#chart".into(),
                logout: pneumatic::session::Logout::Url(format!("{base}/logout")),
                navigate_to: None,
                settle: Duration::from_millis(500),
            },
        )
        .await?;
        println!("{}", r.to_markdown());
        match want {
            Some(w) => expect(&mut problems, path, &r.report, &[w], &[]),
            None => expect(
                &mut problems,
                path,
                &r.report,
                &[],
                &["blazor-circuit-after-logout"],
            ),
        }
        sarif.add_report("circuit", &r.report);
    }

    let out = std::path::Path::new("test-results/active-checks.sarif");
    sarif.write(out)?;
    println!("{} finding(s) written to {}", sarif.len(), out.display());
    let text = std::fs::read_to_string(out)?;
    for secret in ["123-45-6789", "alice.example@example.test"] {
        if text.contains(secret) {
            problems.push(format!("SARIF contains {secret}"));
        }
    }

    driver.close().await?;
    server.abort();
    if !problems.is_empty() {
        bail!("{} problem(s):\n{}", problems.len(), problems.join("\n"));
    }
    println!("all checks found their holes and left the safe parts alone");
    Ok(())
}
