# Low memory: measuring and cutting what the browser uses

## Measuring

`pneumatic_test` measures memory on every run (turn it off with `--memory-report off`). A
background thread samples every process the runner started, four times a second, and sorts them
by kind: the browser process, renderers, the GPU process, utility (network, storage), crashpad
and zygote helpers, and other engines (Lightpanda, Firefox, WebKit). On Linux it also reads PSS
(proportional set size, which splits shared pages fairly between processes) next to resident
memory.

At the end of the run it prints one line, such as `memory: peak 412 MB in 9 processes`, and
writes two files to the output folder:

- `memory.json`: the peak in total and per kind, the mean, each browser's peak and process
  count, a timeline of samples, and one entry per test with its peak, its end value and how many
  tests ran beside it.
- `memory.md`: the same as tables, for a job summary or a pull request.

Each test's result also gets its peak memory (`TestResult.usage`), so it shows in the HTML,
JUnit and JSON reports. When tests run in parallel, a test's peak includes the others running at
the same time; `peak_concurrent` says how many that was.

From Rust: `pneumatic::memprofile::MemProfiler::start(interval)`, then `begin`/`end` around
each piece of work, and `finish()` for the report.

## The low-memory profile

`--low-memory` (runner) or `LaunchOptions::low_memory()` (Rust) turns on the memory saver (no
GPU process, site isolation off), caps renderer processes at two, and shares one browser between
all workers unless you set `--browsers`. Each test still gets its own fresh browser context, so
cookies, storage and cache stay separate between tests. When no browser is named and Playwright's
`chromium-headless-shell` is installed, it uses that, the smallest Chromium build.

What you give up: with no GPU process there is no WebGL (the WebGL demo page fails under this
profile in Chrome and Edge alike), and site isolation is a security boundary inside the browser, which matters for
browsing the open web, not for driving your own test app. With fewer renderers, a page that
hangs can slow the tests sharing its renderer.

Compare runs with and without it: the CI baseline job runs both for Chrome and Edge.

## Lightpanda (trial)

`--browser lightpanda` drives [Lightpanda](https://github.com/lightpanda-io/browser), a small
headless browser with its own engine that speaks the Chrome DevTools Protocol. It is a trial,
never picked automatically:

- Linux and macOS only (no Windows build). Headless only.
- pneumatic starts `lightpanda serve` on a free local port and connects over CDP. Find it with
  `PNEUMATIC_LIGHTPANDA=/path/to/lightpanda`, or on `PATH`.
- It does not lay pages out or paint them like Chrome, so treat screenshots, visual checks and
  canvas or WebGL pages as unsupported, whatever a single run shows. Parts of the DevTools
  Protocol that pneumatic uses for network watching and the Blazor wait may be missing;
  pneumatic warns and carries on without them.
- Run it with `--workers 1`: it handles one browser context at a time.

The CI job downloads a pinned release (version and SHA-256 in `.github/workflows/demo-sites.yml`)
from Lightpanda's GitHub releases, checks the checksum, and records which demo-site flows pass.
