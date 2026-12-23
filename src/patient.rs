//! Patient-safety checks for screens and printouts that show one patient at a time. A downtime
//! viewer is read when everything else is down, often printed, and acted on at the bedside, so
//! the mistakes that matter most are the quiet ones: another patient's data under this
//! patient's name, a printed page with no name on it, a dose time an hour out on the night the
//! clocks change, a name that comes out as `O&#39;Brien` or cannot be found at all.
//!
//! - [`switch`]: switch between patients quickly and check that the banner, the data and the
//!   printout always belong to the same patient, including the moments in between (Blazor's
//!   live updates can leave one patient's rows under another's name).
//! - [`print`] (feature `pdf`): print in print mode, then check every page for the patient's
//!   name, medical record number and print time, and that no table row is cut across pages.
//! - [`times`]: daylight-saving changeovers (the hour that repeats, the hour that is skipped),
//!   midnight, leap days and the end of the year, with the fake clock ([`crate::clock`]).
//! - [`names`]: awkward names (O'Brien, Smith-Jones, accents, very long, right-to-left) through
//!   search, sorting, display and print.
//!
//! The patients are test patients: a name, a medical record number (MRN) and, best of all, a
//! few `markers`, values only that patient has in the test data (a drug, an allergy, a ward).
//! Data rows rarely repeat the patient's name, so markers are how a check knows whose rows
//! are on the screen. Use synthetic patients only; findings quote names and MRNs.

pub mod names;
#[cfg(feature = "pdf")]
pub mod print;
pub mod switch;
pub mod times;

use serde::{Deserialize, Serialize};

use crate::security::{Finding, Severity};

/// A test patient.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Patient {
    /// The name as the application shows it (`O'Brien, Siobhan`).
    pub name: String,
    /// Medical record number.
    pub mrn: String,
    /// Other ways the application writes the name (`Siobhan O'Brien`, `O'BRIEN, SIOBHAN`).
    /// `Family, Given` is also tried as `Given Family` without listing it here.
    pub also: Vec<String>,
    /// Values only this patient has in the test data (a drug, an allergy, a bed). They tell
    /// whose data rows are on screen when the rows do not repeat the name.
    pub markers: Vec<String>,
}

impl Patient {
    pub fn new(name: impl Into<String>, mrn: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            mrn: mrn.into(),
            ..Self::default()
        }
    }

    /// Values only this patient has in the test data.
    pub fn markers(mut self, markers: &[&str]) -> Self {
        self.markers = markers.iter().map(|m| m.to_string()).collect();
        self
    }

    /// Another way the application writes the name.
    pub fn also(mut self, name: &str) -> Self {
        self.also.push(name.to_string());
        self
    }

    /// The name, its `Given Family` form and the `also` names.
    pub fn name_forms(&self) -> Vec<String> {
        let mut out = vec![self.name.clone()];
        if let Some((family, given)) = self.name.split_once(',') {
            let (family, given) = (family.trim(), given.trim());
            if !family.is_empty() && !given.is_empty() {
                out.push(format!("{given} {family}"));
            }
        }
        out.extend(self.also.iter().cloned());
        out.retain(|s| !s.trim().is_empty());
        out.dedup();
        out
    }

    /// `Name (MRN)`, for messages.
    pub fn label(&self) -> String {
        format!("{} ({})", self.name, self.mrn)
    }
}

/// How a text named a patient.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum By {
    Mrn,
    Name,
    Marker,
}

/// One patient named in a text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mention {
    /// index into the patient list
    pub patient: usize,
    pub by: By,
    /// what matched
    pub what: String,
}

