//! Leaky errors: stack traces, server and framework versions, SQL errors, connection strings,
//! internal paths and IPs, debug pages and source maps in what the run already saw: response
//! headers and bodies, error pages, the page text and the console. Passive: nothing is sent.
//! Evidence is a short snippet with personal-data values and passwords masked.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use anyhow::Result;
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::observe::Observations;
use crate::security::{Finding, SecurityReport, Severity};
use crate::sensitive::{self, Scanner, strip_query};
use crate::tab::Tab;

pub const NOTE: &str = "Passive: reads response headers and bodies already recorded, the page \
text and the console. To exercise error paths, run your normal negative tests (bad input, \
unknown IDs) first, then scan. Supports a pen test, does not replace one.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LeakKind {
    Header,
    Body,
    Script,
    Page,
    Console,
}

#[derive(Debug, Clone)]
pub struct LeakSource {
    pub kind: LeakKind,
    pub location: String,
    /// header name for `Header`
    pub name: String,
    pub text: String,
}

struct Rule {
    id: &'static str,
    title: &'static str,
    detail: &'static str,
    re: Regex,
    /// severity in a response body or the page; console severity
    body: Severity,
    console: Option<Severity>,
    scripts: bool,
}

fn rules() -> &'static [Rule] {
    static R: OnceLock<Vec<Rule>> = OnceLock::new();
    R.get_or_init(|| {
        let r = |id, title, detail, re: &str, body, console, scripts| Rule {
            id,
            title,
            detail,
            re: Regex::new(re).expect("leak rule"),
            body,
            console,
            scripts,
        };
        vec![
            r("leak-sql-error", "SQL error text reaches the client",
              "Database error messages tell an attacker the database type, table and column names, and whether input reaches a query unescaped (a classic SQL injection signal).",
              r"(?i)(System\.Data\.SqlClient\.SqlException|Microsoft\.Data\.SqlClient\.SqlException|Incorrect syntax near|Unclosed quotation mark|Invalid column name '|Invalid object name '|\bORA-\d{5}\b|SQLSTATE\[|You have an error in your SQL syntax|PG::\w+Error|SQLite error|sqlite3\.OperationalError)",
              Severity::High, Some(Severity::High), false),
            r("leak-connection-string", "Connection string in a response",
              "A database connection string with credentials is visible to the browser.",
              r"(?i)\b(?:server|data source)\s*=[^;'\x22\n]{1,100};[^'\x22\n]{0,200}?\b(?:password|pwd)\s*=\s*[^;'\x22\n]+",
              Severity::High, Some(Severity::High), true),
            r("leak-error-page", "Framework debug or error page",
              "A detailed error page (ASP.NET yellow screen, developer exception page, Spring Whitelabel, Werkzeug/Django debug) shows internals. Production should show a generic page.",
              r"(Server Error in '[^']*' Application|An unhandled exception occurred while processing the request|Whitelabel Error Page|Werkzeug Debugger|DEBUG = True|Version Information:\s*Microsoft \.NET Framework Version)",
              Severity::High, Some(Severity::Medium), false),
            r("leak-stack-dotnet", ".NET exception with stack trace",
              "Exception type, method names and source paths help an attacker map the code. Blazor shows these in the browser when DetailedErrors is on.",
              r"\b(?:[A-Z]\w*\.)+\w*Exception\b[^\n]{0,300}\n\s*at \S|\bat (?:[A-Z]\w*\.)+\w+[^\n]*\) in [^\n]+:line \d+",
              Severity::High, Some(Severity::Medium), false),
            r("leak-stack-java", "Java stack trace",
              "Class and method names and line numbers from server code.",
              r"\bat [\w$.]+\([\w$]+\.java:\d+\)",
              Severity::High, Some(Severity::Medium), false),
            r("leak-stack-python", "Python traceback",
              "Server file paths and code lines.",
              r"Traceback \(most recent call last\)",
              Severity::High, Some(Severity::Medium), false),
            r("leak-stack-node", "Server-side JavaScript stack trace",
              "Stack frames with server file paths.",
              r"\bat [^\n]{1,200}\((?:/(?:home|var|srv|opt|app|usr)/|[A-Za-z]:\\)[^\n]*:\d+:\d+\)",
              Severity::High, None, false),
            r("leak-blazor-unhandled", "Blazor unhandled exception in the console",
              "The circuit's exception text reached the browser. Check that DetailedErrors is off outside development.",
              r"Unhandled exception rendering component|Error: System\.\w+Exception",
              Severity::Medium, Some(Severity::Medium), false),
            r("leak-internal-path", "Internal file path",
              "Server folder names (inetpub, user folders, build agents) help an attacker.",
              r"(?i)\b[A-Z]:\\{1,2}(?:inetpub|users|program files|src|source|build|agent|projects|work|apps?)\\{1,2}[^\s\x22'<>]*|(?:/home/[a-z_][\w-]*|/var/www|/srv/www|/opt/app)/[^\s\x22'<>]*",
              Severity::Medium, Some(Severity::Low), false),
            r("leak-private-ip", "Private IP address",
              "An internal address reveals network layout.",
              r"\b(?:10\.\d{1,3}\.\d{1,3}\.\d{1,3}|192\.168\.\d{1,3}\.\d{1,3}|172\.(?:1[6-9]|2\d|3[01])\.\d{1,3}\.\d{1,3})\b",
              Severity::Low, Some(Severity::Low), false),
            r("leak-source-map", "Source map reference",
              "A source map lets anyone rebuild the original client source, comments included. Fine in test, usually removed in production.",
              r"//[#@] ?sourceMappingURL=\S+",
              Severity::Low, None, true),
        ]
    })
}

