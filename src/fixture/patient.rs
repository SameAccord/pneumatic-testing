//! Fixture ward view for the patient-safety checks ([`crate::patient`]). All patients are
//! synthetic. `/ward` does it right; `/ward?bugs=1` has the classic mistakes on purpose:
//!
//! - Wrong patient: choosing a patient changes the banner at once but leaves the last
//!   patient's medications on screen until the new ones arrive, and an answer that arrives
//!   late (for a patient no longer shown) still wins. `/api/ward/meds` answers slowly for
//!   MRN-1001 (700 ms), faster for MRN-1003 (350 ms) and MRN-1002 (150 ms), so quick switching
//!   brings the old answer in last.
//! - Printouts: the patient header prints on page 1 only, column headers do not repeat and
//!   rows are allowed to break across pages. The right version puts the patient and the print
//!   time in a header row that repeats on every page and keeps rows whole.
//! - Times: the date comes from the UTC date while the time is local (wrong day near
//!   midnight), "next due" adds hours on the wall clock (an hour out across a clock change),
//!   no time zone is shown in the repeated hour, and rows sort by the displayed text.
//! - Names: the server sends names HTML-escaped and squeezed into Latin-1 (`O&#39;Brien`,
//!   `Wi?niewski`, as from a varchar column), the list sorts by code point, search is case-
//!   and accent-sensitive, long names are cut off with no ellipsis and right-to-left names are
//!   not isolated from the MRN beside them.

use std::time::Duration;

use serde_json::json;

use super::{Resp, resp};

/// Test patients of the ward: (name, MRN, date of birth, marker drug).
pub const WARD: &[(&str, &str, &str, &str)] = &[
    ("Example, Alice", "MRN-1001", "1984-03-12", "Warfarin"),
    (
        "Sample, Bruno",
        "MRN-1002",
        "1979-11-02",
        "Insulin glargine",
    ),
    ("Demo, Chandra", "MRN-1003", "1991-07-25", "Levetiracetam"),
];

const DRUGS: &[(&str, &str, u32)] = &[
    ("Acetaminophen", "650 mg", 6),
    ("Amlodipine", "5 mg", 24),
    ("Atorvastatin", "40 mg", 24),
    ("Cefazolin", "2 g", 8),
    ("Docusate", "100 mg", 12),
    ("Enoxaparin", "40 mg", 24),
    ("Famotidine", "20 mg", 12),
    ("Furosemide", "40 mg", 12),
    ("Gabapentin", "300 mg", 8),
    ("Hydralazine", "10 mg", 6),
    ("Lisinopril", "10 mg", 24),
    ("Magnesium oxide", "400 mg", 12),
    ("Metformin", "500 mg", 12),
    ("Metoprolol", "25 mg", 12),
    ("Ondansetron", "4 mg", 8),
    ("Pantoprazole", "40 mg", 24),
    ("Potassium chloride", "20 mEq", 12),
    ("Senna", "8.6 mg", 24),
    ("Sertraline", "50 mg", 24),
    ("Tamsulosin", "0.4 mg", 24),
    ("Vancomycin", "1 g", 12),
];

const NOTE: &str = "Check the most recent result before giving. Hold the dose and call the \
prescriber if the result is outside the range on the order. Record the time given and the \
site, and watch for side effects for thirty minutes.";

fn meds(mrn: &str) -> Vec<serde_json::Value> {
    let Some(k) = WARD.iter().position(|w| w.1 == mrn) else {
        return Vec::new();
    };
    let n = if k == 0 { 21 } else { 6 };
    (0..n)
        .map(|i| {
            let (drug, dose, every) = if i == 0 {
                let marker = WARD[k].3;
                (marker, ["5 mg", "10 units", "500 mg"][k], [24, 24, 12][k])
            } else {
                DRUGS[(i - 1 + k * 7) % DRUGS.len()]
            };
            json!({
                "drug": drug,
                "dose": dose,
                "every": every,
                // minutes before now: 10, 40, 70... so the list straddles any edge the
                // clock is set just after
                "ago": 10 + 30 * i,
                "notes": if i % 3 == 1 { NOTE } else { "" },
            })
        })
        .collect()
}

/// How long `/api/ward/meds` waits before answering, per MRN.
pub(super) fn delay(path: &str) -> Option<Duration> {
    let q = path.strip_prefix("/api/ward/meds?")?;
    let mrn = q.split('&').find_map(|kv| kv.strip_prefix("mrn="))?;
    Some(Duration::from_millis(match mrn {
        "MRN-1001" => 700,
        "MRN-1002" => 150,
        "MRN-1003" => 350,
        _ => 40,
    }))
}

/// What a broken server does to names: HTML-escaped, then anything past Latin-1 is `?`.
fn mangle(name: &str) -> String {
    name.replace('&', "&amp;")
        .replace('\'', "&#39;")
        .chars()
        .map(|c| if (c as u32) > 0xFF { '?' } else { c })
        .collect()
}

