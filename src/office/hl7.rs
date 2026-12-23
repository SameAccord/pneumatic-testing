//! HL7 version 2 messages (.hl7): the pipe-separated messages hospital systems pass between
//! them (admissions ADT, lab results ORU, orders ORM...).
//!
//! Every field is reachable by its usual name: `PID-5` (the whole field), `PID-5.1` (a
//! component), `PID-5.1.1` (a sub-component), `OBX(2)-5` (the second OBX segment). A message
//! also gets everyday names (`patient name`, `mrn`, `birth date`, `message type`) and a Results
//! table from its OBX segments. Escapes (`\F\` for `|`, `\S\` for `^`...) are read as the
//! characters they stand for, and filled values are escaped.

use super::{FillReport, Parsed, Table, Values};

/// The separators a message uses (MSH-1 and MSH-2), with HL7's defaults.
#[derive(Debug, Clone, Copy)]
struct Seps {
    field: char,
    comp: char,
    rep: char,
    esc: char,
    sub: char,
}

impl Seps {
    fn of(text: &str) -> Seps {
        let d = Seps {
            field: '|',
            comp: '^',
            rep: '~',
            esc: '\\',
            sub: '&',
        };
        let t = text.trim_start_matches('\u{feff}').trim_start();
        let Some(rest) = t.strip_prefix("MSH") else {
            return d;
        };
        let mut c = rest.chars();
        let field = c.next().unwrap_or('|');
        let enc: Vec<char> = c.take_while(|&x| x != field).collect();
        Seps {
            field,
            comp: enc.first().copied().unwrap_or(d.comp),
            rep: enc.get(1).copied().unwrap_or(d.rep),
            esc: enc.get(2).copied().unwrap_or(d.esc),
            sub: enc.get(3).copied().unwrap_or(d.sub),
        }
    }

    /// Text with HL7 escapes read back: `\F\` is the field separator and so on; `\.br\` is a
    /// line break.
    fn unescape(&self, s: &str) -> String {
        if !s.contains(self.esc) {
            return s.to_string();
        }
        let mut out = String::new();
        let parts: Vec<&str> = s.split(self.esc).collect();
        for (i, p) in parts.iter().enumerate() {
            if i % 2 == 0 {
                out.push_str(p);
                continue;
            }
            match *p {
                "F" => out.push(self.field),
                "S" => out.push(self.comp),
                "R" => out.push(self.rep),
                "E" => out.push(self.esc),
                "T" => out.push(self.sub),
                ".br" => out.push('\n'),
                other => {
                    // \X0D\ and the like: hex characters
                    if let Some(hex) = other.strip_prefix('X')
                        && let Ok(b) = (0..hex.len())
                            .step_by(2)
                            .map(|i| u8::from_str_radix(hex.get(i..i + 2).unwrap_or("zz"), 16))
                            .collect::<Result<Vec<u8>, _>>()
                    {
                        out.push_str(&String::from_utf8_lossy(&b));
                    }
                }
            }
        }
        out
    }

    fn escape(&self, s: &str) -> String {
        let mut out = String::new();
        for c in s.chars() {
            let code = if c == self.esc {
                Some("E")
            } else if c == self.field {
                Some("F")
            } else if c == self.comp {
                Some("S")
            } else if c == self.rep {
                Some("R")
            } else if c == self.sub {
                Some("T")
            } else {
                None
            };
            match code {
                Some(x) => {
                    out.push(self.esc);
                    out.push_str(x);
                    out.push(self.esc);
                }
                None if c == '\n' => {
                    out.push(self.esc);
                    out.push_str(".br");
                    out.push(self.esc);
                }
                None if c == '\r' => {}
                None => out.push(c),
            }
        }
        out
    }
}

/// The segments, one per line (`\r`, `\n` or both separate them). The bytes that frame a
/// message on the wire (MLLP: 0x0B before, 0x1C after) are dropped.
fn segments(text: &str) -> Vec<&str> {
    text.trim_start_matches('\u{feff}')
        .split(['\r', '\n'])
        .map(|l| l.trim_matches(['\u{b}', '\u{1c}']).trim_end())
        .filter(|l| !l.trim().is_empty())
        .collect()
}

