# Fuzzing

cargo-fuzz targets for the parsers that read input pneumatic does not control. Each target is
one line that calls a function in [`src/fuzzing.rs`](../src/fuzzing.rs); the property checks
live there.

| Target | What it reads |
|---|---|
| `webdriver_request` | raw HTTP requests to `pneumatic-webdriver`, then routing and capabilities |
| `webdriver_route` | WebDriver paths and their percent-decoding |
| `webdriver_capabilities` | new-session capabilities (JSON) |
| `har` | HAR files for `pneumatic-watch --har`, `Set-Cookie` and time fields |
| `codegen_convert` | Selenium IDE projects and Playwright scripts for `pneumatic-codegen --convert`, then the Rust written from them |
| `selector` | selector chains, `ocr=` parts, URL route patterns, allowed-origin lists |
| `data_formats` | format rules and the page text they check, numbers, dates, durations |
| `monitor_config` | `pneumatic-monitor` checks files (YAML and JSON) |

## Running

cargo-fuzz needs a nightly toolchain and runs best on Linux:

```sh
rustup toolchain install nightly
cargo install cargo-fuzz
# seed corpus from the hand-written cases and the repository's sample files
PNEUMATIC_FUZZ_SEED_DIR=fuzz/corpus cargo test --features monitor --test fuzz_smoke write_seed_corpus
cargo +nightly fuzz run data_formats -- -max_total_time=300
```

A crash is saved under `fuzz/artifacts/<target>/`; replay it with
`cargo +nightly fuzz run <target> <file>`, fix the code, and add the input to the target's seeds
in `tests/fuzz_smoke.rs` together with a unit test next to the fix.

The nightly workflow (`.github/workflows/nightly.yml`) runs every target for a few minutes and
uploads any crash as an artifact.

## Without nightly

`tests/fuzz_smoke.rs` runs every target on stable as part of `cargo test`: the seeds, then
3000 mutations each from a fixed random seed. It is not coverage-guided, but it runs on every
build and found the first three bugs (an oversized format rule, endless recursion in the
currency check, a duration too large for `Duration`).

```sh
cargo test --features monitor --test fuzz_smoke
PNEUMATIC_FUZZ_ITERS=200000 PNEUMATIC_FUZZ_TARGET=har cargo test --release --features monitor --test fuzz_smoke
```
