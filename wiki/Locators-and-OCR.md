# Locators, Blazor waits, OCR and screen sizes

How Pneumatic finds things on the page, waits for them, reads text that isn't in the DOM, and stays
correct at any window size. Full reference:
[README, "Blazor and locators"](https://github.com/SameAccord/pneumatic-testing/blob/main/README.md#blazor-and-locators).

## Selectors

Any action, wait or `expect` takes a selector string. CSS works as usual and also reaches into open
shadow roots. On top of that, Playwright's `getBy...` locators have their own syntax:

| Playwright | Pneumatic selector | Rust builder |
|---|---|---|
| `get_by_role("button", name="Search")` | `role=button[name=Search]` | `by_role("button").name("Search")` |
| `get_by_role("heading", name="Results", exact=True, level=1)` | `role=heading[name="Results"][level=1]` | `by_role("heading").name("Results").exact().level(1)` |
| `get_by_label("Record number")` | `label=Record number` | `by_label("Record number")` |
| `get_by_text("Sign out")` | `text=Sign out` | `by_text("Sign out")` |
| `get_by_placeholder("Record ID")` | `placeholder=Record ID` | `by_placeholder("Record ID")` |
| `get_by_test_id("save")` | `testid="save"` | `by_test_id("save")` |

- Plain values match case-insensitively as "contains". `"quoted"` values are exact. `/regex/i`
  works too.
- Hidden elements are skipped unless you add `[include-hidden]`.
- Test ids come from `data-testid`, `data-test-id` or `data-test`.
- Roles filter on ARIA state: `role=checkbox[checked]`, `role=checkbox[checked=mixed]`,
  `role=button[pressed]`, `role=button[name=Menu][expanded=false]`, `role=tab[selected]`,
  `role=button[disabled]`.
- `tab.locate(selector, 20)` (MCP: `browser_locate`) lists what a selector matches without acting.

**Which to prefer:** `role=`, `label=` and `testid=` survive redesigns far better than CSS paths.
`locator_lint` and redesign runs flag layout-bound selectors such as `:nth-child`, indexed XPath and
generated ids (see [[Self-healing and redesign runs|Self-healing-and-redesign]]).

## Frames

Add `enter-frame` after the frame's selector to go inside it:

```
#editor >> enter-frame >> role=button[name=Save]
```

`frame_selector("#editor", "...")` builds it, and frames nest. Frames from another origin work the
same way for actions, waits, reads and `expect`.

## Blazor

Blazor Server renders after its SignalR circuit connects, so elements appear late and re-render.
Every action already waits for its element. The bigger trap is a prerendered page whose buttons
look ready before the circuit is connected: a click in that window does nothing, and the test times
out somewhere later. That pattern fits "random" timeouts that come and go with server load.

Pneumatic watches the circuit's WebSocket from a script it installs in every page. Then:

```rust
use pneumatic::{BlazorWait, LaunchOptions};

// once, on demand
tab.wait_for_blazor(&BlazorWait::default()).await?;

// before every action, for the whole run
let opts = LaunchOptions { blazor: Some(BlazorWait::default()), ..Default::default() };

// or for one tab from here on
tab.set_blazor_wait(Some(BlazorWait::default()));
```

"Ready" means `window.Blazor` exists, the handshake completed, the socket is still open, and no
reconnect dialog is showing. If the `#blazor-error-ui` banner appears, the wait fails at once with
its text.

- Blazor WebAssembly has no circuit: use `BlazorWait::webassembly()` (`--blazor-wasm` in pneumatic-mcp).
- Blazor Hybrid desktop apps: `BlazorWait::hybrid()` (see [[Other tools|Other-tools]]).
- If a proxy forces long polling, set `require_circuit: false` and give an `expression`.
- `fill` fires `input` and `change`, which Blazor's `@bind` needs.

## Text drawn on screen: `ocr=`

Some screens draw their text instead of putting it in the DOM: a canvas app, a chart, a scanned
form shown as an image, an embedded viewer. `ocr=` selectors read the screen with the OCR engine
built into Windows 10 and 11 (nothing to install; feature `ocr`, on by default) and act on where the
words are drawn.

```rust
tab.click("ocr=Submit order").await?;                         // contains, any case
tab.click("#board >> ocr=/Bay \\d+/ >> nth=1").await?;         // read only that element; 2nd match
expect(&tab, "#chart >> ocr=\"Saved\"").to_be_visible().await?; // exact words
expect(&tab, "ocr=Loading").not().to_be_visible().await?;
let read = tab.ocr(Some("#chart")).await?;                     // every line and word, with boxes
```

A DOM selector in front limits the read to that element's area. `ocr=` works with `click`,
`dblclick`, `right_click`, `hover`, `drag_to`, `drag_by`, `wait_for` and `expect`.

### When the words appear more than once: anchors

An action **never guesses**. If the words are on screen twice, it fails and lists every copy with
its box. Say which one with anchors (all of them must hold):

```rust
tab.click("#form >> ocr=\"Save\" >> near=\"Billing\"").await?;     // the Save by the Billing caption
tab.click("ocr=Delete >> right-of=\"Row 12\"").await?;            // the Delete on row 12's line
tab.click("ocr=Open >> inside=css=#orders-panel >> nth=0").await?; // the first Open in the panel
```

| Anchor | Means |
|---|---|
| `near=`, `left-of=`, `right-of=`, `above=`, `below=` | relative to some text (read on screen too) or `css=<selector>` |
| `inside=` | inside text, `css=<selector>`, or a box `x,y,w,h` |
| `within=PX` | caps the distance |
| `nth=N` | picks among what's left, nearest first (`-1` is the last) |

### Speed and accuracy

- A read takes about 100 ms. The screen is captured at twice its size so small text reads better.
- Faster reading is on by default: the engine stays loaded, an unchanged capture is reused, and only
  changed areas are re-read. `PNEUMATIC_OCR_FAST=0` turns it off.
- When a read misses a word, a second look straightens, sharpens and re-reads each word-shaped blob
  on its own, several at once. `PNEUMATIC_OCR_RESCUE=0` turns it off.
- Reads from several tabs or threads run at the same time: each gets its own engine.
- Language: the Windows user's first OCR language, or `PNEUMATIC_OCR_LANG=de-DE`.
- OCR confuses look-alikes (it once read `0042-OL1` as `0042-OLI`). Use it to find something to
  click; check record numbers and names in the DOM, the database or a document.
- On other systems the calls fail with `OcrUnavailable` and say why.

The [[shape-shifter demo page|Demo-sites-and-the-drill]] times all of this on screens that keep
changing.

## Screen size, scaling and zoom

Nothing is locked to one screen. A screen is one setting: window size in CSS pixels, display scaling
and browser zoom, or `native` for the window exactly as it is.

| Setting | Means |
|---|---|
| `1280x720` | 1280 by 720, scaling 100%, zoom 100% (the runner's default) |
| `1920x1080@1.5` | 150% display scaling |
| `1366x768@1.25,zoom=110%` | 125% scaling and the page zoomed to 110% |
| `native` (or `off`) | no emulation (pneumatic-mcp's default) |

The first of these that is set wins:

1. per test: `Test::new(...).viewport("1920x1080@1.5")`, or `t.use_viewport(v)` before the first page
2. command line: `--viewport 1366x768@1.25`
3. `pneumatic.toml`: `viewport = "1280x720,zoom=125%"`
4. environment: `PNEUMATIC_VIEWPORT=native`
5. the default

Clicks, element boxes, screenshots and OCR boxes are all in CSS pixels of the page, never screen
pixels, so the same test clicks the same thing on every setting. `t.viewport()` tells a test which
one it runs on.
