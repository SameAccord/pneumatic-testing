//! The read-only guard for SQL that tests and agents run: one SELECT (or WITH ... SELECT)
//! and nothing that writes. Always on, with or without the `mssql` feature, so code that runs
//! its own queries through another client can use the same check. Use a login that can only read as well:
//! this is a second line of defence, not the only one.
//!
//! The guard has to split the text into code, comments, strings and quoted names exactly as
//! SQL Server does: where the two disagree, a write can hide in what the guard takes for a
//! string. Anything unterminated or ambiguous is therefore refused, not guessed at.

use anyhow::{Result, bail};

/// Words that write, change the session or the server, take exclusive locks, or reach another
/// server. None of them has a place in one read-only SELECT. A column that happens to have
/// such a name can be written in brackets (`[Update]`).
const REFUSED: [&str; 42] = [
    "INSERT",
    "UPDATE",
    "DELETE",
    "MERGE",
    "DROP",
    "ALTER",
    "CREATE",
    "TRUNCATE",
    "EXEC",
    "EXECUTE",
    "GRANT",
    "REVOKE",
    "DENY",
    "INTO",
    "BACKUP",
    "RESTORE",
    "SHUTDOWN",
    // remote or bulk access and server commands, which can write from inside a SELECT
    "OPENQUERY",
    "OPENROWSET",
    "OPENDATASOURCE",
    "BULK",
    "DBCC",
    "KILL",
    "RECONFIGURE",
    "WRITETEXT",
    "UPDATETEXT",
    "WAITFOR",
    "USE",
    // a second statement needs no semicolon: transactions, session settings, variables
    "BEGIN",
    "COMMIT",
    "ROLLBACK",
    "SET",
    "DECLARE",
    "CHECKPOINT",
    "REVERT",
    "SETUSER",
    "RAISERROR",
    // Service Broker: RECEIVE takes messages off a queue
    "RECEIVE",
    "CONVERSATION",
    // lock hints that keep the application's own writes (or reads) waiting
    "TABLOCKX",
    "XLOCK",
    "UPDLOCK",
];

/// Refused only as a sequence: each word alone is a plausible column name.
const REFUSED_PHRASES: [&[&str]; 5] = [
    // takes a number from the sequence
    &["NEXT", "VALUE", "FOR"],
    &["ENABLE", "TRIGGER"],
    &["DISABLE", "TRIGGER"],
    &["SAVE", "TRAN"],
    &["SAVE", "TRANSACTION"],
];

/// Allow one SELECT (or WITH ... SELECT) statement and nothing that writes.
pub fn check_read_only(sql: &str) -> Result<()> {
    let code = code_only(sql)?.to_ascii_uppercase();
    let words: Vec<&str> = code
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '#' || c == '@'))
        .filter(|w| !w.is_empty())
        .collect();
    if !matches!(words.first(), Some(&"SELECT") | Some(&"WITH")) {
        bail!("only SELECT queries are allowed here");
    }
    // SQL Server ends a number at the first letter that cannot belong to it and starts a new
    // word there: `SELECT 1DROP TABLE x` is two statements
    if let Some(w) = words
        .iter()
        .find(|w| w.starts_with(|c: char| c.is_ascii_digit()) && !is_number(w))
    {
        bail!("`{w}` is not a number; put a space after the number");
    }
    if let Some(w) = words.iter().find(|w| REFUSED.contains(w)) {
        bail!("`{w}` is not allowed in a read-only query");
    }
    for p in REFUSED_PHRASES {
        if words.windows(p.len()).any(|w| w == p) {
            bail!("`{}` is not allowed in a read-only query", p.join(" "));
        }
    }
    if code.trim().trim_end_matches(';').contains(';') {
        bail!("only one statement is allowed");
    }
    Ok(())
}

/// `12`, `0x1F`, `1E` and `1E5` (the exponent's sign has already split `1E-5` in two), in
/// upper case.
fn is_number(w: &str) -> bool {
    if let Some(hex) = w.strip_prefix("0X") {
        return hex.chars().all(|c| c.is_ascii_hexdigit());
    }
    let digits = |s: &str| s.chars().all(|c| c.is_ascii_digit());
    match w.split_once('E') {
        Some((mantissa, exponent)) => digits(mantissa) && digits(exponent),
        None => digits(w),
    }
}

/// The query with comments removed, and strings and quoted names replaced by placeholders.
fn code_only(sql: &str) -> Result<String> {
    if sql.contains('\0') {
        bail!("the query contains a NUL character");
    }
    let b: Vec<char> = sql.chars().collect();
    let mut out = String::with_capacity(sql.len());
    let mut i = 0;
    while i < b.len() {
        match (b[i], b.get(i + 1)) {
            ('-', Some('-')) => {
                i = skip_line_comment(&b, i)?;
                out.push(' ');
            }
            ('/', Some('*')) => {
                i = skip_block_comment(&b, i)?;
                out.push(' ');
            }
            ('\'', _) => {
                i = skip_quoted(&b, i, '\'')?;
                out.push_str(" '' ");
            }
            // quoted names; `"..."` is a string with QUOTED_IDENTIFIER off, and ends the same way
            ('"', _) => {
                i = skip_quoted(&b, i, '"')?;
                out.push_str(" \"\" ");
            }
            ('[', _) => {
                i = skip_quoted(&b, i, ']')?;
                out.push_str(" [] ");
            }
            (c, _) => {
                out.push(c);
                i += 1;
            }
        }
    }
    Ok(out)
}

