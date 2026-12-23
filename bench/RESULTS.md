# Memory results so far

Measured Dec 15, 2026 on a Linux cloud machine with `bench/measure.py`, since replaced by
`examples/measure.rs` (peak over the run,
3 runs each, all within 1 MB of each other). **No browser was running**: this environment does
not allow downloading or starting Chromium, so these numbers cover the driver side only.

| What is running (no browser) | Driver RSS | Driver PSS |
|---|---|---|
| Python Playwright 1.66 (python + its Node driver) | 148 MB (python 30, node 118) | 141 MB |
| Playwright MCP 0.0.87 (node) | 115 MB | 114 MB |
| pneumatic-mcp (this project, release build) | 7 MB | 5 MB |

(The MCP rows exclude the ~12 MB Python test client used then, `bench/mcp_client.py`, since
replaced by the `mcp_client` example, `examples/mcp_client.rs`.)

What this means: the Rust driver saves roughly 110 to 140 MB per test runner process. Chromium
itself is not in these numbers, and it is usually the larger share (a few hundred MB per browser
with a real app open). The full comparison, with Chromium, still needs a run on a machine that
has Chromium; see "Measuring" in the README.

## CPU (Dec 16, 2026, same machine, still no browser)

Driver-side CPU time (user + system), 5 runs each for startup and 3 for the batch; runs varied
by about 0.05 s.

| Run | Python Playwright | Playwright MCP | pneumatic-mcp |
|---|---|---|---|
| Start, connect, shut down | 0.41 s CPU, ~141 MB peak | 0.30 s CPU, ~110-127 MB | under 0.01 s CPU, ~5-7 MB |
| MCP server answering 500 requests | | 0.86 s CPU, ~137 MB | 0.07 s CPU, ~7 MB |

In a real test Chromium does most of the CPU work (layout, JavaScript, painting), and that part
is the same binary either way, so expect the total saving to be much smaller than these ratios.

## After adding the data checks, sessions, tracing and login state (Dec 16, 2026)

pneumatic-mcp now has 28 tools. Measured the same way (release build, no browser, after
initialize and 200 `tools/list` calls, 3 runs): **RSS 8.3 to 8.5 MB, PSS 6.6 to 6.7 MB**, up
from about 7 MB. The binary is 12 MB.

### Tracing overhead (driver side)

`cargo run --release --example trace_bench -- --mode MODE`: a synthetic run of 200 tests x 10
actions pushed through the trace recorder, with a 400-line page outline containing synthetic
personal data per step (so masking does real work), 5 network responses and a console line per action, and
a 60 KB incompressible "screenshot". 3 runs each; runs matched to 0.01 s.

| Mode | CPU (user + sys) | Per action | Peak RSS | Disk |
|---|---|---|---|---|
| off | 0.00 s | 0 | 3.5 MB | 0 |
| on | 0.34 s | 0.17 ms | 7.3 MB | 166 MB (about 0.8 MB per test) |
| on, `--no-screenshots` | 0.30 s | 0.15 ms | 7.2 MB | 48 MB |
| retain-on-failure (all pass) | 0.31 s | 0.15 ms | 6.8 MB | 0 |

Most of the driver CPU is masking the outline. Memory stays flat because each step is written
as it happens. Not measured: Chromium's share (`Page.captureScreenshot` plus one outline
script per action). On a machine with Chromium, compare
`target/release/examples/measure -- target/release/examples/test_flow --trace off` with
`--trace on`.

## Blazor wait, watchdog, locators, reports (Dec 16, 2026, still no browser)

- pneumatic-mcp with 32 tools: RSS 8.9 MB after 200 `tools/list` calls (PSS 7.0 MB); binary 12.4 MB.
- Watchdog cost on this machine (87 processes running): one sample takes about 1.3 ms; a
  250 ms sampler used 0.10 s of CPU over 10 s (1%). pneumatic-mcp samples every 1000 ms by default
  (about 0.25%). A server with more processes costs more per sample, since every process is
  read to find the browser's children.
- Leftover cleanup: a fake "browser" whose runner pid was dead was killed and its profile folder
  removed; one owned by a live process was left alone.
