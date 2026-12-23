//! Ticket text to Markdown: Jira Cloud's Atlassian Document Format (ADF, JSON) and Jira Data
//! Center's wiki markup. Agents read Markdown; the acceptance criteria are found in it
//! ([`super::criteria`]).
//!
//! Images in the text become `![name](attachment:name)`, so they can be matched to the issue's
//! attachments.

use serde_json::Value;

/// ADF (`{"type":"doc","content":[...]}`) to Markdown. A string (an older field, or wiki
/// markup) is returned through [`wiki_to_markdown`]; anything else gives "".
pub fn to_markdown(v: &Value) -> String {
    match v {
        Value::String(s) => wiki_to_markdown(s),
        Value::Object(_) => {
            let mut out = String::new();
            block(v, &mut out, 0);
            tidy(&out)
        }
        _ => String::new(),
    }
}

fn kids(v: &Value) -> &[Value] {
    v.get("content")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

fn attr<'a>(v: &'a Value, k: &str) -> Option<&'a Value> {
    v.get("attrs").and_then(|a| a.get(k))
}

fn attr_str<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    attr(v, k).and_then(Value::as_str)
}

/// Collapse runs of blank lines and trim.
fn tidy(s: &str) -> String {
    let mut out = String::new();
    let mut blank = 0;
    for l in s.lines() {
        let l = l.trim_end();
        if l.is_empty() {
            blank += 1;
            if blank > 1 {
                continue;
            }
        } else {
            blank = 0;
        }
        out.push_str(l);
        out.push('\n');
    }
    out.trim().to_string()
}

fn ensure_blank_line(out: &mut String) {
    if out.is_empty() {
        return;
    }
    if !out.ends_with('\n') {
        out.push('\n');
    }
    if !out.ends_with("\n\n") {
        out.push('\n');
    }
}

/// A block node, written at `indent` spaces (inside list items).
fn block(v: &Value, out: &mut String, indent: usize) {
    let pad = " ".repeat(indent);
    match v.get("type").and_then(Value::as_str).unwrap_or("") {
        "doc" => {
            for c in kids(v) {
                block(c, out, indent);
            }
        }
        "paragraph" => {
            ensure_blank_line(out);
            let text = inlines(kids(v));
            for (i, l) in text.lines().enumerate() {
                if i > 0 {
                    out.push('\n');
                }
                out.push_str(&pad);
                out.push_str(l);
            }
            out.push('\n');
        }
        "heading" => {
            ensure_blank_line(out);
            let level = attr(v, "level")
                .and_then(Value::as_u64)
                .unwrap_or(2)
                .clamp(1, 6);
            out.push_str(&format!(
                "{pad}{} {}\n",
                "#".repeat(level as usize),
                inlines(kids(v)).replace('\n', " ")
            ));
        }
        "bulletList" | "orderedList" => {
            ensure_blank_line(out);
            list(v, out, indent);
        }
        "taskList" => {
            ensure_blank_line(out);
            for item in kids(v) {
                let done = attr_str(item, "state") == Some("DONE");
                out.push_str(&format!(
                    "{pad}- [{}] {}\n",
                    if done { "x" } else { " " },
                    inlines(kids(item)).replace('\n', " ")
                ));
            }
        }
        "decisionList" => {
            ensure_blank_line(out);
            for item in kids(v) {
                out.push_str(&format!(
                    "{pad}- Decision: {}\n",
                    inlines(kids(item)).replace('\n', " ")
                ));
            }
        }
        "codeBlock" => {
            ensure_blank_line(out);
            let lang = attr_str(v, "language").unwrap_or("");
            out.push_str(&format!("{pad}```{lang}\n"));
            for l in plain(kids(v)).lines() {
                out.push_str(&format!("{pad}{l}\n"));
            }
            out.push_str(&format!("{pad}```\n"));
        }
        "blockquote" => {
            ensure_blank_line(out);
            let mut inner = String::new();
            for c in kids(v) {
                block(c, &mut inner, 0);
            }
            for l in tidy(&inner).lines() {
                out.push_str(&format!("{pad}> {l}\n"));
            }
        }
        "panel" => {
            ensure_blank_line(out);
            let kind = attr_str(v, "panelType").unwrap_or("info");
            let mut inner = String::new();
            for c in kids(v) {
                block(c, &mut inner, 0);
            }
            out.push_str(&format!("{pad}> **{kind}:**\n"));
            for l in tidy(&inner).lines() {
                out.push_str(&format!("{pad}> {l}\n"));
            }
        }
        "expand" | "nestedExpand" => {
            ensure_blank_line(out);
            if let Some(t) = attr_str(v, "title").filter(|t| !t.is_empty()) {
                out.push_str(&format!("{pad}**{t}**\n\n"));
            }
            for c in kids(v) {
                block(c, out, indent);
            }
        }
        "rule" => {
            ensure_blank_line(out);
            out.push_str(&format!("{pad}---\n"));
        }
        "mediaSingle" | "mediaGroup" => {
            ensure_blank_line(out);
            for m in kids(v) {
                out.push_str(&pad);
                out.push_str(&media(m));
                out.push('\n');
            }
        }
        "table" => {
            ensure_blank_line(out);
            table(v, out, &pad);
        }
        // an inline node at block level: write it as a paragraph
        _ => {
            let t = inline(v);
            if !t.trim().is_empty() {
                ensure_blank_line(out);
                out.push_str(&pad);
                out.push_str(&t);
                out.push('\n');
            }
        }
    }
}

