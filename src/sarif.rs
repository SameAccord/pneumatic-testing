//! Findings as SARIF 2.1.0, for GitHub code scanning (`github/codeql-action/upload-sarif`),
//! DefectDojo ("SARIF" import), Azure DevOps' SARIF viewer and anything else that reads it.
//! Written next to the JUnit and HTML reports.
//!
//! Each finding becomes a `result` whose rule is `<check>/<finding id>` (for example
//! `security/missing-csp` or `idor/idor-swap`). Severity maps to SARIF `level` and to GitHub's
//! `security-severity` score: high 8.0 (`error`), medium 5.5 (`warning`), low 3.0 and info
//! 0.0 (`note`). A stable fingerprint (`pneumaticFinding/v1`, also given as GitHub's
//! `primaryLocationLineHash`) lets the tools match a finding from one run to the next.
//!
//! **Where a result points.** These findings are about a running page, not a line of code. By
//! default the result's location is the page or API URL (already masked like every report
//! here), which DefectDojo and SARIF viewers show as is. GitHub code scanning can only show
//! results located in a file of the repository, and `upload-sarif` rejects an `https:` location
//! (its source root is a `file:` path, and GitHub refuses absolute URIs of another scheme). For
//! GitHub, give a repository file with [`Sarif::set_file_location`] (the app's startup or
//! route file, say) or per finding with [`Sarif::add_at`] (`pneumatic_test` uses the test's source
//! file): the location becomes that file and line, and the page URL moves to the message, a
//! `logicalLocations` entry and `properties.url`. Both forms carry the URL in
//! `logicalLocations` and `properties`.
//!
//! ```no_run
//! # fn demo(report: &pneumatic::SecurityReport) -> anyhow::Result<()> {
//! use pneumatic::sarif::{FileLocation, Sarif};
//! let mut s = Sarif::new();
//! s.add_report("security", report);
//! // for GitHub code scanning: findings point at a file of the repository
//! s.set_file_location(Some(FileLocation::parse("src/Program.cs")?));
//! s.set_category("pneumatic");
//! s.write("test-results/security.sarif")?;
//! # Ok(()) }
//! ```

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Result, bail};
use serde_json::{Value, json};
use sha1::{Digest, Sha1};

use crate::security::{Finding, SecurityReport, Severity, mask_finding};

pub const SCHEMA: &str = "https://json.schemastore.org/sarif-2.1.0.json";

/// Where the tool is documented (`tool.driver.informationUri`).
pub const INFORMATION_URI: &str = "https://github.com/SameAccord/pneumatic-testing";

/// GitHub code scanning rejects a run with more results than this; past it the lowest
/// severities are left out (and a note says how many).
pub const MAX_RESULTS: usize = 25_000;

/// SARIF `level` for a severity.
pub fn level(s: Severity) -> &'static str {
    match s {
        Severity::High => "error",
        Severity::Medium => "warning",
        Severity::Low | Severity::Info => "note",
    }
}

/// GitHub's `security-severity` (a CVSS-like score as a string) for a severity. GitHub reads
/// over 9.0 as critical, 7.0-8.9 high, 4.0-6.9 medium, 0.1-3.9 low, and 0.0 as none.
pub fn score(s: Severity) -> &'static str {
    match s {
        Severity::High => "8.0",
        Severity::Medium => "5.5",
        Severity::Low => "3.0",
        Severity::Info => "0.0",
    }
}

/// A file of the repository (and a line) that results point at instead of the page URL, so
/// GitHub code scanning can show them. A relative path is relative to the repository root
/// (written with `uriBaseId` `%SRCROOT%`); an absolute path becomes a `file:` URI, which
/// `upload-sarif` makes relative to the checkout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileLocation {
    /// forward slashes, no leading `./`
    pub path: String,
    /// 1-based
    pub line: u32,
}

impl FileLocation {
    pub fn new(path: &str, line: u32) -> Self {
        let mut p = path.trim().replace('\\', "/");
        while let Some(rest) = p.strip_prefix("./") {
            p = rest.to_string();
        }
        Self {
            path: p,
            line: line.max(1),
        }
    }

