# Writing tests

`pneumatic_test` is a small runner in the spirit of Playwright Test. Each test is an async function
that takes a `TestContext`. The runner gives every test a fresh browser context, runs tests on
parallel workers that share a pool of browsers, retries failures, and writes HTML, JUnit and JSON
reports.

Full reference: [README, "Getting started: the Rust test runner"](https://github.com/SameAccord/pneumatic-testing/blob/main/README.md#getting-started-the-rust-test-runner).
Working suite to copy from: `pneumatic_test/examples/fixture_e2e.rs`.

## A test

```rust
use pneumatic_test::{TestContext, expect};

async fn search_finds_the_record(t: TestContext) -> anyhow::Result<()> {
    let page = t.goto("/").await?;                 // relative to --base-url
    page.fill("label=Username", "qa.user").await?;
    page.click("role=button[name=Sign in]").await?;
    page.fill("label=Record number", "REC-0042").await?;
    page.click("role=button[name=Search]").await?;
    expect(&page, "#result .name").to_have_text("Example, Alice").await?;
    Ok(())
}

pneumatic_test::main!(search_finds_the_record @smoke);
```

Every action waits for its element to be visible, stable, enabled and actually under the pointer
before it acts, so you rarely need an explicit wait. `@smoke` is a tag you can filter on.
Selectors are covered on [[Locators and OCR|Locators-and-OCR]].

## Running

```
cargo test --test e2e -- --base-url http://127.0.0.1:8099 --browser msedge \
    --workers 4 --retries 1 --tag smoke --scans security,sensitive --fail-on high \
    --html test-results/report.html --junit test-results/junit.xml
```

The options you will reach for first:

| Option | What it does |
|---|---|
| `--workers N` | parallel workers |
| `--retries N` | retry failures; a pass on retry is reported as flaky |
| `--timeout SECONDS` | per-test timeout |
| `--tag T`, `--skip-tag T`, `--grep RE`, `--grep-invert RE` | choose tests |
| `--shard I/N`, `--max-failures N`, `--list` | split runs, stop early, list tests |
| `--browser CHANNEL`, `--headed` | which browser, and whether you can see it |
| `--viewport SCREEN` | screen size, scaling and zoom (default `1280x720`) |
| `--base-url URL`, `--storage-state FILE` | context defaults |
| `--trace off\|on\|retain-on-failure\|on-first-retry` | traces (default `retain-on-failure`) |
| `--screenshot off\|on\|only-on-failure`, `--video off\|on\|retain-on-failure` | pictures and video |
| `--scans LIST`, `--fail-on SEVERITY` | passive checks after each test (see [[Checks|Checks]]) |
| `--output DIR`, `--html FILE`, `--junit FILE`, `--json FILE` | where results go |
| `--config PATH`, `--project NAME` | options file and project (see below) |

The rest (memory, shared browsers, history, healing, quarantine) are on
[[Configuration|Configuration]], [[Troubleshooting|Troubleshooting]] and
[[Self-healing and redesign runs|Self-healing-and-redesign]].

## Named steps

Like Playwright's `test.step`. Steps show in the HTML report, JUnit and the trace, a failing step
names itself in the error, and a step that never finished is marked as where the test stopped.
Steps can nest.

```rust
t.step("Sign in", async {
    page.fill("label=Username", "qa.user").await?;
    page.click("role=button[name=Sign in]").await
}).await?;
```

## Soft assertions

Check everything on a screen and report every mismatch at once. A failed `t.soft(...)` is recorded,
the test carries on, and it fails at the end listing each one.

```rust
t.soft(expect(&page, "#status").to_contain_text("Active")).await;
t.soft(expect(&page, "#total").to_have_text("$412.50")).await;
t.soft_check(rows.len() == 12, "12 order rows");
```

## Data-driven tests

One function, one test per row of a CSV or JSON file. Each row gets its own result, retries and
trace, named after its `case`, `name`, `title` or `id` column (`finds_record[REC-0042]`). Use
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

## Sign-in roles

Register how each role signs in. The runner signs in once per run, the first time a test needs the
role, and loads the saved cookies and storage into that test's pages. `Test::role("approver")` or a
project's `role` picks it, and `t.page_as("reviewer")` opens a second, separately signed-in page in
the same test for two-person workflows.

```rust
async fn sign_in_approver(t: TestContext) -> anyhow::Result<()> {
    let page = t.goto("/login").await?;
    page.fill("label=Username", &std::env::var("APPROVER_USER")?).await?;
    page.fill("label=Password", &std::env::var("APPROVER_PASSWORD")?).await?;
    page.click("role=button[name=Sign in]").await?;
    Ok(())
}

fn main() {
    Runner::new(tests![approve_order])
        .role("approver", |t| Box::pin(sign_in_approver(t)))
        .exit();
}
```

- Read credentials from environment variables, never from the test file.
- Saved state goes to `<output>/.auth/<role>.json`. It holds **live session tokens**, so keep the
  output folder out of git (it is in `.gitignore`).
- For single sign-on, `pneumatic-doctor signin --role NAME --url ...` saves a state per role while a
  person signs in. See [locked-down machines](https://github.com/SameAccord/pneumatic-testing/blob/main/docs/locked-down-machines.md).

## Projects and `pneumatic.toml`

`pneumatic.toml` (next to `Cargo.toml`, or `--config PATH`) holds runner options under their
command-line names. Each `[[project]]` runs the suite again with its own options on top. The command
line wins over the file. Details on [[Configuration|Configuration]].

```toml
base-url = "http://127.0.0.1:8099"
workers = 4
retries = 1

[[project]]
name = "edge"
browser = "msedge"

[[project]]
name = "firefox-smoke"
browser = "firefox"
tag = ["smoke"]
```

Tests meant to run in every browser use `t.any_page()` / `t.any_goto(path)`, which return an
`AnyPage` with the calls Chrome, Edge and Firefox share. `t.page()` stays Chrome and Edge only.

## Sharded runs

Run each shard with `--json DIR/results.json`, collect the output folders, then merge:

```
pneumatic-merge-reports all-shards/ --html merged/report.html --junit merged/junit.xml --json merged/results.json --copy-assets
```

## Looking at a failure by hand

Set `PNEUMATIC_DEBUG_HOLD=600` (seconds). A failing test keeps its browser open, prints
`PNEUMATIC_DEBUG_PAUSED` with the DevTools address, and waits for Enter.

## Recording tests

```
cargo run --release --bin pneumatic-codegen -- http://127.0.0.1:8099/ --out tests/recorded.rs
```

A browser window opens and a Rust test is written as you click and type. The file is rewritten
after every step, so closing the window keeps what was recorded.

- A toolbar on the page adds checks: **Text**, **Visible**, **Value** and **Title**. **Text** lets you
  cut the text down to the part that doesn't change (`Saved` out of `Saved at 10:42`).
- Passwords and values that look like personal data become environment variable reads
  (`PNEUMATIC_SECRET`...) instead of literals.
- Drags become `drag_to` or `drag_by`. File picks become `set_input_files`, reading from an
  `UPLOAD_DIR` folder (`fixtures/uploads`, `--upload-dir DIR`, or `PNEUMATIC_UPLOAD_DIR` at run time).
- The toolbar shows in the top frame only, so checks inside an iframe are written by hand.

### Converting Selenium IDE and Playwright tests

```
cargo run --release --bin pneumatic-codegen -- --convert recorded.side --out tests/recorded.rs
cargo run --release --bin pneumatic-codegen -- --convert test_login.py --base-url http://127.0.0.1:8099 --out tests/login.rs
```

`--convert` reads a Selenium IDE project (`.side`) or a `playwright codegen` script (Python sync or
async, pytest, JavaScript or TypeScript) and writes one Rust test per test in the file. Anything it
can't map becomes a `TODO` comment holding the original line, and the command lists them. Moving a
whole Playwright suite: see the
[porting guide](https://github.com/SameAccord/pneumatic-testing/blob/main/docs/porting-from-playwright.md).

## Network mocking

```rust
use pneumatic::route::Route;
tab.route(Route::new("**/api/records/*")?.method("GET")
    .fulfill_json(200, &serde_json::json!({ "name": "Example, Alice" }))).await?;
tab.route(Route::new("**/*.png")?.abort()).await?;
```

A `handler` can decide per request and read the posted body. The browser only pauses requests a
route's pattern can match, and stops intercepting when the last route is gone.

## Other things a test can do

`dblclick`, `right_click`, `drag_to`, `mouse_wheel`, `set_input_files` (or in-memory
`FilePayload`s that never touch disk), `expect_dialog`, `expect_popup`, `expect_response`,
`emulate` (devices, time zone, geolocation), `set_offline`, slow networks
(`set_network(&network("3g")?)`) and a fake clock (`tab.clock()`) that tests a 15-minute idle
sign-out in about a second. Examples are in the README's
[Reference](https://github.com/SameAccord/pneumatic-testing/blob/main/README.md#reference) section.
