//! Checks the runner's Playwright Test features end to end against the fixture app, in real
//! browsers: named steps, soft assertions, data rows, sign-in roles (`Test::role`, a project's
//! role, `page_as`), projects from a config file (Chrome and Edge, plus Firefox and WebKit when
//! they are installed), `AnyPage` and merging sharded results. Exits 0 when every check holds.
//!
//! ```text
//! cargo run -p pneumatic-runner --example runner_features [-- --no-sandbox]
//! ```

use std::path::Path;
use std::time::Duration;

use anyhow::{Result, anyhow, bail, ensure};
use pneumatic::report::{Outcome, TestRun};
use pneumatic_test::data::Row;
use pneumatic_test::{Config, Runner, Test, TestContext, TextMatch, expect, tests};

async fn sign_in_as(t: TestContext, user: &str) -> Result<()> {
    let page = t.goto("/").await?;
    page.fill("#username", user).await?;
    page.click("#signin").await?;
    expect(&page, "#record").to_be_visible().await?;
    Ok(())
}

async fn sign_in_nurse(t: TestContext) -> Result<()> {
    sign_in_as(t, "nurse.one").await
}
async fn sign_in_clerk(t: TestContext) -> Result<()> {
    sign_in_as(t, "clerk.two").await
}

async fn signed_in(page: &pneumatic::Tab) -> Result<bool> {
    let v = page
        .evaluate(
            "document.cookie.includes('fixture_session') && !!localStorage.getItem('auth_token')",
        )
        .await?;
    Ok(v.as_bool().unwrap_or(false))
}

/// steps, nested, around a search
async fn search_in_steps(t: TestContext) -> Result<()> {
    let page = t.page().await?;
    t.step("Sign in", async {
        page.goto(&t.url("/")).await?;
        page.fill("#username", "tester").await?;
        page.click("#signin").await?;
        expect(&page, "#record").to_be_visible().await
    })
    .await?;
    t.step("Search", async {
        t.step("Type the record", async {
            page.fill("#record", "REC-0042").await
        })
        .await?;
        page.click("#go").await?;
        expect(&page, "#result .name")
            .to_have_text("Example, Alice")
            .await
    })
    .await?;
    Ok(())
}

/// two soft failures and one soft pass: fails at the end with both listed
async fn soft_checks_collect(t: TestContext) -> Result<()> {
    let page = t.page().await?;
    page.goto(&t.url("/")).await?;
    page.fill("#username", "tester").await?;
    page.click("#signin").await?;
    let short = Duration::from_millis(300);
    t.soft(expect(&page, "#record").to_be_visible()).await;
    t.soft(
        expect(&page, "#no-such-thing")
            .timeout(short)
            .to_be_visible(),
    )
    .await;
    t.soft_check(1 + 1 == 3, "arithmetic still works");
    // the test carries on past the failures
    page.fill("#record", "REC-0042").await?;
    Ok(())
}

async fn search_row(t: TestContext, row: Row) -> Result<()> {
    sign_in_as(t.clone(), "tester").await?;
    let page = t.page().await?;
    page.fill("#record", row.get("record")?).await?;
    page.click("#go").await?;
    expect(&page, "#result")
        .to_contain_text(TextMatch::contains(row.get("expect")?))
        .await
}

/// the role's saved sign-in is in the page before the test does anything
async fn starts_signed_in(t: TestContext) -> Result<()> {
    let page = t.goto("/app").await?;
    ensure!(
        signed_in(&page).await?,
        "the role's cookie and token are missing"
    );
    ensure!(t.role().is_some(), "no role on the context");
    Ok(())
}

/// two people in one test: separate contexts, each signed in; the plain page is not
async fn two_roles_side_by_side(t: TestContext) -> Result<()> {
    let nurse = t.page_as("nurse").await?;
    let clerk = t.page_as("clerk").await?;
    nurse.goto(&t.url("/app")).await?;
    clerk.goto(&t.url("/app")).await?;
    ensure!(signed_in(&nurse).await?, "nurse page not signed in");
    ensure!(signed_in(&clerk).await?, "clerk page not signed in");
    if t.role().is_none() {
        let plain = t.goto("/").await?;
        ensure!(
            !signed_in(&plain).await?,
            "the test's own page should start signed out"
        );
    }
    Ok(())
}

/// the same code in any engine
async fn any_page_signs_in(t: TestContext) -> Result<()> {
    let page = t.any_goto("/").await?;
    page.fill("#username", "tester").await?;
    page.click("#signin").await?;
    page.expect("#record").to_be_visible().await?;
    page.expect_page()
        .to_have_url(TextMatch::contains("/app"))
        .await?;
    Ok(())
}