/// Lower case, whitespace collapsed, curly quotes and dashes made plain, so `O’Brien` and
/// `O'Brien` match. Used for every comparison in these checks.
pub fn norm(s: &str) -> String {
    let mapped: String = s
        .chars()
        .map(|c| match c {
            '\u{2018}' | '\u{2019}' | '\u{02BC}' | '\u{2032}' | '`' | '\u{00B4}' => '\'',
            '\u{2010}' | '\u{2011}' | '\u{2012}' | '\u{2013}' | '\u{2014}' | '\u{2212}' => '-',
            '\u{00A0}' | '\u{202F}' | '\u{2007}' => ' ',
            // bidi marks the page may add around names
            '\u{200E}' | '\u{200F}' | '\u{2066}' | '\u{2067}' | '\u{2068}' | '\u{2069}' => ' ',
            c => c,
        })
        .collect();
    mapped
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// `needle` in `hay` with no letter or digit right before or after it (both already
/// normalized with [`norm`]).
pub fn contains_word(hay: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let mut from = 0;
    while let Some(i) = hay[from..].find(needle) {
        let at = from + i;
        let end = at + needle.len();
        let before = hay[..at].chars().next_back();
        let after = hay[end..].chars().next();
        let edge = |c: Option<char>| c.is_none_or(|c| !c.is_alphanumeric());
        if edge(before) && edge(after) {
            return true;
        }
        from = at + hay[at..].chars().next().map_or(1, |c| c.len_utf8());
    }
    false
}

/// The patients `text` names, by MRN, name or marker; at most one mention per patient (the
/// strongest: MRN, then name, then marker).
pub fn mentions(text: &str, patients: &[Patient]) -> Vec<Mention> {
    let hay = norm(text);
    let mut out = Vec::new();
    for (i, p) in patients.iter().enumerate() {
        let found = if contains_word(&hay, &norm(&p.mrn)) {
            Some((By::Mrn, p.mrn.clone()))
        } else if let Some(n) = p
            .name_forms()
            .into_iter()
            .find(|n| contains_word(&hay, &norm(n)))
        {
            Some((By::Name, n))
        } else {
            p.markers
                .iter()
                .find(|m| contains_word(&hay, &norm(m)))
                .map(|m| (By::Marker, m.clone()))
        };
        if let Some((by, what)) = found {
            out.push(Mention {
                patient: i,
                by,
                what,
            });
        }
    }
    out
}

/// Does `text` carry this patient's name (any form)?
pub fn has_name(text: &str, p: &Patient) -> bool {
    let hay = norm(text);
    p.name_forms().iter().any(|n| contains_word(&hay, &norm(n)))
}

/// Does `text` carry this patient's MRN as a whole word?
pub fn has_mrn(text: &str, p: &Patient) -> bool {
    contains_word(&norm(text), &norm(&p.mrn))
}

/// The findings of one patient-safety check.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SafetyReport {
    /// `switch`, `print`, `times`, `names`
    pub check: String,
    pub findings: Vec<Finding>,
    /// What was checked, one line each, so a clean report still says what it covered.
    pub checked: Vec<String>,
}

impl SafetyReport {
    pub fn new(check: &str) -> Self {
        Self {
            check: check.into(),
            ..Self::default()
        }
    }

    pub fn ok(&self) -> bool {
        self.findings.is_empty()
    }

    pub fn max_severity(&self) -> Option<Severity> {
        self.findings.iter().map(|f| f.severity).max()
    }

    /// Findings at or above a severity.
    pub fn at_least(&self, s: Severity) -> Vec<&Finding> {
        self.findings.iter().filter(|f| f.severity >= s).collect()
    }

    /// Findings with this id (`switch.wrong-patient`...).
    pub fn with_id(&self, id: &str) -> Vec<&Finding> {
        self.findings.iter().filter(|f| f.id == id).collect()
    }

    pub fn merge(&mut self, other: SafetyReport) {
        self.findings.extend(other.findings);
        self.checked.extend(other.checked);
    }

    /// A few lines for a test failure message.
    pub fn summary(&self, max: usize) -> String {
        if self.findings.is_empty() {
            return format!(
                "{}: no problems ({} checked)",
                self.check,
                self.checked.len()
            );
        }
        let mut s = format!(
            "{}: {} problem(s) in {} check(s)\n",
            self.check,
            self.findings.len(),
            self.checked.len()
        );
        for f in self.findings.iter().take(max) {
            s.push_str(&format!(
                "  [{}] {} {}: {}\n",
                f.severity.label(),
                f.id,
                f.title,
                f.evidence
            ));
        }
        if self.findings.len() > max {
            s.push_str(&format!("  ... {} more\n", self.findings.len() - max));
        }
        s
    }

    pub(crate) fn add(
        &mut self,
        id: &str,
        severity: Severity,
        title: impl Into<String>,
        detail: impl Into<String>,
        evidence: impl Into<String>,
        url: &str,
    ) {
        self.findings.push(Finding {
            id: id.into(),
            severity,
            title: title.into(),
            detail: detail.into(),
            evidence: evidence.into(),
            url: url.into(),
        });
    }
}

/// Shorten a text for evidence, on a character boundary.
pub(crate) fn clip(s: &str, max: usize) -> String {
    let t = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if t.chars().count() <= max {
        t
    } else {
        format!("{}...", t.chars().take(max).collect::<String>())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mentions_by_mrn_name_and_marker() {
        let ps = vec![
            Patient::new("O'Brien, Siobhan", "MRN-1001").markers(&["Warfarin"]),
            Patient::new("Smith-Jones, Ava", "MRN-1002").markers(&["Penicillin allergy"]),
        ];
        let m = mentions("Patient: Siobhan O\u{2019}Brien  Warfarin 5 mg", &ps);
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].by, By::Name);
        let m = mentions("MRN-1002 | PENICILLIN   ALLERGY", &ps);
        assert_eq!(m[0].by, By::Mrn);
        assert_eq!(mentions("Penicillin allergy noted", &ps)[0].by, By::Marker);
        // whole words only
        assert!(mentions("MRN-10021", &ps).is_empty());
        assert!(mentions("Warfarinx", &ps).is_empty());
    }

    #[test]
    fn word_edges_handle_unicode() {
        assert!(contains_word("née núñez, josé", "núñez, josé"));
        assert!(!contains_word("ánúñez", "núñez"));
        assert!(contains_word("x mrn-1 y", "mrn-1"));
    }
}
