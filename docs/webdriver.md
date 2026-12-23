# Selenium and other WebDriver clients: `pneumatic-webdriver`

`pneumatic-webdriver` is a W3C WebDriver server (the classic HTTP protocol) backed by pneumatic.
An existing Selenium suite runs on it unchanged: point its `Remote` driver at the server
instead of a chromedriver or a Grid. It drives Chrome and Edge, like the rest of pneumatic.

```powershell
cargo build --release --bin pneumatic-webdriver
.\target\release\pneumatic-webdriver.exe --port 4444
```

```python
from selenium import webdriver

driver = webdriver.Remote("http://127.0.0.1:4444", options=webdriver.ChromeOptions())
driver.get("https://app.example.test/")
```

Any WebDriver client works the same way: Java `new RemoteWebDriver(new URL("http://127.0.0.1:4444"), new ChromeOptions())`,
C# `new RemoteWebDriver(new Uri("http://127.0.0.1:4444"), new ChromeOptions())`, JavaScript
`new Builder().usingServer("http://127.0.0.1:4444").forBrowser("chrome").build()`. Use
`EdgeOptions` (or `browserName: "MicrosoftEdge"`) for Edge. The old `/wd/hub` prefix is accepted.

Each session launches its own browser with a throwaway profile, and Delete Session (`quit()`)
closes it and removes the profile, as with chromedriver. There is no idle timeout: a client that
stops without `quit()` leaves its browser open until the server ends.

## How it behaves differently from chromedriver