/// One segment's fields, numbered as HL7 numbers them (for MSH, MSH-1 is the separator).
fn fields(seg: &str, sp: &Seps) -> Vec<String> {
    let mut f: Vec<String> = seg.split(sp.field).map(String::from).collect();
    if f.first().map(String::as_str) == Some("MSH") {
        f.insert(1, sp.field.to_string());
    }
    f
}

/// Every non-empty field, component and sub-component by its path, and everyday names.
pub fn read(text: &str) -> Parsed {
    let sp = Seps::of(text);
    let mut values: Vec<(String, String)> = Vec::new();
    let mut counts: std::collections::HashMap<String, usize> = Default::default();
    let mut plain = String::new();
    let mut results = Vec::new();
    let mut allergies = Vec::new();
    for seg in segments(text) {
        let f = fields(seg, &sp);
        let id = f[0].clone();
        let n = {
            let c = counts.entry(id.clone()).or_insert(0);
            *c += 1;
            *c
        };
        plain.push_str(&sp.unescape(seg));
        plain.push('\n');
        let names: Vec<String> = if n == 1 {
            vec![id.clone(), format!("{id}(1)")]
        } else {
            vec![format!("{id}({n})")]
        };
        for (i, field) in f.iter().enumerate().skip(1) {
            if field.is_empty() || (id == "MSH" && i <= 2) {
                continue;
            }
            for name in &names {
                values.push((format!("{name}-{i}"), sp.unescape(field)));
                let reps: Vec<&str> = field.split(sp.rep).collect();
                let first = reps[0];
                let comps: Vec<&str> = first.split(sp.comp).collect();
                if comps.len() > 1 {
                    for (c, comp) in comps.iter().enumerate() {
                        if comp.is_empty() {
                            continue;
                        }
                        values.push((format!("{name}-{i}.{}", c + 1), sp.unescape(comp)));
                        let subs: Vec<&str> = comp.split(sp.sub).collect();
                        if subs.len() > 1 {
                            for (s, sub) in subs.iter().enumerate() {
                                if !sub.is_empty() {
                                    values.push((
                                        format!("{name}-{i}.{}.{}", c + 1, s + 1),
                                        sp.unescape(sub),
                                    ));
                                }
                            }
                        }
                    }
                }
            }
        }
        let get = |i: usize, c: Option<usize>| -> String {
            let v = f.get(i).map(String::as_str).unwrap_or("");
            let v = v.split(sp.rep).next().unwrap_or("");
            match c {
                Some(c) => sp.unescape(v.split(sp.comp).nth(c - 1).unwrap_or("")),
                None => sp.unescape(v.replace(sp.comp, " ").trim()),
            }
        };
        match id.as_str() {
            "OBX" => {
                let test = {
                    let t = get(3, Some(2));
                    if t.is_empty() { get(3, Some(1)) } else { t }
                };
                results.push(vec![
                    test,
                    get(5, None),
                    get(6, Some(1)),
                    get(7, None),
                    get(8, None),
                    get(11, None),
                ]);
            }
            "AL1" => allergies.push(vec![
                {
                    let t = get(3, Some(2));
                    if t.is_empty() { get(3, Some(1)) } else { t }
                },
                get(4, None),
                get(5, None),
            ]),
            _ => {}
        }
    }
    let find = |k: &str| {
        values
            .iter()
            .find(|(a, _)| a == k)
            .map(|(_, v)| v.clone())
            .unwrap_or_default()
    };
    let mut friendly: Vec<(String, String)> = Vec::new();
    let family = find("PID-5.1");
    let given = find("PID-5.2");
    let name = match (family.is_empty(), given.is_empty()) {
        (false, false) => format!("{family}, {given}"),
        (false, true) => family.clone(),
        _ => find("PID-5"),
    };
    let dob = find("PID-7.1");
    let dob = if dob.is_empty() { find("PID-7") } else { dob };
    let dob = if dob
        .get(..8)
        .is_some_and(|d| d.bytes().all(|b| b.is_ascii_digit()))
    {
        format!("{}-{}-{}", &dob[..4], &dob[4..6], &dob[6..8])
    } else {
        dob
    };
    let mrn = {
        let m = find("PID-3.1");
        if m.is_empty() { find("PID-3") } else { m }
    };
    let mtype = [find("MSH-9.1"), find("MSH-9.2")]
        .iter()
        .filter(|x| !x.is_empty())
        .cloned()
        .collect::<Vec<_>>()
        .join("^");
    let mtype = if mtype.is_empty() {
        find("MSH-9")
    } else {
        mtype
    };
    for (k, v) in [
        ("patient name", name),
        ("mrn", mrn),
        ("birth date", dob),
        ("sex", find("PID-8")),
        ("message type", mtype.clone()),
        ("control id", find("MSH-10")),
        ("sending application", find("MSH-3")),
        (
            "location",
            find("PV1-3").replace(sp.comp, " ").trim().to_string(),
        ),
        ("order", {
            let t = find("OBR-4.2");
            if t.is_empty() { find("OBR-4") } else { t }
        }),
    ] {
        if !v.is_empty() {
            friendly.push((k.to_string(), v));
        }
    }
    friendly.extend(values);
    let mut tables = Vec::new();
    if !results.is_empty() {
        tables.push(Table {
            name: "Results".into(),
            headers: [
                "Test",
                "Result",
                "Units",
                "Reference range",
                "Flag",
                "Status",
            ]
            .map(String::from)
            .to_vec(),
            rows: results,
        });
    }
    if !allergies.is_empty() {
        tables.push(Table {
            name: "Allergies".into(),
            headers: ["Allergen", "Severity", "Reaction"]
                .map(String::from)
                .to_vec(),
            rows: allergies,
        });
    }
    let detail = (!mtype.is_empty()).then(|| format!("HL7 v2 {mtype} message"));
    (plain, tables, friendly, detail)
}

