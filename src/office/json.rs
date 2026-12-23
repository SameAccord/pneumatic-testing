//! JSON files, and FHIR resources (which are JSON).
//!
//! Every value is reachable by its path (`patient.name`, `entry.0.resource.id`, as written in
//! the file, with list positions from 0). The first list of objects becomes a table. A FHIR
//! resource or Bundle also gets everyday names (`patient name`, `birth date`, `mrn`) and an
//! Observations table.

use anyhow::{Context, Result, bail};
use serde_json::Value;

use super::{FillReport, Parsed, Table, Values, key};

/// Most values listed by path (a huge export is read, but not listed whole).
const MAX_VALUES: usize = 5000;

/// A leaf as text: strings as they are, numbers and booleans as JSON writes them.
fn leaf(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Null => Some(String::new()),
        _ => None,
    }
}

/// Every leaf by its dotted path.
pub fn flatten(v: &Value) -> Vec<(String, String)> {
    let mut out = Vec::new();
    fn walk(v: &Value, path: &str, out: &mut Vec<(String, String)>) {
        if out.len() >= MAX_VALUES {
            return;
        }
        match v {
            Value::Object(m) => {
                for (k, x) in m {
                    let p = if path.is_empty() {
                        k.clone()
                    } else {
                        format!("{path}.{k}")
                    };
                    walk(x, &p, out);
                }
            }
            Value::Array(a) => {
                for (i, x) in a.iter().enumerate() {
                    walk(x, &format!("{path}.{i}"), out);
                }
            }
            v => {
                if let Some(s) = leaf(v) {
                    out.push((path.to_string(), s));
                }
            }
        }
    }
    walk(v, "", &mut out);
    out
}

/// Where a field name first appears in the file, to keep columns in the file's order (the
/// parsed objects keep keys sorted).
fn first_seen(raw: &str, path: &str) -> usize {
    let last = path.rsplit('.').next().unwrap_or(path);
    raw.find(&format!("\"{last}\"")).unwrap_or(usize::MAX)
}

/// A list of objects as a table: one column per field (nested fields by dotted path), in the
/// order the file has them.
fn table_of(name: &str, items: &[Value], raw: &str) -> Option<Table> {
    if items.is_empty() || !items.iter().all(Value::is_object) {
        return None;
    }
    let flat: Vec<Vec<(String, String)>> = items.iter().map(flatten).collect();
    let mut headers: Vec<String> = Vec::new();
    for f in &flat {
        for (k, _) in f {
            if !headers.contains(k) && headers.len() < 60 {
                headers.push(k.clone());
            }
        }
    }
    headers.sort_by_key(|h| first_seen(raw, h));
    let rows = flat
        .iter()
        .map(|f| {
            headers
                .iter()
                .map(|h| {
                    f.iter()
                        .find(|(k, _)| k == h)
                        .map(|(_, v)| v.clone())
                        .unwrap_or_default()
                })
                .collect()
        })
        .collect();
    Some(Table {
        name: name.to_string(),
        headers,
        rows,
    })
}

/// The lists of objects in the file, biggest first is not assumed: document order, the top
/// level first.
fn tables(v: &Value, raw: &str) -> Vec<Table> {
    let mut out = Vec::new();
    fn walk(v: &Value, path: &str, out: &mut Vec<Table>, depth: usize, raw: &str) {
        if depth > 6 || out.len() >= 20 {
            return;
        }
        match v {
            Value::Array(a) => {
                let name = if path.is_empty() { "items" } else { path };
                if let Some(t) = table_of(name, a, raw) {
                    out.push(t);
                }
            }
            Value::Object(m) => {
                for (k, x) in m {
                    let p = if path.is_empty() {
                        k.clone()
                    } else {
                        format!("{path}.{k}")
                    };
                    walk(x, &p, out, depth + 1, raw);
                }
            }
            _ => {}
        }
    }
    walk(v, "", &mut out, 0, raw);
    out
}