fn list(v: &Value, out: &mut String, indent: usize) {
    let ordered = v.get("type").and_then(Value::as_str) == Some("orderedList");
    let start = attr(v, "order").and_then(Value::as_u64).unwrap_or(1);
    let pad = " ".repeat(indent);
    for (i, item) in kids(v).iter().enumerate() {
        let marker = if ordered {
            format!("{}.", start + i as u64)
        } else {
            "-".to_string()
        };
        let mut first = true;
        for c in kids(item) {
            match c.get("type").and_then(Value::as_str) {
                Some("paragraph") if first => {
                    out.push_str(&format!(
                        "{pad}{marker} {}\n",
                        inlines(kids(c)).replace('\n', " ")
                    ));
                }
                Some("bulletList") | Some("orderedList") => {
                    if first {
                        out.push_str(&format!("{pad}{marker}\n"));
                    }
                    list(c, out, indent + marker.len() + 1);
                }
                _ => {
                    if first {
                        out.push_str(&format!("{pad}{marker} "));
                        let mut inner = String::new();
                        block(c, &mut inner, 0);
                        out.push_str(tidy(&inner).replace('\n', " ").as_str());
                        out.push('\n');
                    } else {
                        let mut inner = String::new();
                        block(c, &mut inner, 0);
                        for l in tidy(&inner).lines() {
                            out.push_str(&format!("{pad}  {l}\n"));
                        }
                    }
                }
            }
            first = false;
        }
        if first {
            out.push_str(&format!("{pad}{marker}\n"));
        }
    }
}

fn table(v: &Value, out: &mut String, pad: &str) {
    let rows: Vec<Vec<String>> = kids(v)
        .iter()
        .map(|row| {
            kids(row)
                .iter()
                .map(|cell| {
                    let mut inner = String::new();
                    for c in kids(cell) {
                        block(c, &mut inner, 0);
                    }
                    tidy(&inner).replace('\n', " ").replace('|', "\\|")
                })
                .collect()
        })
        .collect();
    let cols = rows.iter().map(Vec::len).max().unwrap_or(0);
    if cols == 0 {
        return;
    }
    for (i, r) in rows.iter().enumerate() {
        let mut cells = r.clone();
        cells.resize(cols, String::new());
        out.push_str(&format!("{pad}| {} |\n", cells.join(" | ")));
        if i == 0 {
            out.push_str(&format!("{pad}|{}\n", " --- |".repeat(cols)));
        }
    }
}

fn media(m: &Value) -> String {
    let name = attr_str(m, "alt")
        .filter(|s| !s.is_empty())
        .or_else(|| attr_str(m, "id"))
        .unwrap_or("image");
    match attr_str(m, "type") {
        Some("external") => format!("![{name}]({})", attr_str(m, "url").unwrap_or("")),
        _ => format!("![{name}](attachment:{name})"),
    }
}

fn inlines(nodes: &[Value]) -> String {
    nodes.iter().map(inline).collect::<String>()
}

/// Text only, no marks (code blocks).
fn plain(nodes: &[Value]) -> String {
    nodes
        .iter()
        .map(|n| match n.get("type").and_then(Value::as_str) {
            Some("text") => n
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            Some("hardBreak") => "\n".into(),
            _ => plain(kids(n)),
        })
        .collect()
}

