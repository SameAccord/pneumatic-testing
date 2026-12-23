# Word, Excel, PDF and other files

Pneumatic can do the paperwork around your work, not only click through web pages. It reads
Word documents, Excel workbooks, CSV files, PDFs, Markdown, JSON, HL7 v2 messages, FHIR and
C-CDA records, XML, HTML and plain text. It fills in templates, changes cells, and checks what a
file says. Nothing from Microsoft Office or LibreOffice needs to be installed,
and a script that only works with files opens no browser.

It is built with healthcare in mind (discharge paperwork, lab letters, census sheets,
intake forms), but it works the same for any office work.

Everything in the examples is made up. Use made-up or test data when you try it, and follow
your organisation's rules before you point it at real patient files.

## Three examples to start from

They live in [`test-scripts/office/`](../test-scripts/office/), with the sample files next to
them. Run them from the Pneumatic folder:

```text
cargo run -p pneumatic-runner --bin pneumatic-script -- test-scripts/office
```

The new documents land in `test-scripts/office/out/`. The whole folder takes well under a second.

### 1. Excel to Word: one letter per row

`patients-today.xlsx` lists today's discharges. `discharge-template.docx` is an ordinary Word
document with blanks written as `{{patient.name}}`, `{{patient.mrn}}`,
`{{patient.medications}}` and so on.

```text
Suite: Excel to Word
Data discharges: patients-today.xlsx

Test: A discharge summary for each patient
  For each patient in discharges
  Fill the template "discharge-template.docx" and save it as "out/Discharge summary - {patient.name}.docx"
  Check the file "out/Discharge summary - {patient.name}.docx" has nothing left to fill
```

`For each patient in discharges` runs the lines once per row, so four rows make four documents.
The column names become the blanks' names: the column "Date of birth" fills
`{{patient.date of birth}}`. Dates and numbers come out the way Excel shows them
(`01/09/1949`, `1,250.00`), and a cell with several lines (a medicine list) stays several lines
in Word.

### 2. Excel to Word: one table with a row per patient

`census-template.docx` has a table with one row of blanks: `{{row.name}}`, `{{row.mrn}}`...
That row is copied once for each row of the data.

```text
Test: One census page with a row per patient
  Fill the template "census-template.docx" with every row of discharges and save it as "out/Discharges today.docx"
  Check the file "out/Discharges today.docx" has 4 rows
```

### 3. PDF to Word: a letter from a lab report

`lab-report.pdf` is a lab report as a report tool prints it. `Read` pulls out every
"Label: value" line and every table.

```text
Test: A results letter from a lab report
  Read "lab-report.pdf" as {lab}
  Check Patient in the PDF {lab} is "Example, Alice"
  Fill the template "lab-letter-template.docx" with every row of the PDF {lab} and save it as "out/Results letter - {lab.patient}.docx"
  Save the table of the PDF {lab} as "out/Lab results - {lab.patient}.xlsx"
```

After `Read ... as {lab}`, the PDF's "Patient:" line is `{lab.patient}`, "Ordering provider:"
is `{lab.ordering provider}`, and so on. The letter's results table gets one row per result
in the PDF. The last line keeps the results as a spreadsheet as well.

A fourth example, [`excel-to-pdf-form.pn`](../test-scripts/office/excel-to-pdf-form.pn), fills
a fillable PDF form (an intake form) for each patient.

### 5. Other formats: HL7, FHIR, C-CDA, Markdown, JSON, XML, HTML

[`formats.pn`](../test-scripts/office/formats.pn) has five more tests:

- An HL7 lab result (`lab-result.hl7`) becomes a Markdown note, one table row per result.
- A FHIR bundle (`patient-bundle.json`) fills a JSON referral.
- A C-CDA discharge summary's medicines list (`discharge-summary.xml`) is saved as a spreadsheet.
- An HTML census and an XML order list are checked, and the order list is saved as Markdown.
- The discharge list becomes a Markdown shift handoff.

```text
Test: An HL7 lab result becomes a Markdown note
  Read "lab-result.hl7" as {msg}
  Check the HL7 message {msg} is valid
  Check patient name in the HL7 message {msg} is "Example, Alice"
  Check OBX(4)-5 in the HL7 message {msg} is 162
  Fill the template "results-note-template.md" with every row of the HL7 message {msg} and save it as "out/Results note - {msg.patient name}.md"
```

