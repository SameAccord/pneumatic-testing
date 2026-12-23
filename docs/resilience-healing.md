# Test resilience: self-healing, heal approval, triage, feature inventory, redesign mode, masked visual checks, flaky quarantine and input fuzzing

Tests break for two very different reasons: the app changed in a way that does not matter to a
user (a renamed button, a new test id, a field that moved), or the app really changed (a
feature is gone, a flow is different, a bug). This page is about telling those apart
automatically, recovering from the first kind without hiding the second, and leaving every
change to a test for a person to review.

Not to be confused with [resilience.md](resilience.md), which covers infrastructure drills
(killing browsers, starving memory) for the runner itself.

## The rules everything here follows

- **A heal is reported, never silent.** Every healed selector is a "locator drift" line in the
  test result, in `drift.json` and in the trace. `--fail-on-drift` turns drift into a failure.
- **A missing feature is never healed.** When a feature inventory of the old version is given,
  every heal is checked against it first. If the inventory says the element's feature is
  missing (or moved to another page), the heal is refused and the failure says so.
- **No test file is changed automatically.** Redesign mode writes a patch file. You review it
  and apply it with `git apply` yourself.
- **Heals are conservative.** A lookalike needs a score of 0.8 and a 0.15 lead over the next
  one, and is never an element that says delete, remove, sign out... when the original did not.
  Snapshot `ref=` selectors, XPath and chains into frames are never healed.
- **A low-confidence heal waits for a person.** Only a heal scoring at or above the
  auto-accept level (0.9 by default) is accepted on its own. One below it still lets the test
  go on, but the test fails and the heal goes to an approval queue until someone approves or
  rejects it.
- **A flaky test is parked, not hidden.** In quarantine it still runs and its result is still
  in every report, marked as quarantined; it just does not fail the run.
- **Visual baselines never hold masked content.** A mask that covers nothing stops the check
  before anything is captured, so names, dates or record numbers cannot leak into a baseline
  because a selector went stale.
- **Active checks are gated.** Input fuzzing only runs with `allow_active: true`
  (`pneumatic-mcp --allow-active-checks`), on test environments, with non-destructive values.

## Self-healing locators

When a selector matches nothing for a while (2 s by default, at most half the action's timeout:
a slow page is not a changed page), the tab looks for the element the selector meant, using:

1. the saved fingerprint of the element (role, accessible name, test id, id, label, text,
   where a link goes, name attribute, placeholder, type, tag), from `.pneumatic/fingerprints.json`, a test's
   `.locators.json`, or learned on an earlier green run;
2. otherwise the selector itself (`#save-button` suggests id `save-button`, `text=Save`...).

It scores every candidate (test id 5, name 4, id 3, label 3, text 3, link target 3, role 2,
name attribute 2, placeholder 2, type 1, tag 1) and uses the best one only when it clearly wins.
A link's target is its path with ids masked (`/records/:id`), as the feature inventory keeps
it, and counts only when it is the same page: a top navigation moved into a sidebar renames
every id, but Reports still goes to the reports page. The redirect
holds for the rest of the test, and the drift line says what happened:

```
drift: `#go` -> `[data-testid="submit"]` (renamed, score 0.91, next 0.40)
```

`moved` means the same element (same name and role) under a new selector; `renamed` means its
name or text changed too.

```rust
tab.set_self_healing(
    SelfHealing::new()
        .with_fingerprints_file(Path::new(".pneumatic/fingerprints.json"))?
        .with_features_file(Path::new(".pneumatic/features.json"))?,
);
// ... the test ...
for d in tab.drift() { println!("{}", d.line()); }
```

pneumatic_test: `--self-heal` (fingerprints from `--fingerprints FILE`, learned from passing
tests without drift), `--fail-on-drift`. pneumatic-mcp: the `self_heal` tool.

## Feature inventory

`features::capture(tab)` lists what a page offers: headings, buttons, links and where they go,
form fields with their labels and whether they are required, tabs and menus, and which
controls repeat per row. No field values; personal data is masked. Paths with ids become
`/records/:id`. `features::crawl` follows same-origin links (never logout, delete, reset...).

Record the old version, then diff the new one:

```
cargo test --test e2e -- --features-record .pneumatic/features.json   # on v1
cargo test --test e2e -- --self-heal --redesign                       # on v2
```

With `--features-record` or `--redesign`, the runner records every page a test acts on (each
the first time an action is about to act on it), as well as the page the test ends on. A
button added to a page a test only passes through, such as an order opened and left with
Back, is then listed as new.

The diff lists, in this order: missing features (a finding for a person, not a broken
test), pages gone, flows that lost a link, renamed features, features moved to another
page, and new features and pages (which need tests). pneumatic-mcp: `feature_inventory` with
`save` and `diff`.

## Retry and diagnose: failure triage

Every failed or flaky test gets a triage line from the signals the runner already has: the
error kind, the timeout diagnosis, similar elements in the message, locator drift, app errors,
the history, and what the feature inventory says.

| Kind | Typical signal | Next step |
|---|---|---|
| missing feature | a heal was refused because the inventory says the feature is gone | ask whether it was removed on purpose; file a bug or retire the test |
| flow changed | the feature moved to another page, or nothing similar is on the page | update the test's steps |
| UI change | passed with drift, or similar elements exist | review the drift or the patch |
| real bug | app errors (500s, Blazor's error bar) or a wrong value | file a bug with the trace |
| flaky | passed on a retry, or a timing cause (requests in flight, slow navigation) | look at the wait |
| environment | low memory, high CPU, browser startup, the tab crashed | fix the machine, not the test |
| test problem | the test's own code (bad selector syntax, a panic) | fix the test |

```
triage: UI change (high): `#go` was healed to `[data-testid="submit"]` ... Next: ...
```

pneumatic-mcp: `failure_triage`. The timeout report, trace and screenshot stay as before.

## Redesign mode (baseline run on a new UI)

Write tests against intent (roles, labels, test ids), then point the suite at the redesigned
UI with `--redesign` (it implies self-healing without learning). The run writes
`test-results/redesign/`:

- `redesign-report.md` / `.json`: missing features first, then flow changes (for a person),
  then moved and renamed elements (fixable by a selector change), then layout-bound selectors
  found by the lint;
- `proposed-locators.patch`: a unified diff replacing each moved or renamed selector in the
  test sources (`--sources DIR`, default `tests` and `src`), keeping the quote style. It is
  never applied: review it, then `git apply test-results/redesign/proposed-locators.patch`.

Selectors that two different heals disagree on are left out of the patch and listed.

### Locator lint

`baseline::lint_selector` and `lint_sources` flag selectors bound to layout: `:nth-child`,
`:nth-of-type`, `:first-child`, absolute or indexed XPath, chains of more than three steps,
generated ids (long digit runs, hex, colons), generated classes (`css-`, `sc-`, `jss12`,
`Mui...-12`, `svelte-`), and framework-scoped attributes (`data-v-`, `_ngcontent`, Blazor's
`b-xxxxxxxxxx`). pneumatic-mcp: `locator_lint`.

## Heal confidence and approval

Every heal has a score from 0 to 1 (how many of the fingerprint's signals the new element
shares, weighted: test id, name, label, text, role, neighbours). Three levels decide what
happens to it:

| Score | What happens |
|---|---|
| below 0.8 (`min_score`), or less than 0.15 ahead of the runner-up | no heal: the selector fails as before, except as in the next row |
| 0.5 up to 0.8, when the feature inventory on its own found the element renamed (same field name, same id...) and the best match is the element it was renamed to | as the next row: the test goes on with the heal, fails, and the heal waits for a person (never accepted on its score) |
| 0.8 up to the auto-accept level | the test goes on with the heal, then **fails** with "heal(s) scored below the auto-accept level and wait for a person"; the heal is queued with an id |
| at or above the auto-accept level (0.9 by default) | accepted on its own and reported as drift, as before |

When a test times out while an action is still waiting for its element, the action's own
message never shows, so the test's timeout message adds why self-healing did not act (the
inventory says the feature is missing, the best match scored too low...).

A heal a person approved is accepted from then on whatever its score; one they rejected is
never made again (the selector fails, so the test gets fixed). The feature inventory check
still comes first: a heal onto a feature the inventory marks missing is refused at any score.

The queue and the decisions live in `.pneumatic/heal-approvals.json`. Each waiting heal has a
short id, the old and new selector, the score and the runner-up, why it scored that way, the
tests that hit it, the page (query values masked) and the inventory verdict. Commit the file,
so every machine and CI run uses the same decisions.

| Flag | What it does |
|---|---|
| `--heal-auto-accept X` | the auto-accept level, 0.5 to 1 (default 0.9; never below `min_score`) |
| `--heal-approvals FILE` | the queue and decisions file (default `.pneumatic/heal-approvals.json`) |
| `--heal-list` | print the waiting heals and the decisions, then exit |
| `--approve-heal ID\|all` | approve waiting heals by id, then exit |
| `--reject-heal ID\|all` | reject waiting heals by id, then exit |

In a `--redesign` run waiting heals do not fail the test (the run is there to collect the
changes), and `redesign/report.md` lists them in their own section, "Heals waiting for approval
(not in the patch)": `proposed-locators.patch` holds only heals that were accepted.

```rust
let policy = SelfHealing::default()
    .auto_accept(0.95)
    .with_approvals_file(Path::new(".pneumatic/heal-approvals.json"))?;