    /// `path` or `path:line` (`src/Program.cs:12`). A Windows drive (`C:/app/x.cs`) is not
    /// taken for a line.
    pub fn parse(s: &str) -> Result<Self> {
        let s = s.trim();
        let (path, line) = match s.rsplit_once(':') {
            Some((p, l))
                if !p.is_empty() && !l.is_empty() && l.bytes().all(|b| b.is_ascii_digit()) =>
            {
                (p, l.parse::<u32>().unwrap_or(1))
            }
            _ => (s, 1),
        };
        let loc = Self::new(path, line);
        if loc.path.is_empty() || loc.path.ends_with('/') {
            bail!("a SARIF file location needs a file path, not {s:?}");
        }
        Ok(loc)
    }

    fn is_absolute(&self) -> bool {
        let b = self.path.as_bytes();
        self.path.starts_with('/')
            || (b.len() > 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'/')
    }

    /// `artifactLocation` for this file.
    fn artifact(&self) -> Value {
        let enc = encode_path(&self.path);
        if self.is_absolute() {
            let uri = if enc.starts_with('/') {
                format!("file://{enc}")
            } else {
                format!("file:///{enc}")
            };
            json!({ "uri": uri })
        } else {
            json!({ "uri": enc, "uriBaseId": "%SRCROOT%" })
        }
    }
}

/// Percent-encode what may not stand in a URI path as is.
fn encode_path(p: &str) -> String {
    let mut out = String::with_capacity(p.len());
    for c in p.chars() {
        match c {
            'A'..='Z'
            | 'a'..='z'
            | '0'..='9'
            | '-'
            | '.'
            | '_'
            | '~'
            | '/'
            | ':'
            | '@'
            | '!'
            | '$'
            | '&'
            | '\''
            | '('
            | ')'
            | '*'
            | '+'
            | ','
            | ';'
            | '=' => out.push(c),
            _ => {
                let mut buf = [0u8; 4];
                for b in c.encode_utf8(&mut buf).bytes() {
                    out.push_str(&format!("%{b:02X}"));
                }
            }
        }
    }
    out
}

#[derive(Debug, Clone)]
struct Entry {
    check: String,
    finding: Finding,
    location: Option<FileLocation>,
}

/// Findings collected from any number of checks, written as one SARIF run.
#[derive(Debug, Clone, Default)]
pub struct Sarif {
    results: Vec<Entry>,
    notes: Vec<String>,
    file_location: Option<FileLocation>,
    category: Option<String>,
}

impl Sarif {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add one finding from `check` (`security`, `idor`, `csrf`...). Masked again on the way
    /// in, so a finding built by hand can't put a full personal-data value into the file.
    pub fn add(&mut self, check: &str, f: &Finding) {
        self.add_at(check, f, None);
    }

    /// Like [`Sarif::add`], with a repository file for this finding's location (wins over
    /// [`Sarif::set_file_location`]).
    pub fn add_at(&mut self, check: &str, f: &Finding, location: Option<FileLocation>) {
        let mut f = f.clone();
        mask_finding(&mut f);
        self.results.push(Entry {
            check: check.to_string(),
            finding: f,
            location,
        });
    }

    /// Add every finding of a report, and its note (what the checks cover) once.
    pub fn add_report(&mut self, check: &str, r: &SecurityReport) {
        for f in &r.findings {
            let mut f = f.clone();
            if f.url.is_empty() {
                f.url = r.url.clone();
            }
            self.add(check, &f);
        }
        if !r.note.is_empty() && !self.notes.contains(&r.note) {
            self.notes.push(r.note.clone());
        }
    }

    /// Point results that have no file of their own at this repository file instead of the
    /// page URL (needed for GitHub code scanning). `None` goes back to URLs.
    pub fn set_file_location(&mut self, loc: Option<FileLocation>) {
        self.file_location = loc;
    }

