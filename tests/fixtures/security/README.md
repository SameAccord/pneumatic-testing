# Security fixture pages

Synthetic pages for the security tests. Every value is made up: `123-45-6789` is a long-voided
sample SSN, `(555) 010-01xx` numbers are reserved for fiction, `example.test` addresses cannot
exist, and `4111 1111 1111 1111` is a public test card number.

- `issues/`: each file contains problems every scan should find.
- `clean/`: the same pages done right. Every scan must report **nothing** on them, so a check
  that starts flagging good pages fails the build as surely as one that stops finding bad ones.

Files:

- `page.http`, `api.http`, `error.http`: raw HTTP responses (status line, headers, body). The
  Rust test (`tests/security_checks.rs`) serves them from a local socket, reads them back over
  HTTP and turns them into the same `Observations` the browser records, analysed as if the app
  lived at `https://app.example.test`.
- `facts.json`: what `window.__pneumatic.securityFacts()` reports for `page.http`'s HTML. The jsdom
  test (`tests/js/security.test.js`) checks pneumatic.js really produces it, and the Rust test feeds
  it to the analyzer, so the DOM collector and the rules are tested against the same page.
- `browser.json`: what only a browser can see (TLS details, mixed content, console output).
