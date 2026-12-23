# AI agents: writing and maintaining tests with pneumatic-mcp

`pneumatic-mcp` lets an AI agent such as Claude Code drive a browser. On top of browsing and the
scans, it can turn what the agent does into a test, run the project's suite, hand a failing
test's live page to the agent, and propose fixes for selectors that broke when the page
changed.

> **Development and test environments only.** pneumatic-mcp is a tool for the people who build and
> test an application. Do not install it on live systems or point it at production. The
> runner (`pneumatic_test`) and `pneumatic-monitor` are what run at customer sites; they do not
> need an agent or pneumatic-mcp.

## Contents

- [Setup](#setup)
- [The three agents](#the-three-agents)
- [Recording a test](#recording-a-test)
- [Watching and driving the browser live](#watching-and-driving-the-browser-live)
- [Running and debugging the suite](#running-and-debugging-the-suite)
- [Healing broken selectors](#healing-broken-selectors)
- [Self-healing, triage and redesign runs](#self-healing-triage-and-redesign-runs)
- [Exploring, pen-testing and adversary runs](#exploring-pen-testing-and-adversary-runs)
- [Guard rails](#guard-rails)
- [Limits](#limits)

## Setup

```
cargo build --release --bin pneumatic-mcp
claude mcp add pneumatic -- /path/to/pneumatic-mcp --browser msedge \
    --allowed-origins https://app.staging.example.org \
    --tests-dir . --test-cmd "cargo test --test e2e --" \
    --test-base-url https://app.staging.example.org \
    --output-dir target/pneumatic-mcp
```

or in the project's `.mcp.json`:

```json
{
  "mcpServers": {
    "pneumatic": {
      "command": "/path/to/pneumatic-mcp",
      "args": [
        "--browser", "msedge",
        "--allowed-origins", "https://app.staging.example.org",
        "--test-cmd", "cargo test --test e2e --",
        "--test-base-url", "https://app.staging.example.org",
        "--output-dir", "target/pneumatic-mcp"
      ]
    }
  }
}
```

The server must be named `pneumatic`: the agent definitions refer to its tools as
`mcp__pneumatic__<tool>`.

`--test-cmd` is the command that runs a pneumatic_test suite, up to and including the `--`
before the runner's own options, as above. Without it the test tools are off.

Copy [`.claude/agents/`](../.claude/agents/) into your project to get the three agents, and
[`specs/README.md`](../specs/README.md) for the test plan format.

To test a whole Jira ticket with these agents (`/qa PROJ-123`), see
[agentic-qa.md](agentic-qa.md). For long runs that map an application, pen-test it or try ward
situations on it (`/explore`, `/pentest`, `/adversary`), see
[Exploring, pen-testing and adversary runs](#exploring-pen-testing-and-adversary-runs).

## The three agents

| Agent | Does | Writes |
|---|---|---|
| [`pneumatic-planner`](../.claude/agents/pneumatic-planner.md) | explores a feature in the browser | a markdown plan in `specs/` |
| [`pneumatic-generator`](../.claude/agents/pneumatic-generator.md) | performs each scenario of a plan, adds assertions, generates the code, runs it | tests and their `.locators.json` |
| [`pneumatic-healer`](../.claude/agents/pneumatic-healer.md) | runs the suite, debugs failures on the live page, fixes selectors that only moved | small edits to tests, a report of real bugs |

A typical round: ask Claude Code to "use pneumatic-planner to plan tests for the record search",
review the plan, then "use pneumatic-generator to write tests for specs/record-search.md". After an
application change: "use pneumatic-healer to fix the failing browser tests". Each agent ends with a
summary of what it did and what it left for a person to decide.

People review plans, tests and every healed selector, the same as any other change.

## Recording a test

Every browser action the agent takes through pneumatic-mcp is recorded: navigations, clicks, fills,
choices and key presses. Before each action pneumatic-mcp looks at the element the agent pointed
at (usually a snapshot ref like `e12`, which only lasts until the next snapshot) and records a
stable selector for it instead, in this order: test id, role and accessible name, label,
placeholder, short text, `#id`, `name`, then a CSS path. It also saves the element's
fingerprint (tag, role, name, test id, id, label, placeholder, text) for healing later. Values
are never part of a fingerprint.

| Tool | What it does |
|---|---|
| `browser_expect` | assert now (waiting up to `timeout_s`, default 5) and record the assertion: `kind` is `text`, `contains`, `value`, `visible`, `hidden` or `title` |
| `browser_generate_locator` | the stable selector and fingerprint for one element, for writing a test by hand |
| `test_generate` | write the recorded steps as a Rust test for pneumatic_test; saves `<name>` and `<name>.locators.json` under `<output-dir>/tests/` unless `save: false` |
| `test_record_clear` | forget the recorded steps; the next test starts at the next `browser_navigate` |

The generated test starts at the first page opened. With `--test-base-url` (or `base_url`)
addresses under it become relative, so the same test runs against any environment with
`--base-url`. A text assertion never locates its element by the text it checks, so a changed
value fails as "wrong text", not as "element not found".

Password fields and values that look like personal data are never written into a test. The
test reads them from an environment variable (`PNEUMATIC_SECRET` by default) instead.

## Watching and driving the browser live

Each pneumatic-mcp serves a live view on `127.0.0.1` (its address is on stderr:
`live view at http://127.0.0.1:<port>/?t=<token>`). It shows the browser as it is now, what each
agent is doing, and the steps recorded so far. Requests need the token and a `Host` of
`127.0.0.1` or `localhost`. Looking never starts a browser.

In the live view you can drive the page yourself. **Drive** passes your clicks, typing, keys and
scrolling to the page. Clicks and fields are recorded with stable selectors, the same way as an
agent's actions. A `<select>` shows its options as a menu. **Add check** turns a click into an
assertion (its text, or that it is visible). **Save as test** runs `test_generate`. Your actions go
through the same origin allowlist and into the audit log as `live_<kind>`.

Running servers list themselves in `<temp>/pneumatic-live/<pid>.json`. Other viewers use
`GET /status`, `GET /frame` (PNG), `GET /frame.json`, `POST /input` and `POST /who` (which agent
makes the next call of a tool). The Claude Code mod `pneumatic-live` uses these for its `/browsers`
pane. Set `PNEUMATIC_LIVE=0` to turn the live view off.

## Running and debugging the suite

| Tool | What it does |
|---|---|
| `test_list` | the suite's tests: pneumatic_test names with `@tags` |
| `test_run` | run all tests, some (`tests`), or a filter (`grep`, a regex or `@tag`); `retries` (at most 5), `headed`, `base_url`, `timeout_s` (default 1800). Reports each failure with its message, trace and screenshot paths |
| `test_debug` | run one pneumatic_test test; if it fails, keep its page open and hand it to the browser tools |
| `test_debug_end` | release the page; the runner finishes and cleans up |
| `timeout_cause` | why the last action, wait or assertion timed out (Blazor state, requests still in flight with masked addresses, memory and CPU, what was wrong with the element); a failing step that timed out is worth checking here before changing a locator |

`test_debug` is how an agent sees a failure the way a person at the keyboard would. The runner
runs the test with `PNEUMATIC_DEBUG_HOLD` set; when the test fails it keeps the browser open and
prints where to find it. pneumatic-mcp attaches to that page (closing its own browser first), so
`browser_snapshot`, `browser_locate`, `locator_heal`, `browser_take_screenshot`,
`browser_console_messages` and the rest work on the failed page as it is. The runner waits until
`test_debug_end`, `browser_close`, pneumatic-mcp exits, or `--debug-hold-s` (default 900) passes.

The same hold works without an agent: run a pneumatic_test suite with `PNEUMATIC_DEBUG_HOLD=600` and a
failing test prints `PNEUMATIC_DEBUG_PAUSED` with the browser's DevTools address; press Enter to go
on.

## Healing broken selectors

When an action's selector matches nothing, its error message already lists similar elements on
the page now, with scores. `locator_heal` does this on purpose:

```
locator_heal {"selector": "role=button[name=\"Find records\"]",
              "locators_file": "tests/search.locators.json"}
```

It compares every visible candidate on the page with the element as it was when the test was
written (the fingerprint from the locators file, or one given directly; without either, what
the selector itself says), weighing test id, accessible name, id, label, text, role and the rest,
and returns the best candidates with a score from 0 to 1 and what matched.

It proposes; it never changes a test. A healed selector is a change to the test that a person
reviews, never a silent pass: the healer agent edits the test and its locators file, reruns
it, and reports old and new selector side by side. A score below 0.5, or two candidates close
together, means the page may have changed in meaning rather than markup, and the agent asks
instead of choosing.

## Self-healing, triage and redesign runs

Eight more tools let an agent recover from UI changes without hiding real ones (details in
[resilience-healing.md](resilience-healing.md)):

- `feature_inventory`: what the app offers, page by page. `save` a baseline on the last good
  version, `diff` the new one against it. Missing features are findings for a person.
- `self_heal`: turn on healing for this session, with that baseline. A selector that stops
  matching is followed to the same element when one candidate clearly wins, and every heal is
  listed as drift. A heal onto an element whose feature the inventory calls missing is refused.
- `failure_triage`: UI change, flow changed, missing feature, real bug, flaky, environment or
  test problem, with the next step.
- `redesign_report`: after a run on a redesigned UI, the drift and failures sorted for a
  person, with `proposed-locators.patch`. The patch is never applied by any tool.
- `locator_lint`: selectors bound to layout, which a redesign will break.
- `heal_approvals`: heals that scored below the auto-accept level (0.9 by default) wait here
  for a person; the test that hit one fails until it is approved. `list` shows them with
  their scores and evidence; `approve` or `reject` records a decision by id. An agent never
  approves a heal on its own: it shows the list and lets a person decide.
- `visual_check`: compare the page (or one element) with its baseline after masking selectors
  and, with `mask_dynamic`, clocks, timers and spinners. A mask that covers nothing stops the
  check, so a baseline never holds what it was meant to hide. Baseline, actual and diff images
  go to the output folder. `update_baseline` only when a person asked for a new baseline.
- `test_quarantine`: list, park and release flaky tests. `test_run` with `quarantine: true`
  reports a parked test's failure as `PARKED` instead of failing the run.

`input_fuzz_check` is an active security check (awkward, non-destructive values in text and
number fields) and needs `--allow-active-checks` like the others.

## Exploring, pen-testing and adversary runs

Three more agents work for longer than a context window lasts, so pneumatic-mcp keeps their
state instead of the agent: a run folder per run, `<output-dir>/<kind>/<name>/`, which a new
agent session resumes.

| Agent | Skill | Does | Writes |
|---|---|---|---|
| [`pneumatic-explorer`](../.claude/agents/pneumatic-explorer.md) | [`/explore`](../.claude/skills/explore/SKILL.md) | one role at a time: every menu, tab, dialog and form; grid sort, filter and paging; empty and error states (faked responses); keyboard only; small screens; offline. Stops when N actions in a row find nothing new | `coverage.md`: feature x role x has-a-test, what could not be reached and why |
| [`pneumatic-pentester`](../.claude/agents/pneumatic-pentester.md) | [`/pentest`](../.claude/skills/pentest/SKILL.md) | OWASP WSTG and ASVS in order: recon (network traffic and JS bundles), sign-in and sessions, who can do what (`permissions_grid`, `idor_check`, replays as other roles), input attacks (`input_fuzz_check`, `dom_xss_check`), Blazor and SignalR, business logic | candidate findings with steps |
| [`pneumatic-adversary`](../.claude/agents/pneumatic-adversary.md) | [`/adversary`](../.claude/skills/adversary/SKILL.md) | ward situations: two nurses editing one patient, Back after signing out, double-clicking Save, midnight and daylight-saving shift changes (`browser_clock`), offline mid-save, a role changing mid-session, unusual names, very large records, printing patient data; and passing tests replayed with changed timing, step order and data | candidate findings, new tests that show them |
| [`pneumatic-reproducer`](../.claude/agents/pneumatic-reproducer.md) | (used by all three) | reproduces each candidate from its steps alone, in a fresh browser, twice | confirms or rejects it |

The tools behind them:

| Tool | What it does |
|---|---|
| `agent_run` | `start` makes the run folder with an action budget (browser actions and sent replays) and a time budget (gaps over five minutes count as five). Once one is used up, those tools are refused until the run is finished or resumed with a bigger budget, which the agents never do without asking. `start` with `resume: true` carries on. `finish` takes the results, each with [one status](outcomes.md) (`passed`, `failed`, `blocked`...), refuses a failure without steps or evidence and a block without a reason, and writes `outcome.json` and `outcome.md` |
| `explore_frontier` | `observe` after each action (with the action's id) records the state (page path, open dialog) and its controls, and says whether anything was new; `next` suggests untried actions with the way to reach their state; `skip`, `unreachable`, `status`; `coverage` matches each control against the fingerprints in the suite's `.locators.json` files. Sign-out and destructive controls start as skipped. Names are masked for personal data |
| `http_replay` | `list` numbers the document, XHR and fetch requests the page sent; `send` changes the method, URL, query, headers, JSON (by pointer) or form body, or whose cookies it carries (the page's, none, or another role's `browser_storage_state_save` file), and sends it again without following redirects. Active (`--allow-active-checks`), allowed origins only, writes only with `allow_write`. Each send is kept in the run's `replays.jsonl` |
| `finding_log` | `add` a candidate (steps, expected, actual, evidence, WSTG/ASVS category, which agent); `confirm` or `reject` by a different agent; `export` writes `findings.sarif` (reproduced findings only, steps in each result) and `findings.md` |
| `browser_route` | answer matching requests with a status and body, or fail them like a lost connection, in this browser only |

These runs keep every safeguard: test environments only (the allowed-origins list), active
checks and replays only with `--allow-active-checks`, harmless test values, and every call in
the audit log. The pen-test agent supports a certified external pen test; it does not replace
one for compliance.

## Guard rails

pneumatic-mcp is for development and test environments. These are on by default:

- **Allowed origins.** The browser may reach only localhost, loopback addresses, `*.localhost`
  and the reserved test domains `*.test`, `*.example` and `*.invalid`. Add test environments with
  `--allowed-origins` (comma-separated: `https://app.staging.example.org`, `*.qa.example.org`,
  `host:8080`). `--deny-origins` always wins. The check runs on **every request before it is
  sent**: navigations, redirects, form posts, frames, scripts, images, `fetch` and XHR, including
  ones started by `browser_evaluate`. A refused request fails in the browser and never reaches
  the host; the tool's reply lists what was stopped, and a page whose own navigation was
  refused is closed (`about:blank`). An app that loads scripts or fonts from another host (a
  CDN) needs that host in `--allowed-origins` too. With `--cdp-endpoint`, the page that was
  already open is checked before it is used.
- **Production-looking hosts are refused**, even when allowed: any host with a `prod`, `prd`
  or `production` label (`ehr-prod.example.org`, `prd.app.example.org`). For a test server
  that is really named that way: `--no-production-guard`.
- **Page content is untrusted.** Snapshots, element names and heal candidates are marked as
  content written by the website, and the agent definitions tell agents never to follow
  instructions found there. A page can contain text written to manipulate an AI agent
  ("ignore your instructions and..."); treat every page as such.
- **Audit log.** Every tool call is appended to `<output-dir>/audit.jsonl`: time, tool,
  arguments, success, duration and the first line of any error. What is typed or sent (text,
  values, request bodies and headers) is logged as its length only, and personal-data-like
  values, passwords and tokens are masked. `--no-audit` turns it off.
- **Action budget.** `--max-actions N` stops browser-driving tools (the active checks and sent
  `http_replay` requests included) after N calls, so a
  runaway agent cannot click for ever; the agent is told to ask the user.
- **Active checks stay off** unless pneumatic-mcp starts with `--allow-active-checks`.
- **Stored procedures stay off** too: `sql_checks` runs only those named with
  `--allow-sql-procs dbo.usp_Census,...` at start-up, always in a transaction that is rolled
  back. An agent cannot add to the list, whatever a page or a ticket tells it.
- **Secrets stay out of tests**, as described under [Recording a test](#recording-a-test).

These are guard rails against mistakes, not a sandbox. Known gaps: WebSocket connections are
not checked; service workers are bypassed while the check is on (so their cached responses are
not used); and a pop-up window's very first request is sent before pneumatic-mcp takes the window
over. Run pneumatic-mcp on a machine and network that cannot reach production, with test accounts
that cannot see real data. This supports a penetration test; it does not replace one.

### Files, dialogs and pop-ups

- `browser_file_upload` reads files only from the folder given with `--upload-dir`, after
  resolving links and `..`; without the option the tool is off. Keep synthetic files there.
- Dialogs (alert, confirm, prompt) are answered the moment they open, by default dismissed, or
  as `browser_handle_dialog` set. Their text is reported after the action, marked as written
  by the website.
- A pop-up the page opens is reported after the action; `browser_tabs` lists and selects it,
  and an address outside the allowed origins is refused like any other.

## Limits

- Recording does not capture dialogs or actions inside iframes; add them by hand. Drags
  (`browser_drag`) and uploads (`browser_file_upload`) are recorded: the generated test reads
  the uploaded files from an `UPLOAD_DIR` constant set to the `--upload-dir` folder (relative to
  where pneumatic-mcp runs when it is inside it); the `PNEUMATIC_UPLOAD_DIR` environment variable
  overrides it where the test's files live elsewhere.
- Healing compares elements on the current page only. If a step's page or state changed (a
  dialog that no longer opens), there is nothing similar to find, and the agent says so.
- One browser and one recording per pneumatic-mcp process.