- Blazor hook and locators: `bench/blazor_check.js` loads the fixture's `/blazor` page in jsdom
  with the hook installed first. All 19 checks pass: not ready while prerendered, an early click
  is lost, connected after the handshake, disconnected with the reconnect dialog after the
  server drops the circuit, not connected when the handshake stalls, the error banner seen, and
  the role, label, placeholder and test-id locators resolve.
- Not measured: the Blazor wait and the watchdog against a real Chromium.

## With a browser: Python Playwright vs pneumatic (Dec 16, 2026, Windows 11)

The first comparison with a real browser running. `bench/compare.py` runs one workload on each
setup, on the same browser binary each time, 3 runs each in rotating order, sampling the whole
process tree every 50 ms:

- **playwright-python**: Python Playwright 1.66 (`bench/compare_flow.py`)
- **pneumatic-rust**: the same steps from Rust (`examples/bench_flow.rs`), one flow at a time
- **pneumatic-rust-concurrent**: the same, with each loop's 4 flows run at once in one browser

The run also measured a fourth setup, pneumatic's Python API, which was removed on 2026-12-16;
its columns are left out below.

Workload: start-up to a loaded page; 50 rounds of goto, fill, click, text_content,
input_value, is_visible, evaluate and a 50-row table read on the fixture's `/bench` page (nothing
on it waits), with a screenshot every 5th round; then 2 x 4 sign-in-and-search flows, each in a
fresh context (the fixture's flow has about 2.1 s of deliberate delays). Machine: 16 CPUs, 16 GB.
Browsers: Chrome 159 (new headless) and Playwright's `chrome-headless-shell` build 1223. Memory
is USS (private bytes, nothing double-counted); medians of 3 runs. Raw data:
`python bench/compare.py ...` writes `raw.json` and `summary.md`.

### Chrome 159

| | Python Playwright | pneumatic (Rust) | pneumatic (Rust, concurrent) |
|---|---|---|---|
| Driver memory | 114.9 MB | **5.2 MB** | 5.2 MB |
| Browser memory | 251.9 MB | 190.1 MB | 197.9 MB |
| **Total memory** | **365.8 MB** | **195.3 MB** | 203.1 MB |
| Driver CPU | 2.52 s | **0.36 s** | 0.47 s |
| Browser CPU | 18.17 s | 18.67 s | 15.02 s |
| Wall time | 27.4 s | 24.0 s | **9.5 s** |
| Start-up to first page | 1062 ms | 451 ms | 456 ms |
| One sign-in-and-search flow | 2.72 s | 2.54 s | 2.92 s (4 at once) |

### chrome-headless-shell 1223

| | Python Playwright | pneumatic (Rust) | pneumatic (Rust, concurrent) |
|---|---|---|---|
| Driver memory | 114.5 MB | **5.0 MB** | 5.1 MB |
| Browser memory | 199.3 MB | 146.9 MB | 147.0 MB |
| **Total memory** | **312.0 MB** | **151.8 MB** | 152.0 MB |
| Driver CPU | 2.48 s | 0.36 s | **0.33 s** |
| Browser CPU | 7.50 s | 6.06 s | 6.30 s |
| Wall time | 26.7 s | 23.9 s | **8.5 s** |
| Start-up to first page | 859 ms | 210 ms | 207 ms |
| One sign-in-and-search flow | 2.69 s | 2.58 s | 2.60 s (4 at once) |

### Per action (median ms; Python Playwright / pneumatic Rust)

| Action | Chrome 159 | headless shell |
|---|---|---|
| click | 17.0 / 11.5 | 30.3 / 30.1 |
| fill | 21.4 / 6.8 | 20.4 / 4.4 |
| goto | 21.6 / 21.2 | 14.1 / 13.2 |
| screenshot | 30.6 / 27.4 | 29.9 / 33.2 |
| evaluate | 1.61 / 0.23 | 1.50 / 0.22 |
| text_content | 1.47 / 0.86 | 1.35 / 0.76 |
| input_value | 1.52 / 0.59 | 1.03 / 0.63 |
| is_visible | 1.36 / 0.29 | 0.93 / 0.33 |
| 50-row table read | 1.23 / 0.36 | 1.19 / 0.39 |

### What it shows

- **Memory**: pneumatic's whole run (driver plus browser) uses 47% less than Python Playwright's on
  Chrome and 51% less on the headless shell. The driver is 115 MB for Playwright (Python plus
  its Node driver) and 5 MB from Rust. The browser side is smaller too, because of the launch
  defaults below.
- **Start-up**: 2.3x faster on Chrome, 4x on the shell; launching the browser itself takes
  the same time, the difference is Playwright starting its Node driver.
- **Actions**: calls that only read the page are 1.7x (text_content) to 7x (evaluate) faster,
  since there is no Python-to-Node hop. fill is 3 to 5x faster. click and goto are bound by the browser's frames and match Playwright.
  Screenshots are within a few ms of each other.
- **Whole flows** are bound by the app's own delays (2.1 s of the 2.6 s), so a flow is only 4
  to 7% faster. The big wall-time difference is concurrency: the Rust API runs 4 flows at once in one
  browser in 8.5-9.5 s where one-at-a-time takes 24 s, for the same memory.
- **CPU**: the driver side uses about 7x less. The browser does most of the work and is about the
  same either way.
- **Install**: Python Playwright's package is 119 MB (110 MB of it the Node driver); a Rust test
  binary is about 9 MB. Both use the same browser download.

### Launch defaults and waits changed by this comparison

The first run showed pneumatic's browser using more memory than Playwright's on full Chrome, and
fill and click taking extra animation frames. Fixed before the numbers above (pneumatic Rust, before
-> after):

| Change | Effect |
|---|---|
| `--no-startup-window` | no New Tab Page at start (3 renderers, about 90 MB) |
| `--disable-features=WebUIOmniboxPopup` | no hidden address-bar renderer per context: 4 contexts went from 12 renderers / 318 MB to 5 / 140 MB (Playwright: 9 / 226 MB) |
| `--enable-features=CDPScreenshotNewSurface` | screenshot 47.5 -> 33.2 ms on the shell |
| stability (two animation frames) only for pointer actions | fill 34.7 -> 4.4 ms on the shell, 15.2 -> 6.8 ms on Chrome |
| no mouse move when the mouse is already at the click point | click 49.9 -> 30.1 ms on the shell, 17.8 -> 11.5 ms on Chrome |
| focus emulation on every page (as Playwright) | an opener behind a `target=_blank` pop-up stays visible, so clicks on it do not hang |

Caveats: Windows only so far; CPU is sampled (up to 50 ms per process may be missed, the same
for every setup); and the fixture is a small page, so a heavy real app
moves the browser numbers for everyone.

## Lean flags (Dec 16, 2026, Windows 11)

`LaunchOptions::lean` (on by default) adds `driver::lean_args()` on top of chromiumoxide's own
defaults and the launch flags above: no field-trial config, no service autorun, no search
engine prompt, no `<a ping>`, muted audio, and Translate, optimisation hints and their model
downloads, media router, Lens, autofill server calls, certificate transparency updates, feed
suggestions and native window occlusion turned off. Measured with
`cargo run --release --example lean_overhead -- bench --exe PATH --reps N`: the browser tree's
working set after 4 contexts opened the fixture's /bench page and sat 3 s, then 20 rounds of
fill + click + read, stock flags (`lean: false`) and lean flags in alternating order, medians.

| Browser | Flags | launch ms | first page ms | processes | memory MB | 20 rounds ms |
|---|---|---:|---:|---:|---:|---:|
| chrome-headless-shell 1223 (7 runs) | stock | 121 | 124 | 7 | 407 | 690 |
| | lean | 117 | 129 | 7 | 410 | 680 |
| Chrome 159 (5 runs) | stock | 276 | 185 | 10 | 546 | 313 |
| | lean | 282 | 181 | 10 | 545 | 311 |
| Playwright Chromium 1223 (5 runs) | stock | 278 | 248 | 12 | 626 | 307 |
| | lean | 269 | 238 | 11 | 581 | 284 |

What it shows:

- **The headless shell and branded Chrome**: no measurable change. The shell has none of these
  services built in, and Chrome's big savings were already taken by `--no-startup-window` and
  `WebUIOmniboxPopup` (previous section). The flags stay on there because the services they stop
  start later (Translate and optimisation-hint downloads, certificate transparency updates
  arrive minutes into a run, not in the first 3 s) and because field trials make a run depend on
  which experiments the browser drew.
- **Playwright's Chromium** (a Chrome for Testing build, which ships the field-trial testing
  config): one process and 45 MB less (7%), actions 7% faster.
