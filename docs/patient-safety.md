# Patient-safety checks

A downtime viewer is read when everything else is down, often printed, and acted on at the
bedside. The mistakes that matter most are the quiet ones: another patient's data under this
patient's name, a printed page with no name on it, a dose time an hour out on the night the
clocks change, a name that shows as `O&#39;Brien` or cannot be found at all. The checks in
`pneumatic::patient` look for exactly those. They run in any test, against synthetic test
patients only (findings quote names and MRNs).

| Check | Module | What it finds |
| --- | --- | --- |
| Wrong patient | `patient::switch` | banner, data and printout belonging to different patients, during and after a switch |
| Every printed page | `patient::print` | pages without the name, MRN or print time; rows cut across pages; headers not repeated |
| Clock changes | `patient::times` | wrong times across daylight-saving changes, midnight, leap days and the year end |
| Awkward names | `patient::names` | names mangled, cut off, mis-sorted, unsearchable or misprinted |

Each check returns a `SafetyReport`: `findings` (the same `Finding` as the security checks,
so they go into SARIF and the HTML report) and `checked`, one line per thing it looked at, so a
clean report still says what it covered. `report.ok()`, `report.summary(10)`,
`report.with_id("switch.mixed")`.

## Test patients

```rust
use pneumatic::patient::Patient;
let alice = Patient::new("Example, Alice", "MRN-1001").markers(&["Warfarin"]);
```

A patient is a name, a medical record number and, best of all, a few **markers**: values only
that patient has in the test data (a drug, an allergy, a bed). Medication rows rarely repeat
the patient's name, so markers are how a check tells whose rows are on screen. Build the test
data so each patient has one. `Family, Given` names are also matched as `Given Family`; add
other spellings the application uses with `.also("ALICE EXAMPLE")`. Matching ignores case,
spacing, curly versus straight apostrophes and dash variants, and takes whole words only
(`MRN-1001` does not match `MRN-10011`).

## Wrong patient

```rust
use pneumatic::patient::switch::{self, Screen, SwitchBy, SwitchOptions};
let mut o = SwitchOptions::new(
    Screen::new("#banner")
        .region("medications", "#meds tbody")
        .region("allergies", "#allergies")
        .id_attr("data-patient-id"),               // optional: elements tagged with the MRN
    SwitchBy::Click("#patients tr[data-mrn='{mrn}']".into()),
);
o.print = true;                                     // print after each switch, check each page
o.print_button = Some("#print".into());             // through the app's own Print button
let report = switch::check(&tab, &patients, &o).await?;
assert!(report.ok(), "{}", report.summary(10));
```

A `MutationObserver` in the page writes down every state the screen goes through, so a state
that lasts 80 ms while a component waits for its data is seen, not only the one the screen
settles in. The sequence: open the first patient, switch to each in turn and back, then two
rapid runs that do not wait between clicks (every patient in a row; there and straight back).
The rapid runs catch the out-of-order bug: the answer for the patient you left arrives after
the answer for the one you chose, and wins.

| Finding | Severity | Meaning |
| --- | --- | --- |
| `switch.banner-wrong` | high | after the switch the banner is not (only) the patient asked for |
| `switch.wrong-patient` | high | after the switch settled, a region shows another patient's name, MRN or marker, or a tagged element carries another MRN |
| `switch.mixed` | high from 1 s, else medium | while switching, the banner named one patient over another's data |
| `switch.not-settled` | medium | the screen did not hold still on the right patient within `settle_ms` (5 s); with markers, "right" includes showing one of the patient's markers, so an empty table is still loading |
| `print.*` | | with `print`, see below |

A region that is blank or says "Loading" in between is fine; another patient's rows are not.
`SwitchBy::Url("https://app.test/chart/{mrn}")` opens patients by address instead; each switch
is then a full page load and fewer live-update bugs can show.

The fix for what this finds is usually two lines: clear (or hide) the patient's data as soon
as the patient changes, and drop an answer that arrives for a patient no longer shown (keep a
request number or the MRN, and compare before rendering).

## Every printed page

