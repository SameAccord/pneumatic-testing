//! Awkward patient names through search, sorting, display and print. Names with an
//! apostrophe, a hyphen, accents, a particle, great length or a right-to-left script are where
//! encoding, escaping, collation and layout bugs show; [`awkward_patients`] is a synthetic set
//! to load as test patients.
//!
//! - Display ([`check_display`]): each row with a test patient's MRN must show the name as
//!   stored. `names.escaped` (high: `O&#39;Brien`, `O\'Brien`), `names.encoding` (high:
//!   `JosÃ©`, `Jos?`, `�`), `names.different` (high), `names.accents-lost` (medium:
//!   `Nunez` for `Núñez`), `names.punctuation-lost` (medium: `OBrien`, `Smith Jones`),
//!   `names.truncated` (medium, low with an ellipsis), `names.case-changed` (low: `Mcdonald`),
//!   `names.clipped` (cut off on screen: medium with no ellipsis, low with an ellipsis and no
//!   tooltip), `names.bidi` (medium: a right-to-left name sharing a line with other text,
//!   such as its MRN, without `<bdi>` or `dir="auto"`, so the MRN can be drawn in the wrong
//!   order; a name alone in a table cell or block is its own paragraph and is fine).
//! - Search ([`check_search`]): each patient must be found by family name and by the whole
//!   name (high), and, as users type them, in lower case, without accents and with a plain
//!   apostrophe for a curly one (medium). `names.search`.
//! - Sorting ([`check_sorted`]): the list must be in the order of the locale's collation
//!   (`Intl.Collator`), not code-point order that puts `Ávila` after `Zimmer` and `de Vries`
//!   after `Young`. `names.sort` (medium).
//! - Print ([`check_print`], feature `pdf`): each patient's name on the printout as stored,
//!   found by the MRN line.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{Patient, SafetyReport, clip, contains_word, norm};
use crate::security::Severity;
use crate::tab::Tab;

/// Synthetic awkward names: (name, MRN, what makes it awkward).
pub const AWKWARD: &[(&str, &str, &str)] = &[
    ("O'Brien, Siobhan", "AWK-0001", "apostrophe"),
    ("D\u{2019}Angelo, Marco", "AWK-0002", "curly apostrophe"),
    ("Smith-Jones, Ava", "AWK-0003", "hyphen"),
    (
        "van der Berg, Pieter",
        "AWK-0004",
        "lower-case particle and spaces",
    ),
    ("Núñez, José", "AWK-0005", "accents"),
    (
        "Müller-Lüdenscheidt, Zoë",
        "AWK-0006",
        "umlauts, diaeresis and hyphen",
    ),
    ("Wiśniewski, Łukasz", "AWK-0007", "Polish letters"),
    (
        "Nguyễn, Thị Minh Khai",
        "AWK-0008",
        "stacked Vietnamese accents",
    ),
    ("Ng, Li", "AWK-0009", "very short"),
    (
        "Featherstonehaugh-Montgomery-Wolstenholme, Maximiliana Alexandra Josephine",
        "AWK-0010",
        "very long",
    ),
    ("العلي, محمد", "AWK-0011", "Arabic, right to left"),
    ("כהן, שרה", "AWK-0012", "Hebrew, right to left"),
    ("王, 小明", "AWK-0013", "Chinese"),
    ("McDonald, Mary-Kate", "AWK-0014", "capital inside the name"),
    ("Null, Christopher", "AWK-0015", "the surname Null"),
    ("St. John, Olivia", "AWK-0016", "full stop and space"),
];

/// [`AWKWARD`] as test patients.
pub fn awkward_patients() -> Vec<Patient> {
    AWKWARD
        .iter()
        .map(|(n, m, _)| Patient::new(*n, *m))
        .collect()
}

/// Is there a right-to-left letter (Hebrew, Arabic, Syriac, Thaana...) in the text?
pub fn has_rtl(s: &str) -> bool {
    s.chars().any(|c| {
        matches!(c as u32,
            0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF | 0x10800..=0x10FFF | 0x1E800..=0x1EFFF)
    })
}

