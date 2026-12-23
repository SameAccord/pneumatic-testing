//! A small XML tree for the parts of Word and Excel files: read a part, change it, write it
//! back with everything else (namespaces, unknown elements, attributes) left as it was.
//!
//! Names keep their prefix (`w:p`, `x:c`); [`Element::is`] compares the local part only, so a
//! file that uses another prefix for the same namespace still works.

use anyhow::{Context, Result, bail};
use quick_xml::Reader;
use quick_xml::events::Event;

#[derive(Debug, Clone, PartialEq)]
pub enum Node {
    Element(Element),
    Text(String),
    /// written back exactly as read: comments, CDATA, processing instructions
    Raw(String),
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Element {
    pub name: String,
    pub attrs: Vec<(String, String)>,
    pub children: Vec<Node>,
}

/// A parsed part: its XML declaration (if any) and the root element.
#[derive(Debug, Clone, PartialEq)]
pub struct Doc {
    pub decl: Option<String>,
    pub root: Element,
}

/// The local part of a name: `w:t` is `t`.
pub fn local(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

impl Element {
    pub fn new(name: &str) -> Self {
        Element {
            name: name.to_string(),
            ..Default::default()
        }
    }
    /// Same local name (prefix ignored).
    pub fn is(&self, local_name: &str) -> bool {
        local(&self.name) == local_name
    }
    /// The prefix with its colon (`w:`), or nothing.
    pub fn prefix(&self) -> &str {
        match self.name.rfind(':') {
            Some(i) => &self.name[..=i],
            None => "",
        }
    }
    /// An attribute by its local name (`r:id` and `id` are both `id`) or full name.
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k == name)
            .or_else(|| self.attrs.iter().find(|(k, _)| local(k) == name))
            .map(|(_, v)| v.as_str())
    }
    pub fn set_attr(&mut self, name: &str, value: &str) {
        match self.attrs.iter_mut().find(|(k, _)| k == name) {
            Some(a) => a.1 = value.to_string(),
            None => self.attrs.push((name.to_string(), value.to_string())),
        }
    }
    pub fn remove_attr(&mut self, name: &str) {
        self.attrs.retain(|(k, _)| k != name);
    }
    pub fn elements(&self) -> impl Iterator<Item = &Element> {
        self.children.iter().filter_map(|n| match n {
            Node::Element(e) => Some(e),
            _ => None,
        })
    }
    pub fn elements_mut(&mut self) -> impl Iterator<Item = &mut Element> {
        self.children.iter_mut().filter_map(|n| match n {
            Node::Element(e) => Some(e),
            _ => None,
        })
    }
    /// The first child element with this local name.
    pub fn child(&self, local_name: &str) -> Option<&Element> {
        self.elements().find(|e| e.is(local_name))
    }
    pub fn child_mut(&mut self, local_name: &str) -> Option<&mut Element> {
        self.elements_mut().find(|e| e.is(local_name))
    }
    /// Every element below this one (depth first, document order) with this local name.
    pub fn descendants<'a>(&'a self, local_name: &'a str) -> Vec<&'a Element> {
        let mut out = Vec::new();
        fn walk<'a>(e: &'a Element, n: &str, out: &mut Vec<&'a Element>) {
            for c in e.elements() {
                if c.is(n) {
                    out.push(c);
                }
                walk(c, n, out);
            }
        }
        walk(self, local_name, &mut out);
        out
    }
    /// The text directly inside (not in child elements).
    pub fn own_text(&self) -> String {
        self.children
            .iter()
            .filter_map(|n| match n {
                Node::Text(t) => Some(t.as_str()),
                _ => None,
            })
            .collect()
    }
    /// Replace the content with one text node.
    pub fn set_text(&mut self, text: &str) {
        self.children = vec![Node::Text(text.to_string())];
    }
}