```

In pneumatic-mcp, `self_heal` takes `auto_accept` and `approvals_file`, and `heal_approvals`
lists the queue and records decisions (`action`: `list`, `queue`, `approve`, `reject`, with
`ids`). An agent should never approve a heal that a person has not looked at.

## Masked visual checks

`to_have_screenshot` (on a page or an element), `assert_png` and the `visual_check` tool
compare a screen with a baseline per screen name. Before capturing, the check:

1. **Stabilizes the page** (`stabilize`, on by default): waits for web fonts (at most 3 s) and
   two animation frames, waits for the Blazor circuit when the Blazor hook is installed, and
   turns off animations, transitions and the text caret.
2. **Fixes the viewport** when `viewport: Some((w, h))` is set (device scale 1, so zoom is
   always 100%), and puts it back afterwards.
3. **Checks the masks** (`strict_masks`, on by default): every mask selector must match at
   least one visible element. If one matches nothing, the check stops **before any capture**
   and names the selector. This keeps a stale mask from letting a name, date or record number
   into a baseline.
4. **Masks** each match with a solid box. `mask_dynamic: true` adds the usual moving parts
   (`DYNAMIC_MASKS`: `time`, timers, progress bars, `[aria-busy=true]`, spinners, loading
   indicators and anything marked `data-dynamic`); these are allowed to match nothing.

The comparison then ignores what is noise:

- **Anti-aliasing** (`ignore_anti_aliasing`, on by default): a pixel that differs only because
  an edge was smoothed differently (judged by its neighbours, as pixelmatch does) is not
  counted.
- **Small regions** (`min_region_pixels`, default 0): differing pixels are grouped into
  touching areas, and areas smaller than this are not counted. A real change (a new button, a
  moved panel) is one large area and still fails.

When it fails, the message gives the counted pixels, the areas and what was not counted, and
three images go into the run folder (`<output>/visual/` in pneumatic_test,
`<output-dir>/visual/results/` in pneumatic-mcp): the baseline, the actual and a diff (red:
counted, yellow: anti-aliasing, orange: areas below the size limit).

Baselines change only on purpose: `--update-baselines` (same as `--update-snapshots`) in
pneumatic_test, `update_baseline: true` in `visual_check`. Agents are told never to pass it
unless a person asked for a new baseline. Baselines are written masked, so they are safe to
commit; review a new one like code.

```rust
let opts = ScreenshotOptions {
    mask: vec!["[data-field=name]".into(), "#visit-date".into()],
    mask_dynamic: true,
    min_region_pixels: 20,
    viewport: Some((1280, 800)),
    ..Default::default()
};
pneumatic::expect_page(&tab).to_have_screenshot("record-summary.png", &opts).await?;
```

## Flaky quarantine

With `--quarantine`, a test that keeps flaking is parked instead of blocking the run:

- **Parked:** a test that failed and then passed on a retry, or one the flaky history already
  calls flaky. The reason (with the first failure) and the date go into
  `.pneumatic/quarantine.json`.
- **While parked:** the test still runs. If it fails, the run does not fail: the console shows
  `PARK` with the reason, JUnit writes it as `<skipped message="quarantined: ...">` with the
  failure in `system-out`, and the HTML report counts it in its own "quarantined (not failing
  the run)" tile and row style. The summary line adds "N quarantined (not failing the run)".
- **Released:** after 10 clean passes in a row (`--quarantine-release-after N`, 0 never), or
  when the history says the test is broken (it fails every attempt), because that is a real
  failure and must fail the run again. Each release is printed with its reason.

| Flag | What it does |
|---|---|
| `--quarantine` | use the quarantine for this run (park, report, release) |
| `--quarantine-file FILE` | default `.pneumatic/quarantine.json` |
| `--quarantine-release-after N` | clean passes in a row before a parked test is released (default 10) |
| `--quarantine-list` | print the parked tests, then exit |
| `--quarantine-add NAME` | park a test by hand, then exit |
| `--release-quarantine NAME\|all` | release parked tests, then exit |

Without `--quarantine` the file is ignored and every failure fails the run, so a release build
can still insist on a clean suite. Commit the file so the whole team sees what is parked.

In pneumatic-mcp, `test_quarantine` lists, adds and releases parked tests (`action`, `names`,
`reason`), and `test_run` with `quarantine: true` runs the suite with `--quarantine` and lists
parked failures as `PARKED` instead of failures.

A failure that is real and repeatable, with a ticket, belongs in the known-issues list instead
of the quarantine; see [outcomes.md](outcomes.md#known-issues).

## Input fuzzing (active, gated)

`inputfuzz::check` types awkward but harmless values into the visible text and number fields
of the pages the test opened, as the signed-in user in a fresh context, one value per fresh
page load:

| Class | Values |
|---|---|
| quote | a lone `'` or `"` after a marker |
| template | `{{7*191}}`, `${7*191}`, `<%= 7*191 %>`, `#{7*191}` (1337 next to the marker means evaluation) |
| long | 5000 characters |
| unicode | right-to-left override, combining marks, emoji with a zero-width joiner |
| numeric | `-1`, `0`, `2147483648`, `1e309`, `NaN` (number fields only) |
| format | `%s%n%x{0}` |
| crlf | a line break and a made-up `X-Pneumatic` header |
| html | a harmless custom tag |

