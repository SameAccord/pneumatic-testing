# Plain-English test scripts

Tests that support and QA staff can read and write without knowing Rust or selectors. A script
is a text file (`.pn`); the Rust runner reads it and drives the browser directly, with nothing to
compile. Scripts run with the same runner as Rust tests: workers, retries, traces, screenshots
on failure, HTML and JUnit reports, tags and requirement IDs.

```text
Suite: Ward desk medications

Test: A new medication order starts as pending @smoke
  Covers: WARD-MEDS-1
  Log in as nurse
  Open patient Smith, John
  Add Tylenol, 500 milligrams
  Check the row with "Tylenol" shows "Pending"
  Check the page shows "Order added: Tylenol 500 mg"
```

`Log in as nurse`, `Open patient Smith, John` and `Add Tylenol, 500 milligrams` are recipes,
written once in [`test-scripts/ward/recipes.pn`](../test-scripts/ward/recipes.pn). The examples
in [`test-scripts/`](../test-scripts) run against the demo sites (made-up data only).

## Running

```text
# start the demo sites
cargo run --release --example demo_server -- 127.0.0.1:8098

# run a folder of scripts (or one file); runner options come after the scripts
cargo run -p pneumatic-runner --bin pneumatic-script -- test-scripts/ward --base-url http://127.0.0.1:8098 --workers 2

# no browser: read every script and report each line that is not understood
cargo run -p pneumatic-runner --bin pneumatic-script -- test-scripts --check

# no browser: what each test will do, line by line, with recipes opened up
cargo run -p pneumatic-runner --bin pneumatic-script -- test-scripts --explain
```