- The headless shell is still the leanest browser: 7 processes and 407 MB for 4 contexts, against
  10 / 546 MB for Chrome. It is the first choice when headless (`channel::auto_order`).

Other low-overhead changes made at the same time, no numbers needed:

- Interception (`Fetch`) pauses only requests a route's pattern can match (`route::pause_patterns`):
  a route for `**/api/records*` no longer sends every image and script through the driver. Off
  entirely when there are no routes, blocked types or gate, and no `Fetch.disable` round trip
  for a tab that never intercepted.
- Every observation buffer was already capped (responses, requests, console 500; methods 1000;
  in-flight 300; mixed content 200; dialogs and pop-ups `events::MAX_LOG`). Traces now keep page
  outlines, network and console lists for the latest 1000 steps only
  (`trace::TRACE_DETAIL_STEPS`), so a trace left on in a long pneumatic-mcp session stays flat.
- Fake clock: `examples/lean_overhead -- check` runs a 15-minute idle sign-out (15 min + 30 s
  grace) with `idle_check { fake_clock: true }` in 0.86 s on the headless shell, instead of
  15.5 minutes.

## Lightest engine (Dec 16, 2026, Windows 11)

Is there a lighter engine than Chrome's headless shell for pneumatic-monitor's browser checks?
`examples/engine_memory` runs the same flow as a monitor check (sign in, search a record, read
the result, then the Blazor page: wait for the circuit, search again) against the fixture app,
and samples the browser's whole process tree every 50 ms. Images, fonts and media blocked,
`memory_saver` on, as pneumatic-monitor launches it. One warm-up run, then three; median peak with
the range, peak process count, median start time.

