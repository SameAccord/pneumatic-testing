//! Word documents (.docx): read the text, tables and "Label: value" lines, fill `{{name}}`
//! placeholders (also where Word split one into several pieces), repeat a table row per data
//! row, replace text, and write a new document holding a table.
//!
//! Filled text takes the formatting of the place where its placeholder starts. A value with
//! line breaks becomes line breaks in the document. Headers and footers are filled too.
//! Not handled: Word's own mail-merge fields (`MERGEFIELD`, shown as «Name»), text boxes drawn
//! as shapes in older formats, tracked changes (deleted text is left alone, inserted text is
//! read as normal text), and the old binary .doc.

use anyhow::{Context, Result, bail};

use super::pkg::Package;
use super::xml::{self, Doc, Element, Node};
use super::{FillReport, Table, Values};

/// An open Word document.
#[derive(Debug, Clone)]
pub struct Document {
    pkg: Package,
    /// the main part and its headers and footers, in that order
    parts: Vec<(String, Doc)>,
}

impl Document {
    pub fn read(bytes: &[u8]) -> Result<Document> {
        let pkg = Package::read(bytes)?;
        let main = pkg
            .rels("")
            .into_iter()
            .find(|(_, t, _)| t.ends_with("/officeDocument"))
            .map(|(_, _, p)| p)
            .unwrap_or_else(|| "word/document.xml".into());
        let doc = xml::parse(
            pkg.get(&main)
                .context("not a Word document (no document part)")?,
        )?;
        if !doc.root.is("document") {
            bail!("not a Word document (this looks like an Excel or PowerPoint file)");
        }
        let mut parts = vec![(main.clone(), doc)];
        for (_, ty, p) in pkg.rels(&main) {
            if (ty.ends_with("/header") || ty.ends_with("/footer"))
                && let Some(b) = pkg.get(&p)
            {
                parts.push((p, xml::parse(b)?));
            }
        }
        Ok(Document { pkg, parts })
    }

    fn body(&self) -> &Element {
        let root = &self.parts[0].1.root;
        root.child("body").unwrap_or(root)
    }

    /// Each paragraph's text, in order (tables' paragraphs included, headers and footers not).
    pub fn paragraphs(&self) -> Vec<String> {
        self.body()
            .descendants("p")
            .into_iter()
            .map(paragraph_text)
            .collect()
    }

    /// All text: the body (table cells separated by tabs, one row per line), then headers and
    /// footers.
    pub fn text(&self) -> String {
        let mut s = String::new();
        block_text(self.body(), &mut s);
        for (_, d) in &self.parts[1..] {
            block_text(&d.root, &mut s);
        }
        s
    }

    /// Tables, each with its first row as the header. Nested tables come after their parent.
    pub fn tables(&self) -> Vec<Table> {
        self.body()
            .descendants("tbl")
            .into_iter()
            .enumerate()
            .map(|(i, t)| {
                let mut rows: Vec<Vec<String>> = t
                    .elements()
                    .filter(|e| e.is("tr"))
                    .map(|tr| {
                        tr.elements()
                            .filter(|e| e.is("tc") || e.is("sdt"))
                            .flat_map(|c| {
                                if c.is("sdt") {
                                    c.descendants("tc")
                                        .into_iter()
                                        .map(cell_text)
                                        .collect::<Vec<_>>()
                                } else {
                                    vec![cell_text(c)]
                                }
                            })
                            .collect()
                    })
                    .collect();
                let headers = if rows.is_empty() {
                    Vec::new()
                } else {
                    rows.remove(0)
                };
                Table {
                    name: format!("Table {}", i + 1),
                    headers,
                    rows,
                }
            })
            .collect()
    }

    /// "Label: value" paragraphs and two-cell table rows (label, value).
    pub fn values(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        let text: String = self.paragraphs().join("\n");
        super::label_lines(&text, &mut out);
        super::label_rows(&self.tables(), &mut out);
        out
    }

    /// `{{...}}` placeholders in the document (body, headers, footers), each once.
    pub fn placeholders(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for (_, d) in &self.parts {
            for p in d.root.descendants("p") {
                for (_, _, k) in super::placeholders(&run_text(p)) {
                    if !out.contains(&k) {
                        out.push(k);
                    }
                }
            }
        }
        out
    }