const FOLD: &[(&str, &str)] = &[
    ("ÀÁÂÃÄÅĀĂĄ", "A"),
    ("àáâãäåāăą", "a"),
    ("ÇĆĈĊČ", "C"),
    ("çćĉċč", "c"),
    ("ĎĐ", "D"),
    ("ďđ", "d"),
    ("ÈÉÊËĒĔĖĘĚ", "E"),
    ("èéêëēĕėęěễếềểệẽẹẻ", "e"),
    ("ĜĞĠĢ", "G"),
    ("ĝğġģ", "g"),
    ("ÌÍÎÏĨĪĬĮİ", "I"),
    ("ìíîïĩīĭįıịỉ", "i"),
    ("ŁĹĻĽĿ", "L"),
    ("łĺļľŀ", "l"),
    ("ÑŃŅŇ", "N"),
    ("ñńņň", "n"),
    ("ÒÓÔÕÖØŌŎŐ", "O"),
    ("òóôõöøōŏőồốổỗộờớởỡợơọỏ", "o"),
    ("ŔŖŘ", "R"),
    ("ŕŗř", "r"),
    ("ŚŜŞŠȘ", "S"),
    ("śŝşšș", "s"),
    ("ŢŤȚ", "T"),
    ("ţťț", "t"),
    ("ÙÚÛÜŨŪŬŮŰŲ", "U"),
    ("ùúûüũūŭůűųưừứửữựụủ", "u"),
    ("ÝŸ", "Y"),
    ("ýÿỳỹỷỵ", "y"),
    ("ŹŻŽ", "Z"),
    ("źżž", "z"),
    ("ạảấầẩẫậắằẳẵặ", "a"),
    ("Ễ", "E"),
    ("ḥḤ", "h"),
];

/// Letters without their accents (`Núñez` -> `Nunez`, `Łukasz` -> `Lukasz`, `ß` -> `ss`);
/// combining marks are dropped. Letters outside the table stay as they are.
pub fn fold_accents(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if ('\u{0300}'..='\u{036F}').contains(&c) {
            continue;
        }
        match c {
            'ß' => out.push_str("ss"),
            'Æ' => out.push_str("AE"),
            'æ' => out.push_str("ae"),
            'Œ' => out.push_str("OE"),
            'œ' => out.push_str("oe"),
            _ => match FOLD.iter().find(|(from, _)| from.contains(c)) {
                Some((_, to)) => out.push_str(to),
                None => out.push(c),
            },
        }
    }
    out
}

/// One way a shown name differs from the stored one.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct NameIssue {
    pub id: &'static str,
    pub severity: Severity,
    pub what: String,
}

fn issue(id: &'static str, severity: Severity, what: impl Into<String>) -> Option<NameIssue> {
    Some(NameIssue {
        id,
        severity,
        what: what.into(),
    })
}

fn squash_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn plain(s: &str) -> String {
    s.replace(['\u{2018}', '\u{2019}', '\u{02BC}'], "'")
        .replace(['\u{2010}', '\u{2011}', '\u{2013}'], "-")
}

