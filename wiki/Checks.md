# Checks

Pneumatic's checks look at what your tests already loaded, so you get security, privacy,
accessibility and data findings without writing separate tests. They come in two kinds:

- **Passive** checks only read what the browser already received. They send nothing and change
  nothing, so they're safe anywhere your tests run.
- **Active** checks act on the app (sign out, replay requests, type odd values). They refuse to run
  unless you opt in with `allow_active: true` in Rust or `--allow-active-checks` in pneumatic-mcp,
  and they're meant for **test environments with test accounts only**.

Values that look like personal data are **always masked** in findings, reports and traces
(`***-**-6789`, never the full value). The security checks support a penetration test; they don't
replace one.

## Running checks after every test

```
cargo test --test e2e -- --scans security,sensitive,a11y --fail-on high
```

| Scan kind (`--scans`) | What it looks at |
|---|---|
| `security` | response headers, cookies, transport, leaked tokens, forms, console and CSP errors |
| `sensitive` | personal data in visible text, hidden fields, storage, cookies, URLs, console, API responses |
| `overshare` | API fields that come back but are never shown |
| `leaks` | stack traces, SQL errors, connection strings, internal paths, debug headers, source maps |
| `a11y` | axe-core accessibility rules |
| `persistence` | personal data left in URLs, history, referrers, IndexedDB and cacheable responses |
| `formats` | a format rules file (dates, decimals, currency, sort order) |
| `layout` | a layout rules file |
| `scripts` | third-party script origins, missing Subresource Integrity, old JavaScript libraries |

`all` runs everything. `--fail-on SEVERITY` fails a test at or above that severity. `--patterns FILE`
adds your own personal-data formats. `--sarif FILE` writes findings as SARIF for GitHub code
scanning. In Rust, each scan is also a call: `tab.security_scan().await?.assert_below(Severity::High)?`.

## Security (passive)

`tab.security_scan()` reports, with severity:

- **Headers:** Content-Security-Policy, Strict-Transport-Security, X-Frame-Options or
  `frame-ancestors`, X-Content-Type-Options, Referrer-Policy, Permissions-Policy, `no-store` on
  signed-in pages, version-revealing headers, permissive CORS
- **Cookies:** missing `Secure`, `HttpOnly`, `SameSite`
- **Transport:** plain HTTP, mixed content, old TLS, certificates near expiry
- **Leaks:** tokens, JWTs or SSN-shaped values in URLs or the console, .NET stack traces, token-like
  keys in local storage
- **Forms:** password autocomplete, password forms over HTTP or GET, `target=_blank` without `noopener`