/// What is wrong with a message's structure: it must start with MSH, carry a message type
/// (MSH-9), a control id (MSH-10) and a version (MSH-12), and every segment must start with a
/// three-character name. Empty when it is fine.
pub fn validate(text: &str) -> Vec<String> {
    let sp = Seps::of(text);
    let segs = segments(text);
    let mut out = Vec::new();
    match segs.first() {
        Some(s) if s.starts_with("MSH") => {}
        _ => {
            out.push("an HL7 message starts with an MSH segment".into());
            return out;
        }
    }
    let msh = fields(segs[0], &sp);
    for (i, what) in [(9, "message type"), (10, "control id"), (12, "version")] {
        if msh.get(i).is_none_or(|x| x.is_empty()) {
            out.push(format!("MSH-{i} ({what}) is empty"));
        }
    }
    for (n, s) in segs.iter().enumerate() {
        let id: String = s.chars().take_while(|&c| c != sp.field).collect();
        if id.len() != 3
            || !id
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        {
            out.push(format!("line {}: {id:?} is not a segment name", n + 1));
        }
    }
    if segs.iter().any(|s| s.starts_with("OBX")) && !segs.iter().any(|s| s.starts_with("OBR")) {
        out.push("OBX results with no OBR order before them".into());
    }
    out
}

