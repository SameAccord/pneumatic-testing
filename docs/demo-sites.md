# Demo sites

Small, self-contained sites in `demo-sites/` to test against, from easy to hard. Every name,
order and number on them is made up. They give the runner, the memory profiler and new browser
channels the same pages to work on, so results can be compared over time.

| Level | Folder | What makes it harder |
|---|---|---|
| 1 | `l1-static` | plain HTML: a catalog table, links, a form with labels |
| 2 | `l2-dynamic` | content loaded after a delay, a modal, shadow DOM, an iframe |
| 3 | `l3-spa` | a single-page app with client-side routes, an edit form with validation errors |
| 4 | `l4-blazor-server` | Blazor Server (.NET 10): sign-in, a grid over a SignalR circuit, a detail page, a wizard |
| 4 | `l4-blazor-wasm` | Blazor WebAssembly: the same kind of grid, rendered in the browser |
| 5 | `l5-canvas` | a sign-in form and an orders list drawn on a canvas (no DOM to find), plus a WebGL tile page |
| 6 | `l6-heavy` | a large virtualised grid with sorting and filters (`PNEUMATIC_DEMO_ROWS` sets the size) |

## Running them

```text
# the static sites, and the published WebAssembly app if you built it
cargo run --release --example demo_server -- 127.0.0.1:8098 --wasm target/demo-wasm/wwwroot

# Blazor WebAssembly (needs the .NET 10 SDK)
dotnet publish demo-sites/l4-blazor-wasm -c Release -o target/demo-wasm

# Blazor Server (needs the .NET 10 SDK)
dotnet run -c Release --project demo-sites/l4-blazor-server --urls http://127.0.0.1:5101
```

Without `--wasm`, the demo server serves everything except the WebAssembly app. Open
`http://127.0.0.1:8098/` for an index of the levels.

## The flows

`pneumatic_test/examples/demo_sites.rs` has one small flow per site plus a few capability checks
(tags `@l1` to `@l6`, `@blazor_server`, `@blazor_wasm`, `@capability`):

```text
PNEUMATIC_DEMO_BLAZOR_SERVER=http://127.0.0.1:5101 PNEUMATIC_DEMO_BLAZOR_WASM=1 \
  cargo run -p pneumatic-runner --example demo_sites -- --base-url http://127.0.0.1:8098
```

| Variable | Effect |
|---|---|
| `PNEUMATIC_DEMO_BLAZOR_SERVER=URL` | run the Blazor Server flows against that address (skipped when unset) |
| `PNEUMATIC_DEMO_BLAZOR_WASM=1` | run the WebAssembly flows (the demo server must have `--wasm`) |
| `PNEUMATIC_DEMO_SHOTS=DIR` | save a picture of each site at a telling point of its flow, as `DIR/<level>-<site>-<page>.png` |
| `PNEUMATIC_DEMO_ROWS=N` | rows in the level 6 grid |

## Kinds of things to test

Beside the levels, the demo server serves one page set per kind of thing a suite meets: pop-ups
and modals (`/modals/`), heavy data checked against its source (`/data/`, `/data/infinite.html`),
charts and interaction checked against their data (`/graphics/`, `board.html`, `widgets.html`),
downloads and uploads (`/files/`, `report.html`), forms (`/forms/`), windows, accessibility,
layouts, languages, print, frames and shadow DOM (`/ux/`), and sessions, slow or failing requests,
offline and WebSockets (`/live/`). The index at `/` links them all.
[demo-coverage.md](demo-coverage.md) lists each kind, its page, its flow and what is still a gap.

`pneumatic_test/examples/demo_pages.rs` drives them (tags `@modals`, `@data`, `@graphics`,
`@files`, `@forms`, `@ux`, `@live`). It is a separate suite so the memory baselines of
`demo_sites` stay comparable.

```text
cargo run --release --example demo_server -- 127.0.0.1:8098
cargo run -p pneumatic-runner --example demo_pages -- --base-url http://127.0.0.1:8098
```

The data flow writes its grid check to `grid-report.json` (values masked). The files flow checks
each download's name, type, size and real file signature, the CSV rows against the source, and
the report PDF against the page it came from.

## Ward desk (plain-English scripts)

`/ward/` is a small made-up ward app: sign in with a user name and a role (nurse, doctor,
pharmacist), find a patient, open the chart (Summary, Meds and Notes tabs), add medication
orders (they start as Pending) and, as a pharmacist, verify them. Every record number starts
with `TEST-`. The scripts in `test-scripts/ward` run against it; see
[test-scripts.md](test-scripts.md).

## Baseline drill (version 1.0 against 1.1)

`demo-sites/baseline/` holds Order desk 1.0 and 1.1: the same small app before and after a
release. `CHANGES.md` and `changes.json` list the twelve changes (five redesigns, three changes of
function, four data changes) and how each should be caught. The demo server serves one version at
`/order-desk/` (`--order-desk v1.0` or `v1.1`), so both runs see the same addresses and the
feature inventory lines up page by page.

The drill records `pneumatic_test/examples/order_desk.rs` (tag `@baseline`) on 1.0, then runs it
unchanged on 1.1 and scores the result:

1. Record on 1.0: `--self-heal --features-record features.json --update-snapshots`, plus a grid
   record of the orders table (`PNEUMATIC_ORDER_DESK=record`). This saves the locator
   fingerprints, the feature inventory, the masked pictures and the table.
2. Compare on 1.1: `--self-heal --redesign --features features.json --heal-auto-accept 0.9`, with
   heal approvals in a file, masked visual checks and a grid compare.
3. Score: `order_desk_score CHANGES.json OUT` reads the drift report, the redesign report, the
   results and the grid reports, and writes `drill-report.md` and `.json`: for each change, caught,
   caught another way, or missed, and how. It exits 1 if anything was missed.

```text
demo-sites/baseline/drill.sh                 # Linux or macOS
.\demo-sites\baseline\drill.ps1           # Windows
CHANNEL=msedge demo-sites/baseline/drill.sh  # pick the browser
```

Output goes to `target/order-desk-drill/` (`OUT=` to change it). The scoring and the four data
changes are also checked without a browser: `cargo test --lib changecheck` compares the two
versions' real tables and expects every data change to be caught.

## Shape-shifter: timing screen reading (OCR)

`/shifter/` asks for one word at a time among buttons whose look keeps changing: label, place,
size, colour, font, tilt and theme, on load, on a timer (`?every=MS`), and when a button is
clicked by mistake. Level 1 is calm DOM text; level 2 adds text drawn on a canvas or baked into
an image, a near-miss decoy (`Saved` beside `Save`) and a loading delay; level 3 adds lower
contrast, more tilt, more decoys, pop-overs over the stage and a look that changes every 1.5 s.
`?seed=N` replays the same screens. The page judges each click (`window.__shifter.hits`): right,
wrong, decoy, empty, covered by a pop-over, or on the look that was just replaced.

`pneumatic_test/examples/ocr_shifter.rs` (tag `@ocr`) finds each word by reading the screen and
clicks it. `ocr_before_and_after` runs the same seeded screens with the faster reading off, then
on, and writes `ocr-shifter-report.md`: read and find times per level, misses by kind, and what
the engine did (full reads, partial reads, captures reused without OCR). OCR uses Windows' own
engine, so run it on Windows:

```text
.\demo-sites\shifter\ocr-timing.ps1               # 15 rounds per level
.\demo-sites\shifter\ocr-timing.ps1 -Rounds 30 -Channel msedge
```

The faster reading is on by default; `PNEUMATIC_OCR_FAST=0` turns it off. It keeps the engine
loaded, reuses the last reading when the capture has not changed, re-reads only the areas that
changed (widened to whole lines), and lets an `ocr=` action act on a word as soon as nothing has
redrawn over it, or after 1.2 s of it staying put while other things keep moving. A full read
still comes every 15 reads or 3 s, and when changes cover more than half the area.

When a read does not find the word, a second look cuts out each word-shaped blob of ink,
straightens it by the tilt of its letters, stretches its contrast, enlarges it and reads it
alone, keeping a word only when that reading matches the query (`PNEUMATIC_OCR_RESCUE=0` turns
it off). If that misses, it tries the word shown twice, one copy above the other (a word alone
is sometimes not seen as a line at all), then with its strokes thinned and thickened (a gamma
curve), and reads up to eight blobs at once. Windows' engine reads about half of the words set
in Impact in a busy picture; with the second look it finds 83% of them, and 99.5% of words in
every other font (92% before), with no word found in the wrong place (180 seeded screens,
levels 2 and 3). It costs a median ~370 ms (p95 ~520 ms), only on a miss.

The tries were picked on 180 saved screens and checked on 180 others with different seeds:
Impact 76% to 82% on the first set and 74% to 79% on the second, with no other font worse.
On the 30th look of seed 303 at level 3 the plain read takes the decoy "archived" for
"archive" (the engine drops the d); the real "archive" is found too, so a click is refused as
ambiguous. That is why the CI survey runs 10 looks of each seed.

`?twins=1` puts the word asked for on screen twice, each copy with a caption under it
(`Billing`, `Shipping`...), and asks for the copy under one caption (`window.__shifter.goal.caption`).
A click on the other copy is judged `twin`. The `twins_*` flows click with
`ocr=/\bSave\b/i >> near="Billing"`, check that a bare `ocr=` refuses to pick a copy and names
both, and check that every OCR box lands on the page's own boxes. Each runs on seven screens
(sizes, pixel ratios 1 to 2, zoom 80% and 125%, and `native`), set per test with
`Test::viewport`. Run one screen with `--grep 'zoom=125'`.

## Baselines in CI

`.github/workflows/demo-sites.yml` runs the flows in each browser (Chrome, Edge, each with and
without `--low-memory`, Chrome's headless shell, and the Lightpanda trial) on Ubuntu. Each leg
writes its pass and fail counts, the time per flow and the memory report to the job summary, and
uploads `test-results/` (results, `memory.json`, `memory.md`, traces of failures and the
screenshots) as an artifact named `demo-sites-<n>-<browser>`. The headless-shell leg downloads `chrome-headless-shell` from Google's Chrome for Testing
(Stable), because Playwright has no build of it for the runner's Ubuntu. The first leg also
prints its screenshots into the job log. See [low-memory.md](low-memory.md)
for what the memory numbers mean.