fn classify_one(expected: &str, shown: &str) -> Option<NameIssue> {
    let (e, s) = (squash_ws(expected), squash_ws(shown));
    if plain(&e) == plain(&s) {
        return None;
    }
    let lower = s.to_lowercase();
    if ["&#", "&amp;", "&apos;", "&quot;", "&lt;", "&gt;"]
        .iter()
        .any(|x| lower.contains(x))
        && !e.contains('&')
    {
        return issue(
            "names.escaped",
            Severity::High,
            "HTML escaping shows as text (encoded twice)",
        );
    }
    if (s.contains("\\'") || s.contains("\\\"") || s.contains("''")) && !e.contains('\\') {
        return issue(
            "names.escaped",
            Severity::High,
            "quote escaping shows as text (SQL or JavaScript escaping left in)",
        );
    }
    let mojibake = s.contains('\u{FFFD}')
        || s.chars().zip(s.chars().skip(1)).any(|(a, b)| {
            matches!(
                a,
                'Ã' | 'Â' | 'Å' | 'Ä' | 'Ø' | 'Ù' | 'â' | 'Ð' | 'Ñ' | 'Õ' | 'Ö' | '×'
            ) && ('\u{80}'..='\u{BF}').contains(&b)
                || (a == 'â' && b == '€')
        });
    if mojibake && !expected.contains('\u{FFFD}') {
        return issue(
            "names.encoding",
            Severity::High,
            "characters garbled (UTF-8 read as another encoding)",
        );
    }
    if s.contains('?') && !e.contains('?') {
        let ec: Vec<char> = e.chars().collect();
        let sc: Vec<char> = s.chars().collect();
        let same_ascii = |a: &[char], b: &[char]| {
            let aa: String = a.iter().filter(|c| c.is_ascii() && **c != '?').collect();
            let bb: String = b.iter().filter(|c| c.is_ascii() && **c != '?').collect();
            aa == bb
        };
        if same_ascii(&ec, &sc) {
            return issue(
                "names.encoding",
                Severity::High,
                "letters replaced by \"?\" (stored or sent without Unicode, e.g. a varchar column)",
            );
        }
    }
    if fold_accents(&plain(&e)) == fold_accents(&plain(&s)) {
        return issue("names.accents-lost", Severity::Medium, "accents dropped");
    }
    let stem = s
        .trim_end_matches('\u{2026}')
        .trim_end_matches("...")
        .trim_end();
    let dotted = stem.len() < s.len();
    if !stem.is_empty()
        && stem.chars().count() < e.chars().count()
        && plain(&e).starts_with(&plain(stem))
    {
        return if dotted {
            issue(
                "names.truncated",
                Severity::Low,
                format!(
                    "shortened to {} of {} characters, with an ellipsis",
                    stem.chars().count(),
                    e.chars().count()
                ),
            )
        } else {
            issue(
                "names.truncated",
                Severity::Medium,
                format!(
                    "cut to {} of {} characters with no sign it was shortened",
                    stem.chars().count(),
                    e.chars().count()
                ),
            )
        };
    }
    if e.to_lowercase() == s.to_lowercase() {
        if s == s.to_uppercase() {
            return None; // upper case on purpose
        }
        return issue(
            "names.case-changed",
            Severity::Low,
            "capitals changed (McDonald, van der Berg)",
        );
    }
    let letters = |x: &str| -> String {
        fold_accents(x)
            .to_lowercase()
            .chars()
            .filter(|c| c.is_alphanumeric())
            .collect()
    };
    if letters(&e) == letters(&s) {
        return issue(
            "names.punctuation-lost",
            Severity::Medium,
            "apostrophe, hyphen or spacing changed",
        );
    }
    issue("names.different", Severity::High, "a different name")
}

/// How the shown name differs from the patient's name (any of its forms); `None` when it is
/// right.
pub fn classify(p: &Patient, shown: &str) -> Option<NameIssue> {
    let mut best: Option<NameIssue> = None;
    for form in p.name_forms() {
        // one form shown right is enough
        let i = classify_one(&form, shown)?;
        if best.as_ref().is_none_or(|b| i.severity < b.severity) {
            best = Some(i);
        }
    }
    best
}

/// One row of a patient list, as the page shows it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NameShown {
    pub mrn: String,
    pub text: String,
    /// `title` or `aria-label`: where the full name is when the text is shortened
    pub title: String,
    /// the text is wider than its box and the overflow is hidden
    pub clipped: bool,
    pub ellipsis: bool,
    /// isolated for bidi (`<bdi>`, `dir="auto"`, `unicode-bidi: isolate`)
    pub isolated: bool,
}

/// Where the names are in a list or table.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NameList {
    /// one element per patient (`#patients tr`, `.patient-card`)
    pub row: String,
    /// the name inside a row (`td.name`); the whole row when empty
    pub name: String,
    /// the MRN inside a row; the whole row when empty
    pub mrn: String,
}

