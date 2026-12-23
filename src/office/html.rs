//! HTML files (.html, .htm): saved reports and exports. Read leniently, the way a browser
//! does (tags left open are fine): the text as shown, tables, and labelled values (`<dt>` and
//! `<dd>`, two-cell table rows, "Label: value" lines). Scripts and styles are not text.
//! Placeholders are filled with the values escaped for HTML.

use super::{FillReport, Table, Values, label_lines};

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    /// tag name (lower case), closing, the tag as written
    Tag(String, bool),
    Text(String),
}

/// `&amp;`, `&nbsp;`, `&#233;` and the like.
pub fn unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let end = after.bytes().take(11).position(|b| b == b';');
        let ch = end.and_then(|j| {
            let n = &after[..j];
            match n {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" | "#39" => Some('\''),
                "nbsp" => Some(' '),
                "ndash" => Some('-'),
                "mdash" => Some('-'),
                "copy" => Some('\u{a9}'),
                n if n.starts_with("#x") || n.starts_with("#X") => u32::from_str_radix(&n[2..], 16)
                    .ok()
                    .and_then(char::from_u32),
                n if n.starts_with('#') => n[1..].parse().ok().and_then(char::from_u32),
                _ => None,
            }
        });
        match (ch, end) {
            (Some(c), Some(j)) => {
                out.push(c);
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

pub fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn tokens(html: &str) -> Vec<Tok> {
    let mut out = Vec::new();
    let mut rest = html;
    while !rest.is_empty() {
        match rest.find('<') {
            None => {
                out.push(Tok::Text(rest.to_string()));
                break;
            }
            Some(i) => {
                if i > 0 {
                    out.push(Tok::Text(rest[..i].to_string()));
                }
                let tag = &rest[i..];
                if let Some(c) = tag.strip_prefix("<!--") {
                    rest = match c.find("-->") {
                        Some(j) => &c[j + 3..],
                        None => "",
                    };
                    continue;
                }
                let Some(end) = tag.find('>') else {
                    out.push(Tok::Text(tag.to_string()));
                    break;
                };
                let inner = &tag[1..end];
                rest = &tag[end + 1..];
                if inner.starts_with('!') || inner.starts_with('?') {
                    continue;
                }
                let closing = inner.starts_with('/');
                let name: String = inner
                    .trim_start_matches('/')
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric())
                    .collect::<String>()
                    .to_ascii_lowercase();
                if name.is_empty() {
                    out.push(Tok::Text(tag[..end + 1].to_string()));
                    continue;
                }
                // script and style hold no text a reader sees
                if !closing && (name == "script" || name == "style") {
                    let close = format!("</{name}");
                    let at = rest
                        .as_bytes()
                        .windows(close.len())
                        .position(|w| w.eq_ignore_ascii_case(close.as_bytes()));
                    rest = match at {
                        Some(j) => {
                            let r = &rest[j..];
                            r.find('>').map(|k| &r[k + 1..]).unwrap_or("")
                        }
                        None => "",
                    };
                    continue;
                }
                out.push(Tok::Tag(name, closing));
            }
        }
    }
    out
}

const BLOCK: [&str; 22] = [
    "p", "div", "br", "tr", "li", "h1", "h2", "h3", "h4", "h5", "h6", "table", "dt", "dd", "ul",
    "ol", "section", "article", "header", "footer", "caption", "hr",
];

/// The text as shown: blocks on their own lines, table cells separated by tabs.
pub fn text(html: &str) -> String {
    let mut out = String::new();
    let mut cell_started = false;
    for t in tokens(html) {
        match t {
            Tok::Text(s) => {
                let s = unescape(&s);
                let s: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
                if !s.is_empty() {
                    if !out.is_empty() && !out.ends_with(['\n', '\t', ' ']) {
                        out.push(' ');
                    }
                    out.push_str(&s);
                }
            }
            Tok::Tag(n, closing) => {
                if (n == "td" || n == "th") && !closing {
                    if cell_started && !out.ends_with('\n') {
                        out.push('\t');
                    }
                    cell_started = true;
                } else if n == "tr" {
                    cell_started = false;
                    if !out.ends_with('\n') && !out.is_empty() {
                        out.push('\n');
                    }
                } else if BLOCK.contains(&n.as_str()) && !out.ends_with('\n') && !out.is_empty() {
                    out.push('\n');
                }
            }
        }
    }
    out.lines()
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// The tables: the header is a row of `<th>` (or `<thead>`), else the first row. Named by
/// `<caption>`, else the heading above, else `Table 2`.
pub fn tables(html: &str) -> Vec<Table> {
    let mut out = Vec::new();
    // a stack of tables being read: (rows, header row index, caption)
    struct Open {
        rows: Vec<(Vec<String>, bool)>,
        caption: String,
        in_caption: bool,
        in_head: bool,
    }
    let mut stack: Vec<Open> = Vec::new();
    let mut heading = String::new();
    let mut in_heading = false;
    let mut cell: Option<(String, bool)> = None;
    let mut names: Vec<String> = Vec::new();
    for t in tokens(html) {
        match t {
            Tok::Text(s) => {
                let s = unescape(&s);
                if let Some((c, _)) = cell.as_mut() {
                    c.push_str(&s);
                } else if let Some(o) = stack.last_mut().filter(|o| o.in_caption) {
                    o.caption.push_str(&s);
                } else if in_heading {
                    heading.push_str(&s);
                }
            }
            Tok::Tag(n, closing) => match (n.as_str(), closing) {
                ("h1" | "h2" | "h3" | "h4" | "h5" | "h6", false) => {
                    heading.clear();
                    in_heading = true;
                }
                ("h1" | "h2" | "h3" | "h4" | "h5" | "h6", true) => in_heading = false,
                ("table", false) => stack.push(Open {
                    rows: Vec::new(),
                    caption: String::new(),
                    in_caption: false,
                    in_head: false,
                }),
                ("caption", c) => {
                    if let Some(o) = stack.last_mut() {
                        o.in_caption = !c;
                    }
                }
                ("thead", c) => {
                    if let Some(o) = stack.last_mut() {
                        o.in_head = !c;
                    }
                }
                ("tr", false) => {
                    // a cell left open ends with its row
                    if let Some((c, _)) = cell.take()
                        && let Some(o) = stack.last_mut()
                        && let Some(r) = o.rows.last_mut()
                    {
                        r.0.push(clean(&c));
                    }
                    if let Some(o) = stack.last_mut() {
                        let head = o.in_head;
                        o.rows.push((Vec::new(), head));
                    }
                }
                ("td" | "th", false) => {
                    if let Some((c, th)) = cell.take()
                        && let Some(o) = stack.last_mut()
                        && let Some(r) = o.rows.last_mut()
                    {
                        r.0.push(clean(&c));
                        r.1 &= th;
                    }
                    cell = Some((String::new(), n == "th"));
                }
                ("td" | "th", true) | ("tr", true) => {
                    if let Some((c, th)) = cell.take()
                        && let Some(o) = stack.last_mut()
                    {
                        if o.rows.is_empty() {
                            o.rows.push((Vec::new(), true));
                        }
                        let r = o.rows.last_mut().expect("pushed");
                        r.0.push(clean(&c));
                        r.1 &= th;
                    }
                }
                ("br", _) => {
                    if let Some((c, _)) = cell.as_mut() {
                        c.push('\n');
                    }
                }
                ("table", true) => {
                    if let Some((c, _)) = cell.take()
                        && let Some(o) = stack.last_mut()
                        && let Some(r) = o.rows.last_mut()
                    {
                        r.0.push(clean(&c));
                    }
                    if let Some(o) = stack.pop() {
                        let mut rows: Vec<(Vec<String>, bool)> =
                            o.rows.into_iter().filter(|r| !r.0.is_empty()).collect();
                        if rows.is_empty() {
                            continue;
                        }
                        let headers = rows.remove(0).0;
                        let name = [o.caption.trim().to_string(), heading.trim().to_string()]
                            .into_iter()
                            .find(|n| !n.is_empty() && !names.contains(n))
                            .unwrap_or_else(|| format!("Table {}", out.len() + 1));
                        names.push(name.clone());
                        out.push(Table {
                            name,
                            headers,
                            rows: rows.into_iter().map(|r| r.0).collect(),
                        });
                    }
                }
                _ => {}
            },
        }
    }
    out
}

fn clean(s: &str) -> String {
    s.lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// `<dt>`/`<dd>` pairs, two-cell table rows and "Label: value" lines.
pub fn values(html: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let (mut dt, mut cur, mut in_dt, mut in_dd) = (String::new(), String::new(), false, false);
    for t in tokens(html) {
        match t {
            Tok::Text(s) => {
                if in_dt || in_dd {
                    cur.push_str(&unescape(&s));
                }
            }
            Tok::Tag(n, closing) => match (n.as_str(), closing) {
                ("dt", false) => {
                    in_dt = true;
                    cur.clear();
                }
                ("dt", true) => {
                    in_dt = false;
                    dt = clean(&cur).trim_end_matches(':').to_string();
                }
                ("dd", false) => {
                    in_dd = true;
                    cur.clear();
                }
                ("dd", true) | ("dl", true) => {
                    if in_dd && !dt.is_empty() {
                        out.push((dt.clone(), clean(&cur)));
                    }
                    in_dd = false;
                }
                _ => {}
            },
        }
    }
    let body: String = text(html)
        .lines()
        .filter(|l| !l.contains('\t'))
        .collect::<Vec<_>>()
        .join("\n");
    label_lines(&body, &mut out);
    super::label_rows(&tables(html), &mut out);
    out
}

/// Fill placeholders, escaping values for HTML.
pub fn fill(html: &str, values: &Values) -> (String, FillReport) {
    let escaped: Values = values
        .iter()
        .map(|(k, v)| (k.clone(), escape(v).replace('\n', "<br>")))
        .collect();
    let mut report = FillReport::default();
    let out = super::fill_text(html, &escaped, &mut report);
    (out, report)
}

/// A table as an HTML page.
pub fn write_table(title: &str, headers: &[String], rows: &[Vec<String>]) -> String {
    let cell =
        |tag: &str, v: &String| format!("<{tag}>{}</{tag}>", escape(v).replace('\n', "<br>"));
    let mut s = format!(
        "<!DOCTYPE html>\n<html><head><meta charset=\"utf-8\"><title>{t}</title></head><body>\n<h1>{t}</h1>\n<table border=\"1\">\n<thead><tr>",
        t = escape(title)
    );
    for h in headers {
        s.push_str(&cell("th", h));
    }
    s.push_str("</tr></thead>\n<tbody>\n");
    for r in rows {
        s.push_str("<tr>");
        for v in r {
            s.push_str(&cell("td", v));
        }
        s.push_str("</tr>\n");
    }
    s.push_str("</tbody></table>\n</body></html>\n");
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"<!DOCTYPE html><html><head><style>td{color:red}</style>
<script>var x = "<td>no</td>";</script></head><body>
<h1>Census &amp; beds</h1><p>Unit: 4 West<br>Prepared by: Demo, Riley</p>
<dl><dt>Date</dt><dd>12/22/2026</dd></dl>
<table><caption>Discharges</caption>
<tr><th>Name</th><th>Room</th></tr>
<tr><td>Example, Alice<td>412
<tr><td>Sample,&nbsp;Bruno</td><td>415</td></tr>
</table><!-- <table><tr><td>hidden</td></tr></table> -->
<table><tr><td>Attending:</td><td>Dr. Demo</td></tr></table>
</body></html>"#;

    #[test]
    fn long_hostile_pages_take_no_longer_than_their_length() {
        let start = std::time::Instant::now();
        let amps = "&".repeat(1_000_000);
        assert_eq!(unescape(&amps), amps);
        assert_eq!(text(&"<script></SCRIPT>".repeat(100_000)).trim(), "");
        // each took minutes when every `&` and `<script>` read the rest of the page again
        assert!(start.elapsed().as_secs() < 20, "{:?}", start.elapsed());
        assert_eq!(unescape("a &amp; b & c; &#39;"), "a & b & c; '");
    }

    #[test]
    fn reads_like_a_browser() {
        let t = tables(PAGE);
        assert_eq!(t.len(), 2, "{t:?}");
        assert_eq!(t[0].name, "Discharges");
        assert_eq!(t[0].headers, vec!["Name", "Room"]);
        assert_eq!(
            t[0].rows,
            vec![vec!["Example, Alice", "412"], vec!["Sample, Bruno", "415"]]
        );
        let v = values(PAGE);
        for want in [
            ("Date", "12/22/2026"),
            ("Unit", "4 West"),
            ("Prepared by", "Demo, Riley"),
            ("Attending", "Dr. Demo"),
        ] {
            assert!(
                v.contains(&(want.0.into(), want.1.into())),
                "{want:?} in {v:?}"
            );
        }
        let x = text(PAGE);
        assert!(x.contains("Census & beds"), "{x}");
        assert!(x.contains("Example, Alice\t412"), "{x}");
        assert!(
            !x.contains("color") && !x.contains("var x") && !x.contains("hidden"),
            "{x}"
        );
        let (out, r) = fill(
            "<p>{{who}}</p>",
            &super::super::values([("who", "A <b> & \"c\"\nline")]),
        );
        assert!(r.missing.is_empty());
        assert_eq!(out, "<p>A &lt;b&gt; &amp; &quot;c&quot;<br>line</p>");
        let w = write_table("Results", &["Test".into()], &[vec!["K & Na".into()]]);
        assert_eq!(tables(&w)[0].rows, vec![vec!["K & Na"]]);
    }
}