/// What a JSON file holds, in the shared form: (text, tables, values, detail such as
/// "FHIR Bundle").
pub fn read(text: &str) -> Result<Parsed> {
    let v: Value =
        serde_json::from_str(text.trim_start_matches('\u{feff}')).context("not valid JSON")?;
    let mut values = Vec::new();
    let mut tables_found = Vec::new();
    let mut detail = None;
    if let Some(rt) = v.get("resourceType").and_then(Value::as_str) {
        detail = Some(format!("FHIR {rt}"));
        let (fv, ft) = fhir(&v);
        values.extend(fv);
        tables_found.extend(ft);
    }
    tables_found.extend(tables(&v, text));
    let flat = flatten(&v);
    // a field's own name too (`patient` for `referral.patient`) when only one field has it
    let mut seen: std::collections::HashMap<String, usize> = Default::default();
    for (k, _) in &flat {
        if let Some(last) = k.rsplit('.').next() {
            *seen.entry(key(last)).or_insert(0) += 1;
        }
    }
    let shorts: Vec<(String, String)> = flat
        .iter()
        .filter_map(|(k, x)| {
            let last = k.rsplit('.').next()?;
            (last != k && last.parse::<usize>().is_err() && seen.get(&key(last)) == Some(&1))
                .then(|| (last.to_string(), x.clone()))
        })
        .collect();
    let mut seen = super::Labels::of(&values);
    for (k, x) in flat.into_iter().chain(shorts) {
        seen.add(&mut values, &k, &x);
    }
    let leaves: Vec<String> = values.iter().map(|(_, x)| x.clone()).collect();
    // text: the file as written and its values, so a check finds a value however it is quoted
    let text = format!("{}\n{}", text, leaves.join("\n"));
    Ok((text, tables_found, values, detail))
}

fn s<'a>(v: &'a Value, path: &[&str]) -> Option<&'a Value> {
    let mut cur = v;
    for p in path {
        cur = match p.parse::<usize>() {
            Ok(i) => cur.get(i)?,
            Err(_) => cur.get(*p)?,
        };
    }
    Some(cur)
}

fn text_at(v: &Value, path: &[&str]) -> Option<String> {
    s(v, path).and_then(leaf).filter(|x| !x.is_empty())
}

/// A FHIR HumanName as "Family, Given" (or its text).
fn human_name(n: &Value) -> Option<String> {
    if let Some(t) = n.get("text").and_then(Value::as_str) {
        return Some(t.to_string());
    }
    let family = n.get("family").and_then(Value::as_str).unwrap_or("");
    let given: Vec<&str> = n
        .get("given")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    match (family.is_empty(), given.is_empty()) {
        (true, true) => None,
        (false, true) => Some(family.to_string()),
        (true, false) => Some(given.join(" ")),
        (false, false) => Some(format!("{family}, {}", given.join(" "))),
    }
}

/// A CodeableConcept as its text or first display.
fn concept(c: &Value) -> Option<String> {
    c.get("text")
        .and_then(Value::as_str)
        .map(String::from)
        .or_else(|| text_at(c, &["coding", "0", "display"]))
        .or_else(|| text_at(c, &["coding", "0", "code"]))
}

fn patient_values(p: &Value, out: &mut Vec<(String, String)>) {
    if let Some(n) = p
        .get("name")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(human_name)
    {
        out.push(("patient name".into(), n));
    }
    for (label, path) in [("birth date", "birthDate"), ("gender", "gender")] {
        if let Some(v) = text_at(p, &[path]) {
            out.push((label.into(), v));
        }
    }
    if let Some(ids) = p.get("identifier").and_then(Value::as_array) {
        // the medical record number: type code MR, else the first identifier
        let mr = ids
            .iter()
            .find(|i| text_at(i, &["type", "coding", "0", "code"]).as_deref() == Some("MR"))
            .or(ids.first());
        if let Some(v) = mr.and_then(|i| text_at(i, &["value"])) {
            out.push(("mrn".into(), v));
        }
    }
}