impl NameList {
    pub fn new(row: &str, name: &str, mrn: &str) -> Self {
        Self {
            row: row.into(),
            name: name.into(),
            mrn: mrn.into(),
        }
    }
}

const READ_LIST: &str = r#"(cfg) => {
  const vis = e => !!(e.offsetWidth || e.offsetHeight || e.getClientRects().length);
  const txt = e => (e.innerText || e.textContent || '').trim();
  const ISO = /isolate|plaintext/;
  const BLOCK = /^(block|table-cell|list-item|flex|grid|flow-root|table-caption)$/;
  return Array.from(document.querySelectorAll(cfg.row)).filter(vis).map(row => {
    const n = cfg.name ? row.querySelector(cfg.name) : row;
    const m = cfg.mrn ? row.querySelector(cfg.mrn) : row;
    if (!n || !m) return null;
    const name = txt(n);
    // isolated: the name alone is wrapped by a bidi isolate (bdi, dir=auto, unicode-bidi) or
    // by a block of its own (its own paragraph); not when the isolating element also holds
    // the MRN or other text, as a table cell with both does
    let iso = false;
    const inner = n.querySelector('bdi, [dir=auto]');
    if (inner && txt(inner) === name) iso = true;
    for (let e = n; !iso && e && e !== row.parentElement && txt(e) === name; e = e.parentElement) {
      const s = getComputedStyle(e);
      if (e.tagName === 'BDI' || (e.getAttribute('dir') || '') === 'auto' || ISO.test(s.unicodeBidi)
          || BLOCK.test(s.display)) iso = true;
    }
    // clipped: the name, or a box around it, is wider than it shows and hides the rest
    let clipped = false, ellipsis = false, title = n.getAttribute('title') || n.getAttribute('aria-label') || '';
    for (let e = n; e && e !== row.parentElement; e = e.parentElement) {
      const s = getComputedStyle(e);
      if (s.overflowX !== 'visible' && e.clientWidth > 0 && e.scrollWidth > e.clientWidth + 1) {
        clipped = true; ellipsis = s.textOverflow === 'ellipsis';
        title = title || e.getAttribute('title') || e.getAttribute('aria-label') || '';
        break;
      }
    }
    return { mrn: txt(m), text: name, title, clipped, ellipsis, isolated: iso };
  }).filter(Boolean);
}"#;

/// Read a patient list from the page.
pub async fn read_list(tab: &Tab, list: &NameList) -> Result<Vec<NameShown>> {
    let cfg = json!({ "row": list.row, "name": list.name, "mrn": list.mrn });
    let v = tab.eval(&format!("({READ_LIST})({cfg})")).await?;
    Ok(serde_json::from_value(v)?)
}