pub(crate) fn unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        match after.find(';') {
            Some(j) if j <= 10 => {
                match entity(&after[..j]) {
                    Some(c) => out.push(c),
                    None => out.push_str(&rest[i..i + j + 2]),
                }
                rest = &after[j + 1..];
            }
            _ => {
                out.push('&');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

pub(crate) fn entity(name: &str) -> Option<char> {
    match name {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        n if n.starts_with("#x") || n.starts_with("#X") => u32::from_str_radix(&n[2..], 16)
            .ok()
            .and_then(char::from_u32),
        n if n.starts_with('#') => n[1..].parse().ok().and_then(char::from_u32),
        _ => None,
    }
}

fn start(e: &quick_xml::events::BytesStart<'_>) -> Result<Element> {
    let name = AsRef::<str>::as_ref(&e.name()).to_string();
    let mut attrs = Vec::new();
    for a in e.attributes().with_checks(false) {
        let a = a.context("a bad attribute")?;
        let k = AsRef::<str>::as_ref(&a.key).to_string();
        attrs.push((k, unescape(&a.value)));
    }
    Ok(Element {
        name,
        attrs,
        children: Vec::new(),
    })
}

/// Deepest nesting read. Office parts and clinical documents stay far below this; a file that
/// goes deeper is refused rather than risk running out of stack on it.
pub const MAX_DEPTH: usize = 256;

/// Read a part. Fails on text that is not UTF-8 XML.
pub fn parse(bytes: &[u8]) -> Result<Doc> {
    // UTF-8 as Office writes it; UTF-16 and Latin-1 / Windows-1252 as older systems write
    // clinical XML (the declaration's encoding is not trusted: the bytes say what they are)
    let decoded = super::decode_text(bytes);
    let text = decoded.trim_start_matches('\u{feff}');
    let mut r = Reader::from_str(text);
    r.config_mut().trim_text(false);
    let mut decl = None;
    let mut stack: Vec<Element> = Vec::new();
    let mut root: Option<Element> = None;
    let push = |stack: &mut Vec<Element>, n: Node| -> Result<()> {
        match stack.last_mut() {
            Some(p) => {
                // join neighbouring text (entities arrive as their own events)
                if let (Node::Text(t), Some(Node::Text(prev))) = (&n, p.children.last_mut()) {
                    prev.push_str(t);
                } else {
                    p.children.push(n);
                }
                Ok(())
            }
            None => Ok(()),
        }
    };
    loop {
        match r.read_event().context("reading XML")? {
            Event::Decl(d) => decl = Some(format!("<?{}?>", &*d)),
            Event::Start(e) => {
                if stack.len() >= MAX_DEPTH {
                    bail!("the XML nests deeper than {MAX_DEPTH} elements");
                }
                stack.push(start(&e)?)
            }
            Event::Empty(e) => {
                let el = start(&e)?;
                if stack.is_empty() {
                    root = Some(el);
                } else {
                    push(&mut stack, Node::Element(el))?;
                }
            }
            Event::End(_) => {
                let el = stack.pop().context("an end tag with no start")?;
                if stack.is_empty() {
                    root = Some(el);
                } else {
                    push(&mut stack, Node::Element(el))?;
                }
            }
            Event::Text(t) => push(&mut stack, Node::Text(unescape(&t.into_inner())))?,
            Event::GeneralRef(g) => {
                let raw: &str = &g;
                let c = entity(raw).or_else(|| g.resolve_char_ref().ok().flatten());
                let s = match c {
                    Some(c) => c.to_string(),
                    None => format!("&{raw};"),
                };
                push(&mut stack, Node::Text(s))?
            }
            Event::CData(c) => push(
                &mut stack,
                Node::Raw(format!("<![CDATA[{}]]>", c.into_inner())),
            )?,
            Event::Comment(c) => push(&mut stack, Node::Raw(format!("<!--{}-->", &*c)))?,
            Event::PI(p) => push(&mut stack, Node::Raw(format!("<?{}?>", &*p)))?,
            // `<!DOCTYPE note SYSTEM "note.dtd">` only names a DTD, which is never fetched; an
            // internal subset can declare entities (the "billion laughs", or a file read
            // through an external entity), so a file with one is refused
            Event::DocType(d) => {
                if d.contains('[') {
                    bail!(
                        "the XML declares its own entities (a DOCTYPE with [...]), which this does \
                         not read: they can expand to gigabytes or pull in other files"
                    );
                }
            }
            Event::Eof => break,
        }
    }
    if !stack.is_empty() {
        bail!("the XML ends inside <{}>", stack[stack.len() - 1].name);
    }
    Ok(Doc {
        decl,
        root: root.context("the XML has no root element")?,
    })
}

fn escape_into(out: &mut String, s: &str, attr: bool) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' if attr => out.push_str("&quot;"),
            '\n' if attr => out.push_str("&#10;"),
            '\r' => out.push_str("&#13;"),
            '\t' if attr => out.push_str("&#9;"),
            // characters XML 1.0 does not allow at all
            c if (c as u32) < 0x20 && !matches!(c, '\n' | '\t') => {}
            c => out.push(c),
        }
    }
}

fn write_el(out: &mut String, e: &Element) {
    out.push('<');
    out.push_str(&e.name);
    for (k, v) in &e.attrs {
        out.push(' ');
        out.push_str(k);
        out.push_str("=\"");
        escape_into(out, v, true);
        out.push('"');
    }
    if e.children.is_empty() {
        out.push_str("/>");
        return;
    }
    out.push('>');
    for c in &e.children {
        match c {
            Node::Element(e) => write_el(out, e),
            Node::Text(t) => escape_into(out, t, false),
            Node::Raw(r) => out.push_str(r),
        }
    }
    out.push_str("</");
    out.push_str(&e.name);
    out.push('>');
}

impl Doc {
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = String::new();
        if let Some(d) = &self.decl {
            out.push_str(d);
            out.push_str("\r\n");
        }
        write_el(&mut out, &self.root);
        out.into_bytes()
    }
}

/// Escape text for XML written by hand.
pub fn escape(s: &str) -> String {
    let mut out = String::new();
    escape_into(&mut out, s, true);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_keeps_everything() {
        let src = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="urn:w" a="1 &amp; &quot;2&quot;"><!-- c --><w:body><w:p><w:r><w:t xml:space="preserve"> Tom &amp; Jerry &lt;3 &#233;&#x263A; </w:t></w:r></w:p><w:sectPr/></w:body></w:document>"#;
        let d = parse(src.as_bytes()).unwrap();
        assert_eq!(d.root.attr("a"), Some(r#"1 & "2""#));
        let t = d.root.descendants("t");
        assert_eq!(t[0].own_text(), " Tom & Jerry <3 é☺ ");
        let back = String::from_utf8(d.to_bytes()).unwrap();
        let again = parse(back.as_bytes()).unwrap();
        assert_eq!(again, d);
        assert!(back.contains("<!-- c -->"), "{back}");
        assert!(back.contains("<w:sectPr/>"), "{back}");
    }

    #[test]
    fn local_names_and_bad_xml() {
        let d = parse(b"<x:a xmlns:x='u'><x:b r:id='7'/></x:a>").unwrap();
        assert!(d.root.is("a"));
        assert_eq!(d.root.child("b").unwrap().attr("id"), Some("7"));
        assert!(parse(b"<a><b></a>").is_err());
        assert!(parse(b"<!DOCTYPE x [<!ENTITY e 'boom'>]><a>&e;</a>").is_err());
        assert!(parse(&[0xff, 0xfe, 0x3c, 0]).is_err());
    }
}