A folder means every `.pn` file below it. Given one file, the runner also reads the other `.pn`
files in its folder for their recipes and data sets (but runs only that file's tests). Every
runner option works: `--tag smoke`, `--retries 1`, `--headed`, `--html report.html`,
`--scans`, `--project`... (`pneumatic-script --help-runner`). `Site: http://...` in a file is
used when the run has no `--base-url`.

From Rust, `pneumatic_test::script::tests(&paths)` returns the scripts as runner tests, to mix
with Rust tests in one `Runner`.

## A file

```text
# Lines starting with # are notes.
Suite: Ward desk patients          (names the tests: "Ward desk patients: <test>")
Site: http://127.0.0.1:8098        (optional)
Data patients: patients.csv        (a data set, next to this file; .csv, .json or .xlsx)

Before each test:                  (optional: steps run before every test in this file)
  Log in as nurse

Recipe: Open patient {name}
  Type "{name}" into Find patient
  Click the Search button
  Click the "{name}" link

Test: Search finds a patient by record number @smoke @regression
  Covers: REQ-12, ado:1234         (requirement and test-case IDs, for reports and evidence)
  Tags: patients                   (more tags; @words in the title count too)
  Skip: waiting for ticket WARD-9  (reported as skipped)
  Type TEST-1003 into Find patient
  ...
```

Indenting is for people; the runner ignores it. One step per line. A full stop at the end and
words like "Then", "And", "I" at the start are ignored ("Then I click Save."). Text in quotes is
taken as written; quotes are optional unless the text holds a joining word like `into` or
`from`. Curly quotes pasted from Word are fine.

## Steps

| Write | Does |
|---|---|
| `Go to /order-desk/`, `Open https://...` | open an address (a path is joined to the base address) |
| `Go to the Meds tab`, `Open the Reports link` | not an address: click it |
| `Go back`, `Reload the page` | |
| `Click Search`, `Click the Save button`, `Double-click ...`, `Right-click ...` | click (also `Tap`, `Press the ... button`, `Select the ... tab`) |
| `Hover over the Help icon` | |
| `Type "Riley" into Search orders`, `Enter 500 in Dose`, `Fill Customer with Avery Stone` | type into a field (replaces what is there) |
| `Clear Notes` | empty a field |
| `Press Enter`, `Press Ctrl+S`, `Press Enter in Find patient` | keys: Enter, Tab, Esc, Space, Backspace, Delete, arrows, Home, End, Page Up/Down, F1 to F12, combinations with `+` |
| `Select "Cable kit" from Item`, `Choose Nurse in Role` | pick a dropdown option by its text (or value) |
| `Tick Urgent`, `Untick Urgent`, `Turn on Dark mode` | checkboxes, switches and radio buttons |
| `Upload "files/scan.pdf" to Attachment` | the path is relative to the script |
| `Wait for the Results table to appear`, `Wait for the spinner to disappear` | |
| `Wait 2 seconds` | a fixed pause (rarely needed: every step already waits) |
| `Take a screenshot called "chart"` | saved with the test's results |
| `Remember the text of the Order number as {order}` | keep what the page shows, use it later as `{order}` |
| `Remember "Avery Stone" as {customer}` | a value of your own |
| `Make up a unique name like "Test Patient" as {who}` | a name unique to this run (`Test Patient r20261221-...`), easy to find and clean up |
| `Use a test patient from patients where unit is Oncology` | pick a row of a data set as `{patient.name}`, `{patient.record}`... |
| `Use the patient "Smith, John" from patients` | the row with that value |
| `Note "checked with the ward manager"` | a line in the report |

## Files: Word, Excel, PDF, Markdown, JSON, HL7, FHIR, C-CDA, XML, HTML

Scripts can read files, fill Word and Excel templates and PDF forms, change cells, keep
downloads and check what a file says. A test with only file lines opens no browser. The full
list, with worked examples (Excel to Word, PDF to Word, Excel to a PDF form, HL7 to Markdown,
FHIR to JSON, C-CDA to a spreadsheet), is in
[office-files.md](office-files.md).

| Write | Does |
|---|---|
| `Read "lab-report.pdf" as {lab}` | keep the file's labelled values as `{lab.patient}`, `{lab.mrn}`... |
| `Fill the template "letter.docx" and save it as "out/{patient.name}.docx"` | fill `{{...}}` blanks with the names set so far |
| `Click Export and save the download as {report}` | keep a downloaded file |
| `Check the spreadsheet {report} matches the Orders table` | the file's rows are the page's rows |
| `Check Potassium in the PDF {lab} is 4.1` | a labelled value in a file |
| `Check the HL7 message {msg} is valid` | the file follows its format's rules |

## Checks

Start with `Check`, `Verify`, `Expect`, `Make sure` or `Confirm` (and an optional `that`).
Every check waits until it is true or the time is up.

| Write | Passes when |
|---|---|
| `Check the page shows "1 order"` | the page's text holds it (any case) |
| `Check the page does not show "Error"` | |
| `Check "Saved" is shown` | the same, written the other way round |
| `Check the Status shows "Pending"`, `... shows as pending`, `... shows exactly "Pending"` | that element's text (or a field's value) holds it, or is it |
| `Check the Status does not show "Verified"` | |
| `Check the Save button is visible` / `is not shown` / `is hidden` | not shown also passes when it is not there at all |
| `Check the Save button is enabled` / `is disabled` | |
| `Check Urgent is ticked` / `is unticked` | |
| `Check Notes is empty`, `Check Dose is focused` | |
| `Check Customer has the value "Avery Stone"` | |
| `Check the Orders table has 6 rows`, `... has no rows`, `Check the Notes list has 2 items` | visible rows (without the header) or items |
| `Check the title is "Order desk"`, `Check the title contains "Orders"` | |
| `Check the address contains new.html` | |

## Naming elements

Name an element the way the screen shows it. The runner tries the strictest reading first and
takes the first that finds exactly one visible element:

1. an element of that kind with exactly that name: `Click Search` tries a button, link, tab,
   menu item... called "Search"; `Type ... into Customer` tries a field labelled "Customer";
2. names that contain the words;
3. a field's label or placeholder;
4. an id or test id spelt like the words (`Search orders` finds `id="search-orders"`,
   `data-testid="search_orders"`);
5. visible text, and for checks, the box around a caption (`the Open orders tile` is the box
   holding the caption "Open orders" and its value).

Add the kind to be precise: `the Save button`, `the Meds tab`, `the Customer field`, `the Role
dropdown`, `the Urgent checkbox`, `the Patients table`, `the Notes list`, `the error message`,
`the Add medication form`, `the Allergies section`, `the Patient actions menu`.

