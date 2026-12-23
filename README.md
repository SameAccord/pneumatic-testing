# Pneumatic

Pneumatic is a lean automation framework, written in Rust, for anyone who wants a computer to
take repetitive work off their hands. It started in healthcare, for the people who keep
hospital systems running, and works the same anywhere. It drives **Google Chrome and Microsoft
Edge** over the Chrome DevTools Protocol with Playwright-style auto-waiting, and comes with:

- a Rust library and a Playwright Test-style runner (`pneumatic_test`), and
  **plain-English scripts** that people who do not program can read and write,
- **Word, Excel, CSV and PDF files, and Markdown, JSON, HL7 v2, FHIR, C-CDA, XML and HTML**:
  fill a Word letter or a PDF form from each row of a spreadsheet, pull a lab report's values
  into a letter, change cells, check that an HL7 message or a FHIR record is well formed, and
  check an export against the screen, with nothing from Microsoft Office needed
  ([docs/office-files.md](docs/office-files.md)),
- **Windows desktop apps** whose UI is a WebView2 (Blazor Hybrid): same API, same checks,
- an **MCP server** (`pneumatic-mcp`) so Claude Code and other MCP clients can drive the browser,
- a **WebDriver server** (`pneumatic-webdriver`) so existing Selenium suites run on it unchanged
  ([docs/webdriver.md](docs/webdriver.md)),
- **`pneumatic-monitor`**: synthetic checks for servers from a YAML file (HTTP, Blazor hub, TLS,
  security headers, SQL queries, stored procedures and data freshness, browser flows) with
  Nagios-style exit codes and **Zabbix** output, a Windows installer (MSI), an `install`
  command for the scheduled task and its account, and secrets from Windows Credential Manager,
- **passive security, personal-data and accessibility (axe-core) checks** that run on what your
  tests already loaded, with findings in the test report and JUnit,
- **data checks**: date and number formats down a column, sort order, layout (visible, inside,
  below, not overlapping, not cut off), personal data left behind in URLs, storage and caches,
  and **PDF downloads compared with the page**,
- traces with a static HTML viewer, saved login state, network mocking, screenshot comparison,
  a recorder that writes tests, a resource watchdog and optional SQL Server lookups.

It replaces the driver half of a Playwright run (Python or Node plus Playwright's Node driver,
about 115 to 150 MB per runner) with a few MB of Rust. The browser itself is the same Chrome or
Edge either way.

> **Status: early.** Everything below builds and its unit and fixture tests pass. The
> end-to-end suites (Rust runner, example flow) pass against real Chrome and Edge on
> Windows 11, and CI runs them on Ubuntu and Windows. Large parts (the data checks' browser
> side, the session checks) have only run against the bundled fixture app. Expect rough edges
> and please report them.

The security checks **support a penetration test; they do not replace one.** See
[SECURITY.md](SECURITY.md).

## Contents

