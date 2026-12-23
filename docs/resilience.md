# Resilience drills: does it hold up when things break?

`pneumatic-drill` keeps one real browser session open on a page of the app and breaks things
under it: the SQL Server connection, the IIS app pool, the Blazor live connection, the
network. It reads the page every few seconds before, during and after, and a scenario passes
only when the app

- **recovers on its own**, or
- **shows a clear error** while it cannot, and
- **never shows old data as if it were current.**

The last one is the case that matters during a downtime: a census or a medication list that
quietly stopped updating looks exactly like one that is up to date.

It also runs a planned **Always On failover** while the page is open, a **restore drill** that
proves the latest backup restores and works, and **a whole shift** (12 hours or more) in one
session with the page clock sped up, watching memory, DOM nodes, circuits and data refresh.

**Test environments only.** Everything a drill breaks goes through the same production guard
as the load tests: local and test domains pass, hosts with a `prod`/`prd`/`production` label
are refused, anything else needs `allow_origins`. Faults that act on shared servers
(`sql_kill`, `sql_failover`, `iis_recycle`, `command`) and the restore drill also need
`--allow-disruptive`; without it they are reported as skipped.

## Quick start

```powershell
cargo build --release --features mssql --bin pneumatic-drill
```

```powershell
.\target\release\pneumatic-drill.exe check examples\drills\site.json
```

```powershell
.\target\release\pneumatic-drill.exe faults examples\drills\site.json --out drill-results\lab
```

Every run prints a Markdown report and writes `report.md`, `report.json`, `junit.xml` (for
Azure DevOps `PublishTestResults@2`), `report.html` and, after a shift, `shift.csv` to `--out`.
Exit code 0 means everything passed (skipped parts included), 1 that something failed, 2 that
something could not run.

| Command | Runs |
|---|---|
| `run FILE` | everything the file has: fault scenarios, then the shift, then the restore (`--no-shift`, `--no-restore`) |
| `faults FILE` | the fault scenarios (`--only REGEX` to pick some) |
| `shift FILE` | the long shift (`--hours`, `--speed` override the file) |
| `restore FILE` | the restore drill (needs `--allow-disruptive`) |
| `check FILE` | validate the file and list what it would do |
| `proxy` | run a fault proxy with a control port (below) |
| `fault URL status\|clear\|JSON` | drive a running proxy by hand |

**Stopping a drill.** Ctrl+C stops it after the current step: faults are put back, the app is
pointed back and the restored copy is dropped, then the report is written. Press it a second
time only if that hangs. When a fault cannot be put back, the scenario is an error that says
what is still changed, and no later scenario runs. A misspelt or unknown key in a fault is an
error, not ignored.

The SQL Server parts (`sql_kill`, `sql_failover`, `data_checks`, `probe.truth`, the restore
drill) need a build with `--features mssql`; connection strings come from environment
variables (the file only names them), as in the database checks.

## The drill file

```json
{
  "name": "ward board (lab)",
  "app": "https://downtime.lab.example.org/board",
  "allow_origins": ["*.lab.example.org"],
  "connections": { "default": "PNEUMATIC_MSSQL", "sql02": "PNEUMATIC_MSSQL_SQL02" },
  "browser": { "storage_state": "drill-login.json" },
  "probe": {
    "data": "#census",
    "as_of": { "selector": "#as-of", "attribute": "datetime", "max_age": "2m" },
    "error_selectors": [".offline-banner"]
  },
  "proxies": [ { "name": "sql", "control": "http://web01.lab.example.org:14339", "token_env": "PNEUMATIC_DRILL_TOKEN" } ],
  "defaults": { "sample_every": "5s", "recover_within": "3m", "observe": "30s" },
  "scenarios": [
    { "name": "SQL connection cut", "fault": { "kind": "proxy", "proxy": "sql", "action": "cut" } },
    { "name": "SQL Server unreachable", "fault": { "kind": "proxy", "proxy": "sql", "action": "blackhole", "for": "3m" } },
    { "name": "app pool recycled", "fault": { "kind": "iis_recycle", "app_pool": "Downtime", "computer": "web01.lab.example.org" } },
    { "name": "Blazor connection dropped", "fault": { "kind": "drop_live_connection" } }
  ]
}
```