    /// The run's `automationDetails.id` category (`pneumatic/staging`), so GitHub keeps the
    /// analyses of one commit apart. `upload-sarif`'s `category` input does the same.
    pub fn set_category(&mut self, category: &str) {
        let c = category.trim().trim_end_matches('/');
        self.category = (!c.is_empty()).then(|| c.to_string());
    }

    pub fn len(&self) -> usize {
        self.results.len()
    }

    pub fn is_empty(&self) -> bool {
        self.results.is_empty()
    }

    /// The SARIF document.
    pub fn to_value(&self) -> Value {
        // GitHub refuses a run with more than MAX_RESULTS results: keep the most severe
        let mut kept: Vec<&Entry> = self.results.iter().collect();
        let mut notes = self.notes.clone();
        if kept.len() > MAX_RESULTS {
            kept.sort_by_key(|e| std::cmp::Reverse(e.finding.severity));
            notes.push(format!(
                "{} lower-severity finding(s) left out: GitHub code scanning accepts at most {MAX_RESULTS} results per run",
                kept.len() - MAX_RESULTS
            ));
            kept.truncate(MAX_RESULTS);
        }
        // one rule per check/id, described by its first finding
        let mut rules: BTreeMap<String, &Entry> = BTreeMap::new();
        for e in &kept {
            rules.entry(rule_id(&e.check, &e.finding.id)).or_insert(e);
        }
        let index: BTreeMap<&str, usize> = rules
            .keys()
            .enumerate()
            .map(|(i, k)| (k.as_str(), i))
            .collect();
        let rules_json: Vec<Value> = rules
            .iter()
            .map(|(id, e)| {
                let f = &e.finding;
                // the highest severity any result of this rule has
                let sev = kept
                    .iter()
                    .filter(|x| rule_id(&x.check, &x.finding.id) == *id)
                    .map(|x| x.finding.severity)
                    .max()
                    .unwrap_or(f.severity);
                let title = or(&f.title, id);
                let detail = or(&f.detail, &title);
                let mut tags = vec!["security".to_string()];
                if !e.check.is_empty() && e.check != "security" {
                    tags.push(e.check.clone());
                }
                json!({
                    "id": id,
                    "name": id.replace(['/', '-'], "_"),
                    "shortDescription": { "text": short(&title) },
                    "fullDescription": { "text": detail },
                    "help": {
                        "text": detail,
                        "markdown": help_markdown(&e.check, &title, &detail),
                    },
                    "defaultConfiguration": { "level": level(sev) },
                    "properties": {
                        "security-severity": score(sev),
                        "tags": tags,
                    },
                })
            })
            .collect();
        let results: Vec<Value> = kept
            .iter()
            .map(|e| {
                let f = &e.finding;
                let id = rule_id(&e.check, &f.id);
                let url = if f.url.is_empty() {
                    "about:unknown".to_string()
                } else {
                    f.url.clone()
                };
                let mut text = or(&f.title, &id);
                if !f.evidence.is_empty() {
                    text.push('\n');
                    text.push_str(&f.evidence);
                }
                let fp = fingerprint(&id, &url, &f.title);
                let physical = match e.location.as_ref().or(self.file_location.as_ref()) {
                    Some(loc) => {
                        if !f.url.is_empty() {
                            text.push_str("\nPage: ");
                            text.push_str(&f.url);
                        }
                        json!({
                            "artifactLocation": loc.artifact(),
                            "region": { "startLine": loc.line },
                        })
                    }
                    None => json!({ "artifactLocation": { "uri": url } }),
                };
                let mut location = json!({ "physicalLocation": physical });
                if !f.url.is_empty() {
                    location["logicalLocations"] = json!([{
                        "fullyQualifiedName": f.url,
                        "kind": "resource",
                    }]);
                }
                json!({
                    "ruleId": id,
                    "ruleIndex": index[id.as_str()],
                    "level": level(f.severity),
                    "message": { "text": text },
                    "locations": [location],
                    "partialFingerprints": {
                        "pneumaticFinding/v1": fp,
                        // GitHub matches alerts on this one only; ours stays the same when
                        // the file location changes, and differs between pages
                        "primaryLocationLineHash": format!("{}:1", &fp[..16]),
                    },
                    "properties": {
                        "severity": f.severity,
                        "security-severity": score(f.severity),
                        "check": e.check,
                        "url": f.url,
                    },
                })
            })
            .collect();
        let mut run = json!({
            "tool": { "driver": {
                "name": "pneumatic",
                "version": env!("CARGO_PKG_VERSION"),
                "semanticVersion": env!("CARGO_PKG_VERSION"),
                "informationUri": INFORMATION_URI,
                "rules": rules_json,
            }},
            "results": results,
            "properties": { "notes": notes },
        });
        if let Some(c) = &self.category {
            // "category/run-id": everything before the last slash is the category
            run["automationDetails"] = json!({ "id": format!("{c}/") });
        }
        json!({
            "$schema": SCHEMA,
            "version": "2.1.0",
            "runs": [run],
        })
    }

