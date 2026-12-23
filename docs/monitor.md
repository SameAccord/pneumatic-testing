# pneumatic-monitor: synthetic checks for servers

`pneumatic-monitor` runs the checks listed in a checks file once, prints one report and exits with
the worst status. It is meant for servers that run an application, including small ones: a
scheduled task runs it every few minutes and sends the report to Zabbix, or any monitor that
reads exit codes or JSON picks it up.

```
pneumatic-monitor run checks.yaml
```

```
pneumatic-monitor OK [fixture app]: WEB01 (5 ok) in 16.5 s
  OK        home-page                 30 ms  HTTP 200 in 28 ms, 1662 bytes
  OK        app-requires-sign-in      82 ms  HTTP 302 in 82 ms, 0 bytes
  OK        blazor-hub                82 ms  hub answered in 29 ms, transports: WebSockets, LongPolling
  OK        security-headers          81 ms  no findings at or above medium (3 lower)
  OK        sign-in-and-search     16397 ms  6 step(s) passed in 2908 ms (browser start 5552 ms), peak 247 MB
```

(The example checks file against the bundled fixture app.)

No code is needed: one binary and one YAML file per site.

## Contents

- [Which check for what](#which-check-for-what)
- [Installing on a Windows server](#installing-on-a-windows-server)
- [Building and running by hand](#building-and-running-by-hand)
- [The checks file](#the-checks-file)
- [Check reference](#check-reference)
- [Statuses, exit codes and the JSON report](#statuses-exit-codes-and-the-json-report)
- [Zabbix](#zabbix)
- [Scheduling](#scheduling)
- [Windows Event Log](#windows-event-log)
- [Frozen browsers](#frozen-browsers)
- [Pinned browser versions](#pinned-browser-versions)
- [Upgrades and rollback across many sites](#upgrades-and-rollback-across-many-sites)
- [Soak test before a site goes live](#soak-test-before-a-site-goes-live)
- [Running on production servers safely](#running-on-production-servers-safely)
- [Limits](#limits)

For hospital IT and security teams: [allow-listing the binaries (code signing, WDAC,
AppLocker)](allow-listing.md). For privacy officers: [what the monitoring account leaves in
the hospital's own audit trails](monitoring-account-privacy.md).

## Which check for what

Most checks need no browser. Start a browser only for what needs JavaScript.

| Kind | Engine | Memory | What it proves |
|---|---|---|---|
| `http` | HTTP, no browser | a few MB | The page or API answers with the right status, text and headers, in time |
| `blazor_negotiate` | HTTP, no browser | a few MB | The Blazor Server hub answers through IIS or the proxy and offers WebSockets |
| `tls` | TLS handshake | a few MB | The certificate is trusted by this server and not about to expire |
| `security` | HTTP, no browser | a few MB | Security headers, cookie flags, TLS, version and stack-trace leaks on one response |
| `sql` | SQL Server (TDS) | a few MB | The database answers a read-only query, with the expected rows, in time |
| `sql_freshness` | SQL Server (TDS) | a few MB | **The data is current**: the newest sync, import or message is no older than a limit |
| `sql_proc` | SQL Server (TDS) | a few MB | A stored procedure the app relies on runs, returns the right shape, in time (rolled back) |
| `sql_compare` | SQL Server (TDS) | a few MB | The downtime copy agrees with the source system (counts within a tolerance) |
| `browser` | Chrome or Edge, headless | 150 to 300 MB while it runs | A user can sign in and the screen shows the right data; optional passive scans |
| `browser` with `single_process: true` | the headless shell in one process | about 115 MB while it runs | The same, at the lowest cost (see [Lightest engine](#lightest-engine)) |
| `browser` with `browser: firefox` | Firefox, headless | about 650 MB while it runs | The same in Firefox (no scans) |

A Blazor app cannot be checked any lighter than a real browser engine: Blazor Server needs
JavaScript, WebSockets and SignalR, and Blazor WebAssembly needs WebAssembly. Prerendered
pages, the hub and the APIs can, and `http` plus `blazor_negotiate` cover "is it up" for a
few MB. Use a `browser` check for "can a user actually use it". The browser starts for that
check only and is closed afterwards, with no processes left running. Browser checks always
run one at a time, so a server never holds two browsers at once.

## Installing on a Windows server

No Rust is needed at a site. From an elevated PowerShell prompt:

1. **Install the program.** Run the MSI from the release page
   (`msiexec /i pneumatic-monitor-<version>-x64.msi /qn`, or `winget install Pneumatic.PneumaticMonitor` where
   winget is allowed). It puts `pneumatic-monitor.exe` in `C:\Program Files\pneumatic-monitor\` (on
   the PATH) and an example in `C:\ProgramData\pneumatic-monitor\checks.example.yaml`. See
   [packaging/windows/README.md](../packaging/windows/README.md) for checking the signature.
2. **Write the site's checks file**, `C:\ProgramData\pneumatic-monitor\checks.yaml` (start from
   the example), and check it:

   ```
   pneumatic-monitor validate C:\ProgramData\pneumatic-monitor\checks.yaml
   ```

   `validate` reads no secrets: it lists the checks, says which `${cred:..}`, `${env:..}` and
   `${file:..}` references it can see as you, and warns about settings that are allowed but
   risky on a production server (a password typed into the file, `tls_verify: false`, plain
   HTTP, `allow_writes`, timeouts longer than the run's). Add `--strict` to fail on warnings,
   `--format json` for a pipeline.
3. **Create the account and the scheduled task:**

   ```
   pneumatic-monitor install --checks C:\ProgramData\pneumatic-monitor\checks.yaml --zabbix-server zabbix.example.test
   ```

   By default this creates a local account `pneumatic-monitor` for the task: a random 32-character
   password that is never shown or kept (Task Scheduler stores it), allowed to log on as a
   batch job and denied console, Remote Desktop and network logon. Or run as an account you
   already have:

   | `--account` | Password | Notes |
   |---|---|---|
   | `CORP\svc-pneumatic$` (a gMSA) | none: AD rotates it | best on a domain; install it on the server first (`Install-ADServiceAccount`) |
   | `CORP\svc-pneumatic` | asked once (or `--password-stdin`) | a domain account; Windows sign-in to SQL Server works as this account |
   | `NETWORK SERVICE` | none | built in; on the network it is the computer account `CORP\SERVER$` |
   | `SYSTEM` | none | avoid: it can do anything on the server |

   The task runs every 5 minutes (`--every 10m` to change; it must be longer than
   `run.timeout`), never two runs at once, at below-normal priority, with least privilege, and
   writes its last report to `C:\ProgramData\pneumatic-monitor\state\last.json`. `install` also
   grants a user account or gMSA "Log on as a batch job" (if a Group Policy sets that right,
   add the account there instead). `--dry-run` prints the task XML and changes nothing;
   `--run-now` runs it once and shows the result. Running `install` again replaces the task.
4. **Store the secrets** the checks file reads with `${cred:..}`, for the task's account
   (see [Secrets](#secrets)); `install` prints the commands:

   ```
   pneumatic-monitor credential set pneumatic-monitor/sql --user mon_reader --for-task
   ```
5. **Check it:** `schtasks /Run /TN pneumatic-monitor`, then `pneumatic-monitor status` shows the
   task's last run, its result and the last report.

`pneumatic-monitor uninstall` deletes the task (`--delete-account pneumatic-monitor` also deletes the
local account; secrets stored for it go with it).

Browser checks need Chrome or Edge on the server (Edge comes with Windows Server 2019 and
later with updates), or a `chromium-headless-shell` folder (see the README's "Browsers").

## Building and running by hand

```
cargo build --release --features monitor            # target/release/pneumatic-monitor(.exe)
cargo build --release --features monitor,mssql      # with the SQL Server checks
```

The release workflow builds both the MSI and a zip with the same exe
([packaging/windows/README.md](../packaging/windows/README.md)).

```
pneumatic-monitor example > checks.yaml        # a commented example to start from
pneumatic-monitor validate checks.yaml         # check the file, list the checks
pneumatic-monitor run checks.yaml              # run once, text report
pneumatic-monitor run checks.yaml --format json
```

| Option | What it does |
|---|---|
| `--format text\|json` | output (default text) |
| `--out FILE` | also write the JSON report to a file |
| `--only a,b` | run only these checks (also runs disabled ones) |
| `--timeout 2m` | limit for the whole run (overrides `run.timeout`) |
| `--zabbix-server HOST[:PORT]` | send the report to Zabbix (trapper port, default 10051) |
| `--zabbix-host NAME` | host name as configured in Zabbix (default: this computer's name) |
| `--zabbix-key KEY` | trapper item key (default `pneumatic.monitor.json`) |
| `--lock FILE`, `--no-lock` | the lock that stops runs overlapping (default: one per checks file, in the temp folder) |
| `--exit-zero` | always exit 0 |

Logs go to stderr; `PNEUMATIC_LOG=info` (or `debug`) shows more.

## The checks file

YAML (or JSON, by file extension). An example with every kind is in
[`examples/monitor/checks.yaml`](../examples/monitor/checks.yaml).

```yaml
version: 1                             # the checks-file format (see "Upgrades and rollback")
name: downtime viewer                  # shown in reports

defaults:
  base_url: https://downtime.example.test/   # relative URLs are joined to this
  timeout: 30s                         # per check, unless the check sets `timeout`
  browser: msedge                      # for browser checks; empty: auto-detect
  single_process: false                # true: the lightest browser (see "Lightest engine")
  browser_version: "159"               # the frozen version; another one warns (see "Pinned browser versions")
  tls_verify: true
  headers: { X-Monitor: pneumatic }         # extra headers on HTTP checks; one that holds a ${..}
                                       # secret is not sent on when a redirect leaves the server
  connection: ${cred:pneumatic-monitor/sql} # SQL Server, for SQL checks that do not set their own

run:
  timeout: 3m                          # the whole run; unfinished checks are UNKNOWN
  concurrency: 4                       # checks at once (browser checks: always one)
  allow_writes: false                  # only GET, HEAD and OPTIONS unless true
  allow_procs: [dbo.usp_Census]        # stored procedures sql_proc checks may run

checks:
  - name: home-page                    # letters, digits, . _ - (becomes a Zabbix item key)
    kind: http
    description: Sign-in page loads
    url: /
    expect: { status: 200, contains: ["Sign in"], max_ms: 5000 }
```

Every check has `name`, `kind`, and optionally:

| Field | Default | What it does |
|---|---|---|
| `description` | | shown by `validate` and sent to Zabbix discovery |
| `enabled` | `true` | `false` skips it (unless named with `--only`) |
| `timeout` | `defaults.timeout` | time limit for this check; past it the check fails |
| `on_fail` | `critical` | `warning` makes a failure a WARNING, for checks that should not page anyone |

Durations are written `500ms`, `20s`, `5m`, `1h`, `7d`, or a number of seconds. A misspelled field
is an error that names the check, so a typo never silently turns a check off.

### Secrets

Never write a password or connection string in the file. Write where to read it:

- `${cred:NAME}`: the secret of the generic credential `NAME` in **Windows Credential
  Manager**, for the account that runs pneumatic-monitor. `${cred-user:NAME}` is its user name.
- `${env:NAME}`: an environment variable of that account.
- `${file:C:\ProgramData\pneumatic-monitor\sql.txt}`: a file's contents (trailing newline
  removed). Restrict the file's permissions to that account.

Values read this way are replaced by `***` everywhere in the output (text, JSON, Zabbix),
except values that are URLs, so a `base_url` from the environment stays readable. A missing
credential, variable or file makes the run UNKNOWN with a message naming it. Write `$${` for
a literal `${`.

**Credential Manager** keeps secrets encrypted with the account's own Windows data
protection (DPAPI): only that account, signed in, can read them, and they never sit in a file
or an environment block. Each account has its own vault, and an administrator cannot write
into another account's. So for the scheduled task's account:

```
pneumatic-monitor credential set pneumatic-monitor/sql --for-task                 # asks for the secret
pneumatic-monitor credential set pneumatic-monitor/app --user mon.user --for-task  # with a user name
pneumatic-monitor credential delete pneumatic-monitor/sql --for-task
```

`--for-task` encrypts the secret with machine DPAPI, puts it in
`C:\ProgramData\pneumatic-monitor\inbox` (only SYSTEM, Administrators and the task's account can
open that folder; `install` sets it up), and starts the task. The run, as the task's account,
stores it in its own vault, deletes the item and reports back; the command waits up to 2
minutes (`--wait`). If a run is still going, the next run stores it. The secret never
appears on a command line, in the task definition or in a log. Without `--for-task`,
`credential set` stores the secret for the account you are signed in as (for trying a file by
hand). `--stdin` reads the secret from standard input instead of asking.
`pneumatic-monitor credential show NAME` says whether a credential is stored for you, never what
it is.

With a connection string:

```yaml
defaults:
  connection: "Server=tcp:sql01,1433;Database=Downtime;User Id=${cred-user:pneumatic-monitor/sql};Password=${cred:pneumatic-monitor/sql};Encrypt=true"
```

or, signing in as the task's own Windows account, no secret at all:
`Server=tcp:sql01,1433;Database=Downtime;Integrated Security=true` (with a gMSA, a domain
account, or `NETWORK SERVICE` as the computer account).

## Check reference

### `http`

```yaml
- name: api-health
  kind: http
  url: /api/health                  # absolute, or relative to defaults.base_url
  method: GET                       # GET, HEAD, OPTIONS; others need run.allow_writes
  headers: { Accept: application/json }
  follow_redirects: true
  tls_verify: true                  # overrides defaults.tls_verify
  expect:
    status: 200                     # or [200, 204], or "2xx", or "2xx,302"; default any 2xx
    contains: ["Healthy"]           # each must be in the body
    not_contains: ["unhandled error"]
    regex: '"status"\s*:\s*"ok"'
    headers: { content-type: json } # header present and its value contains the text ("" = any)
    warn_ms: 1000                   # slower: WARNING
    max_ms: 5000                    # slower: fails
```

The body is read up to 5 MB.

### `blazor_negotiate`

```yaml
- name: blazor-hub
  kind: blazor_negotiate
  url: /_blazor                     # the hub; /negotiate is added
  require_websockets: true          # WebSockets missing from the transports is a WARNING
  max_ms: 3000
```

Sends the SignalR negotiate request a browser sends before it opens the Blazor circuit. A
404 means no hub at that path; an answer without WebSockets usually means IIS's WebSocket
Protocol feature is not installed or a proxy strips the upgrade, which makes Blazor Server
fall back to long polling (slow, and prone to dropped circuits). The request is a POST but
only hands out a connection id; it changes no data.

### `tls`

```yaml
- name: certificate
  kind: tls
  url: https://downtime.example.test     # or host:port, or host (port 443)
  warn_days: 30
  crit_days: 7
  allow_untrusted: false                 # true: an untrusted certificate is a WARNING
```

Trust is decided with this server's own certificate store, so an internal CA installed on
the server counts. Reports days left, subject, issuer, names, protocol and cipher.

### `security`

```yaml
- name: security-headers
  kind: security
  url: /
  fail_on: high                     # findings at or above: fail
  warn_on: medium                   # findings at or above: WARNING
  ignore: [header.permissions_policy]
  leaks: true                       # stack traces, SQL errors, versions, internal paths
```

Runs the passive checks from the library (see the README's "Security findings" and
[security-coverage.md](security-coverage.md)) on one raw response: Content-Security-Policy,
HSTS, clickjacking, nosniff, Referrer-Policy, Permissions-Policy, version headers, CORS,
cookie flags, TLS version and certificate, and error leaks in the headers and body. Checks
that need a rendered page (forms, storage, console) need a `browser` check with
`scans: [security]`. Finding ids are listed in the JSON report's `details.findings`.

### `sql` (build with `--features monitor,mssql`)

```yaml
- name: db-reachable
  kind: sql
  connection: ${env:PNEUMATIC_MSSQL}     # ADO.NET; default: the PNEUMATIC_MSSQL variable
  query: SELECT COUNT(*) FROM dbo.Records WHERE updated_at > DATEADD(hour, -1, SYSUTCDATETIME())
  params: []                        # values for @P1, @P2, ...
  expect:
    min_rows: 1
    max_rows: 1000
    scalar_min: 1                   # first column of the first row, as a number
    scalar_max: 100000
    scalar_equals: "ONLINE"         # ... or as text
    warn_ms: 500
    max_ms: 2000
```

Only one `SELECT` / `WITH ... SELECT` is accepted. Use a login that can only read: the check
is a guard rail; the login's permissions are the real protection. Values from the database
are never copied into the report (they may be patient data); only counts and timings are.
Windows sign-in works with `Integrated Security=true` when pneumatic-monitor runs as a domain
account. `connection` defaults to `defaults.connection`, then the `PNEUMATIC_MSSQL` variable.

### `sql_freshness`: is the data current?

For a downtime system this is the alert that matters most: the screens can be up and fast
while showing data that stopped updating hours ago.

```yaml
- name: last-sync
  kind: sql_freshness
  description: Census copied from the EHR in the last 15 minutes
  query: SELECT MAX(FinishedUtc) FROM dbo.SyncLog WHERE Status = 'OK'
  warn_age: 10m                     # older: WARNING
  max_age: 15m                      # older: fails
  timezone: utc                     # or server: the column holds GETDATE() / SYSDATETIME()
  params: []                        # values for @P1, @P2, ...
  max_ms: 5000
```

The query returns one date and time (the first column of the first row). The age is measured
against the **database server's** clock (`SYSUTCDATETIME()`, or `SYSDATETIME()` with
`timezone: server`), so the monitoring server's clock does not matter. `datetimeoffset`
values carry their own offset. A NULL (nothing recorded yet) or no row fails; a timestamp
more than a minute in the future fails too, with a hint about `timezone`. The report has the
age in seconds (`details.value`), which the Zabbix template graphs. Point it at whatever
proves the data moved: a sync log, the newest row of a table that changes all day
(`SELECT MAX(UpdatedUtc) FROM dbo.Census`), the last message received from an interface
engine.

### `sql_proc`: stored procedures

```yaml
run:
  allow_procs: [dbo.usp_Census]     # every procedure a check runs must be listed here too

checks:
  - name: census-icu
    kind: sql_proc
    proc: dbo.usp_Census            # schema.name; a bare name means dbo
    params: { Unit: ICU, MaxRows: 100 }   # named, with or without @
    return_status: 0                # RETURN value
    result_set_count: 1
    result_sets:
      - columns: ["PatientId:int", "Unit:string", "AdmitDate:date"]   # Name or Name:type
        min_rows: 1
        not_null: [PatientId, AdmitDate]
    lock_timeout: 5s                # don't wait longer for someone else's lock (default 5s)
    warn_ms: 1000
    max_ms: 5000
```

The procedure runs inside a transaction that is **always rolled back**, with
`SET LOCK_TIMEOUT`, so one that writes by mistake leaves nothing behind and does not hold up
the application waiting for locks. Rollback cannot undo everything (mail sent, linked-server
calls, identity values), so the allowlist and a login that may only execute these procedures
stay the real protection. A procedure that commits or rolls back on its own breaks that
transaction; if it only reads, set `transaction: none` (`validate` warns about it).
Result-set expectations: `columns` (types: int, decimal, float, bit, string, date,
datetime, datetimeoffset, time, guid, binary, xml, or SQL names such as `nvarchar`),
`exact_columns`, `rows`, `min_rows`, `max_rows`, `not_null`. Only shapes, counts and timings
are reported, never values.

### `sql_compare`: does the copy match the source?

```yaml
- name: patients-copied
  kind: sql_compare
  left:  { connection: "${cred:pneumatic-monitor/ehr}", query: "SELECT COUNT(*) FROM dbo.Patients WHERE Active = 1" }
  right: { query: "SELECT COUNT(*) FROM dbo.Patients WHERE Active = 1" }
  tolerance: 1%                     # or a number; default 0
```

Each side returns one value. Numbers must agree within `tolerance` (a number, or a
percentage of the left value); the report has right minus left (`details.value`). Text
values must be equal, and the report says only whether they differ, never what they are.

These three run on the same engine as the database checks in test suites
([`src/dbcheck.rs`](../src/dbcheck.rs)), and need a pneumatic-monitor built with SQL Server
support (the release builds are).

### `browser`

```yaml
- name: sign-in-and-search
  kind: browser
  browser: msedge                   # chrome, msedge, chromium, headless-shell, firefox; default: defaults.browser
  single_process: true              # one browser process (Chrome family only); default: defaults.single_process
  url: /                            # opened first
  blazor: server                    # server or wasm: wait for Blazor before every action
  steps:
    - fill: { selector: "#username", value: "${env:PNEUMATIC_MON_USER}" }
    - fill: { selector: "#password", value: "${file:C:\\ProgramData\\pneumatic-monitor\\pw.txt}" }
    - click: "role=button[name=Sign in]"
    - wait_for: { selector: "#record", state: visible }
    - fill: { selector: "label=Record number", value: "REC-0042" }
    - press: Enter
    - expect_text: { selector: "#result .name", text: "Example" }
  scans: [security, leaks]          # optional passive scans after the steps
  fail_on: high
  warn_on: medium
  block: [images, fonts, media]     # not downloaded (default); [] to load everything
  step_timeout: 15s                 # each step's auto-wait
  freeze_timeout: 15s               # a browser or page silent this long is frozen (default 15s; 0: off)
  browser_version: "159"            # overrides defaults.browser_version
  warn_ms: 10000
  max_ms: 20000
  timeout: 60s
```

Steps: `goto`, `click`, `fill`, `press`, `select`, `wait_for` (`state`: visible, hidden,
attached, detached, enabled, editable), `expect_text` (`exact: true` for the whole text),
`expect_visible`, `expect_url` (contains), `expect_title` (contains), `wait_blazor`, `wait`.
Selectors are the library's: CSS, `role=`, `label=`, `text=`, `placeholder=`, `testid=`
(see the README's "Locators"). Every action auto-waits; a failure says which step and why.
The report has the browser's peak memory, process count and start, flow and close times
(`details.launch_ms`, `flow_ms`, `close_ms`), and which engine ran it (`details.engine`:
`chromium`, `chromium-single-process` or `firefox`), so you can see what the check costs the
server.

**Use `browser: headless-shell` on servers.** It is Chrome's headless-only build (install it
with `npx playwright install chromium-headless-shell`, or point `executable` at
`chrome-headless-shell.exe`). Measured with the example sign-in check on one machine: peak
245 MB in 4 processes and 1 s to close, against 681 MB in 12 processes and 12 s to close for
full Chromium.

#### Lightest engine

`single_process: true` runs the whole headless shell in one process: browser, page, GPU and
network service together. Same sign-in-and-search flow against the fixture app, peak memory of
the browser's processes, three runs each on one Windows 11 machine (`cargo run --example
engine_memory`):

| Engine | Peak memory | Processes | Start |
|---|---|---|---|
| headless shell | 201 MB | 4 | 0.35 s |
| **headless shell, `single_process: true`** | **115 MB** | **1** | 0.26 s |
| Chrome | 307 MB | 7 | 0.57 s |
| Chrome, `single_process: true` | 238 MB | 4 | 0.38 s |
| Edge | 384 MB | 8 | 0.57 s |
| Firefox 162 (`browser: firefox`) | 644 MB | 6 | 2.9 s |

The steps take the same time in every engine (3.4 to 3.7 s here). Things to know before turning
it on:

- Chromium does not support this mode for everyday browsing. A page that crashes takes the
  whole browser with it (the check then fails, and the next run starts a new one), and nothing
  runs in a sandbox. Point it only at your own application, which is what a monitoring check
  does anyway.
- Microsoft Edge does not load pages in this mode, so a check that would run Edge with it fails
  at once and says so. Full Chrome keeps some helper processes and saves less.
- Try it on a test server with your real checks before rolling it out: run the checks file a
  few times with and without it and compare `details.peak_mb` in the reports.

**Firefox** (`browser: firefox`, or `executable` pointing at `firefox.exe`) runs the same steps
over WebDriver BiDi, Firefox's built-in automation protocol. Use it to prove the app works in
Firefox, not to save memory: even with every background service and extra process turned off,
it needs about three times what the headless shell does. The passive `scans` need Chrome or
Edge, and so does `block: [stylesheets]`; a Firefox check with either fails with a message
saying so. Firefox is found in its usual install folders, or set `PNEUMATIC_FIREFOX`.

Use a dedicated monitoring account with the least access that shows the screen you check,
and a record that exists for that purpose.

## Statuses, exit codes and the JSON report

| Status | Exit code | Meaning |
|---|---|---|
| OK | 0 | every check passed |
| WARNING | 1 | something is slow or off, or a check with `on_fail: warning` failed |
| CRITICAL | 2 | a check failed |
| UNKNOWN | 3 | a check could not run: bad checks file, missing secret, run time limit, previous run still going |

The run's status is the worst check's (CRITICAL > UNKNOWN > WARNING > OK). The JSON report:

```json
{
  "tool": "pneumatic-monitor", "version": "0.1.0", "name": "downtime viewer", "host": "WEB01",
  "started": 1797394521, "duration_ms": 2310, "status": 2, "status_text": "CRITICAL",
  "counts": { "ok": 4, "warning": 0, "critical": 1, "unknown": 0 },
  "checks_version": 1, "checks_hash": "3f9a1c07be52",
  "checks": [
    { "name": "home-page", "kind": "http", "status": 0, "status_text": "OK",
      "message": "HTTP 200 in 38 ms, 1662 bytes", "duration_ms": 41,
      "details": { "url": "https://downtime.example.test/", "http_status": 200, "response_ms": 38, "bytes": 1662 } }
  ]
}
```

Messages and details pass through the same masking as the rest of the library: values that
look like personal data (SSNs, phone numbers, emails, card numbers, ...) and secrets
(tokens, connection strings) are masked, as are values read with `${env:..}` / `${file:..}`.

## Zabbix

### Recommended: scheduled task + trapper + template

1. Import [`contrib/zabbix/pneumatic_monitor_template.yaml`](../contrib/zabbix/pneumatic_monitor_template.yaml)
   (Data collection > Templates > Import; written in the Zabbix 6.0 format, which 6.0 and
   later import) and link the template **pneumatic-monitor** to the host.
2. Schedule `pneumatic-monitor run checks.yaml --zabbix-server <zabbix server or proxy>` on the
   host (see [Scheduling](#scheduling)). `--zabbix-host` must match the host's name in Zabbix
   exactly; it defaults to the computer name.

pneumatic-monitor sends the whole report as one value to the trapper item `pneumatic.monitor.json`.
The template derives everything else from it:

- `pneumatic.monitor.status`: overall status, with a trigger when a check could not run (UNKNOWN).
- Per check `value`: the number database checks report (age of the data in seconds for
  `sql_freshness`, rows for `sql_proc`, the difference for `sql_compare`), for graphs.
- `pneumatic.monitor.duration`: how long the run took.
- A "no report for 30m" trigger (macro `{$PNEUMATIC.NODATA}`), for when the scheduled task stops.
- Discovery of every check in the report, each with status, duration and message items,
  and triggers for CRITICAL (high), WARNING (warning) and could not run (average).

Add a check to the checks file and it shows up in Zabbix after the next run. A check removed
from the file keeps its last value until discovery's lifetime (7 days) deletes its items.

Reports travel to Zabbix unencrypted, and Zabbix accepts them from any machine that knows the
host's name. Set the template's `{$PNEUMATIC.ALLOWED_HOSTS}` macro on each host to that server's
address, so another machine cannot report "all OK" in its place. pneumatic-monitor does not speak
Zabbix's PSK or certificate encryption: where the network needs it, send to a Zabbix proxy on
the same server or segment and encrypt from the proxy to the Zabbix server.

If Zabbix answers that values failed, the host name does not match or the host does not
have the template (no trapper item with that key), or this server's address is not in
`{$PNEUMATIC.ALLOWED_HOSTS}`.

### Alternative: Zabbix agent `UserParameter`

For quick `http`-only check files, the agent can run pneumatic-monitor itself:

```
# zabbix_agentd.conf (or zabbix_agent2.conf)
UserParameter=pneumatic.monitor.json,"C:\Program Files\pneumatic-monitor\pneumatic-monitor.exe" run "C:\ProgramData\pneumatic-monitor\checks.yaml" --format json --exit-zero
```

Change the template's `pneumatic.monitor.json` item to type "Zabbix agent" with an update
interval. The agent waits for the run, so keep the run well under the agent's timeout
(`Timeout` in the agent config: at most 30 s before Zabbix 7.0; per item in 7.0). For
browser checks, use the scheduled task instead.

`pneumatic-monitor discover checks.yaml` prints low-level discovery JSON (`{#CHECK}`, `{#KIND}`,
`{#DESCRIPTION}`) if you build your own discovery rule.

## Scheduling

On Windows, `pneumatic-monitor install` creates the task (see
[Installing on a Windows server](#installing-on-a-windows-server)). By hand, every 5
minutes, as a service account:

```
schtasks /Create /TN "pneumatic-monitor" /SC MINUTE /MO 5 /RU "DOMAIN\svc-monitor" /RP * ^
  /TR "\"C:\Program Files\pneumatic-monitor\pneumatic-monitor.exe\" run \"C:\ProgramData\pneumatic-monitor\checks.yaml\" --zabbix-server zabbix.example.test --out \"C:\ProgramData\pneumatic-monitor\last.json\""
```

Linux (cron):

```
*/5 * * * * /opt/pneumatic-monitor/pneumatic-monitor run /etc/pneumatic-monitor/checks.yaml --zabbix-server zabbix.example.test --out /var/lib/pneumatic-monitor/last.json
```

Runs never overlap: a run that starts while the previous one with the same checks file is
still going reports UNKNOWN ("the previous run is still going") and exits. A lock left by a
run that was killed, or from before a restart, is taken over, and a browser it left running is stopped and its profile
folder deleted before the next browser check starts (a warning on stderr says so). Set `run.timeout` below the schedule interval.

Browser checks run headless and need no signed-in desktop session.

## Windows Event Log

Many hospitals watch the Windows Event Log, or a SIEM that collects it, rather than Zabbix.
`run --event-log` also writes to the **Application** log, source **pneumatic-monitor**.
`install` adds `--event-log` to the scheduled task and registers the source (turn both off
with `--no-event-log`).

| Event ID | Written when | Level |
|---|---|---|
| 100 | the whole run is OK (after it was not, or every run with `--event-log all`) | Information |
| 101 | the whole run is WARNING | Warning |
| 102 | the whole run is CRITICAL | Error |
| 103 | the whole run is UNKNOWN (could not run) | Error |
| 200 | a check recovered to OK | Information |
| 201 | a check became WARNING | Warning |
| 202 | a check became CRITICAL | Error |
| 203 | a check became UNKNOWN | Error |

`--event-log` (the same as `--event-log changes`) writes only changes: a run event when the
overall status differs from the previous run's, and a check event for each check whose status
changed. A server that stays healthy writes nothing, so the log is not flooded every five
minutes. `--event-log all` also writes the run event on every run, as a heartbeat for a SIEM
that alerts on silence. The first run writes its run event and an event for each check that is
not OK. A run that could not start (a bad checks file, or the previous run still going) counts as
the previous run too, so a check that recovers right after one shows only in the run event. The previous run is read from the `--out` report (or, without `--out`, from a small
state file next to the lock file in the temp folder).

Each event's text is the report's own, already masked: check names, statuses and messages,
never patient data or secrets. Example (event 202):

```
pneumatic-monitor [downtime viewer] on WEB01: check `sign-in-and-search` (browser) is CRITICAL, was OK: step 3 failed: click role=button[name=Sign in]: ...
```

To forward the events: a Windows Event Forwarding subscription, or your SIEM's agent, on the
Application log with `Source = pneumatic-monitor`; alert on IDs 102, 103, 202 and 203. In
PowerShell:

```powershell
Get-WinEvent -FilterHashtable @{ LogName = 'Application'; ProviderName = 'pneumatic-monitor' } -MaxEvents 20
```

The source is registered under
`HKLM\SYSTEM\CurrentControlSet\Services\EventLog\Application\pneumatic-monitor`, using the
.NET Framework's `EventLogMessages.dll` as its message file (on every supported Windows Server),
so Event Viewer shows the text as written. Without the registration (`--event-log` run by
hand on a server where `install` never ran) Windows still records the events, with a note
that "the description cannot be found" followed by the same text. `uninstall` removes the
registration; events already written stay in the log. Writing to the Event Log never changes
a run's status or exit code: if it fails, the run says so on stderr.

## Frozen browsers

A browser that crashes or exits is noticed at once. A browser that hangs, still running but
no longer answering (a deadlock, a suspended process, a stuck GPU driver, a virtual machine
paused under it), used to hold the check until its timeout, and with it the server's only
browser slot. Now two probes watch every `browser` check:

- the **browser**: its DevTools endpoint is asked every few seconds; the browser process
  answers that from its I/O thread even while pages are busy;
- the **page**: it is asked to evaluate `1`; a page whose script never yields (an endless
  loop, a stuck renderer) does not answer. Probes pause while a JavaScript dialog is open.

When either has not answered for `freeze_timeout` (default **15 s**), the check fails at once:

```
CRITICAL  sign-in-and-search  16120 ms  step 4 failed: wait for #record visible: the page stopped answering for 15 s: it is frozen (still running, not crashed)
```

and the browser is killed (with its child processes) instead of being waited on. A frozen
*page* usually means the application hangs; a frozen *browser* usually means the server
(memory, disk, a driver). `freeze_timeout: 0` turns the probes off for a check. In the Rust
library the same probes are `LaunchOptions::freeze_timeout` (on by default, 20 s) and
`LaunchOptions::page_freeze_timeout` (off by default), and the error kind is
`ErrorKind::Unresponsive`.

## Pinned browser versions

Many hospitals freeze Chrome and Edge at a tested version and update them on their own
schedule. Tell the checks file which version that is:

```yaml
defaults:
  browser_version: "159"            # or "159.0.8154", or several: "158, 159"
```

A `browser` check run by any other version still runs, then reports WARNING: "browser
160.0.7208.33 is not the pinned version 159 (browser_version): the browser was updated, or
another one was found". Every browser check's report has `details.browser_version`, so a
Zabbix item can show the version per server even without a pin. Versions match by whole
parts: `159` matches `159.0.8154.59`, not `1590.1`. Chrome, Edge and the headless shell;
a pin on a Firefox check is refused.

Three ways to keep the version still:

1. **The headless shell, copied to its own folder** (recommended for servers). It is not
   installed as a browser, so nothing updates it: it changes only when you replace the folder.
   Download `chrome-headless-shell` for the version you tested, copy it to an
   administrator-writable folder such as `C:\Program Files\pneumatic-monitor-browser\`, and
   point the check at it with `executable:`. Pneumatic's MSI and offline bundle do not contain
   a browser. Nothing updates it, so security fixes are yours to deploy too.
2. **Edge on a server**: the hospital's Group Policy for Microsoft Edge Update,
   `TargetVersionPrefix` (for example `159.`) and `UpdateDefault`, holds Edge at a version.
3. **Chrome**: Google Update's `TargetVersionPrefix` policy does the same for Chrome.

When the hospital moves to a new version, update `browser_version` in the same change, after
the checks passed on a test server with the new browser.

## Upgrades and rollback across many sites

**The checks-file format has a version.** Start each file with `version: 1`. A
pneumatic-monitor that reads an older format refuses a newer file with an UNKNOWN report
("this checks file is format version 2; this pneumatic-monitor reads version 1 and older:
upgrade pneumatic-monitor on this server first, or roll the checks file back") instead of
half-understanding it. A file without `version:` is read as version 1; `validate` warns.
Newer releases keep reading older formats, so the rule for every rollout is: **upgrade the
binary first, then the checks file**.

**Every report says which file ran.** `checks_version` and `checks_hash` (the start of the
file's SHA-1) are in the JSON report Zabbix receives. Add a Zabbix item for
`$.checks_hash` and `$.version` (the binary's version), and one dashboard shows which sites
run which file and which release.

**Roll out in rings.** For example:

| Ring | Sites | Wait before the next ring |
|---|---|---|
| 0 | your own test servers | the release's CI, a soak of at least 24 h |
| 1 | one pilot hospital, chosen with them | 3 to 7 days of normal reports |
| 2 | about 10% of sites | 3 days |
| 3 | everyone else | |

Move on only when the ring's reports show the new `version` with no new UNKNOWN or
CRITICAL results that the old version did not have.

**Rollback** is running the previous MSI:

```
msiexec /i pneumatic-monitor-0.1.0-x64.msi /qn
```

The MSI allows downgrades, and an upgrade or downgrade keeps the scheduled task, its account,
the checks file and the stored credentials; only the binary changes. Keep the previous MSI
(and its `SHA256SUMS.txt`) next to the new one on your deployment share. Roll the checks file
back the same way you rolled it out; its old revision's `checks_hash` confirms it in Zabbix.
For the zip install, keep the previous folder and point the task back at it with
`pneumatic-monitor install --exe`.

## Soak test before a site goes live

`pneumatic-monitor soak` runs the real binary the way the scheduled task does, again and
again, and records what each run leaves behind. Run it on the pilot server (or a copy of it),
as the monitoring account, with the site's checks file, for days:

```
pneumatic-monitor soak C:\ProgramData\pneumatic-monitor\checks.yaml --every 5m --duration 7d --out D:\soak\site.csv
```

After each run it records the run (status, time, the process's peak memory and handle count,
the browser's peak memory) and what is left: browser processes whose run has ended, orphaned
profile folders and pneumatic's files in the temp folder, free disk space and available
memory. Leftovers that were there before the soak started are not counted. One line per run
goes to the CSV; Ctrl+C or the end of `--duration` prints the verdict and writes it to
`site.summary.json`. It looks like this (made-up numbers, to show the format):

```
soak PASS: 2016 run(s) over 167.9 h
  statuses: 2016 OK
  measure                   first       last     median        max       a week
  run_ms                   5210.0     5188.0     5203.0     7810.0        -0.4%
  peak_mb                    21.3       21.4       21.3       22.0        +0.1%
  peak_handles              212.0      211.0      212.0      219.0        +0.0%
  browser_peak_mb           118.0      116.9      117.4      131.2        -0.2%
  temp_mb                     0.0        0.0        0.0        0.1        +0.0%
  free_disk_mb            48211.0    48020.0    48105.0    48211.0        -0.4%
```

- **FAIL** (exit 2): a browser process or profile folder outlived its run, or a run outlasted
  `--every` and had to be killed, or a run crashed without a report.
- **WARN** (exit 1): run time, memory, handles or temp files grow more than 20% a week (a
  least-squares fit over the whole soak), or runs ended UNKNOWN. Free disk space is shown but
  not judged, since other software uses the disk too.
- **PASS** (exit 0) otherwise. A soak shorter than an hour or 12 runs only checks for
  leftovers.

**What has been tested, honestly.** The monitor has been developed and run on Windows 11. The
CI `monitor` job runs its tests, the example checks, the frozen-browser test, a short soak and
the Event Log check on GitHub's Windows Server 2022 and 2025 (`windows-latest`) runners. It has
not been run on Windows Server 2016 or 2019, which many hospitals still run, and no soak has
yet lasted longer than a few minutes. Before the first site on either, install
the MSI on a 2016 or 2019 virtual machine with the site's browser and run a soak of at least
48 hours there. Record the result (the CSV and summary) with the release.

## Running on production servers safely

- **Read only by default.** HTTP checks may only GET, HEAD or OPTIONS unless the file sets
  `run.allow_writes: true`; `sql`, `sql_freshness` and `sql_compare` accept only a single
  SELECT; `sql_proc` runs only procedures listed in `run.allow_procs`, inside a transaction
  that is rolled back. Browser steps can click
  anything, so point them at screens that only read, with a monitoring account that can only
  read.
- **No patient data in reports.** Messages and details are masked, SQL values are never
  copied, browser checks take no screenshots, and `--out` writes the same masked JSON.
- **Secrets stay out of the file** and out of the output (see [Secrets](#secrets)), and can
  live in Windows Credential Manager for the task's account only.
- **A dedicated, low-privilege account.** `install` creates one by default (or use a gMSA),
  with batch logon only; the task runs with least privilege at below-normal priority.
  The MSI and `install` let only administrators change `C:\ProgramData\pneumatic-monitor`, and
  `install` prints a SECURITY note when anyone else could change the program or the checks
  file. Whoever can change either one can act as the task's account.
- **Bounded resources.** One browser at a time, closed after its check; every check and the
  whole run have time limits; runs never overlap.
- The `security` check is passive: one ordinary GET. It supports a penetration test; it does
  not replace one. See [SECURITY.md](../SECURITY.md).

## Limits

- The `tls` and `security` checks speak TLS 1.2 and 1.3 only: a server that offers only
  TLS 1.0 or 1.1 fails the handshake (and the check says so), rather than being graded.
- The `security` check reads one raw response; anything that needs JavaScript to appear is
  only seen by a `browser` check with `scans:`.
- Database checks are SQL Server only.
- `install` is for Windows Task Scheduler; on Linux, schedule `run` with cron or a systemd
  timer. `${cred:..}` is Windows only.
- The lightest browser is the headless shell with `single_process: true`, about 115 MB for a
  sign-in check. Smaller engines such as Servo and Ladybird are not supported: they are not
  yet complete browsers, and a check is only worth having if it runs the app the way users'
  browsers do.
