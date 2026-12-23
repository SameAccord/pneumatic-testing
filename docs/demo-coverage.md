# Demo coverage checklist

What a web test suite meets, where the demo sites have it, and which flow drives it. The point is
to try the automation on every kind of thing before it meets them in a real app. Every name,
order and number on the pages is made up.

Flows live in two suites, so the memory baselines of the first stay comparable:

- `pneumatic_test/examples/demo_sites.rs`: one flow per level, easy to hard (`@l1` to `@l6`).
- `pneumatic_test/examples/demo_pages.rs`: one or more flows per kind of thing (`@modals`,
  `@data`, `@graphics`, `@files`, `@forms`, `@ux`, `@live`).
- `pneumatic_test/examples/order_desk.rs`: the baseline drill (`@baseline`), below.

Status: **covered** (a page and a flow), **page only** (a page to try by hand or with a new
flow), **gap** (nothing yet). None of these flows had been run in a real browser when this list
was written: the pages were checked by unit tests on the server and `node --check` on their
scripts, and the drill's scoring by unit tests on the two versions' HTML.

## Navigation and page types

| Kind | Page | Flow | Status |
|---|---|---|---|
| Links, plain forms that post | `/l1-static/` | `l1_links_and_form` | covered |
| Content that arrives late | `/l2-dynamic/` | `l2_delayed_list_modal_and_toast` | covered |
| Single-page app, client routes, deep links, not found | `/l3-spa/` | `l3_spa_*` | covered |
| Blazor Server (SignalR circuit) and WebAssembly | `l4-blazor-server`, `/l4-blazor-wasm/` | `blazor_*` | covered (needs .NET) |
| Controls drawn on a canvas, WebGL | `/l5-canvas/` | `l5_*` | covered |
| A very large page (memory) | `/l6-heavy/` | `l6_heavy_grid` | covered |
| Error pages (403, 500, 404) | `/error/403`, `/error/500`, `/live/` links | `live_slow_flaky_and_failing_requests` | covered (500 only in a flow) |

## Pop-ups and modals

| Kind | Page | Flow | Status |
|---|---|---|---|
| Cookie banner that blocks the page | `/modals/` | `modals_cookie_banner_then_late_popup` | covered |
| Pop-up that appears late, mid-test | `/modals/?late=MS` | same | covered |
| Modal over a modal; Escape closes the top one | `/modals/` | `modals_stacked_and_escape` | covered |
| Native `<dialog>` inside a `<dialog>` | `/modals/` | `modals_native_dialogs_drawer_and_menu` | covered |
| Side drawer, dropdown menu, tooltip | `/modals/` | same | covered |
| `alert`, `confirm`, `prompt` | `/modals/` | `modals_alert_confirm_prompt` | covered |
| Toasts that vanish on their own | `/modals/`, `/l2-dynamic/` | `modals_stacked_and_escape` | covered |
| Focus trap in a modal | `/ux/a11y.html` | `ux_keyboard_and_a11y` | covered |

## Heavy data and data checks

| Kind | Page | Flow | Status |
|---|---|---|---|
| Server-paged grid of 5,000 rows | `/data/` | `data_grid_matches_the_api` | covered |
| Grid checked cell by cell against its source (`/api/records`) | `/data/` | same (`compare_grid`, masked report) | covered |
| Totals line and page sum against the source | `/data/` | same | covered |
| Sort, filter, search with debounce, paging | `/data/` | `data_filter_page_and_deep_link` | covered |
| Filters kept in the address (reload lands on the same rows) | `/data/` | same | covered |
| Empty result | `/data/` | same | covered |
| Infinite scroll | `/data/infinite.html` | `data_infinite_scroll` | covered |
| Client-side virtualised grid | `/l6-heavy/` | `l6_heavy_grid` | covered |
| Grid against a database (SQL Server) | none | `grid_check` tool and `to_match_rows` exist; no demo database | gap |

## Graphics and interaction

| Kind | Page | Flow | Status |
|---|---|---|---|
| SVG line chart: each point's value against `/api/sales` | `/graphics/` | `graphics_charts_match_their_data` | covered |
| Canvas bar chart: values and bar heights against the data (the page publishes what it drew) | `/graphics/` | same | covered |
| Chart tooltip on hover | `/graphics/` | same | covered |
| Summary figures worked out from the same data | `/graphics/` | same | covered |
| HTML5 drag and drop between lanes | `/graphics/board.html` | `graphics_drag_drop_and_slider` | covered |
| Pointer-drag reordering | `/graphics/board.html` | same | covered |
| Slide-to-confirm | `/graphics/board.html` | same | covered |
| Tabs with arrow keys, accordion, switch, range, date, colour, star rating, carousel, tree, combobox | `/graphics/widgets.html` | `graphics_widgets` | covered (colour and tree: page only) |
| Canvas without published data (pixels only) | `/l5-canvas/` | `l5_*` by coordinates; OCR on Windows | partial |