There is no `DROP`, `DELETE`, `UPDATE`, `INSERT`, `UNION`, `OR 1=1` and no time-based value
(`SLEEP`, `WAITFOR`, `BENCHMARK`); a unit test checks the list. Fields are not submitted unless
`submit` is true. Findings: server errors (500+), database errors and stack traces that were
not on the page before, template evaluation, header injection, HTML parsing, Blazor's error bar
and console errors, each with the field, the class and masked evidence.

It needs `allow_active: true` (pneumatic-mcp: `--allow-active-checks` and the
`input_fuzz_check` tool). Test environments only. It supports a pen test, it does not replace
one.

## What was tested

The scoring, picking, inventory diff, triage, lint, patch (applied with `git apply --check` in
a unit test, including CRLF files), the payload list and the analysis of fuzzing results have
unit tests, and `L.features` has a jsdom test. Heal approval (scores, decisions, the queue
file, the patch leaving waiting heals out), the quarantine (parking, release rules, JUnit and
HTML output, the summary) and the visual comparison (anti-aliasing, region sizes, the mask
check message) have unit tests, and `maskCounts` has a jsdom test. The browser side (healing
inside a live wait, crawling, fuzzing a real page, stabilizing and masking a live screen, the
fixed viewport, the Blazor wait before a shot) has not been run in a browser yet.