/// Judge a list read with [`read_list`]: every test patient whose MRN is on a row.
pub fn analyze_display(rows: &[NameShown], patients: &[Patient], url: &str) -> SafetyReport {
    let mut r = SafetyReport::new("names");
    let mut seen = vec![false; patients.len()];
    for row in rows {
        let mrn = norm(&row.mrn);
        let Some(i) = patients
            .iter()
            .position(|p| contains_word(&mrn, &norm(&p.mrn)))
        else {
            continue;
        };
        seen[i] = true;
        let p = &patients[i];
        r.checked.push(format!("{} shown", p.label()));
        if let Some(x) = classify(p, &row.text) {
            r.add(
                x.id,
                x.severity,
                format!("name shown wrong: {}", x.what),
                "The name on screen must be the stored name, character for character.",
                format!(
                    "{}: shows \"{}\", stored \"{}\"",
                    p.mrn,
                    clip(&row.text, 90),
                    p.name
                ),
                url,
            );
        }
        if row.clipped {
            let (sev, what) = if !row.ellipsis {
                (Severity::Medium, "cut off with no ellipsis")
            } else if row.title.trim().is_empty() {
                (Severity::Low, "shortened with an ellipsis and no tooltip")
            } else {
                (Severity::Info, "")
            };
            if sev > Severity::Info {
                r.add(
                    "names.clipped",
                    sev,
                    format!("long name {what}"),
                    "A long name cut off on screen can look like another patient's name; show \
                     it whole, wrap it, or give the full name in a tooltip.",
                    format!("{}: \"{}\"", p.mrn, clip(&p.name, 90)),
                    url,
                );
            }
        }
        if has_rtl(&p.name) && !row.isolated {
            r.add(
                "names.bidi",
                Severity::Medium,
                "right-to-left name not isolated",
                "Without <bdi> or dir=\"auto\" the browser can draw the text next to a \
                 right-to-left name (an MRN, a date, a bed number) in the wrong order.",
                format!("{}: \"{}\"", p.mrn, p.name),
                url,
            );
        }
    }
    let missing: Vec<String> = patients
        .iter()
        .zip(&seen)
        .filter(|(_, s)| !**s)
        .map(|(p, _)| p.mrn.clone())
        .collect();
    if !missing.is_empty() {
        r.add(
            "names.not-shown",
            Severity::Low,
            "test patients not on the list",
            "Their MRN was not on any row (another page of results, or not loaded).",
            missing.join(", "),
            url,
        );
    }
    r
}

/// [`read_list`] then [`analyze_display`].
pub async fn check_display(
    tab: &Tab,
    patients: &[Patient],
    list: &NameList,
) -> Result<SafetyReport> {
    let rows = read_list(tab, list).await?;
    Ok(analyze_display(
        &rows,
        patients,
        &tab.url().await.unwrap_or_default(),
    ))
}

/// How to run a search.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SearchOptions {
    /// the search box
    pub field: String,
    /// a button to click after typing; `None` presses Enter unless `live` is set
    pub submit: Option<String>,
    /// results show as you type (no Enter, no button)
    pub live: bool,
    /// the results area
    pub results: String,
    /// how long results may take
    pub wait_ms: u64,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            field: String::new(),
            submit: None,
            live: false,
            results: String::new(),
            wait_ms: 3000,
        }
    }
}

/// The searches a user would try for a patient: (query, what it is, severity when it fails).
pub fn queries(p: &Patient) -> Vec<(String, &'static str, Severity)> {
    let family = p
        .name
        .split_once(',')
        .map(|(f, _)| f.trim().to_string())
        .unwrap_or_else(|| p.name.trim().to_string());
    let mut q = vec![
        (family.clone(), "family name", Severity::High),
        (p.name.clone(), "whole name as shown", Severity::High),
    ];
    let lower = family.to_lowercase();
    if lower != family {
        q.push((lower, "family name in lower case", Severity::Medium));
    }
    let folded = fold_accents(&family);
    if folded != family {
        q.push((folded, "family name without accents", Severity::Medium));
    }
    if family.contains('\u{2019}') {
        q.push((
            family.replace('\u{2019}', "'"),
            "family name with a plain apostrophe",
            Severity::Medium,
        ));
    }
    q
}

async fn results_have(tab: &Tab, results: &str, mrn: &str) -> Result<bool> {
    let text = tab
        .eval(&format!(
            "Array.from(document.querySelectorAll({})).map(e => e.innerText || '').join('\\n')",
            serde_json::to_string(results)?
        ))
        .await?;
    Ok(contains_word(
        &norm(text.as_str().unwrap_or("")),
        &norm(mrn),
    ))
}

async fn search(tab: &Tab, o: &SearchOptions, q: &str) -> Result<()> {
    tab.fill(&o.field, q).await?;
    match &o.submit {
        Some(b) => tab.click(b).await,
        None if o.live => Ok(()),
        None => tab.press_on(&o.field, "Enter").await,
    }
}