fn inline(n: &Value) -> String {
    match n.get("type").and_then(Value::as_str).unwrap_or("") {
        "text" => {
            let mut t = n
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let marks = n
                .get("marks")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let mut link = None;
            for m in marks {
                match m.get("type").and_then(Value::as_str) {
                    Some("strong") if !t.trim().is_empty() => t = format!("**{t}**"),
                    Some("em") if !t.trim().is_empty() => t = format!("*{t}*"),
                    Some("code") => t = format!("`{t}`"),
                    Some("strike") if !t.trim().is_empty() => t = format!("~~{t}~~"),
                    Some("link") => link = attr_str(m, "href").map(str::to_string),
                    _ => {}
                }
            }
            match link {
                Some(h) => format!("[{t}]({h})"),
                None => t,
            }
        }
        "hardBreak" => "\n".into(),
        "mention" => attr_str(n, "text").unwrap_or("@someone").to_string(),
        "emoji" => attr_str(n, "text")
            .or_else(|| attr_str(n, "shortName"))
            .unwrap_or("")
            .to_string(),
        "inlineCard" | "blockCard" | "embedCard" => attr_str(n, "url").unwrap_or("").to_string(),
        "status" => format!("[{}]", attr_str(n, "text").unwrap_or("")),
        "date" => attr_str(n, "timestamp")
            .and_then(|t| t.parse::<i64>().ok())
            .map(crate::tickets::date_from_millis)
            .unwrap_or_default(),
        "media" | "mediaInline" => media(n),
        "placeholder" => String::new(),
        _ => inlines(kids(n)),
    }
}

/// Jira Data Center wiki markup to Markdown: headings, lists, code and quote blocks, images,
/// links and bold. Other markup is left as it is; it is still readable.
pub fn wiki_to_markdown(s: &str) -> String {
    let mut out = String::new();
    let mut in_code = false;
    for raw in s.replace("\r\n", "\n").lines() {
        let l = raw.trim_end();
        let t = l.trim_start();
        if t.starts_with("{code") || t.starts_with("{noformat") {
            if in_code {
                out.push_str("```\n");
            } else {
                let lang = t
                    .strip_prefix("{code:")
                    .and_then(|r| r.split(['}', '|']).next())
                    .filter(|l| !l.contains('='))
                    .unwrap_or("");
                out.push_str(&format!("```{lang}\n"));
            }
            in_code = !in_code;
            continue;
        }
        if in_code {
            out.push_str(l);
            out.push('\n');
            continue;
        }
        if t.starts_with("{quote}") {
            continue;
        }
        // h1. Title
        if t.len() > 3
            && t.starts_with('h')
            && t.as_bytes()[1].is_ascii_digit()
            && t[2..].starts_with(". ")
        {
            let level = (t.as_bytes()[1] - b'0').clamp(1, 6) as usize;
            out.push_str(&format!("{} {}\n", "#".repeat(level), wiki_inline(&t[4..])));
            continue;
        }
        // * item, ** nested, # numbered
        let marks: String = t.chars().take_while(|c| *c == '*' || *c == '#').collect();
        if !marks.is_empty() && t[marks.len()..].starts_with(' ') {
            let depth = marks.len() - 1;
            let marker = if marks.ends_with('#') { "1." } else { "-" };
            out.push_str(&format!(
                "{}{marker} {}\n",
                "  ".repeat(depth),
                wiki_inline(t[marks.len()..].trim())
            ));
            continue;
        }
        if let Some(rest) = t.strip_prefix("bq. ") {
            out.push_str(&format!("> {}\n", wiki_inline(rest)));
            continue;
        }
        if t.starts_with("||") || t.starts_with('|') {
            let header = t.starts_with("||");
            let cells: Vec<String> = t
                .trim_matches('|')
                .split(if header { "||" } else { "|" })
                .map(|c| wiki_inline(c.trim()))
                .collect();
            out.push_str(&format!("| {} |\n", cells.join(" | ")));
            if header {
                out.push_str(&format!("|{}\n", " --- |".repeat(cells.len())));
            }
            continue;
        }
        out.push_str(&wiki_inline(l));
        out.push('\n');
    }
    if in_code {
        out.push_str("```\n");
    }
    tidy(&out)
}