fn observation_row(o: &Value) -> Vec<String> {
    let value = if let Some(q) = o.get("valueQuantity") {
        text_at(q, &["value"]).unwrap_or_default()
    } else {
        o.get("valueString")
            .or(o.get("valueBoolean"))
            .or(o.get("valueInteger"))
            .and_then(leaf)
            .or_else(|| o.get("valueCodeableConcept").and_then(concept))
            .unwrap_or_default()
    };
    let unit = o
        .get("valueQuantity")
        .and_then(|q| text_at(q, &["unit"]).or_else(|| text_at(q, &["code"])))
        .unwrap_or_default();
    let range = o
        .get("referenceRange")
        .and_then(|r| r.get(0))
        .map(|r| {
            r.get("text")
                .and_then(Value::as_str)
                .map(String::from)
                .unwrap_or_else(|| {
                    format!(
                        "{}-{}",
                        text_at(r, &["low", "value"]).unwrap_or_default(),
                        text_at(r, &["high", "value"]).unwrap_or_default()
                    )
                })
        })
        .unwrap_or_default();
    vec![
        o.get("code").and_then(concept).unwrap_or_default(),
        value,
        unit,
        range,
        o.get("interpretation")
            .and_then(|i| i.get(0))
            .and_then(concept)
            .unwrap_or_default(),
        text_at(o, &["effectiveDateTime"]).unwrap_or_default(),
    ]
}

/// Everyday names and tables for a FHIR resource or Bundle.
fn fhir(v: &Value) -> (Vec<(String, String)>, Vec<Table>) {
    let mut values = Vec::new();
    let resources: Vec<&Value> = if v.get("resourceType").and_then(Value::as_str) == Some("Bundle")
    {
        v.get("entry")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|e| e.get("resource")).collect())
            .unwrap_or_default()
    } else {
        vec![v]
    };
    let rt = |r: &Value| {
        r.get("resourceType")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    if let Some(p) = resources.iter().find(|r| rt(r) == "Patient") {
        patient_values(p, &mut values);
    }
    let mut tables = Vec::new();
    let obs: Vec<Vec<String>> = resources
        .iter()
        .filter(|r| rt(r) == "Observation")
        .map(|o| observation_row(o))
        .collect();
    if !obs.is_empty() {
        tables.push(Table {
            name: "Observations".into(),
            headers: ["Test", "Result", "Units", "Reference range", "Flag", "Date"]
                .map(String::from)
                .to_vec(),
            rows: obs,
        });
    }
    let meds: Vec<Vec<String>> = resources
        .iter()
        .filter(|r| matches!(rt(r).as_str(), "MedicationRequest" | "MedicationStatement"))
        .map(|m| {
            vec![
                m.get("medicationCodeableConcept")
                    .and_then(concept)
                    .unwrap_or_default(),
                text_at(m, &["dosageInstruction", "0", "text"])
                    .or_else(|| text_at(m, &["dosage", "0", "text"]))
                    .unwrap_or_default(),
                text_at(m, &["status"]).unwrap_or_default(),
            ]
        })
        .collect();
    if !meds.is_empty() {
        tables.push(Table {
            name: "Medications".into(),
            headers: ["Medication", "Directions", "Status"]
                .map(String::from)
                .to_vec(),
            rows: meds,
        });
    }
    if resources.len() > 1 {
        tables.push(Table {
            name: "Resources".into(),
            headers: vec!["Type".into(), "Id".into()],
            rows: resources
                .iter()
                .map(|r| vec![rt(r), text_at(r, &["id"]).unwrap_or_default()])
                .collect(),
        });
    }
    (values, tables)
}

/// The parts FHIR R4 requires in the resources clinical files most often carry. `x[x]` is a
/// choice of types (`medicationCodeableConcept` or `medicationReference`).
const REQUIRED: &[(&str, &[&str])] = &[
    ("Observation", &["status", "code"]),
    (
        "MedicationRequest",
        &["status", "intent", "subject", "medication[x]"],
    ),
    (
        "MedicationStatement",
        &["status", "subject", "medication[x]"],
    ),
    (
        "MedicationAdministration",
        &["status", "subject", "medication[x]", "effective[x]"],
    ),
    ("Condition", &["subject"]),
    ("AllergyIntolerance", &["patient"]),
    ("DiagnosticReport", &["status", "code"]),
    ("Encounter", &["status", "class"]),
    ("Procedure", &["status", "subject"]),
    (
        "Immunization",
        &["status", "vaccineCode", "patient", "occurrence[x]"],
    ),
    ("ServiceRequest", &["status", "intent", "subject"]),
    ("CarePlan", &["status", "intent", "subject"]),
    ("Appointment", &["status", "participant"]),
    ("DocumentReference", &["status", "content"]),
];