/// Search for each patient the ways users type names; see [`queries`].
pub async fn check_search(
    tab: &Tab,
    patients: &[Patient],
    o: &SearchOptions,
) -> Result<SafetyReport> {
    let mut r = SafetyReport::new("names");
    let url = tab.url().await.unwrap_or_default();
    let wait = std::time::Duration::from_millis(o.wait_ms);
    for p in patients {
        for (q, what, sev) in queries(p) {
            // clear the last results so they cannot pass this search
            search(tab, o, "zzqx no such patient").await?;
            let gone = std::time::Instant::now() + wait;
            while results_have(tab, &o.results, &p.mrn).await? && std::time::Instant::now() < gone {
                tokio::time::sleep(std::time::Duration::from_millis(40)).await;
            }
            search(tab, o, &q).await?;
            let until = std::time::Instant::now() + wait;
            let mut found = false;
            loop {
                if results_have(tab, &o.results, &p.mrn).await? {
                    found = true;
                    break;
                }
                if std::time::Instant::now() >= until {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(40)).await;
            }
            r.checked.push(format!("search \"{q}\" ({what})"));
            if !found {
                r.add(
                    "names.search",
                    sev,
                    format!("patient not found by {what}"),
                    "Staff search the way they type: in lower case, without accents, with a \
                     plain apostrophe. A patient who cannot be found gets a new record.",
                    format!(
                        "searched \"{q}\", {} ({}) not in the results",
                        p.name, p.mrn
                    ),
                    &url,
                );
            }
        }
    }
    Ok(r)
}

/// Is a list in collation order? `cmp[i]` compares names `i` and `i + 1` (negative: in
/// order), `ordinal[i]` the same by code points.
pub fn analyze_sorted(
    names: &[String],
    cmp: &[i32],
    ordinal: &[i32],
    descending: bool,
    locale: &str,
    url: &str,
) -> SafetyReport {
    let mut r = SafetyReport::new("names");
    r.checked
        .push(format!("{} names sorted for {locale}", names.len()));
    let bad = |c: i32| if descending { c < 0 } else { c > 0 };
    if let Some(i) = cmp.iter().position(|c| bad(*c)) {
        let code_points = ordinal
            .get(i)
            .is_some_and(|o| if descending { *o > 0 } else { *o < 0 });
        r.add(
            "names.sort",
            Severity::Medium,
            "names not in alphabetical order",
            format!(
                "Sorted for {locale}, \"{}\" comes {} \"{}\".{}",
                names[i + 1],
                if descending { "after" } else { "before" },
                names[i],
                if code_points {
                    " The list looks sorted by code point (binary or ordinal order): \
                     accented and lower-case names land after Z. Use a culture-aware sort \
                     (Intl.Collator, StringComparer.Create(culture), a SQL collation)."
                } else {
                    ""
                }
            ),
            format!("\"{}\" then \"{}\" (row {})", names[i], names[i + 1], i + 1),
            url,
        );
    }
    r
}

/// Is the list of names (`selector`, one element per name, in display order) sorted the way
/// `locale` sorts (`en-US`, `de-DE`, `sv-SE`)?
pub async fn check_sorted(
    tab: &Tab,
    selector: &str,
    locale: &str,
    descending: bool,
) -> Result<SafetyReport> {
    let v = tab
        .eval(&format!(
            "(() => {{ const names = Array.from(document.querySelectorAll({}))
                .map(e => (e.innerText || e.textContent || '').trim()).filter(Boolean);
              const c = new Intl.Collator({}, {{ sensitivity: 'base', numeric: true }});
              const ord = (a, b) => a < b ? -1 : a > b ? 1 : 0;
              const pairs = names.slice(1).map((b, i) => [c.compare(names[i], b), ord(names[i], b)]);
              return {{ names, cmp: pairs.map(p => p[0]), ord: pairs.map(p => p[1]) }}; }})()",
            serde_json::to_string(selector)?,
            serde_json::to_string(locale)?
        ))
        .await?;
    let names: Vec<String> = serde_json::from_value(v["names"].clone())?;
    let cmp: Vec<i32> = serde_json::from_value(v["cmp"].clone())?;
    let ord: Vec<i32> = serde_json::from_value(v["ord"].clone())?;
    Ok(analyze_sorted(
        &names,
        &cmp,
        &ord,
        descending,
        locale,
        &tab.url().await.unwrap_or_default(),
    ))
}

