# Reliability: when the application is down, retries, heartbeat, test data, order

These runner options keep a scheduled run honest when things go wrong around the tests. The
application may stop answering or a failure may not be worth a retry. The run itself may stop
coming, or a crash may leave test records behind. Statuses, known issues and `--resume` are in
[outcomes.md](outcomes.md).

| Option | Default | What it does |
| --- | --- | --- |
| `--health-url URL` | none | asked before the run and when the breaker trips; no answer or a 5xx means down |
| `--breaker N` | 5 | after N failures in a row that look like the application being down, stop and report the rest as `blocked` (0: never) |
| `--retry-policy smart\|all` | smart | smart: `--retries` skips failures that triage calls a real bug, missing feature, changed flow, UI change or test problem |
| `--heartbeat FILE` | none | JSON heartbeat at the start, every `--heartbeat-every` seconds (60) and at the end |
| `--zabbix-server HOST[:PORT]`, `--zabbix-host NAME` | none, this computer's name | send the heartbeat to the trapper item `pneumatic.runner.heartbeat` |
| `--test-data FILE` | `.pneumatic_test/test-data.jsonl` | ledger of records the tests created |
| `--keep-data` | off | keep this run's test data; the next run's sweeper removes it |
| `--order longest\|declared` | longest | with several workers, start the slowest tests (by history) first |

## When the application is down: the breaker