/// Coded fields FHIR R4 binds to a fixed list of values.
const CODES: &[(&str, &str, &[&str])] = &[
    (
        "Observation",
        "status",
        &[
            "registered",
            "preliminary",
            "final",
            "amended",
            "corrected",
            "cancelled",
            "entered-in-error",
            "unknown",
        ],
    ),
    (
        "MedicationRequest",
        "status",
        &[
            "active",
            "on-hold",
            "cancelled",
            "completed",
            "entered-in-error",
            "stopped",
            "draft",
            "unknown",
        ],
    ),
    (
        "MedicationRequest",
        "intent",
        &[
            "proposal",
            "plan",
            "order",
            "original-order",
            "reflex-order",
            "filler-order",
            "instance-order",
            "option",
        ],
    ),
    (
        "DiagnosticReport",
        "status",
        &[
            "registered",
            "partial",
            "preliminary",
            "final",
            "amended",
            "corrected",
            "appended",
            "cancelled",
            "entered-in-error",
            "unknown",
        ],
    ),
    (
        "Encounter",
        "status",
        &[
            "planned",
            "arrived",
            "triaged",
            "in-progress",
            "onleave",
            "finished",
            "cancelled",
            "entered-in-error",
            "unknown",
        ],
    ),
    (
        "Bundle",
        "type",
        &[
            "document",
            "message",
            "transaction",
            "transaction-response",
            "batch",
            "batch-response",
            "history",
            "searchset",
            "collection",
        ],
    ),
];

/// Problems that make a file not what it claims: not JSON, or a FHIR resource without its
/// required parts. Empty when it is fine.
pub fn validate(text: &str) -> Vec<String> {
    let v: Value = match serde_json::from_str(text.trim_start_matches('\u{feff}')) {
        Ok(v) => v,
        Err(e) => return vec![format!("not valid JSON: {e}")],
    };
    let mut out = Vec::new();
    let Some(rt) = v.get("resourceType") else {
        return out;
    };
    let Some(rt) = rt.as_str() else {
        return vec!["resourceType is not text".into()];
    };
    let check = |r: &Value, at: &str, out: &mut Vec<String>| {
        let t = r.get("resourceType").and_then(Value::as_str).unwrap_or("");
        if t.is_empty() {
            out.push(format!("{at}: no resourceType"));
        }
        // the parts FHIR R4 requires (at least one) of the resources clinical files carry
        for (have, need) in REQUIRED.iter().filter(|(rt, _)| *rt == t) {
            let _ = have;
            for part in *need {
                let present = match part.strip_suffix("[x]") {
                    // a choice of types: medicationCodeableConcept or medicationReference...
                    Some(stem) => r.as_object().is_some_and(|o| {
                        o.keys().any(|k| {
                            k.starts_with(stem)
                                && k[stem.len()..].starts_with(|c: char| c.is_ascii_uppercase())
                        })
                    }),
                    None => r.get(*part).is_some_and(|x| !x.is_null()),
                };
                if !present {
                    let a = if t.starts_with(['A', 'E', 'I', 'O', 'U']) {
                        "an"
                    } else {
                        "a"
                    };
                    out.push(format!(
                        "{at}: {a} {t} needs {}",
                        part.trim_end_matches("[x]")
                    ));
                }
            }
        }
        for (field, allowed) in CODES
            .iter()
            .filter(|(rt, _, _)| *rt == t)
            .map(|x| (x.1, x.2))
        {
            if let Some(v) = r.get(field).and_then(Value::as_str)
                && !allowed.contains(&v)
            {
                out.push(format!(
                    "{at}: {t}.{field} {v:?} is not one of {}",
                    allowed.join(", ")
                ));
            }
        }
        if t == "Patient"
            && let Some(g) = r.get("gender").and_then(Value::as_str)
            && !matches!(g, "male" | "female" | "other" | "unknown")
        {
            out.push(format!(
                "{at}: gender {g:?} is not male, female, other or unknown"
            ));
        }
        if let Some(d) = r.get("birthDate").and_then(Value::as_str)
            && !(d.len() == 4 || d.len() == 7 || d.len() == 10)
        {
            out.push(format!(
                "{at}: birthDate {d:?} is not YYYY, YYYY-MM or YYYY-MM-DD"
            ));
        }
    };
    if rt == "Bundle" {
        let ty = v.get("type").and_then(Value::as_str);
        if ty.is_none() {
            out.push("a Bundle needs a type".into());
        }
        if let Some(es) = v.get("entry").and_then(Value::as_array) {
            for (i, e) in es.iter().enumerate() {
                // only a transaction or batch may leave an entry without its full URL
                if !matches!(
                    ty,
                    Some("transaction" | "batch" | "transaction-response" | "batch-response")
                ) && e
                    .get("fullUrl")
                    .and_then(Value::as_str)
                    .is_none_or(str::is_empty)
                {
                    out.push(format!(
                        "entry {i} needs a fullUrl (urn:uuid:... or the resource's URL)"
                    ));
                }
                match e.get("resource") {
                    Some(r) => check(r, &format!("entry {i}"), &mut out),
                    None => out.push(format!("entry {i} has no resource")),
                }
            }
        }
    } else {
        check(&v, rt, &mut out);
    }
    out
}