fn patients(bugs: bool) -> serde_json::Value {
    let mut out: Vec<serde_json::Value> = WARD
        .iter()
        .map(|(n, m, d, _)| json!({ "name": n, "mrn": m, "dob": d }))
        .collect();
    for (i, (n, m, _)) in crate::patient::names::AWKWARD.iter().enumerate() {
        out.push(json!({ "name": n, "mrn": m, "dob": format!("19{:02}-0{}-1{}", 50 + i, 1 + i % 9, i % 9) }));
    }
    if bugs {
        for p in &mut out {
            p["name"] = json!(mangle(p["name"].as_str().unwrap_or("")));
        }
    }
    json!(out)
}

const WARD_PAGE: &str = r##"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><title>Ward view</title>
<link rel="icon" href="data:,">
/*STYLE*/
<style>
 #layout { display: flex; gap: 1.5rem; align-items: flex-start; }
 #list { width: 360px; }
 #patients { width: 100%; }
 #patients tr { cursor: pointer; }
 #banner { font-weight: bold; padding: .5rem; background: #eef; margin-bottom: .5rem; }
 #meds td.notes { max-width: 280px; }
 .print-only, #print-head { display: none; }
 /*NAME_CSS*/
 @media print {
   body { margin: 0; }
   h1, #list, .actions { display: none; }
   #meds .print-only { display: table-row; }
   body.printing-list #chart { display: none; }
   body.printing-list #list { display: block; width: auto; }
   body.printing-list #search { display: none; }
   /*PRINT_CSS*/
 }
</style></head>
<body>
<h1>Ward view</h1>
<div class="actions"><button id="print">Print chart</button>
 <button id="print-list">Print patient list</button></div>
<div id="layout">
 <div id="list">
  <input id="search" placeholder="Search patients" aria-label="Search patients">
  <table id="patients"><thead><tr><th>Patient</th><th>Born</th></tr></thead><tbody></tbody></table>
 </div>
 <div id="chart">
  <div id="banner">No patient selected</div>
  <div id="print-head"></div>
  <table id="meds"><thead>
   <tr class="print-only"><th colspan="5" id="print-row"></th></tr>
   <tr><th>Drug</th><th>Dose</th><th>Given</th><th>Next due</th><th>Notes</th></tr>
  </thead><tbody></tbody></table>
 </div>
</div>
<script>
const BUGS = /*BUGS*/false;
const PATIENTS = /*PATIENTS*/[];
const pad = n => String(n).padStart(2, '0');
const zone = d => { try { return new Intl.DateTimeFormat('en-US', { timeZoneName: 'short' })
  .formatToParts(d).find(p => p.type === 'timeZoneName').value; } catch (e) { return ''; } };
// the broken one takes the date from UTC and the time from local, and shows no zone
const fmt = d => BUGS
  ? pad(d.getUTCMonth() + 1) + '/' + pad(d.getUTCDate()) + '/' + d.getUTCFullYear() + ' ' + pad(d.getHours()) + ':' + pad(d.getMinutes())
  : pad(d.getMonth() + 1) + '/' + pad(d.getDate()) + '/' + d.getFullYear() + ' ' + pad(d.getHours()) + ':' + pad(d.getMinutes()) + ' ' + zone(d);
const fold = s => s.normalize('NFD').replace(/[\u0300-\u036f]/g, '')
  .replace(/\u0142/g, 'l').replace(/\u0141/g, 'L').replace(/[\u2018\u2019\u02bc]/g, "'").toLowerCase();
const collator = new Intl.Collator('en-US', { sensitivity: 'base', numeric: true });
const rows = PATIENTS.slice().sort(BUGS
  ? (a, b) => a.name < b.name ? -1 : a.name > b.name ? 1 : 0
  : (a, b) => collator.compare(a.name, b.name));
const $ = s => document.querySelector(s);
const cell = (tag, text, cls) => { const c = document.createElement(tag); c.textContent = text; if (cls) c.className = cls; return c; };

function renderList() {
  const q = $('#search').value.trim();
  const tb = $('#patients tbody');
  tb.textContent = '';
  for (const p of rows) {
    const hay = p.name + ' ' + p.mrn;
    if (q && !(BUGS ? hay.includes(q) : fold(hay).includes(fold(q)))) continue;
    const tr = document.createElement('tr');
    tr.dataset.mrn = p.mrn;
    // name and MRN share a line: the broken one does not isolate a right-to-left name
    const who = cell('td', '', 'who');
    const n = cell('span', '', 'name');
    if (BUGS) n.textContent = p.name;
    else { const b = document.createElement('bdi'); b.textContent = p.name; n.appendChild(b); }
    who.append(n, ' ', cell('span', p.mrn, 'mrn'));
    tr.append(who, cell('td', p.dob, 'dob'));
    tr.addEventListener('click', () => openPatient(p));
    tb.appendChild(tr);
  }
}

