# Troubleshooting

Where to look when tests time out, crash, flake or run out of memory.

## Start with the machine: `pneumatic-doctor`

```
cargo build --release --bin pneumatic-doctor
pneumatic-doctor --browser msedge --url https://app.example.test/
```

It prints the browsers installed and their versions, Chrome and Edge **policies that block
automation** (and what to set instead), whether the app's address is blocked by `URLBlocklist`,
proxy settings, whether the browser really starts headless over DevTools, write access and free
space in the output and temp folders, and whether Windows OCR is available. It exits 1 when a check
fails, so a pipeline can run it before the tests. `--json` is for scripts, `--no-launch` skips
starting a browser, and `pneumatic-doctor policies` lists policies only.

More for managed machines (policies, Windows and Entra ID sign-in, offline install):
[docs/locked-down-machines.md](https://github.com/SameAccord/pneumatic-testing/blob/main/docs/locked-down-machines.md).

## "Why did this time out?"

When an action, wait, assertion, navigation or whole test times out, Pneumatic looks at the page and
the machine at that moment and names the likely cause:

```
waiting for #save to be visible: timed out after 5000 ms
Likely cause: Blazor reconnecting: the reconnect dialog is showing; requests still in flight: POST https://app.example.test/api/orders (4800 ms)
```

| Cause | What it means |
|---|---|
| `page_unresponsive` | the page didn't answer a trivial script within a second |
| `blazor_disconnected`, `blazor_reconnecting`, `blazor_error` | the Blazor circuit was closed, reconnecting, or showing its error bar |
| `requests_in_flight` | requests older than a second with no answer yet (addresses masked) |
| `low_memory`, `high_cpu` | under 500 MB free or over 95% in use; CPU over 90% |
| `slow_navigation` | a `goto`, `reload` or `back` didn't reach the load event |
| `element_missing`, `element_hidden`, `element_covered`, `element_disabled`, `element_moving`, `element_detached`, `element_not_editable`, `element_still_present` | what the last auto-wait check said about the target |
| `browser_startup` | the test ran out of time while still getting a browser |
| `test_code` | the time went in the test's own code (a sleep, a query, a lock) |

You'll find the cause in the error itself, in `test-results/<test>/timeout.json`, in the trace, as
"Why it timed out" in the HTML report, as a `timeout_cause` property in JUnit, as a count for the
whole run, and from pneumatic-mcp's `timeout_cause` tool. **A cause is a lead, not proof**: "low
memory" means memory was low when the timeout fired, which is worth checking on the server.

### Random timeouts on a test server

If tests time out at random, first check whether the server is near its memory limit or swapping
while they run (`vmstat 1`, Task Manager or your monitoring). If memory looks fine, the usual
suspects are slow first renders (SignalR reconnects), clicks landing on overlays, and tests sharing
state. Auto-wait and the [[Blazor wait|Locators-and-OCR]] deal with the first two.

## Crashes and error kinds

A crashed tab, a closed tab, or a browser that exited or lost its connection ends the running call
**at once** with an error that says so, instead of waiting out the timeout. Every error has a kind
you can match on:

```rust
use pneumatic::{ErrorExt, ErrorKind};
match tab.click("#save").await {
    Err(e) if e.kind() == ErrorKind::Timeout => { /* pneumatic::diagnosis_of(&e) says why */ }
    Err(e) if e.kind().tab_is_gone() => { /* open a new tab, or a new browser */ }
    r => r?,
}
```

Kinds: `Timeout`, `TabCrashed`, `TabClosed`, `BrowserGone`, `Unresponsive` (frozen, not crashed),
`Launch`, `Navigation`, `Selector`, `PageScript`, `Protocol`, `Other`. A frozen browser is detected
by probing: `LaunchOptions::freeze_timeout` (default 20 s).

## Running out of memory

**Memory-aware workers** (on by default) start fewer workers when free memory is low, and hold back
new tests until memory frees up:

| Setting | Runner | Environment | Default |
|---|---|---|---|
| on or off | `--memory-aware on\|off` | `PNEUMATIC_MEMORY_AWARE` | on |
| memory to keep free | `--min-free-mb N` | `PNEUMATIC_MIN_FREE_MB` | 1024 |
| memory per worker | `--worker-mb N` | `PNEUMATIC_WORKER_MB` | 500 |
| longest pause before a test | `--memory-wait S` | `PNEUMATIC_MEMORY_WAIT_S` | 120 |

The run prints why it chose its worker count, for example
`2 of 8 workers: 2048 MB free, 1024 MB kept free, 500 MB per worker`. Measure your own per-worker
figure from the memory report and set it from that.

**Shared browsers:** `--browsers 1 --workers 4` runs four tests at once in one browser, each in its
own isolated context. A crashed browser is relaunched, and `--recycle-after 50` or
`--browser-max-mb 1500` replace one that has served too long or grown too big. See also the
[[low-memory profile|Configuration]].

## Leftover browsers

`Driver::close` (and dropping a `Driver`) kills the whole browser tree. If a runner was killed, the
next pneumatic-mcp start cleans up after it, and `cleanup_browsers` (MCP) or
`watchdog::cleanup_leftovers` (Rust) finds and ends browsers left by dead runs (`dry_run` lists
them first). The resource watchdog also records peak memory, process count and CPU per test.

## Flaky tests

The runner keeps a history in `.pneumatic_test/history.json` and labels each test over its last 30
runs:

| Label | Rule |
|---|---|
| `new` | fewer than 3 runs |
| `broken` | the last 3 runs all failed |
| `flaky` | passed on retry at least twice, or a flake score of 10% or more |
| `stable` | otherwise |

Flaky and broken tests get a `history:` note, tests that took more than twice their usual time get
a `slower than usual` note, and `test-results/flaky.md` has the whole table for a CI summary. To hunt
flakes on purpose, run a suite many times into one history file and gate on it:

```
pneumatic-flake-gate --history .pneumatic_test/history.json --max-rate 0
```

Then park the flaky ones with [[quarantine|Self-healing-and-redesign]] while you fix them, or file a
known issue if the failure is real.

## When the app goes down mid-run

Without help, one outage turns into hundreds of failures. The **breaker** counts failures that look
like the app or the machine (connection refused, 502, 503, 504, a dead browser). At `--breaker N` in a
row (default 5) it asks `--health-url`; if that fails too, no new tests start and the rest are
reported as `blocked`, with the reason. Details:
[docs/reliability.md](https://github.com/SameAccord/pneumatic-testing/blob/main/docs/reliability.md).

Related: `--resume` finishes a run that died part-way, `--heartbeat FILE` (and `--zabbix-server`) is
a dead-man's switch for scheduled runs, and `--test-data FILE` tracks and cleans up records tests
create.

## Looking at a failure yourself

- **Traces:** with `--trace retain-on-failure` (the default), each failed test keeps a folder with
  `index.html`, a static viewer that opens in any browser: steps on the left, screenshot, outline,
  network and console on the right. Screenshots in traces **are not masked**, so keep trace folders
  out of git.
- **Hold the browser open:** `PNEUMATIC_DEBUG_HOLD=600` keeps a failing test's browser open and
  prints the DevTools address.
- **Let an agent look:** pneumatic-mcp's `test_debug` runs one failing test and hands its live page
  to the browser tools.