```rust
use pneumatic::patient::print::{self, PrintOptions, PrintRules};
let grid = tab.read_grid("#meds", None).await?;          // what the screen shows
let bytes = print::print_via(&tab, "#print", &PrintOptions::default()).await?;
let pdf = pneumatic::pdf::read(&bytes)?;
let mut rules = PrintRules::for_patient(alice.clone());
rules.others = vec![bruno.clone(), chandra.clone()];     // none of them may appear
rules.rows = print::rows_from_grid(&grid);               // each row whole, on one page
rules.headers = grid.headers.clone();                    // repeated on every page with rows
rules.print_time.as_mut().unwrap().expect = Some("12/16/2026 14:05".into()); // with the fake clock
let report = print::check(&pdf, &rules);
```

**Print mode.** `print::print_pdf` prints the current page as the browser prints it: print
media (`@media print`), paper size (`letter`, `legal`, `a4`), margins and the page's own
`@page` size. `print::print_via` clicks the application's Print button first and catches its
`window.print()` (no dialog opens), so the print view the application builds is what gets
checked. Chrome's own header and footer are off by default: the printout must carry the
patient itself.

| Finding | Severity | Meaning |
| --- | --- | --- |
| `print.missing-name`, `print.missing-mrn` | high | pages without the patient's name or MRN ("pages 2, 3 of 3") |
| `print.other-patient` | high | another test patient's name, MRN or marker on the page |
| `print.missing-time` | medium | no print time on the page (any date and time, or exactly `expect`) |
| `print.row-split` | high | a row starts at the bottom of one page and ends at the top of the next |
| `print.row-missing` | high | a row on screen is not (whole) on paper |
| `print.headers-missing` | medium | a page with rows but no column-header line |
| `print.page-numbers` | low | "Page n of m" on some pages only, or wrong |
| `print.blank-page` | low | a page with no text |

A row is found by its distinctive words, the ones no other row has (a drug name, its
times); they must all be on one page. A row whose distinctive words are partly on the next (or
previous) page is split. Words many rows share, such as a standard note, cannot say where a
row is, so a split that only cuts such text is not seen. PDF text can glue neighbouring cells
together, so words are matched with spacing ignored. In CSS, `tr { break-inside: avoid }` keeps rows whole and
`thead { display: table-header-group }` repeats headers; a patient line inside `<thead>`
repeats on every page too.

## Clock changes, midnight, leap days and the year end

```rust
use pneumatic::patient::times::{self, Order, TimeEvent, TimeRules};
tab.set_timezone("America/Chicago").await?;
for case in times::edge_cases(&tab, 2026).await? {
    case.start(&tab).await?;                          // fake clock paused 90 min before the edge
    tab.clock().fast_forward(Duration::from_secs(130 * 60)).await?;   // 40 min after it
    tab.goto(chart_url).await?;
    // ... open the patient, note the real time of each dose (clock time minus its age) ...
    let shown = times::read_shown(&tab, "#meds", "Drug", "Given").await?;
    let r = times::check(&tab, &doses, &shown,
        &TimeRules::new("MM/DD/YYYY HH:mm").order(Order::Desc)).await?;
    assert!(r.ok(), "{}: {}", case.id, r.summary(10));
}
```

`edge_cases` finds the moments for the year in the tab's time zone, from the browser's own
time-zone data: `dst-fall-back` (one hour happens twice), `dst-spring-forward` (one hour never
happens), `midnight`, `leap-day` (the next leap year) and `year-end`. A zone without daylight
saving gets no `dst-*` cases. Each case has `notes` saying what to look for.

`check` compares each shown time with the real moment of the event, as the browser's time
zone says it should read, and with the moments that wall time can stand for (none in the
skipped hour, two in the repeated one):

| Finding | Severity | Meaning |
| --- | --- | --- |
| `times.wrong` | high | not the event's time; says how when it can tell: an hour out on a clock-change day, the UTC date with a local time, the wrong year, UTC shown as local |
| `times.nonexistent` | high | a time in the skipped hour, which never happens |
| `times.ambiguous` | medium | a time in the repeated hour with no zone (`CDT`/`CST`) or offset |
| `times.wrong-zone` | high | the zone or offset shown is not the one in force then |
| `times.order` | high | listed by clock time, not real time (`TimeRules::order`) |
| `times.unreadable` | medium | does not match `TimeRules::format` |

