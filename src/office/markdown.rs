//! Markdown files (.md): read the text, tables (`| a | b |` pipe tables) and "Label: value"
//! lines (also `**Label:** value` and list items), fill `{{name}}` placeholders, repeat a table
//! row holding `{{row.x}}` once per data row, and write a table as Markdown.
//!
//! What it reads is plain text with the formatting marks taken off: `**bold**`, `_italic_`,
//! `` `code` `` and links (`[text](address)` reads as `text`). Code blocks are kept as they are
//! and never filled. HTML inside the file is read as text.

use super::{FillReport, Table, Values, fill_text, label_lines};

/// A line of a pipe table: starts or ends with `|`, or has a `|` outside code.
fn is_table_line(l: &str) -> bool {
    let t = l.trim();
    !t.is_empty() && (t.starts_with('|') || t.ends_with('|') || split_cells(t).len() > 1)
}

/// The line under a table's header: `|---|:---:|`.
fn is_separator(l: &str) -> bool {
    let t = l.trim().trim_matches('|');
    !t.is_empty()
        && t.contains('-')
        && t.split('|')
            .all(|c| c.trim().chars().all(|ch| matches!(ch, '-' | ':')) && !c.trim().is_empty())
}

/// The cells of a table line (`\|` is a `|` inside a cell; a pipe inside `code` too).
pub fn split_cells(line: &str) -> Vec<String> {
    let t = line.trim();
    let t = t.strip_prefix('|').unwrap_or(t);
    let t = if t.ends_with('|') && !t.ends_with("\\|") {
        &t[..t.len() - 1]
    } else {
        t
    };
    let mut cells = Vec::new();
    let mut cur = String::new();
    let mut code = false;
    let mut chars = t.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek() == Some(&'|') => {
                cur.push('|');
                chars.next();
            }
            '`' => {
                code = !code;
                cur.push(c);
            }
            '|' if !code => cells.push(std::mem::take(&mut cur).trim().to_string()),
            c => cur.push(c),
        }
    }
    cells.push(cur.trim().to_string());
    cells
}

/// Text without Markdown's formatting marks.
pub fn plain_inline(s: &str) -> String {
    let mut out = String::new();
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '\\' if i + 1 < chars.len() && chars[i + 1].is_ascii_punctuation() => {
                out.push(chars[i + 1]);
                i += 2;
                continue;
            }
            '*' | '`' => {}
            // _ marks emphasis only at a word's edge (snake_case keeps its _)
            '_' => {
                let prev = i > 0 && chars[i - 1].is_alphanumeric();
                let next = i + 1 < chars.len() && chars[i + 1].is_alphanumeric();
                if prev && next {
                    out.push('_');
                }
            }
            '!' if chars.get(i + 1) == Some(&'[') => {}
            '[' => {
                // [text](address) -> text
                if let Some(close) = chars[i + 1..].iter().position(|&x| x == ']') {
                    let end = i + 1 + close;
                    if chars.get(end + 1) == Some(&'(')
                        && let Some(p) = chars[end + 2..].iter().position(|&x| x == ')')
                    {
                        out.push_str(&plain_inline(&chars[i + 1..end].iter().collect::<String>()));
                        i = end + 2 + p + 1;
                        continue;
                    }
                }
                out.push('[');
            }
            c => out.push(c),
        }
        i += 1;
    }
    out
}

/// The lines of a file with code blocks marked: (line, inside a code block).
fn lines(text: &str) -> Vec<(&str, bool)> {
    let mut out = Vec::new();
    let mut fence: Option<&str> = None;
    for l in text.lines() {
        let t = l.trim_start();
        let mark = if t.starts_with("```") {
            Some("```")
        } else if t.starts_with("~~~") {
            Some("~~~")
        } else {
            None
        };
        match (fence, mark) {
            (None, Some(m)) => {
                fence = Some(m);
                out.push((l, true));
            }
            (Some(f), Some(m)) if f == m => {
                fence = None;
                out.push((l, true));
            }
            (f, _) => out.push((l, f.is_some())),
        }
    }
    out
}

