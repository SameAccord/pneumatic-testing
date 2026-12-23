//! CSV files (comma, semicolon or tab separated, as Excel and most exports write them).

use anyhow::{Result, bail};

use super::Table;

/// The separator a file uses: the one of `,` `;` and tab that appears most in its first line
/// (outside quotes).
pub fn separator(text: &str) -> char {
    let first = text.lines().next().unwrap_or("");
    let mut counts = [(',', 0), (';', 0), ('\t', 0)];
    let mut quoted = false;
    for c in first.chars() {
        if c == '"' {
            quoted = !quoted;
        } else if !quoted {
            for (s, n) in counts.iter_mut() {
                if c == *s {
                    *n += 1;
                }
            }
        }
    }
    counts
        .iter()
        .max_by_key(|(_, n)| *n)
        .filter(|(_, n)| *n > 0)
        .map(|(s, _)| *s)
        .unwrap_or(',')
}

/// Every record, as written (quotes taken off, `""` inside quotes is one `"`).
pub fn records(text: &str) -> Result<Vec<Vec<String>>> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let sep = separator(text);
    let mut out = Vec::new();
    let mut rec = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if quoted {
            match c {
                '"' if chars.peek() == Some(&'"') => {
                    chars.next();
                    field.push('"');
                }
                '"' => quoted = false,
                c => field.push(c),
            }
            continue;
        }
        match c {
            '"' if field.trim().is_empty() => {
                field.clear();
                quoted = true
            }
            c if c == sep => rec.push(std::mem::take(&mut field)),
            '\r' => {}
            '\n' => {
                rec.push(std::mem::take(&mut field));
                out.push(std::mem::take(&mut rec));
            }
            c => field.push(c),
        }
    }
    if quoted {
        bail!("a quoted value is not closed");
    }
    if !field.is_empty() || !rec.is_empty() {
        rec.push(field);
        out.push(rec);
    }
    // blank lines are not records
    out.retain(|r| !(r.len() == 1 && r[0].trim().is_empty()));
    Ok(out)
}

/// The file as a table: the first record is the header.
pub fn table(text: &str, name: &str) -> Result<Table> {
    let mut recs = records(text)?.into_iter();
    let headers: Vec<String> = recs
        .next()
        .unwrap_or_default()
        .into_iter()
        .map(|h| h.trim().to_string())
        .collect();
    Ok(Table {
        name: name.to_string(),
        headers,
        rows: recs.collect(),
    })
}

/// Write rows as CSV (comma separated; values quoted when they need it).
pub fn write(headers: &[String], rows: &[Vec<String>]) -> String {
    let line = |r: &[String]| {
        r.iter()
            .map(|v| {
                if v.contains([',', '"', '\n', '\r']) || v.starts_with(' ') || v.ends_with(' ') {
                    format!("\"{}\"", v.replace('"', "\"\""))
                } else {
                    v.clone()
                }
            })
            .collect::<Vec<_>>()
            .join(",")
    };
    let mut s = line(headers);
    s.push_str("\r\n");
    for r in rows {
        s.push_str(&line(r));
        s.push_str("\r\n");
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_excel_writes() {
        let t = table(
            "\u{feff}Name;Unit;Note\r\n\"Example, Alice\";4 West;\"said \"\"hi\"\"\"\r\n\r\nSample Bruno;ICU;\"two\nlines\"\r\n",
            "p",
        )
        .unwrap();
        assert_eq!(t.headers, vec!["Name", "Unit", "Note"]);
        assert_eq!(t.rows[0], vec!["Example, Alice", "4 West", "said \"hi\""]);
        assert_eq!(t.rows[1][2], "two\nlines");
        assert_eq!(t.rows.len(), 2);
        assert_eq!(separator("a\tb\tc"), '\t');
        assert_eq!(separator("\"a,b\";c"), ';');
        let back = write(&t.headers, &t.rows);
        assert_eq!(table(&back, "p").unwrap(), t);
        assert!(records("a,\"b").is_err());
    }
}
