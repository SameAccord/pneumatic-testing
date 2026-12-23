# Test outcomes, known issues and resuming a run

Every result a Pneumatic run reports has **one status**, from one list that the console, the
JUnit file, the HTML report, the JSON results, pneumatic-mcp and (later) telemetry all use. This
page covers that list, the known-issues file that ties expected failures to tickets, and the
result journal that lets a run that died part-way finish where it stopped. Stopping a run
whose application is down (`blocked`), retries by kind of failure, the heartbeat for Zabbix
and test-data cleanup are in [reliability.md](reliability.md).

## Statuses

| status | means | fails the run | JUnit | console |
|---|---|---|---|---|
| `passed` | passed on the first try, nothing healed | no | passed | `ok` |
| `flaky` | passed only on a retry | no | passed | `flaky` |
| `healed` | passed after self-healing replaced a selector | no | passed | `heal` |
| `fixed` | a known issue's test passes again: close the ticket | no (yes with `--strict-known-issues`) | passed | `FIXED` |
| `failed` | a check failed | **yes** | `<failure>` | `FAIL` |
| `error` | the test broke (not a failed check) | **yes** | `<error>` | `FAIL` |
| `known_issue` | failed the way a known issue says it does | no | `<skipped>` | `KNOWN` |
| `quarantined` | a parked flaky test failed (`--quarantine`) | no | `<skipped>` | `PARK` |
| `blocked` | could not run: a precondition failed or the application was down | no | `<skipped>` | `BLOCK` |
| `skipped` | not run on purpose | no | `<skipped>` | `skip` |

Only `failed` and `error` fail the run. When one result fits two statuses, the one a person must
act on wins: a known issue outranks quarantine. Failed tests also keep their `triage:` line
(real bug, environment, UI change...; see
[resilience-healing.md](resilience-healing.md#retry-and-diagnose-failure-triage)).

In code: `TestResult::status()` returns a `pneumatic::report::Status`; its `label()` is the
name above. `TestRun::counts()` has a count per status in `by_status` (each result counted
once), plus `known_issues`, `fixed`, `healed` and `blocked`. The HTML report sorts rows by what
needs a person (errors, failures, fixed, blocked, known issues, quarantined, then passes) and
shows a tile for each of the less common statuses when a run has any.

## Known issues

A known issue is a failure the team already knows about, with a ticket. While the ticket is
open, the test keeps running and its failure is reported as `known_issue` instead of failing
the build. The list is `.pneumatic/known-issues.json`; commit it, so adding an entry is a
reviewed change.

```json
{
  "issues": [
    {
      "test": "search finds a record",
      "ticket": "PNE-123",
      "summary": "search times out on names with accents",
      "match": "Timeout \\d+ms waiting for `#record`",
      "added": "2026-12-18",
      "expires": "2027-03-18"
    }
  ]
}
```

The rules that keep a known issue from hiding a bug:

- **`match` is required.** It is a regular expression searched in the failure's message and
  details. If the test fails some *other* way, the result is `failed` and gets a note: "failed
  in a way known issue PNE-123 does not describe".
- **Entries expire.** 90 days after they are added by default. After `expires` the entry no
  longer applies, the failure fails the run again, and the run says the entry expired so
  someone renews it or removes it. `never` is allowed, and the list shows it.
- **A pass is news.** When the test passes, the result is `fixed`: the run says to close the
  ticket and remove the entry. With `--strict-known-issues` (for release builds) a `fixed`
  result fails the run until the entry is removed.
- **`test`** is the name the report shows. Without a ` [project]` suffix an entry covers the test
  in every project; with one, only that project.

Known issues are not quarantine. Quarantine parks tests that pass and fail at random, and the
runner manages that list itself. A known issue is a real, repeatable failure that someone
added by hand, with a ticket.

### Managing the list

```
cargo test --test e2e -- --known-issue-add "search finds a record" --known-issue-ticket PNE-123 --known-issue-summary "search times out on names with accents"
cargo test --test e2e -- --known-issues-list
cargo test --test e2e -- --known-issue-remove PNE-123
```

Without `--known-issue-match`, `--known-issue-add` takes the pattern from the test's failure
in the last run's journal: the first line of the message, escaped, with every number
generalised (`Timeout 30000ms` matches `Timeout \d+ms`). Check the pattern it prints. Narrow it
if the message is generic. `--known-issue-expires` takes a date, a number of days (`30d`) or
`never`.

| Flag | What it does |
|---|---|
| `--known-issues FILE` | the list (default `.pneumatic/known-issues.json`, read when it exists) |
| `--no-known-issues` | ignore the list: every failure fails the run |
| `--strict-known-issues` | a known issue whose test passes fails the run |
| `--known-issue-add NAME` | add an entry, then exit (with `--known-issue-ticket`, `--known-issue-match`, `--known-issue-summary`, `--known-issue-expires`) |
| `--known-issue-remove NAME\|TICKET` | remove the entries of a test or a ticket, then exit |
| `--known-issues-list` | print the list as a table, then exit |

At the end of a run the console lists fixed, expired and mismatched entries under
`known issues:`. JUnit writes a matched failure as `<skipped message="known issue PNE-123:
...">`, with the failure in `system-out`. Azure DevOps, Jenkins and GitLab therefore show it
without failing the build.

## Result journal and `--resume`

Each test's result goes to `test-results/journal.jsonl` (the `--output` folder) the moment the
test finishes, after its retries. Each line is flushed to disk before the next result counts.
If the run dies (a reboot for Windows updates, the runner killed for memory, a power cut),
nothing it already ran is lost.

```
cargo test --test e2e -- --resume
```

`--resume` reads the journal and keeps every finished result. It runs only the tests that had
not finished, then writes the reports for the whole run. Kept results carry a note, "result
kept from the interrupted run (--resume)", so the report shows which ones ran earlier.

- A line cut short by the crash is skipped when the journal is read. A resumed run first
  rewrites the journal without it, so new lines never follow a broken one.
- Kept failures count toward `--max-failures`. The history and quarantine count each test
  once: kept results the interrupted run had already counted are not counted again.
- Kept results are matched against the known-issues list as it is when you resume, so an
  entry added after the crash applies to them too. The journal holds each result before
  `--strict-known-issues`; the resumed run applies its own setting.
- Tests are matched by name. Tests in the journal that this run did not select are left out.
  A resume can't keep a result for a test that was renamed.
- Without `--resume`, a run starts a new journal.
- `--known-issue-add` reads the same file to take a failure's pattern.

Each line is one JSON object: `{"type":"start", "run", "started_at", "pid", "tests",
"resumed"}` when a run (or a resumed run) begins, and `{"type":"result", "result": {...},
"cause", "findings"}` for each finished test. `{"type":"end", "recorded": [...]}` is written
when a run ends normally, including one the breaker or `--max-failures` stopped. It lists the
tests counted in the history and quarantine, so a `--resume` after it does not count them
twice. A run that crashed has no end line; its resume counts the kept results. `result` is the same `TestResult` as in the JSON
report, with its status fields (`known_issue`, `quarantined`, `healed`, `blocked`).
