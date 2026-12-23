# Getting started

This page gets you from a fresh clone to a passing test run against the bundled fixture app.

## What you need

- **Rust.** The repository pins the compiler in `rust-toolchain.toml` (1.99.1 today), and rustup
  picks it up when you build in the repo folder. Projects that only use the library need Rust 1.88
  or newer (edition 2024).
- **Chrome or Edge.** Any channel: stable, beta, dev or canary. Playwright's downloaded Chromium
  and `chrome-headless-shell` work too.
- **Node 20 or newer**, only if you work on the in-page helper scripts (their tests run in Node).
- **The .NET 10 SDK**, only for the Blazor demo sites and the Blazor Hybrid desktop fixture.
- **Windows**, only for OCR (`ocr=` selectors use the OCR engine built into Windows 10 and 11).

## Build

```
git clone https://github.com/SameAccord/pneumatic-testing
cd pneumatic-testing
cargo build --release
```

That builds the library, `pneumatic-mcp` and `pneumatic-codegen`. Other pieces need a feature or a
named binary:

```
cargo build --release --features mssql            # SQL Server support
cargo build --release --features monitor,mssql    # pneumatic-monitor with SQL checks
cargo build --release --bin pneumatic-doctor      # machine check
cargo build --release --features publish          # pneumatic-evidence with publishers
```

See [[Configuration|Configuration]] for the full feature list.

## Pick a browser

With nothing set, Pneumatic looks for a browser in this order:

1. Playwright's downloads (`PLAYWRIGHT_BROWSERS_PATH`, `%LOCALAPPDATA%\ms-playwright`,
   `~/.cache/ms-playwright`, `~/Library/Caches/ms-playwright`)
2. installed Chrome
3. installed Edge

If nothing is found, the error lists every path it tried. To choose one yourself:

| Where | How |
|---|---|
| test runner, pneumatic-mcp | `--browser chrome`, `--browser msedge` (or `--executable PATH`) |
| Rust | `LaunchOptions { channel: Some(Channel::Msedge), .. }` |
| environment | `PNEUMATIC_CHANNEL=msedge`, or `PNEUMATIC_CHROME=C:\path\to\browser.exe` |

Channel names: `chrome`, `chrome-beta`, `chrome-dev`, `chrome-canary`, `msedge` (or `edge`),
`msedge-beta`, `msedge-dev`, `msedge-canary`, `chromium`, `chromium-headless-shell`, and the
`lightpanda` trial (Linux and macOS only). Firefox and WebKit have their own pages in
[[Other tools|Other-tools]].

## First run: the fixture app

The fixture app is a small local site with synthetic data that behaves like a Blazor screen.

```
cargo run --example fixture_server -- 127.0.0.1:8099
```

In a second terminal, run the full example flow (sign in, search, compare, scrape a table,
screenshot and PDF, scans, several contexts in one browser):

```
cargo run --release --example test_flow -- --url http://127.0.0.1:8099
```

Useful `test_flow` flags: `--contexts 8`, `--trace on|retain-on-failure`, `--blazor`,
`--watchdog`, `--junit FILE`, `--html FILE`, `--save-state FILE`, `--state FILE`.

Then run the fixture suite with the test runner:

```
cargo run -p pneumatic_test --example fixture_e2e -- --base-url http://127.0.0.1:8099
```

On Linux as root in a container, add `--no-sandbox`.

## Your own project

Add the library and the runner to your test crate. The repo is private, so cargo needs git access
to it (an SSH key, or a credential helper for HTTPS).

```toml
[dev-dependencies]
pneumatic_test = { git = "https://github.com/SameAccord/pneumatic-testing" }
anyhow = "1"

[[test]]
name = "e2e"
harness = false
```

```rust
// tests/e2e.rs
use pneumatic_test::{TestContext, expect};

async fn search_finds_the_record(t: TestContext) -> anyhow::Result<()> {
    let page = t.goto("/").await?;                 // relative to --base-url
    page.fill("#username", "qa.user").await?;
    page.click("#signin").await?;                  // waits until clickable
    page.fill("#record", "REC-0042").await?;
    page.click("#go").await?;
    expect(&page, "#result .name").to_have_text("Example, Alice").await?;
    Ok(())
}

pneumatic_test::main!(search_finds_the_record @smoke);
```

```
cargo test --test e2e -- --base-url http://127.0.0.1:8099 --browser msedge --workers 4
```

Next: [[Writing tests|Writing-tests]].

## Using the library directly

If you want a plain Rust program rather than a test suite:

```rust
use pneumatic::{Channel, Driver, LaunchOptions};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let driver = Driver::launch(LaunchOptions { channel: Some(Channel::Msedge), ..Default::default() }).await?;
    let ctx = driver.new_context().await?;     // isolated, like browser.new_context()
    let tab = driver.new_tab_in(&ctx).await?;
    tab.goto("http://127.0.0.1:8099/").await?;
    tab.fill("#username", "qa.user").await?;
    tab.click("#signin").await?;               // waits until clickable
    tab.fill("#record", "REC-0042").await?;
    tab.click("#go").await?;
    pneumatic::expect(&tab, "#result .name").to_have_text("Example, Alice").await?;
    driver.close().await?;                     // no browser processes left behind
    Ok(())
}
```

Add `pneumatic = { git = "..." }`, `tokio` (with `macros` and `rt-multi-thread`) and `anyhow` to
`[dependencies]`.

## Before you push changes to Pneumatic itself

`scripts/check.sh` runs what CI's Rust jobs run (from PowerShell: `bash scripts/check.sh`;
`--quick` skips the tests). Turn on the repo's git hooks once per clone so merges and pushes run
it for you:

```
git config core.hooksPath .githooks
```

The ground rules for contributions (synthetic data only, passive checks, mask by default, a firing
and a clean fixture for every check) are in
[CONTRIBUTING.md](https://github.com/SameAccord/pneumatic-testing/blob/main/CONTRIBUTING.md).