## Downloads and uploads

| Kind | Page | Flow | Status |
|---|---|---|---|
| PDF, CSV, XLSX, DOCX, ZIP, PNG, text with an accented name, 20 MB file | `/files/` | `files_every_download_is_what_it_says` (name, type, size, real file signature) | covered |
| CSV contents against the source rows | `/files/` | same | covered |
| PDF against the page it came from | `/files/report.html` | `files_report_pdf_matches_the_page` | covered |
| File made in the browser (Blob), `data:` link, download after a delay | `/files/` | none | page only |
| Download through the browser's own download event | `/files/` | the download helper exists; no flow here | page only |
| Single, multiple and drag-and-drop upload | `/files/` | `files_upload` (single and multiple) | covered (drop: page only) |
| XLSX and DOCX contents | none | no reader for them yet | gap |

## Forms

| Kind | Page | Flow | Status |
|---|---|---|---|
| Field rules, error summary, `aria-invalid` | `/forms/` | `forms_validation_then_success` | covered |
| Server-side checks (taken name) | `/forms/` | same | covered |
| Field shown by another field, character counter, password strength | `/forms/` | same (strength: page only) | covered |
| Reset | `/forms/` | none | page only |

## Windows, accessibility, layout, language

| Kind | Page | Flow | Status |
|---|---|---|---|
| `window.open` pop-up that answers the opener | `/ux/popups.html` | `ux_popup_window` | covered |
| `target=_blank` link, a window opened late | `/ux/popups.html` | none | page only |
| Skip link, keyboard menu, shortcuts, live region | `/ux/a11y.html` | `ux_keyboard_and_a11y` | covered |
| Accessibility problems that a scan must find (no alt, icon-only button, no label, low contrast) | `/ux/a11y.html` | same (axe) | covered |
| Three layouts by width, menu button on phones | `/ux/responsive.html` | `ux_responsive_layouts` | covered |
| Dates, money, numbers, percent, relative time per language and time zone; right-to-left | `/ux/i18n.html` | `ux_languages_and_time_zones` | covered |
| Print stylesheet, page break | `/ux/print.html` | none (`Tab::pdf` can render it) | page only |
| Nested iframes, a late `srcdoc` iframe | `/ux/frames.html`, `/l2-dynamic/` | `ux_frames_and_shadow_dom`, `l2_shadow_dom_and_iframe` | covered |
| Open and nested shadow DOM | `/ux/frames.html` | same | covered |
| Closed shadow root | `/ux/frames.html` | none: plain selectors can't reach it, by design | page only |
| Touch gestures, pinch zoom | none | none | gap |

## Sessions, network, live updates

| Kind | Page | Flow | Status |
|---|---|---|---|
| Sign-in with a short session, idle warning, extend, sign out | `/live/` | `live_session_expires` | covered |
| Expired session answers 401 | `/live/` | page only (wait out `ttl`) | page only |
| Slow request (seconds) | `/live/` | `live_slow_flaky_and_failing_requests` | covered |
| Request that fails twice then works (retry) | `/live/` | same | covered |
| Request that fails with a reference number | `/live/` | same | covered |
| Going offline and back; saves queued meanwhile | `/live/` | `live_offline_and_websocket` | covered |
| WebSocket feed, send and receive | `/live/` | same | covered |
| Second page shares cookies; new test gets none | `/l1-static/` | `cap_*` | covered |
| Sign-in by single sign-on redirect, one-time codes, HTTP basic auth | none | none | gap |
| Geolocation, camera, clipboard and notification permissions | none | `Tab::set_geolocation` exists; no page | gap |
| Audio and video players | none | none | gap |
| Service worker, installable app | none | none | gap |

## Changes between versions (the baseline drill)

Order desk 1.0 and 1.1 (`demo-sites/baseline/`) are the same small app before and after a
release, with twelve changes written down in `CHANGES.md` and `changes.json`. The drill records
`order_desk.rs` on 1.0, runs it unchanged on 1.1 with self-healing, redesign mode, the feature
inventory, masked visual checks and a grid check, and `examples/order_desk_score.rs` says how each
change was caught.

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

