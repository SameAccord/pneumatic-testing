# Security test coverage

What the tests prove about each security feature, and what they do not. Regenerate the line
numbers with `cargo llvm-cov -p pneumatic-testing --lib --tests --summary-only` (CI uploads the HTML
report as the `coverage` artifact).

## How the checks are tested

- **Issue pages** (`tests/fixtures/security/issues/`): synthetic pages, API responses and an error
  page with known problems. `tests/security_checks.rs` serves them over a local socket, reads
  them back over HTTP and runs every scan; each check must report its issue.
- **Clean pages** (`tests/fixtures/security/clean/`): the same pages done right. Every scan must
  report nothing at all, so a rule that starts flagging good pages fails the build.
- **DOM collectors** (`tests/js/security.test.js`): pneumatic.js's `securityFacts()` and
  `sensitiveSources()` run in jsdom on the same HTML and must produce the facts the Rust test
  feeds to the analyzer.
- **Masking**: no finding, Markdown report, JUnit or HTML report, trace file or saved-login
  summary may contain a full synthetic value (SSN, phone, email, card, password, token).
- **Data checks** (`tests/data_checks.rs`): an order
  statement page with format, sort and whitespace problems and the same page done right
  (`tests/fixtures/data/`). `tests/js/data.test.js` reads both pages in jsdom into the column
  and inventory data the Rust test uses. Layout boxes and data-left-behind facts are written by
  hand as a browser would report them, and the PDFs are generated in the test.

## Checks

| Area | Check ids | Found on | Silent on |
|---|---|---|---|
| Headers | `header.csp_missing`, `header.clickjacking`, `header.hsts_missing`, `header.nosniff`, `header.referrer_policy`, `header.permissions_policy`, `header.version_disclosure`, `header.cache` | issue page | clean page |
| Headers | `header.csp_unsafe_inline`, `header.csp_unsafe_eval`, `header.hsts_short` | variant | fixed variant |
| Transport, TLS | `tls.old_protocol`, `tls.cert_expired`, `tls.state`, `transport.mixed_content` | issue page | clean page |
| Transport, TLS | `transport.http`, `tls.cert_expiring` | variant, unit tests | clean page |
| Cookies | `cookie.secure`, `cookie.httponly`, `cookie.samesite_missing`, `cookie.samesite_none` | issue page | clean page |
| CORS | `cors.wildcard_credentials` | issue page | clean page |
| CORS | `cors.null_origin`, `cors.wildcard` | variant | fixed variant |
| Forms | `form.password_autocomplete`, `form.password_http_action`, `form.password_get`, `form.http_action` | issue page | clean page |
| Storage, links | `storage.tokens`, `link.noopener` | issue page | clean page |
| URLs, console | `disclosure.url`, `disclosure.console`, `disclosure.stack_trace`, `csp.violation`, `console.errors` | issue page | clean page |
| Leaky errors | `leak-sql-error`, `leak-connection-string`, `leak-error-page`, `leak-stack-dotnet`, `leak-blazor-unhandled`, `leak-internal-path`, `leak-private-ip`, `leak-version-header`, `leak-debug-header`, `leak-source-map` | issue page | clean page |
| Leaky errors | `leak-stack-java`, `leak-stack-python`, `leak-stack-node` | variant | fixed variant |
| Personal data | `sensitive-<pattern>-<place>` (hidden input, attribute, API response) | issue page | clean page |
| Personal data | custom patterns from a file | unit test | n/a |
| Over-sharing APIs | `api-overshare-sensitive` | issue page | clean page |
| Over-sharing APIs | `api-overshare-fields` | variant | clean page |
| Accessibility | axe-core results to findings | result mapping only | not tested |
| Session checks | logout | not tested (opt-in gate only) | not tested |
| Access control | `access-anonymous`, `access-role` | fixture `/api/export`, `/api/admin/audit` (plain HTTP, `tests/access_checks.rs`) | fixture `/admin`, `/api/admin/users` |
| Access control | `access-*-partial`, `access-server-error`, `access-review`, `access-allowed-refused`; target selection (GET only, same origin, skip list) | unit tests | unit tests |
| Permissions grid | `permgrid-allowed`, `permgrid-button-shown`; denied by status, redirect and by different content on the same URL | fixture `/reports/audit-trail`, `/api/admin/audit`, `/api/export`, the Export button on `/chart` (real Chrome, `examples/permissions_grid.rs --fixture`) | fixture `/reports/census`, `/reports/denied-inline`, `/api/admin/users`, Print and Delete on `/chart` |
| Permissions grid | `permgrid-partial`, `permgrid-server-error`, `permgrid-refused`, `permgrid-no-rule`; baseline choice, CSV/HTML output | unit tests | unit tests |
| Audit log (HIPAA) | missing row, wrong user, other patient, wrong action, time off, duplicates, late writes, rows from before the mark | real SQL Server (`tests/audit_log.rs`, CI job `sqlserver`) and unit tests | the right row, a late but correct row, a `datetime` column in server time |
| IDOR | `idor-swap`, `idor-server-error`, `idor-review` | fixture `/api/record` (real Chrome, `examples/active_checks.rs`) | the account's own record |
| IDOR | `idor-neighbor`; ID detection, swapping, padding | unit tests | unit tests |
| CSRF | `csrf` (medium with Lax cookies), `csrf-origin-not-checked` | fixture `/api/notes` (real Chrome) | fixture `/csrf/save` (checks the token) |
| CSRF | `csrf-token-not-checked`; token stripping in form, multipart and JSON bodies | unit tests | unit tests |
| Open redirect | `open-redirect` | fixture `/redirect-login` (real Chrome) | fixture `/redirect-safe` |
| DOM XSS | `xss-html-injection`, `dom-xss-code-sink` | fixture `/xss` (`q`, `#name`, the fragment; real Chrome) | fixture `/xss` (`s`, `#city`) |
| DOM XSS | `dom-xss-html-sink`, `dom-navigation-sink` | unit tests | unit tests |
| SignalR | `signalr-cross-origin`, `signalr-method-access`, `signalr-method-review` | fixture `/hubs/notify` (real Chrome) | `ExportAll` (admin only) |
| SignalR | `signalr-cors`; message parsing, hub detection | unit tests | unit tests |
| Blazor circuit | `blazor-circuit-after-logout` | fixture `/circuit` (a stand-in, not a real circuit; real Chrome) | fixture `/circuit-safe` |
| Login lockout | `login-no-throttling`, `login-throttled` | fixture `/login-pw` (real Chrome) | fixture `/login-pw?lock=1` |
| Input fuzzing | `fuzz-server-error`, `fuzz-header-injection`, `fuzz-template-injection`, `fuzz-html-parsed`, `fuzz-blazor-error`, `fuzz-error-disclosure`, `fuzz-console-error`; non-destructive payload list, masking | unit tests (not yet run against a fixture in a real browser) | unit tests |
| Third-party scripts | `sri-missing`, `vulnerable-library`, `third-party-script` | fixture `/scripts` (real Chrome) | same-origin `site.js` |
| Third-party scripts | `sri-missing-style`, `eol-library`; version parsing, file names, CDN paths | unit tests | unit tests |
| SARIF | rule ids, levels, scores, fingerprints, masking | unit tests, `examples/active_checks.rs` | n/a |
| Auto-logoff | `session-idle-timeout`, `session-idle-client` (verdict from what was seen) | unit and fixture tests | fixture test |
| Data left behind | `persist.url`, `persist.referer`, `persist.indexeddb`, `persist.cache` | issue facts | clean facts |
| PDF | `pdf.sensitive.*` (masked), `pdf.meta.author`, `pdf.meta.internal` | mismatched PDF | matching PDF (only the phone numbers the statement shows on purpose) |
| Formats, sorting | `format.<problem>`, `format.sort` (with rules) | issue page | clean page |
| Layout | `layout.<check>` | issue facts | clean facts |
| Traces | masking of URLs, typed text, snapshots, console; retain-on-failure cleanup | unit tests | n/a |
| Secrets in reports | passwords, tokens and `Authorization` values in JSON, connection strings, headers and JWTs; the MCP audit log and live view (typed and sent values as a length) | unit tests | unit tests (`the token is missing`, `label "Password:"`) |
| Read-only SQL guard | writes hidden behind numbers, comments, quotes and brackets; remote access, lock hints, transactions, unterminated text | unit tests | unit tests (ordinary SELECTs, CTEs, bracketed names) |
| Local ports | a web page (`Origin`, foreign `Host`) or a wrong token at the WebDriver server and the drill's control port; oversized requests and zip bombs | unit tests | unit tests |
| Evidence packages | changed, added, duplicate and linked files; saved sign-ins left out | unit tests | an unchanged chain |
| Monitor | secret headers not sent on to another server; page text, header values and SQL values left out of reports; folders and files others may change | `tests/monitor.rs`, unit tests | unit tests |
| Saved login | file mode 0600, summary shows names only | unit tests | n/a |
| Watchdog | cleanup spares browsers of runs that are still alive | unit tests | n/a |