/// The pipe tables, each named by the heading above it (else `Table 2`).
pub fn tables(text: &str) -> Vec<Table> {
    let ls = lines(text);
    let mut out = Vec::new();
    let mut heading = String::new();
    let mut i = 0;
    while i < ls.len() {
        let (l, code) = ls[i];
        if !code && l.trim_start().starts_with('#') {
            heading = plain_inline(l.trim_start().trim_start_matches('#').trim());
        }
        if !code
            && i + 1 < ls.len()
            && !ls[i + 1].1
            && is_table_line(l)
            && is_separator(ls[i + 1].0)
        {
            let headers: Vec<String> = split_cells(l).iter().map(|c| plain_inline(c)).collect();
            let mut rows = Vec::new();
            let mut j = i + 2;
            while j < ls.len() && !ls[j].1 && is_table_line(ls[j].0) {
                rows.push(
                    split_cells(ls[j].0)
                        .iter()
                        .map(|c| plain_inline(&c.replace("<br>", "\n").replace("<br/>", "\n")))
                        .collect(),
                );
                j += 1;
            }
            let n = out.len() + 1;
            out.push(Table {
                name: if heading.is_empty() || out.iter().any(|t: &Table| t.name == heading) {
                    format!("Table {n}")
                } else {
                    heading.clone()
                },
                headers,
                rows,
            });
            i = j;
            continue;
        }
        i += 1;
    }
    out
}

/// The text as a reader sees it: formatting marks off, headings and list marks off, table rows
/// as tab-separated cells, separator lines left out.
pub fn plain(text: &str) -> String {
    let mut out = String::new();
    for (l, code) in lines(text) {
        if code {
            if !l.trim_start().starts_with("```") && !l.trim_start().starts_with("~~~") {
                out.push_str(l);
                out.push('\n');
            }
            continue;
        }
        let t = l.trim();
        if is_separator(t) && t.contains('-') && (t.contains('|') || t.chars().all(|c| c == '-')) {
            continue;
        }
        if is_table_line(t) && t.contains('|') {
            out.push_str(
                &split_cells(t)
                    .iter()
                    .map(|c| plain_inline(c))
                    .collect::<Vec<_>>()
                    .join("\t"),
            );
            out.push('\n');
            continue;
        }
        let t = t.trim_start_matches('#').trim_start_matches('>').trim();
        let t = t
            .strip_prefix("- [ ] ")
            .or_else(|| t.strip_prefix("- [x] "))
            .or_else(|| t.strip_prefix("- "))
            .or_else(|| t.strip_prefix("* "))
            .or_else(|| t.strip_prefix("+ "))
            .unwrap_or(t);
        // "1. text"
        let t = match t.split_once(". ") {
            Some((n, rest)) if !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()) => rest,
            _ => t,
        };
        out.push_str(&plain_inline(t));
        out.push('\n');
    }
    out
}

/// "Label: value" lines (formatting marks and list marks off) and two-cell table rows.
pub fn values(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let body: String = plain(text)
        .lines()
        .filter(|l| !l.contains('\t'))
        .collect::<Vec<_>>()
        .join("\n");
    label_lines(&body, &mut out);
    super::label_rows(&tables(text), &mut out);
    out
}

/// `{{...}}` placeholders outside code blocks, each once.
pub fn placeholders(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for (l, code) in lines(text) {
        if code {
            continue;
        }
        for (_, _, k) in super::placeholders(l) {
            if !out.contains(&k) {
                out.push(k);
            }
        }
    }
    out
}

/// A value put into a table cell: `|` escaped, line breaks as `<br>`.
fn cell_value(v: &str) -> String {
    v.replace('|', "\\|")
        .replace("\r\n", "<br>")
        .replace('\n', "<br>")
}