- **Clicks, typing and clear wait for their element**, like Playwright and the rest of
  pneumatic: visible, enabled, not moving and not covered (a loading overlay, a Blazor
  reconnect dialog) before acting. chromedriver fails at once with "element click intercepted"
  or "element not interactable". The wait is 5 s by default; set it per session with the
  `pneumatic:options` capability (`{"actionTimeout": 0}` gives chromedriver's fail-at-once behaviour)
  or for the whole server with `--action-timeout`. Finding elements still follows the implicit
  wait (0 by default), as the spec says.
- **Commands wait for a navigation in progress.** When a click or a key starts loading a new
  page, the next command waits for it to load (up to the page load timeout), so
  `link.click(); driver.title` reads the new page. A navigation a page starts later on its own
  (a `setTimeout` redirect) is not waited for: use `WebDriverWait`, as you would anyway.
- **Back and Forward** go to the previous or next entry of the page's history and wait until it
  is current and loaded, which also covers pages restored from the back-forward cache.
- **Dialogs are answered as they open** (see Not supported yet).

## Capabilities

| Capability | |
|---|---|
| `browserName` | `chrome`, `msedge` / `MicrosoftEdge`, `chromium`, or a channel name such as `chrome-beta`. Anything else (`firefox`) is "session not created". Empty: auto-detect, like the rest of pneumatic. |
| `goog:chromeOptions` / `ms:edgeOptions` | `args` are passed to the browser (`--headless`, `--headless=new` and `--window-size=W,H` are understood; `--user-data-dir` and `--remote-debugging-port` are ignored with a warning). `binary` picks the browser executable. `debuggerAddress` (`127.0.0.1:9222`) attaches to a browser that is already running instead of launching one; quitting then leaves it running. |
| `acceptInsecureCerts` | Ignore certificate errors. |
| `timeouts` | `implicit`, `pageLoad`, `script`, as Set Timeouts. |
| `unhandledPromptBehavior` | `accept` or `accept and notify`: dialogs are accepted. Anything else: dismissed. |
| `pageLoadStrategy` | Accepted and echoed; navigation always waits for the load event (`normal`). |
| `pneumatic:options` | `actionTimeout` (ms, see above), `headless` (true/false). |
| `platformName` | Must match this machine if given. |

The returned capabilities carry `browserVersion` and, under the vendor key, the browser's
DevTools address (`debuggerAddress`).

Server flags: `--port` (default 4444), `--host` (default 127.0.0.1), `--browser CHANNEL` (every
session uses this browser, whatever the client asks), `--headless` (every session headless),
`--action-timeout MS`. Browsers open a window unless the session or the server asks for
headless, as with chromedriver; on a build server pass `--headless`.

## Supported commands

| Area | Commands |
|---|---|
| Sessions | New Session, Delete Session, Status, Get/Set Timeouts |
| Navigation | Navigate To, Get Current URL, Back, Forward, Refresh, Get Title, Get Page Source |
| Windows | Get Window Handle(s), Switch To Window (pop-ups and `target=_blank` links included), New Window (always a tab), Close Window (the session ends with its last window), Get/Set Window Rect, Maximize, Minimize, Fullscreen |
| Frames | Switch To Frame (by index, by element, `null`), Switch To Parent Frame. Same-origin frames only. |
| Elements | Find Element(s) and Find Element(s) From Element with `css selector`, `xpath`, `link text`, `partial link text`, `tag name` (Selenium turns `By.ID`, `By.NAME` and `By.CLASS_NAME` into CSS). Get Active Element, Get Shadow Root and Find Element(s) From Shadow Root (CSS). Is Selected, Is Enabled, Is Displayed, Get Attribute, Get Property, Get CSS Value, Get Text, Get Tag Name, Get Rect, Get Computed Role, Get Computed Label |
| Interaction | Element Click (an `<option>` is selected without a mouse event, so Selenium's `Select` works), Element Clear, Element Send Keys (Selenium's `Keys`, held modifiers, file inputs) |
| Uploads | Selenium's `se/file` (the client zips a local file and the server unpacks it to a session folder, removed when the session ends), so `file_input.send_keys(path)` works as on a Grid |
| Scripts | Execute Script, Execute Async Script: elements in arguments and results, the script timeout, page errors as "javascript error" |
| Cookies | Get All Cookies, Get Named Cookie, Add Cookie, Delete Cookie, Delete All Cookies |
| Actions | Perform Actions and Release Actions for the mouse (move to a point, from the pointer or an element; press and release), keys (with held modifiers) and the wheel |
| Output | Take Screenshot, Take Element Screenshot, Print Page (headless; print options are ignored) |

Errors come back in the spec's shape (`{"value": {"error", "message", "stacktrace"}}`) with
its codes and HTTP statuses: `no such element`, `stale element reference` (the element was
removed, or the page navigated), `element click intercepted` (another element covers it when
the action timeout runs out), `element not interactable`, `invalid element state`,
`invalid selector`, `no such frame`, `no such window`, `no such cookie`, `invalid cookie domain`,
`javascript error`, `script timeout`, `timeout`, `invalid argument`, `invalid session id`,
`session not created`, `unknown command` (404) and `unknown method` (405).

## Not supported yet

- **Alerts.** pneumatic answers each JavaScript dialog the moment it opens (dismissed, or
  accepted with `unhandledPromptBehavior: accept`), so the page never blocks, but
  `switch_to.alert` finds no alert ("no such alert") and a test cannot choose the answer per
  dialog or type into a `prompt`.
- **Cross-origin frames** (a payment form from another site): switching into them is "no such
  frame". Same-origin frames, nested ones too, work.
- **Actions, partly**: a pointer press is always a single click (two presses do not make a
  `dblclick`), held keys do not modify pointer presses (Ctrl+click), pen and touch pointers act
  as the mouse, and every source's actions run one after the other within a tick.
- **Selenium Manager and the local drivers** (`webdriver.Chrome()`): they start chromedriver;
  use `webdriver.Remote` with this server.
- **WebDriver BiDi** (`webSocketUrl`, Selenium's BiDi and CDP helpers such as `se:cdp`), which is
  also the road to Firefox. Planned after this.
- `pageLoadStrategy` `eager` and `none` (treated as `normal`), the `proxy` capability, Chrome
  `extensions`, `prefs` and `mobileEmulation` (ignored), Grid file downloads, Print options.
- Get Element Text follows `innerText` of a visible element rather than the full WebDriver
  text algorithm: whitespace can differ slightly in unusual layouts.

## Security

A WebDriver server starts browsers and runs any script the client sends. On this machine alone
the client may also name the browser's binary. A server started with `--browser` or for other
machines (`--allow-remote`) refuses that, and switches that start other programs, unless
`--allow-client-binary` is given. `pneumatic-webdriver` listens on 127.0.0.1 only unless started with `--host` and
`--allow-remote`. It refuses requests that carry an `Origin` header (a web page's
`fetch` to localhost) and, on loopback, requests whose `Host` is not a loopback name (DNS
rebinding), so a page open in any browser on the machine cannot drive it.

## Checking it

`examples/webdriver_signin.rs` is a WebDriver client that sends the same plain W3C WebDriver
HTTP requests Selenium sends. It signs in to the fixture app, searches a record through the
page's loading overlay, and goes through windows, pop-ups, frames, an upload, cookies,
screenshots, scripts, keys, actions and the expected errors:

```powershell
cargo run --example fixture_server -- 127.0.0.1:8099
cargo run --bin pneumatic-webdriver -- --port 4444
cargo run --example webdriver_signin
```

`WD_BROWSER=msedge` runs it on Edge, `WD_HEADLESS=1` headless; `WD_URL`, `FIXTURE_URL` and
`WD_ARGS` (more browser flags) change the rest. Its upload sends a local path to the file input,
so Selenium's `se/file` route is covered by unit tests only. CI runs it on Chrome and Edge, on
Windows and Ubuntu. The routing, capability matching, error mapping, key codes, HTTP
handling and the upload unzip have unit tests (`cargo test --lib webdriver`).