/// Each patient's name on a printout, found by the line with their MRN (or anywhere on that
/// page). Fonts without a Unicode map make some PDFs unreadable; [`crate::pdf::Pdf::warnings`]
/// says so.
#[cfg(feature = "pdf")]
pub fn check_print(pdf: &crate::pdf::Pdf, patients: &[Patient]) -> SafetyReport {
    let mut r = SafetyReport::new("names");
    let lines = pdf.lines();
    for p in patients {
        r.checked.push(format!("{} printed", p.label()));
        // cells can come out of a PDF glued together (`JosephineAWK-0010`)
        let squash =
            |s: &str| -> String { norm(s).chars().filter(|c| !c.is_whitespace()).collect() };
        let at = lines
            .iter()
            .position(|l| contains_word(&norm(&l.text()), &norm(&p.mrn)))
            .or_else(|| {
                // glued to its neighbour, or wrapped onto the next line (`AWK-` / `0010`)
                let want = squash(&p.mrn);
                (0..lines.len()).find(|&i| {
                    if squash(&lines[i].text()).contains(&want) {
                        return true;
                    }
                    // a cell continued on the next line starts at the same x
                    let next = lines.get(i + 1).filter(|n| n.page == lines[i].page);
                    lines[i].cells.iter().any(|c| {
                        let below = next
                            .and_then(|n| n.cells.iter().find(|d| (d.x - c.x).abs() < 2.0))
                            .map(|d| squash(&d.text))
                            .unwrap_or_default();
                        format!("{}{below}", squash(&c.text)).contains(&want)
                    })
                })
            });
        let Some(at) = at else {
            r.add(
                "names.print-missing",
                Severity::Medium,
                "patient not on the printout",
                "The MRN was not found in the PDF text.",
                p.label(),
                "",
            );
            continue;
        };
        let page = lines[at].page;
        let page_text: String = lines
            .iter()
            .filter(|l| l.page == page)
            .map(|l| l.text())
            .collect::<Vec<_>>()
            .join("\n");
        if printed(&page_text, p) {
            continue;
        }
        if has_rtl(&p.name) && has_rtl(&lines[at].text()) {
            // PDFs keep right-to-left text in drawing order and often as presentation forms
            // (Arabic letters joined), so only that it printed as such is checked
            r.checked.push(format!(
                "{}: right-to-left text printed (letters not compared)",
                p.mrn
            ));
            continue;
        }
        // judge the MRN line without the MRN
        let line = lines[at].text().replace(&p.mrn, " ");
        let cells: Vec<&str> = line
            .split("  ")
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .collect();
        let best = cells
            .iter()
            .filter_map(|c| classify(p, c).map(|i| (i, *c)))
            .min_by_key(|(i, _)| match i.id {
                "names.different" => 9,
                _ => 0,
            });
        let (id, sev, what, shown) = match best {
            Some((i, c)) => (i.id, i.severity, i.what, c.to_string()),
            None => (
                "names.different",
                Severity::High,
                "name not found".to_string(),
                lines[at].text(),
            ),
        };
        r.add(
            id,
            sev,
            format!("name printed wrong: {what}"),
            "The printed name must be the stored name, character for character.",
            format!(
                "page {page}: \"{}\" next to {}, stored \"{}\"",
                clip(&shown, 90),
                p.mrn,
                p.name
            ),
            "",
        );
    }
    r
}