/// Fill placeholders: a value inside a JSON string is escaped for it; a placeholder standing
/// alone (`"dose": {{dose}}`) takes the value as written. The result must be valid JSON.
pub fn fill(text: &str, values: &Values) -> Result<(String, FillReport)> {
    let mut report = FillReport::default();
    let mut out = String::new();
    let mut last = 0;
    for (a, b, k) in super::placeholders(text) {
        out.push_str(&text[last..a]);
        match values.get(&k) {
            Some(v) => {
                if in_string(text, a) {
                    let q = serde_json::to_string(v)?;
                    out.push_str(&q[1..q.len() - 1]);
                } else {
                    out.push_str(v);
                }
                if !report.filled.contains(&k) {
                    report.filled.push(k);
                }
            }
            None => {
                out.push_str(&text[a..b]);
                if !report.missing.contains(&k) {
                    report.missing.push(k);
                }
            }
        }
        last = b;
    }
    out.push_str(&text[last..]);
    if report.missing.is_empty()
        && let Err(e) = serde_json::from_str::<Value>(&out)
    {
        bail!(
            "the filled file is not valid JSON ({e}): a value put outside quotes must be a number, true, false or null"
        );
    }
    Ok((out, report))
}

/// Whether byte `at` is inside a JSON string.
fn in_string(text: &str, at: usize) -> bool {
    let mut inside = false;
    let mut esc = false;
    for c in text[..at].chars() {
        if esc {
            esc = false;
        } else if c == '\\' && inside {
            esc = true;
        } else if c == '"' {
            inside = !inside;
        }
    }
    inside
}

#[cfg(test)]
mod tests {
    use super::*;