    pub fn to_string_pretty(&self) -> String {
        serde_json::to_string_pretty(&self.to_value()).unwrap_or_default()
    }

    /// Write the SARIF file, creating its folder.
    pub fn write(&self, path: impl AsRef<Path>) -> Result<()> {
        let path = path.as_ref();
        if let Some(d) = path.parent()
            && !d.as_os_str().is_empty()
        {
            std::fs::create_dir_all(d)?;
        }
        std::fs::write(path, self.to_string_pretty())?;
        Ok(())
    }
}

impl SecurityReport {
    /// This report alone as SARIF; `check` names it in the rule ids (see [`crate::sarif`]).
    pub fn to_sarif(&self, check: &str) -> Value {
        let mut s = Sarif::new();
        s.add_report(check, self);
        s.to_value()
    }
}

fn rule_id(check: &str, id: &str) -> String {
    if check.is_empty() {
        id.to_string()
    } else {
        format!("{check}/{id}")
    }
}

/// `s`, or `fallback` when it is blank: GitHub refuses empty strings in required properties.
fn or(s: &str, fallback: &str) -> String {
    if s.trim().is_empty() {
        fallback.to_string()
    } else {
        s.to_string()
    }
}

fn help_markdown(check: &str, title: &str, detail: &str) -> String {
    let check = if check.is_empty() { "security" } else { check };
    format!(
        "**{title}**\n\n{detail}\n\nFound by pneumatic's `{check}` check on a running page, \
         not in the source code. The page or API URL is the result's location, or, when the \
         run points results at a repository file (the test that found it, or a file such as \
         the app's startup file), it is in the message."
    )
}

/// The title without what varies between instances (a URL, a count in backticks) is still
/// too specific for a rule; keep it short.
fn short(title: &str) -> String {
    let t: String = title.chars().take(120).collect();
    if t.len() < title.len() {
        format!("{t}...")
    } else {
        t
    }
}

