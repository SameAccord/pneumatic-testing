# Other tools

Pneumatic is more than a browser driver. This page covers the pieces beyond writing browser tests.

## Windows desktop apps (Blazor Hybrid, WebView2)

A Blazor Hybrid app (`BlazorWebView` in WinForms, WPF or .NET MAUI) draws its UI in WebView2, which is
Chromium. Pneumatic starts the app with WebView2's DevTools port on, attaches, and gives you the
app's window as an ordinary `Tab`: locators, auto-wait, `expect`, the data checks, the personal-data
scan, axe-core and traces all work as in a browser.

```rust
use pneumatic::desktop::{AppOptions, DesktopApp};
use pneumatic::{BlazorWait, expect};

let mut opts = AppOptions::new(r"C:\Program Files\MyApp\MyApp.exe");
opts.launch.blazor = Some(BlazorWait::hybrid());
let app = DesktopApp::launch(opts).await?;
let tab = app.main_tab().await?;
tab.fill("#record", "REC-0042").await?;
tab.click("text=Search").await?;
expect(&tab, "#result .name").to_have_text("Example, Alice").await?;
app.close().await?;   // closes the windows, then ends the whole process tree
```

- By default the app gets a throwaway profile, so runs stay apart and several copies can run at once.
- Windows are picked by text in their URL or `<title>`. Give each host page a distinct `<title>` if
  tests need to tell windows apart.
- Native parts (the window frame, menus, message boxes) aren't WebView2 content and aren't reachable.
- **Security:** while the app runs, any program on the machine can drive it through the DevTools
  port. Use this on build and test machines only.

Try it: `dotnet build fixtures/blazor-hybrid -c Release`, then
`cargo run --example desktop_flow -- fixtures/blazor-hybrid/bin/Release/net10.0-windows/PneumaticHybridFixture.exe`.
In pneumatic-mcp: `--app PATH --blazor-hybrid`.

## Monitoring servers: `pneumatic-monitor`

Runs the checks in a YAML file once and reports, for a scheduled task and Zabbix (or anything that
reads exit codes: 0 OK, 1 WARNING, 2 CRITICAL, 3 UNKNOWN). Most checks need no browser; `browser`
checks start Chrome or Edge headless for that check only.

```yaml
defaults:
  base_url: https://app.example.test/
checks:
  - { name: home-page, kind: http, url: /, expect: { status: 200, contains: ["Sign in"], max_ms: 5000 } }
  - { name: blazor-hub, kind: blazor_negotiate }
  - { name: certificate, kind: tls, url: https://app.example.test, warn_days: 30 }
  - { name: security-headers, kind: security, url: /, fail_on: high }
  - name: sign-in
    kind: browser
    url: /
    steps:
      - fill: { selector: "#username", value: "${cred-user:pneumatic-monitor/app}" }
      - fill: { selector: "#password", value: "${cred:pneumatic-monitor/app}" }
      - click: "#signin"
      - expect_visible: "#record"
```

On a Windows server (no Rust needed), install the MSI, then from an elevated prompt:

```
pneumatic-monitor validate C:\ProgramData\pneumatic-monitor\checks.yaml
pneumatic-monitor install --checks C:\ProgramData\pneumatic-monitor\checks.yaml --zabbix-server zabbix.example.test
pneumatic-monitor credential set pneumatic-monitor/app --user mon.user --for-task
```

