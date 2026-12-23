# Data check fixtures

Synthetic data only: the names, accounts, phone numbers (555-010-xxxx) and the SSN-shaped value
are made up.

| File | What it is |
|---|---|
| `issues/page.html` | an order statement with known problems: a dashed date and one without a leading zero, `$12.7` (one decimal), `3.25%` (two), `$0640.00` (leading zero), a dashed phone number, non-breaking spaces in a name and an amount, rows 4 and 5 out of order, and a summary with `2026-03-31` and `$1,284.7` |
| `clean/page.html` | the same page done right |
| `rules.json` | format and sort rules for the table columns and two summary labels |
| `layout.json` | layout rules: visible, inside, in the viewport, below, no overlap, not cut off |
| `*/columns.json`, `*/inventory.json` | what pneumatic.js reads from each page; regenerate with `UPDATE=1 node --test` in `tests/js` (the test checks they match) |
| `*/layout-facts.json` | element boxes as a browser would report them for the layout rules, **written by hand**: on the issue page the export button is hidden, the toolbar is wider than the viewport, the table starts above the summary's bottom, the badge overlaps the summary and two cells are cut off |
| `*/persistence-facts.json` | what a browser would report for data left behind, **written by hand**: on the issue page an SSN-shaped value in the URL, history and a cross-site referrer, an IndexedDB record with personal data, and a cacheable response holding it |

`tests/data_checks.rs` runs the checks on both sets
and generate PDFs from them: one that matches the clean page and one with value, format and
row-count differences, personal data and leaky properties.