/// Fill placeholders, escaping each value for HL7 (a `|` in a name cannot break the message).
/// Segments are written back separated by `\r`, as HL7 expects.
pub fn fill(text: &str, values: &Values) -> (String, FillReport) {
    let sp = Seps::of(text);
    let escaped: Values = values
        .iter()
        .map(|(k, v)| (k.clone(), sp.escape(v)))
        .collect();
    let mut report = FillReport::default();
    let out = super::fill_text(text, &escaped, &mut report);
    let joined = segments(&out).join("\r");
    (format!("{joined}\r"), report)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORU: &str = "MSH|^~\\&|DEMO-LAB|DEMO-HOSP|EHR|DEMO-HOSP|20261221073000||ORU^R01|MSG00001|P|2.5.1\r\
PID|1||MRN-000101^^^DEMO^MR||Example^Alice||19580314|F\r\
PV1|1|I|4W^412^1\r\
OBR|1|ORD1|LAB1|BMP^Basic metabolic panel\r\
OBX|1|NM|2823-3^Potassium||4.1|mmol/L|3.5-5.1|N|||F\r\
OBX|2|NM|2345-7^Glucose||162|mg/dL|70-99|H|||F\r\
NTE|1||Fasting \\F\\ morning draw\\.br\\second line\r";

    #[test]
    fn a_birth_date_with_other_letters_is_left_as_it_is() {
        // byte 8 falls inside the last letter
        let (_, _, v, _) =
            read("MSH|^~\\&|A|B|C|D|20261222||ADT^A01|1|P|2.5.1\rPID|1||9||X^Y||1958031\u{e9}\r");
        assert!(v.iter().any(|(_, x)| x == "1958031\u{e9}"), "{v:?}");
    }

    #[test]
    fn reads_fields_names_and_results() {
        let (plain, t, v, d) = read(ORU);
        let get = |k: &str| v.iter().find(|(a, _)| a == k).map(|x| x.1.clone());
        assert_eq!(d.as_deref(), Some("HL7 v2 ORU^R01 message"));
        assert_eq!(get("patient name").as_deref(), Some("Example, Alice"));
        assert_eq!(get("mrn").as_deref(), Some("MRN-000101"));
        assert_eq!(get("birth date").as_deref(), Some("1958-03-14"));
        assert_eq!(get("location").as_deref(), Some("4W 412 1"));
        assert_eq!(get("PID-5").as_deref(), Some("Example^Alice"));
        assert_eq!(get("OBX(2)-5").as_deref(), Some("162"));
        assert_eq!(get("OBX-3.2").as_deref(), Some("Potassium"));
        assert_eq!(get("MSH-10").as_deref(), Some("MSG00001"));
        assert_eq!(
            get("NTE-3").as_deref(),
            Some("Fasting | morning draw\nsecond line")
        );
        assert_eq!(
            t[0].rows[1],
            vec!["Glucose", "162", "mg/dL", "70-99", "H", "F"]
        );
        assert!(plain.contains("Fasting | morning draw"));
        assert!(validate(ORU).is_empty(), "{:?}", validate(ORU));
        let bad = ORU.replace("MSG00001", "").replace("PV1|", "P1|");
        let p = validate(&bad);
        assert!(p.iter().any(|x| x.contains("MSH-10")), "{p:?}");
        assert!(p.iter().any(|x| x.contains("not a segment name")), "{p:?}");
        assert!(!validate("PID|1").is_empty());
    }

    #[test]
    fn fills_with_escapes() {
        let t = "MSH|^~\\&|A|B|C|D|20261222||ADT^A01|{{id}}|P|2.5.1\nPID|1||{{mrn}}||{{family}}^{{given}}\n";
        let v = super::super::values([
            ("id", "X1"),
            ("mrn", "MRN-1"),
            ("family", "O|Brien"),
            ("given", "Ann^Marie"),
        ]);
        let (out, r) = fill(t, &v);
        assert!(r.missing.is_empty());
        assert!(
            out.contains("PID|1||MRN-1||O\\F\\Brien^Ann\\S\\Marie\r"),
            "{out:?}"
        );
        let (_, _, vals, _) = read(&out);
        let get = |k: &str| vals.iter().find(|(a, _)| a == k).map(|x| x.1.clone());
        assert_eq!(get("PID-5.1").as_deref(), Some("O|Brien"));
        assert_eq!(get("PID-5.2").as_deref(), Some("Ann^Marie"));
    }
}
