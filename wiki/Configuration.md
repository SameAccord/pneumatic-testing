# Configuration

Where Pneumatic's settings live: the `pneumatic.toml` file, environment variables, cargo features
and the low-memory profile.

## `pneumatic.toml`

The runner reads options from a file so a CI line stays short. Every top-level key is a runner option
without its `--` (`workers = 4`, `base-url = "..."`; `base_url` works too). `true` turns a switch on,
and a list repeats the option.

```toml
# pneumatic.toml
base-url = "http://127.0.0.1:8099"
workers = 4
retries = 1
trace = "retain-on-failure"
viewport = "1366x768@1.25"
scans = ["security", "sensitive"]
junit = "test-results/junit.xml"
json = "test-results/results.json"

[[project]]
name = "edge"
browser = "msedge"

[[project]]
name = "chrome-smoke"
browser = "chrome"
tag = ["smoke"]
```

- **Where it's found:** `--config PATH`, then `PNEUMATIC_CONFIG`, then `pneumatic.toml` in the
  current folder or the package folder. `--config none` ignores it.
- **Precedence:** the file, then the project, then the command line (the command line wins).
- **Switches:** only `headed`, `update-snapshots`, `no-sandbox`, `quiet`, `exact` and `list` work as
  `= true` in the file today. Other switches that take no value, such as `--low-memory`,
  `--self-heal`, `--redesign` and `--quarantine`, belong on the command line for now: in the file,
  `low-memory = true` is passed as `--low-memory on`, and the stray `on` becomes a test-name filter.
- **Projects:** each `[[project]]` runs the whole suite again with its own options on top. Results
  are named `test [project]` and grouped by project in JUnit. `--project NAME` runs one.

## Environment variables

| Variable | What it sets |
|---|---|
| `PNEUMATIC_CHANNEL` | browser channel (`chrome`, `msedge`...) |
| `PNEUMATIC_CHROME` | path to a Chrome or Edge binary |
| `PNEUMATIC_FIREFOX`, `PNEUMATIC_WEBKIT_DRIVER`, `PNEUMATIC_WEBKIT_BROWSER`, `PNEUMATIC_LIGHTPANDA` | other engines |
| `PNEUMATIC_BASE_URL` | base URL for `t.goto("/path")` |
| `PNEUMATIC_CONFIG` | where `pneumatic.toml` is |
| `PNEUMATIC_VIEWPORT` | screen size, scaling and zoom, or `native` |
| `PNEUMATIC_PROXY` | send browser traffic through ZAP or Burp |
| `PNEUMATIC_MEMORY_AWARE`, `PNEUMATIC_MIN_FREE_MB`, `PNEUMATIC_WORKER_MB`, `PNEUMATIC_MEMORY_WAIT_S` | memory-aware workers (see [[Troubleshooting|Troubleshooting]]) |
| `PNEUMATIC_SNAPSHOT_DIR`, `PNEUMATIC_UPDATE_SNAPSHOTS=1` | screenshot baselines folder; accept a new look |
| `PNEUMATIC_OCR_LANG`, `PNEUMATIC_OCR_FAST=0`, `PNEUMATIC_OCR_RESCUE=0` | OCR language; turn off fast reading or the second look |
| `PNEUMATIC_OCR_RESCUE_THREADS` | how many word blobs the second look reads at once (default: one per core, up to 8) |
| `PNEUMATIC_MSSQL` | SQL Server connection string (ADO.NET format), for the `mssql` feature |
| `PNEUMATIC_SECRET`, `PNEUMATIC_SECRET_2`... | values recorded tests read instead of passwords and personal data |
| `PNEUMATIC_UPLOAD_DIR` | folder recorded uploads read from |
| `PNEUMATIC_RUN_ID` | run id for test data cleanup (otherwise generated) |
| `PNEUMATIC_COMMIT` | commit stored in the flaky history (CI variables are read too) |
| `PNEUMATIC_DEBUG_HOLD=SECONDS` | keep a failing test's browser open for a person |
| `PNEUMATIC_LOG=debug` | more logging from pneumatic-mcp |
| `PNEUMATIC_LIVE=0` | turn off pneumatic-mcp's live view |

Keep secrets in environment variables or a secret store, never in test files or `pneumatic.toml`.

## Cargo features

| Feature | Adds | Default |
|---|---|---|
| `mcp` | the `pneumatic-mcp` server (and Jira ticket reading for `/qa`) | on |
| `pdf` | reading PDFs in pure Rust | on |
| `ocr` | `ocr=` selectors with Windows OCR (other systems get a clear error) | on |
| `mssql` | SQL Server: lookups, grid compare, database checks, audit log | off |
| `monitor` | `pneumatic-monitor` | off |
| `evidence` | `pneumatic-evidence`: traceability matrix, evidence packages, signed approvals | off |
| `publish` | `evidence` plus publishing to Azure DevOps Test Plans, Xray and TestRail | off |

```
cargo build --release --features mssql
cargo build --release --features monitor,mssql
```

## Low-memory profile

`--low-memory` (runner command line) or `LaunchOptions::low_memory()` (Rust):

- turns on the memory saver (no GPU process, site isolation off),
- caps renderer processes at two,
- shares one browser between all workers (unless you set `--browsers`),
- uses Playwright's `chromium-headless-shell` when installed and no browser is named.

Each test still gets its own fresh context, so cookies and storage stay separate. **What you give
up:** no WebGL (no GPU process), and site isolation off, which is fine for testing your own app but
not for browsing untrusted sites.

Other ways to save memory, smallest change first:

| Option | Effect |
|---|---|
| `--browsers 1 --workers 4` | four tests at once in one browser, each in its own context: the biggest win |
| `--browser chromium-headless-shell` | the smallest Chromium build |
| `--block-images`, `--block-fonts` (pneumatic-mcp) | less decoding and caching |
| `--recycle-after N`, `--browser-max-mb MB` | replace a browser after N tests or past a size |

The runner measures memory on every run and writes `memory.json` and `memory.md` to the output
folder (`--memory-report off` to skip). Details:
[docs/low-memory.md](https://github.com/SameAccord/pneumatic-testing/blob/main/docs/low-memory.md).

## Output folder

By default the runner writes to `test-results/`: the HTML, JUnit and JSON reports you ask for,
traces and screenshots of failures, `timeout.json` for timeouts, memory reports, `flaky.md`, and
`journal.jsonl` (so `--resume` can finish a run that died). Healing and quarantine files live under
`.pneumatic/` and are meant to be committed. Keep `test-results/`, traces and `.auth/` **out** of git:
traces hold unmasked screenshots and `.auth/` holds live session tokens.