| Engine | Peak memory | Processes | Start | Flow |
|---|---|---|---|---|
| chrome-headless-shell 1223 | 201 MB (199-201) | 4 | 354 ms | 3389 ms |
| **chrome-headless-shell, `single_process`** | **115 MB (115-118)** | **1** | 262 ms | 3393 ms |
| Chrome (stable) | 307 MB (304-307) | 7 | 572 ms | 3472 ms |
| Chrome, `single_process` | 238 MB (237-238) | 4 | 383 ms | 3553 ms |
| Edge (stable) | 384 MB (384-391) | 8 | 573 ms | 3630 ms |
| Edge, `single_process` | page never loads | | | |
| Firefox 162 over WebDriver BiDi | 644 MB (640-662) | 6 | 2886 ms | 3670 ms |

What it shows:

- `single_process` on the headless shell is the lightest engine: 43% less memory and one
  process instead of four, with the steps taking the same time. It is now
  `LaunchOptions::single_process` and pneumatic-monitor's `single_process: true` (opt-in).
- Full Chrome honours it only in part (the GPU and network helpers stay separate); Edge hangs
  on the first navigation, so the driver refuses that combination.
- Firefox is not a lighter engine. Its main process alone is about 300-400 MB even idle,
  whatever the profile turns off; the bisection below changed nothing measurable. It is now
  supported (Rust API and pneumatic-monitor) for coverage, not for memory.

Firefox's profile, measured idle (about:blank, 15 s after start, sum of private bytes over the
process tree, one run each, so read only large differences): stock 4 content processes and
about 800 MB working set; with the lean and memory-saver preferences 4-6 processes and 320-400
MB. Turning off the JITs, Places, search, session store, WebRender acceleration or the remote
agent, a smaller window, or reusing a warmed profile each left the main process at 240-400 MB.

The same comparison on a plain page (example.com, Python and psutil, private bytes, which
count shared DLL pages once): headless shell 77 MB in 4 processes, `--in-process-gpu` 65 MB
in 3, `--single-process` 43 MB in 1.

pneumatic-monitor end to end, same machine, one run of a 12-step check per engine: headless shell
235 MB (4 processes, start 556 ms), with `single_process: true` 149 MB (1, 238 ms), Firefox
663 MB (6, 3247 ms). Single cold runs, with no warm-up, on a machine busy with other builds,
so they sit a little above the medians in the table; the ranking is the same.