| Phrase | Finds |
|---|---|
| `the row with "Tylenol"`, `the ORD-1002 row` | the table row holding that text |
| `the item with Riley` | the list item holding that text |
| `the second View link`, `the last row`, `the 3rd Edit button` | one of several |
| `Verify in the row with "Ibuprofen"`, `Dose in the Add medication form` | inside another element (`in the`, `inside the`, `within the`, `on the`) |
| `` `#save-order` `` | a selector in backticks, used as is (any Pneumatic selector) |

When the words fit several elements equally well, the step fails and lists them rather than
guessing: add more words, the kind, an ordinal or where it is. When nothing fits, the error lists
the selectors it tried. On Windows, a click that finds no element tries the words on screen
(OCR, for canvas and pictures; build `pneumatic-script` with `--features ocr`).

Steps are found by name every time they run, so a page that moves things around, changes its
ids or is restyled still passes, while a renamed button is a real change and fails.

## Recipes

```text
Recipe: Add {medication}, {dose} {unit}
  Go to the Meds tab
  Type "{medication}" into Medication
  Type "{dose}" into Dose
  Select "{unit}" from Unit
  Click Add order
```

`Add Tylenol, 500 milligrams` runs it with `{medication}` = Tylenol, `{dose}` = 500 and `{unit}`
= milligrams. Recipes may use other recipes. Any script in the run can use any recipe; keep
shared ones in a `recipes.pn` per folder. Fix a recipe once and every test that uses it gets the
fix. When a line could be two recipes, the one with more fixed words wins (`Open patient {name}
on {unit}` over `Open patient {name}`); a true tie is an error. A recipe can only use its own
`{slots}` and names it sets itself, so each one reads on its own. Names a recipe sets
(`Remember ... as {order}`) stay set after it.

## Test data

`Data patients: patients.csv` names a set of rows (CSV with a header line, or a JSON list of
objects). Columns become `{patient.<column>}` after a `Use` step:

```text
Test: An oncology patient's chart shows their unit
  Use a test patient from patients where unit is Oncology
  Open patient {patient.name}
  Check the Record shows {patient.record}
```

`Use a ...` picks one of the rows that fit; the same test always gets the same row, and
different tests spread over the set. `{patient}` alone is the row's name (its `case`, `name`,
`title` or `id` column, else the first). A test whose first line is `For each patient in
patients` runs once per row, as `Title [Smith, John]`, `Title [Garcia, Maria]`...

Use synthetic data only: values appear in test names, reports and traces.

## Problems are reported before anything runs

The runner reads every line before opening a browser and lists each problem with its file and
line: a step it does not understand (with "did you mean"), an unknown recipe or data set, a
recipe that uses itself, a `{name}` a recipe does not have, two tests with the same name. Run
`--check` while writing; it needs no browser.

## How the language itself is tested

- `cargo test -p pneumatic-runner --lib script`: every sentence shape, element phrase, file
  header, recipe and data rule, and the runner's choices (which selector it takes, waiting,
  several matches, what each step does to the page) against a fake page, without a browser.
- `cargo test -p pneumatic-runner --test script_cli`: the `pneumatic-script` command (`--check`,
  `--explain`, runner options, exit codes).
- `cargo test -p pneumatic-runner --test script_cli -- --ignored --nocapture`: every script in
  `test-scripts/` against the demo sites in a real browser (needs Chrome or Edge). The
  [tour](../test-scripts/ward/tour.pn) uses every kind of step at least once.

## What it does not do (yet)

- Chromium (Chrome, Edge) only for now; `--browser firefox`/`webkit` projects do not run
  scripts.
- No `if` or loops beyond `For each`: a script is a list of steps. Branching belongs in a
  recipe per case, or in a Rust test.
- No API or SQL steps yet: those checks stay in Rust tests for now. Files (Word, Excel, CSV,
  PDF) have their own lines ([office-files.md](office-files.md)).
- Sign-in roles (`Runner::role`) are not reachable from a script; use a recipe such as
  `Log in as {role}`. Passwords never go in scripts. If one does, reports show `***` for what
  was typed into a password field, but the script file still holds it.