/// Fill placeholders, and repeat each table row holding `{{row.x}}` once per entry of `rows`
/// (removed when `rows` is empty). Values going into a table cell keep the table whole (a `|`
/// is escaped, a line break becomes `<br>`). Code blocks are left as they are.
pub fn fill(text: &str, values: &Values, rows: &[Values]) -> (String, FillReport) {
    let mut report = FillReport::default();
    let mut out = String::new();
    let cell_values: Values = values
        .iter()
        .map(|(k, v)| (k.clone(), cell_value(v)))
        .collect();
    for (l, code) in lines(text) {
        if code {
            out.push_str(l);
            out.push('\n');
            continue;
        }
        let in_table = is_table_line(l) && l.contains('|');
        let marks = super::placeholders(l)
            .iter()
            .any(|(_, _, k)| k.starts_with("row."));
        if in_table && marks {
            for r in rows {
                let vals: Values = r
                    .iter()
                    .map(|(k, v)| (super::row_key(k), cell_value(v)))
                    .chain(cell_values.iter().map(|(k, v)| (k.clone(), v.clone())))
                    .collect();
                out.push_str(&fill_text(l, &vals, &mut report));
                out.push('\n');
            }
            report.rows_added += rows.len();
            continue;
        }
        let vals = if in_table { &cell_values } else { values };
        out.push_str(&fill_text(l, vals, &mut report));
        out.push('\n');
    }
    if !text.ends_with('\n') {
        out.pop();
    }
    (out, report)
}

/// A table as Markdown, under a heading.
pub fn write_table(title: &str, headers: &[String], rows: &[Vec<String>]) -> String {
    let mut s = String::new();
    if !title.trim().is_empty() {
        s.push_str(&format!("# {}\n\n", title.trim()));
    }
    let line = |r: &[String]| {
        format!(
            "| {} |\n",
            r.iter()
                .map(|c| cell_value(c))
                .collect::<Vec<_>>()
                .join(" | ")
        )
    };
    s.push_str(&line(headers));
    s.push_str(&format!(
        "|{}|\n",
        headers
            .iter()
            .map(|_| " --- ")
            .collect::<Vec<_>>()
            .join("|")
    ));
    for r in rows {
        s.push_str(&line(r));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOTE: &str = "# Shift handoff\n\n**Unit:** 4 West  \n- Charge nurse: Demo, Riley\n\n\
## Patients\n\n| Name | Room | Plan |\n|:-----|:----:|------|\n| {{row.name}} | {{row.room}} | {{row.plan}} |\n\n\
Prepared for {{unit}}, [see the board](https://example.test/board).\n\n```\n{{not filled}} | a | b |\n```\n";

    #[test]
    fn reads_tables_values_and_text() {
        let t = tables(NOTE);
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].name, "Patients");
        assert_eq!(t[0].headers, vec!["Name", "Room", "Plan"]);
        let v = values(NOTE);
        assert!(v.contains(&("Unit".into(), "4 West".into())), "{v:?}");
        assert!(
            v.contains(&("Charge nurse".into(), "Demo, Riley".into())),
            "{v:?}"
        );
        let p = plain(NOTE);
        assert!(p.contains("Prepared for {{unit}}, see the board."), "{p}");
        assert!(p.contains("{{not filled}} | a | b |"), "code stays: {p}");
        assert_eq!(
            placeholders(NOTE),
            vec!["row.name", "row.room", "row.plan", "unit"]
        );
        assert_eq!(split_cells(r"| a \| b | `c|d` |"), vec!["a | b", "`c|d`"]);
        assert_eq!(plain_inline("**x** _y_ snake_case `z`"), "x y snake_case z");
    }

    #[test]
    fn fills_and_repeats_rows() {
        let rows = vec![
            super::super::values([
                ("Name", "Example, Alice"),
                ("Room", "412"),
                ("Plan", "Home\nwith oxygen"),
            ]),
            super::super::values([("Name", "A | B"), ("Room", "415"), ("Plan", "Rehab")]),
        ];
        let (out, r) = fill(NOTE, &super::super::values([("unit", "4 West")]), &rows);
        assert_eq!(r.rows_added, 2);
        assert!(r.missing.is_empty(), "{r:?}");
        let t = tables(&out);
        assert_eq!(t[0].rows.len(), 2);
        assert_eq!(
            t[0].rows[0],
            vec!["Example, Alice", "412", "Home\nwith oxygen"]
        );
        assert_eq!(t[0].rows[1][0], "A | B");
        assert!(out.contains("Prepared for 4 West,"));
        assert!(out.contains("{{not filled}}"), "code blocks are not filled");
        assert!(placeholders(&out).is_empty());
        let w = write_table(
            "Results",
            &["Test".into(), "Result".into()],
            &[vec!["K".into(), "4.1".into()]],
        );
        assert_eq!(tables(&w)[0].rows, vec![vec!["K", "4.1"]]);
        assert_eq!(tables(&w)[0].name, "Results");
    }
}