    /// Fill placeholders from `values`, and repeat each table row that holds `{{row.x}}`
    /// placeholders once per entry of `rows` (its keys without `row.`; the row is removed
    /// when `rows` is empty). Placeholders with no value stay and are listed as missing.
    pub fn fill(&mut self, values: &Values, rows: &[Values]) -> Result<FillReport> {
        let mut report = FillReport::default();
        for (_, d) in &mut self.parts {
            report.rows_added += repeat_rows(&mut d.root, rows, &mut report);
            fill_all(&mut d.root, &mut |t| fill_edits(t, values, &mut report));
            split_breaks(&mut d.root);
        }
        Ok(report)
    }

    /// Replace every `find` with `with` (matched across Word's pieces, case as written).
    pub fn replace(&mut self, find: &str, with: &str) -> Result<usize> {
        if find.is_empty() {
            bail!("nothing to find");
        }
        let mut n = 0;
        for (_, d) in &mut self.parts {
            fill_all(&mut d.root, &mut |t| {
                let e: Vec<Edit> = t
                    .match_indices(find)
                    .map(|(i, m)| (i, i + m.len(), with.to_string()))
                    .collect();
                n += e.len();
                e
            });
            split_breaks(&mut d.root);
        }
        Ok(n)
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        let mut pkg = self.pkg.clone();
        for (part, d) in &self.parts {
            pkg.set(part, d.to_bytes());
        }
        pkg.to_bytes()
    }
}

/// A paragraph's text as shown: runs, tabs, line breaks.
fn paragraph_text(p: &Element) -> String {
    let mut s = String::new();
    fn walk(e: &Element, s: &mut String) {
        for c in e.elements() {
            match xml::local(&c.name) {
                "t" => s.push_str(&c.own_text()),
                "tab" if !e.is("tabs") => s.push('\t'),
                "br" | "cr" => s.push('\n'),
                "noBreakHyphen" => s.push('-'),
                // deleted text, field codes and nested paragraphs (text boxes) are not this
                // paragraph's text
                "del" | "instrText" | "delText" | "p" | "txbxContent" | "pPr" | "rPr" => {}
                _ => walk(c, s),
            }
        }
    }
    walk(p, &mut s);
    s
}

/// Only the `<w:t>` text of a paragraph (what placeholders are matched in).
fn run_text(p: &Element) -> String {
    let mut ts = Vec::new();
    collect_ts(p, &mut ts);
    ts.iter().map(|t| t.own_text()).collect()
}

fn collect_ts<'a>(e: &'a Element, out: &mut Vec<&'a Element>) {
    for c in e.elements() {
        if c.is("t") {
            out.push(c);
        } else if !(c.is("p") || c.is("txbxContent") || c.is("del")) {
            collect_ts(c, out);
        }
    }
}

fn collect_ts_mut<'a>(e: &'a mut Element, out: &mut Vec<&'a mut Element>) {
    for c in e.elements_mut() {
        if c.is("t") {
            out.push(c);
        } else if !(c.is("p") || c.is("txbxContent") || c.is("del")) {
            collect_ts_mut(c, out);
        }
    }
}