/// Is the patient's name on this page? Also when a long name wraps (at a hyphen, say) and,
/// for right-to-left names, when each word was written in visual order.
#[cfg(feature = "pdf")]
fn printed(page: &str, p: &Patient) -> bool {
    if super::has_name(page, p) {
        return true;
    }
    let squash = |s: &str| -> String { norm(s).chars().filter(|c| !c.is_whitespace()).collect() };
    let hay = squash(page);
    p.name_forms().iter().any(|f| {
        if hay.contains(&squash(f)) {
            return true;
        }
        has_rtl(f)
            && norm(f)
                .split(|c: char| c.is_whitespace() || c == ',')
                .filter(|w| !w.is_empty())
                .all(|w| hay.contains(w) || hay.contains(&w.chars().rev().collect::<String>()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(p: &Patient, shown: &str) -> Option<&'static str> {
        classify(p, shown).map(|i| i.id)
    }

    #[test]
    fn mangled_names() {
        let ob = Patient::new("O'Brien, Siobhan", "AWK-0001");
        assert_eq!(id(&ob, "O'Brien, Siobhan"), None);
        assert_eq!(id(&ob, "Siobhan O\u{2019}Brien"), None);
        assert_eq!(id(&ob, "O'BRIEN, SIOBHAN"), None);
        assert_eq!(id(&ob, "O&#39;Brien, Siobhan"), Some("names.escaped"));
        assert_eq!(id(&ob, "O\\'Brien, Siobhan"), Some("names.escaped"));
        assert_eq!(id(&ob, "OBrien, Siobhan"), Some("names.punctuation-lost"));
        assert_eq!(id(&ob, "O'Brien, Siob"), Some("names.truncated"));
        assert_eq!(id(&ob, "Example, Alice"), Some("names.different"));
        let jn = Patient::new("Núñez, José", "AWK-0005");
        assert_eq!(id(&jn, "NÃºÃ±ez, JosÃ©"), Some("names.encoding"));
        assert_eq!(id(&jn, "N?\u{f1}ez, Jos?"), Some("names.encoding"));
        assert_eq!(id(&jn, "N??ez, Jos?"), Some("names.encoding"));
        assert_eq!(id(&jn, "Nunez, Jose"), Some("names.accents-lost"));
        let mc = Patient::new("McDonald, Mary-Kate", "AWK-0014");
        assert_eq!(id(&mc, "Mcdonald, Mary-kate"), Some("names.case-changed"));
        assert_eq!(id(&mc, "McDonald, Mary-K\u{2026}"), Some("names.truncated"));
        let ar = Patient::new("العلي, محمد", "AWK-0011");
        assert_eq!(id(&ar, "??????, ????"), Some("names.encoding"));
    }

    #[test]
    fn display_rows() {
        let ps = awkward_patients();
        let rows = vec![
            NameShown {
                mrn: "AWK-0001".into(),
                text: "O&#39;Brien, Siobhan".into(),
                isolated: true,
                ..NameShown::default()
            },
            NameShown {
                mrn: "AWK-0012".into(),
                text: "כהן, שרה".into(),
                isolated: false,
                ..NameShown::default()
            },
            NameShown {
                mrn: "AWK-0010".into(),
                text: ps[9].name.clone(),
                clipped: true,
                ..NameShown::default()
            },
        ];
        let r = analyze_display(&rows, &ps[..12], "");
        let ids: Vec<&str> = r.findings.iter().map(|f| f.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "names.escaped",
                "names.bidi",
                "names.clipped",
                "names.not-shown"
            ]
        );
    }

    #[test]
    fn search_variants() {
        let q = queries(&Patient::new("D\u{2019}Ávila, Ana", "X"));
        let what: Vec<&str> = q.iter().map(|x| x.1).collect();
        assert!(what.contains(&"family name without accents"));
        assert!(what.contains(&"family name with a plain apostrophe"));
        assert_eq!(
            fold_accents("Wiśniewski Łukasz Nguyễn"),
            "Wisniewski Lukasz Nguyen"
        );
    }

    #[test]
    fn code_point_order() {
        let names: Vec<String> = ["Young", "Zimmer", "Ávila"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let r = analyze_sorted(&names, &[-1, 1], &[-1, -1], false, "en-US", "");
        assert!(r.findings[0].detail.contains("code point"));
    }
}
