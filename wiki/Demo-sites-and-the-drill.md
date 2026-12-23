# Demo sites and the baseline drill

`demo-sites/` holds small, self-contained sites to test against, from easy to hard. Every name, order
and number on them is made up. They give the runner, the memory profiler and new browser channels the
same pages to work on, so results can be compared over time.

Full reference: [docs/demo-sites.md](https://github.com/SameAccord/pneumatic-testing/blob/main/docs/demo-sites.md)
and the coverage checklist in
[docs/demo-coverage.md](https://github.com/SameAccord/pneumatic-testing/blob/main/docs/demo-coverage.md).

## The levels

| Level | Folder | What makes it harder |
|---|---|---|
| 1 | `l1-static` | plain HTML: a catalog table, links, a labelled form |
| 2 | `l2-dynamic` | content loaded after a delay, a modal, shadow DOM, an iframe |
| 3 | `l3-spa` | a single-page app with client-side routes and validation errors |
| 4 | `l4-blazor-server` | Blazor Server: sign-in, a grid over a SignalR circuit, a detail page, a wizard |
| 4 | `l4-blazor-wasm` | Blazor WebAssembly: the same kind of grid, rendered in the browser |
| 5 | `l5-canvas` | a sign-in form and an orders list drawn on a canvas (no DOM to find), plus WebGL |
| 6 | `l6-heavy` | a large virtualised grid with sorting and filters (`PNEUMATIC_DEMO_ROWS` sets the size) |

Beside the levels there's a page set for each kind of thing a suite meets: pop-ups and modals
(`/modals/`), heavy data (`/data/`), charts (`/graphics/`), downloads and uploads (`/files/`), forms
(`/forms/`), accessibility, layouts, languages, print, frames and shadow DOM (`/ux/`), and sessions,
slow requests, offline and WebSockets (`/live/`).

## Running them

```
# the static sites (and the WebAssembly app, if you published it)
cargo run --release --example demo_server -- 127.0.0.1:8098 --wasm target/demo-wasm/wwwroot

# Blazor WebAssembly and Blazor Server need the .NET 10 SDK
dotnet publish demo-sites/l4-blazor-wasm -c Release -o target/demo-wasm
dotnet run -c Release --project demo-sites/l4-blazor-server --urls http://127.0.0.1:5101
```

Open `http://127.0.0.1:8098/` for an index. Then run the flows:

```
PNEUMATIC_DEMO_BLAZOR_SERVER=http://127.0.0.1:5101 PNEUMATIC_DEMO_BLAZOR_WASM=1 \
  cargo run -p pneumatic-runner --example demo_sites -- --base-url http://127.0.0.1:8098

cargo run -p pneumatic-runner --example demo_pages -- --base-url http://127.0.0.1:8098
```

`demo_sites` has one flow per level (tags `@l1` to `@l6`, `@blazor_server`, `@blazor_wasm`,
`@capability`). `demo_pages` drives the page sets (tags `@modals`, `@data`, `@graphics`, `@files`,
`@forms`, `@ux`, `@live`). `PNEUMATIC_DEMO_SHOTS=DIR` saves a picture of each site.

## The baseline drill: Order desk 1.0 against 1.1

`demo-sites/baseline/` holds **Order desk** 1.0 and 1.1: the same small app before and after a
release, with twelve changes written down in `CHANGES.md` and `changes.json`. The drill is the proof
that [[self-healing and redesign runs|Self-healing-and-redesign]] catch real changes without hiding
them.

1. **Record on 1.0:** the suite runs with `--self-heal --features-record` and saves fingerprints, the
   feature inventory, masked screenshots and the orders table.
2. **Compare on 1.1:** the same suite, unchanged, runs with `--self-heal --redesign`, heal approvals,
   masked visual checks and a grid compare.
3. **Score:** `order_desk_score` reads the reports and writes `drill-report.md` and `.json`: for each
   change, caught, caught another way, or missed. It exits 1 if anything was missed.

```
.\demo-sites\baseline\drill.ps1                    # Windows
.\demo-sites\baseline\drill.ps1 -Channel msedge    # pick the browser
demo-sites/baseline/drill.sh                       # Linux or macOS
CHANNEL=msedge demo-sites/baseline/drill.sh
```

Output goes to `target/order-desk-drill/`.

| Change | Kind | Should be caught as |
|---|---|---|
| R1 search box renamed | redesign | healed, or flagged for approval |
| R2 top navigation moved to a sidebar | redesign | healed, or flagged for approval |
| R3 field label renamed | redesign | healed |
| R4 new header style | redesign | visual mismatch |
| R5 summary tiles moved and reversed | redesign | visual mismatch |
| F1 Export CSV removed | functionality | flagged missing (never healed onto a lookalike) |
| F2 Duplicate order added | functionality | new feature listed |
| F3 a review step added to new orders | functionality | flow changed, or flagged for approval |
| D1 a total changed | data | data mismatch |
| D2 a column added | data | data mismatch |
| D3 a row dropped | data | data mismatch |
| D4 a column dropped | data | data mismatch |

**Where it stands:** the run on December 21, 2026 caught **12 of 12** (10 exactly as expected). The
first run on December 19 caught 8. Every heal went to the right element and waited for a person;
none was accepted on its own. R3 is flagged for approval rather than healed, on purpose: a changed
label can change what a field means even when its id stays the same. CI runs the drill on Ubuntu and
Windows and fails if any change goes uncaught.

The scoring and the four data changes are also checked without a browser:
`cargo test --lib changecheck`.

## Shape-shifter: timing screen reading (OCR)

`/shifter/` asks for one word at a time among buttons whose look keeps changing: label, place, size,
colour, font, tilt and theme. Level 2 adds text drawn on a canvas or baked into an image and near-miss
decoys (`Saved` beside `Save`); level 3 adds low contrast, pop-overs and a look that changes every
1.5 s. `?seed=N` replays the same screens, and `?twins=1` puts the target word on screen twice to test
[[OCR anchors|Locators-and-OCR]].

OCR uses Windows' own engine, so run the timing on Windows:

```
.\demo-sites\shifter\ocr-timing.ps1                   # 15 rounds per level
.\demo-sites\shifter\ocr-timing.ps1 -Rounds 30 -Channel msedge
```

It writes `ocr-shifter-report.md` with read and find times per level and misses by kind, with fast
reading off and then on.

## In CI

`.github/workflows/demo-sites.yml` runs the flows on Ubuntu in Chrome and Edge (each with and without
`--low-memory`), Chrome's headless shell and the Lightpanda trial, and writes pass counts, times and
memory to the job summary.
