# Validation evidence

Hospitals, laboratories and pharmacies have to show an auditor that the software they rely on
was validated: which requirement each test checks, that the tests ran and passed on a known
build, that nobody edited the results afterwards, and who reviewed and approved them.
`pneumatic-evidence` turns test runs into that evidence:

| Command | What it makes |
| --- | --- |
| `matrix` | a traceability matrix: each requirement, the tests covering it, their latest result, links to traces and screenshots, and the gaps |
| `package` | a tamper-evident evidence package per run: results, reports, traces, screenshots, the matrix and a manifest of SHA-256 hashes, chained to the previous package |
| `verify` | re-hashes packages and the chain, and checks approvals; reports exactly what changed, is missing or was added |
| `keygen`, `approve` | an approver's signing key, and signed approval records bound to a package |
| `publish` | results sent to Azure DevOps Test Plans, Jira Xray or TestRail |

Build it with `cargo build --release --features evidence --bin pneumatic-evidence`, or
`--features publish` to include the publishers. Exit codes: 0 done, 1 a gate or verification
failed, 2 could not run.

## Linking tests to requirements

A test lists the requirements it covers. In the Rust runner that is `Test::covers(&["REQ-12",
"REQ-14"])`; in your own code, `TestResult::with_requirements(&["REQ-12"])`. The same list can
hold case IDs of a test-management system with a prefix: `ado:1234`, `xray:PROJ-12`,
`testrail:C345` (see [Publishing](#publishing)); those are not treated as requirements.

The runner's `--json` file then carries, per test, `"requirements": ["REQ-12", "ado:1234"]`,
and for the run an `"environment"` object: `browser`, `browser_version`, `base_url`, `host`,
`user`, `project`, `started_at` (RFC 3339) and `pneumatic_version`. Both are left out of the JSON
when empty, and files written before they existed still load. `pneumatic-evidence` reads a
whole run object (also a report merged from several shards) or an older bare array of results.

The JUnit file gets a `<properties>` block per test case: one `requirement` entry per
requirement ID, a `requirements` entry with all of them comma-separated, and `test_key` for an
`xray:` ID, which is what Xray's JUnit import reads. The environment is written as suite
properties. The HTML report shows "Covers: REQ-12, REQ-14" under each test and the environment
in the header.

## Requirements file

CSV (a header row; other columns are ignored, so an export from a requirements tool usually
works as is):

```csv
id,title,risk,parent
MAR-1,Medication administration record shows the patient banner,high,
MAR-2,Printed MAR has the name and MRN on every page,high,MAR-1
SRCH-4,Search results sort by date,low,
```

Accepted column names: `id` (or `requirement`, `key`), `title` (or `name`, `summary`), `risk`
(or `risk level`, `criticality`), `parent`. YAML or JSON work too, as a list or under
`requirements:`:

```yaml
requirements:
  - { id: MAR-1, title: Patient banner, risk: high }
  - { id: MAR-2, title: Printed MAR, risk: high, parent: MAR-1 }
```

Risk is `high`, `medium` or `low` (also `h`/`m`/`l` or `3`/`2`/`1`). **A requirement with no
risk counts as high**, so a missing column never hides a gap. An ID listed twice is an error.

## matrix

```
pneumatic-evidence matrix --requirements requirements.csv --run test-results/results.json \
    --run edge-results/results.json --out traceability --fail-on high
```

Writes `traceability.html`, `traceability.csv` and `traceability.json`. Each requirement gets a
status from its tests' latest results:

| Status | Meaning |
| --- | --- |
| passed | every covering test passed |
| partly passed | some passed, the others were skipped |
| failed | a covering test failed or errored |
| skipped | every covering test was skipped |
| not tested | no test covers it |

- "Latest": when several run files have the same test, the run that started last wins. The
  same test in different projects or browsers (`environment.project`, else `browser`) is kept
  separately, so a test that passes in Chrome and fails in Edge fails the requirement.
- A requirement with no test of its own takes its status from its child requirements.
- It flags tests that name no requirement, requirement IDs that tests name but the file does
  not list (usually a typo), parents missing from the file, and requirements with no risk.
- `--fail-on high` (the default) exits 1 when any requirement of that risk or higher is not
  tested, failed or only skipped; `medium` and `low` widen it; `none` turns it off.
- Links to traces and screenshots are relative to the output folder, so keep the run's output
  folder where it is or use `package`, which copies both.
- Titles and failure messages pass through the sensitive-data masker, as in the other reports.

## package

```
pneumatic-evidence package --results test-results --requirements requirements.csv \
    --file sbom.cdx.json --name "Release 4.2, change CHG0012345" --out \\fileserver\validation\downtime-viewer
```

Makes `<out>/0007-20261217T093000Z/` and `<out>/0007-20261217T093000Z.zip`:

- `results/`: the whole runner output folder (run JSON, JUnit, HTML report, traces,
  screenshots, videos), `runs/` and `files/` for anything given with `--run`/`--file` from
  elsewhere, `requirements/` and `traceability/` when `--requirements` is given.
- `manifest.json`: the SHA-256 and size of every file; who ran it (`executed_by`: Windows user
  and domain, or `$USER`, and the machine); the git commit, branch and whether the checkout had
  uncommitted changes (`source.git_dirty`); CI build identifiers (`BUILD_BUILDID`,
  `GITHUB_RUN_ID`... never tokens); each run's name, counts, start time and environment; start
  and end times (and where the end time came from); the tool version; the matrix's totals and
  gate result; and `previous`: the package id, sequence and **SHA-256 of the previous package's
  `manifest.json`**, plus how many approvals it had and their hash.

That last field makes a hash chain. Editing any file in an earlier package changes its hash
(caught by its own manifest); editing the manifest to match changes the manifest's hash (caught
by the next package); deleting a package leaves a gap in the sequence. Packaging prints the new
manifest's SHA-256: **record it outside the evidence folder** (the CI log, the change record,
the test-management system), because the chain alone cannot show that the newest package was
deleted or that the whole folder was rebuilt from scratch.

