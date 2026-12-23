---
name: adversary
description: Test a hospital web application in a test environment against real ward situations with Pneumatic - two nurses editing one patient, Back after signing out, double-clicking Save, shift change at midnight and daylight-saving time, going offline mid-save, a role changing mid-session, unusual names, very large records, printing patient data - and replay passing tests with changed timing, step order and data. A second agent reproduces every problem before it is reported. Resumable. Use when the user types /adversary or asks to test an app "outside the box" or against edge cases.
argument-hint: <start URL> --roles nurse=a.json,nurse2=b.json,clerk=c.json [--situations all|two-nurses,back-after-signout,double-save,midnight,dst,offline-save,role-change,names,large-records,print] [--variants N] [--budget-actions N] [--budget-minutes M] [--resume NAME]
---

# /adversary: what happens on a real ward

Arguments: `$ARGUMENTS`

You run the `pneumatic-adversary` agent through hospital situations a happy-path suite never
covers, then the `pneumatic-reproducer` agent on what it found.

## 1. Read the options

| Option | Values | Default |
|---|---|---|
| start URL | the application's first page | required: ask for it if missing |
| `--roles` | `role=sign-in-state.json` pairs; two nurse accounts for the concurrent edit, a lower role for the role change | ask; situations without the accounts they need are `blocked` |
| `--situations` | `two-nurses`, `back-after-signout`, `double-save`, `midnight`, `dst`, `offline-save`, `role-change`, `names`, `large-records`, `print` | all |
| `--variants` | how many passing tests to replay with changed timing, order and data | 5 (0 to skip) |
| `--budget-actions` | browser actions and request replays | 200 |
| `--budget-minutes` | minutes of work | 60 |
| `--resume` | the name of an earlier run to carry on | a new run |
| `--name` | the run's name | the time |

Print the options in one line before starting.

## 2. Rules

- Test environments and made-up patients only. pneumatic-mcp refuses other hosts and needs
  `--allow-active-checks` for `http_replay` (the concurrent edit and the double save use it);
  without it those situations are `blocked`. Never try to get around a refusal.
- The agent creates the records it changes and never edits existing test files.
- A problem is reported only after the reproducer reproduced it.
- Never raise a budget without asking the user.

## 3. Steps

1. `agent_run start` with `kind: adversary`, the name, budgets (or `resume: true`). If the
   pneumatic tools are missing, tell the user to add pneumatic-mcp (docs/ai-agents.md, Setup)
   and stop.
2. Run the `pneumatic-adversary` agent with: the run name, the start URL, the roles and their
   sign-in files, the situations, the number of test variants, and anything the user said
   about which screens matter most.
3. Run the `pneumatic-reproducer` agent with the run name on the candidates it logged.
4. `agent_run finish` with a `summary` and `results`: one per situation and per variant, each
   with one status from docs/outcomes.md (`passed`, `failed` with detail and steps, `blocked`
   with the reason, `skipped` with the reason).
5. Tell the user: one line per situation, the reproduced problems (with the new tests that show
   them, for review), what was blocked and why, and the run folder (`outcome.md`,
   `findings.md`). Close the browser.
