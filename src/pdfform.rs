//! PDF forms (AcroForm): read the fields and their values, and fill them.
//!
//! Filling sets each field's value and asks the viewer to draw the fields again
//! (`NeedAppearances`); text fields lose their old picture so no stale value shows. Adobe
//! Acrobat and Reader, Chrome, Edge and most viewers draw the new values; a few minimal
//! viewers show text fields blank until clicked. Check boxes and radio buttons switch to
//! their "on" picture, which the form already has. Signature fields are never touched.
//! XFA forms (Adobe LiveCycle) are not filled.

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail};
use lopdf::{Dictionary, Document, Object, ObjectId};

/// One field: full name (`patient.name` for nested fields), kind and value.
#[derive(Debug, Clone, PartialEq)]
pub struct Field {
    pub name: String,
    /// `text`, `checkbox`, `radio`, `choice`, `signature` or `button`
    pub kind: String,
    pub value: String,
    id: ObjectId,
    widgets: Vec<ObjectId>,
}

fn norm(s: &str) -> String {
    s.replace('_', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn load(bytes: &[u8]) -> Result<Document> {
    let mut doc = Document::load_mem(bytes).context("reading the PDF")?;
    if doc.is_encrypted() && doc.decrypt("").is_err() {
        bail!("the PDF is password-protected");
    }
    Ok(doc)
}

fn deref<'a>(doc: &'a Document, o: &'a Object) -> &'a Object {
    doc.dereference(o).map(|(_, o)| o).unwrap_or(o)
}

fn text_of(doc: &Document, o: &Object) -> String {
    match deref(doc, o) {
        Object::Name(n) => String::from_utf8_lossy(n).to_string(),
        o => lopdf::decode_text_string(o).unwrap_or_default(),
    }
}

fn fields_of(doc: &Document) -> Vec<Field> {
    let mut out = Vec::new();
    let Ok(cat) = doc.catalog() else { return out };
    let Ok(form) = cat.get(b"AcroForm") else {
        return out;
    };
    let Ok(form) = deref(doc, form).as_dict() else {
        return out;
    };
    let Ok(list) = form.get(b"Fields") else {
        return out;
    };
    let Ok(list) = deref(doc, list).as_array() else {
        return out;
    };
    for f in list {
        if let Ok(id) = f.as_reference() {
            walk(doc, id, "", None, &mut out, 0);
        }
    }
    out
}

fn walk(
    doc: &Document,
    id: ObjectId,
    parent: &str,
    inherited_ft: Option<Vec<u8>>,
    out: &mut Vec<Field>,
    depth: usize,
) {
    if depth > 30 {
        return;
    }
    let Ok(d) = doc.get_dictionary(id) else {
        return;
    };
    let partial = d.get(b"T").map(|t| text_of(doc, t)).unwrap_or_default();
    let name = match (parent.is_empty(), partial.is_empty()) {
        (true, _) => partial.clone(),
        (false, true) => parent.to_string(),
        (false, false) => format!("{parent}.{partial}"),
    };
    let ft = d
        .get(b"FT")
        .ok()
        .and_then(|o| o.as_name().ok().map(|n| n.to_vec()))
        .or(inherited_ft);
    let kids: Vec<ObjectId> = d
        .get(b"Kids")
        .ok()
        .and_then(|k| deref(doc, k).as_array().ok())
        .map(|a| a.iter().filter_map(|k| k.as_reference().ok()).collect())
        .unwrap_or_default();
    let named_kids: Vec<ObjectId> = kids
        .iter()
        .copied()
        .filter(|k| doc.get_dictionary(*k).is_ok_and(|kd| kd.has(b"T")))
        .collect();
    if !named_kids.is_empty() {
        for k in named_kids {
            walk(doc, k, &name, ft.clone(), out, depth + 1);
        }
        return;
    }
    let flags = d.get(b"Ff").ok().and_then(|f| f.as_i64().ok()).unwrap_or(0);
    let kind = match ft.as_deref() {
        Some(b"Tx") => "text",
        Some(b"Btn") if flags & (1 << 16) != 0 => "button",
        Some(b"Btn") if flags & (1 << 15) != 0 => "radio",
        Some(b"Btn") => "checkbox",
        Some(b"Ch") => "choice",
        Some(b"Sig") => "signature",
        _ => "text",
    };
    let value = d.get(b"V").map(|v| text_of(doc, v)).unwrap_or_default();
    let value = if matches!(kind, "checkbox" | "radio") && value == "Off" {
        String::new()
    } else {
        value
    };
    let widgets = if kids.is_empty() { vec![id] } else { kids };
    if !name.is_empty() {
        out.push(Field {
            name,
            kind: kind.into(),
            value,
            id,
            widgets,
        });
    }
}

/// The form's fields in order: (full name, value). Check boxes read as their "on" name
/// (often `Yes`) or empty when off.
pub fn form_fields(bytes: &[u8]) -> Result<Vec<(String, String)>> {
    let doc = load(bytes)?;
    Ok(fields_of(&doc)
        .into_iter()
        .filter(|f| f.kind != "button")
        .map(|f| (f.name, f.value))
        .collect())
}

/// The fields with their kinds: (full name, kind, value).
pub fn form_field_kinds(bytes: &[u8]) -> Result<Vec<(String, String, String)>> {
    let doc = load(bytes)?;
    Ok(fields_of(&doc)
        .into_iter()
        .map(|f| (f.name, f.kind, f.value))
        .collect())
}

/// The "on" state names of a widget's appearances (`Yes`, `Choice1`...).
fn on_states(doc: &Document, widget: ObjectId) -> Vec<Vec<u8>> {
    let Ok(w) = doc.get_dictionary(widget) else {
        return Vec::new();
    };
    let Ok(ap) = w.get(b"AP").map(|a| deref(doc, a)) else {
        return Vec::new();
    };
    let Ok(ap) = ap.as_dict() else {
        return Vec::new();
    };
    let Ok(n) = ap.get(b"N").map(|n| deref(doc, n)) else {
        return Vec::new();
    };
    match n.as_dict() {
        Ok(n) => n
            .iter()
            .map(|(k, _)| k.clone())
            .filter(|k| k.as_slice() != b"Off")
            .collect(),
        Err(_) => Vec::new(),
    }
}

fn truthy(v: &str) -> bool {
    matches!(
        v.trim().to_lowercase().as_str(),
        "yes" | "y" | "true" | "on" | "x" | "1" | "checked" | "ticked"
    )
}

/// Fill a form: each field whose full name, or last part, matches a key in `values` (any
/// case and spacing) gets that value. Returns the new PDF, the fields filled and the fields
/// left as they were.
pub fn fill_form(
    bytes: &[u8],
    values: &BTreeMap<String, String>,
) -> Result<(Vec<u8>, Vec<String>, Vec<String>)> {
    let mut doc = load(bytes)?;
    let fields = fields_of(&doc);
    if fields.is_empty() {
        bail!(
            "the PDF has no form fields to fill (it is not a fillable form; to put values into \
             a document, use a Word template)"
        );
    }
    let vals: BTreeMap<String, &String> = values.iter().map(|(k, v)| (norm(k), v)).collect();
    let (mut filled, mut left) = (Vec::new(), Vec::new());
    for f in &fields {
        if matches!(f.kind.as_str(), "signature" | "button") {
            continue;
        }
        let last = f.name.rsplit('.').next().unwrap_or(&f.name);
        let Some(v) = vals.get(&norm(&f.name)).or_else(|| vals.get(&norm(last))) else {
            left.push(f.name.clone());
            continue;
        };
        match f.kind.as_str() {
            "checkbox" | "radio" => {
                // a radio group: the widget whose on-state is the value; a check box: on/off
                let mut chosen: Option<Vec<u8>> = None;
                for w in &f.widgets {
                    let states = on_states(&doc, *w);
                    let on = if f.kind == "radio" {
                        states
                            .iter()
                            .find(|s| norm(&String::from_utf8_lossy(s)) == norm(v))
                            .cloned()
                    } else if truthy(v) {
                        states.first().cloned()
                    } else {
                        None
                    };
                    let st = on.clone().unwrap_or_else(|| b"Off".to_vec());
                    if on.is_some() {
                        chosen = on;
                    }
                    if let Ok(wd) = doc.get_object_mut(*w).and_then(Object::as_dict_mut) {
                        wd.set("AS", Object::Name(st));
                    }
                }
                let v_name = chosen.unwrap_or_else(|| b"Off".to_vec());
                if f.kind == "radio" && v_name == b"Off" && !v.trim().is_empty() {
                    bail!("the choices of {} do not include {v:?}", f.name);
                }
                set(&mut doc, f.id, "V", Object::Name(v_name))?;
            }
            _ => {
                set(&mut doc, f.id, "V", lopdf::text_string(v))?;
                for w in &f.widgets {
                    if let Ok(wd) = doc.get_object_mut(*w).and_then(Object::as_dict_mut) {
                        wd.remove(b"AP");
                    }
                }
            }
        }
        filled.push(f.name.clone());
    }
    // viewers draw the fields again from their values
    let form_ref = doc.catalog()?.get(b"AcroForm")?.clone();
    let form: &mut Dictionary = match form_ref {
        Object::Reference(id) => doc.get_object_mut(id)?.as_dict_mut()?,
        _ => doc.catalog_mut()?.get_mut(b"AcroForm")?.as_dict_mut()?,
    };
    form.set("NeedAppearances", Object::Boolean(true));
    let mut out = Vec::new();
    doc.save_to(&mut out).context("writing the PDF")?;
    Ok((out, filled, left))
}

fn set(doc: &mut Document, id: ObjectId, key: &str, v: Object) -> Result<()> {
    doc.get_object_mut(id)?.as_dict_mut()?.set(key, v);
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::fmt::Write as _;

    /// A one-page form: text fields `patient.name` (nested) and `mrn`, a check box `consent`
    /// and a radio group `sex` (F/M).
    pub(crate) fn form_pdf() -> Vec<u8> {
        let objs = [
            "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R 6 0 R 7 0 R 9 0 R] >> >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Annots [5 0 R 6 0 R 7 0 R 10 0 R 11 0 R] >>",
            "<< /T (patient) /Kids [5 0 R] >>",
            "<< /T (name) /FT /Tx /Parent 4 0 R /Subtype /Widget /Rect [72 700 300 720] /V (old) /AP << /N 8 0 R >> >>",
            "<< /T (mrn) /FT /Tx /Subtype /Widget /Rect [72 660 300 680] >>",
            "<< /T (consent) /FT /Btn /Subtype /Widget /Rect [72 620 90 638] /V /Off /AS /Off /AP << /N << /Yes 8 0 R /Off 8 0 R >> >> >>",
            "<< /Length 0 >>\nstream\n\nendstream",
            "<< /T (sex) /FT /Btn /Ff 32768 /Kids [10 0 R 11 0 R] >>",
            "<< /Parent 9 0 R /Subtype /Widget /Rect [72 580 90 598] /AS /Off /AP << /N << /F 8 0 R /Off 8 0 R >> >> >>",
            "<< /Parent 9 0 R /Subtype /Widget /Rect [100 580 118 598] /AS /Off /AP << /N << /M 8 0 R /Off 8 0 R >> >> >>",
        ];
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offs = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            offs.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
        }
        let x = out.len();
        let mut t = format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1);
        for o in offs {
            let _ = writeln!(t, "{o:010} 00000 n ");
        }
        let _ = write!(
            t,
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n",
            objs.len() + 1
        );
        out.extend_from_slice(t.as_bytes());
        out
    }

    #[test]
    fn reads_and_fills_a_form() {
        let pdf = form_pdf();
        let f = form_fields(&pdf).unwrap();
        assert_eq!(
            f,
            vec![
                ("patient.name".into(), "old".into()),
                ("mrn".into(), String::new()),
                ("consent".into(), String::new()),
                ("sex".into(), String::new()),
            ]
        );
        let mut v = BTreeMap::new();
        v.insert("Name".to_string(), "Example, Alice".to_string());
        v.insert("consent".to_string(), "yes".to_string());
        v.insert("sex".to_string(), "F".to_string());
        v.insert("unrelated".to_string(), "x".to_string());
        let (out, filled, left) = fill_form(&pdf, &v).unwrap();
        assert_eq!(filled, vec!["patient.name", "consent", "sex"]);
        assert_eq!(left, vec!["mrn"]);
        let f = form_fields(&out).unwrap();
        assert_eq!(f[0].1, "Example, Alice");
        assert_eq!(f[2].1, "Yes");
        assert_eq!(f[3].1, "F");
        let doc = Document::load_mem(&out).unwrap();
        assert!(doc.get_dictionary((5, 0)).unwrap().get(b"AP").is_err());
        assert_eq!(
            doc.get_dictionary((10, 0))
                .unwrap()
                .get(b"AS")
                .unwrap()
                .as_name()
                .unwrap(),
            b"F"
        );
        v.insert("sex".to_string(), "X".to_string());
        assert!(
            fill_form(&pdf, &v)
                .unwrap_err()
                .to_string()
                .contains("do not include")
        );
        let plain = crate::pdf::testing::build(&crate::pdf::testing::Spec::default());
        assert!(
            fill_form(&plain, &v)
                .unwrap_err()
                .to_string()
                .contains("no form fields")
        );
    }
}