fn cell_text(tc: &Element) -> String {
    tc.elements()
        .filter(|e| e.is("p") || e.is("sdt"))
        .flat_map(|e| {
            if e.is("p") {
                vec![paragraph_text(e)]
            } else {
                e.descendants("p").into_iter().map(paragraph_text).collect()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

fn block_text(e: &Element, s: &mut String) {
    for c in e.elements() {
        if c.is("p") {
            s.push_str(&paragraph_text(c));
            s.push('\n');
        } else if c.is("tbl") {
            for tr in c.elements().filter(|e| e.is("tr")) {
                let cells: Vec<String> = tr
                    .descendants("tc")
                    .into_iter()
                    .map(|tc| cell_text(tc).replace('\n', " "))
                    .collect();
                s.push_str(&cells.join("\t"));
                s.push('\n');
            }
        } else if !c.is("sectPr") {
            block_text(c, s);
        }
    }
}

/// An edit of a paragraph's joined `<w:t>` text: replace bytes `start..end` with the text.
type Edit = (usize, usize, String);

/// Run `f` over every paragraph's joined `<w:t>` text and apply the edits it returns. Text
/// Word split into pieces stays in its pieces; an edit's new text goes into the piece where
/// the edit starts, and what it covers in later pieces is taken out of them.
fn fill_all(e: &mut Element, f: &mut dyn FnMut(&str) -> Vec<Edit>) {
    if e.is("p") {
        fill_paragraph(e, f);
    }
    for c in e.elements_mut() {
        fill_all(c, f);
    }
}

fn fill_paragraph(p: &mut Element, f: &mut dyn FnMut(&str) -> Vec<Edit>) {
    let mut ts = Vec::new();
    collect_ts_mut(p, &mut ts);
    if ts.is_empty() {
        return;
    }
    let mut pieces: Vec<String> = ts.iter().map(|t| t.own_text()).collect();
    let joined: String = pieces.concat();
    let mut edits = f(&joined);
    if edits.is_empty() {
        return;
    }
    edits.sort_by_key(|e| e.0);
    let before = pieces.clone();
    for (a, b, rep) in edits.into_iter().rev() {
        // the piece where the edit starts (an edit at the very end goes in the last piece)
        let mut off = 0;
        let mut i = pieces.len() - 1;
        for (k, pc) in pieces.iter().enumerate() {
            if a < off + pc.len() {
                i = k;
                break;
            }
            off += pc.len();
        }
        if i == pieces.len() - 1 && a >= off + pieces[i].len() {
            off = pieces[..i].iter().map(String::len).sum();
        }
        let local = a - off;
        let mut left = b - a;
        let take = left.min(pieces[i].len() - local);
        pieces[i] = format!("{}{rep}{}", &pieces[i][..local], &pieces[i][local + take..]);
        left -= take;
        let mut j = i + 1;
        while left > 0 && j < pieces.len() {
            let t = left.min(pieces[j].len());
            pieces[j] = pieces[j][t..].to_string();
            left -= t;
            j += 1;
        }
    }
    for (k, t) in ts.iter_mut().enumerate() {
        if pieces[k] != before[k] {
            let text = &pieces[k];
            t.set_text(text);
            if text != text.trim() || text.contains('\t') {
                t.set_attr("xml:space", "preserve");
            }
        }
    }
}

/// The edits that fill a text's placeholders (those with a value).
fn fill_edits(text: &str, values: &Values, report: &mut FillReport) -> Vec<Edit> {
    let mut out = Vec::new();
    for (a, b, k) in super::placeholders(text) {
        match values.get(&k) {
            Some(v) => {
                if !report.filled.contains(&k) {
                    report.filled.push(k);
                }
                out.push((a, b, v.clone()));
            }
            None => {
                if !report.missing.contains(&k) {
                    report.missing.push(k);
                }
            }
        }
    }
    out
}

/// `<w:t>` holding line breaks becomes `t, br, t...` in its run.
fn split_breaks(e: &mut Element) {
    let p = e.prefix().to_string();
    if e.is("r") {
        let mut i = 0;
        while i < e.children.len() {
            let split = match &e.children[i] {
                Node::Element(t) if t.is("t") && t.own_text().contains('\n') => Some(t.own_text()),
                _ => None,
            };
            if let Some(text) = split {
                let mut nodes = Vec::new();
                for (k, line) in text.replace("\r\n", "\n").split('\n').enumerate() {
                    if k > 0 {
                        nodes.push(Node::Element(Element::new(&format!("{p}br"))));
                    }
                    let mut t = Element::new(&format!("{p}t"));
                    t.set_attr("xml:space", "preserve");
                    t.set_text(line);
                    nodes.push(Node::Element(t));
                }
                let n = nodes.len();
                e.children.splice(i..=i, nodes);
                i += n;
            } else {
                i += 1;
            }
        }
        return;
    }
    for c in e.elements_mut() {
        split_breaks(c);
    }
}

/// Repeat rows holding `{{row.x}}` once per data row. Returns rows added.
fn repeat_rows(e: &mut Element, rows: &[Values], report: &mut FillReport) -> usize {
    let mut added = 0;
    let mut i = 0;
    while i < e.children.len() {
        let template = match &e.children[i] {
            Node::Element(tr) if tr.is("tr") => {
                let marks = tr
                    .descendants("p")
                    .iter()
                    .flat_map(|p| super::placeholders(&run_text(p)))
                    .any(|(_, _, k)| k.starts_with("row."));
                marks.then(|| tr.clone())
            }
            _ => None,
        };
        match template {
            Some(tr) => {
                let copies: Vec<Node> = rows
                    .iter()
                    .map(|r| {
                        let mut c = tr.clone();
                        let vals: Values = r
                            .iter()
                            .map(|(k, v)| (super::row_key(k), v.clone()))
                            .collect();
                        fill_all(&mut c, &mut |t| {
                            // only the row's own placeholders here; others are filled later
                            let mut local = FillReport::default();
                            let out = fill_edits(t, &vals, &mut local);
                            for k in local.filled {
                                if !report.filled.contains(&k) {
                                    report.filled.push(k);
                                }
                            }
                            for k in local.missing.into_iter().filter(|k| k.starts_with("row.")) {
                                if !report.missing.contains(&k) {
                                    report.missing.push(k);
                                }
                            }
                            out
                        });
                        Node::Element(c)
                    })
                    .collect();
                let n = copies.len();
                e.children.splice(i..=i, copies);
                added += n;
                i += n;
            }
            None => {
                if let Node::Element(c) = &mut e.children[i] {
                    added += repeat_rows(c, rows, report);
                }
                i += 1;
            }
        }
    }
    added
}

/// A new document holding a heading and a table (header row bold).
pub fn write_table(title: &str, headers: &[String], rows: &[Vec<String>]) -> Result<Vec<u8>> {
    const W: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
    const PR: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
    const DECL: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\r\n";
    let run = |t: &str, bold: bool| {
        let b = if bold { "<w:rPr><w:b/></w:rPr>" } else { "" };
        format!(
            "<w:r>{b}<w:t xml:space=\"preserve\">{}</w:t></w:r>",
            xml::escape(t)
        )
    };
    let border = "<w:tblBorders><w:top w:val=\"single\" w:sz=\"4\"/><w:left w:val=\"single\" w:sz=\"4\"/><w:bottom w:val=\"single\" w:sz=\"4\"/><w:right w:val=\"single\" w:sz=\"4\"/><w:insideH w:val=\"single\" w:sz=\"4\"/><w:insideV w:val=\"single\" w:sz=\"4\"/></w:tblBorders>";
    let mut body = String::new();
    if !title.trim().is_empty() {
        body.push_str(&format!(
            "<w:p><w:pPr><w:spacing w:after=\"200\"/></w:pPr>{}</w:p>",
            run(title, true)
        ));
    }
    body.push_str(&format!(
        "<w:tbl><w:tblPr><w:tblW w:w=\"0\" w:type=\"auto\"/>{border}</w:tblPr>"
    ));
    for (i, r) in std::iter::once(headers)
        .chain(rows.iter().map(|r| r.as_slice()))
        .enumerate()
    {
        body.push_str("<w:tr>");
        for v in r {
            let lines: Vec<String> = v.split('\n').map(|l| run(l, i == 0)).collect();
            body.push_str(&format!(
                "<w:tc><w:p>{}</w:p></w:tc>",
                lines.join("<w:r><w:br/></w:r>")
            ));
        }
        body.push_str("</w:tr>");
    }
    body.push_str("</w:tbl><w:p/>");
    let mut pkg = Package::new_empty();
    pkg.set("[Content_Types].xml", format!("{DECL}<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"><Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/><Default Extension=\"xml\" ContentType=\"application/xml\"/><Override PartName=\"/word/document.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml\"/></Types>").into_bytes());
    pkg.set("_rels/.rels", format!("{DECL}<Relationships xmlns=\"{PR}\"><Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"word/document.xml\"/></Relationships>").into_bytes());
    pkg.set(
        "word/document.xml",
        format!(
            "{DECL}<w:document xmlns:w=\"{W}\"><w:body>{body}<w:sectPr/></w:body></w:document>"
        )
        .into_bytes(),
    );
    pkg.to_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";

    /// A document from body XML, as Word lays it out (pieces split mid-placeholder).
    fn doc(body: &str) -> Vec<u8> {
        let mut pkg = Package::new_empty();
        pkg.set("[Content_Types].xml", b"<Types/>".to_vec());
        pkg.set("_rels/.rels", b"<Relationships><Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"word/document.xml\"/></Relationships>".to_vec());
        pkg.set("word/_rels/document.xml.rels", b"<Relationships><Relationship Id=\"rId5\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/footer\" Target=\"footer1.xml\"/></Relationships>".to_vec());
        pkg.set(
            "word/document.xml",
            format!("<w:document xmlns:w=\"{W}\"><w:body>{body}<w:sectPr/></w:body></w:document>")
                .into_bytes(),
        );
        pkg.set(
            "word/footer1.xml",
            format!("<w:ftr xmlns:w=\"{W}\"><w:p><w:r><w:t>Printed for {{{{name}}}}</w:t></w:r></w:p></w:ftr>").into_bytes(),
        );
        pkg.to_bytes().unwrap()
    }

    #[test]
    fn fills_split_placeholders_keeping_format() {
        let b = doc(concat!(
            r#"<w:p><w:r><w:rPr><w:b/></w:rPr><w:t>Dear {{</w:t></w:r><w:proofErr w:type="spellStart"/>"#,
            r#"<w:r><w:t>Patient</w:t></w:r><w:r><w:t xml:space="preserve"> Name}}, </w:t></w:r>"#,
            r#"<w:r><w:t>your result: {{lab.K}} mmol/L</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Notes: {{notes}}</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>{{nope}}</w:t></w:r></w:p>"#,
        ));
        let mut d = Document::read(&b).unwrap();
        assert_eq!(
            d.placeholders(),
            vec!["patient name", "lab.k", "notes", "nope", "name"]
        );
        let v = super::super::values([
            ("patient name", "Example, Alice"),
            ("lab.k", "4.1"),
            ("notes", "line one\nline two"),
            ("name", "A. Example"),
        ]);
        let r = d.fill(&v, &[]).unwrap();
        assert_eq!(r.missing, vec!["nope"]);
        let again = Document::read(&d.to_bytes().unwrap()).unwrap();
        let p = again.paragraphs();
        assert_eq!(p[0], "Dear Example, Alice, your result: 4.1 mmol/L");
        assert_eq!(p[1], "Notes: line one\nline two");
        assert!(again.text().contains("Printed for A. Example"));
        // the filled name sits in the bold run where the placeholder started
        let x = String::from_utf8(again.pkg.get("word/document.xml").unwrap().to_vec()).unwrap();
        assert!(
            x.contains("<w:b/></w:rPr><w:t>Dear Example, Alice</w:t>"),
            "{x}"
        );
        assert_eq!(again.placeholders(), vec!["nope"]);
    }

    #[test]
    fn repeats_table_rows_and_reads_tables() {
        let b = doc(concat!(
            "<w:tbl><w:tr><w:tc><w:p><w:r><w:t>Name</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>Room</w:t></w:r></w:p></w:tc></w:tr>",
            "<w:tr><w:tc><w:p><w:r><w:t>{{row.</w:t></w:r><w:r><w:t>name}}</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>{{row.room}}</w:t></w:r></w:p></w:tc></w:tr></w:tbl>",
            "<w:p><w:r><w:t>Unit: </w:t></w:r><w:r><w:t>4 West</w:t></w:r></w:p>",
            "<w:tbl><w:tr><w:tc><w:p><w:r><w:t>Attending:</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>Dr. Demo</w:t></w:r></w:p></w:tc></w:tr></w:tbl>",
        ));
        let mut d = Document::read(&b).unwrap();
        let rows = vec![
            super::super::values([("Name", "Example, Alice"), ("Room", "12")]),
            super::super::values([("Name", "Sample, Bruno"), ("Room", "14")]),
        ];
        let r = d
            .fill(&super::super::values([("name", "x")]), &rows)
            .unwrap();
        assert_eq!(r.rows_added, 2);
        let t = d.tables();
        assert_eq!(t[0].headers, vec!["Name", "Room"]);
        assert_eq!(
            t[0].rows,
            vec![vec!["Example, Alice", "12"], vec!["Sample, Bruno", "14"]]
        );
        let vals = d.values();
        assert!(vals.contains(&("Unit".into(), "4 West".into())), "{vals:?}");
        assert!(
            vals.contains(&("Attending".into(), "Dr. Demo".into())),
            "{vals:?}"
        );
        // no rows: the template row goes
        let mut d2 = Document::read(&b).unwrap();
        d2.fill(&Values::new(), &[]).unwrap();
        assert!(d2.tables()[0].rows.is_empty());
    }

    #[test]
    fn replaces_across_pieces_and_writes_a_table() {
        let b = doc(
            r#"<w:p><w:r><w:t>Discharge to ho</w:t></w:r><w:r><w:t>me today. Home is safe.</w:t></w:r></w:p>"#,
        );
        let mut d = Document::read(&b).unwrap();
        assert_eq!(d.replace("home", "rehab").unwrap(), 1);
        assert_eq!(d.paragraphs()[0], "Discharge to rehab today. Home is safe.");
        let t = write_table(
            "Census",
            &["Name".into(), "Room".into()],
            &[vec!["Example & Co".into(), "12".into()]],
        )
        .unwrap();
        let d = Document::read(&t).unwrap();
        assert_eq!(d.paragraphs()[0], "Census");
        assert_eq!(d.tables()[0].rows, vec![vec!["Example & Co", "12"]]);
        assert!(Document::read(&super::super::xlsx::write_table("s", &[], &[]).unwrap()).is_err());
    }
}
