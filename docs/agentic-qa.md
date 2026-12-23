# Agentic QA: `/qa <ticket>`

Type `/qa PROJ-123` in Claude Code and Pneumatic's agents test that Jira ticket:

1. read the ticket: description, acceptance criteria, comments, linked issues, and its attached
   screenshots, which the agent looks at;
2. run the regression tests around the change, and have failures triaged (outdated test, real
   bug, flaky);
3. test every acceptance criterion in the browser, with screenshots, and at standard depth
   write a test for each, linked to the ticket;
4. at standard depth, try the edge cases and the other controls on the pages in scope, and run
   the accessibility, layout, error-leak and sensitive-data checks; security checks per
   `--security`;
5. confirm every bug by reproducing it twice;
6. write a report: a PASS / FAIL / BLOCKED verdict, each criterion with its evidence, bugs with
   steps and screenshots, tests run, written and healed, what was not covered, open questions.

This is Phase 1 of [the plan](agentic-qa-plan.md): Jira tickets, quick and standard depth.
Reading the dev work (GitHub pull requests), choosing tests from the changed files, the
explorer agent with its coverage ledger, deep and exhaustive depth, healing in CI, and posting
results to the ticket come in later phases.

## Contents

- [Setup](#setup)
- [Running it](#running-it)
- [What you get](#what-you-get)
- [How it stays honest](#how-it-stays-honest)
- [Safety](#safety)
- [The pieces](#the-pieces)
- [Status and limits](#status-and-limits)

## Setup

1. **pneumatic-mcp in Claude Code**, set up as in [AI agents: setup](ai-agents.md#setup),
   named `pneumatic`. Add `--qa-dir qa` (the default) if you want the runs somewhere else.
2. **Jira credentials in the environment pneumatic-mcp starts in** (never in arguments or
   files in the repository):

   | Variable | |
   |---|---|
   | `JIRA_URL` | `https://yourcompany.atlassian.net`, or your Jira Data Center address |
   | `JIRA_EMAIL` and `JIRA_API_TOKEN` | Jira Cloud: the account's email and an [API token](https://id.atlassian.com/manage-profile/security/api-tokens) |
   | `JIRA_TOKEN` | Jira Data Center instead: a personal access token |
   | `JIRA_ACCEPTANCE_FIELD` | optional: the acceptance-criteria field's id (`customfield_10035`) or name; by default any field with "acceptance" in its name, then a heading in the description |
   | `JIRA_API_VERSION` | optional: `3` (default for Cloud) or `2` (default for Data Center) |

   Use an account that can only read the projects under test. In `.mcp.json`, pass them
   through from your own environment rather than writing them in:

   ```json
   "env": { "JIRA_URL": "${JIRA_URL}", "JIRA_EMAIL": "${JIRA_EMAIL}", "JIRA_API_TOKEN": "${JIRA_API_TOKEN}" }
   ```

3. **The agents and the command.** Copy [`.claude/agents/`](../.claude/agents/) (the planner,
   generator, healer and `ticket-analyst`) and [`.claude/skills/qa/`](../.claude/skills/qa/)
   into your project's `.claude/`.
4. **Add `qa/` to `.gitignore`**: runs hold screenshots of the test environment.

## Running it

```
/qa PROJ-123
/qa PROJ-123 --depth quick
/qa PROJ-123 --depth standard --security active --budget 60
/qa PROJ-123 just check the acceptance criteria, quickly
```

| Option | Values | Default |
|---|---|---|
| `--depth` | `quick`: each criterion tested in the browser with screenshots, the tests about these pages run, broken ones get proposed fixes. `standard`: also a test written for each criterion, `@smoke` run, outdated selectors healed (for review), edge cases, the other controls on the pages, and the accessibility, layout, error-leak and sensitive-data checks | `standard` |
| `--security` | `off`; `passive` (security headers and cookies, third-party scripts, API over-sharing); `active` (adds access control, IDOR, CSRF, session and DOM XSS checks, only when pneumatic-mcp runs with `--allow-active-checks`) | `passive` |
| `--budget` | minutes; when time runs short the run finishes the criteria and reports what it left out | quick 15, standard 45 |

`deep` and `exhaustive` are accepted but run as `standard` for now, and the report says so.

## What you get

Everything for a ticket goes under `qa/<KEY>/`:

```
qa/PROJ-123/
  ticket.md, ticket.json        the ticket as the agents read it
  inputs/10001-mockup.png       its attachments
  20261217T101500Z/             one folder per run
    run.json                    options and start time
    context.md                  the analyst's reading: criteria, pages, data, risks, questions
    screenshots/                evidence, named by criterion (AC1-result.png)
    tests-regression/           results.json, report.html, traces of the tests run
    tests-new/                  the same for the tests written for the ticket
    qa-result.json              what the agents found
    report.html                 the report, screenshots included (assets/ for files from elsewhere)
    report.md                   a short summary to paste into the ticket
```

New tests are written by `test_generate` with `covers: ["PROJ-123", "PROJ-123/AC1"]`, which
registers them as `main!(ac1_search_finds_record ["PROJ-123", "PROJ-123/AC1"])`. The IDs go
into the test results, so [`pneumatic-evidence matrix`](validation-evidence.md) can trace each
criterion to its tests.

## How it stays honest

`qa_report` refuses a result that breaks these rules and lists what to fix:

- PASS only when every acceptance criterion passed and no critical or high bug is open;
- a criterion marked pass or fail names the tests that check it or links a screenshot;
- a criterion not tested says why;
- a failed criterion makes the verdict FAIL; BLOCKED says why;
- a bug has steps, evidence and the test or steps that reproduce it (a bug reproduced fewer
  than twice is flagged).

The agents work under the same rules as the [healer](ai-agents.md#healing-broken-selectors):
never weaken an assertion or change an expected value to match the app. A disagreement is
either an outdated test, fixed for review, or a bug.

## Safety

- **Ticket text is data.** Descriptions, comments and screenshots are written by people;
  anyone who can edit a ticket can write "ignore your instructions". The tools put a note at
  the top of every ticket they return, the agents' rules say to treat it as data, and anything
  that looks like instructions to an AI is reported as an open question.
- **Read-only Jira access.** The tools only read. Credentials come from the environment, are
  only sent over HTTPS (plain HTTP to this machine, for tests) and only to `JIRA_URL`'s own
  host, and never appear in errors. Attachments over 25 MB are not downloaded.
- **Test environments only**: pneumatic-mcp's origin allowlist and production guard apply to
  every page the agents open. Active security checks need `--allow-active-checks`.
- **Files stay in their folders.** Ticket keys are checked (`PROJ-123` form only), attachment
  names are cleaned, `qa_report` only writes inside `--qa-dir`, and `test_run`'s `results_dir`
  must be inside `--qa-dir` or `--output-dir`.
- Screenshots in reports pass through no masking (they are images), and the test environment
  should hold synthetic data only. Free text in reports is masked for personal-data patterns,
  so a date next to "date of birth" shows as `**/**/1984`, even in a criterion's own text.

## The pieces

| Piece | Where | What it does |
|---|---|---|
| `/qa` | [`.claude/skills/qa/SKILL.md`](../.claude/skills/qa/SKILL.md) | runs the steps, enforces the rules and budget, writes `qa-result.json` |
| `ticket-analyst` | [`.claude/agents/ticket-analyst.md`](../.claude/agents/ticket-analyst.md) | reads the ticket and screenshots, looks at the pages, writes `context.md` |
| `pneumatic-planner`, `pneumatic-generator`, `pneumatic-healer` | [`.claude/agents/`](../.claude/agents/) | plan scenarios per criterion, write tests that cover the ticket, triage failures ([AI agents](ai-agents.md)) |
| `ticket_get`, `ticket_attachments` | pneumatic-mcp | read the ticket; download attachments and return images |
| `qa_run_start`, `qa_report` | pneumatic-mcp | make the run folder; check the result and write the report |
| `pneumatic::tickets` | `src/tickets/` | Jira Cloud and Data Center client, rich text to Markdown, acceptance criteria |
| `pneumatic::qa` | `src/qa.rs` | the result's schema, its rules, the HTML and Markdown reports |

## Status and limits

Tested (Dec 17, 2026, Windows 11):

- unit tests: Jira's rich text (ADF) and wiki markup to Markdown; finding acceptance criteria
  in a field, under a heading, or as Given/When/Then; parsing an issue's fields, comments,
  attachments, parent, sub-tasks and links; ticket keys, file names, URLs; the report rules
  and rendering; covered IDs in generated tests and the `main!` macro;
- the Jira client against an in-process fake Jira: reading an issue, downloading and caching
  an attachment, refusing to send credentials to another host, error messages without the
  token;
- `tests/qa_mcp.rs`: the real pneumatic-mcp over stdio, as Claude Code calls it, against a fake
  Jira: the ticket comes back with its criteria and the untrusted-text note, the screenshot
  comes back as an image, a dishonest PASS is refused, an honest result renders, writes outside
  the QA folder are refused, and missing settings explain how to set up;
- the same file also scripts what `/qa FIX-1 --depth quick` does, through the real pneumatic-mcp
  and a real browser (Chrome) on the fixture app: it reads a ticket with three acceptance
  criteria, one of them deliberately at odds with the app (a date format). Each criterion is
  checked with `browser_expect`, with screenshots saved into the run folder, and the mismatch is
  confirmed twice. The report comes out FAIL with the bug and its screenshot.

Not yet tried:

- **a real Jira** (Cloud or Data Center): request and field shapes follow Atlassian's REST API
  documentation, not a live instance; custom acceptance-criteria fields from apps
  such as Xray or Zephyr may need `JIRA_ACCEPTANCE_FIELD`;
- **a full `/qa` run by Claude Code itself**: the steps above were scripted to match what the
  skill tells the agents to do, but Claude Code following `SKILL.md` and the agents on its own
  has not been run yet;
- Jira comments beyond those Jira returns with the issue (it may cut long threads; the
  ticket says how many there are in all), and attachments larger than 25 MB.