    const BUNDLE: &str = r#"{"resourceType":"Bundle","type":"collection","entry":[
      {"resource":{"resourceType":"Patient","id":"p1","identifier":[{"type":{"coding":[{"code":"MR"}]},"value":"MRN-000101"}],
        "name":[{"family":"Example","given":["Alice"]}],"gender":"female","birthDate":"1958-03-14"}},
      {"resource":{"resourceType":"Observation","status":"final","code":{"text":"Potassium"},
        "valueQuantity":{"value":4.1,"unit":"mmol/L"},"referenceRange":[{"low":{"value":3.5},"high":{"value":5.1}}]}},
      {"resource":{"resourceType":"MedicationRequest","status":"active","medicationCodeableConcept":{"text":"Amoxicillin 875 mg"},
        "dosageInstruction":[{"text":"twice daily for 5 days"}]}}]}"#;

    #[test]
    fn reads_fhir_with_everyday_names() {
        let (text, tables, values, detail) = read(BUNDLE).unwrap();
        assert_eq!(detail.as_deref(), Some("FHIR Bundle"));
        let get = |k: &str| values.iter().find(|(a, _)| a == k).map(|x| x.1.clone());
        assert_eq!(get("patient name").as_deref(), Some("Example, Alice"));
        assert_eq!(get("mrn").as_deref(), Some("MRN-000101"));
        assert_eq!(get("birth date").as_deref(), Some("1958-03-14"));
        assert_eq!(
            get("entry.1.resource.valueQuantity.value").as_deref(),
            Some("4.1")
        );
        assert_eq!(tables[0].name, "Observations");
        assert_eq!(
            tables[0].rows[0][..4],
            ["Potassium", "4.1", "mmol/L", "3.5-5.1"]
        );
        assert_eq!(tables[1].rows[0][0], "Amoxicillin 875 mg");
        assert!(text.contains("MRN-000101"));
        // what the official HAPI FHIR validator found in an earlier sample: no fullUrl on the
        // entries, and a MedicationRequest with no intent or subject
        let p = validate(BUNDLE);
        assert_eq!(
            p.iter().filter(|x| x.contains("needs a fullUrl")).count(),
            3,
            "{p:?}"
        );
        assert!(
            p.iter()
                .any(|x| x.contains("MedicationRequest needs intent")),
            "{p:?}"
        );
        assert!(
            p.iter()
                .any(|x| x.contains("MedicationRequest needs subject")),
            "{p:?}"
        );
        assert!(!p.iter().any(|x| x.contains("medication")), "{p:?}");
        let good = BUNDLE
            .replace(r#"{"resource""#, r#"{"fullUrl":"urn:uuid:1","resource""#)
            .replace(
                r#""status":"active","#,
                r#""status":"active","intent":"order","subject":{"reference":"urn:uuid:1"},"#,
            );
        assert!(validate(&good).is_empty(), "{:?}", validate(&good));
        let wrong = good.replace(r#""intent":"order""#, r#""intent":"ordered""#);
        assert!(
            validate(&wrong)
                .iter()
                .any(|x| x.contains("intent \"ordered\" is not one of"))
        );
        let t = r#"{"resourceType":"Bundle","type":"transaction","entry":[{"resource":{"resourceType":"Patient"}}]}"#;
        assert!(
            validate(t).is_empty(),
            "a transaction's entries need no fullUrl"
        );
        let bad = good
            .replace(r#""status":"final","#, "")
            .replace("female", "f");
        let p = validate(&bad);
        assert!(
            p.iter().any(|x| x.contains("an Observation needs status")),
            "{p:?}"
        );
        assert!(p.iter().any(|x| x.contains("gender")), "{p:?}");
        assert!(validate("{").iter().any(|x| x.contains("not valid JSON")));
    }

    #[test]
    fn plain_json_tables_and_fill() {
        let (_, t, v, d) = read(r#"{"unit":"4 West","orders":[{"id":1,"drug":{"name":"Tylenol"}},{"id":2,"drug":{"name":"Ibuprofen"}}]}"#).unwrap();
        assert!(d.is_none());
        assert_eq!(t[0].name, "orders");
        assert_eq!(t[0].headers, vec!["id", "drug.name"]);
        assert_eq!(t[0].rows[1], vec!["2", "Ibuprofen"]);
        assert!(v.contains(&("unit".into(), "4 West".into())));
        let vals = super::super::values([("name", "A \"quoted\"\nname"), ("dose", "12.5")]);
        let (out, r) = fill(r#"{"name": "Dear {{name}}", "dose": {{dose}}}"#, &vals).unwrap();
        assert!(r.missing.is_empty());
        let j: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(j["name"], "Dear A \"quoted\"\nname");
        assert_eq!(j["dose"], 12.5);
        let e = fill(r#"{"dose": {{name}}}"#, &vals)
            .unwrap_err()
            .to_string();
        assert!(e.contains("not valid JSON"), "{e}");
    }
}