A full example with every fault, a shift and a restore drill is in
[examples/drills/site.json](../examples/drills/site.json).

Sign-in: either a saved login state (`browser.storage_state`, the file `Tab::storage_state`
or Playwright writes) or `setup` steps, each one of `goto`, `fill` (with `value` or
`value_env` for a password from the environment), `click`, `press`, `wait_for`.

## The probe: how a reading is judged

The probe reads the page with one script (no clicks) and classifies each reading:

| Mark | State | Meaning |
|---|---|---|
| `.` | fresh | data on the page, no error, nothing says it is old |
| `!` | error shown | the page tells the user something is wrong |
| `S` | **stale** | no error shows, but the data is old: this fails the scenario |
| `_` | blank | no error shows and there is no data (two in a row fail; one is a reload) |
| `?` | no answer | the page did not answer the script |

What counts as **an error shown**: a visible Blazor reconnect dialog
(`#components-reconnect-modal`), Blazor's error banner (`#blazor-error-ui`), `[role=alert]`,
`.alert-danger`, your `error_selectors`, the browser's own error page, or error wording in
the visible text (`error_text`, a regular expression; the default catches "service
unavailable", "connection lost", "reconnecting", "data may be out of date" and similar; `""`
turns it off).

What makes data **stale**, any of:

- `as_of`: the page's "data as of" time (text or an attribute such as `datetime`) is older
  than `max_age`. ISO times, SQL Server-style times and times of day (`14:32`, `2:32 PM`) are
  read; times without a zone are in the page's time zone.
- `max_unchanged`: the `data` text has not changed for that long (for data that changes all
  the time).
- `truth` (feature `mssql`): a read-only query gives the value the page should show; a
  different value on the page is stale.

The data text is only compared, never written to a report.

If the page only fetches data when the user asks, give `refresh` (`{"click": "#refresh"}` or
`{"reload": true}`): it runs before each reading.

## How a scenario runs

1. **Baseline.** The page must read fresh before anything is broken (a page left broken by
   the previous scenario gets one reload). A page that never gets there is an *error*.
2. **Fault.** Injected. A lasting fault (`for`) is put back when its time is up; one without
   `for` lasts `observe`.
3. **Watch.** A reading every `sample_every`; at least `observe` after the fault, then up to
   `recover_within` for two fresh readings in a row.
4. **Judge.** Fails when a reading showed stale data or a blank page with no error in sight,
   when the page did not recover (the report says whether a reload fixed it; set
   `allow_reload` to accept that), or when a `data_checks` value dropped.

The report has one line per scenario with the time until an error showed and the time to
recover, and a timeline such as `..|.!!!!^!...` (`|` fault, `^` put back).

A scenario with **no visible effect** passes, with a note to check that the fault reached
the app: a `cut` on an app that reconnects instantly looks the same as a proxy the app does not
use.

## Faults

| `kind` | Breaks | Fields |
|---|---|---|
| `proxy` | the link through a fault proxy | `proxy`, `action` (below), `for` |
| `offline` | the test browser's network | `for` |
| `network` | the test browser's speed | `network` (`3g`, `hospital-wifi`, `vpn`... or `{latency_ms, download_kbps, upload_kbps}`), `for` |
| `drop_live_connection` | closes the page's Blazor/SignalR WebSocket under it | |
| `sql_kill` | SQL Server ends the app's sessions (`KILL`) | `connection`, and at least one of `program_name`, `login`, `database`, `host_name` |
| `sql_failover` | a planned Always On failover | `connection` (the secondary to promote), `availability_group`, `fail_back` |
| `iis_recycle` | recycles an IIS app pool (PowerShell, `Invoke-Command` for another machine) | `app_pool`, `computer` |
| `command` | anything else | `run`, `restore`, `for`, `timeout` |

