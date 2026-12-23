# Test plans

A test plan says what to test in plain language, before any code exists. People review plans;
the [`pneumatic-generator`](../.claude/agents/pneumatic-generator.md) agent turns them into tests, and
[`pneumatic-planner`](../.claude/agents/pneumatic-planner.md) can draft them by exploring the
application. See [docs/ai-agents.md](../docs/ai-agents.md).

One file per feature, named after it (`record-search.md`). Copy the template below.

## Template

```markdown
# <Feature>

Application: <which app and page>. Environment: <test environment, never production>.
Data: <the synthetic records the scenarios rely on, and how they get there>.
Signed in as: <test role, and where its login state or credentials come from (env vars)>.

## <Scenario title, as the test's name: "search finds a record by number">

Starts: <page and state>. Tags: <smoke, regression, security...>

1. <Action on an element named as the user sees it: click the "Search" button, type
   "REC-0042" into "Record ID">.
   - Expect: <what the user sees afterwards, exactly: "Example, Alice" in the result name>.
2. ...

## <Next scenario>
...

## Not covered
<What this plan leaves out on purpose, and why.>
```

## Writing good scenarios

- **Name elements the way the user sees them**: their role and visible name ("the Search
  button"), their label ("Record ID"), or a test id if the app has one. Never a snapshot ref
  (`e12`) or a long CSS path.
- **Every scenario checks a result.** An expected result after each step that changes
  something, and at least one about what matters to the user, not only that a page loaded.
- **Exact expected values.** "Shows Example, Alice", not "shows the patient".
- **Independent scenarios.** Each starts from a known state and does not rely on another
  having run.
- **Synthetic data only.** Name the test records the plan relies on. Never real people.
- **Secrets stay out.** Passwords and tokens come from environment variables; say which.
- **Stable values.** Avoid asserting on today's date, generated numbers or timings unless the
  plan says how they are made stable.

[`fixture-record-search.md`](fixture-record-search.md) is a complete example against the local
fixture app (`cargo run --example fixture_server -- 127.0.0.1:8099`).