fn snippet(text: &str, start: usize, end: usize) -> String {
    let mut a = start.saturating_sub(60);
    while !text.is_char_boundary(a) {
        a -= 1;
    }
    let mut b = (end + 60).min(text.len());
    while !text.is_char_boundary(b) {
        b += 1;
    }
    let s = text[a..b].split_whitespace().collect::<Vec<_>>().join(" ");
    let s = mask_secrets(&s);
    let s = Scanner::default_ref().mask_text(&s);
    if s.chars().count() > 240 {
        format!("{}…", s.chars().take(240).collect::<String>())
    } else {
        s
    }
}

/// Mask the values of `password=...`, `client_secret: ...`, `"accessToken":"..."` (JSON, also
/// inside a string), `Password='...'` and the like, `Authorization` headers, `Bearer` tokens and
/// JSON Web Tokens. The name stays, so a report still says what was there.
pub fn mask_secrets(s: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        const NAME: &str = r"\b[\w-]*?(?:password|passwd|pwd|secret|api[_-]?key|token)";
        Regex::new(&format!(
            r#"(?ix)
            # the scheme stays, whatever follows it goes
            (?<a>\bauthorization\\?["']?\s*[=:]\s*\\?["']?(?:(?:basic|bearer|digest|negotiate|ntlm)\s+)?)
                [^\s"'\\,;}}]+
            # a quoted name, as in JSON (also JSON inside a string)
            | (?<b>{NAME}\\?["']\s*[=:]\s*)
                (?: (?<q1>\\")[^"]*(?:"|$) | (?<q2>")(?:[^"\\]|\\.)*(?:"|$) | (?<q3>')[^']*(?:'|$)
                  | [^;&\s'",}}]+ )
            # a bare name. A quote that only ends a name, as in `field "Password:" is missing`,
            # opens nothing
            | (?<c>{NAME}\s*[=:]\s*)
                (?: (?<q4>")[^"\s\])>,;.][^"]*(?:"|$) | (?<q5>')[^'\s\])>,;.][^']*(?:'|$)
                  | ["']?[^;&\s'",}}\])>.][^;&\s'",}}]* )
            | (?<d>\bbearer\s+)[A-Za-z0-9._~+/=-]{{8,}}
            | (?<e>\beyJ)[\w-]{{8,}}\.[\w-]{{8,}}(?:\.[\w-]*)?
            "#
        ))
        .unwrap()
    });
    re.replace_all(s, |c: &regex::Captures| {
        let first = |names: &[&str]| {
            names
                .iter()
                .find_map(|n| c.name(n))
                .map_or("", |m| m.as_str())
                .to_string()
        };
        let kept = first(&["a", "b", "c", "d", "e"]);
        let quote = first(&["q1", "q2", "q3", "q4", "q5"]);
        format!("{kept}{quote}****{quote}")
    })
    .into_owned()
}

/// Header-based leaks: version numbers and debug headers.
fn header_finding(
    name: &str,
    value: &str,
) -> Option<(&'static str, Severity, &'static str, &'static str)> {
    let has_digit = value.chars().any(|c| c.is_ascii_digit());
    match name {
        "server" if has_digit => Some((
            "leak-version-header",
            Severity::Low,
            "Server version in a header",
            "Version numbers let an attacker look up known flaws for that exact build.",
        )),
        "x-powered-by" => Some((
            "leak-version-header",
            Severity::Low,
            "Framework in X-Powered-By",
            "Names the framework (and often its version).",
        )),
        "x-aspnet-version" | "x-aspnetmvc-version" => Some((
            "leak-version-header",
            Severity::Low,
            "ASP.NET version header",
            "Exact framework version.",
        )),
        "x-sourcefiles" => Some((
            "leak-debug-header",
            Severity::Medium,
            "X-SourceFiles header (IIS Express debug)",
            "Contains the encoded local source path; only sent by a development server.",
        )),
        "x-debug-token" | "x-debug-token-link" => Some((
            "leak-debug-header",
            Severity::Medium,
            "Debug profiler header",
            "A debug profiler is enabled.",
        )),
        "sourcemap" | "x-sourcemap" => Some((
            "leak-source-map",
            Severity::Low,
            "Source map header",
            "A source map lets anyone rebuild the original client source.",
        )),
        _ => None,
    }
}

/// Run every rule over the sources. Pure, so it can be tested without a browser.
pub fn analyze(url: &str, sources: &[LeakSource], max_examples: usize) -> Vec<Finding> {
    // (id) -> (severity, title, detail, examples)
    let mut groups: BTreeMap<&'static str, (Severity, &'static str, &'static str, Vec<String>)> =
        BTreeMap::new();
    let mut add = |id, sev, title, detail, ex: String| {
        let g = groups.entry(id).or_insert((sev, title, detail, Vec::new()));
        g.0 = g.0.max(sev);
        if !g.3.contains(&ex) {
            g.3.push(ex);
        }
    };
    for s in sources {
        if s.kind == LeakKind::Header {
            if let Some((id, sev, title, detail)) = header_finding(&s.name, &s.text) {
                add(
                    id,
                    sev,
                    title,
                    detail,
                    format!("{}: {}: {}", s.location, s.name, mask_secrets(&s.text)),
                );
            }
            continue;
        }
        for rule in rules() {
            let sev = match s.kind {
                LeakKind::Console => match rule.console {
                    Some(v) => v,
                    None => continue,
                },
                LeakKind::Script if !rule.scripts => continue,
                _ => rule.body,
            };
            if let Some(m) = rule.re.find(&s.text) {
                add(
                    rule.id,
                    sev,
                    rule.title,
                    rule.detail,
                    format!("{}: {}", s.location, snippet(&s.text, m.start(), m.end())),
                );
            }
        }
    }
    let mut out: Vec<Finding> = groups
        .into_iter()
        .map(|(id, (severity, title, detail, ex))| Finding {
            id: id.into(),
            severity,
            title: format!(
                "{title} ({} place{})",
                ex.len(),
                if ex.len() == 1 { "" } else { "s" }
            ),
            detail: detail.into(),
            evidence: ex
                .into_iter()
                .take(max_examples)
                .collect::<Vec<_>>()
                .join(" | "),
            url: url.into(),
        })
        .collect();
    out.iter_mut().for_each(crate::security::mask_finding);
    out.sort_by(|a, b| b.severity.cmp(&a.severity).then(a.id.cmp(&b.id)));
    out
}

/// Header and console sources from recorded observations.
pub fn sources_from(obs: &Observations) -> Vec<LeakSource> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for r in &obs.responses {
        for (k, v) in &r.headers {
            // one finding per host and header value is enough
            let host = r.url.split('/').nth(2).unwrap_or("").to_string();
            if !seen.insert((host.clone(), k.clone(), v.clone())) {
                continue;
            }
            out.push(LeakSource {
                kind: LeakKind::Header,
                location: format!("{} {}", r.resource_type, strip_query(&r.url)),
                name: k.clone(),
                text: v.clone(),
            });
        }
    }
    for c in &obs.console {
        out.push(LeakSource {
            kind: LeakKind::Console,
            location: format!("console {}", c.level),
            name: String::new(),
            text: c.text.clone(),
        });
    }
    out
}

