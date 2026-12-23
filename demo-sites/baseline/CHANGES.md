# Order desk: changes from 1.0 to 1.1

A made-up app for the baseline drill. Version 1.0 is what the tests were written for;
version 1.1 is the release they now meet. Every difference is listed here, so the drill can
say which changes the tools caught and how. `changes.json` is the same list for the scoring
step.

## Redesign (the same features, new look or new names)

| Id | Change | Where | How it should be caught |
|---|---|---|---|
| R1 | Search box renamed: label "Search orders" to "Find orders", ids `search`/`search-btn` to `find`/`find-btn`, button "Search" to "Find" | Orders | healed (or waits for approval if the score is low) |
| R2 | Top navigation moved into a left sidebar; link ids `nav-*` to `side-*` | every page | healed |
| R3 | Field label "Customer" renamed to "Client name" (same id and name) | New order | healed |
| R4 | Restyle: header colour, rounded header and buttons, font | every page | masked visual check of the header fails |
| R5 | Summary tiles moved below the table, order reversed | Orders | masked visual check of the summary fails |

## Functionality

| Id | Change | Where | How it should be caught |
|---|---|---|---|
| F1 | "Export CSV" removed | Orders | flagged missing (never healed onto a lookalike) |
| F2 | "Duplicate order" added | Order | listed as a new feature that needs a test |
| F3 | New order gets a review step: "Save order" becomes "Review order", then "Place order" on a new page | New order | flow changed |

## Data

| Id | Change | Where | How it should be caught |
|---|---|---|---|
| D1 | ORD-1003 total 48.00 to 52.00 | Orders grid | value mismatch |
| D2 | "Status" column added | Orders grid | column on the page that the record does not have |
| D3 | ORD-1005 dropped | Orders grid | missing row |
| D4 | "Qty" column dropped | Orders grid | recorded column the page no longer has |

The order value tile changes with D1 and D3 (413.75 to 390.75); the visual check masks the
time stamp only, so that shows up in R5's picture too.