The same checks can run on another tool's suite: `pneumatic-watch --cdp http://127.0.0.1:9222`
attaches to a browser that Playwright, Selenium, Cypress or Puppeteer launched, and
`pneumatic-watch --har session.har` scans a recorded HAR file. See
[docs/other-automation.md](https://github.com/SameAccord/pneumatic-testing/blob/main/docs/other-automation.md).

## Personal data (passive)

The sensitive-data scan looks for SSNs, dates of birth (only next to words like DOB), phone numbers,
emails, card numbers (Luhn checked) and IBANs. Where it's found sets the severity: on screen is
expected (info), in a hidden field is medium, in storage, cookies, URLs or the console is high.

Add your own formats in a JSON file (Rust regex syntax):

```json
{ "enable": ["healthcare"], "disable": ["phone_intl"],
  "patterns": [{ "name": "acct", "regex": "\\bACCT\\d{8}\\b", "severity": "high" }] }
```

Use it with `--patterns file.json` in the runner or pneumatic-mcp. Custom formats are masked
everywhere, traces included.

Related passive checks: **over-sharing APIs** (fields returned but never shown; Blazor Server's
SignalR traffic isn't covered), **leaky errors**, **personal data left behind** (`persistence`), and
**page inventory** (save a masked baseline of labels and values, then diff or compare with expected
values).

## Active checks (test environments only)

| Check | What it does |
|---|---|
| `session::logout_check` | signs out, then checks the back button, the protected URL and the old cookies |
| `session::idle_check` | waits out the idle timeout (or moves a fake clock) and checks the app signed itself out |
| `access_control_check` | replays the pages and GET calls your test opened, with no session and as lower-privilege accounts |
| `permissions_grid` | every listed screen, report, API call and button as every role, written as a grid |
| `idor_check` | changes the ids in requests |
| `csrf_check` | replays writes without the token |
| `signalr_check`, `blazor_circuit_logout_check` | SignalR hub and Blazor circuit checks |
| `dom_xss_check` | follows a harmless marker to dangerous sinks |
| `open_redirect_check`, `login_lockout_check` | redirects and lockout |
| `input_fuzz_check` | types awkward but harmless values (quotes, templates, long text, odd Unicode); no destructive SQL |

Run the screens first, then call the check on the same tab. **Proxy mode** (`--proxy URL` or
`PNEUMATIC_PROXY`) sends the browser's traffic through OWASP ZAP or Burp. Coverage of every check:
[docs/security-coverage.md](https://github.com/SameAccord/pneumatic-testing/blob/main/docs/security-coverage.md).

## Accessibility

```rust
tab.accessibility_scan(&A11yOptions::wcag21aa()).await?.assert_below(Impact::Critical)?;
```

Runs axe-core (vendored, 4.14.1) in the page and groups violations by impact. Same engine and rule ids
as `@axe-core/playwright`, so results match what you'd see there.

## Data checks: formats, sorting and layout

A **format** problem (`12.7` where the column shows two decimals) and a **value** problem (`12.07`
where you expected `12.70`) are different bugs, and the checks keep them apart.

```rust
expect_column(&tab, "#orders", "Amount").to_match_format("currency:$:2").await?;
expect_column(&tab, "#orders", "Date").to_be_sorted("desc date:MM/DD/YYYY").await?;
```

| Format spec | Accepts | Flags |
|---|---|---|
| `date:MM/DD/YYYY` | `03/07/2025` | `3/7/2025`, `03-07-2025`, `02/30/2025` |
| `decimal:2` | `12.70`, `1,234.50` | `12.7`, `12` |
| `integer` | `42` | `042`, `4.0` |
| `currency:$:2` | `$1,234.50` | `$1234.5`, `1,234.50` |
| `percent:1` | `12.5%` | `12.50%` |
| `phone`, `mask:AA-####`, `regex:...`, `text` | as named | everything else |

Every rule also flags stray, non-breaking and zero-width spaces. Sort specs take `asc` or `desc`
plus `natural`, `numeric`, `date:FORMAT` or `text`. Layout rules check `visible`, `inside`,
`in_viewport`, `position` (above, below, left_of...), `no_overlap` and `not_clipped`.

## PDFs

Text-based PDFs are read in pure Rust (feature `pdf`, on by default). Scanned PDFs need OCR, which
this doesn't do.

```rust
let doc = tab.pdf_from_link("#pdf-link").await?;
expect_pdf(&doc).to_contain_text("Order statement")?;
expect_pdf(&doc).to_match_page(&tab, &Default::default()).await?;   // labels, values, table rows vs the page
```

Differences are reported as `value`, `format`, `missing-in-pdf`, `missing-on-page` or `row-count`.
`pdf::scan` reports personal data in the PDF and properties that leak (an author's user name, an
internal path).

## Comparing a table with SQL Server (feature `mssql`)

Check that a grid shows exactly what the database holds, cell by cell:

```rust
let mut db = pneumatic::sql::Sql::from_env("PNEUMATIC_MSSQL").await?;
let rows = db.query_read_only(
    "SELECT OrderId, Customer, Total, Placed FROM dbo.Orders WHERE Region = @P1 ORDER BY OrderId",
    &["West"]).await?;
let report = tab.compare_grid("#orders", &rows, &opts).await?;
assert!(report.ok(), "{}", report.summary(20));
```

- The connection string comes from an environment variable, never from code.
- Only one `SELECT` or `WITH ... SELECT` is allowed; writes, procedures, `SELECT INTO`, linked
  servers and `WAITFOR` are refused. **Use a login that can only read, too:** the guard is a guard
  rail, the login is the real protection.
- Rows line up by `key` columns. Issues are `value`, `format`, `missing_row`, `extra_row` and
  `duplicate_key`, with values masked by default.
- In pneumatic-mcp: `grid_check` with `expected` rows or `sql`.

`pneumatic::dbcheck` also runs database checks from a JSON file (stored procedures in a rolled-back
transaction, data freshness, source-versus-copy counts).

## Visual checks

`to_have_screenshot` compares a page or element with a baseline, after masking what changes. See
[[Masked visual checks|Self-healing-and-redesign]].

## Patient-safety checks

For apps that show one person's record at a time: a wrong-record check while switching records,
every printed page checked for the right name and number, clock-change edge cases, and awkward
names. Guide:
[docs/patient-safety.md](https://github.com/SameAccord/pneumatic-testing/blob/main/docs/patient-safety.md).
