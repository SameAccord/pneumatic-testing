# Porting from Playwright

Playwright tests (Python, JavaScript or TypeScript) port to pneumatic's Rust API and the
`pneumatic_test` runner. `pneumatic-codegen --convert` does most of the work for recorded
scripts. This page covers the converter, how Playwright calls map to Rust, and what differs.

No `playwright install` step: pneumatic uses the Chrome or Microsoft Edge already installed
on the machine (or the Chromium Playwright already downloaded, if any).

## 1. Convert with pneumatic-codegen

```
cargo build --release --bin pneumatic-codegen
pneumatic-codegen --convert tests/test_login.py --base-url http://127.0.0.1:8099 --out tests/login.rs
pneumatic-codegen --convert e2e/login.spec.ts --out tests/login.rs
pneumatic-codegen --convert recorded.side --out tests/recorded.rs
```

`--convert` reads a script written by `playwright codegen` (Python sync, async or pytest,
JavaScript or TypeScript, test runner or library style) or a Selenium IDE project (`.side`) and
writes a Rust test file for `pneumatic_test`. No browser is opened. Each `def test_...` or
`test('...')` becomes an `async fn`; a library script (`def run(playwright)` or
`(async () => {...})()`) becomes one test named after the file. `--test NAME` converts one test.

Steps it cannot translate (`expect(page).to_have_url`, `to_have_count`, popups, `page.mouse`,
anything using a variable) become `// TODO:` comments holding the original line, and the command
lists them when it finishes, so a review finds every gap. With `--base-url`, addresses under it
are written relative (`t.goto("/login")`), so the test runs against the runner's `--base-url`.
Passwords and values that look like personal data become `PNEUMATIC_SECRET` environment variable
reads. The README's "Converting Selenium IDE and Playwright tests" section lists every supported
call.

Locators become pneumatic selector strings:

| Playwright | pneumatic |
|---|---|
| `get_by_role("button", name="Save")` | `role=button[name=Save]` |
| `get_by_role("link", name="Help", exact=True)` | `role=link[name="Help"]` |
| `get_by_role("checkbox", checked=True)`, `pressed=`, `expanded=`, `selected=`, `disabled=` | `role=checkbox[checked]`, `role=button[pressed=false]`, `role=checkbox[checked=mixed]`; or `by_role("button").pressed(true)` |
| `get_by_label("Email")` / `exact=True` | `label=Email` / `label="Email"` |
| `get_by_text(re.compile("total", re.I))` | `text=/total/i` |
| `get_by_placeholder("Record ID")` | `placeholder=Record ID` |
| `get_by_test_id("go")` | `testid="go"` |
| `locator("tr").filter(has_text="Paid").first` | `tr >> has-text=Paid >> nth=0` |
| `frame_locator("#pay").get_by_label("Card")` | `#pay >> enter-frame >> label=Card` |

Then add the file as a test target and run it (the package is `pneumatic-runner`; in code it is
`pneumatic_test`):

```toml
# Cargo.toml
[dev-dependencies]
pneumatic-runner = "0.1"
anyhow = "1"

[[test]]
name = "login"
harness = false
```

```
cargo test --test login -- --base-url http://127.0.0.1:8099 --browser msedge
```

To record a new test instead, `pneumatic-codegen URL --out tests/recorded.rs` opens a browser
window and writes the Rust test as you click and type.

## 2. Before and after

```python
# Playwright
from playwright.sync_api import Page, expect

def test_search(page: Page):
    page.goto("/")
    page.get_by_label("Username").fill("qa.user")
    page.get_by_role("button", name="Sign in").click()
    page.get_by_label("Record number").fill("REC-0042")
    page.get_by_role("button", name="Search").click()
    expect(page.locator("#result .name")).to_have_text("Example, Alice")
```

```rust
// pneumatic: tests/search.rs
use pneumatic_test::{TestContext, expect};

async fn test_search(t: TestContext) -> anyhow::Result<()> {
    let page = t.goto("/").await?;                    // relative to --base-url
    page.fill("label=Username", "qa.user").await?;
    page.click("role=button[name=Sign in]").await?;
    page.fill("label=Record number", "REC-0042").await?;
    page.click("role=button[name=Search]").await?;
    expect(&page, "#result .name").to_have_text("Example, Alice").await?;
    Ok(())
}

pneumatic_test::main!(test_search);
```