fn suite() -> Runner {
    let rows = vec![
        Row::new([("record", "REC-0042"), ("expect", "Example, Alice")]),
        Row::new([("record", "REC-9999"), ("expect", "Not found")]),
    ];
    Runner::new(tests![
        search_in_steps,
        soft_checks_collect,
        two_roles_side_by_side,
        any_page_signs_in
    ])
    .test(
        Test::new("starts_signed_in", |t| Box::pin(starts_signed_in(t)))
            .role("nurse")
            .covers(&["REQ-AUTH-1", "ado:1234"]),
    )
    .tests(pneumatic_test::data::each_row(
        "search_row",
        rows,
        search_row,
    ))
    .role("nurse", |t| Box::pin(sign_in_nurse(t)))
    .role("clerk", |t| Box::pin(sign_in_clerk(t)))
}

fn find<'a>(run: &'a TestRun, name: &str) -> Result<&'a pneumatic::report::TestResult> {
    run.results
        .iter()
        .find(|r| r.name == name)
        .ok_or_else(|| anyhow!("no result named {name:?}"))
}

/// What one project's results must look like.
fn check_project(run: &TestRun, p: &str, firefox: bool) -> Result<()> {
    let n = |s: &str| format!("{s} [{p}]");
    if firefox {
        let r = find(run, &n("any_page_signs_in"))?;
        ensure!(
            r.outcome == Outcome::Passed,
            "{p}: any_page failed: {}",
            r.message
        );
        return Ok(());
    }
    let r = find(run, &n("search_in_steps"))?;
    ensure!(
        r.outcome == Outcome::Passed,
        "{p}: steps test failed: {}",
        r.message
    );
    let titles: Vec<(&str, u32)> = r
        .steps
        .iter()
        .map(|s| (s.title.as_str(), s.depth))
        .collect();
    ensure!(
        titles == [("Sign in", 0), ("Search", 0), ("Type the record", 1)],
        "{p}: steps {titles:?}"
    );
    let r = find(run, &n("soft_checks_collect"))?;
    ensure!(r.outcome == Outcome::Failed, "{p}: soft test should fail");
    ensure!(
        r.message.contains("2 soft assertion(s) failed")
            && r.message.contains("#no-such-thing")
            && r.message.contains("arithmetic still works"),
        "{p}: soft message: {}",
        r.message
    );
    for case in ["search_row[REC-0042]", "search_row[REC-9999]"] {
        let r = find(run, &n(case))?;
        ensure!(r.outcome == Outcome::Passed, "{p}: {case}: {}", r.message);
        ensure!(
            r.notes.iter().any(|l| l.starts_with("data: record=")),
            "{p}: {case} has no data note"
        );
    }
    for name in [
        "starts_signed_in",
        "two_roles_side_by_side",
        "any_page_signs_in",
    ] {
        let r = find(run, &n(name))?;
        ensure!(r.outcome == Outcome::Passed, "{p}: {name}: {}", r.message);
    }
    Ok(())
}

/// `v`, then any runner options given on the command line (`--no-sandbox` in CI)
fn args(v: &[&str]) -> Vec<String> {
    v.iter()
        .map(|s| s.to_string())
        .chain(std::env::args().skip(1))
        .collect()
}