- [Browsers](#browsers)
- [Getting started: Rust](#getting-started-rust)
- [Getting started: the Rust test runner](#getting-started-the-rust-test-runner)
- [Getting started: MCP and Claude Code](#getting-started-mcp-and-claude-code)
- [Windows desktop apps (Blazor Hybrid, WebView2)](#windows-desktop-apps-blazor-hybrid-webview2)
- [Monitoring servers: pneumatic-monitor and Zabbix](#monitoring-servers-pneumatic-monitor-and-zabbix)
- [Load tests: spike, stress, soak and breakpoint](#load-tests-spike-stress-soak-and-breakpoint)
- [Resilience drills: failures, failover, restores and a whole shift](#resilience-drills-failures-failover-restores-and-a-whole-shift)
- [Recording tests](#recording-tests)
- [Commands, SQL, files and email in tests](docs/test-steps.md): run a command, set up and check
  SQL Server data, change a config file, check the mail the application sends; all put back
  when the test ends
- [Plain-English test scripts: `Log in as nurse`, `Check the row with "Tylenol" shows "Pending"`](docs/test-scripts.md)
- [AI agents: planning, writing and healing tests](docs/ai-agents.md)
- [Agentic QA from a Jira ticket: `/qa PROJ-123`](docs/agentic-qa.md)
- [Security and data checks](#security-findings-passive),
  [IDOR, CSRF, SignalR, DOM XSS, redirects, lockout](#more-active-checks-idor-csrf-signalr-dom-xss-redirects-lockout),
  [ZAP and Burp proxy mode](#proxy-mode-owasp-zap-and-burp), [SARIF output](#sarif-output),
  [formats, sorting, layout and PDFs](#data-checks-formats-sorting-layout-and-pdfs), [traces](#traces),
  [saved login state](#saved-login-state), [accessibility](#accessibility-axe-core)
- [Patient-safety checks: wrong patient, printed pages, clock changes, awkward names](#patient-safety-checks)
- [Slow networks and a fake clock](#slow-networks-and-a-fake-clock)
- [Why a timeout happened](#why-a-timeout-happened), [crashes and error kinds](#crashes-closed-tabs-and-error-kinds),
  [memory-aware workers](#memory-aware-workers),
  [shared browsers](#shared-browsers), [flaky test history](#flaky-test-history),
  [comparing a table with SQL Server rows](#comparing-a-table-with-sql-server-rows)
- [Selenium and WebDriver clients](docs/webdriver.md),
  [porting from Playwright](docs/porting-from-playwright.md),
  [security test coverage](docs/security-coverage.md)
- [Scanning another tool's tests: pneumatic-watch (sidecar and HAR files)](docs/other-automation.md)
- [Locked-down hospital and company machines](docs/locked-down-machines.md): `pneumatic-doctor`,
  browser policies that block automation, Windows and Entra ID sign-in, offline install, SBOM
- [Validation evidence: traceability matrix, tamper-evident evidence packages, signed approvals, Azure DevOps / Xray / TestRail](docs/validation-evidence.md)

## Browsers

Supported: **Chrome** and **Microsoft Edge** (stable, beta, dev and canary channels), plus the
Chromium and `chrome-headless-shell` builds that Playwright downloads.

| Channel name | Browser |
|---|---|
| `chrome` (`google-chrome`), `chrome-beta`, `chrome-dev`, `chrome-canary` | Google Chrome |
| `msedge` (`edge`), `msedge-beta`, `msedge-dev`, `msedge-canary` | Microsoft Edge |
| `chromium` | Playwright's downloaded Chromium |
| `chromium-headless-shell` (`headless-shell`) | Playwright's headless shell (headless only, smallest) |
| `lightpanda` | Lightpanda, a trial (Linux and macOS, headless, never auto-detected; see [low memory](docs/low-memory.md#lightpanda-trial)) |

Pick one with `--browser` (runner), `LaunchOptions::channel` (Rust) or the `PNEUMATIC_CHANNEL` environment variable, or give a binary
with `--executable` / `PNEUMATIC_CHROME`. With neither, pneumatic auto-detects: Playwright's
downloads first (`PLAYWRIGHT_BROWSERS_PATH`, `%LOCALAPPDATA%\ms-playwright`,
`~/.cache/ms-playwright`, `~/Library/Caches/ms-playwright`), then installed Chrome, then Edge,
in the usual install folders on Windows, macOS and Linux. If nothing is found, the error lists
every path it tried.

**Firefox** (Rust API and pneumatic-monitor): `pneumatic::firefox::Firefox` drives Firefox 129 or
later over WebDriver BiDi, its built-in W3C protocol (no geckodriver). Its tabs use the same
selectors, auto-wait and in-page helpers as Chrome's, so a selector finds the same element in
both: navigation, script, click, fill, type, press, select, checkboxes, web-first assertions,
the Blazor wait, screenshots and separate contexts. Network mocks, the passive scans, tracing,
emulation and PDFs need DevTools and stay Chrome and Edge only. Firefox is found in the usual
install folders, or set `PNEUMATIC_FIREFOX`. It is for checking that the app works in Firefox, not
for saving memory: it needs about three times what Chrome's headless shell does (see
`bench/RESULTS.md` "Lightest engine").

```rust
use pneumatic::{LaunchOptions, firefox::Firefox};
let ff = Firefox::launch(LaunchOptions::default()).await?;
let tab = ff.new_tab().await?;
tab.goto("https://example.com").await?;
tab.click("text=More information").await?;
ff.close().await?;
```

**WebKit** (Rust API only): `pneumatic::webkit::WebKit` drives the Safari engine over classic
W3C WebDriver: `WebKitWebDriver` (WebKitGTK, Linux; Debian and Ubuntu package
`webkit2gtk-driver`), `WPEWebDriver` (WPE WebKit, Linux) or `safaridriver` (Safari on macOS).
Its tabs have the same core as Firefox's (same selectors, auto-wait, in-page helpers,
assertions, Blazor wait and screenshots), so the runner can later treat Chrome, Firefox and
WebKit tabs alike. Each `WebKit` starts its own driver on a free loopback port and one session;
`WebKit::connect` uses a driver that is already running, such as `safaridriver -p 4444`.

- Which driver: `LaunchOptions::executable`, else `PNEUMATIC_WEBKIT_DRIVER`, else `PATH` and the
  usual library folders (`/usr/bin`, `/usr/lib/<arch>/webkit2gtk-4.1/`, `/usr/libexec/wpe-webkit-2.0/`...),
  else `/usr/bin/safaridriver`. `PNEUMATIC_WEBKIT_BROWSER` names the browser the driver starts
  (WebKitGTK and WPE start their `MiniBrowser` by default); `extra_args` are passed to it.
- Headless: WebKitGTK's MiniBrowser has no headless mode and needs a display. On a server or in
  CI run under a virtual X server (`xvfb-run -a cargo test`); without `DISPLAY` or
  `WAYLAND_DISPLAY`, `WebKit::launch` fails and says so. WPE's MiniBrowser runs with
  `--headless`. Safari always opens a window and needs "Allow Remote Automation" (Develop menu,
  or `safaridriver --enable` once); it allows one session at a time.
- Differences from Chrome and Firefox: one cookie jar per `WebKit` (no separate contexts:
  launch a second one), the viewport is set by sizing the window, classic WebDriver has no
  preload scripts (the page helpers go in on first use; the Blazor circuit hook goes in while a
  page opened by `goto` or `reload` is still loading, which WebKitGTK and WPE allow through the
  `none` page-load strategy, and later on Safari), and a full-page screenshot is a screenshot
  of the `<html>` element. Network mocks, the passive scans, tracing, emulation and PDFs stay
  Chrome and Edge only. `channel`, `single_process` and resource blocking fail with an error.

```rust
use pneumatic::{LaunchOptions, webkit::WebKit};
let wk = WebKit::launch(LaunchOptions::default()).await?;
let tab = wk.new_tab().await?;
tab.goto("https://example.com").await?;
tab.click("text=More information").await?;
wk.close().await?;
```

**Not yet:** Firefox and WebKit from the test runner and pneumatic-mcp, and Safari on iPad or
iPhone (see [Status](#status-and-what-is-not-tested)).

## Getting started: Rust

```toml
# Cargo.toml
[dependencies]
pneumatic-testing = { git = "https://github.com/SameAccord/pneumatic-testing" }
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
anyhow = "1"
```

The package is called `pneumatic-testing`; in code the library is `pneumatic`. To install the
command-line tools instead (`pneumatic-mcp`, `pneumatic-doctor`, `pneumatic-codegen` and others):

```
cargo install --locked --git https://github.com/SameAccord/pneumatic-testing pneumatic-testing
```

`pneumatic-monitor` and `pneumatic-evidence` are optional: add `--features monitor,evidence`.

```rust
use pneumatic::{A11yOptions, Channel, Driver, Impact, LaunchOptions, Severity, by_role};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let driver = Driver::launch(LaunchOptions { channel: Some(Channel::Msedge), ..Default::default() }).await?;
    let ctx = driver.new_context().await?;           // isolated, like browser.new_context()
    let tab = driver.new_tab_in(&ctx).await?;
    tab.goto("http://127.0.0.1:8099/").await?;
    tab.fill("#username", "qa.user").await?;
    tab.click("#signin").await?;                      // waits until clickable
    tab.fill("#record", "REC-0042").await?;
    tab.click(&by_role("button").name("Search").to_string()).await?;  // waits out the loading overlay
    pneumatic::expect(&tab, "#result .name").to_have_text("Example, Alice").await?;

    tab.security_scan().await?.assert_below(Severity::High)?;
    tab.accessibility_scan(&A11yOptions::wcag21aa()).await?.assert_below(Impact::Critical)?;
    driver.close().await?;                            // no browser processes left behind
    Ok(())
}
```

Try it against the bundled fixture app (a small local site with synthetic data that behaves
like a Blazor screen):

```
cargo run --example fixture_server -- 127.0.0.1:8099     # in one terminal
cargo run --release --example test_flow -- --url http://127.0.0.1:8099
```

`examples/test_flow.rs` is the full version: sign in, search, compare with the expected value,
scrape a table, screenshot and PDF, write the scan reports, run N contexts at once in one
browser (`--contexts 8`) and check nothing is left running.

## Getting started: the Rust test runner

`pneumatic_test` is a small runner in the spirit of Playwright Test: parallel workers sharing a pool
of browsers (one per worker unless you ask for fewer) and a fresh context per test, retries with
flaky detection and a run history, tags, sharding, traces and screenshots on failure, scans
after each test, and HTML, JUnit and JSON reports.

```toml
# Cargo.toml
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
    let page = t.goto("/").await?;                        // relative to --base-url
    page.fill("#username", "qa.user").await?;
    page.click("#signin").await?;
    page.fill("#record", "REC-0042").await?;
    page.click("#go").await?;
    expect(&page, "#result .name").to_have_text("Example, Alice").await?;
    Ok(())
}

pneumatic_test::main!(search_finds_the_record @smoke);
```

```
cargo test --test e2e -- --base-url http://127.0.0.1:8099 --browser msedge \
    --workers 4 --retries 1 --tag smoke --scans security,sensitive --fail-on high \
    --html test-results/report.html --junit test-results/junit.xml
```

| Option | What it does |
|---|---|
| `--workers N` | parallel workers |
| `--low-memory` | smallest browser setup: memory saver, two renderers, one shared browser, headless shell when installed (see [low memory](docs/low-memory.md)) |
| `--memory-report on\|off` | memory per process kind, browser and test, in `memory.json` and `memory.md` (default on) |
| `--browsers N`, `--recycle-after N`, `--browser-max-mb MB` | browsers the workers share (default one per worker); replace one after N tests or past MB (see [shared browsers](#shared-browsers)) |
| `--history PATH\|none`, `--history-keep N` | flaky, broken and slower-than-usual tests across runs (default `.pneumatic_test/history.json`, 50 runs per test; see [flaky test history](#flaky-test-history)) |
| `--retries N` | retry failures; a test that passes on retry is reported as flaky |
| `--timeout SECONDS` | per-test timeout |
| `--grep RE`, `--grep-invert RE`, `--tag T`, `--skip-tag T` | choose tests (tags are `@name` in `main!`) |
| `--shard I/N`, `--max-failures N`, `--list` | split runs, stop early, list tests |
| `--browser CHANNEL`, `--executable PATH`, `--headed`, `--no-sandbox` | browser |
| `--viewport SCREEN` | window size, display scaling and zoom, or `native` (default `1280x720`; see [screen size, scaling and zoom](#screen-size-scaling-and-zoom)) |
| `--base-url URL`, `--storage-state FILE` | context defaults |
| `--trace off\|on\|retain-on-failure\|on-first-retry` | traces (default `retain-on-failure`) |
| `--screenshot off\|on\|only-on-failure` | screenshots |
| `--video off\|on\|retain-on-failure` | a video of each test's first page (Chrome and Edge), in `<output>/videos` |
| `--scans LIST`, `--fail-on SEVERITY`, `--patterns FILE` | passive scans after each test |
| `--sarif FILE` | scan and check findings as SARIF (see [SARIF output](#sarif-output)) |
| `--sarif-file-location test\|PATH[:LINE]`, `--sarif-category NAME` | point SARIF results at a repository file, for GitHub code scanning |
| `--proxy URL` | send the browser's traffic through ZAP or Burp (see [proxy mode](#proxy-mode-owasp-zap-and-burp)) |
| `--update-snapshots`, `--update-baselines` | accept new screenshot baselines (only on purpose: a review of the new look) |
| `--output DIR`, `--html FILE`, `--junit FILE`, `--json FILE` | where results go |
| `--memory-aware on\|off`, `--min-free-mb N`, `--worker-mb N`, `--memory-wait SECONDS` | start fewer workers, and hold back new tests, when memory is low (see [memory-aware workers](#memory-aware-workers)) |
| `--config PATH\|none`, `--project NAME` | options file (default `pneumatic.toml`) and which of its projects to run (see below) |
| `--browser firefox` | run in Firefox; tests written with `t.any_page()` run unchanged |

`pneumatic_test/examples/fixture_e2e.rs` is a working suite against the fixture app.

### Steps, soft assertions, data rows, roles and projects

**Named steps** (Playwright's `test.step`) show in the HTML report under the test, in the JUnit
output and in the trace; a failing step names itself in the error (`step "Sign in": ...`), and a
step the test never finished (a timeout inside it) is marked as where the test stopped. Steps
nest.

```rust
t.step("Sign in", async {
    page.fill("label=Username", "qa.nurse").await?;
    page.click("role=button[name=Sign in]").await
}).await?;
```

**Soft assertions** (`expect.soft`) let a test check everything on a screen and report all
mismatches at once: a failed `t.soft(...)` is recorded and the test goes on, then fails at the
end listing each one.

```rust
t.soft(expect(&page, "#allergies").to_contain_text("Penicillin")).await;
t.soft(expect(&page, "#weight").to_have_text("72 kg")).await;
t.soft_check(rows.len() == 12, "12 medication rows");
```

**Data-driven tests**: one function, one test per row of a CSV or JSON file (or a list in
code). Each row is a test of its own with its own result, retries and trace, named after the
row's `case`, `name`, `title` or `id` column (`finds_record[REC-0042]`); the row's values are
noted on the result. A file that cannot be read becomes one failing test saying why. Use
synthetic data: values end up in test names and reports.

```rust
use pneumatic_test::{Runner, TestContext, data::Row, expect, tests};

async fn finds_record(t: TestContext, row: Row) -> anyhow::Result<()> {
    let page = t.goto("/search").await?;
    page.fill("label=Record number", row.get("record")?).await?;
    page.click("role=button[name=Search]").await?;
    expect(&page, "#result .name").to_have_text(row.get("name")?).await
}

fn main() {
    Runner::new(tests![smoke_test @smoke])
        .tests(pneumatic_test::data::each_csv("finds_record", "tests/data/records.csv", finds_record))
        .exit();
}
```

**Sign-in roles** (Playwright's setup projects): register how each role signs in; the runner
signs in once per run the first time a test needs the role and loads the saved cookies and
storage into that test's pages. `Test::role("nurse")` or a project's `role` picks it;
`t.page_as("pharmacist")` opens a second, separately signed-in page in the same test, for
workflows with two people (a nurse orders, a pharmacist verifies). A role nobody uses never
signs in; a failed sign-in fails the tests that need it with the reason, and its trace is kept.
The saved state goes to `<output>/.auth/<role>.json`: it holds live session tokens, so keep the
output folder out of git (it is in `.gitignore`). Read credentials from environment variables,
never from the test file.

```rust
async fn sign_in_nurse(t: TestContext) -> anyhow::Result<()> {
    let page = t.goto("/login").await?;
    page.fill("label=Username", &std::env::var("NURSE_USER")?).await?;
    page.fill("label=Password", &std::env::var("NURSE_PASSWORD")?).await?;
    page.click("role=button[name=Sign in]").await?;
    page.wait_for("#welcome", pneumatic_test::pneumatic::State::Visible).await?;
    Ok(())
}

fn main() {
    Runner::new(tests![med_list, order_verified])
        .role("nurse", |t| Box::pin(sign_in_nurse(t)))
        .role("pharmacist", |t| Box::pin(sign_in_pharmacist(t)))
        .exit();
}
```

**A config file and projects**: `pneumatic.toml` (next to `Cargo.toml`, or `--config PATH`)
holds runner options under their command-line names, so a CI line stays short. Each
`[[project]]` runs the suite once more with its own options on top: another browser, another
role, another base URL or a narrower `grep`. Results are named `test [project]` and grouped by
project in JUnit. The command line wins over the file; `--project NAME` runs one project.

```toml
# pneumatic.toml
base-url = "http://127.0.0.1:8099"
workers = 4
retries = 1
scans = ["security", "sensitive"]
junit = "test-results/junit.xml"
json = "test-results/results.json"

[[project]]
name = "edge-nurse"
browser = "msedge"
role = "nurse"

[[project]]
name = "chrome-pharmacist"
browser = "chrome"
role = "pharmacist"

[[project]]
name = "firefox-smoke"
browser = "firefox"
tag = ["smoke"]
```

**Firefox in the runner**: `--browser firefox` (or a project's `browser = "firefox"`) runs the
tests in Firefox over WebDriver BiDi. Tests that should run in every browser use
`t.any_page()` / `t.any_goto(path)`, which return a [`pneumatic::AnyPage`]: the calls Chrome,
Edge and Firefox share, with `page.expect(sel).to_have_text(..)` and
`page.expect_page().to_have_url(..)`. `t.page()` stays Chrome and Edge only (it says so in
Firefox). In Firefox there are no traces, scans, mocks or roles yet; screenshots on failure work.

**Merging sharded runs**: run each shard with `--json DIR/results.json` (the JSON is the whole
run: results, steps and properties), collect the shards' output folders, then:

```
pneumatic-merge-reports all-shards/ --html merged/report.html --junit merged/junit.xml --json merged/results.json --copy-assets
```

Trace and screenshot links are rewritten to work from the merged report (`--copy-assets` copies
them next to it so the folder can be published alone). It exits 1 when any test failed.

To look at a failure by hand, set `PNEUMATIC_DEBUG_HOLD=600` (seconds): a failing test keeps its
browser open, prints `PNEUMATIC_DEBUG_PAUSED` with the DevTools address and waits for Enter. This
is what pneumatic-mcp's `test_debug` uses to hand the page to an agent.

Moving an existing Playwright suite: see the [porting guide](docs/porting-from-playwright.md).

### Plain-English scripts

Tests can also be written as plain text that support and QA staff can read and write, run by the
same runner with nothing to compile:

```text
Test: A new medication order starts as pending @smoke
  Log in as nurse
  Open patient Smith, John
  Add Tylenol, 500 milligrams
  Check the row with "Tylenol" shows "Pending"
```

`cargo run -p pneumatic_test --bin pneumatic-script -- test-scripts --base-url http://127.0.0.1:8098`.
Elements are named as the screen shows them, recipes are reusable steps, and data sets feed
`Use a patient from patients where unit is Oncology` lines. See [docs/test-scripts.md](docs/test-scripts.md).

## Getting started: MCP and Claude Code

```
cargo build --release --bin pneumatic-mcp
claude mcp add pneumatic -- /path/to/target/release/pneumatic-mcp --browser msedge --block-images
```

or in a project's `.mcp.json`:

```json
{
  "mcpServers": {
    "pneumatic": {
      "command": "/path/to/pneumatic-mcp",
      "args": ["--browser", "chrome", "--output-dir", "mcp-output"]
    }
  }
}
```

Tool names match Playwright MCP's (`browser_navigate`, `browser_snapshot`, `browser_click`,
`browser_type`, ...), so prompts carry over, plus tools for the scans, traces, login state and
the watchdog. The full list is under [MCP server reference](#mcp-server-reference).

pneumatic-mcp is for development and test environments only. By default its browser opens only
localhost, loopback addresses and the reserved test domains (`*.localhost`, `*.test`,
`*.example`, `*.invalid`); add a test environment with `--allowed-origins`. Hosts named like
production are refused. See [guard rails](docs/ai-agents.md#guard-rails).

Agents can also turn a browser session into a test, run the project's suite, debug a failing
test on its live page and heal selectors that broke. The repository ships three Claude Code
agents for this (`.claude/agents/`: planner, generator, healer) and a
[test plan format](specs/README.md). See [docs/ai-agents.md](docs/ai-agents.md).

`/qa PROJ-123` in Claude Code tests a Jira ticket end to end. The agents read the ticket and
its screenshots, run the regression tests around it, test each acceptance criterion with
screenshots, and write tests that cover it. The run ends with a report that gives a
PASS / FAIL / BLOCKED verdict and shows the evidence behind it. See
[docs/agentic-qa.md](docs/agentic-qa.md).

## Windows desktop apps (Blazor Hybrid, WebView2)

A Blazor Hybrid app (`BlazorWebView` in WinForms, WPF or .NET MAUI) draws its UI in WebView2,
which is Chromium. pneumatic starts the app with WebView2's DevTools port turned on, attaches,
and gives you the app's window as an ordinary `Tab`: locators, auto-wait, `expect`, the data
checks, the personal-data scan, axe-core and traces all work as they do in a browser.

```rust
use pneumatic::desktop::{AppOptions, DesktopApp};
use pneumatic::{BlazorWait, expect};

let mut opts = AppOptions::new(r"C:\Program Files\MyApp\MyApp.exe");
opts.launch.blazor = Some(BlazorWait::hybrid());       // wait for Blazor before every action
let app = DesktopApp::launch(opts).await?;
let tab = app.main_tab().await?;                       // the main window
tab.fill("#record", "REC-0042").await?;
tab.click("text=Search").await?;
expect(&tab, "#result .name").to_have_text("Example, Alice").await?;

tab.click("#details").await?;                          // opens a second window
let details = app.wait_for_window("Record details", Duration::from_secs(10)).await?;  // its <title>

app.ensure_running()?;                                 // "MyApp.exe is no longer running (exit code 3)"
app.close().await?;                                    // closes the windows, then ends the process tree
```

How it works and what to know:

- The app is started with `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--remote-debugging-port=...`
  and, by default, a throwaway profile (`WEBVIEW2_USER_DATA_FOLDER` in the temp folder, deleted
  on close). The throwaway profile keeps runs apart and lets several copies run at once. With
  `isolate: false` the app uses its normal profile; close every other copy of the app first,
  because copies that share a profile share one browser process, which ignores new arguments.
- `AppOptions::page` and `wait_for_window` pick a window by text in its URL or title. The title
  is the page's HTML `<title>` (from the host page, or set by the app), not the window caption
  set in .NET. Blazor Hybrid pages all live at `https://0.0.0.1/`, so give each host page or
  window a distinct `<title>` if tests need to tell them apart.
- The page has already loaded when pneumatic attaches. The network log, and the Blazor hook,
  start from that moment; set `reload: true` to reload once so the scans see the first load.
- A crash shows as "no longer running (exit code N)" from `ensure_running()` and in pneumatic-mcp's
  errors, rather than as a selector timeout.
- The app is started suspended and put in a Windows job object before it runs, so everything it
  starts (the WebView2 browser, renderers, crash handler) belongs to the job. `close()` first
  sends each of its windows WM_CLOSE and gives it `close_grace` (default 15 s) to exit by itself,
  so the app can save its own state, then ends the whole job. If the test runner itself is
  killed, Windows ends the app with it. As a further backstop, `cleanup_leftovers` (and
  pneumatic-mcp at start-up) finds an app left by a dead runner through its
  `WEBVIEW2_USER_DATA_FOLDER`, ends it and its WebView2 processes, and removes the profile.
- **What does not apply:** the app makes up its own response headers, cookies and TLS for the
  UI it serves from memory, so the header, cookie and transport findings say nothing about it.
  Calls the app makes from .NET (`HttpClient`, SQL) never pass through the WebView and are not
  seen by the network log or the over-sharing check. There is no SignalR circuit: use
  `BlazorWait::hybrid()`.
- Native parts of the app (the window frame, menus, message boxes, the tray icon) are not
  WebView2 content and are not reachable this way.
- **Security:** while the app runs, any program on the machine that can reach `127.0.0.1` can
  drive it through the DevTools port. Run this on build and test machines, not on machines
  where people work with real patient data.

Try it with the bundled fixture app (needs the .NET 10 SDK):

```
dotnet build fixtures/blazor-hybrid -c Release
cargo run --example desktop_flow -- fixtures/blazor-hybrid/bin/Release/net10.0-windows/PneumaticHybridFixture.exe
```

With pneumatic-mcp, `--app PATH` drives the app instead of a browser (add `--blazor-hybrid`,
`--app-arg ARG`, `--app-page TEXT`); `browser_tabs` lists and switches windows, and
`browser_close` ends the app. `--cdp-endpoint http://127.0.0.1:9222` attaches to an app or
browser that is already running with a DevTools port, and only detaches on close. Other
Chromium-based desktop apps (Electron, CEF) can be attached the same way when you start them
with `--remote-debugging-port`.

## Monitoring servers: pneumatic-monitor and Zabbix

`pneumatic-monitor` runs the checks in a YAML file once and reports, for a scheduled task and
Zabbix (or anything that reads exit codes: 0 OK, 1 WARNING, 2 CRITICAL, 3 UNKNOWN). Most
checks need no browser and use a few MB; `browser` checks start Chrome or Edge headless for
that check only.

```yaml
defaults:
  base_url: https://downtime.example.test/
checks:
  - { name: home-page, kind: http, url: /, expect: { status: 200, contains: ["Sign in"], max_ms: 5000 } }
  - { name: blazor-hub, kind: blazor_negotiate }
  - { name: certificate, kind: tls, url: https://downtime.example.test, warn_days: 30 }
  - { name: security-headers, kind: security, url: /, fail_on: high }
  - name: data-is-current
    kind: sql_freshness
    query: SELECT MAX(FinishedUtc) FROM dbo.SyncLog WHERE Status = 'OK'
    max_age: 15m
  - name: sign-in
    kind: browser
    url: /
    steps:
      - fill: { selector: "#username", value: "${cred-user:pneumatic-monitor/app}" }
      - fill: { selector: "#password", value: "${cred:pneumatic-monitor/app}" }
      - click: "#signin"
      - expect_visible: "#record"
```

At a site (Windows, no Rust needed): install the MSI, then from an elevated prompt

```
pneumatic-monitor validate C:\ProgramData\pneumatic-monitor\checks.yaml
pneumatic-monitor install --checks C:\ProgramData\pneumatic-monitor\checks.yaml --zabbix-server zabbix.example.test
pneumatic-monitor credential set pneumatic-monitor/app --user mon.user --for-task
```

`install` creates a dedicated low-privilege account and the scheduled task;
`credential set --for-task` puts the secret in that account's Windows Credential Manager.
Database checks cover queries, stored procedures (rolled back), data freshness and
source-versus-copy counts. The Zabbix template in `contrib/zabbix/` discovers every check
from the report and adds status, duration, value and message items with triggers.
Reference, installing, scheduling and production safety: [docs/monitor.md](docs/monitor.md).
Building from source: `cargo build --release --features monitor,mssql`.

## Load tests: spike, stress, soak and breakpoint

`pneumatic::load` runs scenarios in many simulated users at once and reports how the app
held up. The load follows a profile:

| Profile | Shape | Answers |
|---|---|---|
| `Profile::load(users, up, hold, down)` | ramp up, hold, ramp down | does it meet its targets at the expected load? |
| `Profile::spike(base, peak)` | steady baseline, sudden jump to the peak, back to baseline | does it survive a sudden rush (a shift change, the start of a downtime) and recover? |
| `Profile::stress(start, step, steps, hold)` | a staircase of rising steps | where does it start to slow down or fail? |
| `Profile::soak(users, duration)` | steady load for hours | does it leak memory, connections or circuits? |
| `Profile::breakpoint(max, duration)` | one long ramp, stopped when a threshold breaks | how much can it take? |
| `Profile::custom(stages)` | your own stages | |

Each user loops: run the scenario, pause for a random think time, run it again. `vu.step`
times named steps. Users are either real browser users (`run_browsers`: each gets its own
isolated context and tab, so it holds its own Blazor Server circuit, the realistic load for a
Blazor app) or plain tasks (`run`: API calls with your own HTTP client).

```rust
use std::time::Duration;
use pneumatic::load::{Browsers, LoadTest, Profile, Threshold};

let report = LoadTest::new("search spike", "https://app.test", Profile::spike(5, 50))
    .think(Duration::from_secs(1), Duration::from_secs(3))
    .threshold(Threshold::p95("search", Duration::from_secs(2)))
    .threshold(Threshold::error_rate(0.01))
    .threshold(Threshold::recovers(1.5)) // recovery p95 within 1.5x of the baseline
    .run_browsers(Browsers::default(), |vu| async move {
        let tab = vu.tab()?;
        if vu.iteration() == 1 {
            vu.step("sign in", sign_in(tab, &vu.user_name("load.user"))).await?;
        }
        vu.step("search", async {
            tab.fill("#record", "REC-0042").await?;
            tab.click("#go").await?;
            tab.text("#result .name").await
        })
        .await?;
        Ok(())
    })
    .await?;
report.write_html("results/load.html")?;  // charts: users, iteration time, throughput
report.write_junit("results/load.xml")?;  // one test case per threshold
assert!(report.passed(), "{}", report.markdown());
```

### Users or arrivals

By default the targets are **users** (a closed model): each one waits for its answer, thinks,
and goes again, so when the app slows down its users send less. Real outside traffic does not
wait: add `.arrivals(max_users)` to any profile and the targets become **iterations started
per second** (an open model, like k6's arrival-rate executors), run by a pool of at most
`max_users` users with no think time. When every user is busy, the arrival is *dropped* and
counted; `Threshold::dropped(0.01)` fails the run when more than 1% are.

```rust
Profile::spike(20, 150).arrivals(300)          // 20/s, jumping to 150/s
Profile::arrival_rate(50, Duration::from_secs(600), 200)  // a steady 50/s for 10 minutes
```

The same 10 → 150 spike against the fixture shows why it matters. As users, the app was back
to 48 ms the moment the spike ended. As arrivals, 31% of the peak was dropped and the queue
was still draining well into recovery (recovery p95 49× the baseline).

### Mixing API users and browser users

Big tests make most of the load with cheap protocol-level users and keep a few real browsers
to measure what a person sees. `run_mix` runs several groups at once, each with its own
scenario, kind of user and (optionally) its own profile:

```rust
use pneumatic::load::{Browsers, Group, LoadTest, Profile, Threshold};

let report = LoadTest::new("shift change", "https://app.test", Profile::spike(20, 200).arrivals(400))
    .threshold(Threshold::p95("browser/search", Duration::from_secs(2))) // `group/step`
    .threshold(Threshold::p95("api/search", Duration::from_millis(400)))
    .threshold(Threshold::dropped(0.01))
    .run_mix(vec![
        Group::plain("api", |vu| async move { /* HTTP calls */ Ok(()) }),     // follows the spike
        Group::browser("browser", Browsers::default(), browser_search)
            .profile(Profile::constant(5, Duration::from_secs(255))),       // 5 browsers throughout
    ])
    .await?;
```

User ids are unique across groups, so `vu.user_name("load.user")` gives every user its own
test account. The report has each group's stages, charts and per-second table, and steps are
named `group/step`. `ErrorRate`, `Dropped`, `Recovery` and `Capacity` thresholds take an
optional group (`Threshold::error_rate_in("api", 0.01)`); without one they cover all groups.

### Several machines

One machine runs a few thousand API users or a few dozen browser users. For more, split the
test into shards. Every machine runs the same test with its own shard number and the same
start time (UTC), and saves its raw results. A merge then builds one report from all of them:

```rust
let test = LoadTest::new("shift change", "https://app.test", Profile::spike(40, 400))
    .shard(Shard::parse("2/4")?)                                // this machine's quarter
    .start_at(parse_start_time("2026-12-16T19:30:00Z")?);       // the same on every machine
test.run_mix_raw(groups).await?.write("results/shard-2.json")?;

// once the four files are together:
let report = pneumatic::load::merge_files(&["results/shard-1.json", /* ... */ "results/shard-4.json"])?;
```

- Users split as evenly as whole users allow (10 over 4 machines: 3, 3, 2, 2). Arrival rates
  split exactly. User ids interleave, so every user keeps its own test account.
- The merged percentiles come from every machine's samples together, never from averaging
  each machine's p95 (that gives a wrong number).
- The report has a row per machine (late start, CPU, lowest free memory) and says which
  machines were overloaded, which shards are missing, or that a report covers one shard only.
- The machines' clocks must agree: domain-joined Windows machines already sync with the
  domain controller, others need NTP.

With the example, run the fixture once where every machine can reach it, then one shard per
machine, then the merge:

```sh
cargo run --release --example load_test -- --serve 0.0.0.0:8099
cargo run --release --example load_test -- --mode api --arrivals --url http://APP-HOST:8099 \
    --shard 1/2 --start-at 2026-12-16T19:30:00Z        # and --shard 2/2 on the other machine
cargo run --release --example load_test -- --merge shard-1/run.json shard-2/run.json --out merged
```

Run on one PC, two shards of the 20 → 150/s spike merged to the same totals as a single run
(3,210 planned iterations, 32% dropped). The report also showed the PC's own limits: both
shards at 100% CPU and almost out of memory. That is exactly what spreading the users over
real machines fixes.

### The report

The report gives percentiles per step, then per stage (baseline, rise, peak, fall, recovery)
and per second for whole iterations. Each user's first iteration (usually the sign-in) is
left out of those, so arriving users do not inflate them. It also lists distinct errors with
personal data masked and where each was first seen. In a breakpoint test, latency,
error-rate and drop thresholds are the stop rule (checked every second over the last 10 s),
and `Threshold::capacity(n)` judges the result: "held 71 users, broke at 76".

Things it watches for you:

- **Test environments only.** The target goes through the same production guard as pneumatic-mcp:
  local and `*.test` hosts pass, `prod`/`prd`/`production` hosts are refused, anything else
  needs `.allow_origin("*.staging.example.org")`. Never point a load test at a live hospital
  system.
- **Memory.** Browser users cost about 60 MB each plus 250 MB per browser (20 users share one
  by default). A run refuses browser peaks (all browser groups together) that will not fit in
  free memory and says by how much.
- **The test machine.** CPU is sampled every second. When the machine running the users is
  at 90%+ CPU, the report says so: in those seconds the response times include its own delay.

Try it against the fixture, which can play a server with limited capacity (`FixtureConfig::capacity`):

```sh
cargo run --release --example load_test -- --profile spike --scale 0.25                 # browser users
cargo run --release --example load_test -- --profile spike --mode api --arrivals --scale 0.25
cargo run --release --example load_test -- --profile spike --mode mix --scale 0.25      # API load + 3 browsers
cargo run --release --example load_test -- --profile breakpoint --mode api --scale 0.25
```

## Resilience drills: failures, failover, restores and a whole shift

`pneumatic-drill` keeps one real browser session open on a page of the app and breaks things under
it, then checks that the app **recovers or shows a clear error, and never shows old data that
looks current**. Full guide: [docs/resilience.md](docs/resilience.md).

| Drill | What it does |
|---|---|
| Failure injection | cuts, blackholes or slows the SQL Server link through a fault proxy, ends the app's SQL sessions, recycles the IIS app pool, drops the Blazor live connection, takes the browser offline or onto a slow network |
| SQL Server failover | a planned Always On failover while the page is open, with read-only before/after queries proving no data was lost |
| Restore drill | restores the latest backup into a scratch `*drill*` database, runs `VERIFYONLY`, `CHECKDB` and your database checks, points a test instance of the app at it, then drops it |
| A whole shift | one session for 12 hours or more with the page clock sped up, watching the tab's heap, DOM nodes, listeners, browser memory, server-side circuits and data refresh |

```powershell
pneumatic-drill faults drills\lab.json --out drill-results\lab
```

The report has a row per scenario (what broke, passed or failed, how long until an error
showed, how long until it recovered) and a timeline per scenario, one mark per reading:

```text
- **SQL Server unreachable** `...|.!!!!!!!!^!....`        error shown, then recovered: passed
- **SQL Server unreachable** `...|....SSSSS^S....`        old data, no error: FAILED
  the page showed old data as if it were current at 2m 5s after the fault (as of 2m 5s ago (max 2m))
```

Each reading is fresh, *error shown* (reconnect dialog, error banner, alert, error wording),
*stale* (its "as of" time is too old, it stopped changing, or it differs from a SQL query) or
*blank*. Stale or blank with no error is a failure. Faults that act on shared servers and the
restore drill need `--allow-disruptive`, and every server a drill touches goes through the
production guard: test environments only.

## Recording tests

```
cargo run --release --bin pneumatic-codegen -- http://127.0.0.1:8099/ --out tests/recorded.rs
```

Opens a browser window and writes a Rust test for `pneumatic_test` as you click and type. The
file is rewritten after every step, so closing the window keeps what was
recorded. Password fields and values that look like personal data become environment variable
reads instead of literals.

A toolbar at the top of the recorded page adds checks:

- **Text**, **Visible** or **Value**, then click an element. While you pick, the element under
  the pointer is outlined with the selector the check will use, and your click goes to the
  recorder, not the page, so picking a button does not press it. Escape cancels.
- **Text** opens a small editor with the element's text. Add it as it is (`to_have_text`), or
  cut it down to the part that does not change, such as `Saved` out of `Saved at 10:42`, which
  makes it a "contains" check (`to_contain_text`). A text check's selector never names the text
  it checks, so it may be a CSS path where a click would get a role and name.
- **Value** checks a field's current value (`to_have_value`); **Visible** checks that the
  element is shown (`to_be_visible`); **Title** checks the page title at once.
- Text or a value that looks like personal data, and any password field, is not written into the
  test: the check reads an environment variable instead (`PNEUMATIC_SECRET`...), and the editor
  does not open for it.
- **⇅** moves the toolbar to the bottom edge if it covers something.

The toolbar lives in a closed shadow root: page selectors cannot match it, page styles do not
reach it, and its own clicks and keys are never steps. It shows in the top frame only, so checks
inside an iframe still have to be written by hand.

Drags and uploads are recorded too:

- A drag becomes `drag_to` from the source to the element it was dropped on, for HTML5 drag
  and drop and for lists and sliders that move on mouse or pointer events. A drag released over
  its own list or track, and any slider drag, becomes `drag_by(dx, dy)`. A press that moves
  less than 8 pixels stays a click, the click the browser fires after a drag is not recorded,
  and dragging across text to select it is not a step.
- Picking files in a file input becomes `set_input_files`. The page knows only the files'
  names, so the test reads them from an `UPLOAD_DIR` folder (`fixtures/uploads`, or
  `--upload-dir DIR`; the `PNEUMATIC_UPLOAD_DIR` environment variable overrides it when the test
  runs): put synthetic files with those names there. Several files work, nothing of their
  contents is recorded, and a name that looks like personal data becomes `file1.pdf`. When a
  button opens the file chooser, its click is left out, since replaying it would open the
  browser's file dialog.

What recording the fixture's `/drag-upload` page writes (the comments at the top left out):

```rust
use pneumatic_test::TestContext;

const UPLOAD_DIR: &str = "fixtures/uploads";

fn upload_file(name: &str) -> std::path::PathBuf {
    std::env::var_os("PNEUMATIC_UPLOAD_DIR")
        .map_or_else(|| UPLOAD_DIR.into(), std::path::PathBuf::from)
        .join(name)
}

async fn recorded(t: TestContext) -> anyhow::Result<()> {
    let page = t.page().await?;
    page.goto("http://127.0.0.1:8099/drag-upload").await?;
    page.drag_to(r#"testid="item-alpha""#, r#"testid="item-gamma""#, &Default::default()).await?;
    page.drag_to(r#"text="Sample task""#, r#"testid="lane-done""#, &Default::default()).await?;
    page.drag_by(r#"role=slider[name="Volume"]"#, 60.0, 0.0, &Default::default()).await?;
    page.set_input_files(r#"label="Scan file""#, &[upload_file("scan.png")]).await?;
    Ok(())
}

pneumatic_test::main!(recorded);
```

Files dropped onto the page from outside the browser cannot be replayed; they are written as a
`TODO` comment naming the files.

An AI agent can record the same way through pneumatic-mcp: every action it takes is recorded with a
stable selector, `browser_expect` adds assertions, and `test_generate` writes the test. See
[docs/ai-agents.md](docs/ai-agents.md#recording-a-test).

### Converting Selenium IDE and Playwright tests

```
cargo run --release --bin pneumatic-codegen -- --convert recorded.side --out tests/recorded.rs
cargo run --release --bin pneumatic-codegen -- --convert test_login.py --base-url http://127.0.0.1:8099 --out tests/login.rs
```

`--convert` reads a Selenium IDE project (`.side`) or a script written by `playwright codegen`
(Python sync or async, pytest, JavaScript or TypeScript) and writes the same kind of Rust test a
recording does, one test per test in the file (`--test NAME` picks one). No browser is opened.

- Selenium IDE: `open`, `click`, `doubleClick`, `mouseOver`, `type`, `sendKeys` with keys only
  (`${KEY_ENTER}`), `select` (`label=` / `value=`), `check`, `uncheck`, `pause`, `assertText`,
  `verifyText`, `assertValue`, `assertTitle`, `assertElementPresent` / `NotPresent` (checked as
  visible / hidden) and `waitForElementVisible` / `NotVisible`. Locators: `css=`, `id=`,
  `name=`, `xpath=`, `linkText=` (a link with that exact name), `partialLinkText=`. The
  project's URL becomes the base URL, so `open /path` stays relative.
- Playwright: `goto`, `click` (also right and double), `dblclick`, `hover`, `fill`, `clear`,
  `press`, `keyboard.press`, `check`, `uncheck`, `set_checked`, `select_option`,
  `set_input_files`, `drag_to`, `wait_for_timeout`; locators from `locator`, `get_by_role`
  (`name`, `exact`, `level`), `get_by_label` / `text` / `placeholder` / `test_id` / `alt_text` /
  `title` (strings or regular expressions), `filter(has_text=)`, `first`, `last`, `nth`,
  `frame_locator` and `content_frame`; and `expect` with `to_have_text`, `to_contain_text`,
  `to_have_value`, `to_be_visible`, `to_be_hidden` (and their `not`) and `to_have_title`.
  JavaScript names (`getByRole`, `toHaveText`) map the same way.

Anything else (`storeText`, `setWindowSize`, `toHaveURL`, `toHaveCount`, popups, `page.mouse`,
template strings) becomes a `TODO` comment holding the original line, and the command lists
those lines when it finishes. Values typed into password-like fields and values that look like
personal data become environment variable reads (`PNEUMATIC_SECRET`, `PNEUMATIC_SECRET_2`...), as in a
recording; the command says which variable stands for which field. Samples:
`tests/fixtures/convert/`.

## Network mocking and screenshot comparison

```rust
use pneumatic::route::{Fulfill, Route, RouteAction};
tab.route(Route::new("**/api/records/*")?.method("GET")
    .fulfill_json(200, &serde_json::json!({ "name": "Example, Alice" }))).await?;
tab.route(Route::new("**/*.png")?.abort()).await?;

pneumatic::expect(&tab, "#chart").to_have_screenshot("chart.png", &Default::default()).await?;
```

A handler decides per request and can read the body, which is how a mock answers what was
posted (`RequestInfo::post_data`); bodies too big for
the browser's own event are fetched for handlers:

```rust
tab.route(Route::new("**/api/save")?.method("POST").handler(|req| {
    let body: serde_json::Value = serde_json::from_slice(req.post_data.as_deref().unwrap_or(b"{}")).unwrap_or_default();
    if body["id"] == "REC-0001" { RouteAction::Fulfill(Fulfill { status: 409, headers: vec![], body: b"{}".to_vec() }) }
    else { RouteAction::Fallback }
})).await?;
```

Interception costs a round trip per paused request, so the browser pauses only what a
route's pattern can match (a `re:` route, or the request gate, pauses everything) and stops
intercepting when the last route and blocked type are gone. Screenshot baselines live in `__screenshots__/` (`PNEUMATIC_SNAPSHOT_DIR`); set
`PNEUMATIC_UPDATE_SNAPSHOTS=1` or pass `--update-snapshots` to accept a new look. Comparison is
per pixel with a colour threshold and an allowed ratio of differing pixels, after leaving out
anti-aliased edges and (with `min_region_pixels`) areas too small to matter. Masks must match
something, the page is stabilized first and the baseline, actual and diff images go into the
run folder; see [masked visual checks](docs/resilience-healing.md#masked-visual-checks).

# Reference

## Blazor and locators

### Blazor notes

- Blazor Server renders after the SignalR circuit connects, so elements appear late and
  re-render. Every action waits for the element; you rarely need explicit waits.
- For app-wide "busy" states, `tab.wait_for_function("!document.querySelector('.loading')")`.
- A click that lands on an overlay is not sent: the driver waits until the element itself is
  the one under the pointer. This is the main cause of "random" failures in hand-rolled drivers.
- `fill` sets the value, then fires `input` and `change`, which Blazor's `@bind` needs.

### Waiting for Blazor to be ready

A prerendered Blazor Server page shows its buttons before the SignalR circuit is connected.
They look enabled, but a click in that window does nothing: no error, the result just never
comes, and the test times out somewhere later. The same happens while the circuit is
reconnecting after an app pool recycle. That pattern fits "random" timeouts that come and go
with server load.

pneumatic installs a small script in every new page (before the app's own scripts) that
watches the circuit's WebSocket and records when the SignalR handshake finishes and when the
socket closes. Then:

```rust
use pneumatic::{BlazorWait, LaunchOptions, by_label, by_role};

// once, on demand
tab.wait_for_blazor(&BlazorWait::default()).await?;

// or before every action, for the whole run
let opts = LaunchOptions { blazor: Some(BlazorWait::default()), ..Default::default() };

// or for one tab from here on
tab.set_blazor_wait(Some(BlazorWait::default()));
tab.fill(&by_label("Record number"), "REC-0042").await?;
tab.click(&by_role("button").name("Search").to_string()).await?;
```

"Ready" means `window.Blazor` exists, the circuit's handshake has completed and the socket is
still open, no reconnect dialog (`#components-reconnect-modal`) is showing, and, if you give one,
your own `expression` is truthy (for example a "data loaded" flag your app sets). If the
`#blazor-error-ui` banner appears, it fails at once with the banner's text. A timeout says what
was missing, for example `Blazor not ready after 30000 ms: the SignalR handshake has not
completed. (Blazor loaded: true, circuit sockets: 1, connected: false, ...)`.

- Blazor WebAssembly has no circuit: use `BlazorWait::webassembly()` (`--blazor-wasm` in pneumatic-mcp).
- If the app falls back from WebSockets to long polling (a proxy that blocks WebSockets), the
  hook cannot see the handshake: set `require_circuit: false` and give an `expression`.
- The hook only watches sockets whose URL contains `_blazor`, `signalr` or `hub`. Turn it off
  with `LaunchOptions { blazor_hook: false, .. }`.

### Locators

Selectors also take Playwright's `getBy...` locators, with the same auto-wait:

| Playwright | pneumatic selector | Rust builder |
|---|---|---|
| `get_by_role("button", name="Search")` | `role=button[name=Search]` | `by_role("button").name("Search")` |
| `get_by_role("heading", name="Results", exact=True, level=1)` | `role=heading[name="Results"][level=1]` | `by_role("heading").name("Results").exact().level(1)` |
| `get_by_label("Record number")` | `label=Record number` | `by_label("Record number")` |
| `get_by_text("Sign out")` | `text=Sign out` | `by_text("Sign out")` |
| `get_by_placeholder("Record ID")` | `placeholder=Record ID` | `by_placeholder("Record ID")` |
| `get_by_test_id("save")` | `testid="save"` | `by_test_id("save")` |

Plain values match case-insensitively as "contains"; `"quoted"` values are exact; `/regex/i`
works too. Roles are ARIA roles (implicit, like `<button>` and `<h1>`, or from `role=`); names
are accessible names (aria-label, aria-labelledby, `<label>`, then text). Hidden elements are
skipped unless you add `[include-hidden]`. Test ids come from `data-testid`, `data-test-id` or
`data-test`. `tab.locate(selector, 20)` (and the `browser_locate` MCP tool) lists what a
selector matches, with refs, without acting.

Roles also filter on ARIA state, like Playwright's `checked=`, `pressed=`, `expanded=`,
`selected=` and `disabled=`: `role=checkbox[checked]`, `role=checkbox[checked=false]`,
`role=checkbox[checked=mixed]` (an indeterminate box), `role=button[pressed]`,
`role=button[name=Menu][expanded=false]`, `role=tab[selected]`, `role=button[disabled]`; the
builder has `.checked(true)`, `.checked_mixed()`, `.pressed(false)`, `.expanded(true)`,
`.selected(true)` and `.disabled(true)`. States follow ARIA: native checkboxes and radios count
for `checked`, `<option selected>` for `selected`, `<details open>` for its `<summary>`'s
`expanded`, and `disabled` includes buttons inside a disabled `<fieldset>` and anything under
`aria-disabled="true"`. A state on a role that can't have it (`role=link[pressed]`) is an error,
not "no match".

CSS selectors also find elements inside open shadow roots. To go into an iframe, add
`enter-frame` after the frame's selector: `#editor >> enter-frame >> role=button[name=Save]`
(`frame_selector("#editor", "...")` builds it; frames nest). Frames from another origin (a
payment form from another site) work the same way for actions, waits, reads and `expect`: the
page script can't see into them, so the driver runs the rest of the selector in the frame's own
context (a DevTools session of its own when Chrome runs the frame in another process) and adds
the frame's offset to click points. Same-origin frames still cost one call. Snapshots show a
frame from another origin without its content, with the selector that reaches it; `tab.locate`
and refs don't reach inside it.

### Text drawn on screen (OCR)

Some screens draw their text instead of putting it in the DOM: a `<canvas>` app, a chart, a
scanned form shown as an image, an embedded viewer, a remote session streamed into the page.
`ocr=` selectors read the screen with Windows' own OCR engine (`Windows.Media.Ocr`, built into
Windows 10 and 11, nothing to install; feature `ocr`, on by default) and act on where the words
are drawn:

```rust
tab.click("ocr=Discharge patient").await?;                    // contains, any case
tab.click("#ward-board >> ocr=/Bed \\d+/ >> nth=1").await?;    // read only the canvas; 2nd match
expect(&tab, "#chart >> ocr=\"Saved\"").to_be_visible().await?; // exact words
expect(&tab, "ocr=Loading").not().to_be_visible().await?;
let read = tab.ocr(Some("#chart")).await?;                     // every line and word, with boxes
println!("{}", read.text());
```

A DOM selector in front limits the read to that element's area (and is scrolled into view). A
match stays inside one line. When the words are on screen more than once, an action never takes
the first: it fails and lists every copy with its box. Say which one with anchors, all of which
must hold:

```rust
tab.click("#form >> ocr=\"Save\" >> near=\"Billing\"").await?;        // the Save by the Billing caption
tab.click("ocr=Delete >> right-of=\"Row 12\"").await?;               // the Delete on row 12's line
tab.click("ocr=Open >> inside=css=#orders-panel >> nth=0").await?;    // the first Open in the panel
```

`near=`, `inside=`, `left-of=`, `right-of=`, `above=` and `below=` take text (written like the
target, and read on screen too), `css=<selector>`, or for `inside=` a box `x,y,w,h`. `within=PX`
caps the distance, and `nth=N` picks among what is left, nearest first (`-1` is the last). Two
copies about as near as each other are still ambiguous. All boxes and clicks are in CSS pixels
of the page, never screen pixels, so they hold at any window size, display scaling or zoom (see
[screen size, scaling and zoom](#screen-size-scaling-and-zoom)).
`ocr=` works with `click`, `dblclick`, `right_click`, `hover`, `drag_to`, `drag_by`,
`wait_for` and `expect` (`to_be_visible`, `to_be_hidden`, `to_have_count`, and the text
checks, which see the whole line of the first match). Clicks wait until the text is drawn and
in the same place on two reads running. A failure lists what was read. Each read takes about
100 ms. The screen is captured at twice its size, so small text reads better. The default
language is the Windows user's first language with OCR installed. Set `PNEUMATIC_OCR_LANG=de-DE`
or `OcrOptions::language` to pick another. The `browser_ocr` MCP tool reads the screen and
gives the selector for each match.

OCR reads pixels, so it confuses look-alikes: in testing it read `0042-OL1` as `0042-OLI`. Use
it to find something to click on a drawn screen. Don't rely on it to prove that a record number
or a patient's name is right: check those in the DOM, the database or a document where you can.
OCR runs only on Windows. On other systems the calls fail with `OcrUnavailable` and say why.

### Screen size, scaling and zoom

Nothing is locked to one screen. The screen a page runs on is one setting: the window size in
CSS pixels, the display scaling (Windows' 125%, 150%...) and the browser zoom, or `native` to
use the browser window exactly as it is.

| Setting | Means |
|---|---|
| `1280x720` | 1280 by 720, scaling 100%, zoom 100% (the test runner's default) |
| `1920x1080@1.5` | 1920 by 1080 at 150% display scaling (pixel ratio 1.5) |
| `1366x768@1.25,zoom=110%` | 125% display scaling and the browser zoomed to 110% |
| `native` (or `off`) | no emulation: the real window, its own scaling and zoom (pneumatic-mcp's default) |

Zoom works like Ctrl and +: at `1280x720,zoom=125%` the page sees a 1024 by 576 CSS-pixel
viewport drawn with 1.25 times the pixels. Scale and zoom take `1.5`, `1.5x` or `150%`.

Set it in any of these places; the first one that is set wins:

1. per test: `Test::new(...).viewport("1920x1080@1.5")`, or `t.use_viewport(v)` before its first page
2. the command line: `--viewport 1366x768@1.25`
3. `pneumatic.toml`: `viewport = "1280x720,zoom=125%"`
4. the environment: `PNEUMATIC_VIEWPORT=native`
5. the default: `1280x720` in the test runner, `native` in pneumatic-mcp

`t.viewport()` tells a test which one it runs on. Clicks, element boxes, screenshots and OCR
boxes are all in CSS pixels of the page, so the same test clicks the same thing on every
setting; nothing clicks screen pixels. With a fixed setting the window opens at that size; a
test that asks for a bigger screen than the window is emulated inside it.


```rust
use pneumatic::{DialogAnswer, DragOptions, Emulation, FilePayload, Geolocation, InputFile};

tab.dblclick("#row-7").await?;
tab.right_click("#row-7").await?;                       // contextmenu, real mouse events
tab.drag_to("#card", "#done", &DragOptions::default()).await?; // HTML5 drag and drop or pointer drags
tab.mouse_wheel(0.0, 300.0).await?;

tab.set_input_files("#attachment", &[PathBuf::from("fixtures/sample.csv")]).await?;
// or bytes made by the test, with their own name and type (nothing is written to disk)
tab.set_input_file_payloads("#attachment", &[FilePayload::new("labs.csv", "text/csv", csv)]).await?;
tab.set_input_files_from("#attachments", &[InputFile::from(path), FilePayload::new("a.pdf", "application/pdf", pdf).into()]).await?;

// dialogs are answered the moment they open; with no answer set they are dismissed
let (_, d) = tab.expect_dialog(DialogAnswer::accept_with("Ada"), tab.click("#rename")).await?;

let (_, popup) = driver.expect_popup(&tab, tab.click("a[target=_blank]")).await?;

let (_, resp) = tab.expect_response("**/api/save", tab.click("#save")).await?;
assert_eq!(resp.status, 200);

let mut e = Emulation::device("iPhone 14")?;           // size, scale, touch, mobile user agent
e.timezone = Some("Europe/Berlin".into());
e.geolocation = Some(Geolocation::new(52.52, 13.40)?);
tab.emulate(&e).await?;
driver.grant_permissions_for(&tab, &["geolocation"], "http://127.0.0.1:8099").await?;
tab.set_offline(true).await?;
```

`pneumatic::emulation::devices()` lists the built-in devices (phones, tablets, two desktop
sizes).

In-memory files (`FilePayload`, like Playwright's `{name, mimeType, buffer}`) are handed to the
page as `File` objects through `DataTransfer`, so the page sees exactly the name and MIME type
given and generated test data with personal-looking values never touches the disk. Payloads
over 32 MB go through a private temporary folder for the tab instead (removed when the tab
closes), as big strings through DevTools are slow. An empty MIME type reaches the page as an
empty `type`, as in Playwright; `FilePayload::from_path` takes the type from the extension.

### Slow networks and a fake clock

```rust
use std::time::Duration;
use pneumatic::clock::ClockOptions;
use pneumatic::emulation::{NetworkConditions, network};

tab.set_network(&network("hospital-wifi")?).await?;   // 150 ms, 2000/1000 kbit/s
tab.set_network(&NetworkConditions::custom(300.0, 512.0, 256.0)?).await?;
tab.set_network(&NetworkConditions::none()).await?;    // full speed again

tab.set_timezone("America/Chicago").await?;
tab.clock().install(&ClockOptions::paused_at("2026-11-01T01:59:00")).await?; // before goto
tab.goto("http://app.test/ward").await?;
tab.clock().run_for(Duration::from_secs(15 * 60)).await?; // every timer due fires, in order
tab.clock().pause_at("2026-11-02T07:00:00").await?;       // the morning shift change
```

Network presets (`emulation::NETWORK_PRESETS`): `slow-3g`, `3g`, `4g` (Chrome DevTools' own
numbers), `hospital-wifi` (150 ms, 2 Mbit/s down, 1 Mbit/s up: a busy access point at the edge
of its range) and `vpn` (80 ms, 10/5 Mbit/s); also `offline` and `none`. In JSON
(`Emulation`, pneumatic-mcp's `browser_emulate`) give `"network": "hospital-wifi"`
or `{"latency_ms": 300, "download_kbps": 512}`. The delay applies to every request, the Blazor
circuit's WebSocket included; `set_offline` keeps a throttle in place.

The fake clock (`tab.clock()`, like Playwright's `page.clock`) replaces `Date`, `setTimeout`,
`setInterval` and `performance.now` in the tab's pages, so a 15-minute idle sign-out is tested in
about a second and date logic (midnight, shift changes, the night the clocks change) on any
day. `run_for` fires every timer that falls due, `fast_forward` jumps (due timers fire once),
`pause_at` runs on to a time, `set_system_time` changes the date without firing anything, and
`set_fixed_time` holds `Date` still. Local times in strings follow the tab's time zone. After
a navigation the new page starts at the clock's time. Install it before opening the page whose
timers matter: timers a page started before the install keep real time.

What it does not move: the server's clock (a server-side session timeout still needs real
waiting), `requestAnimationFrame` and CSS animations (so clicks keep working on a paused
clock), web workers, and timers started from Blazor's `/_framework/` scripts
(`ClockOptions::keep_real`), so a Blazor Server circuit's SignalR heartbeat does not time out
while the app's own timers jump ahead.

## Why a timeout happened

When an action, wait, assertion, navigation or whole test times out, pneumatic looks at the
page and the machine at that moment and says what was most likely in the way:

```
waiting for #save to be visible: timed out after 5000 ms
Likely cause: Blazor reconnecting: the reconnect dialog is showing; requests still in flight: POST https://app.example.test/api/orders (4800 ms)
```

| Cause | What was seen |
|---|---|
| `page_unresponsive` | the page did not answer a trivial script within a second |
| `blazor_disconnected`, `blazor_reconnecting`, `blazor_error` | the Blazor circuit state (closed, reconnecting, or `#blazor-error-ui` showing) |
| `requests_in_flight` | requests older than a second with no answer yet; addresses are masked (query values with sensitive names hidden, personal-data-like values masked) |
| `low_memory`, `high_cpu` | free memory under 500 MB or over 95% in use; CPU over 90% (the watchdog's figures when it runs) |
| `slow_navigation` | a `goto`, `reload` or `back` did not reach the load event (the trivial-script check is skipped while a page loads: there is no document to answer it) |
| `element_missing`, `element_detached`, `element_hidden`, `element_covered`, `element_disabled`, `element_moving`, `element_not_editable`, `element_still_present` | what the last auto-wait check said about the target |
| `browser_startup` | a whole test ran out of time while pneumatic_test was still getting its browser from the pool (launching one) or opening its page |
| `test_code` | a whole test ran out of time while no browser action was running: the time went in the test's own code (a sleep, a database query, a lock) |

When a whole test times out, pneumatic_test asks the page what it is busy with (`tab.activity()`:
the action, its target and the last element check) before it stops the test, so the cause is
the action's own (`element_covered` on a stuck click), or `test_code` when there was none.
Causes about the machine (`low_memory`, `high_cpu`) are listed with the others either way.

The same report goes into:

- the error itself (`Likely cause: ...`), and `tab.last_timeout()` (summary, details, kinds,
  causes and the facts behind them); `tab.diagnose_now(...)` looks right now;
- the trace (`timeout_cause` and `timeout_details` in the trace's header);
- pneumatic_test: `test-results/<test>/timeout.json` (the cause, summary, message and facts);
- `TestResult::with_cause` and pneumatic_test: a `timeout_cause` property and the details in
  `<system-out>` in JUnit, "Why it timed out" in the HTML report, and a `timeout_causes` count
  for the whole run (for example `low_memory 2, element_covered 1`);
- pneumatic-mcp: the `timeout_cause` tool (`now: true` to check again).

`tab.set_diagnose(DiagnoseOptions { .. })` changes the thresholds or turns the page and machine
checks off. A cause is a lead, not proof: "low memory" means memory was low when the timeout
fired, which is worth checking on the server, not that it was the only reason.

## Crashes, closed tabs and error kinds

A tab whose renderer crashed, a tab that was closed, and a browser that exited, was killed or
lost its DevTools connection all end the running call **at once**, with an error that says so,
instead of waiting out the timeout. Actions, waits, assertions and scripts on that tab then
fail the same way, straight away (a raw call through `tab.page()` does not check). Chromium reports a renderer crash and a closed tab on the page's own session; the driver
also watches the DevTools socket and the browser's process.

Every error carries a kind you can match on without reading the message:

```rust
use pneumatic::{ErrorExt, ErrorKind};
match tab.click("#save").await {
    Err(e) if e.kind() == ErrorKind::Timeout => { /* pneumatic::diagnosis_of(&e) says why */ }
    Err(e) if e.kind().tab_is_gone() => { /* open a new tab, or a new browser */ }
    r => r?,
}
```

| Kind | Meaning |
|---|---|
| `Timeout` | waited and the time ran out; the [diagnosis](#why-a-timeout-happened) says why |
| `TabCrashed` | the tab's renderer crashed; the browser is usually fine, open a new tab |
| `TabClosed` | the tab was closed while in use |
| `BrowserGone` | the browser exited, was killed or its connection closed |
| `Unresponsive` | the browser or the page is still running but stopped answering: frozen, not crashed |
| `Launch` | the browser could not be started or reached |
| `Navigation` | a navigation failed (`net::ERR_...`), not a timeout |
| `Selector` | the selector itself is invalid |
| `PageScript` | a script run in the page threw |
| `Protocol` | the browser refused a DevTools command |
| `Other` | anything else |

`tab.gone()` and `driver.gone()` say whether (and why) a tab or browser can no longer be used;
`driver.is_alive()` is what the runner's browser pool checks before each test. The runner notes
`tab_crashed` and `browser_gone` failures on the test, and pneumatic-mcp opens a new tab after
one and says so. `tests/crash_recovery.rs` and `pneumatic_test/examples/crash_recovery.rs` crash
a renderer, kill the browser, close a tab and break the connection in a real browser, and check
each call fails within seconds with the right kind.

A browser that **freezes** (still running, no longer answering: a hung or suspended process)
sends no such signal, so the driver probes it: `LaunchOptions::freeze_timeout` (default 20 s)
asks the browser's DevTools endpoint every few seconds and fails every call with
`Unresponsive` once it has been silent that long. `LaunchOptions::page_freeze_timeout` (off by
default; pneumatic-monitor turns it on) does the same for each page's main thread, which an
endless script blocks; it pauses while a dialog is open. `tests/frozen_browser.rs` suspends a
real browser and runs an endless script, and checks each fails fast. See `src/frozen.rs`.

## Memory-aware workers

Parallel runs can push a test machine into swapping, which turns into random timeouts. The
runner can size itself to the memory that is free:

- At start, the number of workers is cut to what fits:
  `(free MB - reserve) / per-worker MB`, at least 1 and at most what you asked for. The run
  prints why (`2 of 8 workers: 2048 MB free, 1024 MB kept free, 500 MB per worker`) and records it in the
  report (`workers` and `memory_plan` properties).
- Before each test, a worker waits while another test is running and free memory is below
  reserve + per-worker. It waits at most `--memory-wait` seconds, then starts anyway, and the
  wait is noted on that test. A worker with nothing else running never waits, so a run can't stall.

| Setting | pneumatic_test | Environment | Default |
|---|---|---|---|
| on or off | `--memory-aware on\|off` | `PNEUMATIC_MEMORY_AWARE` | on |
| memory to keep free | `--min-free-mb N` | `PNEUMATIC_MIN_FREE_MB` | 1024 |
| memory per worker (browser + test) | `--worker-mb N` | `PNEUMATIC_WORKER_MB` | 500 |
| longest pause before a test | `--memory-wait S` | `PNEUMATIC_MEMORY_WAIT_S` | 120 |

Measure your own per-worker figure with the watchdog (`resource_usage`, or the memory in the HTML report) and set it from that.

With `--browsers` below `--workers`, the workers beyond the browsers count as a browser
context each (150 MB, or the per-worker figure if that is lower) rather than a whole browser.

From code: `pneumatic::memory::{system_memory, plan_workers, wait_for_memory, MemoryLimits}`.

## Shared browsers

A browser costs a few hundred MB before it opens a page; a context costs about a tab's worth.
`--browsers 1 --workers 4` runs four tests at once in one browser, each in its own isolated
context (cookies, storage and cache of its own), which on a small server uses far less memory
than four browsers.

- Browsers start only when a test needs one, and a test goes to the least busy browser. A test
  keeps its browser for the whole attempt (all its pages live in one browser).
- A browser that died (crashed, killed by the system) is relaunched for the next test.
- `--recycle-after 50` replaces a browser after it has served 50 tests, and
  `--browser-max-mb 1500` replaces one whose processes have grown past 1500 MB. Tests already
  running on the old browser finish there; it closes when the last of them is done.
- The summary says how many browsers were launched, replaced and relaunched, and the report has
  a `browsers` property and a `browser_event` property per replacement.

## Flaky test history

One run can only say "passed on retry". pneumatic_test keeps a history of runs in
`.pneumatic_test/history.json` (`--history PATH` to move it, `--history none` to turn it off) and
says which tests are flaky, which are broken and which got slower:

| Label | Rule, over the last 30 runs (skipped runs left out) |
|---|---|
| `new` | fewer than 3 runs |
| `broken` | the last 3 runs all failed |
| `flaky` | passed on retry at least twice, or a flake score of 10% or more |
| `stable` | otherwise |

The flake score is (runs that passed only on retry + half the pass/fail flips between runs) /
runs; a pass and a fail on the same commit count as a flip whatever the order. Flaky and broken
tests get a `history:` note on their result, a passing test that took more than twice its usual
time (and at least 2 s more) gets a `slower than usual` note, the summary lists the unstable
tests of the run, and `test-results/flaky.md` has the whole table for a CI summary.

To hunt flakes on purpose, run a suite many times into one history file and gate on it:
`pneumatic-flake-gate --history FILE [--max-rate 0]` exits 1 when any test failed or passed
only on retry in more than that share of the runs (all stored runs, not just the last 30), and
`--summary $GITHUB_STEP_SUMMARY` adds the table to a CI summary. The nightly workflow
(`.github/workflows/nightly.yml`) does this with the fixture suite, 25 runs each on Chrome and
Edge on Windows.

Each run stores, per test: time, outcome, attempts, duration, the timeout cause, the browser and
the commit (from `PNEUMATIC_COMMIT`, `GITHUB_SHA`, `BUILD_SOURCEVERSION`, `CI_COMMIT_SHA` or
`GIT_COMMIT`). No messages, so no test data. Each test keeps its last 50 runs
(`--history-keep`). Keep the file between CI runs with your CI's cache; shards writing the same
file are merged under a lock file.

## Self-healing, failure triage and redesign runs

When the UI changes, pneumatic_test can tell a changed locator from a changed app, recover from
the first and report the second. Details in
[docs/resilience-healing.md](docs/resilience-healing.md).

| Flag | What it does |
|---|---|
| `--self-heal` | a selector that stops matching is matched to the same element by its fingerprint (test id, name, label, text...) when one candidate clearly wins; the test goes on and the result lists a `drift:` line |
| `--fingerprints FILE` | fingerprints to heal from (default `.pneumatic/fingerprints.json`); passing tests without drift add to it |
| `--fail-on-drift` | a healed test still fails, so drift is fixed in the test |
| `--features FILE` | the feature inventory of the last good version (default `.pneumatic/features.json`); every heal checks it first, so a feature that is gone is never healed onto a lookalike |
| `--features-record FILE` | record the inventory of the pages the tests visit |
| `--redesign` | a baseline run on a new UI: writes `test-results/redesign/` with missing features, flow changes, moved and renamed locators, layout-bound selectors and `proposed-locators.patch` (never applied: review it, then `git apply`) |
| `--sources DIR` | where the patch and the lint look for selectors (default `tests` and `src`) |
| `--heal-auto-accept X` | heals scoring below X (default 0.9) still let the test go on, but it fails and the heal waits for a person in `.pneumatic/heal-approvals.json` (`--heal-approvals FILE`) |
| `--heal-list`, `--approve-heal ID\|all`, `--reject-heal ID\|all` | show the waiting heals, or record a decision; an approved heal is accepted from then on, a rejected one never made again |
| `--quarantine` | a test that passes only on a retry, or that the history calls flaky, is parked in `.pneumatic/quarantine.json`: it still runs and is reported (`PARK`, JUnit `skipped`, its own HTML tile) but does not fail the run |
| `--quarantine-list`, `--quarantine-add NAME`, `--release-quarantine NAME\|all`, `--quarantine-release-after N` | manage parked tests; a test is released after N clean passes (default 10) or when it fails every attempt |
| `--known-issues FILE`, `--strict-known-issues` | failures listed with a ticket and a pattern in `.pneumatic/known-issues.json` are `known_issue` (JUnit `skipped`, not failing the run) while they fail the way the entry says; a pass is `fixed`, an expired entry fails again ([docs/outcomes.md](docs/outcomes.md)) |
| `--known-issue-add NAME --known-issue-ticket KEY`, `--known-issue-remove`, `--known-issues-list` | manage known issues; the pattern defaults to the test's last failure |
| `--resume` | finish a run that died part-way: keep the results in `test-results/journal.jsonl` (written as each test finishes) and run only the rest |
| `--health-url URL`, `--breaker N` | when the application looks down (N failures in a row, default 5, and a failed health check), stop and report the rest as blocked ([docs/reliability.md](docs/reliability.md)) |
| `--retry-policy smart\|all` | smart (default): don't retry what triage calls a real bug, missing feature, changed flow, UI change or test problem |
| `--heartbeat FILE`, `--zabbix-server HOST`, `--zabbix-host NAME` | dead-man's switch: a JSON heartbeat to a file and the Zabbix trapper item `pneumatic.runner.heartbeat` |
| `--test-data FILE`, `--keep-data` | ledger of records tests create (`t.created`, `Runner::cleanup`); removed after each test, and a sweeper removes what crashed runs left |
| `--order longest\|declared` | with several workers, start the slowest tests (by history) first (default) |

Every failed or flaky test also gets a `triage:` line: UI change, flow changed, missing feature,
real bug, flaky, environment or test problem, with the next step.

## Resource watchdog and cleanup

```rust
use pneumatic::watchdog::{Watchdog, cleanup_leftovers};

let wd = Watchdog::start(driver.chrome_pid(), Duration::from_millis(250))?;
wd.begin("record search");
// ... the test ...
let usage = wd.end();      // peak MB (driver, browser tree, total), process count, CPU seconds
tab.trace_meta("resources", &usage.summary());   // shows at the top of the trace viewer
```

Memory is the resident set (working set on Windows) summed over Chromium and every process it
started, the same way Task Manager and most monitoring tools add it up. Chromium's processes
share some pages, so this overstates the true total a little.

`Driver::close` (and dropping a `Driver`) already kills the whole browser tree and deletes its
temp profile. For browsers left by runs that were killed outright (a CI job cancelled on
timeout, a crashed runner), `cleanup_leftovers(false)` kills browsers whose profile folder is
named `pneumatic-<pid>-...` when that runner pid no longer exists, and removes their profile
folders. It never touches a Chrome it did not start, or one whose runner is still alive.
`cleanup_leftovers(true)` only lists them. pneumatic-mcp runs it once at start-up
(`--no-startup-cleanup` turns that off) and has `resource_usage` and `cleanup_browsers` tools.

## Test reports

```rust
use pneumatic::report::{TestResult, TestRun};

let mut run = TestRun::new("Smoke");
run.add(TestResult::passed("login", 1.2).with_usage(usage));
run.add(TestResult::failed("search", 3.4, &format!("{err:#}"))
    .with_trace("traces/search/index.html"));
run.write_junit("results/junit.xml")?;
run.write_html("results/report.html")?;
```

The JUnit file has the counts, `<failure>`/`<error>`/`<skipped>`, and in `<system-out>` the
trace path and the test's resource usage. Messages pass through the sensitive-data masker, so
an SSN or card number in an assertion shows masked. The HTML page lists failures first with links to
the traces (keep the trace folders next to the report so the links work after publishing).

In Azure DevOps:

```yaml
- script: cargo run --release --example test_flow -- --trace retain-on-failure --watchdog --junit results/junit.xml --html results/report.html --out results
  displayName: UI tests
- task: PublishTestResults@2
  condition: succeededOrFailed()
  inputs:
    testResultsFormat: JUnit
    testResultsFiles: results/junit.xml
    testRunTitle: UI tests
- task: PublishPipelineArtifact@1
  condition: succeededOrFailed()
  inputs:
    targetPath: results
    artifact: ui-test-results
```

For validated systems, `TestResult::with_requirements(&["REQ-12"])` (the runner's
`Test::covers`) links a test to requirements, shown in both reports and as JUnit properties, and
`pneumatic-evidence` (feature `evidence`) builds a traceability matrix, hash-chained evidence
packages with signed approvals, and publishes to Azure DevOps Test Plans, Xray or TestRail
(feature `publish`): see [docs/validation-evidence.md](docs/validation-evidence.md).

## Security findings (passive)

`tab.security_scan()` looks only at what the browser already received while the test ran. It
sends no extra requests, changes nothing and tries no attacks. It reports, with severity:

- Response headers: Content-Security-Policy (missing, `unsafe-inline`, `unsafe-eval`),
  Strict-Transport-Security (missing or short), X-Frame-Options / `frame-ancestors`,
  X-Content-Type-Options, Referrer-Policy, Permissions-Policy, `Cache-Control: no-store` on
  authenticated pages, version-revealing headers (`Server`, `X-Powered-By`, `X-AspNet-Version`),
  permissive CORS
- Cookies: missing `Secure`, `HttpOnly`, `SameSite`
- Transport: plain HTTP, mixed content, old TLS versions, certificates near expiry
- Leaks: passwords, tokens, JWTs or SSN-shaped values in URLs or the console (redacted in the
  report), .NET stack traces (`DetailedErrors` left on), token-like keys in local storage
- Forms: password fields without `autocomplete="off"` / `new-password`, password forms over
  HTTP or GET, `target=_blank` links without `noopener`
- Console errors and CSP violations

`report.to_markdown()` gives a table for the test run's artifacts; `report.assert_below(Severity::High)`
fails a test. This supports a pen test; it does not replace one.

`pneumatic::thirdparty::scan(&tab)` (the `scripts` scan) lists the external origins scripts
and stylesheets come from, flags those without Subresource Integrity (`sri-missing`, medium for
scripts, low for stylesheets), and finds old JavaScript libraries by the version they report at
run time or by their file name or CDN path, like retire.js: jQuery before 3.5.0, jQuery UI,
Bootstrap 3 and 4 before their fixes, AngularJS, Lodash, Underscore, Moment, Handlebars,
DOMPurify and Knockout with known advisories (`vulnerable-library`, medium), and end-of-life
versions (`eol-library`, low). A pen tester will also try
injection, access control, session handling and the server itself, none of which this does.

The same checks run on suites written for other tools: `pneumatic-watch --cdp http://127.0.0.1:9222`
attaches to the browser a Playwright, Selenium, Cypress or Puppeteer suite launched and scans
every page it visits, and `pneumatic-watch --har session.har` scans a recorded HAR file. See
[docs/other-automation.md](docs/other-automation.md).

## Data protection checks (passive)

These read only what the test already loaded. Values that look like personal data are always masked in
reports: a hit says where it was and shows something like `***-**-6789`, never the full value.
All tests and examples use the local fixture app with synthetic data.

### Sensitive data scan

`pneumatic::sensitive::scan(&tab, &SensitiveOptions::default())` looks for SSNs, dates
of birth (only next to words like DOB or birth), phone numbers, emails and card numbers (Luhn
checked) in visible text, hidden inputs, element attributes, localStorage and sessionStorage,
cookies, URLs, console messages and recorded XHR/fetch responses. Severity depends on where it
was found: on screen is expected (info), in a hidden field or attribute is medium, in storage,
cookies, URLs or the console is high, and in an API response it is low when the page also
shows it and higher when it does not.

The defaults are generic (`ssn`, `dob`, `phone`, `phone_intl`, `email`, `card`, `iban`). Turn
some off, add optional built-ins (`mrn` for record numbers, or the `healthcare` preset) or add
your own formats in a JSON file (Rust regex syntax, no look-around):

```json
{ "enable": ["healthcare"], "disable": ["phone_intl"],
  "patterns": [{ "name": "acct", "regex": "\\bACCT\\d{8}\\b", "severity": "high" }] }
```

A plain list of patterns also works:

```json
[{ "name": "acct", "regex": "\\bACCT\\d{8}\\b" },
 { "name": "visit", "regex": "\\bV\\d{9}\\b", "context": "visit|encounter", "severity": "medium" }]
```

`SensitiveOptions::from_file(path)`, `pneumatic-mcp --patterns file.json` or `--patterns` in the
runner. Custom formats are masked everywhere, traces included.

### Over-sharing APIs

`pneumatic::overshare::check(&tab, 50)` flattens every JSON response the page fetched and
checks each field against the page text. Fields that come back but are never shown are listed,
with sensitive ones (SSN, DOB, tokens, passwords) as high or medium findings. Values are masked.
Limitation: Blazor Server sends most UI data over a SignalR websocket, not XHR/fetch, so this
check sees only the ordinary API calls (Blazor WebAssembly apps and REST endpoints are covered).

### Page inventory and diffs

`pneumatic::inventory::capture(&tab)` lists headings, form fields (label, kind, value,
disabled, required; passwords become `(set)`), label/value pairs (`<dl>`, "Label: value" text,
label next to a value), tables (first 50 rows), buttons and the link count, as JSON.

- `inv.mask(Scanner::default_ref())` then `inv.save(path)` keeps a baseline (masked).
- `inventory::diff(&baseline, &current, &["Visit date".into()])` lists changed, added and
  removed values, headings, buttons and table shapes; ignore labels that change every run.
- `inventory::compare_expected(&inv, &expected)` checks label -> value pairs, for example a
  SQL row from `expected_from_row`. Labels match loosely (case, spacing, "Customer name"
  contains "name"); values ignore case and spacing, and `1984-03-12` matches `3/12/1984`.

### Leaky errors

`pneumatic::leaks::scan(&tab, 50)` looks through headers, response bodies, scripts and the
console for stack traces (.NET, Java, Python, Node), SQL errors, connection strings, ASP.NET
error pages, the Blazor "An unhandled error has occurred" banner, internal file paths and
private IPs, version and debug headers, and source maps (`//# sourceMappingURL=` or a
`SourceMap` header). Snippets are masked.

### Personal data left behind

`pneumatic::persistence::scan(&tab, Scanner::default_ref())` (scan kind `persistence`) looks
for personal data the browser keeps after the page is gone: in the page URL and history (query
strings end up in history, logs and analytics), in the `Referer` sent to other sites, in
IndexedDB (localStorage, sessionStorage and cookies are already in the sensitive scan), and in
responses with personal data that a browser or proxy may cache (no `Cache-Control: no-store`).
Values are masked. Whether a page comes back from the cache after logout is part of
`session::logout_check` (the back-button step).

## Session checks (active, test environments only)

These act on the app, so they are off unless you turn them on: `allow_active: true` in the
library, or `pneumatic-mcp --allow-active-checks`. Run them only on a test environment with a test
account. They do not fuzz or attack anything; they sign out and replay the session the browser
already had.

- `session::logout_check`: confirms you are signed in, signs out (click or URL), then checks
  that the back button does not show the signed-in page, that opening the protected URL asks for
  sign-in, and that the cookies and storage saved before logout do not work in a fresh context
  (the server really ended the session). Also notes a signed-in page without
  `Cache-Control: no-store`.
- `session::idle_check` (auto-logoff): stays idle up to the app's configured timeout plus a
  grace period without sending any input, watching for the page to sign itself out, then
  reloads to see whether the server ended the session. It reports when the page logged off
  ("logged off after 15m 2s, limit 15m"), flags a session that still works after the limit
  (`session-idle-timeout`) and a page that keeps showing data after the server ended the
  session (`session-idle-client`). It takes as long as the timeout, so give it its own test.
  With `fake_clock: true` (pneumatic-mcp `fake_clock`) it moves the page's
  [fake clock](#slow-networks-and-a-fake-clock) on instead: the page's own idle sign-out is
  checked in about a second, and the server's timeout is reported as not checked
  (`session-idle-page` if the page never signed out).

The fixture has `/logout` (ends the session on the server) and `/logout-broken` (only clears
the cookie) so you can see both results.

## Access-control checks (active, test environments only)

Hiding a menu item is not access control: the server has to refuse the request. This check
takes the pages and GET API calls your test already opened as a privileged user and opens them
again, then compares the answers:

1. as the same user in a fresh context (the baseline),
2. with no session at all,
3. as each lower-privilege test account you give it (a [saved login state](#saved-login-state)).

A 401, 403 or 404, a redirect, landing on another page (the sign-in page), your "access
denied" selector, or content that looks nothing like the baseline counts as refused. Content
that matches the baseline counts as allowed. Rules say who may open what:

```rust
use pneumatic::access::{self, AccessCheck, AccessRule, AccessSpec, Identity};

// signed in as an admin test account, after the test opened the admin screens
let report = access::check(&driver, &tab, &AccessCheck {
    allow_active: true,
    identities: vec![Identity::from_file("clerk", "auth/clerk.json".as_ref())?],
    spec: AccessSpec {
        rules: vec![AccessRule { url: "**/admin{,/**}".into(), allow: vec!["admin".into()] }],
        public: vec!["**/login".into()],
        denied_selector: Some("text=Access denied".into()),
        ..Default::default()
    },
}).await?;
println!("{}", report.to_markdown());        // URL x account matrix, then findings
report.report.assert_below(Severity::High)?;
```

| Finding | Severity | Meaning |
|---|---|---|
| `access-anonymous` | high | content came back with no session at all |
| `access-role` | high | an account got content the rules reserve for other roles |
| `access-anonymous-partial`, `access-role-partial` | medium | part of the content came back; look at it |
| `access-server-error` | low | a 5xx instead of a clean 401/403 |
| `access-review` | info | no rule covers it and the account sees the same as the admin; add a rule either way |
| `access-allowed-refused` | info | the rules allow it but the account was refused |

Without a rule, the no-session user must be refused everything that is not `public`; other
accounts are only listed for review. The spec also loads from JSON
(`AccessSpec::from_file`): `rules`, `public`, `skip`, `pages` and `apis` (URLs to add),
`denied_selector`, `max_urls` (30), `same_above` (0.8), `different_below` (0.3), `settle_ms`.

What it sends, and what it does not:

- Only `GET`, only to the origin of the page under test, at most `max_urls` URLs per account,
  one account at a time in its own context.
- Never URLs that look like actions: by default anything matching logout, sign-out, delete,
  remove, purge, reset, revoke, unlock, approve or cancel (`skip` replaces that list). A `GET`
  that changes data is a bug of its own, but this check will not trigger it on purpose.
- Cookie sessions are replayed (Blazor Server, ASP.NET cookie auth). An API that needs an
  `Authorization` header works only if you give each account its header
  (`Identity::header`); otherwise the baseline is refused and the URL is listed as not compared.
- Blazor Server sends most data over its SignalR circuit, so the pages are judged by what they
  render (opened in a real tab), not by the circuit's messages.
- Reports show masked URLs, statuses and how alike the content was, never the content.

In pneumatic-mcp it is `access_control_check` (with `--allow-active-checks`): save each account's
login with `browser_storage_state_save`, sign in as the privileged user, open the screens, then
call it with `accounts: ["clerk"]` and `rules`. The fixture app has two endpoints done right
(`/admin`, `/api/admin/users`) and two broken on purpose (`/api/admin/audit` skips the role
check, `/api/export` skips the session check); `tests/access_checks.rs` runs the check
against them.

## Compliance checks: audit log and permissions grid

Two checks aimed at what auditors ask for: proof that every view or print of patient data is
logged, and a grid of who can reach what.

### Audit log: was the right row written?

HIPAA requires an audit trail of access to patient data (45 CFR 164.312(b)), and it breaks
without anyone noticing: a refactor skips the audit call, the row names the service account
instead of the signed-in user, or it records the patient that was open before. `auditlog`
reads the audit table after each action and checks the row's user, patient, action and time.
Describe the table once (feature `mssql`; the query must be one `SELECT` and limit rows with
`@P1`, the start of the window):

```json
{
  "connection": "PNEUMATIC_MSSQL",
  "query": "SELECT UserName AS [user], PatientId AS patient, Action AS action, EventUtc AS at FROM dbo.AccessAudit WHERE EventUtc >= @P1",
  "clock": "utc", "wait": "5s", "skew": "2s",
  "actions": { "view": "PatientViewed", "print": "PatientPrinted" }
}
```

```rust
use pneumatic::auditlog::{AuditExpect, AuditLog, AuditSpec};

let mut audit = AuditLog::connect(AuditSpec::load("audit.json".as_ref())?).await?;
let mark = audit.mark().await?;                 // the database's clock, before the action
tab.click("text=REC-0042").await?;              // open the chart
let r = audit.expect(&mark, &AuditExpect::new("view", "nurse.example", "REC-0042")).await;
pneumatic::auditlog::report(vec![r]).assert_passed()?;

// printing must write exactly one row, at the right workstation
let e = AuditExpect::new("print", "nurse.example", "REC-0042").count(1).field("workstation", "WS-ICU-01");
let r = audit.around(&e, || tab.click("#print")).await?;
```

- The window runs from the mark to the moment the row is read, both on the **database's**
  clock, so the test machine's clock does not matter. `clock: "server"` is for columns written
  with `GETDATE()`/`SYSDATETIME()`; `datetimeoffset` values are compared in UTC. `skew` (2 s)
  allows for an app server whose clock is off from the database's.
- Audit writes are often queued, so the check polls for up to `wait` (5 s).
- A row matches when action (after the `actions` mapping), user, patient, any `fields` and the
  time all match (trimmed, case ignored). `count(1)` also catches duplicate rows; `count(0)`
  checks that an action is *not* recorded as this one.
- When nothing matches, the report says what the nearest row got wrong: `user is svc_app,
  expected nurse.example`, `patient is a different one, expected •••042`, `action is
  PatientViewed, expected PatientPrinted`, `at is 4h59m in the future` (with a hint about
  `clock`). Patient identifiers read from the database are never shown, and the expected one
  is masked to its last three characters.
- Results are `dbcheck::CheckResult`s, so `report(...)` gives the same Markdown, JSON, JUnit
  and HTML output as the [database checks](#stored-procedures-data-freshness-and-comparisons).

In pneumatic-mcp: `audit_log_mark` before the action, then `audit_log_check` with the mark, `action`,
`user` and `patient` (both take the spec inline or a `path`). `examples/audit_log.json` is a
starting spec; `tests/audit_log.rs` runs the check against a real SQL Server.

### Permissions grid (active, test environments only)

The [access-control check](#access-control-checks-active-test-environments-only) replays what one
test opened. The grid goes the other way: you list every screen, report, API call and button
once, with the roles that may reach each, and it opens every item as every role (and with no
session), then writes a grid an auditor can read: Markdown, CSV (one line per cell, for a
spreadsheet), a printable HTML page and JSON.

```json
{
  "title": "Downtime viewer 4.2",
  "denied_selector": "text=Access denied",
  "items": [
    { "name": "Patient chart", "url": "/patients/REC-0042", "allow": ["*"] },
    { "name": "Census report", "kind": "report", "url": "/reports/census", "allow": ["admin", "nurse"] },
    { "name": "Census CSV", "kind": "api", "url": "/api/reports/census.csv", "allow": ["admin", "nurse"] },
    { "name": "Print chart", "kind": "button", "url": "/patients/REC-0042",
      "selector": "role=button[name=\"Print\"]", "allow": ["admin", "nurse"] },
    { "name": "User admin", "url": "/admin", "allow": ["admin"] }
  ]
}
```

```rust
use pneumatic::permgrid::{self, GridCheck, GridSpec};

let grid = permgrid::run(&driver, "https://app.example.test/", &GridCheck {
    allow_active: true,
    spec: GridSpec::load("grid.json".as_ref())?,
    roles: vec![
        Identity::from_file("admin", "auth/admin.json".as_ref())?,
        Identity::from_file("nurse", "auth/nurse.json".as_ref())?,
        Identity::from_file("clerk", "auth/clerk.json".as_ref())?,
    ],
}).await?;
grid.write_all("results".as_ref(), "permissions")?;   // .md, .csv, .html, .json
grid.assert_passed()?;
```

| Item | Kind | admin | nurse | clerk | anonymous |
|---|---|---|---|---|---|
| Census report | report | allowed | allowed | denied (403) | denied (sent to /login) |
| Print chart | button | shown | shown | disabled | hidden (page denied: sent to /login) |
| User admin | screen | allowed | **ALLOWED** (expected deny) | denied (403) | denied (sent to /login) |

- Screens and reports open in a tab; `api` items (and any item with `"fetch": true`, for
  downloads) are fetched from a page of the app. Refused means a 401/403/404, a redirect,
  landing on another page or `denied_selector` showing. A page that opens is compared with the
  same item as a role that may see it (`reference`, by default the first role): about the same
  content is allowed, very different content (an "access denied" page on the same URL, as
  Blazor's `<NotAuthorized>` renders) is denied, in between is "partly".
- Buttons are looked for, never clicked: shown (visible and enabled), disabled or hidden. A
  hidden button is not access control by itself; the server must also refuse the action, which
  `access_control_check` and `csrf_check` test.
- `allow` takes role names, `*` (every signed-in role) and `anonymous`. Items without `allow`
  are shown and not judged. `anonymous: false` drops the no-session column.
- Only page loads and `GET` fetches, only on the app's origin, never URLs that look like logout
  or delete actions (`skip`, same defaults as the access check). Reports show masked URLs,
  statuses and how alike pages were, never their content. CSV cells that start with `=`, `+`,
  `-` or `@` are defused for spreadsheets.

| Finding | Severity | Meaning |
|---|---|---|
| `permgrid-allowed` | high | a role (or no session) reached an item the rules reserve for others |
| `permgrid-partial` | medium | a denied role got part of the content |
| `permgrid-button-shown` | medium | a button is offered to a role the rules do not allow |
| `permgrid-server-error` | low | a 5xx instead of the page or a clean refusal |
| `permgrid-refused` | info | a role was refused items the rules allow it |
| `permgrid-no-rule` | info | items without an allow list |

From the command line, `cargo run --example permissions_grid -- --spec grid.json --app URL
--role admin=auth/admin.json --role nurse=auth/nurse.json --allow-active` writes the four files
to `results/permissions/` and exits 1 when a cell is against the rules; `--fixture` runs
`examples/permissions_grid.json` against the fixture app, whose `/chart` page and `/reports/`
pages have holes on purpose. In pneumatic-mcp it is `permissions_grid` (with
`--allow-active-checks`): `roles` names saved login states, and the files go to the output
folder.

## More active checks: IDOR, CSRF, SignalR, DOM XSS, redirects, lockout

Same rules as the checks above: each one refuses to run unless `allow_active: true` (or
`pneumatic-mcp --allow-active-checks`), and each is meant for a test environment with test accounts
and synthetic data. They work from the traffic your test already produced, so run the screens
first and call the check afterwards on the same tab. Every report has a `to_markdown()` table, a
`report: SecurityReport` with the findings (masked), and supports a pen test; it does not replace
one. `examples/active_checks.rs` runs all of them against fixture pages that are broken on purpose
next to pages done right, and fails if a check misses a hole or flags a safe page.

### IDOR: change the IDs

For patient records this is the check that matters most. `idor::check` finds IDs in the URLs
and GET API calls the test opened: numeric path segments, prefixed IDs like `REC-0042`, GUIDs,
and query values under ID-like names. It then asks again with the ID changed, as the same signed-in
user, in a fresh context:

```rust
use pneumatic::idor::{self, IdorCheck, IdorSpec, Swap};

// signed in as a test account that owns REC-0042 and must not see REC-0044
let r = idor::check(&driver, &tab, &IdorCheck {
    allow_active: true,
    spec: IdorSpec {
        swaps: vec![Swap { from: "REC-0042".into(), to: "REC-0044".into() }],
        ..Default::default()
    },
}).await?;
r.report.assert_below(Severity::High)?;
```

`swaps` name IDs the account must not reach: content coming back is `idor-swap` (high). Without
swaps it also tries the neighbours (`REC-0041`, `REC-0043`, same prefix and padding); a neighbour
that opens is listed for review (`idor-review`, info) because it may legitimately belong to the
same user. Set `neighbors_forbidden: true` when the test account owns only one record, and a
neighbour that opens becomes `idor-neighbor` (high). A 5xx instead of a clean 403/404 is
`idor-server-error` (low). Only GET, only the page's origin, at most `max_urls` (20) URLs and
`max_probes` (60) requests; URLs that look like actions (delete, logout, approve...) are skipped.

### CSRF: replay the writes without the token

The browser now records the POST, PUT and PATCH requests the page sends (method, headers without
cookies or `Authorization`, and the body, in memory only, never in a trace or report).
`csrf::check` sends each one again from a blank page on the app's origin, four ways:

| Request | What it shows |
|---|---|
| as recorded | the baseline: it must still work, or the row is skipped |
| attack: no antiforgery token, foreign `Origin` and `Referer`, only headers a form could send | what another site could actually do |
| no token, same origin | is the token checked at all? |
| token kept, foreign `Origin` | is `Origin` checked? |

An attack the server accepts is `csrf`: high, or medium when every session cookie is
`SameSite=Lax`/`Strict` (the browser would not send it from another site, but one sibling
subdomain or an old browser is enough). `csrf-token-not-checked` (low) and
`csrf-origin-not-checked` (info) explain why. Tokens are found by name
(`__RequestVerificationToken`, `_csrf`, `X-CSRF-Token`... and your `token_names`) in form,
multipart and JSON bodies and in headers. The foreign origin is `https://pneumatic-csrf.invalid`.
Each write is sent again up to four times, so run it on records the test created. Blazor
Server form events travel over the circuit, not as HTTP writes: this covers static SSR forms,
MVC and Razor Pages posts, and APIs.

### SignalR hubs (Blazor Server and others)

`signalr::check` looks at the hubs the page connected to (the circuit at `/_blazor`, and your own
hubs like `/hubs/notify`) and the method calls it sent over them:

- **Cross-origin handshake:** connects from another origin of the same site (`pneumatic-origin.<host>`,
  or the next port on an IP address), which still sends the session cookie. A hub that accepts is
  `signalr-cross-origin` (medium: cross-site WebSocket hijacking). A negotiate endpoint whose
  CORS answer is readable with credentials from that origin is `signalr-cors` (high).
- **Lower-privilege calls:** the calls the test made (outside `_blazor`, whose messages are
  internal) are sent again with no session and as each account you give it. A call the rules
  reserve for other roles that completes is `signalr-method-access` (high); calls with no rule
  that complete are listed as `signalr-method-review` (info). Methods with write-like names
  (save, delete, update...) are skipped unless you list the calls yourself.

```rust
use pneumatic::signalr::{self, HubRule, SignalrCheck, SignalrSpec};

let r = signalr::check(&driver, &tab, &SignalrCheck {
    allow_active: true,
    spec: SignalrSpec {
        rules: vec![HubRule { method: "**/AdminStats".into(), allow: vec!["admin".into()] }],
        ..Default::default()
    },
    identities: vec![Identity::from_file("clerk", "auth/clerk.json".as_ref())?],
}).await?;
```

**Circuit after logout:** `signalr::circuit_after_logout` signs out in a second tab, checks that
a fresh load asks for sign-in, then navigates inside the first tab's open circuit
(`Blazor.navigateTo`). If the circuit still renders the protected page, that is
`blazor-circuit-after-logout` (medium): the circuit kept the authentication state it had when it
connected. The fix is `RevalidatingServerAuthenticationStateProvider` with a short interval, or
ending the user's circuits on sign-out.

The checks open their own blank pages on the app's origin. Chrome's Local Network Access treats
those as public pages, so the checks grant their origin the `loopback-network` and
`local-network` permissions; otherwise WebSockets to a test server on `localhost` or a private
address would close with 1006.

### DOM XSS: follow a marker to the sinks

`domxss::check` installs hooks before the page's own scripts on every document: `innerHTML`,
`outerHTML`, `insertAdjacentHTML`, `document.write`, `srcdoc`, script `src`/`text`,
`createContextualFragment`, `DOMParser`, `eval`, `Function`, string timers, `on*` and
`javascript:` attributes, and navigations. It then sends a unique marker
(`pneumatic1a2b3c4d"'><pneumatic-x-...>`) through each query parameter, an added parameter, the URL
fragment and each visible text field (filled; `press_enter: true` also submits), and reports where
it landed:

| Finding | Severity | Meaning |
|---|---|---|
| `xss-html-injection` | high | the marker became a real element in the page |
| `dom-xss-code-sink` | high | the marker reached `eval`, `Function`, a string timer or a script |
| `dom-xss-html-sink` | medium | the marker reached an HTML sink but was not parsed into an element |
| `dom-navigation-sink` | low | the marker decided where the page navigates |

Findings name the source (`query parameter q`, `field #name`, `URL fragment`) and the sink with a
short stack, with the marker replaced by `MARKER`.

### Open redirects, login lockout

- `redirect::check` finds `returnUrl`-style parameters (`ReturnUrl`, `redirect_uri`, `next`,
  `continue`..., or any value that is a path or URL) in the URLs the test opened and in `urls`, and
  tries `https://pneumatic-redirect.invalid/`, `//pneumatic-redirect.invalid`, a backslash form and one with a
  tab. Reaching that host is `open-redirect` (medium). It sends nothing there: `.invalid` never
  resolves.
- `lockout::check` (`LockoutCheck::new(login_url, username)`) types wrong passwords for one test
  account up to `attempts` (10) times and watches for a 429/423, `Retry-After`, a CAPTCHA, a
  "locked" message or your `locked_marker`, or answers getting much slower.
  `login-no-throttling` (medium) when none came; `login-throttled` (info) says after how many.
  The account may be locked afterwards: unlock it before the next run.

### In pneumatic-mcp

`idor_check`, `csrf_check`, `open_redirect_check`, `signalr_check`, `blazor_circuit_logout_check`,
`dom_xss_check` and `login_lockout_check` need `--allow-active-checks`; their arguments follow the
spec fields above (`accounts` names saved login states, as in `access_control_check`).

## Proxy mode: OWASP ZAP and Burp

Signed-in test runs make good input for an active scanner: every page, API call and hub
connection the tests reach goes through the proxy, with real sessions. Point the browser at the
proxy:

```rust
let driver = Driver::launch(LaunchOptions {
    proxy: Some("http://127.0.0.1:8080".into()),   // or set PNEUMATIC_PROXY
    proxy_bypass: vec!["*.internal.test".into()],  // hosts that skip the proxy
    ignore_https_errors: true,                      // or trust the proxy's CA certificate
    ..Default::default()
}).await?;
```

The same is `--proxy URL` for `pneumatic_test` and `pneumatic-mcp`, and the `PNEUMATIC_PROXY` environment
variable for both. `http`, `https`, `socks4` and `socks5` proxies work; a user name or password
in the address is refused (Chrome would not use it, and it would end up in logs). Loopback
addresses go through the proxy too (`<-loopback>`), so a test app on `localhost` is captured.
For HTTPS, either install ZAP's or Burp's root certificate where the browser trusts it or use
`--ignore-https-errors` on a test environment.

Then, in ZAP: run the tests, check the site tree, and start the active scan on the test
environment with the same test accounts. The checks above cover what a crawler cannot see
(Blazor circuits, role differences, IDs owned by other accounts); ZAP covers injection and the
server.

## SARIF output

Findings from scans and checks can be written as SARIF 2.1.0 for GitHub code scanning,
DefectDojo or any SARIF viewer, next to the JUnit and HTML reports:

- `pneumatic_test --sarif results/security.sarif` writes the findings of the passive scans
  (`--scans`) and of every check a test records with `t.record_findings("idor", &report.report)`.
  Check findings at or above `--fail-on` fail the test.
- In code: `let mut s = Sarif::new(); s.add_report("csrf", &r.report); s.write(path)?`, or
  `report.to_sarif("security")`.
- In pneumatic-mcp: `security_sarif_export` writes everything the scans and checks of the session
  found to `<output-dir>/security.sarif` (`clear: true` starts over; `file_location` and
  `category` as below).

Rules are named `<check>/<finding id>` (`idor/idor-swap`). High becomes `error`, medium
`warning`, low and info `note`, with a `security-severity` score (8.0, 5.5, 3.0, 0) so GitHub
sorts them (it reads 7.0-8.9 as high, 4.0-6.9 medium, 0.1-3.9 low, 0 as none). Each result has
a fingerprint built from the rule, the URL without its query and the title (`pneumaticFinding/v1`,
also given as GitHub's `primaryLocationLineHash`), so the same finding keeps its identity
between runs. URLs and text are masked as in the other reports. Each rule has `help.markdown`,
and each result carries the page URL in `logicalLocations` and `properties.url`.

**Where results point, and GitHub code scanning.** The findings are about a running page, not a
line of code, so by default a result's location is the page's URL. DefectDojo and SARIF viewers
show that as is. GitHub code scanning does not: it only shows results located in a file of the
repository, and `upload-sarif` rejects a file whose locations are `https:` URIs (absolute URIs
must use the same scheme as the checkout, `file:`). For GitHub, give a repository file:

- `--sarif-file-location test` points each finding at the test that found it (its source file,
  at the line of its `fn` when the runner can read the file, else line 1).
- `--sarif-file-location src/Program.cs` (or `src/Program.cs:12`) points every finding at one
  file, such as the app's startup or route file. Paths are relative to the repository root.
- In code: `sarif.set_file_location(Some(FileLocation::parse("src/Program.cs")?))`, or
  `sarif.add_at(check, &finding, Some(FileLocation::new(file, line)))` per finding.

The page URL then appears in the alert's message (`Page: https://...`). The fingerprint stays
the same whichever file is used, so findings on different pages stay separate alerts.
`--sarif-category NAME` (`set_category`) sets `automationDetails.id`, so several analyses of
one commit (staging and test, say) don't replace each other. GitHub accepts at most 25,000
results per run; past that the lowest severities are left out with a note.

Uploading your own app's findings from GitHub Actions:

```yaml
jobs:
  browser-tests:
    runs-on: ubuntu-latest
    permissions:
      contents: read
      security-events: write   # for upload-sarif
    steps:
      - uses: actions/checkout@v4
      # ... start the app in a test environment, then:
      - run: >
          cargo test --test browser -- --scans security
          --sarif results/security.sarif --sarif-file-location test
      - uses: github/codeql-action/upload-sarif@v4
        if: always()   # upload when tests fail too
        with:
          sarif_file: results/security.sarif
          category: pneumatic-staging
```

Private repositories need GitHub Code Security (Advanced Security) for code scanning, and pull
requests from forks get a token that can't upload. This repository's CI writes the fixture app's
findings to `test-results/rust/security.sarif` on every e2e run. The fixture app is insecure on
purpose, so uploading them would fill the Security tab with expected alerts: the upload step
(Ubuntu and Chrome only) runs only on a manual run with `upload_fixture_sarif` checked, or when
the repository variable `PNEUMATIC_UPLOAD_FIXTURE_SARIF` is `true`, and never for forks.

## Data checks: formats, sorting, layout and PDFs

These read the page the test already loaded. They report each problem with its row and cell,
and mask anything that looks like personal data.

### Format consistency

A **format** difference and a **value** difference are different bugs, and the checks keep them
apart:

- `12.7` where the column shows two decimals is a **format** problem: it should read `12.70`.
  Same number, written inconsistently.
- `12.07` where you expected `12.7` is a **value** problem: a different number, not a
  formatting slip. A format rule cannot catch it; comparing with the expected value (from SQL,
  a baseline or the PDF) can, and `compare_values` says which of the two each difference is.

Rules are short specs:

| Spec | Accepts | Flags, for example |
|---|---|---|
| `date:MM/DD/YYYY` | `03/07/2025` | `03-07-2025` (dash), `3/7/2025` (no leading zero), `02/30/2025` (no such day) |
| `decimal:2` | `12.70`, `-3.00`, `1,234.50` | `12.7`, `12`, `0012.70` |
| `integer` | `42` | `042`, `4.0` |
| `currency:$:2` | `$1,234.50`, `-$3.00` | `$1234.5`, `$0640.00`, `1,234.50` |
| `percent:1` | `12.5%` | `12.50%`, `12.5` |
| `phone` or `phone:(###) ###-####` | `(555) 010-0199` | `555-010-0199` |
| `mask:AA-####` | `AB-1234` (`#` digit, `A` letter, `*` either) | `AB1234` |
| `regex:^[A-Z]{3}$` | what the regex matches | everything else |
| `text` | anything | whitespace problems only |

Every rule also flags leading or trailing spaces, non-breaking and zero-width spaces, tabs and
doubled spaces, and lists values whose shape differs from the rest of the column.

```rust
let rep = tab.check_format("#orders", Some("Amount"), &FormatRule::parse("currency:$:2")?).await?;
// row 2 "$12.7": has 1 decimal place, expected 2 (12.70)
expect_column(&tab, "#orders", "Amount").to_match_format("currency:$:2").await?;
expect_column(&tab, "#orders", "Amount").to_have_values(&["$412.50", "$12.70"], true).await?;
```

Columns are found by header text or index in `<table>`s, ARIA grids and role-based grids. A
rules file checks many columns and labels at once (`format::check_rules`, scan kind `formats`,
MCP `format_rules_check`):

```json
{ "rules": [
  { "table": "#orders", "column": "Date", "format": "date:MM/DD/YYYY", "sorted": "desc date:MM/DD/YYYY" },
  { "table": "#orders", "column": "Amount", "format": "currency:$:2" },
  { "label": "Statement date", "format": "date:MM/DD/YYYY" }
] }
```

Table cells are read with their visible text, and the HTML indentation around a cell's text is
trimmed, so a plain trailing space inside a `<td>` is not reported (a non-breaking space is).
Input fields keep their exact value, spaces included.

### Sorting

`tab.check_sorted("#orders", Some("Date"), &SortSpec::parse("desc date:MM/DD/YYYY")?)`,
`expect_column(&tab, "#orders", "Date").to_be_sorted(...)`. Specs: `asc` or `desc`, then optionally `natural` (`ORD-9`
before `ORD-10`), `numeric`, `date:FORMAT`, `text` (case-insensitive by default,
`case-sensitive`), `nulls-first` / `nulls-last`. The report names the first out-of-order rows
(`row 5 "02/20/2026" comes after row 4 "02/03/2026"`), values that could not be read as the
sort type, and empty cells in the wrong place.

### Layout

`layout::check(&tab, &rules)` (scan kind `layout`, MCP `layout_check`) checks where things are, from the element boxes the browser reports:

```json
[ { "check": "visible", "target": "#export" },
  { "check": "inside", "target": "#export", "container": ".toolbar" },
  { "check": "in_viewport", "target": ".toolbar" },
  { "check": "position", "target": "#orders", "relation": "below", "other": "#summary" },
  { "check": "no_overlap", "targets": [".badge", "#summary"] },
  { "check": "not_clipped", "target": "#orders td" } ]
```

`position` relations: `above`, `below`, `left_of`, `right_of`, `aligned_left`, `aligned_top`,
`aligned_right`, `aligned_bottom`.
`not_clipped` flags text cut off with an ellipsis and elements cut off by a scrolling or
`overflow: hidden` ancestor. Overlap ignores an element that sits wholly inside the other.

### PDFs

Text-based PDFs are read in pure Rust (`lopdf`, feature `pdf`, on by default): text with
positions, `Label: value` pairs, simple tables and the document properties. **Scanned PDFs
(pictures of text) need OCR, which this does not do**; they are reported as having no text.
Some unusual font encodings are not decoded, and those pages say so in `warnings`.

Getting the PDF:

- `tab.pdf_from_link("#pdf-link")` or `tab.fetch_bytes(url)`: fetched with the page's cookies.
- `driver.download(Some(&ctx), dir, timeout, || tab.click("#export"))`: waits for a real
  download, with a timeout, and returns the saved path.

Checking it:

```rust
use pneumatic::{expect_pdf, pdf};
let doc = tab.pdf_from_link("#pdf-link").await?;    // or pdf::read(&std::fs::read("statement.pdf")?)?
expect_pdf(&doc).to_contain_text("Order statement")?;
expect_pdf(&doc).to_match_page(&tab, &Default::default()).await?; // labels, values and table rows vs the page
let o = pdf::CompareOptions { numbers_by_value: true, ignore: vec!["Printed".into()], ..Default::default() };
expect_pdf(&doc).to_match_page(&tab, &o).await?;
```

`pdf::scan(&doc, &scanner, name, Some(&rules))` reports personal data, leaky properties and
format-rule problems in the PDF.

The page comparison lists each difference with its kind: `value` (`$12.07` vs `$12.70`),
`format` (`$412.5` vs `$412.50`, same number), `missing-in-pdf`, `missing-on-page` and
`row-count`. `numbers_by_value` and `dates_by_value` ignore format-only differences. The scan
reports personal data printed in the PDF (masked, for review: a statement may show it on
purpose) and properties that leak (an author's user name, an internal path in Creator or
Producer). Without a page: `pdf::compare_with_page` against a captured inventory; MCP:
`pdf_check` (from a link, a click or a path).

## Patient-safety checks

Four checks for screens and printouts that show one patient at a time (`pneumatic::patient`;
full guide in [docs/patient-safety.md](docs/patient-safety.md)). They use synthetic test
patients: a name, an MRN and a few markers, values only that patient has in the test data.

- **Wrong patient** (`patient::switch`): switch between patients one at a time and rapidly,
  record every state the screen goes through, and report another patient's data under this
  patient's banner, during the switch (`switch.mixed`) or after it settled
  (`switch.wrong-patient`); optionally print after each switch.
- **Every printed page** (`patient::print`): print in print mode (`print_pdf`, or
  `print_via("#print")` through the application's own button), then check every page for the
  name, MRN and print time, no other patient, rows not cut across pages and headers repeated.
- **Clock changes** (`patient::times`): `edge_cases(tab, 2026)` gives the repeated and skipped
  hours of the tab's time zone, midnight, the next leap day and the year end; with the fake
  clock stopped just after each, `check` compares every shown time with the real moment and
  says how it is wrong (an hour out, the UTC date, no zone in the repeated hour, out of order).
- **Awkward names** (`patient::names`): 16 synthetic names (O'Brien, D’Angelo, Smith-Jones,
  Núñez, Nguyễn, a very long name, Arabic, Hebrew, Chinese...) through display (escaped,
  garbled, cut off, not isolated for right-to-left), sorting (locale collation, not code
  points), search (lower case, no accents, plain apostrophe) and print.

```rust
use pneumatic::patient::{Patient, switch::{self, Screen, SwitchBy, SwitchOptions}};
let patients = vec![
    Patient::new("Example, Alice", "MRN-1001").markers(&["Warfarin"]),
    Patient::new("Sample, Bruno", "MRN-1002").markers(&["Insulin glargine"]),
];
let o = SwitchOptions::new(
    Screen::new("#banner").region("medications", "#meds tbody"),
    SwitchBy::Click("#patients tr[data-mrn='{mrn}']".into()),
);
let report = switch::check(&tab, &patients, &o).await?;
assert!(report.ok(), "{}", report.summary(10));
```

`cargo run --example patient_safety` runs all four against the fixture's `/ward?bugs=1`
(each must find its bugs) and `/ward` (each must find nothing).

## Comparing a table with SQL Server rows

Check that a grid shows what the database holds, cell by cell. The rows come from a read-only
query (or any list of rows), and every difference is reported by row key, column and cell
location, with values masked.

```rust
use pneumatic::grid::GridCompareOptions;
use std::collections::BTreeMap;

let mut db = pneumatic::sql::Sql::from_env("PNEUMATIC_MSSQL").await?;   // feature `mssql`
let rows = db.query_read_only(
    "SELECT OrderId, Customer, Total, Placed FROM dbo.Orders WHERE Region = @P1 ORDER BY OrderId",
    &["West"]).await?;
let opts = GridCompareOptions {
    key: vec!["Order #".into()],
    columns: BTreeMap::from([("Order #".into(), "OrderId".into())]),
    ignore: vec!["Actions".into()],
    formats: BTreeMap::from([("Placed".into(), "date:MM/DD/YYYY".into()),
                             ("Total".into(), "currency:$:2".into())]),
    ..Default::default()
};
let report = tab.compare_grid("#orders", &rows, &opts).await?;
assert!(report.ok(), "{}", report.summary(20));
```

- **Reading the page:** `read_grid` reads a `<table>` or an ARIA grid (`role=grid`/`row`/`cell`):
  headers, text of each cell (an input's value), colspans spread over their columns, the footer
  left out. With no header row, columns are named `1`, `2`, ...
- **Lining up:** `key` columns pair page rows with database rows (without a key, row 1 with row 1).
  Page columns match fields of the same name, ignoring case, spaces and `_`; `columns` maps the
  rest; `ignore` leaves columns out. The report lists page columns with no field and fields not on
  the page, so a renamed column doesn't pass silently.
- **Comparing:** a format rule (the same rules as [format checks](#format-consistency)) checks each
  page cell and compares dates as dates (`01/05/2024` against `2024-01-05`). Numbers compare as
  numbers: `$1,200.00` matches `1200`, and `12.7` against `12.70` passes unless `exact_numbers`
  (then it is a format issue). `12.07` against `12.70` is a value issue. `ignore_case` for text.
- **Issues:** `value`, `format`, `missing_row` (in the database, not on the page), `extra_row`,
  `duplicate_key`, each with the row key, column and CSS location.
- **Masking:** values in the report are masked by default (`12.70` shows as `**.*0`).
  `show_values` shows them, except in columns whose name looks sensitive (SSN, date of birth,
  account...) or values a personal-data pattern flags, which stay masked.
- **Read-only:** the query goes through the read-only guard: one `SELECT` or `WITH ... SELECT`,
  no writes, procedures, `SELECT INTO`, linked servers (`OPENQUERY`, `OPENROWSET`,
  `OPENDATASOURCE`), `BULK`, `DBCC`, `WAITFOR` or `USE`. Connect with a login that can only read: the check is
  a guard rail, the login is the real protection.
- **pneumatic-mcp:** `grid_check` takes `selector` and either `expected` rows or `sql` (+ `params`,
  needs the `mssql` build and `PNEUMATIC_MSSQL`), with the same options.
- Without a browser: `pneumatic::grid::compare_grid(name, &grid, &rows, &opts)` compares a grid
  read earlier.

### Test data

`tests/fixtures/data/` holds an order statement page with these problems and the same page
without them, the rules and layout files above, and what a browser reports for each page.
`tests/data_checks.rs` runs every check on both and generates matching and mismatched PDFs.

## Aria snapshots, HAR replay, WebSockets, network events and video

These match Playwright's `toMatchAriaSnapshot`, `routeFromHAR`, `routeWebSocket`,
`page.on("request"...)` and video recording.

**Aria snapshots.** `tab.aria_snapshot(sel)` gives the accessibility outline under an element,
the way Playwright writes it; `expect(&tab, sel).to_match_aria_snapshot(..)` retries until the
page matches:

```rust
expect(&tab, "nav").to_match_aria_snapshot(r#"
  - list:
    - listitem:
      - link "Home"
    - listitem:
      - link /Ward \d+/
"#).await?;
expect(&tab, "form").to_match_aria_snapshot("- checkbox \"Allergies checked\" [checked]").await?;
expect(&tab, "main").to_match_aria_snapshot_file("ward-board", &AriaSnapshotOptions::default()).await?;
```

Matching is partial, as in Playwright: the expected nodes must be there in order, others may
sit between them, a node without a name matches any name, `/regex/` matches names and text, and
states left out are not checked (`[checked=false]` checks one is absent). A failure prints a
diff of the expected outline against the actual one. Snapshot files are
`<name>.aria.yml` in the screenshot folder (`__screenshots__/`, `PNEUMATIC_SNAPSHOT_DIR`): the
first run writes the file and fails, `--update-snapshots` (`PNEUMATIC_UPDATE_SNAPSHOTS=1`)
rewrites it, and a mismatch leaves `<name>-actual.aria.yml` in `test-results/`.

**HAR replay.** Serve requests from a HAR file, or record one:

```rust
use pneumatic::har_replay::{HarOptions, NotFound};
let har = tab.route_from_har("fixtures/ward.har",
    HarOptions::default().url("**/api/**").not_found(NotFound::Fallback)).await?;
// ... run the test; har.served() and har.misses() say what was used
let rec = tab.route_from_har("fixtures/new.har", HarOptions::default().url("**/api/**").update(true)).await?;
// ... run against the real server; the file is written by rec.save().await? or when rec is dropped
```

Requests match on method and URL (and, by default, the posted body, compared as JSON when both
are JSON); several entries for one request are served in order and the last repeats.
`NotFound::Abort` (the default) fails requests not in the file, `NotFound::Fallback` lets them
go on to other routes or the network. Recording leaves out `Cookie` and `Authorization`
headers; check a recorded HAR for personal data before committing it.

**WebSockets.** `route_web_socket` takes over sockets the page opens to matching URLs: answer
them yourself, or connect to the real server and watch or change what passes. It understands
SignalR, so a Blazor Server circuit or a hub can be mocked or observed:

```rust
use pneumatic::websocket::{signalr, WsMessage};
tab.route_web_socket("**/hubs/ward*", |ws| {
    let page = ws.clone();
    ws.on_message(move |m| for v in signalr::messages(m.text().unwrap_or("")) {
        if v.get("protocol").is_some() { page.send(signalr::HANDSHAKE_OK) }
        else if v["target"] == "GetBeds" {
            page.send(signalr::completion(&v["invocationId"], serde_json::json!([12, 14])));
            page.send(signalr::invocation("BedChanged", serde_json::json!([12, "occupied"])));
        }
    });
}).await?;

tab.route_web_socket("**/_blazor*", |ws| {             // proxy and watch the real circuit
    let server = ws.connect_to_server();
    let s = server.clone();
    ws.on_message(move |m| { tracing::info!("page sent {} bytes", m.len()); s.send(m) });
    let page = ws.clone();
    server.on_message(move |m| page.send(m));
}).await?;
```

As in Playwright, a route with no `on_message` forwards messages to the server once
`connect_to_server()` was called; binary messages (MessagePack hubs) arrive as
`WsMessage::Binary`. Routes apply to documents loaded after the call (and the current one).
The page's `WebSocket` is replaced by a stand-in that still passes `instanceof WebSocket`;
sockets no route matches are left to the browser. Chrome and Edge refuse real WebSockets
from a document that a `tab.route(..).fulfill(..)` answered, so proxy from pages the real
server sends.

**Live network events.** Like `page.on("request")`:

```rust
let l = tab.on_response(|r| if r.status >= 500 { tracing::warn!("{} {}", r.status, r.url) }).await?;
let mut events = tab.network_events().await?;                  // a Stream of NetworkEvent
let saved = events.next_matching("response", "/api/save", Duration::from_secs(5)).await;
l.remove();
```

`on_request`, `on_response`, `on_request_finished` and `on_request_failed` come in the order the
browser saw them (a redirect is a response, a finished and a new request). Printing an event
(`{}` or `{:?}`) masks URL parameters, headers and bodies that look like personal data or
secrets; the fields themselves hold the real values for the test to check.

**Video.** `tab.start_video(VideoOptions::new("test-results", "discharge flow"))` records the
tab from DevTools' screencast into a Motion-JPEG `.avi` (no encoder to install), 10 frames a
second at most 800 x 800 by default, with frames repeated or dropped so the video keeps real
time, and a size cap (200 MB) after which recording stops and the file is still playable.
`tab.stop_video(keep)` finishes it and returns the path, or deletes it when `keep` is false:

```rust
let mode = VideoMode::parse("retain-on-failure").unwrap();   // off | on | retain-on-failure
tab.start_video(VideoOptions::new("test-results", "discharge flow")).await?;
// ... the test ...
let file = tab.stop_video(mode.keep(passed)).await?;
```

In the test runner, `--video off|on|retain-on-failure` (default `off`) records each test's first
page (Chrome and Edge) to `<output>/videos/<test>-<attempt>.avi`; the result's notes give the
path. Role sign-in setups are recorded the same way. Videos show
whatever the page shows, patient data included: keep them where test results with personal
data are allowed.

## Traces

A trace records each action (click, fill, goto, wait...) with its time, a JPEG screenshot, a
page outline, the network requests and console messages around it, and any error.

```rust
use pneumatic::trace::{TraceMode, TraceOptions};
tab.start_trace(TraceOptions { mode: TraceMode::RetainOnFailure, dir: "traces".into(),
    name: "record_search".into(), ..Default::default() })?;
// ... the test ...
if let Some(dir) = tab.stop_trace(Some(passed))? { println!("{}", dir.join("index.html").display()); }
```

- Modes: `off`, `on`, `retain-on-failure` (deleted when the test passes), `on-first-retry`
  (`mode.active_for(attempt)` is true from the first retry on).
- Each trace is a folder: `trace.json`, `shots/0001.jpg...` and `index.html`, a static viewer
  that opens in any browser with no server: step list on the left, screenshot, outline, network
  and console on the right, arrow keys to move, opens on the first failed step.
- Personal-data-like values in the outline, URLs (and sensitive query parameters such as `token`),
  console text and errors are masked with the sensitive data scanner, and typed passwords are
  shown only as a length. **Screenshots are not masked**: they show the screen as it was, so
  treat trace folders like test data and keep them out of git (`traces/` is in `.gitignore`).
- `test_flow --trace on|retain-on-failure` shows it end to end.
- Cost: see "Tracing overhead" below.

## Saved login state

Sign in once, save the cookies plus localStorage and sessionStorage, and start later contexts
already signed in (the same JSON shape as Playwright's `storageState`).

```rust
tab.storage_state().await?.save("auth/qa_user.json".as_ref())?;     // after signing in
let st = pneumatic::storage_state::StorageState::load("auth/qa_user.json".as_ref())?;
let tab = driver.new_tab_in(&driver.new_context().await?).await?;
tab.set_storage_state(&st).await?;                                     // before goto
```

> **These files hold live session tokens.** Anyone with the file can act as that user until the
> session ends. Keep them out of git (`.auth/`, `auth/` and `*.auth.json` are in `.gitignore`),
> do not attach them to tickets or chats, treat them as secrets, use test accounts only, and
> delete them when the run ends. They are written readable by the owner only on Linux and macOS.

`test_flow --save-state auth/qa.json` writes one; `test_flow --state auth/qa.json` skips the
sign-in. For single sign-on (Entra ID, ADFS), `pneumatic-doctor signin --role nurse --url ...`
saves one state per role while a person signs in, and `pneumatic::signin::open_as` loads it; see
[docs/locked-down-machines.md](docs/locked-down-machines.md#entra-id-and-adfs-sign-in-once-per-role). In `pneumatic-mcp`: `--storage-state FILE` at start, or the tools below.

## Accessibility (axe-core)

`tab.accessibility_scan(&A11yOptions::wcag21aa())` injects axe-core into the page and returns
violations grouped by impact (critical, serious, moderate, minor) plus "needs review" items.
Options: `tags`, `include` / `exclude` selectors, `disable_rules`. Same engine and rule ids as
`@axe-core/playwright` and `axe-playwright-python`, so results match what you see there.

## SQL Server (feature `mssql`)

For SQL as a test step (read-only checks, setup and teardown scripts with an opt-in write
policy), see [docs/test-steps.md](docs/test-steps.md#sql-server).

```rust
let mut db = pneumatic::sql::Sql::from_env("PNEUMATIC_MSSQL").await?;
let want = db.scalar_string("SELECT name FROM dbo.Records WHERE record_id = @P1", &["REC-0042"]).await?;
assert_eq!(tab.text("#result .name").await?, want);
```

- The connection string comes from an environment variable (ADO.NET format), never from code:
  `PNEUMATIC_MSSQL="Server=tcp:localhost,1433;Database=TestData;User Id=qa_reader;Password=...;TrustServerCertificate=true"`.
  Windows sign-in (`Integrated Security=true`) works on Windows.
- Values are passed as parameters (`@P1`, `@P2`), never pasted into the SQL text.
- `query_read_only` (and the MCP `sql_query` tool) refuse anything but a single `SELECT` /
  `WITH ... SELECT`. Use a login that can only read, too: the check is a guard rail, the login is
  the real protection.
- `test_flow` compares with SQL when `PNEUMATIC_MSSQL` is set (`PNEUMATIC_EXPECT_SQL` overrides the query),
  otherwise with the fixture's own table.

### Stored procedures, data freshness and comparisons

`pneumatic::dbcheck` runs database checks described in a JSON file, with no test code and no
browser. It suits build checks and scheduled checks on a server. There are four kinds:

| Kind | What it checks |
|---|---|
| `proc` | runs a stored procedure from the file's allowlist; checks result sets (columns and types, row counts, no NULLs), the `RETURN` value and how long it took |
| `query` | a read-only `SELECT`: columns, row counts, time |
| `freshness` | the newest timestamp a `SELECT` returns is no older than `max_age` (for example the last successful sync) |
| `compare` | two single-value queries agree within a tolerance, for example a row count in the source system and in its copy |

```json
{
  "connections": { "default": "PNEUMATIC_MSSQL", "source": "PNEUMATIC_MSSQL_SOURCE" },
  "allow_procs": ["dbo.usp_Census"],
  "checks": [
    { "kind": "proc", "name": "census loads", "proc": "dbo.usp_Census", "params": { "Unit": "ICU" },
      "max_time": "2s", "return_status": 0,
      "result_sets": [ { "columns": ["PatientId:int", "Unit", "AdmitDate:date"], "min_rows": 1,
                         "not_null": ["PatientId"] } ] },
    { "kind": "freshness", "name": "last sync", "max_age": "15m",
      "sql": "SELECT MAX(FinishedUtc) FROM dbo.SyncLog WHERE Status = 'OK'" },
    { "kind": "compare", "name": "patients copied", "tolerance": 0,
      "left":  { "connection": "source", "sql": "SELECT COUNT(*) FROM dbo.Patients" },
      "right": { "sql": "SELECT COUNT(*) FROM dbo.Patients" } }
  ]
}
```

```
cargo run --release --features mssql --example db_checks -- checks.json --junit results/db.xml --json results/db.json
```

The example prints a table and exits with 0 when all checks pass, 1 when any fails, and 2 when
any could not run. From Rust, use `DbChecks::load(path)?` and then `dbcheck::run(&spec).await`;
the report has `to_markdown`, `to_json`, `assert_passed` and `add_to` (for the JUnit and HTML
reports). In pneumatic-mcp, use the `sql_checks` tool; it runs only
the procedures named with `--allow-sql-procs` when the server starts, always rolled back.
`examples/db_checks.json` has every option.

Safety rules, checked when the file is loaded, before anything runs:

- **Connection strings stay out of the file.** `connections` maps a name to the *name of an
  environment variable*; `default` is `PNEUMATIC_MSSQL`. A file that holds a connection string is
  refused.
- **Only listed procedures run.** A `proc` check must name a procedure in `allow_procs`.
  Procedure and parameter names are validated and quoted, and values are sent as parameters.
- **Procedures run in a transaction that is rolled back** (`"transaction": "rollback"`, the
  default), with `SET LOCK_TIMEOUT` (`defaults.lock_timeout`, 5 s). A procedure that writes by
  mistake leaves nothing behind and does not hold up other users for long. Rollback cannot undo
  everything: mail sent, calls to linked servers, and identity and sequence values are not
  rolled back. The allowlist, plus a login that may only `EXECUTE` these procedures and read,
  remain the real protection. A procedure that commits or rolls back itself breaks the outer
  transaction; the error says so. Use `"transaction": "none"` only for procedures you know just
  read.
- **`query`, `freshness` and `compare` take one `SELECT`** (the same guard as `query_read_only`).
- **Reports contain no row data.** They show column names and types, row and NULL counts,
  timings, freshness timestamps and the numbers being compared. When text values differ, the
  report says so without showing them.

Freshness is measured against the database server's own clock (`SYSUTCDATETIME()`), so the
clock on the machine running the check does not matter. Timestamps without an offset are read
as UTC. Set `"timezone": "server"` for columns written with `GETDATE()` / `SYSDATETIME()`.
`datetimeoffset` values carry their own offset. If a local-time column is read as UTC on a
server east of UTC, the time looks to be in the future, and the message tells you to set
`timezone`.

Durations are written as `500ms`, `30s`, `15m`, `2h`, `1d` or `1h30m`. A tolerance is a number
(`5`) or a percentage of the left value (`"1%"`). Each check's `timeout` (default
`defaults.timeout`, 30 s) covers connecting too. Checks run one after another and reuse
connections, and a connection that errors or times out is closed.

## MCP server reference

`pneumatic-mcp` speaks MCP over stdio. Tool names match Playwright MCP so prompts carry over:

`browser_navigate`, `browser_navigate_back`, `browser_snapshot` (outline with `ref=eN`),
`browser_click`, `browser_hover`, `browser_type` (`submit`, `slowly`), `browser_press_key`,
`browser_select_option`, `browser_wait_for` (`text`, `textGone`, `selector` + `state`, `time`),
`browser_evaluate`, `browser_take_screenshot`, `browser_pdf_save`, `browser_console_messages`,
`browser_network_requests`, `browser_close`, `browser_drag`, `browser_file_upload`,
`browser_handle_dialog`, `browser_tabs` (`list`, `select`, `new`, `close`), and
`browser_click` takes `doubleClick` and `button: "right"`, plus:

| Tool | What it does |
|---|---|
| `security_scan`, `accessibility_scan` | passive security findings, axe-core |
| `sensitive_data_scan` | personal-data-like values by location, masked (`patterns` adds your own) |
| `api_overshare_check` | API fields returned but not shown |
| `error_leak_scan` | stack traces, SQL errors, versions, debug output, source maps |
| `page_inventory` | labels, values, fields, tables as JSON; `action: save` / `compare` against a named baseline; `expected` or `expected_sql` checks values |
| `session_logout_check`, `session_idle_check` | active; refuse to run unless started with `--allow-active-checks` |
| `access_control_check` | active; resend the GET pages and API calls seen so far with no session and as other saved accounts, and compare (needs `--allow-active-checks`) |
| `idor_check`, `csrf_check`, `open_redirect_check`, `signalr_check`, `blazor_circuit_logout_check`, `dom_xss_check`, `login_lockout_check`, `input_fuzz_check` | active; see [more active checks](#more-active-checks-idor-csrf-signalr-dom-xss-redirects-lockout) (need `--allow-active-checks`) |
| `permissions_grid` | active; every listed screen, report, API call and button as every saved role and with no session; writes the grid as Markdown, CSV, HTML and JSON (needs `--allow-active-checks`) |
| `audit_log_mark`, `audit_log_check` | read-only; confirm the audit row (user, patient, action, time) after an action that views or prints patient data; only when built with `mssql` |
| `third_party_scripts` | passive; external script origins, missing SRI, old JavaScript libraries |
| `security_sarif_export` | write every finding of this session's scans and checks to `<output-dir>/security.sarif` (`file_location` for GitHub code scanning) |
| `agent_run` | run folder `<output-dir>/<kind>/<name>/` with an action and time budget for a long explore, pentest or adversary run; `resume` carries on where it stopped; `finish` writes the outcome with [one status per result](docs/outcomes.md) |
| `explore_frontier` | the explorer's map, on disk: states seen (page, dialog, role), their untried actions and probes, "nothing new" streak; `coverage` writes feature x role x has-a-test |
| `http_replay` | active; resend a captured request with other parameters, headers, body or another role's cookies (needs `--allow-active-checks`; writes need `allow_write`) |
| `finding_log` | candidate findings with steps; reported (SARIF with steps to reproduce) only after a different agent reproduces them |
| `browser_route` | fake the server's answers in this browser only (empty list, 500, lost connection) to see empty, error and offline states |
| `browser_trace_start`, `browser_trace_stop` | traces under `<output-dir>/traces/` |
| `browser_storage_state_save`, `browser_storage_state_load` | login state under `<output-dir>/auth/` (returns names only, never values) |
| `sql_query` | read-only; only when built with `mssql` and `PNEUMATIC_MSSQL` is set |
| `sql_checks` | a database checks file (procedures, freshness, comparisons; see [above](#stored-procedures-data-freshness-and-comparisons)); only when built with `mssql` |
| `browser_locate` | what a selector (`role=`, `label=`, `testid=`...) matches, with refs, without acting |
| `browser_ocr` | read text off the screen (Windows OCR) for canvas, image or viewer content that isn't in the DOM; with `find`, each match's box and its `ocr=` selector for `browser_click`, `browser_hover` and `browser_expect` |
| `browser_wait_for_blazor` | wait for the Blazor circuit; `auto: true` makes later actions wait too |
| `browser_tabs` | list the open tabs or app windows, select one by index or by text in its URL or title, open a new tab, close one; pages a site opened (pop-ups) appear here |
| `browser_file_upload` | put files in a file input; only files inside the folder given with `--upload-dir` (off without it) |
| `browser_handle_dialog` | how to answer the next alert, confirm or prompt (`accept`, `promptText`), or every one (`always`); dialogs the page opened are reported after each action, their text marked as the website's |
| `browser_wait_for_response`, `browser_wait_for_request` | wait for network traffic matching a URL glob, `re:` regex or exact URL since the last action |
| `browser_emulate` | a device (`device: "list"` lists them), viewport, offline, a slow network (`network: "hospital-wifi"`, `"list"` lists them), geolocation, time zone, locale, color scheme, user agent and permissions for the current page's site; `reload` applies it to the page |
| `browser_clock` | the page's fake clock: `install` (at `time`, optionally `paused`), `run_for` / `fast_forward` `seconds`, `pause_at`, `pause`, `resume`, `set_system_time`, `set_fixed_time`, `state` |
| `browser_mouse_wheel` | scroll with the wheel, over an element (`ref` or `selector`) or where the mouse is |
| `resource_usage` | browser and pneumatic-mcp memory/CPU now and peak; `reset: true` per test |
| `cleanup_browsers` | kill browsers left by dead pneumatic runs (`dry_run` to list) |
| `column_check` | one column against a format, a sort order or expected values; PASS/FAIL with rows |
| `grid_check` | a whole table against expected rows or a read-only SQL query, cell by cell, masked |
| `timeout_cause` | why the last action, wait or assertion timed out (`now: true` checks again) |
| `format_rules_check`, `layout_check` | a rules file (or inline rules) against the page |
| `persistence_scan` | personal data left in URLs, history, referrers, IndexedDB and cacheable responses |
| `pdf_check` | read a PDF from a link, a click or a path; text, `contains`, compare with the page, scans |
| `office_read` | read a Word, Excel, CSV, PDF, Markdown, JSON/FHIR, HL7, XML/C-CDA or HTML file: tables, labelled values, unfilled blanks (masked), format checks |
| `office_fill`, `office_set_cells` | fill a Word or Excel template or a PDF form, or change cells; the copy goes to the output folder |
| `office_compare` | an exported file's rows against a table or grid on the page |
| `browser_expect` | assert text, value, visibility or title (auto-wait) and record it in the test being written |
| `browser_generate_locator` | a stable selector and fingerprint for an element |
| `test_generate`, `test_record_clear` | write the recorded session as a Rust test for `pneumatic_test` with a `.locators.json` |
| `test_list`, `test_run` | list and run the project's pneumatic_test suite (`--test-cmd`); failures with trace and screenshot |
| `test_debug`, `test_debug_end` | run one failing pneumatic_test test and hand its live page to the browser tools |
| `locator_heal` | rank replacements for a selector that no longer matches; proposes, never changes a test |
| `self_heal` | turn self-healing on or off for this session (fingerprints file, feature baseline, thresholds) and list the drift so far |
| `failure_triage` | classify a failure (UI change, flow changed, missing feature, real bug, flaky, environment, test problem) with the next step |
| `feature_inventory` | what a page or a crawl of the site offers; `save` as a named baseline, `diff` against one (missing, moved, renamed, new) |
| `locator_lint` | layout-bound selectors (`:nth-child`, indexed XPath, generated ids and classes, long chains) in selectors or project files |
| `redesign_report` | sort this session's drift and failures into moved, renamed, flow changed and missing, and write a patch that is never applied |
| `heal_approvals` | heals that scored below the auto-accept level: list them, or approve or reject them by id |
| `visual_check` | compare the page (or an element) with its baseline after masking selectors and, optionally, dates, clocks and spinners; images saved in the output folder; `update_baseline` only when a person asked |
| `test_quarantine` | list, park and release flaky tests; `test_run` with `quarantine: true` reports their failures as parked |

The test tools are described in [docs/ai-agents.md](docs/ai-agents.md).

Actions return a fresh page snapshot, as Playwright MCP does (`--no-snapshot-after` turns that off).
The browser starts on the first tool call and closes with `browser_close`, when Claude Code
exits, or on Ctrl+C.

Add it to Claude Code with `claude mcp add` or `.mcp.json` (see
[Getting started](#getting-started-mcp-and-claude-code)). On Windows the command is the path to
`pneumatic-mcp.exe`.

Options: `--browser CHANNEL`, `--executable PATH`, `--headed`, `--no-sandbox` (root in a
container only), `--block-images`, `--block-fonts`, `--memory-saver`, `--timeout-ms N`,
`--viewport SCREEN` (`native` by default: the window as it is; or a fixed screen such as
`1366x768@1.25,zoom=110%`, see [screen size, scaling and zoom](#screen-size-scaling-and-zoom)), `--output-dir PATH`, `--ignore-https-errors`, `--no-snapshot-after`,
`--patterns FILE`, `--storage-state FILE`, `--proxy URL`, `--upload-dir DIR` (the only folder
`browser_file_upload` may read; keep synthetic files there), `--allow-active-checks`,
`--allow-sql-procs LIST` (the stored procedures `sql_checks` may run; none by default), `--blazor`, `--blazor-wasm`,
`--watchdog-ms N` (default 1000, 0 off), `--no-startup-cleanup`, and for desktop apps `--app PATH`,
`--app-arg ARG`, `--app-page TEXT`, `--app-keep-profile`, `--blazor-hybrid`, or
`--cdp-endpoint URL` to attach to something already running (see
[Windows desktop apps](#windows-desktop-apps-blazor-hybrid-webview2)). Without `--browser` or
`--executable` it auto-detects a browser (see [Browsers](#browsers)). Logs go to stderr
(`PNEUMATIC_LOG=debug` for more).

Guard rails: `--allowed-origins LIST`, `--deny-origins LIST`, `--no-production-guard`,
`--max-actions N`, `--no-audit` (every tool call is logged to `<output-dir>/audit.jsonl` by
default, typed text as its length only). The project's tests: `--tests-dir DIR`,
`--test-cmd CMD`, `--test-base-url URL`, `--debug-hold-s N`. `pneumatic-mcp --help` explains each.

`examples/mcp_client.rs` is a tiny MCP client for checking the server by hand:
`cargo run --example mcp_client -- target/release/pneumatic-mcp -- '{"name":"browser_navigate","arguments":{"url":"http://127.0.0.1:8099/"}}'`

## Memory: what to expect

Measured so far (driver side only, no browser; details in `bench/RESULTS.md`):

| Running | Driver memory |
|---|---|
| Python Playwright (python + Node driver) | about 148 MB |
| Playwright MCP | about 115 MB |
| pneumatic-mcp (measured when it had 57 tools) | about 9 MB |

So the Rust driver saves roughly 110 to 140 MB per runner. Chromium is the bigger share and is
the same binary either way. Ways to cut Chromium itself, all opt-in:

- One browser, many contexts (`new_context`) instead of a browser per test: the biggest win.
- The headless shell (`chromium-headless-shell`), picked first when headless: 7 processes and
  about 410 MB for 4 contexts against 10 and 545 MB for Chrome.
- `lean` (on by default): flags that stop browser services a test never uses (field trials,
  Translate and model downloads, media router...). 45 MB and a process less on Playwright's
  Chromium, nothing measurable on the shell or Chrome; see `bench/RESULTS.md` "Lean flags".
- `block.images` / `block.fonts`: less decoding and fewer cached bytes.
- `memory_saver`: no GPU process, no site isolation (fewer renderer processes),
  `renderer_process_limit`. Site isolation off is fine for testing your own app; do not use it to
  browse untrusted sites.
- `single_process`: the whole browser in one process, the lightest engine there is. On the
  headless shell a sign-in check peaks at 115 MB in 1 process instead of 201 MB in 4 (see
  `bench/RESULTS.md` "Lightest engine"). Chromium does not support it for browsing (one crash
  ends the browser, no sandbox), so it suits short checks of your own app (pneumatic-monitor's
  `single_process: true`) more than long suites. Not with Edge, which does not load pages in
  this mode.

If tests time out at random, check whether the test server is near its memory limit or swapping
while they run (`vmstat 1`, Task Manager or your monitoring). If memory looks fine, the usual
suspects are slow first renders (SignalR reconnects), clicks landing on overlays and tests
sharing state; the auto-wait and Blazor wait here address the first two either way.

## Tracing overhead

Driver side, measured with `examples/trace_bench` (200 tests x 10 actions, no browser):

| Mode | Driver CPU | Peak memory | Disk |
|---|---|---|---|
| off | ~0 | 3.5 MB | 0 |
| on, with screenshots (60 KB JPEG each) | 0.34 s in all, 0.17 ms per action | 7.3 MB | 166 MB |
| on, no screenshots | 0.30 s, 0.15 ms per action | 7.2 MB | 48 MB |
| retain-on-failure, all passing | 0.31 s | 6.8 MB | 0 (deleted) |

Steps are written to disk as they happen, so memory stays flat however long the run is. The
cost that matters more is on the Chromium side: one screenshot capture and one outline script
per action, typically tens of milliseconds each on a busy page. That has not been measured yet
(see below). For daily runs, `retain-on-failure` keeps the disk use near zero.

## Measuring with Chromium

On a machine with Chromium (any that runs Playwright today):

```
cargo build --release --examples
target/release/examples/fixture_server 127.0.0.1:8099 &          # local test page
target/release/examples/measure -- target/release/examples/test_flow --url http://127.0.0.1:8099/ --contexts 8
target/release/examples/measure -- python bench/python_flow.py --url http://127.0.0.1:8099/ --contexts 8
```

For tracing cost, compare `test_flow --trace off` with `--trace on` under `measure` (same
flags otherwise).

To compare with Python Playwright, `bench/compare.py` runs one workload
(`bench/compare_flow.py`: start-up, 50 rounds of single actions on a page that never waits,
then sign-in-and-search flows) on Python Playwright and on pneumatic's Rust API
(`examples/bench_flow.rs`), on the same browser binaries, several times each, and writes medians
to `summary.md`. Results so far are in [bench/RESULTS.md](bench/RESULTS.md).

```
cargo build --release --example fixture_server --example bench_flow
pip install playwright psutil
python bench/compare.py --url http://127.0.0.1:8099/ \
    --browser chrome="C:/Program Files/Google/Chrome/Application/chrome.exe" \
    --browser shell=PATH/TO/chrome-headless-shell.exe --reps 3
```

Set `PNEUMATIC_CHROME` so both use the same Chromium. `measure` samples the whole process tree
every 100 ms and prints peak memory split into driver and browser, per process name, and the
tree's CPU time (exact on Unix, sampled on Windows). It reports RSS everywhere ("working set" on
Windows) and, on Linux, PSS too (shared memory split fairly between processes), which is the
better total for Chromium. `bench/compare.py` also reports USS (private bytes) through `psutil`.

## Layout

```
src/driver.rs     launch, contexts, resource blocking, shutdown and process cleanup
src/firefox/      Firefox over WebDriver BiDi: launch and profile, the BiDi socket, tabs
src/tab.rs        actions and auto-wait
src/ocr.rs        reading the screen: Windows OCR, `ocr=` selectors and matching (src/tab/ocr.rs waits)
src/js/pneumatic.js    in-page helpers: actionability checks, selectors, snapshot, DOM security facts
src/observe.rs    records responses, console and mixed content per tab
src/security.rs   passive findings
src/sensitive.rs  personal data scan and masking (configurable patterns)
src/overshare.rs  API fields returned vs shown
src/inventory.rs  page inventory, baselines, diffs, expected values
src/leaks.rs      leaky errors
src/session.rs    gated logout and idle (auto-logoff) checks
src/access.rs     gated access-control check (replay as no session and other accounts)
src/permgrid.rs   gated permissions grid (every role x every screen, report and button)
src/auditlog.rs   audit-log rows after patient views and prints (runs with mssql)
src/format.rs     format rules, column reads, value vs format comparison
src/sorting.rs    sort order checks
src/layout.rs     layout rules over element boxes
src/persistence.rs  personal data left in URLs, referrers, IndexedDB, caches
src/download.rs   downloads and fetching files with the page's cookies
src/pdf.rs        PDF text, pairs, tables, page comparison, scans (feature pdf)
src/patient.rs    patient-safety checks: patient/switch.rs (wrong patient), print.rs (every
                  printed page), times.rs (clock changes), names.rs (awkward names)
src/trace.rs      trace recorder; src/trace_viewer.html is the viewer
src/blazor.rs     Blazor readiness; src/js/blazor_hook.js watches the circuit
src/locator.rs    role/label/text/placeholder/test-id locator builders
src/watchdog.rs   per-test memory/CPU, leftover browser cleanup
src/report.rs     JUnit XML and HTML reports
src/evidence/     validation evidence (feature evidence): traceability matrix, evidence packages
                  and their verification, signed approvals, publish/ (Azure DevOps, Xray, TestRail);
                  src/bin/pneumatic_evidence.rs is the command line
src/storage_state.rs  saved login state
src/a11y.rs       axe-core scan
src/sql.rs        SQL Server (feature mssql)
src/dbcheck.rs    database checks file: procedures, freshness, comparisons (runs with mssql)
src/channel.rs    Chrome and Edge channels, auto-detection
src/desktop.rs    Windows desktop apps with a WebView2 UI (Blazor Hybrid): launch, attach, close
src/expect.rs     expect() assertions with auto-retry
src/route.rs      network mocking
src/visual.rs     screenshot comparison
src/scans.rs      one entry point for all passive scans, severity gate
src/idor.rs, csrf.rs, signalr.rs, domxss.rs, redirect.rs, lockout.rs  active checks
src/thirdparty.rs external scripts, SRI, old libraries; src/sarif.rs SARIF output
src/codegen.rs    recorder output; src/js/recorder.js records in the page
src/fixture.rs    local Blazor-like test app (synthetic data)
src/guard.rs      allowed origins and the production guard for pneumatic-mcp
src/bin/pneumatic_mcp.rs      MCP server; pneumatic_mcp/ holds recording, test runs and the audit log
src/bin/pneumatic_codegen.rs  test recorder
src/monitor/      pneumatic-monitor: checks file, HTTP/TLS/browser/SQL checks, Zabbix sender (feature monitor)
src/bin/pneumatic_monitor.rs  pneumatic-monitor command line
src/resilience/   resilience drills: fault proxy, faults, page probe, Always On and restore
                  statements, long shift, report; src/bin/pneumatic_drill.rs is the command line
contrib/zabbix/   Zabbix template for pneumatic-monitor
pneumatic_test/        Playwright Test-style runner; src/pool.rs shared browsers, src/history.rs
                  flaky history; examples/fixture_e2e.rs, examples/timeout_causes.rs
tests/            security_checks.rs, data_checks.rs, access_checks.rs, fixtures/ (issue and clean pages), js/ (DOM emulator)
examples/         test_flow, desktop_flow, fixture_server, trace_bench, measure, mcp_client,
                  webdriver_signin
fixtures/blazor-hybrid/  Blazor Hybrid (WinForms) fixture app for the desktop tests
bench/            compare.py and compare_flow.py (against Python Playwright), python_flow.py, RESULTS.md
docs/             porting guide, security test coverage, AI agents
specs/            test plan format and an example plan
.claude/agents/   Claude Code agents: pneumatic-planner, pneumatic-generator, pneumatic-healer
vendor/           axe-core 4.14.1
```

## Building from source

```
cargo build --release                      # library, pneumatic-mcp and pneumatic-codegen
cargo build --release --features mssql     # with SQL Server support
cargo build --release --features monitor   # pneumatic-monitor (add mssql for sql checks)
cargo build --release --bin pneumatic-doctor   # machine check: browsers, policies, proxy, DevTools
cargo build --release --features publish   # pneumatic-evidence with the publishers (evidence alone: no HTTP)
cargo test --workspace --features mssql
```

Rust 1.88 or newer (edition 2024). See [CONTRIBUTING.md](CONTRIBUTING.md) for the JavaScript
tests.

## Status and what is not tested

- Unit tests, the fixture-based security tests (`tests/security_checks.rs`: every check fires on
  a page with the issue and stays silent on a clean page, and no full sensitive value reaches a
  finding, report or trace), the same for the data checks (`tests/data_checks.rs`: formats,
  sorting, layout, data left behind, auto-logoff verdicts, matching and mismatched PDFs), the
  page-script tests in a DOM emulator (`tests/js`) all pass. Coverage: [docs/security-coverage.md](docs/security-coverage.md).
- **Real browsers:** the end-to-end suites (fixture app, Rust runner and example flow) pass against Chrome and Edge on Windows 11. The `e2e` jobs in `.github/workflows/ci.yml` run
  them on Ubuntu and Windows, on both browsers, and fail if a browser is left running.
- The data checks' browser side has not run in a real browser yet: reading columns from live
  grids, element boxes for layout, IndexedDB, download capture and fetching PDFs. Their logic is
  tested on what a browser reports, written by hand in `tests/fixtures/data/`.
- Thin spots: session checks (gated, only their opt-in and verdicts are tested), the
  access-control check's browser side (its verdicts are tested against the fixture over plain
  HTTP), the accessibility scan
  (result mapping only; axe-core itself is upstream), and the code that talks to the browser,
  which only the e2e jobs exercise.
- Mouse steps (double-click, right-click, hover, drag), frames and shadow DOM, uploads, dialogs,
  pop-ups, network waits, device settings and the request gate that blocks disallowed hosts
  before a request is sent have unit and page-script tests, and fixture pages with e2e tests
  (`fixture_e2e`). Those e2e tests pass in real Edge 159 and
  Chrome 159 on Windows 11 (Dec 16, 2026); they have not run on Linux or against a real
  application yet. Being covered by an overlay (the fixture's `#covered` button) has no e2e test.
- The active checks in [more active checks](#more-active-checks-idor-csrf-signalr-dom-xss-redirects-lockout),
  the `scripts` scan, proxy mode and SARIF have unit tests (ID finding and swapping, CSRF
  request plans and verdicts, redirect payloads, lockout signals, SignalR message parsing, DOM
  XSS findings, library versions, SARIF shape) and `examples/active_checks.rs`, which runs each
  one in real Chrome on Windows 11 against fixture pages that are broken on purpose and pages done
  right (Dec 16, 2026). They have not run against a real Blazor Server app (the fixture's hub
  and circuit are stand-ins), behind a real ZAP or Burp, or in CI. The SARIF output follows
  GitHub's documented SARIF rules (repository-file locations with `--sarif-file-location`,
  categories, `help.markdown`, result limits), has unit tests, and sample files passed a check
  against the SARIF 2.1.0 JSON schema (Dec 16, 2026). The e2e CI job has an opt-in step that
  uploads the fixture's SARIF with `github/codeql-action/upload-sarif`, but that step has not
  run yet: nothing has been uploaded to GitHub code scanning or DefectDojo so far.
- Timeout causes, memory-aware workers and the grid check have unit tests (cause mapping, report
  output, worker plans and pauses, grid matching, masking and the read-only guard), page-script
  tests for `grid()`, and e2e tests on the fixture's `/grid` page,
  which pass in real Edge and Chrome on Windows 11. The `grid_check` SQL path has not run against
  a real SQL Server, and the memory pause has not been seen under real memory pressure.
- Shared browsers, the test history and the `browser_startup`, `slow_navigation` and
  `test_code` causes have unit tests (pool bookkeeping with a fake browser, history rules, file
  merging and locking, cause rules) and a runner self-test, and `examples/timeout_causes.rs`
  checks each cause and a shared, recycled browser in real Chrome and Edge (run locally on
  Windows, and in the e2e CI jobs on Ubuntu and Windows). `pneumatic_test/examples/crash_recovery.rs`
  kills the browser in the middle of a run and checks the pool relaunches it for the next test;
  it passes in Chrome and Edge on Windows 11 (Dec 16, 2026) and runs in the e2e CI jobs.
- Crash and disconnect handling (`tests/crash_recovery.rs`): a crashed renderer, a killed
  browser, a tab closed under a wait and a broken connection each fail the running call within
  seconds with the right error kind; passes in Chrome, Edge and the headless shell on Windows 11
  (Dec 16, 2026, five runs in a row on Chrome).
- Frozen browsers (`src/frozen.rs`, Dec 21, 2026): the probe timing, the stall count and the
  DevTools address have unit tests, and a silent fake DevTools server fails a pending call as
  `Unresponsive` in under 10 s. `tests/frozen_browser.rs` suspends a real browser (all its
  threads, as a hang would) and runs an endless script in a page; with a 4 s limit each fails
  the running 60 s wait fast, `close` then kills the frozen browser, and the other tab's
  browser lives on. Passes in Chrome, Edge and the headless shell on Windows 11 (by hand); the CI
  `monitor` job runs it on Ubuntu (SIGSTOP) and Windows Server 2022 and 2025, which has not run
  yet. Not tried: a real hang (a GPU or driver deadlock) rather than a suspended process.
- Fuzzing: `tests/fuzz_smoke.rs` runs the parsers' fuzz targets on stable in every `cargo
  test`, and found three bugs on its first run (a format rule too large to compile, endless
  recursion in the currency check, a duration too large for `Duration`), now fixed. The
  cargo-fuzz targets in `fuzz/` (nightly workflow) have not had a long run yet.
- The database checks' logic is unit tested; the SQL Server side (`tests/db_checks.rs`, run by
  the `sqlserver` CI job against a SQL Server 2022 container) has not yet run outside CI.
- Recording drags and uploads (`src/js/recorder.js`) has page-script tests (pointer and HTML5
  drags, the click threshold, text selection, uploads, a button that opens the file chooser,
  and the check toolbar: picking, the text editor, personal data in checks)
  and `tests/recorder_drag_upload.rs`, which records the driver's own drags and uploads on the
  fixture's `/drag-upload` page in real Chrome or Edge and replays the steps on a fresh page.
  That test passes in Chrome 159, Edge 159 and Chromium on Windows 11, and the Rust test
  generated from the recording passes against the fixture in all three (Dec 16, 2026, run by
  hand). Drags done
  by a person's hand and real sortable libraries (SortableJS, dnd-kit) have not been tried.
- The check toolbar has `tests/recorder_checks.rs`: on the fixture's sign-in page it picks a
  text, a "contains" text typed into the editor, a value, a visible button and the title with
  the driver's mouse and keyboard, checks that picking did not press the button and that the
  toolbar's own clicks and keys are not steps, then replays the checks on a fresh page. It
  passes headless in Chrome on Windows 11 (Dec 16, 2026). Using the toolbar by hand in a headed
  window, and on a Blazor app, has not been tried yet.
- `pneumatic-codegen --convert` has unit tests for every supported Selenium IDE command and
  Playwright call and for the TODO fallback; the samples in `tests/fixtures/convert/` (a `.side`
  project, a Python and a TypeScript codegen script) were run against the fixture app in a real
  browser on Windows 11 (by hand, not in CI): the `.side` one converted to Rust passes; the two
  scripts were checked only through the pytest output, which has since been removed, and have
  not been run as Rust tests yet. Hand-edited Playwright scripts that split a statement across lines
  other than inside brackets, or use variables, mostly end up as TODO lines.
- `pneumatic-watch`: HAR reading (page grouping, resource types, cookies, times) and the scans on
  recorded traffic have unit tests, and `examples/watch_sidecar.rs` checks the sidecar in a real
  browser. The sidecar (including holding new pages so their first response is recorded) and HAR
  import have run against a Playwright for Python suite and HAR file with Edge on Windows 11
  (Dec 16, 2026); Selenium, Cypress and Puppeteer have not been tried, and the example is not in
  CI yet.
- WebKit (`pneumatic::webkit`) has **not yet run against a real WebKit**: there was none on the
  machine it was written on (Windows 11, no usable WSL distribution). What is tested: unit tests
  against a fake WebDriver server in-process (capabilities per driver, the HTTP client and
  error parsing, tab switching, dialogs left open, navigation, key mapping, driver discovery,
  cleanup on drop), and `tests/webkit.rs` running the whole fixture flow (sign-in, overlay,
  Blazor circuit wait, select, checkbox, keys, dialogs, history, screenshots, viewport) through
  the same client against pneumatic's own WebDriver server with Playwright's Chromium 148
  behind it (Windows 11, Dec 17, 2026, four runs in a row). The `webkit` CI job installs `webkit2gtk-driver` and runs that file under
  `xvfb-run` against real WebKitGTK; it has not run yet. Not covered at all: WPE WebKit, Safari
  on macOS, and Safari on iPad or iPhone (iOS Safari needs a Mac with `safaridriver` and a
  device or simulator, through `WebKit::connect_with` and `platformName: "iOS"`; untried).
- Locked-down machines ([docs/locked-down-machines.md](docs/locked-down-machines.md)): the
  policy rules (which Chrome and Edge policies block or change automation, HKLM over HKCU,
  Linux policy files, URL filters) have unit tests on made-up values; no real policy was set.
  A failed launch names the policy: run end to end with a stand-in browser that prints
  Chromium's "remote debugging is disallowed" message. `pneumatic-doctor` ran on Windows 11
  with Chrome 159, Edge 159 and Playwright's Chromium (Dec 17, 2026). The offline bundle
  scripts built a bundle with real SBOMs from stand-in executables and `install.ps1` installed
  it to a scratch folder without changing `PATH`; `cargo deny check` passes. Not tried yet: a
  machine with these policies set by GPO or Intune, Kerberos/NTLM sign-in to a real intranet
  site, `pneumatic-doctor signin` against Entra ID or ADFS, the source bundle (`cargo vendor`),
  and the new CI jobs (`deny`, the doctor step, `offline-bundle.yml`, the release SBOM step).
- Validation evidence (`pneumatic-evidence`, Dec 17, 2026): the requirement links in the JUnit
  and HTML reports, the traceability matrix (statuses, latest result across runs and browsers,
  parent roll-up, gate, masking), evidence packages (copying, manifest, hash chain, zip) and
  `verify` (changed, missing and added files, edited manifests, gaps, a deleted first package, a
  missing head, zip-only packages, removed approvals), keys (DPAPI on Windows) and signed
  approvals (tampered records, changed packages, untrusted keys) have unit tests, and the
  command line was run by hand on Windows 11. The publishers are tested only against an
  in-process fake HTTP server (requests, outcomes, token redaction, dry run): **no request has
  reached a real Azure DevOps, Xray or TestRail service.** Not built: signing with a certificate
  from the Windows certificate store, a trusted timestamp authority, ZIP64. The approvals are
  not by themselves a Part 11 e-signature system (see the doc for what an organisation adds).
- Aria snapshots, `role=` state filters, in-memory uploads, live network events, HAR replay and
  recording, WebSocket routing and video have unit tests (outline rendering, template parsing
  and partial matching, diffs, snapshot files, the event ordering and masking, HAR parsing and
  matching, glob to JS regex, SignalR records, the AVI writer and frame timing), page-script tests
  for the state filters and the outline (`tests/js/aria.test.js`), and `tests/playwright_parity.rs`,
  which passes in real Chrome 159.0.8154.59 and Edge 159.0.4402.55, headless, on Windows 11
  (Dec 17, 2026, run by hand). It covers each state filter and a click found by one; an outline
  that changes while `expect` retries; a failing diff; writing, comparing and updating a snapshot
  file; CSV and binary payloads with their own MIME types, a path and a payload together and a
  33 MB payload; request, response, finished and failed events in order for fulfilled, aborted
  and real requests; recording a HAR from the fixture server, replaying an edited copy and
  aborting a request not in it; a mocked SignalR JSON hub (handshake, an invocation answered by
  a completion and a pushed invocation in one frame, a binary echo, `instanceof WebSocket`,
  `readyState`, close code and reason seen on both sides); proxying the fixture's Blazor-style
  circuit while watching both directions; and a 1.6 s video (about 10 frames a second, kept on
  failure, deleted on a pass). One recorded `.avi` was opened by Windows (the shell's media
  properties and `Windows.Media.Editing.MediaClip` read 1.7 s, 800 x 396, 10 frames a second,
  MJPG); playing it in a player was not tried. Not tried yet: a real Blazor Server app or a
  MessagePack hub, HAR files saved by Playwright or a browser's DevTools (the parser follows the
  HAR 1.2 format and Playwright's `_file` extension), a video longer than a few seconds, and
  Linux.
- Runner features (steps, soft assertions, data rows, roles set up once per project, projects
  from `pneumatic.toml`, `pneumatic-merge-reports`, `Test::covers` and the run's environment for
  `pneumatic-evidence`, `--video`): unit tests, and `pneumatic_test/examples/runner_features.rs`
  passes in real Chrome 159 and Edge 159 on Windows 11 (Dec 17, 2026): two projects, two roles
  side by side, a failing soft check that keeps its video while passing tests' videos are
  deleted, two shards merged with their assets copied, and the run's JSON read by
  `pneumatic-evidence` (matrix, package, `verify` catching an edited file). The Firefox and
  WebKit projects of that example were left out: neither is installed on that machine; CI's
  Ubuntu runners have Firefox, and the CI step has not run yet.
- Agentic QA (`/qa`, Dec 17, 2026): the Jira client, the acceptance-criteria rules, the report and
  pneumatic-mcp's ticket and QA tools have unit tests and a test against a fake Jira over
  stdio. **No real Jira has been read yet, and no full `/qa` run by Claude Code against a real
  application has been done yet.** See [docs/agentic-qa.md](docs/agentic-qa.md#status-and-limits).
- Not yet in Firefox and WebKit: network mocks, traces, videos, scans and sign-in roles (the
  runner runs them through `t.any_page()` with the core calls and assertions only).

## License

Licensed under either of [Apache License 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT) at
your option. axe-core (bundled in `vendor/`) is MPL-2.0.
[THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt) holds the licence texts of everything compiled
into the binaries and ships with each of them.

Contributions are welcome: [CONTRIBUTING.md](CONTRIBUTING.md). Security reports:
[SECURITY.md](SECURITY.md).