### The fault proxy: cutting SQL Server, adding delay and loss

To break the app's own connection to SQL Server without touching SQL Server, put a fault proxy
between them: run it on the web server, point the test instance's connection string at it
(`Server=tcp:localhost,14330;...`) and the proxy at the real server.

```powershell
pneumatic-drill proxy --listen 127.0.0.1:14330 --upstream sql01.lab.example.org:1433 --control 0.0.0.0:14339 --token-env PNEUMATIC_DRILL_TOKEN
```

With no fault set it passes every byte straight through. The drill (or `pneumatic-drill fault`)
then sets one:

| `action` | What the app sees |
|---|---|
| `cut` | every open connection is reset at once (a restarted server, a failover); new ones work |
| `refuse` | open connections reset and new ones closed on arrival (server down) |
| `blackhole` | connections stay open but nothing moves (a dead link): only the app's own timeouts notice |
| `latency` | each chunk waits `latency` ± `jitter`, each way |
| `loss` | `percent` of chunks wait for a TCP retransmission (200 ms, doubling to 3.2 s while losses repeat) |

TCP never shows packet loss to the application, only the stalls while the kernel resends;
`loss` reproduces those stalls. To drop real packets use an OS tool through a `command` fault
(clumsy on Windows, `tc netem` on Linux).

