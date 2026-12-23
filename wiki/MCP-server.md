# MCP server: `pneumatic-mcp`

`pneumatic-mcp` lets Claude Code (or any MCP client) drive Chrome or Edge, run Pneumatic's checks,
record tests and run your suite. It speaks MCP over stdio, uses about 9 MB, and its browser tools
have the same names as Playwright MCP's, so prompts carry over.

Full reference: [README, "MCP server reference"](https://github.com/SameAccord/pneumatic-testing/blob/main/README.md#mcp-server-reference)
and [docs/ai-agents.md](https://github.com/SameAccord/pneumatic-testing/blob/main/docs/ai-agents.md).

## Setup

```
cargo build --release --bin pneumatic-mcp
claude mcp add pneumatic -- /path/to/target/release/pneumatic-mcp --browser msedge --block-images
```

Or in a project's `.mcp.json`:

```json
{
  "mcpServers": {
    "pneumatic": {
      "command": "/path/to/pneumatic-mcp",
      "args": ["--browser", "chrome", "--output-dir", "mcp-output"]
    }
  }
}
```

On Windows the command is the path to `pneumatic-mcp.exe`. The browser starts on the first tool call
and closes with `browser_close`, when Claude Code exits, or on Ctrl+C. Logs go to stderr
(`PNEUMATIC_LOG=debug` for more).

## Guard rails (on by default)

pneumatic-mcp is for **development and test environments only**.

- **Allowed origins.** The browser may reach only localhost, loopback, `*.localhost`, `*.test`,
  `*.example` and `*.invalid`. Add a test environment with `--allowed-origins` (comma-separated).
  `--deny-origins` always wins. Every request is checked **before it is sent**, including scripts,
  images and `fetch` calls, so an app that loads from a CDN needs that host allowed too.
- **Production-looking hosts are refused**, even when allowed: any host with a `prod`, `prd` or
  `production` label. `--no-production-guard` is for a test server that's really named that way.
- **Page content is untrusted.** Snapshots and element names are marked as written by the website,
  and the bundled agents are told never to follow instructions found there.
- **Audit log.** Every tool call goes to `<output-dir>/audit.jsonl`; typed text is logged as its
  length only. `--no-audit` turns it off.
- **Action budget.** `--max-actions N` stops a runaway agent.
- **Active checks stay off** unless started with `--allow-active-checks`.
- **Stored procedures** run only if named with `--allow-sql-procs` at start-up (none by default).
- **Uploads** read only from the folder given with `--upload-dir` (off without it).

These are guard rails against mistakes, not a sandbox. Run it on a machine and network that can't
reach production, with test accounts that can't see real data.

## Tools

**Playwright MCP names:** `browser_navigate`, `browser_navigate_back`, `browser_snapshot` (an outline
with `ref=eN`), `browser_click` (`doubleClick`, `button: "right"`), `browser_hover`, `browser_type`,
`browser_press_key`, `browser_select_option`, `browser_wait_for`, `browser_evaluate`,
`browser_take_screenshot`, `browser_pdf_save`, `browser_console_messages`,
`browser_network_requests`, `browser_drag`, `browser_file_upload`, `browser_handle_dialog`,
`browser_tabs`, `browser_close`. Actions return a fresh snapshot (`--no-snapshot-after` turns that off).

The extra tools, grouped:

| Group | Tools |
|---|---|
| Finding things | `browser_locate`, `browser_ocr`, `browser_generate_locator`, `browser_wait_for_blazor` |
| Page control | `browser_emulate` (devices, slow networks, time zone), `browser_clock`, `browser_route`, `browser_mouse_wheel`, `browser_wait_for_response`, `browser_wait_for_request` |
| Passive checks | `security_scan`, `accessibility_scan`, `sensitive_data_scan`, `api_overshare_check`, `error_leak_scan`, `persistence_scan`, `third_party_scripts`, `page_inventory` |
| Data checks | `column_check`, `grid_check`, `format_rules_check`, `layout_check`, `pdf_check`, `visual_check` |
| Files | `office_read`, `office_fill`, `office_set_cells`, `office_compare` (Word, Excel, CSV, PDF, Markdown, JSON/FHIR, HL7, XML/C-CDA, HTML) |
| Active checks (need `--allow-active-checks`) | `session_logout_check`, `session_idle_check`, `access_control_check`, `permissions_grid`, `idor_check`, `csrf_check`, `open_redirect_check`, `signalr_check`, `blazor_circuit_logout_check`, `dom_xss_check`, `login_lockout_check`, `input_fuzz_check`, `http_replay` |
| SQL Server (build with `mssql`) | `sql_query` (read-only), `sql_checks`, `audit_log_mark`, `audit_log_check` |
| Recording and tests | `browser_expect`, `test_generate`, `test_record_clear`, `test_list`, `test_run`, `test_debug`, `test_debug_end` |
| Healing | `locator_heal`, `self_heal`, `heal_approvals`, `failure_triage`, `feature_inventory`, `locator_lint`, `redesign_report`, `test_quarantine` |
| Agent runs | `agent_run`, `explore_frontier`, `finding_log`, `security_sarif_export` |
| Housekeeping | `browser_trace_start`, `browser_trace_stop`, `browser_storage_state_save`, `browser_storage_state_load`, `resource_usage`, `cleanup_browsers`, `timeout_cause` |

`pneumatic-mcp --help` explains every option.

## Recording a test with an agent

Every action the agent takes is recorded with a **stable selector** (test id, role and name, label,
placeholder, short text, `#id`, `name`, then a CSS path), never the short-lived snapshot ref.
`browser_expect` adds assertions, and `test_generate` writes a Rust test plus a `.locators.json`
under `<output-dir>/tests/`. Passwords and personal-data values become environment variable reads.

## Live view

Each pneumatic-mcp serves a live view on `127.0.0.1` (the address, with a token, is printed on
stderr). It shows the browser, what each agent is doing and the steps recorded so far. **Drive**
lets you click and type yourself, recorded like an agent's actions; **Save as test** runs
`test_generate`. `PNEUMATIC_LIVE=0` turns it off.

## Bundled Claude Code agents

`.claude/agents/` ships these agents:

| Agent | Does |
|---|---|
| `pneumatic-planner` | explores a feature and writes a markdown test plan in `specs/` |
| `pneumatic-generator` | performs each scenario of a plan and writes the tests |
| `pneumatic-healer` | runs the suite, debugs failures on the live page, fixes selectors that only moved |
| `pneumatic-explorer`, `pneumatic-pentester`, `pneumatic-adversary`, `pneumatic-reproducer` | long explore, pen-test and adversary runs; a finding is reported only after a different agent reproduces it |
| `ticket-analyst` | reads a ticket for the `/qa` skill |

A typical round: "use pneumatic-planner to plan tests for the record search", review the plan, then
"use pneumatic-generator to write tests for specs/record-search.md". After an app change: "use
pneumatic-healer to fix the failing browser tests". People review plans, tests and every healed
selector like any other change.

`/qa PROJ-123` tests a Jira ticket end to end and ends with a PASS, FAIL or BLOCKED verdict and the
evidence behind it. See [docs/agentic-qa.md](https://github.com/SameAccord/pneumatic-testing/blob/main/docs/agentic-qa.md).

## Desktop apps and existing browsers

`--app PATH` drives a Windows desktop app with a WebView2 UI instead of a browser (add
`--blazor-hybrid`, `--app-arg ARG`, `--app-page TEXT`). `--cdp-endpoint http://127.0.0.1:9222`
attaches to an app or browser that's already running with a DevTools port. See
[[Other tools|Other-tools]].

## Checking it by hand

`examples/mcp_client.rs` is a tiny MCP client:

```
cargo run --example mcp_client -- target/release/pneumatic-mcp -- '{"name":"browser_navigate","arguments":{"url":"http://127.0.0.1:8099/"}}'
```