## What each kind of file gives you

`Read ... as {x}` gives every file's labelled values as `{x.label}`, and its tables for
`with every row of`, `has N rows` and `Save the table`.

| Kind | Labelled values | Tables | `is valid` checks |
|---|---|---|---|
| Word (.docx) | "Label: value" lines, two-cell table rows | every table | it opens |
| Excel (.xlsx) | label cells with the value beside them on any sheet, every cell (`{x.b2}` on the first sheet, `{x.notes!b2}` on another) | every sheet | it opens |
| CSV | | the file | it opens |
| PDF | form fields, "Label: value" lines | tables found from the layout | it opens |
| Markdown (.md) | "Label: value" lines (also `**Label:** value` and list items), two-cell rows | every pipe table, named by the heading above it | it opens |
| JSON (.json) | every value by its path (`referral.patient`) and by its own name when only one field has it | the first list of objects | valid JSON |
| FHIR (JSON with a `resourceType`) | also `patient name`, `birth date`, `gender`, `mrn` | Observations, Medications, Resources | also the FHIR R4 parts the common clinical resources must have (an Observation's status and code; a MedicationRequest's status, intent, subject and medication; and so on for 14 resources), coded fields that take a fixed list (status, intent, Bundle type), a `fullUrl` on each entry of a Bundle that is not a transaction or batch, well-formed dates and gender |
| HL7 v2 (.hl7, or a .txt that starts with `MSH|`) | every field as `PID-5`, `PID-5.1`, `OBX(2)-5`; also `patient name`, `mrn`, `birth date`, `sex`, `message type`, `control id`, `location`, `order` | Results (from OBX), Allergies (from AL1) | starts with MSH, has a message type, control id and version, every segment has a proper name, results follow an order |
| XML (.xml) | every element by its path and by its own name when unique, attributes as `element@attribute` | repeated records (`<order>` after `<order>`) | well-formed |
| C-CDA (XML with `<ClinicalDocument>`) | also `patient name`, `birth date`, `gender`, `mrn`, `title`, `document date`, `author` | one per section with a table (Discharge Medications, Allergies...) | also the parts a C-CDA document needs (template, patient, author, custodian, sections) |
| HTML (.html) | `<dt>`/`<dd>` pairs, "Label: value" lines, two-cell rows | every table, named by its caption or the heading above | it opens |
| Text (.txt, .log) | "Label: value" lines | | it opens |

The validity checks catch the common mistakes. They are not a full validator: a FHIR server or
an HL7 interface engine checks much more (profiles, code systems, segment order per message
type). The samples here were also checked with the official HAPI FHIR validator and HAPI's HL7
v2 parser; the first time, HAPI found three things the checks above missed in the sample
bundle, and the checks now catch those too.

### Text in other encodings

Text files (CSV, text, Markdown, JSON, HL7, XML, HTML) are read as UTF-8 when they are, as
UTF-16 when they start with its mark or look like it (Excel's "Unicode Text" export), and
otherwise as Windows-1252, which older Windows programs and Excel's plain "CSV" save use (it
covers Latin-1). Accented names come through either way. Filled and saved files are always
UTF-8: an XML declaration or HTML `charset` that named another encoding is changed to say
UTF-8, and a CSV with accents in it starts with the mark that tells Excel it is UTF-8.

### Limits that keep a bad file from taking the machine

- A .docx or .xlsx that would unpack to more than 512 MB is refused (a "zip bomb").
- XML that declares its own entities (a `DOCTYPE` with `[...]`) is refused: entities can expand
  to gigabytes or pull in other files. A `DOCTYPE` that only names a DTD is fine; the DTD is
  never fetched.
- XML nested more than 256 levels deep is refused. JSON stops at 128 levels.
- A sheet's table holds at most 5 million cells, so a stray cell in the far corner
  (`XFD1048576`) cannot make it huge. Formatted empty rows below the data are not rows.
- `Read ... as {x}` keeps at most 5,000 `{x.label}` names. Checks on the file read it
  themselves, so every value can still be checked.

### How big a file is fine

Timed on a Linux cloud machine, with the release build:

| File | Read | Memory |
|---|---|---|
| Excel, 50,000 rows by 10 columns | about 1.3 s (openpyxl in read-only mode: 3.8 s) | about 260 MB |
| PDF, 200 pages of text | 0.05 s | 22 MB |
| Word, 3,000 paragraphs and a 1,500-row table | 0.06 s | 37 MB |
| Word table filled with 50,000 rows | about 2.5 s | about 600 MB |

## Making a template

1. Open the document you already use in Word (or Excel).
2. Where a value should go, type its name between double curly brackets: `{{patient.name}}`.
   Upper or lower case and extra spaces do not matter.
3. Save it as `.docx` (or `.xlsx`). Keep the original: Pneumatic never changes the template,
   it always saves a filled copy.

Markdown, JSON, HL7, XML, HTML and text templates work the same way. Each value is written
the way that format needs it: escaped inside JSON quotes, HL7 escapes for `|` and `^`, `&amp;`
in XML and HTML, and `<br>` for a line break in a Markdown or HTML table. A JSON placeholder
outside quotes (`"urgent": {{urgent}}`) takes the value as written, so it must be a number,
`true`, `false` or `null`. A filled JSON or XML file is checked before it is saved.

You can format a blank like any other text (bold, a font, a colour): the value takes the
formatting of the place where its blank starts. Blanks work in the body, tables, headers and
footers.

- **Names**: inside a `For each patient` test, a column called "MRN" is `{{patient.mrn}}`. If
  only one thing has an MRN, `{{mrn}}` works too.
- **A table row per item**: put `{{row.something}}` blanks in one table row of a Word or
  Markdown template and write `with every row of ...` in the Fill line. A data set or any file
  with a table can supply the rows (an Excel sheet, a CSV file, a PDF, an HL7 message's results,
  a FHIR bundle's observations...).
- **Short names**: `{{patient name}}` takes `{msg.patient name}` when nothing else read has a
  patient name.
- **A blank with no value stops the line** with a message naming it, and no file is written.
  That way a letter never goes out with `{{...}}` still in it.
- **PDF forms**: a fillable PDF needs no blanks. Its fields are filled by their names (a field
  called "MRN" takes `{patient.mrn}` or `{mrn}`). Check boxes are ticked by "yes", "true" or
  "x". Fields with no value are left as they were.

## Every file line

A file is its path in quotes, starting from the script's folder (`"letters/template.docx"`),
or a name it was kept as, after a word like file, document, spreadsheet, PDF, message, note or
bundle: `the file {report}`, `the PDF {lab}`, `the HL7 message {msg}`, `the FHIR bundle {fhir}`.

| Write | Does |
|---|---|
| `Read "lab-report.pdf" as {lab}` | keep the file's values as `{lab.patient}`, `{lab.mrn}`... (Excel cells as `{lab.b2}`); `{lab}` is the file |
| `Fill the template "letter.docx" and save it as "out/{patient.name}.docx"` | fill the blanks with every name set so far; save a copy |
| `Fill "census.docx" with every row of discharges and save it as "out/census.docx"` | also copy the `{{row.x}}` table row once per row (a data set, or a file) |
| `Fill the form "intake.pdf" and save it as "out/intake.pdf"` | fill a PDF form's fields |
| `Set cell C2 in "budget.xlsx" to 1200` | change a cell (plain numbers stay numbers; a date in a date cell stays a date) |
| `Set cell C2 on sheet "Totals" in "budget.xlsx" to 1200 and save it as "out/budget.xlsx"` | the same, on another sheet, into a copy |
| `Replace "home" with "rehab" in "out/letter.docx"` | change words in a Word document (`and save it as ...` for a copy) |
| `Save the table of the PDF {lab} as "out/results.xlsx"` | a table (the first, or `the second table`...) as a new .xlsx, .csv, .docx, .md, .html or .json |
| `Click Export to Excel and save the download as {report}` | keep what a button downloads (this one needs the browser) |

Names in a saved file's name lose characters a file name cannot hold, so a value such as
`10/12` never makes folders.

### Checks

| Write | Passes when |
|---|---|
| `Check the file "out/letter.docx" contains "Dear Alice"` | the text is there (any case and spacing); `does not contain` for the opposite |
| `Check the file "out/letter.docx" has nothing left to fill` | no `{{...}}` is left |
| `Check the PDF {lab} has 2 pages` | |
| `Check the spreadsheet {report} has 12 rows` | the first sheet's (or table's) rows below its header |
| `Check cell B2 in "totals.xlsx" is 15` | numbers compare by value (`15.0` is `15`) |
| `Check Potassium in the PDF {lab} is 4.1` | a labelled value: PDF fields and "Label: value" lines, Word two-column rows, Excel label cells |
| `Check the workbook "a.xlsx" has a sheet called "Summary"` | |
| `Check the file "out/x.pdf" exists` | |
| `Check the HL7 message {msg} is valid` | the file follows its format's rules (see the table above); `is not valid` for the opposite |
| `Check the spreadsheet {report} matches the Orders table` | the file's rows are the rows the page shows (needs the browser) |