fn wiki_inline(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while !rest.is_empty() {
        // !image.png! or !image.png|thumbnail!
        if let Some(r) = rest.strip_prefix('!')
            && let Some(end) = r.find('!')
            && end > 0
            && !r[..end].contains(' ')
        {
            let name = r[..end].split('|').next().unwrap_or("");
            if name.starts_with("http://") || name.starts_with("https://") {
                out.push_str(&format!("![image]({name})"));
            } else {
                out.push_str(&format!("![{name}](attachment:{name})"));
            }
            rest = &r[end + 1..];
            continue;
        }
        // [text|url] or [url]
        if let Some(r) = rest.strip_prefix('[')
            && let Some(end) = r.find(']')
        {
            let inner = &r[..end];
            let (text, url) = match inner.split_once('|') {
                Some((t, u)) => (t, u),
                None => (inner, inner),
            };
            if url.starts_with("http") || url.starts_with("mailto:") {
                out.push_str(&format!("[{text}]({url})"));
                rest = &r[end + 1..];
                continue;
            }
        }
        let c = rest.chars().next().unwrap();
        out.push(c);
        rest = &rest[c.len_utf8()..];
    }
    // *bold* to **bold** (whole words only)
    let mut fixed = String::new();
    for (i, part) in out.split(' ').enumerate() {
        if i > 0 {
            fixed.push(' ');
        }
        let core = part.trim_end_matches([',', '.', ':', ';', ')']);
        if core.len() > 2 && core.starts_with('*') && core.ends_with('*') && !core.contains("**") {
            fixed.push_str(&format!("*{core}*{}", &part[core.len()..]));
        } else {
            fixed.push_str(part);
        }
    }
    fixed
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn p(t: &str) -> Value {
        json!({"type":"paragraph","content":[{"type":"text","text":t}]})
    }

    #[test]
    fn adf_blocks_lists_marks_and_media() {
        let doc = json!({"type":"doc","version":1,"content":[
            {"type":"heading","attrs":{"level":2},"content":[{"type":"text","text":"Acceptance criteria"}]},
            {"type":"bulletList","content":[
                {"type":"listItem","content":[p("Nurse sees the banner"),
                    {"type":"bulletList","content":[{"type":"listItem","content":[p("with the MRN")]}]}]},
                {"type":"listItem","content":[{"type":"paragraph","content":[
                    {"type":"text","text":"Save","marks":[{"type":"strong"}]},
                    {"type":"text","text":" is disabled until "},
                    {"type":"text","text":"valid","marks":[{"type":"code"}]}]}]}
            ]},
            {"type":"orderedList","attrs":{"order":3},"content":[{"type":"listItem","content":[p("third")]}]},
            {"type":"mediaSingle","content":[{"type":"media","attrs":{"id":"abc","type":"file","alt":"banner.png"}}]},
            {"type":"paragraph","content":[{"type":"text","text":"see docs","marks":[{"type":"link","attrs":{"href":"https://x.test/d"}}]},
                {"type":"hardBreak"},{"type":"mention","attrs":{"text":"@Dana"}}]},
            {"type":"codeBlock","attrs":{"language":"sql"},"content":[{"type":"text","text":"select 1\nfrom t"}]},
            {"type":"table","content":[
                {"type":"tableRow","content":[{"type":"tableHeader","content":[p("Field")]},{"type":"tableHeader","content":[p("Rule")]}]},
                {"type":"tableRow","content":[{"type":"tableCell","content":[p("DOB")]},{"type":"tableCell","content":[p("not in the future")]}]}]},
            {"type":"taskList","content":[{"type":"taskItem","attrs":{"state":"DONE"},"content":[{"type":"text","text":"done thing"}]}]}
        ]});
        let md = to_markdown(&doc);
        for want in [
            "## Acceptance criteria",
            "- Nurse sees the banner",
            "  - with the MRN",
            "- **Save** is disabled until `valid`",
            "3. third",
            "![banner.png](attachment:banner.png)",
            "[see docs](https://x.test/d)\n@Dana",
            "```sql\nselect 1\nfrom t\n```",
            "| Field | Rule |",
            "| DOB | not in the future |",
            "- [x] done thing",
        ] {
            assert!(md.contains(want), "missing {want:?} in:\n{md}");
        }
    }

    #[test]
    fn wiki_markup() {
        let md = wiki_to_markdown(
            "h2. Acceptance Criteria\r\n* first *rule*\r\n** nested\r\n# numbered\r\n!shot.png|thumbnail!\r\n[docs|https://x.test]\r\n{code:sql}\r\nselect *\r\n{code}\r\n||a||b||\r\n|1|2|",
        );
        for want in [
            "## Acceptance Criteria",
            "- first **rule**",
            "  - nested",
            "1. numbered",
            "![shot.png](attachment:shot.png)",
            "[docs](https://x.test)",
            "```sql\nselect *\n```",
            "| a | b |",
            "| 1 | 2 |",
        ] {
            assert!(md.contains(want), "missing {want:?} in:\n{md}");
        }
    }
}