Formats are the ones the format checks use (`MM/DD/YYYY HH:mm`, `DD MMM YYYY h:mm A`); a zone
or offset after the time (`CDT`, `GMT+1`, `-05:00`) is read separately. Only the page's time
is fake: times the server computes still come from the server's clock, so seed server-side
events relative to a fixed date instead.

## Awkward names

```rust
use pneumatic::patient::names::{self, NameList, SearchOptions};
let awkward = names::awkward_patients();      // load these as test patients first
let list = NameList::new("#patients tbody tr", "td.name", "td.mrn");
let mut r = names::check_display(&tab, &awkward, &list).await?;
r.merge(names::check_sorted(&tab, "#patients td.name", "en-US", false).await?);
r.merge(names::check_search(&tab, &awkward, &SearchOptions {
    field: "#search".into(), live: true, results: "#patients tbody".into(),
    ..SearchOptions::default() }).await?);
r.merge(names::check_print(&pdf, &awkward));
```

`names::AWKWARD` holds 16 synthetic names: an apostrophe (straight and curly), a hyphen, a
lower-case particle, accents, umlauts, Polish and Vietnamese letters, a two-letter name, a
very long name, Arabic, Hebrew, Chinese, `McDonald`, the surname `Null` and `St. John`.

- **Display** finds each row by MRN and compares the name character for character:
  `names.escaped` (high: `O&#39;Brien`, `O\'Brien`, `O''Brien`), `names.encoding` (high:
  `JosÃ©`, `Wi?niewski`, `�`: UTF-8 read as another encoding, or a `varchar` column),
  `names.different` (high), `names.accents-lost`, `names.punctuation-lost` (`OBrien`,
  `Smith Jones`) and `names.truncated` (medium; low with an ellipsis), `names.case-changed`
  (low: `Mcdonald`; all capitals on purpose is fine). On screen: `names.clipped` (medium when
  a long name is cut off with no ellipsis, low with an ellipsis and no tooltip) and
  `names.bidi` (medium: a right-to-left name without `<bdi>` or `dir="auto"`, so the MRN or
  date beside it can be drawn in the wrong order). A name alone in a table cell or block is
  its own paragraph and needs nothing more; a name sharing a line with the MRN does.
- **Search** tries each patient by family name and by the whole name (high when not found),
  then in lower case, without accents and with a plain apostrophe for a curly one (medium).
  Between searches it searches for nonsense so old results cannot pass the next search.
- **Sorting** compares neighbours with the locale's `Intl.Collator`; when the order matches
  code points instead (accented and lower-case names after Z) it says so.
- **Print** finds each patient's MRN line in the PDF (also when it wraps or is glued to the
  next cell) and checks the name on that page. Right-to-left names come out of PDFs in drawing
  order and often as joined Arabic letter forms, so for them only that right-to-left text was
  printed by the MRN is checked (`?????` is still caught).

## The fixture

`cargo run --example patient_safety` runs all four checks in a real browser against the
fixture's ward view twice: `/ward?bugs=1`, where each check must find its bugs, and `/ward`,
where each must find nothing. The buggy page has the mistakes described above on purpose: the
banner changes before the data and late answers win, the patient prints on page 1 only, dates
come from UTC, "next due" adds wall-clock hours, names arrive HTML-escaped and squeezed into
Latin-1, the list sorts by code point and search is case- and accent-sensitive. See
`src/fixture/patient.rs`.

## Not covered

- Pop-up print windows: `print_via` prints the page that called `window.print()`; a print view
  opened in a new window needs `tab.wait_for_popup` and printing that tab.
- Scanned PDFs and right-to-left text in PDFs whose fonts have no Unicode map: the PDF reader
  cannot read them (`pdf.warnings` says so).
- Server-side times: the fake clock moves the page's time only.
- Sorting the way SQL Server collations sort: the check uses the browser's collation for the
  locale, which agrees with the usual case- and accent-insensitive collations on letters but
  can differ on punctuation.
