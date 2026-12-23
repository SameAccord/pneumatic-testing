# Pneumatic

Pneumatic is a lean browser driver for testers, written in Rust. It drives **Google Chrome and
Microsoft Edge** over the Chrome DevTools Protocol (CDP), with Playwright-style auto-waiting, and
adds the checks a QA team usually bolts on by hand: security headers, personal data, accessibility,
data formats, PDFs and database comparisons.

This wiki is the friendly way in. The [README](https://github.com/SameAccord/pneumatic-testing/blob/main/README.md)
and the [docs folder](https://github.com/SameAccord/pneumatic-testing/tree/main/docs) stay the full
reference, and every page here links to the part it comes from.

## Why Pneumatic

A Playwright run has two halves: the browser, and the driver that talks to it. Pneumatic replaces
the driver half with a few MB of Rust. The browser is the same Chrome or Edge either way.

| Running | Driver memory (no browser) |
|---|---|
| Python Playwright (Python plus Node driver) | about 148 MB |
| Playwright MCP | about 115 MB |
| pneumatic-mcp | about 9 MB |

That saves roughly 110 to 140 MB per runner. On a busy test server that headroom is often the
difference between steady runs and random timeouts. Figures are from
[`bench/RESULTS.md`](https://github.com/SameAccord/pneumatic-testing/blob/main/bench/RESULTS.md).

There is also no separate driver binary to keep in step with each browser version: CDP is built
into Chrome and Edge.

## What's in the box

| Piece | What it is |
|---|---|
| `pneumatic` | the Rust library: launch, contexts, tabs, auto-wait, `expect`, checks |
| `pneumatic_test` (package `pneumatic-runner`) | a Playwright Test-style runner: parallel workers, retries, tags, traces, HTML and JUnit reports |
| `pneumatic-mcp` | an MCP server so Claude Code and other MCP clients can drive the browser |
| `pneumatic-codegen` | a recorder that writes Rust tests as you click, and converts Selenium IDE and Playwright scripts |
| `pneumatic-webdriver` | a WebDriver server, so existing Selenium suites run on Pneumatic |
| `pneumatic-watch` | runs the passive checks on another tool's browser or a HAR file |
| `pneumatic-monitor` | scheduled synthetic checks for servers, with Zabbix output |
| `pneumatic-drill` | resilience drills: failures, failover, restores and a whole shift |
| `pneumatic-doctor` | checks a machine: browsers, policies, proxy, DevTools |
| `pneumatic-evidence` | validation evidence: traceability matrix, evidence packages, signed approvals |

## Start here

1. [[Getting started|Getting-started]]: build it, find a browser, run the example.
2. [[Writing tests|Writing-tests]]: the runner, steps, data rows, sign-in roles and the recorder.
3. [[Locators and OCR|Locators-and-OCR]]: finding elements, Blazor waits, `ocr=` and screen sizes.
4. [[Self-healing and redesign runs|Self-healing-and-redesign]]: when the UI changes.
5. [[Checks|Checks]]: security, personal data, accessibility, formats, PDFs, SQL and visual checks.
6. [[MCP server|MCP-server]]: driving the browser from Claude Code.
7. [[Configuration|Configuration]]: `pneumatic.toml`, environment variables, features, low memory.
8. [[Demo sites and the drill|Demo-sites-and-the-drill]]: practice sites and the 1.0 vs 1.1 drill.
9. [[Troubleshooting|Troubleshooting]]: timeouts, crashes, flaky tests and memory.
10. [[Other tools|Other-tools]]: desktop apps, monitoring, load tests, Selenium, Firefox and WebKit.

## Status

Pneumatic is early. Everything builds and its unit and fixture tests pass. The end-to-end suites
pass against real Chrome and Edge on Windows 11, and CI runs them on Ubuntu and Windows. Some parts
(the data checks' browser side, the session checks) have only run against the bundled fixture app.
The README's [Status section](https://github.com/SameAccord/pneumatic-testing/blob/main/README.md#status-and-what-is-not-tested)
lists exactly what is and isn't tested.

The security checks **support a penetration test; they do not replace one.** See
[SECURITY.md](https://github.com/SameAccord/pneumatic-testing/blob/main/SECURITY.md).

A plain-English test language is in progress and will get its own page once it lands on main.

## About this wiki

Written from `main` at commit `14b95e5` (December 21, 2026). Where this wiki and the code disagree,
the code wins: please fix the page.

Licensed MIT OR Apache-2.0, like the code.