The package records the gate result but packaging does not fail on it: run `matrix` as its own
step when the pipeline should stop.

## verify

```
pneumatic-evidence verify \\fileserver\validation\downtime-viewer --trusted-keys approvers.txt \
    --expect-head 6f1c...e2
```

Takes an evidence folder (the whole chain, folders and zips), one package folder or one zip,
and reports each problem on its own line, for example:

```
ERROR: 0003-20261216T141500Z: results/traces/print-mar/shots/0004.jpg: changed: SHA-256 9a1f... (48211 bytes), manifest says 03bd... (48190 bytes)
ERROR: 0003-20261216T141500Z: results/report.html: missing (listed in the manifest)
ERROR: 0003-20261216T141500Z: manifest.json: edited or replaced after the next package was made: ...
ERROR: 0005-20261217T093000Z: sequence 5 follows 3: 1 package(s) missing from the chain
ERROR: 0002-20261215T101000Z: approvals.jsonl line 1: approval by Dana Reviewer (approved): signature does not match the record: the record was changed after signing
```

It also reports files added to a package after packaging, a zip that differs from its folder,
approvals removed after a later package recorded them, and (with `--expect-head`) a missing
newest package. A package kept only as a zip still counts in the chain. `--json FILE` writes
the full result. Exit code 1 when anything is wrong.

## Approvals

```
pneumatic-evidence keygen --name "Dana Reviewer" --out C:\Users\dana\pneumatic\dana.key.json
pneumatic-evidence approve \\fileserver\validation\downtime-viewer\0007-20261217T093000Z \
    --key C:\Users\dana\pneumatic\dana.key.json --role "QA lead" --meaning approved \
    --comment "OQ for release 4.2 reviewed against the protocol"
```

`approve` first verifies the package (it refuses one that does not verify), then appends a
record to the package's `approvals.jsonl`: name (from the key), role, meaning (`reviewed`,
`approved`, `rejected`...), time, comment (masked), the Windows account and machine it was
signed on, the package id and **its manifest's SHA-256**, and an Ed25519 signature over all of
those fields. The zip is rewritten to include it. `verify` checks each signature and that the
manifest hash still matches, so changing the package after approval, or editing the record,
shows up.

**Keys.** `keygen` makes an Ed25519 key pair. On Windows the private key is encrypted with DPAPI
for the Windows account that made it: the file cannot be used from another account or another
machine (copying it is not enough), and an administrator resetting that account's password
makes it unusable, so make a new key then. `--no-protect` (and on Linux and macOS, always)
writes it unencrypted with owner-only permissions; keep such a file on an encrypted drive and
never in the repository. `keygen` prints a line, `<public key> <name>`, for a **trusted-keys
file**. Keep that file under change control (in the validation repository, reviewed like any
controlled document): it is what ties a key to a person. `verify --trusted-keys` rejects
approvals from keys not in it, or whose name differs. Without it, `verify` warns that it checked
the signature but not who signed. To retire a key, remove its line; approvals made with it then
fail verification, so record retired keys (with dates) in a separate controlled list if old
approvals must stay verifiable.