fn fingerprint(rule: &str, uri: &str, title: &str) -> String {
    let mut h = Sha1::new();
    h.update(rule.as_bytes());
    h.update([0]);
    // the path without the query: query values change between runs (ids, timestamps)
    h.update(uri.split(['?', '#']).next().unwrap_or(uri).as_bytes());
    h.update([0]);
    h.update(title.as_bytes());
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(id: &str, sev: Severity, url: &str) -> Finding {
        Finding {
            id: id.into(),
            severity: sev,
            title: format!("{id} title"),
            detail: format!("{id} detail"),
            evidence: "SSN 123-45-6789 seen".into(),
            url: url.into(),
        }
    }

    fn report() -> SecurityReport {
        SecurityReport {
            url: "https://app.example.test/records".into(),
            findings: vec![
                f("missing-csp", Severity::Medium, ""),
                f(
                    "idor-swap",
                    Severity::High,
                    "https://app.example.test/api/record?id=REC-0043",
                ),
                f(
                    "missing-csp",
                    Severity::Low,
                    "https://app.example.test/other",
                ),
            ],
            note: "Passive checks".into(),
        }
    }

    #[test]
    fn findings_become_rules_and_results() {
        let mut s = Sarif::new();
        s.add_report("security", &report());
        let v = s.to_value();
        assert_eq!(v["version"], "2.1.0");
        let run = &v["runs"][0];
        assert_eq!(run["tool"]["driver"]["name"], "pneumatic");
        assert!(run.get("automationDetails").is_none());
        let rules = run["tool"]["driver"]["rules"].as_array().unwrap();
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[1]["id"], "security/missing-csp");
        assert_eq!(rules[1]["properties"]["security-severity"], "5.5");
        assert_eq!(rules[1]["properties"]["tags"], json!(["security"]));
        assert!(
            rules[1]["help"]["markdown"]
                .as_str()
                .unwrap()
                .contains("missing-csp detail")
        );
        let results = run["results"].as_array().unwrap();
        assert_eq!(results.len(), 3);
        assert_eq!(results[0]["level"], "warning");
        assert_eq!(results[0]["ruleIndex"], 1);
        // by default the location is the page: an empty url falls back to the report's
        let loc = &results[0]["locations"][0];
        assert_eq!(
            loc["physicalLocation"]["artifactLocation"]["uri"],
            "https://app.example.test/records"
        );
        assert!(loc["physicalLocation"].get("region").is_none());
        assert_eq!(
            loc["logicalLocations"][0]["fullyQualifiedName"],
            "https://app.example.test/records"
        );
        assert_eq!(
            results[0]["properties"]["url"],
            "https://app.example.test/records"
        );
        assert_eq!(results[1]["level"], "error");
        assert_eq!(results[2]["level"], "note");
        let fp = results[0]["partialFingerprints"]["pneumaticFinding/v1"]
            .as_str()
            .unwrap();
        assert_eq!(
            results[0]["partialFingerprints"]["primaryLocationLineHash"],
            format!("{}:1", &fp[..16])
        );
        let text = serde_json::to_string(&v).unwrap();
        assert!(!text.contains("123-45-6789"), "evidence is masked");
        assert_eq!(run["properties"]["notes"][0], "Passive checks");
    }

    #[test]
    fn file_location_points_results_at_a_repository_file() {
        let mut plain = Sarif::new();
        plain.add_report("security", &report());
        let mut s = plain.clone();
        s.set_file_location(Some(FileLocation::parse("./src\\Program.cs:12").unwrap()));
        s.set_category("pneumatic-fixture/");
        let v = s.to_value();
        let run = &v["runs"][0];
        assert_eq!(run["automationDetails"]["id"], "pneumatic-fixture/");
        let r = &run["results"][1];
        let loc = &r["locations"][0];
        assert_eq!(
            loc["physicalLocation"]["artifactLocation"],
            json!({ "uri": "src/Program.cs", "uriBaseId": "%SRCROOT%" })
        );
        assert_eq!(loc["physicalLocation"]["region"]["startLine"], 12);
        // the page moves to the message, the logical location and the properties
        let msg = r["message"]["text"].as_str().unwrap();
        assert!(
            msg.contains("Page: https://app.example.test/api/record?id="),
            "{msg}"
        );
        assert!(
            loc["logicalLocations"][0]["fullyQualifiedName"]
                .as_str()
                .unwrap()
                .starts_with("https://app.example.test/api/record")
        );
        assert!(!serde_json::to_string(&v).unwrap().contains("123-45-6789"));
        // the fingerprint follows the finding, not the file it is shown on
        assert_eq!(
            r["partialFingerprints"],
            plain.to_value()["runs"][0]["results"][1]["partialFingerprints"]
        );
    }

    #[test]
    fn a_finding_can_have_its_own_file() {
        let mut s = Sarif::new();
        s.set_file_location(Some(FileLocation::new("src/App.cs", 1)));
        s.add_at(
            "idor",
            &f("idor-swap", Severity::High, "https://a.test/r"),
            Some(FileLocation::new("tests/records.rs", 40)),
        );
        s.add(
            "csrf",
            &f("csrf-missing", Severity::Medium, "https://a.test/f"),
        );
        let v = s.to_value();
        let results = &v["runs"][0]["results"];
        let at = |i: usize| &results[i]["locations"][0]["physicalLocation"];
        assert_eq!(at(0)["artifactLocation"]["uri"], "tests/records.rs");
        assert_eq!(at(0)["region"]["startLine"], 40);
        assert_eq!(at(1)["artifactLocation"]["uri"], "src/App.cs");
        assert_eq!(results[0]["properties"]["check"], "idor");
        let rules = &v["runs"][0]["tool"]["driver"]["rules"];
        assert_eq!(rules[1]["properties"]["tags"], json!(["security", "idor"]));
    }

    #[test]
    fn parses_file_locations() {
        let l = FileLocation::parse("src/Program.cs:12").unwrap();
        assert_eq!((l.path.as_str(), l.line), ("src/Program.cs", 12));
        let l = FileLocation::parse("Program.cs").unwrap();
        assert_eq!((l.path.as_str(), l.line), ("Program.cs", 1));
        let l = FileLocation::parse(r"C:\app\Program.cs").unwrap();
        assert_eq!((l.path.as_str(), l.line), ("C:/app/Program.cs", 1));
        assert_eq!(l.artifact(), json!({ "uri": "file:///C:/app/Program.cs" }));
        let l = FileLocation::parse("C:/app/Program.cs:0").unwrap();
        assert_eq!(l.line, 1);
        let l = FileLocation::parse("/srv/my app/Program.cs").unwrap();
        assert_eq!(
            l.artifact(),
            json!({ "uri": "file:///srv/my%20app/Program.cs" })
        );
        assert_eq!(
            FileLocation::new("docs/a b#1.md", 3).artifact()["uri"],
            "docs/a%20b%231.md"
        );
        assert!(FileLocation::parse("").is_err());
        assert!(FileLocation::parse("src/").is_err());
    }

    #[test]
    fn blank_text_never_reaches_required_properties() {
        let mut s = Sarif::new();
        let mut x = f("bare", Severity::Info, "https://a.test/");
        x.title.clear();
        x.detail.clear();
        x.evidence.clear();
        s.add("security", &x);
        let v = s.to_value();
        let rule = &v["runs"][0]["tool"]["driver"]["rules"][0];
        assert_eq!(rule["shortDescription"]["text"], "security/bare");
        assert_eq!(rule["fullDescription"]["text"], "security/bare");
        assert_eq!(rule["help"]["text"], "security/bare");
        assert_eq!(
            v["runs"][0]["results"][0]["message"]["text"],
            "security/bare"
        );
    }

    #[test]
    fn keeps_the_most_severe_results_within_githubs_limit() {
        let mut s = Sarif::new();
        for i in 0..MAX_RESULTS {
            s.results.push(Entry {
                check: "security".into(),
                finding: f("low", Severity::Low, &format!("https://a.test/{i}")),
                location: None,
            });
        }
        s.results.push(Entry {
            check: "security".into(),
            finding: f("high", Severity::High, "https://a.test/x"),
            location: None,
        });
        let v = s.to_value();
        let run = &v["runs"][0];
        let results = run["results"].as_array().unwrap();
        assert_eq!(results.len(), MAX_RESULTS);
        assert!(results.iter().any(|r| r["ruleId"] == "security/high"));
        let notes = run["properties"]["notes"].as_array().unwrap();
        assert!(notes[0].as_str().unwrap().starts_with("1 lower-severity"));
    }

    #[test]
    fn fingerprints_ignore_query_values() {
        let a = fingerprint("x/y", "https://a.test/p?id=1", "t");
        let b = fingerprint("x/y", "https://a.test/p?id=2", "t");
        let c = fingerprint("x/y", "https://a.test/q?id=1", "t");
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_eq!(a.len(), 40);
    }
}