/// Scan what this tab recorded plus the current page.
pub async fn scan(tab: &Tab, max_bodies: usize) -> Result<SecurityReport> {
    let obs = tab.observations();
    let mut sources = sources_from(&obs);
    for (r, body) in
        sensitive::bodies(tab, max_bodies, 5_000_000, &["Document", "XHR", "Fetch"]).await
    {
        sources.push(LeakSource {
            kind: LeakKind::Body,
            location: format!("{} {} {}", r.resource_type, r.status, strip_query(&r.url)),
            name: String::new(),
            text: body,
        });
    }
    for (r, body) in sensitive::bodies(tab, 30, 5_000_000, &["Script"]).await {
        // only the tail matters for sourceMappingURL; connection strings anywhere
        sources.push(LeakSource {
            kind: LeakKind::Script,
            location: format!("Script {}", strip_query(&r.url)),
            name: String::new(),
            text: body,
        });
    }
    let page = tab
        .helpers("L.pageText()")
        .await?
        .as_str()
        .unwrap_or("")
        .to_string();
    let url = tab.url().await.unwrap_or_default();
    sources.push(LeakSource {
        kind: LeakKind::Page,
        location: "page text".into(),
        name: String::new(),
        text: page,
    });
    let url = crate::trace::mask_url(Scanner::default_ref(), &url);
    Ok(SecurityReport {
        url: url.clone(),
        findings: analyze(&url, &sources, 3),
        note: NOTE.into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn src(kind: LeakKind, name: &str, text: &str) -> LeakSource {
        LeakSource {
            kind,
            location: "X".into(),
            name: name.into(),
            text: text.into(),
        }
    }

    #[test]
    fn finds_the_usual_leaks() {
        let sources = vec![
            src(LeakKind::Header, "server", "Microsoft-IIS/10.0"),
            src(LeakKind::Header, "server", "nginx"),
            src(LeakKind::Header, "x-aspnet-version", "4.0.30319"),
            src(
                LeakKind::Body,
                "",
                "{\"error\":\"Microsoft.Data.SqlClient.SqlException (0x80131904): Incorrect syntax near 'REC-0042'.\\n   at Fixture.Data.RecordRepo.Find(String id) in C:\\\\src\\\\Fixture\\\\RecordRepo.cs:line 42\"}",
            ),
            src(
                LeakKind::Body,
                "",
                "<h1>Server Error in '/' Application.</h1> Server=db01.corp.test;Database=app;User Id=app;Password=Hunter2!;",
            ),
            src(
                LeakKind::Script,
                "",
                "console.log(1)\n//# sourceMappingURL=app.js.map",
            ),
            src(
                LeakKind::Console,
                "",
                "Unhandled exception rendering component: Object reference not set\nSystem.NullReferenceException: Object reference not set\n   at Foo.Bar()",
            ),
            src(LeakKind::Page, "", "Contact 10.20.30.40 for help"),
        ];
        let f = analyze("http://x.test/", &sources, 3);
        let ids: Vec<(&str, Severity)> = f.iter().map(|x| (x.id.as_str(), x.severity)).collect();
        assert_eq!(
            ids,
            vec![
                ("leak-connection-string", Severity::High),
                ("leak-error-page", Severity::High),
                ("leak-sql-error", Severity::High),
                ("leak-stack-dotnet", Severity::High),
                ("leak-blazor-unhandled", Severity::Medium),
                ("leak-internal-path", Severity::Medium),
                ("leak-private-ip", Severity::Low),
                ("leak-source-map", Severity::Low),
                ("leak-version-header", Severity::Low),
            ]
        );
        let all = serde_json::to_string(&f).unwrap();
        assert!(!all.contains("Hunter2"), "passwords are masked");
        assert!(all.contains("Password=****"));
        // nginx without a version is fine
        assert!(!all.contains("nginx"));
    }

    #[test]
    fn clean_page_has_nothing() {
        let f = analyze(
            "http://x.test/",
            &[
                src(
                    LeakKind::Body,
                    "",
                    "{\"id\":\"REC-0042\",\"name\":\"Example, Alice\"}",
                ),
                src(LeakKind::Console, "", "Blazor connected at 12:00"),
                src(LeakKind::Header, "server", "Kestrel"),
            ],
            3,
        );
        assert!(f.is_empty(), "{f:?}");
    }

    #[test]
    fn secrets_are_masked_in_every_common_form() {
        for (given, wanted) in [
            ("access_token=abc", "access_token=****"),
            (
                r#"{"password":"hunter2","a":1}"#,
                r#"{"password":"****","a":1}"#,
            ),
            (r#"{"password":"hun\"ter2"}"#, r#"{"password":"****"}"#),
            (
                r#"{\"clientSecret\":\"zz\",\"b\":2}"#,
                r#"{\"clientSecret\":\"****\",\"b\":2}"#,
            ),
            ("Password='x y;z';Database=D", "Password='****';Database=D"),
            ("accessToken: x9, next", "accessToken: ****, next"),
            (
                "Authorization: Basic dXNlcjpwYXNz",
                "Authorization: Basic ****",
            ),
            (
                r#""authorization":"Bearer abc","x":1"#,
                r#""authorization":"Bearer ****","x":1"#,
            ),
            (
                "got eyJhbGciOiJIUzI1.eyJzdWIiOiIx.c2ln here",
                "got eyJ**** here",
            ),
            (r#"{"password":")x y"}"#, r#"{"password":"****"}"#),
            // cut off in the middle of the value
            (r#"{"password":"hunt"#, r#"{"password":"****""#),
        ] {
            assert_eq!(mask_secrets(given), wanted);
        }
        for plain in [
            "the token is missing",
            "Bearer of news",
            "password",
            "a basic functionality",
            r#"label "Password:" is missing"#,
            r#"role=textbox[name="Password:"] is hidden"#,
        ] {
            assert_eq!(mask_secrets(plain), plain);
        }
    }

    #[test]
    fn secrets_masked() {
        assert_eq!(
            mask_secrets("a pwd=abc;token: xyz"),
            "a pwd=****;token: ****"
        );
    }
}
