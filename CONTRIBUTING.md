# Contributing

Thanks for helping. Bug reports, fixes, new passive checks and docs are all welcome.

## Ground rules

- **Synthetic data only.** Tests, fixtures, examples and issues use made-up values
  (`123-45-6789`, `(555) 010-0199`, `*.example.test` hosts). Never paste real personal data,
  real credentials, saved login files or screenshots of real systems.
- **Checks stay passive.** A new security or data check may only read what the browser
  already received. Anything that sends extra requests or changes state belongs behind the
  explicit active-checks opt-in, like the session checks, and needs a clear reason.
- **Mask by default.** A check that finds a sensitive value reports where it was and a masked
  value, never the full value. `tests/security_checks.rs` has a test that fails if a full
  synthetic value reaches findings, reports or traces; extend it for new checks.
- **Every check gets both kinds of test**: a fixture where it must fire, and a clean fixture
  where it must stay silent (see `tests/fixtures/security/README.md`). Update
  `docs/security-coverage.md`.

## Building and testing

You need Rust and Node 20 or newer for the page-helper tests. Python is needed only for the
licence notices (`packaging/third_party_notices.py`) and the optional comparison with Python
Playwright (`bench/compare.py`).

The Rust version is pinned in `rust-toolchain.toml`, and rustup picks it up in this folder, so
CI and every machine build with the same compiler and the same clippy lints. (A
floating `stable` once turned main red overnight with no code change: a new release added a
lint, and CI runs clippy with `-D warnings`.) Move the pin on purpose, in a commit of its own,
once `scripts/check.sh` passes on the new version. Users of the library need Rust 1.88 or newer.

`scripts/check.sh` runs what CI's Rust jobs run, and lints the helper scripts where
ShellCheck and PSScriptAnalyzer are installed (CI always runs them). From PowerShell:
`bash scripts/check.sh`; `--quick` skips the tests. Turn on the git hooks once per clone:

```
git config core.hooksPath .githooks
```

Then `git merge` runs the quick check before recording a merge commit, and `git push` runs
the whole check. `--no-verify` skips a hook once, for a merge you mean to fix straight after.

The same steps by hand:

```
cargo fmt --all
cargo clippy --workspace --all-targets --features mssql -- -D warnings
cargo test --workspace --features mssql

cd tests/js && npm install && node --test
```

End-to-end tests need Chrome or Microsoft Edge installed:

```
cargo run --example fixture_server -- 127.0.0.1:8099 &
cargo run -p pneumatic-runner --example fixture_e2e -- --base-url http://127.0.0.1:8099 --browser chrome
cargo run --bin pneumatic-webdriver -- --port 4444 &
cargo run --example webdriver_signin
```

CI (`.github/workflows/ci.yml`) runs all of the above, `cargo audit`, a coverage report, the
end-to-end tests against Chrome and Edge, screen reading (OCR) on Windows (a word survey with
floors per font, the shape-shifter page tests and the timing script), the baseline drill on
Ubuntu and Windows (Order desk 1.0 to 1.1: every written-down change must be caught; see
`docs/demo-coverage.md`), and the linters for the helper scripts. `tests/mcp_actions.rs` drives each of pneumatic-mcp's action tools over stdio
with every kind of selector. Every night `.github/workflows/nightly.yml` also
runs the end-to-end suite 25 times on Windows and fails on any flaky test, runs everything that
drives a browser on Chrome Beta and Edge Beta, and fuzzes each parser for a few minutes.

A parser that reads outside input (HTTP, files, page text, selectors) gets a fuzz target in
`src/fuzzing.rs` and seeds in `tests/fuzz_smoke.rs`; see [fuzz/README.md](fuzz/README.md).

## Pull requests

- Keep a pull request to one change, with a test.
- Say in the description what a user would see before and after.
- New dependencies go in the root `Cargo.toml` `[workspace.dependencies]` when shared; keep the
  default build lean (optional features for heavy extras, like `mssql`).
- After any change to `Cargo.lock`, run `python packaging/third_party_notices.py` and commit
  `THIRD-PARTY-NOTICES.txt`: it ships with the binaries, and CI fails when it is out of date.

By contributing you agree that your contribution is licensed under the project's terms
(MIT OR Apache-2.0), without any additional terms or conditions.

## Security issues

Please report vulnerabilities privately; see [SECURITY.md](SECURITY.md).