When the application goes down mid-run, every test after that fails the same way. Without a
breaker the nightly report lists 300 failures and the real story ("the server was down from
02:10") is hidden in them.

The runner counts failures that look like the application or the machine, not the test:

- triage says `environment` (the browser or tab died, low memory, the Blazor circuit dropped)
- a navigation failed (`net::ERR_CONNECTION_REFUSED`, `ERR_NAME_NOT_RESOLVED`, a reset...)
- the message names a 502, 503 or 504 (bad gateway, service unavailable, gateway timeout)

Any other result (a pass, a wrong value) starts the count again. Skipped tests do not count.
At `--breaker` failures in a row (default 5):

- **with `--health-url`**, the runner asks it. Any answer below 500 (a 401 or 404 too) means
  the server is up: the count starts again and the run goes on. The failures stay reported.
- **if the health check fails, or there is no `--health-url`**, the breaker trips. No new
  test starts, and the tests already running finish. Every test that did not run is reported
  as **blocked**, with the reason: `the application looks down: 5 failures in a row looked
  like the application or the machine, and the health check failed: GET
  https://ward.test/health: connection refused`. The run exits 1.

With `--health-url`, the runner also asks it **before the first test**. If the application is
down then, nothing runs and every test is blocked.

```
cargo test --test e2e -- --health-url https://ward-test.hospital.test/health --breaker 5
```

Blocked results are not written to the result journal. Once the application is back,
`--resume` keeps the results that did run and runs only the blocked tests. Blocked tests are
left out of the test history (they did not run), and JUnit shows them as skipped with
`blocked: <reason>`.

Pick a health URL that needs the application and its database, not the web server alone. An
ASP.NET Core `/health` endpoint with a database check does this.

## Retries by kind of failure

`--retries N` (or `Test::retries`) retries a failed test. Most failures a retry fixes are
timing, the machine or the network. A retry only hides a wrong value or a missing button,
and it costs the run that test's time again.

With `--retry-policy smart` (the default), after each failed attempt the runner triages the
failure ([resilience-healing.md](resilience-healing.md#retry-and-diagnose-failure-triage)). It does not retry
when triage says, with medium or high confidence:

| Triage | Retried? |
| --- | --- |
| flaky (timing), environment, unknown | yes |
| real bug (a wrong value, the app's error banner) | no |
| missing feature, flow changed, UI change | no |
| test problem (bad selector, script error) | no |

A result that was not retried carries a note: `not retried: triage says real bug (medium),
which a retry would only hide; --retry-policy all retries every failure`.

A test the history calls **flaky** is always retried, whatever triage says: on that test a
wrong value is often a race (a value read before the page finished loading). `--retry-policy
all` retries every failure, as before.

## Heartbeat: a dead-man's switch for Zabbix

A scheduled run that stops running sends no failures, so nothing in the reports looks wrong.
The scheduled task may have been disabled, the service account's password may have expired,
or the server was rebuilt. The heartbeat turns that silence into an alert.

```
pneumatic-tests.exe --heartbeat C:\ProgramData\Pneumatic\heartbeat.json ^
  --zabbix-server zabbix.hospital.test --zabbix-host WARD-TEST-01
```

The runner writes `{"run", "host", "pid", "state", "started_at", "updated_at", "tests", "done",
"failed", "blocked", "last_test", "summary"}`. It writes this when the run starts, every
`--heartbeat-every` seconds, and at the end with `state` `finished` or `stopped` (the breaker
or `--max-failures` stopped it). Times are Unix seconds. The file is replaced whole each time,
never half-written.

With `--zabbix-server`, the same JSON goes to the trapper item `pneumatic.runner.heartbeat` on
the host `--zabbix-host` (default: the computer's name). It uses the trapper protocol, like
`zabbix_sender`, with nothing extra to install. If Zabbix refuses it (no such item or host),
the runner warns once and the run goes on.

In Zabbix:

1. On the host, add an item: type **Zabbix trapper**, key `pneumatic.runner.heartbeat`, type of
   information **Text**.
2. Add a trigger for a run that has not reported. For a run every hour, allow 90 minutes:
   `nodata(/WARD-TEST-01/pneumatic.runner.heartbeat,90m)=1`.
3. Optionally, a dependent item with a JSONPath preprocessing step
   (`$.state`, `$.failed`, `$.blocked`) to trigger on a `stopped` run or on failures.

Without trapper access, use the file. The Zabbix agent's `vfs.file.time[C:\ProgramData\Pneumatic\heartbeat.json,modify]`
with a trigger such as `now()-last(...)>5400` does the same job.

## Test data: run IDs, cleanup and the sweeper

Tests that create records (patients, orders, notes) must remove them. A run that crashes
half-way never reaches its cleanup, so the records pile up in the test database and can break
later runs ("a patient with that name already exists").

Each run has an ID, like `r20261218-165242-1a2b`: the time in UTC and the process ID. It is in
`PNEUMATIC_RUN_ID` and `t.run_id()`; a caller can set `PNEUMATIC_RUN_ID` to use its own.

```rust
async fn admits_a_patient(t: TestContext) -> anyhow::Result<()> {
    // "Test Patient r20261218-165242-1a2b-1": unique, and anyone can see whose it is
    let name = t.unique("Test Patient");
    let id = api::create_patient(&name).await?;
    t.created("patient", &id);
    // ... the test ...
    Ok(())
}

Runner::new(tests![admits_a_patient])
    .cleanup("patient", |rec| Box::pin(async move { api::delete_patient(&rec.id).await }))
    .exit();
```

- `t.created(kind, id)` writes the record to the ledger (`--test-data`, default
  `.pneumatic_test/test-data.jsonl`) at once. The line is on disk before the test goes on.
- When the attempt ends, passed or failed, the runner removes what it created, newest first,
  with the `cleanup` for its kind. A removal that fails is a note on the result
  (`test data: removing patient 43 failed: HTTP 409 ...`), and the record stays in the ledger.
- At the start of every run, **the sweeper** removes what earlier runs left. Those are
  records whose runner process is gone: it crashed or was killed, or its cleanup failed. It
  prints `test data: removed 3 record(s) earlier runs left behind`. Records of a run still
  going on this machine are left alone, so two runs can share the ledger.
- Records of a kind with no `cleanup` stay; the sweeper says how many there are.
- `--keep-data` keeps this run's records to look at after a failure. The next run sweeps
  them.

Create test data through the application's API or SQL rather than its screens: it is faster,
and it does not fail when a screen changes. Keep the screens for the steps the test checks.
Each test should create its own data so tests can run in any order and in parallel.

## Test order: longest first

With several workers, a long test that starts last keeps the whole run waiting after the
other workers have finished. From the test history (`.pneumatic_test/history.json` by
default; `--history FILE`), the runner starts the tests whose median time is longest first. Tests with no history yet go before them, since they
may be long too. Each project's tests stay together, so its browsers still close after its
last test. The reports still list tests in the order they were registered.

`--order declared` keeps the registered order (for tests that must run in sequence, which is
better fixed by making them independent).

## Already covered elsewhere

- Finishing a run that died: the result journal and `--resume` ([outcomes.md](outcomes.md)).
- Splitting a suite across machines: `--shard 1/4` and `pneumatic-merge-reports`.
- Signing in once per run: `Runner::role` and `--storage-state`.
