# Security

## What the security checks are, and are not

The security, data and accessibility checks in pneumatic are **passive aids for testers**.
They read what the browser already received while your test ran (response headers, cookies,
page markup, storage, console messages, the JSON the page fetched) and report what looks
wrong. They send no extra requests, change nothing and try no attacks.

That makes them useful for catching regressions early, but they are **not a penetration test**
and do not replace one. A pen tester also tries injection, broken access control, session
handling, business-logic abuse and the server and its infrastructure, none of which these
checks do. A clean scan means "nothing obvious in what this test saw", not "secure".

The exceptions are the session checks (`session::logout_check`, `session::idle_check`) and the
access-control check (`access::check`). The session checks sign out and replay the session the
browser already had; the access-control check resends the test's own GET requests with no
session and as other test accounts (never logout- or delete-like URLs, never other origins).
The IDOR, CSRF, SignalR, Blazor circuit, DOM XSS, open redirect and login lockout checks go
further: they request other records' IDs, resend the test's own writes without the antiforgery
token, call hub methods as other accounts, send a harmless marker through parameters and
fields, try redirects to an `.invalid` host, and type wrong passwords until the test account
locks. Proxy mode (`proxy`, `--proxy`, `PNEUMATIC_PROXY`) hands the test traffic to a scanner such as
OWASP ZAP, which then attacks the app on its own. All of these
act on the app, so they are off unless you turn them on explicitly (`allow_active`,
`--allow-active-checks`). Run them only against a test environment with
test accounts that you are allowed to test.

Use these tools only on applications you own or have written permission to test.

## Handling of sensitive values

- Values that look like personal data or secrets are masked in findings, reports, JUnit
  output, traces, the runner's console output and result files, and the MCP server's audit log
  and errors: a finding shows where it was and something like `***-**-6789`, never the full
  value. What was typed into a page is logged as a length.
- Masking goes by **pattern** (SSN, card numbers, dates of birth, e-mail, phone...) and by
  **name** (`password=`, `?mrn=`...). A person's name in running text has no pattern, and record
  number formats differ per hospital: add yours with `--patterns` (test runner and
  MCP server).
- Three MCP tools return page or database content **unmasked**, because that is what they are
  for: `browser_snapshot` (password fields show a length only), `browser_evaluate` and
  `sql_query`. Give an agent test data only.
- Recorded traffic (**HAR files**) holds full request and response bodies. Treat it like test
  data; the default `.gitignore` covers `*.har`.
- Trace **screenshots are not masked**. Treat trace folders like test data.
- Saved login state files (`storage_state`) **hold live session tokens**. Keep them out of git
  (the default `.gitignore` covers `.auth/`, `auth/` and `*.auth.json`) and treat them as
  secrets.
- The SQL Server connection string comes from an environment variable, never from code.
- While a test runs, files it changed through `t.files()` have **unmasked** copies in
  `.pneumatic/file-backups/`; they are deleted when the test ends and git ignores them.

## Test steps that change things

Tests can also run commands, change files, change SQL Server data and send mail
([docs/test-steps.md](docs/test-steps.md)). A test is a program: run only tests you trust, with an
account that can do no more than they need. SQL is read-only unless the run passes
`--sql-allow-writes`; also name the test servers with `--sql-write-server`, because without it
writes are allowed on whatever server the connection string points to. Mail goes only to this
computer unless the run passes `--smtp-allow-remote`.

## Reporting a vulnerability in pneumatic itself

If you find a security problem in this project (for example a way a full sensitive value
reaches a report, or a check that runs something active without the opt-in), please do not
open a public issue. Email support@sameaccord.com, or use GitHub's private vulnerability
reporting on this repository ("Security" tab, "Report a vulnerability"). Include the version
or commit, what you ran and what you saw. Use synthetic data in any example: never send real
personal data or real credentials.

You should get a first answer within a week. Fixes are released as a new version, described in
its release notes.