There are no locator objects: each action takes a selector string and auto-waits on it.
`pneumatic::{by_role, by_label, by_text, by_placeholder, by_test_id}` build the same strings
(`by_role("button").name("Save").exact()`), and `>>` chains steps (`#orders tr >> nth=0`).

## 3. Runner options

| pytest-playwright / Playwright Test | pneumatic_test (after `cargo test --test NAME --`) |
|---|---|
| fixtures `page`, `context`, `browser` | `t.page().await?` (a fresh context per test), `t.new_page()`, `t.driver()` |
| `--browser chromium`, `--browser-channel msedge` | `--browser chrome` / `msedge` / `chromium` / `chromium-headless-shell` |
| `--headed` | `--headed` |
| `--base-url URL` | `--base-url URL` (or `PNEUMATIC_BASE_URL`), used by `t.goto("/path")` and `t.url("/path")` |
| `--tracing retain-on-failure` | `--trace retain-on-failure` (also `on`, `off`, `on-first-retry`) |
| `--screenshot only-on-failure` | `--screenshot only-on-failure` |
| `--output test-results` | `--output test-results` |
| `-n 4` (pytest-xdist), `--workers 4` | `--workers 4` |
| `--reruns 2`, `--retries 2` | `--retries 2`; a pass on retry is reported as flaky |
| `-k expr`, `--grep` | `--grep REGEX`, `--tag TAG`, or a name filter as with `cargo test` |
| `storage_state` | `--storage-state FILE` (Playwright's storage-state files load as they are) |
| `--junitxml`, the HTML reporter | `--junit PATH`, `--html PATH`, `--json PATH` |
| `--shard 1/4`, `npx playwright merge-reports` | `--shard 1/4` with `--json`, then `pneumatic-merge-reports DIR --html ...` |
| `playwright.config.ts` | `pneumatic.toml`: the same options by their command-line names |
| `projects: [...]` | `[[project]]` tables in `pneumatic.toml`; `--project NAME` |
| setup project + `storageState` per role | `Runner::role("nurse", sign_in)`, then `Test::role("nurse")`, a project's `role`, or `t.page_as("nurse")` |
| `test.step(...)` | `t.step("Sign in", async { ... }).await?` |
| `expect.soft(...)` | `t.soft(expect(&page, sel).to_have_text(..)).await` |
| a loop that defines one test per row | `pneumatic_test::data::each_csv("name", "rows.csv", f)` (or `each_json`, `each`) |
| `--project firefox` | `--browser firefox` or a project with `browser = "firefox"`; tests use `t.any_page()` |

New in the runner: `--scans security,sensitive,overshare,leaks,a11y` (or `all`) runs passive
scans on every page a test opened, after the test, and `--fail-on high` fails a test with
findings at or above that severity. `--patterns FILE` adds your own personal-data formats. On
failure the HTML report links the trace and a screenshot. `cargo test --test NAME -- --help`
lists every option.

## 4. Mapping the API

`page` below is the `Arc<Tab>` from `t.page()` or `t.goto(..)`; every call is `async` and ends
in `.await?`. `State`, `MouseButton`, `DialogAnswer`, `Route` and `TextMatch` come from
`pneumatic` (re-exported as `pneumatic_test::pneumatic`).

| Playwright | pneumatic |
|---|---|
| `page.goto(url)`, `reload()`, `go_back()`, `go_forward()` | `page.goto(url)`, `page.reload()`, `page.back()`, `page.forward()` |
| `page.url`, `page.title()` | `page.url()`, `page.title()` |
| `locator(sel).click()`, `dblclick()`, `click(button="right")` | `page.click(sel)`, `page.dblclick(sel)`, `page.right_click(sel)` |
| `fill(value)`, `clear()` | `page.fill(sel, value)`, `page.fill(sel, "")` |
| `press_sequentially(text, delay=)` | `page.type_text(sel, text, Duration::from_millis(50))` |
| `locator(sel).press("Enter")`, `keyboard.press("Control+A")` | `page.press_on(sel, "Enter")`, `page.press("Control+A")` |
| `check()`, `uncheck()`, `set_checked(b)` | `page.set_checked(sel, true)` / `false` |
| `select_option("open")` | `page.select_option(sel, &["open"])` |
| `hover()` | `page.hover(sel, None)` |
| `drag_to(target)` | `page.drag_to(source, target, &Default::default())` |
| `set_input_files("a.csv")` | `page.set_input_files(sel, &[PathBuf::from("a.csv")])` |
| `set_input_files({"name":, "mimeType":, "buffer":})` | `page.set_input_file_payloads(sel, &[FilePayload::new("a.csv", "text/csv", bytes)])`; paths and payloads together with `page.set_input_files_from(sel, &[InputFile::from(path), payload.into()])` |
| `text_content()`, `all_text_contents()` | `page.text(sel)`, `page.all_texts(sel)` |
| `input_value()`, `get_attribute(name)` | `page.input_value(sel)`, `page.attribute(sel, name)` |
| `count()`, `is_visible()` | `page.count(sel)`, `page.is_visible(sel)` |
| `wait_for_selector(sel)`, `locator.wait_for()` | `page.wait_for(sel, State::Visible)` |
| `evaluate(js)`, `wait_for_function(js)` | `page.evaluate(js)`, `page.wait_for_function(js)` |
| `mouse.move`, `down`, `up`, `wheel` | `page.mouse_move(x, y, steps)`, `page.mouse_down(MouseButton::Left)`, `page.mouse_up(..)`, `page.mouse_wheel(dx, dy)` |
| `wait_for_response(url)`, `expect_response(url)` | `page.wait_for_response(pattern, timeout)`, `page.expect_response(pattern, page.click(sel))` |
| `expect_popup()` | `t.driver().await?.expect_popup(&page, page.click(sel))` returns the result and the new `Tab` |
| `expect_dialog()`, `page.on("dialog", ...)` | `page.expect_dialog(DialogAnswer::accept(), page.click(sel))`, `page.set_dialog_handler(Some(DialogAnswer::dismiss()))` |
| `page.route(url, ...)` | `page.route(Route::new(url)?.fulfill_json(200, &json))`, `.abort()`, `.handler(\|req\| ...)` |
| `page.route_from_har(path, url=, not_found=, update=)` | `page.route_from_har(path, HarOptions::default().url("**/api/**").not_found(NotFound::Fallback).update(true))`; keep the returned `HarReplay` alive (it writes the file when dropped in update mode, or `har.save().await?`) |
| `page.route_web_socket(url, handler)` | `page.route_web_socket("**/hub*", \|ws\| { ws.on_message(..); ws.send(..) })`; `ws.connect_to_server()` returns the `WebSocketServer` to proxy, watch or change messages; `pneumatic::websocket::signalr` builds and splits SignalR JSON records |
| `page.on("request")`, `"response"`, `"requestfinished"`, `"requestfailed"` | `page.on_request(\|r\| ..)`, `on_response`, `on_request_finished`, `on_request_failed` (each returns a `Listener`; `.remove()` stops it), or `page.network_events()` as a `Stream` |
| `context = browser.new_context(record_video_dir=...)`, `video="retain-on-failure"` | `page.start_video(VideoOptions::new(dir, name))`, then `page.stop_video(VideoMode::RetainOnFailure.keep(passed))` (an MJPEG `.avi`) |
| `context.storage_state(path=)` | `page.storage_state().await?.save(path)?` |
| `set_viewport_size(...)`, `context.set_offline(True)`, `page.clock` | `page.set_viewport(w, h, 1.0, false)`, `page.set_offline(true)`, `page.clock()` |
| `screenshot(full_page=True)` | `page.screenshot(true)` (PNG bytes) |

Assertions retry until they pass or time out (5 seconds by default), as in Playwright:

| Playwright | pneumatic |
|---|---|
| `expect(locator).to_have_text("x")` | `expect(&page, sel).to_have_text("x")` |
| `to_contain_text`, `to_have_value`, `to_have_values`, `to_have_count`, `to_have_attribute`, `to_have_class`, `to_contain_class` | same names on `expect(&page, sel)` |
| `to_be_visible`, `to_be_hidden`, `to_be_enabled`, `to_be_disabled`, `to_be_editable`, `to_be_checked`, `to_be_focused`, `to_be_empty`, `to_be_attached` | same names |
| `not_to_be_visible()` | `expect(&page, sel).not().to_be_visible()` |
| `expect(..., timeout=5000)` | `expect(&page, sel).timeout(Duration::from_secs(5))` |
| `re.compile("Total.*")` | `TextMatch::regex("Total.*")?`; `TextMatch::contains("x")` for a substring |
| `expect(page).to_have_title(..)`, `to_have_url(..)` | `pneumatic_test::expect_page(&page).to_have_title(..)`, `.to_have_url(..)` |
| `to_have_screenshot("name.png")` | `expect(&page, sel).to_have_screenshot("name.png", &Default::default())` |
| `to_match_aria_snapshot("""- heading "Ward" ...""")` | `expect(&page, sel).to_match_aria_snapshot("- heading \"Ward\" [level=1]")`; from a file: `.to_match_aria_snapshot_file("name", &AriaSnapshotOptions::default())`; `locator.aria_snapshot()` is `page.aria_snapshot(sel)` |

## 5. What differs

| Playwright | pneumatic | Why |
|---|---|---|
| Chromium, Firefox, WebKit | Chrome, Edge, Chromium and the headless shell; Firefox (WebDriver BiDi) and WebKit (classic WebDriver through `WebKitWebDriver`, `WPEWebDriver` or `safaridriver`), in the runner through `t.any_page()` (no traces, scans, mocks or roles there yet). Playwright's WebKit is its own patched build, headless on every OS; pneumatic uses the stock WebKitGTK or WPE on Linux (WebKitGTK needs a display, such as `xvfb-run`) and Safari on macOS, and none on Windows. No iPad or iPhone Safari | Chrome and Edge first |
| locator objects | selector strings, one per call | |
| `page.goto()` returns a `Response` | returns `()` | check with `expect_page(&page).to_have_url(..)`, `page.wait_for_response(..)` or the scans |
| `page.on("dialog", handler)` | the answer is set **before** the dialog opens | dialogs are answered the moment they open; with no answer set they are dismissed (`beforeunload` is accepted) |
| closed shadow roots | not searched (open ones are) | same as Playwright |
| `page.on("request")` handlers get a `Request` object with methods | handlers get plain structs (`RequestEvent`, `ResponseEvent`, ...); bodies with `page.response_body(id)` | printing an event masks values that look like personal data |
| `to_match_aria_snapshot` files in `*-snapshots/*.aria.yml` | `__screenshots__/<name>.aria.yml`, updated by `--update-snapshots` like screenshots | |
| `record_video_dir` makes WebM | `.avi` (Motion JPEG, 10 frames a second by default); the runner records with `--video off\|on\|retain-on-failure` (Chrome and Edge) | no video encoder dependency |
| WebSockets in a document answered by `page.route(..).fulfill(..)` | Chrome and Edge refuse real WebSockets from such a document (unrouted ones and `connect_to_server()`); fully mocked sockets still work | browser behaviour, seen in Chrome and Edge 159 |
| `expect_download()` then `save_as(...)` | `Driver::download(ctx, dir, timeout, \|\| page.click(sel))` returns the saved file | the click and the wait are one call |
| `to_have_screenshot` baselines in `*-snapshots/` | baselines in `__screenshots__/` (`PNEUMATIC_SNAPSHOT_DIR` moves it); accept new looks with `--update-snapshots` or `PNEUMATIC_UPDATE_SNAPSHOTS=1` | |

Additions with no Playwright equivalent: column checks (`expect_column(&page, table, header)`
with `to_match_format`, `to_be_sorted`, `to_have_values`), layout rules, PDFs checked against the
page, tables compared with SQL Server rows, the reason a timeout happened (`page.last_timeout()`;
timeout errors end with `Likely cause: ...`) and memory-aware workers. See "Data checks", "Why a
timeout happened" and "Memory-aware workers" in the README.