Why not a certificate from the Windows certificate store? It would reuse an organisation's
PKI and smart cards, but verifying RSA or ECDSA certificate signatures, chains and revocation on
any machine needs an X.509 stack this tool does not carry, and could not be tested here without
adding certificates to a machine's store. Ed25519 keys are small, verify anywhere and are fully
tested. Certificate-store signing may come later.

### What this is and is not

It is a way to bind an approval to exactly one set of evidence and detect any later change to
either. It is **not by itself a 21 CFR Part 11 (or EU GMP Annex 11) compliant electronic
signature system.** What it covers: each approval shows the signer's printed name, the date and
time and the meaning of the signature (Part 11 §11.50), and the signature is cryptographically
linked to the record it signs (§11.70); records are hashed so changes are evident. What the
organisation still has to provide:

- **Identity.** Verify a person's identity before their key goes into the trusted-keys file,
  one key per person, never shared or reused (§11.100), and certify the use of electronic
  signatures to the FDA where required (§11.100(c)).
- **Authentication at signing.** `approve` does not ask for a password: on Windows the key is
  unlocked by the signed-in Windows session. Part 11 §11.200 asks for two identification
  components (for example user ID and password) at signing; decide whether a Windows sign-in
  (with your lock-screen and session policies) meets that, or wrap `approve` in a step that
  re-authenticates.
- **Key and account controls** (§11.300): issuing, revoking and replacing keys, lost or
  compromised keys, the trusted-keys file's change control, periodic review.
- **Procedures and training**: who may review and approve what, written SOPs, training records,
  and accountability for actions under one's signature (§11.10(i), (j)).
- **Trusted time.** Times come from the machine's clock; keep it synchronised (NTP/domain time).
- **Storage and retention.** Keep the evidence folder on controlled storage with restricted
  write access and backups (WORM or retention locks where available), and record the chain head
  hash elsewhere. Hashes detect changes; they do not prevent deletion.
- **An audit trail of the system itself** and validation of `pneumatic-evidence` in your own
  environment: it is a tool you qualify, not a pre-validated product.

## Publishing

```
set AZURE_DEVOPS_EXT_PAT=...            # or SYSTEM_ACCESSTOKEN in a pipeline
pneumatic-evidence publish ado --run test-results/results.json \
    --org-url https://dev.azure.com/contoso --project "Downtime Viewer" --plan 7 [--suite 8] --dry-run
```

Case IDs come from the tests' `requirements` (`ado:1234`, `xray:PROJ-12`, `testrail:C345`) and
from `--map FILE`: CSV with `test,case` columns (several rows per test allowed) or JSON/YAML
`{"test name": "ado:1234"}` / `{"test name": ["ado:1", "xray:P-2"]}`. An ID without a prefix
applies to whichever system you publish to. When several tests, or one test in several
browsers, map to the same case, the case fails if any of them failed. Tests with no case ID
are listed, not sent.

| System | Environment variables | What is sent |
| --- | --- | --- |
| Azure DevOps Test Plans (`ado`) | `AZURE_DEVOPS_EXT_PAT` (PAT, sent as Basic) or `SYSTEM_ACCESSTOKEN` (Bearer) | finds the cases' test points in `--plan` (and `--suite`), creates an automated test run for them (linked to `--build-id`, default `BUILD_BUILDID`), sets each result's outcome (`Passed`, `Failed`, `Error`, `NotExecuted`), duration and message, then completes the run |
| Jira Xray Cloud (`xray`) | `XRAY_CLIENT_ID`, `XRAY_CLIENT_SECRET` | authenticates, then imports one Test Execution (`--project`, or updates `--test-execution`; `--test-plan` links it) with `PASSED`/`FAILED`/`TODO` per test; `--xray-url` for a regional endpoint |
| Jira Xray Server/Data Center (`xray --jira-url URL`) | `JIRA_TOKEN` (personal access token) | `POST /rest/raven/1.0/import/execution`, statuses `PASS`/`FAIL`/`TODO` |
| TestRail (`testrail`) | `TESTRAIL_USER`, `TESTRAIL_API_KEY` | `add_results_for_cases` into `--run-id`, or a new run made with `add_run` in `--project-id` (`--suite-id`); status 1 passed, 5 failed; skipped tests are not sent |

- Tokens come only from environment variables: there is no command-line option for them and
  no config file. They are never printed (`--dry-run` shows `Authorization: Basic <redacted>`,
  and the Xray client secret as `<redacted>`), and error messages have them removed.
- Credentials are only sent over HTTPS (plain HTTP only to localhost).
- Messages and comments pass through the sensitive-data masker before they leave the machine.
- `--dry-run` prints every request it would send, in order, and simulated responses so the later
  steps (which depend on IDs returned by earlier ones) can be shown too. Nothing is sent.
