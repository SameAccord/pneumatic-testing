//! XML files, and C-CDA clinical documents (which are XML).
//!
//! Any XML: every element that holds text is reachable by its path (`patient.name`, local names
//! joined by dots; the first of repeated elements) and by its own name when that is unique;
//! attributes as `element@attribute`. Repeated records (`<order>` after `<order>`) become a
//! table. A C-CDA document (`<ClinicalDocument>`, the discharge summaries and care records
//! systems exchange) also gets everyday names (`patient name`, `birth date`, `mrn`, `title`)
//! and one table per section that has one (Medications, Allergies, Results...).

use std::collections::HashMap;

use anyhow::{Result, bail};

use super::xml::{self, Element, local};
use super::{FillReport, Parsed, Table, Values};

fn text_lines(e: &Element, out: &mut String) {
    let own = e.own_text();
    if !own.trim().is_empty() {
        out.push_str(own.trim());
        out.push('\n');
    }
    for c in e.elements() {
        text_lines(c, out);
    }
}

/// Elements with only text in them, by path; attributes too.
fn leaves(root: &Element) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut names: HashMap<String, usize> = HashMap::new();
    fn walk(
        e: &Element,
        path: &str,
        out: &mut Vec<(String, String)>,
        names: &mut HashMap<String, usize>,
    ) {
        if out.len() > 5000 {
            return;
        }
        let me = local(&e.name).to_string();
        let p = if path.is_empty() {
            me.clone()
        } else {
            format!("{path}.{me}")
        };
        for (k, v) in &e.attrs {
            if k.starts_with("xmlns") || local(k) == "schemaLocation" {
                continue;
            }
            let key = format!("{p}@{}", local(k));
            if !out.iter().any(|(a, _)| *a == key) {
                out.push((key, v.clone()));
            }
        }
        let kids: Vec<&Element> = e.elements().collect();
        if kids.is_empty() {
            let t = e.own_text().trim().to_string();
            if !t.is_empty() && !out.iter().any(|(a, _)| *a == p) {
                out.push((p.clone(), t));
                *names.entry(me).or_insert(0) += 1;
            }
            return;
        }
        for c in kids {
            walk(c, &p, out, names);
        }
    }
    walk(root, "", &mut out, &mut names);
    // the root's name starts every path: drop it, and add unique short names
    let root = local(&root.name).to_string();
    let mut v: Vec<(String, String)> = out
        .into_iter()
        .map(|(k, x)| {
            (
                k.strip_prefix(&format!("{root}."))
                    .unwrap_or(&k)
                    .to_string(),
                x,
            )
        })
        .collect();
    let shorts: Vec<(String, String)> = v
        .iter()
        .filter_map(|(k, x)| {
            let last = k.rsplit('.').next()?;
            (last != k && !last.contains('@') && names.get(last) == Some(&1))
                .then(|| (last.to_string(), x.clone()))
        })
        .collect();
    for s in shorts {
        if !v.iter().any(|(k, _)| *k == s.0) {
            v.push(s);
        }
    }
    v
}