The same proxy in front of the web server (`app` pointed at the proxy's address) breaks the
browser's side, the Blazor WebSocket included. A drill can also start its own proxies
(`"listen"` and `"upstream"` instead of `"control"`).

The control port speaks plain HTTP (`GET /status`, `POST /fault`, `POST /clear`); it refuses
to listen beyond loopback without a token.

```powershell
pneumatic-drill fault http://web01.lab.example.org:14339 '{\"action\":\"blackhole\",\"for\":\"30s\"}' --token-env PNEUMATIC_DRILL_TOKEN
```

### SQL Server failover (Always On)

`sql_failover` runs `ALTER AVAILABILITY GROUP [...] FAILOVER` on the replica `connection`
points at, after checking that it is a healthy secondary whose databases are all ready to fail
over **without data loss**; it never forces a failover. The report notes which server was
primary before and after. `fail_back` names a connection to the original primary: after the
scenario the drill waits for it to catch up and fails back.

Point the app (and the `default` connection) at the availability group **listener** so both
see the move. Add `data_checks` to prove nothing was lost: read-only queries run before the
fault and after recovery; `expect: "not_less"` (default) for counts and latest dates that may
grow, `"same"` for values that must not change.

The login needs `ALTER AVAILABILITY GROUP` on both replicas, and the listener's connection
string should have `MultiSubnetFailover=True` when the replicas are on different subnets.

## Restore drill

```json
"restore": {
  "connection": "admin",
  "source_database": "Downtime",
  "target_database": "Downtime_restore_drill",
  "max_backup_age": "26h",
  "db_checks": "db_checks.json",
  "point_app": { "run": ["powershell", "-File", "point-app.ps1", "{database}"],
                 "restore": ["powershell", "-File", "point-app.ps1", "{database}"], "settle": "30s" }
}
```

1. **Backup**: the latest full backup msdb knows (or `backup_files`); fails when older than
   `max_backup_age`.
2. **Verify**: `RESTORE VERIFYONLY` (with `CHECKSUM` when the backup has checksums).
3. **Restore** into `target_database`, moving every file next to the server's default data
   and log folders (or `data_path` / `log_path`). The time it took is in the report: it is
   the restore part of your recovery time.
4. **CHECKDB** on the copy.
5. **Data checks**: a [database checks file](../README.md#stored-procedures-data-freshness-and-comparisons)
   run against the copy (its connections are pointed at the copy, except those in
   `keep_connections`).
6. **The app on the copy**: `point_app.run` (`{database}` becomes the copy's name) repoints a
   test instance, the drill's page must show data without an error, then `point_app.restore`
   (`{database}` becomes the source's name) puts it back, whatever happened.
7. **Cleanup**: the copy is dropped unless `keep` is set.

Safety: the target's name must end in `_restore_drill` and differ from the source, and the
drill marks each copy it makes (an extended property). It replaces an existing database only
with `replace_existing` and only when it finds its own mark, so it cannot restore over or drop
a real one. It refuses a server or database with a production name. Restore drills read the whole backup and write the whole database: run
them on a test or standby server, out of hours.

## A whole shift

```json
"shift": {
  "hours": 12, "speed": 60, "start": "2026-12-16T19:00:00", "sample_every": "15m",
  "actions": [ { "every": "20m", "click": "#refresh" }, { "every": "2h", "goto": "/board" } ],
  "limits": { "heap_growth_mb": 50, "dom_growth": 5000, "browser_growth_mb": 300, "max_reconnects": 2 },
  "server": { "metrics_url": "http://web01.lab.example.org:9464/metrics",
              "metrics": ["aspnetcore_components_circuit_active_circuits"],
              "max_growth": { "aspnetcore_components_circuit_active_circuits": 1 } }
}
```

One session stays open for `hours` of page time. At `speed: 60` the page's own timers
(polling, on-screen clocks, idle logout) run 60 times faster with the fake clock: 12 hours in
12 minutes. Every `sample_every` the drill takes a reading:

- the probe (fresh, error shown, stale, blank);
- the tab's JavaScript heap after a garbage collection, DOM nodes, event listeners and
  documents (DevTools `Performance` metrics);
- the browser's memory across all its processes;
- optionally server metrics in Prometheus text (`metrics_url`; ASP.NET Core's
  `aspnetcore.components.circuit.active` meter, exported by OpenTelemetry's Prometheus
  exporter, shows server-side Blazor circuits) and a server process on this machine
  (`process`, such as `w3wp` when the app runs here).

Growth is the slope of a straight line fitted through the readings after the first tenth of
the shift (start-up is left out) times the length of the shift, so a single spike is not a
leak and a steady climb is. It fails when a growth limit is passed, when a reading showed
stale data or a blank page with no error (`max_silent`, default 0), when the live connection
dropped more than `max_reconnects`, or when the shift ended with the page not fresh (signed
out, an error up). `shift.csv` has every reading for a chart.

**What speeding up does not cover.** Only the page's time moves. The server's timers, session
and authentication timeouts, and the Blazor circuit's own heartbeat (kept on real time so it
does not drop) run at real speed, and so does server-side memory growth. For those, run the
shift once with `speed: 1` overnight; the report says which kind of run it was. Request
timeouts the page builds on `setTimeout` shrink with the clock too (a 30 s timeout becomes
half a second at 60x), which shows up as errors in a sped-up shift: raise the timeout for the
drill, or run that page at a lower speed.

This is not a load test: a load test measures many users; this measures one screen left open
for a whole shift.

## In a pipeline

```yaml
- script: pneumatic-drill faults drills/lab.json --allow-disruptive --out $(Build.ArtifactStagingDirectory)/drill
  env:
    PNEUMATIC_MSSQL: $(LabSqlReader)
    PNEUMATIC_MSSQL_ADMIN: $(LabSqlAdmin)
    PNEUMATIC_DRILL_TOKEN: $(DrillProxyToken)
- task: PublishTestResults@2
  condition: always()
  inputs:
    testResultsFiles: $(Build.ArtifactStagingDirectory)/drill/junit.xml
```

## From Rust

```rust
use pneumatic::resilience::{self, Drill, RunOptions};
let drill = Drill::load("drills/lab.json".as_ref())?;
let report = resilience::run_all(&drill, &RunOptions::default()).await?;
report.write_all("drill-results/lab".as_ref())?;
```

The pieces are usable on their own: [`FaultProxy`](../src/resilience/proxy.rs) in any test,
[`Probe`](../src/resilience/probe.rs) to judge a page, and the statement builders in
[`sqlops`](../src/resilience/sqlops.rs).
