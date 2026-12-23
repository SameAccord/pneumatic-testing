# Passive scans for other people's automation

Teams that already have a Playwright, Selenium, Cypress or Puppeteer suite can get pneumatic's
passive checks without rewriting a test. `pneumatic-watch` does this two ways:

- **Sidecar** (`--cdp`): attach to the browser the suite launched and scan every page it visits,
  while it runs.
- **HAR** (`--har`): scan a recorded HAR file from any tool afterwards.

Both write the same report: `pneumatic-watch.json`, `pneumatic-watch.md` and `pneumatic-watch.junit.xml` (one
test case per page, failed when it has findings at or above `--fail-on`). Personal-data values
are masked in all three, as everywhere else.

```
cargo build --release --bin pneumatic-watch
```

Only use it on test environments: the scans read every response the suite receives.

## Sidecar: `pneumatic-watch --cdp`

The suite's browser has to open a DevTools port. Then start `pneumatic-watch` before (or while) the
suite runs. It waits up to `--wait` seconds (default 60) for the browser to appear, follows
every page, and exits when the suite closes the browser:

```bash
pneumatic-watch --cdp http://127.0.0.1:9222 --out pneumatic-watch-report --fail-on high &
npx playwright test --workers=1
wait $!        # exit code 1 when a finding is at or above the gate
```

```powershell
$watch = Start-Process pneumatic-watch -ArgumentList '--cdp http://127.0.0.1:9222 --out pneumatic-watch-report --fail-on high' -PassThru -NoNewWindow
npx playwright test --workers=1
$watch.WaitForExit(); exit $watch.ExitCode
```

Ctrl+C also stops it and writes the report. The report is rewritten after every scan, so a run
that is killed still leaves one.

### Opening the port

