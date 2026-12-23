# Record search (fixture app)

Application: the local fixture app, sign-in page and record search page. Environment:
`cargo run --example fixture_server -- 127.0.0.1:8099`, base URL `http://127.0.0.1:8099`.
Data: the fixture's built-in synthetic records; REC-0042 is "Example, Alice", REC-9999 does
not exist. Signed in as: user `tester` (the fixture has no passwords).

## sign in shows the record search

Starts: the sign-in page (`/`), signed out. Tags: smoke

1. Type "tester" into "User".
2. Click the "Sign in" button.
   - Expect: the "Record ID" field is visible.
   - Expect: the heading "Record search" is visible.

## search finds a record by number

Starts: signed in, on the record search page. Tags: smoke, regression

1. Type "REC-0042" into "Record ID".
2. Click the "Search" button.
   - Expect: the result name is exactly "Example, Alice".
   - Expect: the activity table has 500 rows.

## search for an unknown record says it was not found

Starts: signed in, on the record search page. Tags: regression

1. Type "REC-9999" into "Record ID".
2. Click the "Search" button.
   - Expect: the result contains "Not found".
   - Expect: no result name is shown.

## sign out ends the session

Starts: signed in, on the record search page. Tags: security

1. Click the "Sign out" link.
   - Expect: the sign-in page is shown ("Sign in" button visible).
2. Go to `/app` directly.
   - Expect: the sign-in page is shown, not the record search.

## Not covered

- The Blazor page (`/blazor`): covered by `pneumatic_test/examples/fixture_e2e.rs`.
- Security headers and personal data on the page: run the scans (`--scans`) rather than
  scenario steps.