`install` creates a dedicated low-privilege account and the scheduled task, and secrets live in that
account's Windows Credential Manager. SQL checks cover queries, stored procedures (rolled back), data
freshness and source-versus-copy counts. The Zabbix template is in `contrib/zabbix/`. Build from
source with `cargo build --release --features monitor,mssql`. Guide:
[docs/monitor.md](https://github.com/SameAccord/pneumatic-testing/blob/main/docs/monitor.md).

## Load tests

`pneumatic::load` runs scenarios as many simulated users and reports how the app held up. Users are
either real browser users (each with its own context, so each holds its own Blazor circuit) or plain
API tasks.

| Profile | Answers |
|---|---|
| `Profile::load(users, up, hold, down)` | does it meet its targets at the expected load? |
| `Profile::spike(base, peak)` | does it survive a sudden rush and recover? |
| `Profile::stress(start, step, steps, hold)` | where does it start to slow down or fail? |
| `Profile::soak(users, duration)` | does it leak memory, connections or circuits over hours? |
| `Profile::breakpoint(max, duration)` | how much can it take? |

Thresholds (`Threshold::p95`, `error_rate`, `recovers`) decide pass or fail. Reports come as HTML with
charts and as JUnit, one test case per threshold. See the README's
[load test section](https://github.com/SameAccord/pneumatic-testing/blob/main/README.md#load-tests-spike-stress-soak-and-breakpoint).

## Resilience drills: `pneumatic-drill`

Keeps one real browser session open on a page and breaks things under it, then checks the app
**recovers or shows a clear error, and never shows old data that looks current**.

| Drill | What it does |
|---|---|
| Failure injection | cuts or slows the SQL Server link, recycles the app pool, drops the Blazor connection, takes the browser offline |
| SQL Server failover | a planned Always On failover while the page is open |
| Restore drill | restores the latest backup into a scratch database and checks it |
| A whole shift | one session for 12 hours or more with the page clock sped up, watching for leaks |

```
pneumatic-drill faults drills\lab.json --out drill-results\lab
```

Disruptive drills need `--allow-disruptive`, and every server goes through the production guard:
test environments only. Guide:
[docs/resilience.md](https://github.com/SameAccord/pneumatic-testing/blob/main/docs/resilience.md).

## Selenium suites: `pneumatic-webdriver`

A W3C WebDriver server backed by Pneumatic. An existing Selenium suite runs on it unchanged: point
its `Remote` driver at the server instead of chromedriver or a Grid.

```
cargo build --release --bin pneumatic-webdriver
.\target\release\pneumatic-webdriver.exe --port 4444
```

```python
from selenium import webdriver
driver = webdriver.Remote("http://127.0.0.1:4444", options=webdriver.ChromeOptions())
```

Java, C# and JavaScript clients work the same way; use `EdgeOptions` for Edge. Clicks and typing
wait for their element, the way Pneumatic does everywhere. Guide:
[docs/webdriver.md](https://github.com/SameAccord/pneumatic-testing/blob/main/docs/webdriver.md).

## Scanning another tool's tests: `pneumatic-watch`

```
pneumatic-watch --cdp http://127.0.0.1:9222      # attach to a browser another suite launched
pneumatic-watch --har session.har                # scan a recorded HAR file
```

Runs Pneumatic's passive checks on pages a Playwright, Selenium, Cypress or Puppeteer suite visits.
Guide: [docs/other-automation.md](https://github.com/SameAccord/pneumatic-testing/blob/main/docs/other-automation.md).

## Validation evidence: `pneumatic-evidence`

For teams that have to show an auditor their tests ran and passed:

| Command | What it makes |
|---|---|
| `matrix` | a traceability matrix: each requirement, the tests covering it, their latest result, the gaps |
| `package` | a tamper-evident evidence package per run, with SHA-256 hashes chained to the previous one |
| `verify` | re-hashes packages and the chain, and checks approvals |
| `keygen`, `approve` | an approver's signing key and signed approvals |
| `publish` | results sent to Azure DevOps Test Plans, Jira Xray or TestRail |

Tests list the requirements they cover with `Test::covers(&["REQ-12"])`. Build with
`--features evidence` (or `publish`). Guide:
[docs/validation-evidence.md](https://github.com/SameAccord/pneumatic-testing/blob/main/docs/validation-evidence.md).

## Firefox, WebKit and Lightpanda

| Engine | How | Notes |
|---|---|---|
| Firefox 129+ | `pneumatic::firefox::Firefox`, or `--browser firefox` in the runner | WebDriver BiDi, no geckodriver; same selectors and auto-wait. No network mocks, scans, tracing or PDFs. Uses about three times the memory of Chrome's headless shell |
| WebKit / Safari | `pneumatic::webkit::WebKit` (Rust only) | classic WebDriver via `WebKitWebDriver`, `WPEWebDriver` or `safaridriver` |
| Lightpanda | `--browser lightpanda` | a trial: Linux and macOS, headless, one context at a time; no screenshots or visual checks |

Firefox and WebKit are for checking the app works there, not for saving memory. Not yet: Firefox and
WebKit in pneumatic-mcp, and Safari on iPad or iPhone.