## Comparing an export with the screen

A common check: does the Excel export hold what the screen shows?

```text
Test: The orders export matches the screen
  Go to /orders
  Click Export to Excel and save the download as {export}
  Check the spreadsheet {export} matches the Orders table
  Check the spreadsheet {export} has 20 rows
```

Rows are compared in order, column by column, by header name. A number counts as the same
when only its format differs (`12.7` and `12.70`), and the report says so. Values in the report
are masked.

## Scanned PDFs

A scanned page is a picture of text, so there is nothing to read until OCR reads the picture.
On **Windows**, `Read` hands each scanned page's picture to Windows' own OCR engine, the same
one Pneumatic's `ocr=` steps use. It reads JPEG scans and fax-style (CCITT) scans, and makes
large scans smaller first. On **Linux and macOS** there is no OCR engine. The page stays
unread, and the result says so.

Be careful with OCR results:

- OCR is slower than reading a text PDF: expect around a second or two per page, not
  milliseconds. This has not been timed yet.
- It can misread characters (`O` and `0`, `l` and `1`), so check names, dates, record
  numbers and doses against the paper before using them. `Read` warns when a page was read
  by OCR.
- Scans stored as JBIG2 or JPEG 2000 pictures (some copiers use them) cannot be read.

## How it was tested

- `scripts/make-edge-files.py` makes 54 awkward files with other tools (openpyxl, xlsxwriter,
  python-docx, reportlab, pypdf and LibreOffice): empty files, accents and other scripts,
  several sheets, merged cells, every number format, split placeholders, headers and footers,
  nested tables, encrypted and cut-off PDFs, old-Excel and UTF-16 CSVs, HL7 with every escape
  and MLLP framing, a zip bomb and XML entity attacks. `tests/office_edge.rs` checks each one
  against what its maker put in it:
  `PNEUMATIC_EDGE_DIR=/tmp/edge cargo test --release --test office_edge`.
- `tests/fuzz_smoke.rs` feeds every reader thousands of broken inputs on each `cargo test`
  (`PNEUMATIC_FUZZ_ITERS=20000` for more).
- `test-scripts/office/every-line.pn` uses every file line that needs no browser.
- `scripts/check-office-on-windows.ps1` checks what only a Windows PC can: OCR of a scanned PDF,
  every output opened in real Word and Excel, and the download and compare lines in Chrome or
  Edge against the demo site.

## What it does not do

- Old `.doc` and `.xls` files (before 2007): open them in Word or Excel and save as `.docx` or
  `.xlsx`.
- Password-protected Office files.
- Word's own mail-merge fields (shown as «Name»): use `{{Name}}` blanks instead.
- Page counts of Word documents: only Word itself knows where the pages break.
- Formulas: after cells change, Excel works the formulas out again when it opens the file.
  Reading the changed file with Pneumatic still shows the old results.
- Charts, pictures, comments and pivot tables are left as they are and not read.
- A JSON number too big for a 64-bit float (`1e400`) is refused, and a whole number with more
  than 19 digits loses its last digits. Real records keep long IDs as text.
- A file with several HL7 messages reads as one: the second message's segments come out as
  `MSH(2)`, `PID(2)` and so on.

## From Rust and from Claude

From Rust, `pneumatic::office` has the same pieces (`office::open`, `fill_template`,
`set_cells`, `save_table`). Inside a test, `t.read_document(..)` and `t.fill_template(..)`
add them to the report as steps. In JSON step lists, `fill_template`, `set_cells` and
`expect_document` do the same.

In `pneumatic-mcp`, Claude has four tools: `office_read`, `office_fill`, `office_set_cells`
and `office_compare`. Filled copies go to the output folder, and values that look like
personal data are masked when it reads a file.