#[tokio::main]
async fn main() -> Result<()> {
    let (addr, _server) = pneumatic::fixture::serve("127.0.0.1:0").await?;
    let base = format!("http://{addr}");
    let out =
        std::env::temp_dir().join(format!("pneumatic-runner-features-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&out);
    std::fs::create_dir_all(&out)?;
    let firefox = pneumatic::firefox::find_firefox().is_some();
    let mut toml = format!(
        "base-url = \"{base}\"\nworkers = 3\ntimeout = 30\nhistory = \"none\"\nquiet = true\n\
         [[project]]\nname = \"chrome\"\nbrowser = \"chrome\"\n\
         [[project]]\nname = \"edge-nurse\"\nbrowser = \"msedge\"\nrole = \"nurse\"\n"
    );
    if firefox {
        toml.push_str(
            "[[project]]\nname = \"firefox\"\nbrowser = \"firefox\"\ngrep = \"any_page\"\n",
        );
    } else {
        println!("note: no Firefox found; the Firefox project is left out");
    }
    let webkit = pneumatic::webkit::find_webkit_driver().is_some();
    if webkit {
        toml.push_str(
            "[[project]]\nname = \"webkit\"\nbrowser = \"webkit\"\ngrep = \"any_page\"\n",
        );
    } else {
        println!("note: no WebKit driver found; the WebKit project is left out");
    }
    let cfg_file = out.join("pneumatic.toml");
    std::fs::write(&cfg_file, toml)?;

    // 1. projects from the config file, whole suite
    let cfg = Config::parse(&args(&[
        "--config",
        &cfg_file.display().to_string(),
        "--output",
        &out.join("all").display().to_string(),
        "--json",
        &out.join("all/results.json").display().to_string(),
        "--video",
        "retain-on-failure",
    ]))?;
    let s = suite().run(cfg).await?;
    let mut problems = Vec::new();
    for (p, other_engine) in [
        ("chrome", false),
        ("edge-nurse", false),
        ("firefox", true),
        ("webkit", true),
    ] {
        if (p == "firefox" && !firefox) || (p == "webkit" && !webkit) {
            continue;
        }
        let ff = other_engine;
        if let Err(e) = check_project(&s.run, p, ff) {
            problems.push(format!("{e:#}"));
        }
    }
    // --video retain-on-failure: only the test that fails on purpose keeps its video
    let videos: Vec<String> = std::fs::read_dir(out.join("all/videos"))
        .map(|d| {
            d.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    if videos.is_empty() {
        problems.push("no video kept for the failing test".into());
    }
    for v in &videos {
        if !v.contains("soft_checks_collect") || !v.ends_with(".avi") {
            problems.push(format!("video kept for a passing test: {v}"));
        }
    }
    // the role is signed in once per project, not per test
    let auth = out.join("all").join(".auth");
    for f in [
        "chrome-nurse.json",
        "edge-nurse-nurse.json",
        "edge-nurse-clerk.json",
    ] {
        if !auth.join(f).is_file() {
            problems.push(format!("saved role state {f} missing"));
        }
    }
    let html = std::fs::read_to_string(out.join("all/report.html"))?;
    if !html.contains("step(s)") || !html.contains("Type the record") {
        problems.push("HTML report does not show steps".into());
    }
    let json: TestRun =
        serde_json::from_str(&std::fs::read_to_string(out.join("all/results.json"))?)?;
    if json.results.len() != s.run.results.len() {
        problems.push("JSON results file is not the whole run".into());
    }
    match json
        .results
        .iter()
        .find(|r| r.name == "starts_signed_in [chrome]")
    {
        Some(r) if r.requirements == ["REQ-AUTH-1", "ado:1234"] => {}
        other => problems.push(format!(
            "requirements missing from the JSON: {:?}",
            other.map(|r| &r.requirements)
        )),
    }
    for key in [
        "browser",
        "browser_version",
        "base_url",
        "started_at",
        "finished_at",
        "project",
    ] {
        if !json.environment.contains_key(key) {
            problems.push(format!("run environment has no {key:?}"));
        }
    }

    // 2. two shards, then merged
    for i in 1..=2 {
        let d = out.join(format!("shard-{i}"));
        let cfg = Config::parse(&args(&[
            "--config",
            &cfg_file.display().to_string(),
            "--project",
            "chrome",
            "--shard",
            &format!("{i}/2"),
            "--output",
            &d.display().to_string(),
            "--json",
            &d.join("results.json").display().to_string(),
        ]))?;
        suite().run(cfg).await?;
    }
    let merged_dir = out.join("merged");
    let merged = pneumatic_test::merge::merge(
        pneumatic_test::merge::collect(&[out.join("shard-1"), out.join("shard-2")])?,
        &pneumatic_test::merge::MergeOptions {
            report_dir: merged_dir.clone(),
            copy_assets: true,
            ..Default::default()
        },
    )?;
    let chrome_count = s
        .run
        .results
        .iter()
        .filter(|r| r.name.ends_with("[chrome]"))
        .count();
    if merged.results.len() != chrome_count {
        problems.push(format!(
            "merged {} results, the chrome project has {chrome_count}",
            merged.results.len()
        ));
    }
    merged.write_html(merged_dir.join("report.html"))?;
    for r in &merged.results {
        if let Some(t) = &r.trace
            && !merged_dir.join(t).is_file()
        {
            problems.push(format!("merged trace link broken: {t}"));
        }
    }

    for r in &s.run.results {
        println!(
            "  {:<8} {}",
            format!("{:?}", r.outcome).to_lowercase(),
            r.name
        );
    }
    if problems.is_empty() {
        println!("runner features: all checks passed ({})", out.display());
        // PNEUMATIC_KEEP_OUTPUT=1 keeps the results, e.g. for pneumatic-evidence
        if std::env::var_os("PNEUMATIC_KEEP_OUTPUT").is_none() {
            let _ = std::fs::remove_dir_all(&out);
        }
        Ok(())
    } else {
        for p in &problems {
            eprintln!("FAIL {p}");
        }
        bail!(
            "{} check(s) failed; output kept in {}",
            problems.len(),
            Path::new(&out).display()
        )
    }
}