/// Repeated child elements holding only simple fields, as tables.
fn record_tables(root: &Element) -> Vec<Table> {
    let mut out = Vec::new();
    fn walk(e: &Element, out: &mut Vec<Table>, depth: usize) {
        if depth > 12 || out.len() >= 20 {
            return;
        }
        let mut counts: HashMap<&str, usize> = HashMap::new();
        for c in e.elements() {
            *counts.entry(local(&c.name)).or_insert(0) += 1;
        }
        let mut done: Vec<&str> = Vec::new();
        for c in e.elements() {
            let n = local(&c.name);
            if counts[n] < 2 || done.contains(&n) {
                continue;
            }
            let recs: Vec<&Element> = e.elements().filter(|x| local(&x.name) == n).collect();
            let simple = recs.iter().all(|r| {
                r.elements().all(|f| f.elements().next().is_none())
                    && (r.elements().next().is_some() || !r.attrs.is_empty())
            });
            if simple {
                let mut headers: Vec<String> = Vec::new();
                for r in &recs {
                    for (k, _) in &r.attrs {
                        let h = format!("@{}", local(k));
                        if !k.starts_with("xmlns") && !headers.contains(&h) {
                            headers.push(h);
                        }
                    }
                    for f in r.elements() {
                        let h = local(&f.name).to_string();
                        if !headers.contains(&h) {
                            headers.push(h);
                        }
                    }
                }
                let rows = recs
                    .iter()
                    .map(|r| {
                        headers
                            .iter()
                            .map(|h| match h.strip_prefix('@') {
                                Some(a) => r.attr(a).unwrap_or_default().to_string(),
                                None => r
                                    .elements()
                                    .find(|f| local(&f.name) == h)
                                    .map(|f| f.own_text().trim().to_string())
                                    .unwrap_or_default(),
                            })
                            .collect()
                    })
                    .collect();
                out.push(Table {
                    name: n.to_string(),
                    headers: headers
                        .into_iter()
                        .map(|h| h.trim_start_matches('@').to_string())
                        .collect(),
                    rows,
                });
                done.push(n);
            } else {
                for r in recs {
                    walk(r, out, depth + 1);
                }
                done.push(n);
            }
        }
        for c in e.elements() {
            if counts[local(&c.name)] < 2 {
                walk(c, out, depth + 1);
            }
        }
    }
    walk(root, &mut out, 0);
    out
}

/// An HL7 date-time (`19580314`, `20261222073000-0600`) as `1958-03-14` or
/// `2026-12-22 07:30`.
pub fn hl7_date(v: &str) -> String {
    let d: String = v.chars().take_while(|c| c.is_ascii_digit()).collect();
    match d.len() {
        8 => format!("{}-{}-{}", &d[..4], &d[4..6], &d[6..8]),
        n if n >= 12 => format!(
            "{}-{}-{} {}:{}",
            &d[..4],
            &d[4..6],
            &d[6..8],
            &d[8..10],
            &d[10..12]
        ),
        _ => v.to_string(),
    }
}

fn path<'a>(e: &'a Element, names: &[&str]) -> Option<&'a Element> {
    let mut cur = e;
    for n in names {
        cur = cur.child(n)?;
    }
    Some(cur)
}

