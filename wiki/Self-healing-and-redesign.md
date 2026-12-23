# Self-healing, redesign runs and flaky tests

Tests break for two very different reasons:

- **The app changed in a way a user wouldn't care about**: a renamed button, a new test id, a field
  that moved.
- **The app really changed**: a feature is gone, a flow is different, or there's a bug.

Pneumatic tries to tell those apart on its own, recover from the first kind, and **never hide the
second**. Full reference:
[docs/resilience-healing.md](https://github.com/SameAccord/pneumatic-testing/blob/main/docs/resilience-healing.md).

## The rules everything here follows

- **A heal is always reported.** Every healed selector is a `drift:` line in the result, in
  `drift.json` and in the trace.
- **A missing feature is never healed.** With a feature inventory of the old version, every heal is
  checked against it first. If the feature is gone, the heal is refused and the failure says so.
- **No test file is changed for you.** Redesign mode writes a patch for a person to review.
- **Heals are conservative.** A lookalike needs a score of at least 0.8 and a 0.15 lead over the
  next candidate, and is never an element that says delete, remove or sign out when the original
  didn't.
- **Low-confidence heals wait for a person.** Only heals at or above the auto-accept level (0.9 by
  default) are accepted on their own.

## Self-healing locators

```
cargo test --test e2e -- --self-heal
```

When a selector stops matching (after 2 s by default, so a slow page isn't mistaken for a changed
one), Pneumatic looks for the element the selector meant. It uses the element's saved fingerprint
(test id, accessible name, id, label, text, link target, role and more) from
`.pneumatic/fingerprints.json`, learned on earlier green runs. If one candidate clearly wins, the
test carries on and the result says what happened:

```
drift: `#go` -> `[data-testid="submit"]` (renamed, score 0.91, next 0.40)
```

`moved` means the same element under a new selector; `renamed` means its name or text changed too.

| Flag | What it does |
|---|---|
| `--self-heal` | turn healing on |
| `--fingerprints FILE` | where fingerprints live (default `.pneumatic/fingerprints.json`) |
| `--fail-on-drift` | a healed test still fails, so the drift gets fixed in the test |

## Heal approval

| Score | What happens |
|---|---|
| below 0.8, or under 0.15 ahead of the runner-up | no heal: the selector fails as before |
| 0.8 up to the auto-accept level | the test carries on, then **fails** and the heal waits for a person |
| at or above auto-accept (0.9 default) | accepted and reported as drift |

There is one exception: from 0.5, when the feature inventory found the element renamed (same field
name or id), the heal is also queued for a person.

Waiting heals live in `.pneumatic/heal-approvals.json`. Commit that file so every machine and CI run
uses the same decisions.

```
cargo test --test e2e -- --heal-list
cargo test --test e2e -- --approve-heal ID
cargo test --test e2e -- --reject-heal all
```

`--heal-auto-accept X` changes the level (0.5 to 1). An approved heal is accepted from then on; a
rejected one is never made again.

## Feature inventory

The inventory lists what each page offers: headings, buttons, links and where they go, form fields
and their labels, tabs and menus. No field values, and personal data is masked.

```
cargo test --test e2e -- --features-record .pneumatic/features.json   # on the old version
cargo test --test e2e -- --self-heal --features .pneumatic/features.json   # on the new one
```

It records every page a test acts on, not just where it ends.

## Redesign runs

Point the suite at a redesigned UI with `--redesign`. The run writes `test-results/redesign/`:

- `redesign-report.md` and `.json`: missing features first, then flow changes, then moved and
  renamed elements, then layout-bound selectors.
- `proposed-locators.patch`: a diff that replaces each moved or renamed selector in your test
  sources (`--sources DIR`, default `tests` and `src`). **It is never applied for you.** Review it,
  then `git apply test-results/redesign/proposed-locators.patch`.

In a redesign run, heals waiting for approval don't fail tests; they get their own section in the
report and stay out of the patch.

**Locator lint** (`locator_lint` in pneumatic-mcp) flags selectors tied to layout: `:nth-child`,
indexed XPath, long chains, generated ids and classes, and framework-scoped attributes. Fixing those
ahead of a redesign makes healing far less necessary.

## Failure triage

Every failed or flaky test gets a `triage:` line with its kind and the next step:

| Kind | Typical signal | Next step |
|---|---|---|
| missing feature | a heal was refused because the inventory says the feature is gone | ask whether it was removed on purpose |
| flow changed | the feature moved to another page | update the test's steps |
| UI change | passed with drift, or similar elements exist | review the drift or the patch |
| real bug | server errors, Blazor's error bar, a wrong value | file a bug with the trace |
| flaky | passed on retry, or a timing cause | look at the wait |
| environment | low memory, high CPU, browser startup, a crashed tab | fix the machine, not the test |
| test problem | the test's own code | fix the test |

With `--retry-policy smart` (the default), the runner doesn't retry what triage calls a real bug,
missing feature, changed flow, UI change or test problem.

## Masked visual checks

```rust
let opts = ScreenshotOptions {
    mask: vec!["[data-field=name]".into(), "#visit-date".into()],
    mask_dynamic: true,           // also hide clocks, timers, spinners, progress bars
    min_region_pixels: 20,        // ignore specks smaller than this
    ..Default::default()
};
pneumatic::expect_page(&tab).to_have_screenshot("record-summary.png", &opts).await?;
```

- The page is stabilized first: fonts loaded, animations and the caret off, Blazor ready.
- **Every mask must match something.** If one matches nothing, the check stops before capturing, so
  a stale mask can't leak a name or date into a baseline.
- Anti-aliased edges are ignored. On failure, the baseline, actual and diff images go into the run
  folder.
- Baselines change only on purpose: `--update-baselines` (or `--update-snapshots`). They're written
  masked, so they're safe to commit; review a new one like code.

## Flaky quarantine

With `--quarantine`, a test that passes only on retry (or that the history calls flaky) is parked in
`.pneumatic/quarantine.json`. It still runs and still shows in every report as `PARK`, but its
failures don't fail the run. It's released after 10 clean passes in a row, or straight away if it
starts failing every attempt (that's a real failure).

| Flag | What it does |
|---|---|
| `--quarantine` | use the quarantine this run |
| `--quarantine-list` | show parked tests |
| `--quarantine-add NAME` | park a test by hand |
| `--release-quarantine NAME\|all` | release parked tests |
| `--quarantine-release-after N` | clean passes before release (default 10) |

Without `--quarantine` the file is ignored, so a release build can still insist on a clean suite.

## Known issues

A real, repeatable failure with a ticket belongs in `.pneumatic/known-issues.json` instead of the
quarantine. While it fails the way the entry says, it's reported as `known_issue` and doesn't fail
the run. When it passes again it's reported as `fixed`, so you know to close the ticket.

```
cargo test --test e2e -- --known-issue-add "checkout_total" --known-issue-ticket QA-123
cargo test --test e2e -- --known-issues-list
```

`--strict-known-issues` makes `fixed` fail the run too. Details:
[docs/outcomes.md](https://github.com/SameAccord/pneumatic-testing/blob/main/docs/outcomes.md).

## Result statuses

| Status | Means | Fails the run |
|---|---|---|
| `passed` | passed first time, nothing healed | no |
| `flaky` | passed only on a retry | no |
| `healed` | passed after a selector was healed | no |
| `fixed` | a known issue's test passes again | no (yes with `--strict-known-issues`) |
| `failed` | a check failed | **yes** |
| `error` | the test broke | **yes** |
| `known_issue` | failed the way a known issue says | no |
| `quarantined` | a parked flaky test failed | no |
| `blocked` | couldn't run (precondition failed or app down) | no |
| `skipped` | not run on purpose | no |

See it all working on [[the Order desk drill|Demo-sites-and-the-drill]].