/// The index of the line end after a `--` comment.
fn skip_line_comment(b: &[char], start: usize) -> Result<usize> {
    let mut i = start;
    while i < b.len() && b[i] != '\n' {
        // whether a bare carriage return ends the comment depends on who reads it
        if b[i] == '\r' && b.get(i + 1).is_some_and(|c| *c != '\n') {
            bail!("a `--` comment contains a carriage return without a line feed");
        }
        i += 1;
    }
    Ok(i)
}

/// The index after a `/* */` comment. T-SQL comments nest.
fn skip_block_comment(b: &[char], start: usize) -> Result<usize> {
    let mut depth = 0usize;
    let mut i = start;
    while i < b.len() {
        match (b[i], b.get(i + 1)) {
            ('/', Some('*')) => {
                depth += 1;
                i += 2;
            }
            ('*', Some('/')) => {
                depth -= 1;
                i += 2;
                if depth == 0 {
                    return Ok(i);
                }
            }
            _ => i += 1,
        }
    }
    bail!("a `/*` comment is not closed")
}

/// The index after a string or quoted name that starts at `start` and ends at `close`; a
/// doubled `close` is part of the text.
fn skip_quoted(b: &[char], start: usize, close: char) -> Result<usize> {
    let mut i = start + 1;
    while i < b.len() {
        if b[i] == close {
            if b.get(i + 1) == Some(&close) {
                i += 2;
                continue;
            }
            return Ok(i + 1);
        }
        i += 1;
    }
    bail!("a `{}` is not closed", b[start])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_only_guard() {
        assert!(check_read_only("SELECT TOP 1 Name FROM dbo.Customer WHERE Id = @P1").is_ok());
        assert!(check_read_only("with x as (select 1 a) select a from x;").is_ok());
        assert!(check_read_only("select 'drop table x' as s").is_ok());
        assert!(check_read_only("-- delete\nselect 1").is_ok());
        assert!(check_read_only("DELETE FROM dbo.Customer").is_err());
        assert!(check_read_only("select 1; drop table dbo.Customer").is_err());
        assert!(check_read_only("select * into #t from dbo.Customer").is_err());
        assert!(check_read_only("exec sp_who").is_err());
        assert!(check_read_only("with x as (select 1 a) update y set b = 1").is_err());
        assert!(check_read_only("select * from openquery(srv, 'select 1')").is_err());
        assert!(check_read_only("select 1 waitfor delay '00:00:10'").is_err());
    }

    /// Each of these hides a write in text that a careless reader takes for a string.
    #[test]
    fn writes_cannot_hide_behind_quotes_and_comments() {
        for q in [
            "SELECT 1 AS [a'] ; DROP TABLE x --'",
            "SELECT 1 AS \"a'\" ; DROP TABLE x --'",
            "SELECT 1 AS [a\"] ; DROP TABLE x --\"",
            "SELECT 1 /* /* */ ' */ ; DROP TABLE x --'",
            "SELECT 1 --\r ' \n ; DROP TABLE x --'",
            "SELECT 1 AS [a]]'] ; DROP TABLE x --'",
            "SELECT 'it''s' ; DROP TABLE x --'",
            // unterminated: refused rather than guessed at
            "SELECT 'abc",
            "SELECT [abc",
            "SELECT \"abc",
            "SELECT 1 /* /* */",
            "SELECT 1 \0 AS a",
        ] {
            assert!(check_read_only(q).is_err(), "allowed: {q:?}");
        }
    }

    #[test]
    fn writes_cannot_hide_behind_a_number() {
        for q in [
            "SELECT 1DROP TABLE dbo.Customer",
            "SELECT 1.5DELETE FROM dbo.Customer",
            "SELECT 1edelete dbo.t",
            "SELECT 0x1Fdrop table dbo.t",
            "SELECT 1e5update dbo.t set a = 1",
            "SELECT $1drop table dbo.t",
        ] {
            assert!(check_read_only(q).is_err(), "allowed: {q:?}");
        }
        check_read_only("SELECT 1, 1.5, 1e5, 1.5E-3, 0x1F, 0x, 2E, $12.50, a1 FROM t2").unwrap();
    }

    #[test]
    fn side_effects_without_a_write_keyword_are_refused() {
        for q in [
            "SELECT NEXT VALUE FOR dbo.Seq",
            "SELECT * FROM t WITH (TABLOCKX, HOLDLOCK)",
            "SELECT * FROM t WITH (UPDLOCK)",
            "SELECT 1 COMMIT",
            "SELECT 1 BEGIN TRAN",
            "SELECT 1 SET IDENTITY_INSERT dbo.t ON",
            "SELECT 1 AS a DISABLE TRIGGER trg ON dbo.t",
            "SELECT 1 AS a RECEIVE * FROM dbo.Q",
        ] {
            assert!(check_read_only(q).is_err(), "allowed: {q:?}");
        }
    }

    #[test]
    fn ordinary_queries_still_pass() {
        for q in [
            "SELECT [Update], [Use], \"Delete\" FROM dbo.[Audit;Log]",
            "SELECT Enable, Next, Value FROM dbo.Settings",
            "SELECT 'O''Brien' AS n /* a /* nested */ comment; */ -- done; really\r\nFROM dbo.T",
            "SELECT CASE WHEN x = 1 THEN 2 END FROM t WITH (NOLOCK) ORDER BY x OFFSET 5 ROWS",
            "SELECT 5 - -3, 6 / 2",
            "SELECT N'Größe', a.Größe FROM a",
        ] {
            check_read_only(q).unwrap_or_else(|e| panic!("refused {q:?}: {e}"));
        }
    }
}