The scoring logic, and D1 to D4 end to end on the two versions' real HTML tables, are checked
by `cargo test --lib changecheck`. The browser passes need Chrome or Edge: run
`demo-sites/baseline/drill.sh` (or `drill.ps1` on Windows).

First full run (2026-12-19, Windows, Chrome, `drill.ps1`): 8 of 12 caught. R1 to R3 were not
healed or flagged: the right elements were found but scored under the 0.8 floor (the nav links
0.79, the search box 0.61). F2 was not listed: the inventory held only the page each test ends
on, and the order page is left with Back. Fixed by: a link's target in its fingerprint; a
rename the feature inventory found on its own may be flagged for a person from 0.5; every
page a test acts on recorded in the inventory.

Run on 2026-12-21 (`drill.sh` and `drill.ps1`): **12 of 12 caught, 10 as expected**. CI runs
the drill on Ubuntu (`drill.sh`) and Windows (`drill.ps1`) and fails if any change goes
uncaught (ci.yml, `drill`). Every heal went to the right element
and waits for a person (scores 0.61 to 0.84); none was accepted on its own. R3 is flagged for
approval rather than healed: the field kept its id and name but its label changed from
Customer to Client name, and a label can change what a field means (Weight (kg) to Weight
(lb)) without its id changing, so a person looks. The drill scores that "caught another way".
F3 is reported as "Save order" missing from the new-order page rather than as a changed flow:
the heal of `#save-order` is refused because the inventory says that button is gone (it became
Review order, with a new page after it), and the test's failure now says so. Both are true; a
person reads which. The search button (Search to Find, part of R1) is reported missing rather than renamed: the
two names share nothing, so the inventory cannot pair them, and nothing is healed onto it.

## Screen reading (OCR) on a screen that keeps changing

The shape-shifter page (`demo-sites/shifter/`) asks for one word at a time and keeps changing
how its targets look: label, place, size, colour, font, tilt and theme, on load, on a timer, and
on a wrong click. `pneumatic_test/examples/ocr_shifter.rs` finds each word by reading the screen
only, clicks it, and asks the page what was hit. OCR runs on Windows only; elsewhere these
tests report themselves skipped.

| Kind of thing | Page | Flow | State |
|---|---|---|---|
| Labels, places, sizes, colours and fonts that change on each look | `/shifter/` | `ocr_calm_screens`, `ocr_shifting_screens` | covered (Windows) |
| Text drawn on a canvas and baked into an image, as well as DOM text | `/shifter/?level=2` | `ocr_shifting_screens` | covered (Windows) |
| Tilted words, low contrast, light, dark and busy themes | `/shifter/?level=3` | same | covered (Windows) |
| Near-miss decoys (`Saved` beside `Save`) | `/shifter/?level=2`, `3` | same; a decoy click fails the test | covered (Windows) |
| Look that changes on a timer, pop-overs that cover the stage, animations | `/shifter/?level=3`, `?every=MS` | same; a click on the old look counts as `stale` | covered (Windows) |
| Button that restyles itself when clicked | `/shifter/?level=2` | same | covered (Windows) |
| The built-in `ocr=` click waiting for a word to hold still | `/shifter/?level=2&every=0` | `ocr_selector_clicks_the_word` | covered (Windows) |
| Replay the same screens by seed | `/shifter/?seed=N` | every flow uses fixed seeds | covered |
| Read and find times, misses by kind, before and after the faster reading | `/shifter/` | `ocr_before_and_after` (`demo-sites/shifter/ocr-timing.ps1`) | harness ready; numbers come from a Windows run |
| The same word on screen twice, told apart by a caption (`near="Billing"`); a click on the other copy counts as `twin` | `/shifter/?twins=1` | `twins_click_by_caption [<screen>]` | written; needs a Windows run |
| A bare `ocr=` that matches twice fails with both copies listed, and clicks nothing | `/shifter/?twins=1` | `twins_without_anchor_refuse_to_guess [<screen>]` | written; needs a Windows run |
| OCR boxes land on the page's own boxes (CSS pixels) at every screen size, pixel ratio and zoom | `/shifter/?twins=1` | `twins_boxes_are_in_page_coordinates [<screen>]`, on `1280x720`, `1366x768@1.25`, `1920x1080@1.5`, `1024x640@2`, `1280x720,zoom=125%`, `1280x720,zoom=80%` and `native` | written; needs a Windows run |

The page's own logic (layouts, contrast, decoys, hit testing, judging clicks) is checked in
node: `node demo-sites/shifter/selftest.js`.