| Tool | How |
|---|---|
| Playwright (Node) | `use: { launchOptions: { args: ['--remote-debugging-port=9222'] } }` in `playwright.config`, or `chromium.launch({ args: [...] })` |
| Playwright (Python) | `p.chromium.launch(args=["--remote-debugging-port=9222"])`; with pytest-playwright, override the `browser_type_launch_args` fixture and add the argument |
| Selenium | `options.add_argument("--remote-debugging-port=9222")` (Python), `options.AddArgument(...)` (C#), `options.addArguments(...)` (Java) |
| Puppeteer | `puppeteer.launch({ args: ['--remote-debugging-port=9222'] })` |
| Cypress | in `setupNodeEvents`: `on('before:browser:launch', (b, o) => { o.args.push('--remote-debugging-port=9222'); return o })` |

One port belongs to one browser. A suite that runs several browsers in parallel (Playwright
workers, a Selenium grid) needs one port and one `pneumatic-watch` per browser, or one worker.

**Tried so far:** Playwright for Python with Microsoft Edge on Windows 11. The Selenium,
Puppeteer and Cypress rows are the tools' documented ways to pass browser arguments and have not
been run with pneumatic-watch yet.

The DevTools port gives full control of that browser to any program on the machine. Chrome
listens on 127.0.0.1 only; keep it that way, and use it on test machines only.

### What it does to the suite's browser

- It pauses each new page at its start for one round trip, turns on network recording for it
  and lets it go, so the first response of a page the suite opens and navigates at once is
  recorded too (Playwright does exactly that). It uses a second DevTools connection of its own
  for this, the way the suite's driver pauses new pages for its own setup. `--no-hold` turns it
  off.
- It takes over each page as it opens, without reloading it, and records its traffic.
- When a page's network has been quiet for `--quiet-ms` (default 1500 ms) after some activity,
  it runs the scans on the live page, keeps the new findings and starts that page's record
  afresh. A busy page (polling) is scanned at least every 10 s.
- When the suite navigates away before the page went quiet (a sign-in that goes straight to the
  app), the page it left is judged from its document response.
- A page that closes before it could be scanned is judged from its recorded traffic only, like a
  HAR file (see below for what that leaves out).

It sends no requests of its own and changes no cookies or storage. Its page helpers run in an
isolated world, so the page sees no `window.__pneumatic`. The scans do run while the suite acts, so a
suite that measures timings will see them. `a11y` (axe-core) is the heaviest scan and is off
unless asked for with `--scans`.

Default scans: `security`, `sensitive`, `leaks`, `overshare`, `persistence`. `formats` and
`layout` need rules files and are not offered here.

### Known gaps

- The body of a page's very first document is recorded on the holding connection only, so
  checks that read that one body (cached personal data in it) do not see it; the live scan
  still reads the page itself. Pages that were already open when the watcher attached are
  recorded from then on.
- With `--no-hold`, pages are taken over when the browser reports them, in parallel with the
  suite's setup, and the first document's headers (CSP, HSTS, framing) of a page the suite
  navigates at once are often missed.
- Findings are grouped by page address without the query string, and repeated ones are kept once
  per page.
- Chromium browsers only (Chrome, Edge, Chromium), like the rest of pneumatic.

## HAR files: `pneumatic-watch --har`

```
pneumatic-watch --har session.har [--har more.har] --out pneumatic-watch-report --fail-on high
```

Where HAR files come from:

- Chrome or Edge DevTools: Network tab, "Export HAR (with sensitive data)". The *sanitized*
  export leaves out cookies and `Authorization` headers, so the cookie checks have nothing to
  look at in one.
- Playwright: `browser.new_context(record_har_path="session.har")` (Python) or
  `recordHar: { path }` (Node); `routeFromHAR` files work too.
- Selenium Wire, BrowserMob Proxy, Fiddler, Charles, OWASP ZAP (Export > HAR).

Entries are grouped into pages by the HAR's `pages` list, then split at each top-level
navigation (`Sec-Fetch-Dest: document`), so one Playwright tab that went from the sign-in page to
the app is two pages. Without a `pages` list, each top-level document starts a page. A
resource's type comes from Chrome's `_resourceType`, then `Sec-Fetch-Dest`, then the MIME type.

What runs on a recording: `security` (headers, cookies from `Set-Cookie`, TLS when the HAR
has Playwright's `_securityDetails`, mixed content, CORS, and the forms, password fields and
`<meta>` CSP read from the document's HTML), `sensitive` (URLs, cookies, API bodies, hidden
inputs and attributes in the HTML), `leaks` (headers and bodies) and `persistence` (addresses,
Referer, cacheable responses with personal data).

What does not: `a11y`, `overshare` (it compares API fields with what the page shows, which a
recording does not have), `formats` and `layout`. The report lists them under "Not run". A page
built by script after load has fewer forms and fields in its HTML than the live scan would see,
and console messages and storage are not in HAR files. Certificate expiry is judged as of when
the HAR was recorded.

## Options

```
--out DIR            where the reports go (default pneumatic-watch-report)
--scans LIST         comma-separated scans, or all
--fail-on SEVERITY   exit 1 at or above info, low, medium or high
--only PREFIX        only pages whose address starts with PREFIX (repeatable)
--sensitive FILE     personal-data patterns (see README "Sensitive data scan")
--wait SECONDS       --cdp: how long to wait for the browser (default 60)
--quiet-ms MS        --cdp: network quiet before a scan (default 1500)
--no-hold            --cdp: do not pause new pages to record them from their start
--no-print           do not print findings as they are found
```

Exit codes: 0 nothing over the gate, 1 findings over the gate, 2 could not run.

## From Rust

```rust
use pneumatic::watch::{self, WatchOptions};
use pneumatic::{Driver, LaunchOptions, har, recorded, ScanOptions};

// sidecar
let driver = Driver::connect("http://127.0.0.1:9222", LaunchOptions { blazor_hook: false, ..Default::default() }).await?;
let stop = async { let _ = tokio::signal::ctrl_c().await; };
let report = watch::watch(&driver, "cdp", WatchOptions::default(), stop).await?;

// HAR
let pages = har::load("session.har".as_ref())?;
let report = watch::report_for_recorded("har", &pages, &recorded::SUPPORTED, &ScanOptions::default(), None);
```

`examples/watch_sidecar.rs` runs the sidecar against the fixture app in a real browser and
checks what it finds.