- **Not tried against the real services.** The requests follow each vendor's documented REST
  API and are tested against an in-process fake server (paths, headers, bodies, outcome
  mapping, redaction), but no request has reached Azure DevOps, Xray or TestRail yet. Do a
  `--dry-run` and one run against a sandbox project first.

## In a pipeline

Azure DevOps:

```yaml
- script: cargo test --test e2e -- --json test-results/results.json --junit test-results/junit.xml
  displayName: UI tests
- script: >
    pneumatic-evidence matrix --requirements validation/requirements.csv
    --run test-results/results.json --out test-results/traceability --fail-on high
  displayName: Traceability gate
- script: >
    pneumatic-evidence package --results test-results --requirements validation/requirements.csv
    --name "$(Build.BuildNumber)" --out $(EvidenceShare)/downtime-viewer
  displayName: Evidence package
  condition: succeededOrFailed()
- script: >
    pneumatic-evidence publish ado --run test-results/results.json
    --org-url $(System.CollectionUri) --project "$(System.TeamProject)" --plan 7
  displayName: Results to Test Plans
  condition: succeededOrFailed()
  env:
    SYSTEM_ACCESSTOKEN: $(System.AccessToken)
- task: PublishTestResults@2
  condition: succeededOrFailed()
  inputs: { testResultsFormat: JUnit, testResultsFiles: test-results/junit.xml }
```

GitHub Actions:

```yaml
- run: cargo test --test e2e -- --json test-results/results.json --junit test-results/junit.xml
- run: pneumatic-evidence matrix --requirements validation/requirements.csv --run test-results/results.json --out test-results/traceability
- if: always()
  run: pneumatic-evidence package --results test-results --requirements validation/requirements.csv --name "run ${{ github.run_number }}" --out evidence
- if: always()
  uses: actions/upload-artifact@v4
  with: { name: evidence, path: evidence }
- if: always()
  run: pneumatic-evidence publish xray --run test-results/results.json --project MED --test-plan MED-50
  env:
    XRAY_CLIENT_ID: ${{ secrets.XRAY_CLIENT_ID }}
    XRAY_CLIENT_SECRET: ${{ secrets.XRAY_CLIENT_SECRET }}
```

A pipeline artifact is not long-term storage: copy packages to the controlled evidence store
your retention policy names, and keep the chain in one folder per system or product.

## IQ/OQ/PQ and computer software assurance

- **IQ (installation qualification).** Run an installation smoke suite on the target servers
  and package it with the installed versions and a software bill of materials (`--file
  sbom.json`): the manifest records the machine, account, build and time.
- **OQ (operational qualification).** The functional suite, traced to the functional
  requirements: the matrix shows each requirement's tests and results, the gate stops a release
  with untested or failing high-risk requirements, and the package is the executed protocol's
  evidence, reviewed and approved with `approve`.
- **PQ (performance qualification).** Suites run in the production-like environment with real
  workflows (and `pneumatic-drill`/load tests): separate packages in the same chain, with the
  environment (browser, base URL, host) recorded per run.
- **CSA (the FDA's Computer Software Assurance approach) and GAMP 5 (2nd edition).** Spend the
  effort where the risk is: give requirements a risk level, script and gate the high-risk
  ones, and let low-risk ones rest on unscripted or vendor testing. The matrix shows the
  coverage per risk level, and the package keeps the objective evidence (results, traces,
  screenshots) that CSA asks for in place of screenshots pasted into documents.

None of this replaces a validation plan, a risk assessment, protocols and a summary report:
the tool produces and protects the evidence those documents point to.

## Limits

- Packages are hashed with SHA-256 and approvals signed with Ed25519; there is no trusted
  timestamping authority and no Windows certificate-store signing yet.
- The chain detects edits, deletions and gaps, but not deletion of the newest package or a
  rebuilt folder unless the head hash was recorded elsewhere (`verify --expect-head`).
- Packaging continues the chain from the newest package *folder*: keep the folders (a package
  kept only as a zip is still verified, but packaging does not look inside zips).
- Zips are written without ZIP64: each file and each archive must stay under 4 GB, with at most
  65,535 files. `verify` reads a zip into memory.
- `package` copies everything in the results folder: keep saved login state
  (storage-state files), `.env` files and other secrets out of it.
- Screenshots and videos are copied as they are and are not masked (see "Traces" in the
  README); evidence packages contain what the tests saw, so keep them to synthetic test data.
- The publishers have not reached real Azure DevOps, Xray or TestRail services (see above).