let current = null, seq = 0;
function heading(p) { return p.name + ' · ' + p.mrn + ' · DOB ' + p.dob; }
async function openPatient(p) {
  current = p;
  const mine = ++seq;
  $('#banner').textContent = heading(p);
  $('#print-row').textContent = heading(p);
  $('#print-head').textContent = heading(p);
  const tb = $('#meds tbody');
  if (!BUGS) tb.innerHTML = '<tr><td colspan="5">Loading…</td></tr>';
  const r = await fetch('/api/ward/meds?mrn=' + encodeURIComponent(p.mrn));
  const meds = await r.json();
  if (!BUGS && mine !== seq) return; // a newer patient was chosen meanwhile
  const now = Date.now();
  const list = meds.map(m => {
    const given = new Date(now - m.ago * 60000);
    let due;
    if (BUGS) { due = new Date(given.getTime()); due.setHours(due.getHours() + m.every); }
    else due = new Date(given.getTime() + m.every * 3600000);
    return { m, given, due, shown: fmt(given) };
  });
  if (BUGS) list.sort((a, b) => a.shown < b.shown ? 1 : a.shown > b.shown ? -1 : 0);
  else list.sort((a, b) => b.given - a.given);
  tb.textContent = '';
  for (const x of list) {
    const tr = document.createElement('tr');
    tr.dataset.patientId = p.mrn;
    tr.append(cell('td', x.m.drug), cell('td', x.m.dose), cell('td', x.shown, 'given'),
      cell('td', fmt(x.due), 'due'), cell('td', x.m.notes, 'notes'));
    tb.appendChild(tr);
  }
}

function stampPrintTime() {
  const d = new Date();
  const t = 'Printed ' + pad(d.getMonth() + 1) + '/' + pad(d.getDate()) + '/' + d.getFullYear() + ' ' + pad(d.getHours()) + ':' + pad(d.getMinutes());
  if (current) {
    $('#print-row').textContent = heading(current) + ' · ' + t;
    $('#print-head').textContent = heading(current) + ' · ' + t;
  }
}
$('#print').addEventListener('click', () => { document.body.classList.remove('printing-list'); stampPrintTime(); window.print(); });
$('#print-list').addEventListener('click', () => { document.body.classList.add('printing-list'); window.print(); });
window.addEventListener('afterprint', () => document.body.classList.remove('printing-list'));
$('#search').addEventListener('input', renderList);
renderList();
</script>
</body></html>
"##;

const NAME_CSS_BUGS: &str = "#patients { table-layout: fixed; } \
    #patients td.who { overflow: hidden; white-space: nowrap; }";
const PRINT_CSS_OK: &str =
    "#meds tr { break-inside: avoid; } #meds thead { display: table-header-group; }";
const PRINT_CSS_BUGS: &str = "#print-head { display: block; margin-bottom: 8px; } #meds .print-only { display: none; } #meds thead { display: table-row-group; }";

/// The routes of this module, or `None` for every other path.
pub(super) fn route(p: &str, q: &str, html: &dyn Fn(&str) -> Vec<u8>) -> Option<Resp> {
    let param = |k: &str| {
        url::form_urlencoded::parse(q.as_bytes())
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.to_string())
    };
    Some(match p {
        "/ward" => {
            let bugs = param("bugs").is_some_and(|v| v == "1");
            let page = WARD_PAGE
                .replace("/*BUGS*/false", if bugs { "true" } else { "false" })
                .replace("/*PATIENTS*/[]", &patients(bugs).to_string())
                .replace("/*NAME_CSS*/", if bugs { NAME_CSS_BUGS } else { "" })
                .replace(
                    "/*PRINT_CSS*/",
                    if bugs { PRINT_CSS_BUGS } else { PRINT_CSS_OK },
                );
            resp(
                "200 OK",
                "text/html; charset=utf-8",
                "Cache-Control: no-store\r\n",
                html(&page),
            )
        }
        "/api/ward/meds" => resp(
            "200 OK",
            "application/json",
            "Cache-Control: no-store\r\n",
            json!(meds(&param("mrn").unwrap_or_default())).to_string(),
        ),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mangled_like_a_varchar_column() {
        assert_eq!(mangle("O'Brien, Siobhan"), "O&#39;Brien, Siobhan");
        assert_eq!(mangle("Wiśniewski, Łukasz"), "Wi?niewski, ?ukasz");
        assert_eq!(mangle("Núñez, José"), "Núñez, José");
    }

    #[test]
    fn markers_belong_to_one_patient() {
        for (k, w) in WARD.iter().enumerate() {
            for (j, o) in WARD.iter().enumerate() {
                let has = meds(o.1).iter().any(|m| m["drug"] == w.3);
                assert_eq!(has, j == k, "{} in {}'s list", w.3, o.0);
            }
        }
        assert_eq!(
            delay("/api/ward/meds?mrn=MRN-1001").unwrap().as_millis(),
            700
        );
    }
}
