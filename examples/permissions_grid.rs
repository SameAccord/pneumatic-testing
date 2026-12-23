//! Build a permissions grid: which screens, reports, API calls and buttons each role can reach,
//! written as Markdown, CSV, HTML and JSON for auditors. See `src/permgrid.rs` for the file
//! format. **Acts on the app** (opens every item as every role): test environments only.
//!
//! ```text
//! cargo run --example permissions_grid -- --spec grid.json --app https://app.example.test/ \
//!     --role admin=auth/admin.json --role nurse=auth/nurse.json --allow-active --out results/permissions
//! ```
//!
//! Each `--role` is a saved login state (`tab.storage_state()` or pneumatic-mcp's
//! `browser_storage_state_save`); the columns follow the order given. Exit code 0 when no cell
//! is against the rules, 1 when one is, 2 when the grid could not be built.
//!
//! `--fixture` runs `examples/permissions_grid.json` against the built-in fixture app (roles
//! `admin` and `clerk`) and fails unless it flags exactly the holes the fixture has on purpose.
//! Needs Chrome or Edge (PNEUMATIC_CHROME picks one).

use std::path::PathBuf;

use anyhow::{Context as _, Result, bail, ensure};
use pneumatic::access::Identity;
use pneumatic::permgrid::{self, GridCheck, GridSpec, Verdict};
use pneumatic::{Driver, LaunchOptions};

struct Args {
    spec: Option<PathBuf>,
    app: Option<String>,
    roles: Vec<(String, PathBuf)>,
    out: PathBuf,
    allow_active: bool,
    fixture: bool,
}

fn args() -> Result<Args> {
    let mut a = Args {
        spec: None,
        app: None,
        roles: Vec::new(),
        out: PathBuf::from("results/permissions"),
        allow_active: false,
        fixture: false,
    };
    let mut it = std::env::args().skip(1);
    while let Some(x) = it.next() {
        let mut val = || it.next().with_context(|| format!("{x} needs a value"));
        match x.as_str() {
            "--spec" => a.spec = Some(val()?.into()),
            "--app" => a.app = Some(val()?),
            "--role" => {
                let v = val()?;
                let (n, p) = v
                    .split_once('=')
                    .context("--role takes name=path/to/state.json")?;
                a.roles.push((n.into(), p.into()));
            }
            "--out" => a.out = val()?.into(),
            "--allow-active" => a.allow_active = true,
            "--fixture" => a.fixture = true,
            _ => bail!(
                "usage: permissions_grid --spec FILE --app URL --role NAME=STATE.json ... --allow-active [--out DIR]\n       permissions_grid --fixture [--out DIR]"
            ),
        }
    }
    Ok(a)
}

async fn sign_in(driver: &Driver, base: &str, user: &str, name: &str) -> Result<Identity> {
    let ctx = driver.new_context().await?;
    let t = driver.new_tab_in(&ctx).await?;
    t.goto(&format!("{base}/")).await?;
    let ok = t
        .eval(&format!(
            "fetch('/api/login', {{ method: 'POST', body: 'username={user}' }}).then(r => r.ok)"
        ))
        .await?;
    ensure!(
        ok == serde_json::Value::Bool(true),
        "sign-in as {user} failed"
    );
    let st = t.storage_state().await?;
    driver.close_context(ctx).await?;
    Ok(Identity::new(name, st))
}

async fn fixture(out: &std::path::Path) -> Result<bool> {
    let (addr, _server) = pneumatic::fixture::serve("127.0.0.1:0").await?;
    let base = format!("http://{addr}");
    let spec = GridSpec::load(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples/permissions_grid.json"),
    )?;
    let driver = Driver::launch(LaunchOptions::default()).await?;
    let roles = vec![
        sign_in(&driver, &base, "admin.example", "admin").await?,
        sign_in(&driver, &base, "clerk.example", "clerk").await?,
    ];
    let g = permgrid::run(
        &driver,
        &base,
        &GridCheck {
            allow_active: true,
            spec,
            roles,
        },
    )
    .await;
    driver.close().await?;
    let g = g?;
    println!("{}", g.to_markdown());
    for p in g.write_all(out, "permissions")? {
        println!("wrote {}", p.display());
    }

    // exactly the holes the fixture has on purpose (src/fixture/compliance.rs, src/fixture.rs)
    let mut got: Vec<String> = g
        .rows
        .iter()
        .flat_map(|r| {
            r.cells
                .iter()
                .filter(|c| c.verdict != Verdict::Ok)
                .map(move |c| format!("{} / {}: {}", r.name, c.role, c.reach.word()))
        })
        .collect();
    got.sort();
    let want = [
        "Audit events / clerk: allowed",
        "Audit trail report / clerk: allowed",
        "Export chart / clerk: shown",
        "Record export / anonymous: allowed",
        "Record export / clerk: allowed",
    ];
    let ok = got == want;
    if !ok {
        eprintln!(
            "expected exactly these cells off the rules:\n  {}\ngot:\n  {}",
            want.join("\n  "),
            got.join("\n  ")
        );
    }
    ensure!(
        g.notes.iter().any(|n| n.contains("Sign out")),
        "sign out must be left out, never opened"
    );
    Ok(ok)
}

#[tokio::main]
async fn main() {
    let code = match run().await {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {e:#}");
            2
        }
    };
    std::process::exit(code);
}

async fn run() -> Result<i32> {
    let a = args()?;
    if a.fixture {
        return Ok(if fixture(&a.out).await? { 0 } else { 1 });
    }
    let spec = GridSpec::load(&a.spec.context("--spec is required")?)?;
    let app = a.app.context("--app is required (any URL of the app)")?;
    let mut roles = Vec::new();
    for (n, p) in &a.roles {
        roles.push(Identity::from_file(n, p)?);
    }
    let driver = Driver::launch(LaunchOptions::default()).await?;
    let g = permgrid::run(
        &driver,
        &app,
        &GridCheck {
            allow_active: a.allow_active,
            spec,
            roles,
        },
    )
    .await;
    driver.close().await?;
    let g = g?;
    println!("{}", g.to_markdown());
    for p in g.write_all(&a.out, "permissions")? {
        println!("wrote {}", p.display());
    }
    Ok(if g.passed() { 0 } else { 1 })
}