"Issue page" and "clean page" mean the fixture sets above. "Variant" means `rule_variants_and_their_fixes` in `tests/security_checks.rs` builds the input by
hand (one bad response and its fix) instead of using a fixture page.

## Line coverage (no browser)

| File | Lines covered |
|---|---|
| `security.rs` (headers, cookies, TLS, forms, storage, URLs, console) | 88% |
| `trace.rs` | 88% |
| `leaks.rs` | 85% |
| `sensitive.rs` | 75% |
| `overshare.rs` | 73% |
| `watchdog.rs` | 69% |
| `scans.rs` | 61% |
| `storage_state.rs` | 58% |
| `a11y.rs` | 52% |
| `session.rs` | 4% |
| `observe.rs` | 6% |
| `tab.rs`, `driver.rs` | 0% |

The analyzers are well covered. The code that talks to a browser (`tab.rs`, `driver.rs`,
`observe.rs`, the session checks and the axe-core run) is only exercised by the real-browser CI
job (`e2e` in `.github/workflows/ci.yml`), which line coverage above does not include.

## What these tests do not prove

- That Chrome reports headers, cookies, TLS details and console output the way the fixtures
  model them. The `e2e` CI job checks that against real Chrome and Edge.
- That a real browser renders the access-control replays the way the plain-HTTP test models
  them (pages followed through redirects, API calls fetched with `redirect: 'manual'`).
- That a real browser reports element boxes, IndexedDB records and downloads the way the data
  fixtures model them; the browser side of those checks has not run yet.
- That the active checks behave the same against a real Blazor Server app, a real SignalR hub
  or behind ZAP or Burp: `examples/active_checks.rs` runs them only against the fixture's
  stand-ins, and not in CI yet.
- Anything about a real application. These checks are aids during test runs on test environments;
  they support a penetration test and do not replace one. See [SECURITY.md](../SECURITY.md).