/// The text of an element, with whitespace made single.
fn words(e: &Element) -> String {
    let mut s = String::new();
    text_lines(e, &mut s);
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A section's narrative table (`<text><table>`), with the header from `<thead>` or the first
/// row.
fn narrative_table(name: &str, t: &Element) -> Option<Table> {
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut headers: Vec<String> = Vec::new();
    for part in t.elements() {
        let trs: Vec<&Element> = if part.is("tr") {
            vec![part]
        } else {
            part.elements().filter(|e| e.is("tr")).collect()
        };
        for tr in trs {
            let cells: Vec<String> = tr
                .elements()
                .filter(|c| c.is("td") || c.is("th"))
                .map(words)
                .collect();
            if part.is("thead") || (headers.is_empty() && tr.elements().all(|c| c.is("th"))) {
                headers = cells;
            } else {
                rows.push(cells);
            }
        }
    }
    if headers.is_empty() && !rows.is_empty() {
        headers = rows.remove(0);
    }
    (!headers.is_empty()).then(|| Table {
        name: name.to_string(),
        headers,
        rows,
    })
}

fn cda(root: &Element) -> (Vec<(String, String)>, Vec<Table>) {
    let mut v = Vec::new();
    if let Some(t) = root.child("title") {
        v.push(("title".into(), words(t)));
    }
    if let Some(t) = root.child("effectiveTime").and_then(|e| e.attr("value")) {
        v.push(("document date".into(), hl7_date(t)));
    }
    if let Some(role) = path(root, &["recordTarget", "patientRole"]) {
        if let Some(id) = role.child("id").and_then(|i| i.attr("extension")) {
            v.push(("mrn".into(), id.to_string()));
        }
        if let Some(p) = role.child("patient") {
            if let Some(n) = p.child("name") {
                let given: Vec<String> =
                    n.elements().filter(|e| e.is("given")).map(words).collect();
                let family = n.child("family").map(words).unwrap_or_default();
                let name = match (family.is_empty(), given.is_empty()) {
                    (false, false) => format!("{family}, {}", given.join(" ")),
                    (false, true) => family,
                    _ => words(n),
                };
                v.push(("patient name".into(), name));
            }
            if let Some(b) = p.child("birthTime").and_then(|b| b.attr("value")) {
                v.push(("birth date".into(), hl7_date(b)));
            }
            if let Some(g) = p.child("administrativeGenderCode") {
                let x = g
                    .attr("displayName")
                    .or_else(|| g.attr("code"))
                    .unwrap_or_default();
                v.push(("gender".into(), x.to_string()));
            }
        }
    }
    if let Some(a) = path(
        root,
        &["author", "assignedAuthor", "assignedPerson", "name"],
    ) {
        v.push(("author".into(), words(a)));
    }
    let mut tables = Vec::new();
    for s in root.descendants("section") {
        let title = s.child("title").map(words).unwrap_or_default();
        if let Some(text) = s.child("text") {
            for (i, t) in text.descendants("table").into_iter().enumerate() {
                let name = if i == 0 && !title.is_empty() {
                    title.clone()
                } else {
                    format!("{} table {}", title, i + 1)
                };
                if let Some(t) = narrative_table(&name, t) {
                    tables.push(t);
                }
            }
        }
    }
    (v, tables)
}

/// What an XML file holds: (text, tables, values, detail such as "C-CDA document").
pub fn read(bytes: &[u8]) -> Result<Parsed> {
    let d = xml::parse(bytes)?;
    let root = &d.root;
    let mut text = String::new();
    text_lines(root, &mut text);
    let mut values = Vec::new();
    let mut tables = Vec::new();
    let mut detail = None;
    if root.is("ClinicalDocument") {
        let (v, t) = cda(root);
        detail = Some(match v.iter().find(|(k, _)| k == "title") {
            Some((_, t)) => format!("C-CDA document: {t}"),
            None => "C-CDA document".into(),
        });
        values.extend(v);
        tables.extend(t);
    } else {
        tables.extend(record_tables(root));
    }
    for (k, x) in leaves(root) {
        if !values
            .iter()
            .any(|(a, _): &(String, String)| super::key(a) == super::key(&k))
        {
            values.push((k, x));
        }
    }
    Ok((text, tables, values, detail))
}

/// Problems: not well-formed XML, or a C-CDA document without its required parts.
pub fn validate(bytes: &[u8]) -> Vec<String> {
    let d = match xml::parse(bytes) {
        Ok(d) => d,
        Err(e) => return vec![format!("not well-formed XML: {e:#}")],
    };
    let r = &d.root;
    if !r.is("ClinicalDocument") {
        return Vec::new();
    }
    let mut out = Vec::new();
    for (part, what) in [
        ("templateId", "a templateId (which kind of C-CDA document)"),
        ("id", "a document id"),
        ("code", "a document type code"),
        ("title", "a title"),
        ("effectiveTime", "a date (effectiveTime)"),
        ("recordTarget", "a patient (recordTarget)"),
        ("author", "an author"),
        ("custodian", "a custodian"),
        ("component", "a body (component)"),
    ] {
        if r.child(part).is_none() {
            out.push(format!("a C-CDA document needs {what}"));
        }
    }
    if r.descendants("section").is_empty() && r.descendants("nonXMLBody").is_empty() {
        out.push("the document has no sections".into());
    }
    out
}

/// Fill placeholders, escaping values for XML; the result must still be well-formed.
pub fn fill(text: &str, values: &Values) -> Result<(String, FillReport)> {
    let escaped: Values = values
        .iter()
        .map(|(k, v)| (k.clone(), xml::escape(v)))
        .collect();
    let mut report = FillReport::default();
    let out = super::fill_text(text, &escaped, &mut report);
    if report.missing.is_empty()
        && let Err(e) = xml::parse(out.as_bytes())
    {
        bail!("the filled file is not well-formed XML: {e:#}");
    }
    Ok((out, report))
}

#[cfg(test)]
mod tests {
    use super::*;

    const CCDA: &str = r#"<?xml version="1.0"?>
<ClinicalDocument xmlns="urn:hl7-org:v3">
  <templateId root="2.16.840.1.113883.10.20.22.1.8"/><id root="1"/><code code="18842-5"/>
  <title>Discharge Summary</title><effectiveTime value="20261222093000-0600"/>
  <recordTarget><patientRole><id extension="MRN-000101" root="9"/>
    <patient><name><given>Alice</given><family>Example</family></name>
      <administrativeGenderCode code="F" displayName="Female"/><birthTime value="19580314"/></patient>
  </patientRole></recordTarget>
  <author><assignedAuthor><assignedPerson><name>Dr. Demo Provider</name></assignedPerson></assignedAuthor></author>
  <custodian/>
  <component><structuredBody>
    <component><section><title>Medications</title><text><table>
      <thead><tr><th>Medication</th><th>Directions</th></tr></thead>
      <tbody><tr><td>Amoxicillin 875 mg</td><td>Twice daily &amp; with food</td></tr></tbody>
    </table></text></section></component>
  </structuredBody></component>
</ClinicalDocument>"#;

    #[test]
    fn reads_a_ccda() {
        let (text, t, v, d) = read(CCDA.as_bytes()).unwrap();
        assert_eq!(d.as_deref(), Some("C-CDA document: Discharge Summary"));
        let get = |k: &str| v.iter().find(|(a, _)| a == k).map(|x| x.1.clone());
        assert_eq!(get("patient name").as_deref(), Some("Example, Alice"));
        assert_eq!(get("birth date").as_deref(), Some("1958-03-14"));
        assert_eq!(get("mrn").as_deref(), Some("MRN-000101"));
        assert_eq!(get("gender").as_deref(), Some("Female"));
        assert_eq!(get("document date").as_deref(), Some("2026-12-22 09:30"));
        assert_eq!(t[0].name, "Medications");
        assert_eq!(
            t[0].rows[0],
            vec!["Amoxicillin 875 mg", "Twice daily & with food"]
        );
        assert!(text.contains("Discharge Summary"));
        assert!(
            validate(CCDA.as_bytes()).is_empty(),
            "{:?}",
            validate(CCDA.as_bytes())
        );
        let bad = CCDA.replace("<custodian/>", "");
        assert!(
            validate(bad.as_bytes())
                .iter()
                .any(|p| p.contains("custodian"))
        );
        assert!(
            validate(b"<a><b></a>")
                .iter()
                .any(|p| p.contains("well-formed"))
        );
    }

    #[test]
    fn reads_plain_xml_records_and_fills() {
        let x = br#"<census unit="4 West"><date>2026-12-22</date>
          <patient id="1"><name>Example, Alice</name><room>412</room></patient>
          <patient id="2"><name>Sample, Bruno</name><room>415</room></patient></census>"#;
        let (_, t, v, d) = read(x).unwrap();
        assert!(d.is_none());
        assert_eq!(t[0].name, "patient");
        assert_eq!(t[0].headers, vec!["id", "name", "room"]);
        assert_eq!(t[0].rows[1], vec!["2", "Sample, Bruno", "415"]);
        let get = |k: &str| v.iter().find(|(a, _)| a == k).map(|x| x.1.clone());
        assert_eq!(get("date").as_deref(), Some("2026-12-22"));
        assert_eq!(get("census@unit").as_deref(), Some("4 West"));
        assert_eq!(get("patient.name").as_deref(), Some("Example, Alice"));
        let vals = super::super::values([("who", "A & <B>")]);
        let (out, _) = fill("<note><to>{{who}}</to></note>", &vals).unwrap();
        assert_eq!(out, "<note><to>A &amp; &lt;B&gt;</to></note>");
        assert!(fill("<note>{{who}}</note", &vals).is_err());
    }
}
