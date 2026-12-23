//! Turn recorded actions into a test script (the recorder side is `src/js/recorder.js`, the
//! command is `pneumatic-codegen`): a Rust test file for the `pneumatic_test` runner.
//!
//! Secret values (password fields, values that look like personal data) are never written into
//! the script: the generated code reads an environment variable instead.

use serde::{Deserialize, Serialize};

pub mod convert;

/// The in-page recorder; needs [`crate::tab::pneumatic_js`] loaded first.
pub const RECORDER_JS: &str = include_str!("js/recorder.js");

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Action {
    /// goto, click, dblclick, right_click, hover, fill, check, uncheck, select, press,
    /// drag (the drop target's selector goes in `value`), drag_by (`values` holds dx, dy),
    /// upload (`values` holds the file paths, relative to the folder the test runs in; with
    /// `value` set they are file names in that uploads folder instead, which the generated code
    /// keeps in an `UPLOAD_DIR` constant that `PNEUMATIC_UPLOAD_DIR` overrides; `dedupe` drops the
    /// click just before it, the one that opened the file chooser), wait
    /// (`value` holds milliseconds), todo (a step a converter could not translate: `value` holds
    /// the original text, written as a `TODO` comment), or an assertion from [`ASSERTIONS`]
    /// (`expect_text`, `expect_visible`...; the expected text goes in `value`)
    pub action: String,
    #[serde(default)]
    pub selector: Option<String>,
    #[serde(default)]
    pub value: Option<String>,
    #[serde(default)]
    pub values: Vec<String>,
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub secret: bool,
    #[serde(default)]
    pub dedupe: bool,
}

/// Where recorded uploads are read from unless the test says otherwise: the recorder knows
/// only the names of the files a person picked, so the test needs its own copies.
pub const UPLOAD_DIR: &str = "fixtures/uploads";

/// An `upload` from the page recorder: keep only the file names (whatever a page sends, no
/// folder or `..` gets into the test) and read them from the uploads folder `dir`.
pub fn upload_from(a: &mut Action, dir: &str) {
    a.values = a
        .values
        .iter()
        .filter_map(|v| {
            let n = v.rsplit(['/', '\\']).next()?.trim();
            (!n.is_empty() && n != "." && n != "..").then(|| n.to_string())
        })
        .collect();
    a.value = Some(dir.to_string());
}

/// Fold raw recorder events into steps: typing into one field becomes one fill, a keyboard
/// toggle right after the click that caused it is dropped, and a secret fill gets an
/// environment variable name.
/// A recorded number as code: `12.0` reads `12.0`, anything unparseable `0.0`.
fn num(v: Option<&String>) -> String {
    let n = v.and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0);
    format!("{n:?}")
}

/// Milliseconds for a wait step: a whole number, `0` when unparseable.
fn ms(v: Option<&str>) -> u64 {
    v.and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|n| n.is_finite() && *n > 0.0)
        .map(|n| n.round() as u64)
        .unwrap_or(0)
}

/// Text for a one-line comment.
fn one_line(v: Option<&str>) -> String {
    v.unwrap_or("")
        .split(['\n', '\r'])
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn coalesce(raw: &[Action]) -> Vec<Action> {
    let mut out: Vec<Action> = Vec::new();
    for a in raw {
        // the click that opened a file chooser: replayed, it would open the browser's file dialog
        if a.action == "upload" && a.dedupe && out.last().is_some_and(|l| l.action == "click") {
            out.pop();
        }
        if a.action == "dblclick" {
            // the browser reports a double click as click, click, dblclick: keep the last
            while out
                .last()
                .is_some_and(|l| l.action == "click" && l.selector == a.selector)
            {
                out.pop();
            }
        }
        if let Some(last) = out.last_mut() {
            if a.action == "fill" && last.action == "fill" && last.selector == a.selector {
                *last = a.clone();
                continue;
            }
            if a.dedupe
                && (last.action == "check" || last.action == "uncheck")
                && last.selector == a.selector
            {
                continue;
            }
        }
        out.push(a.clone());
    }
    let mut n = 0;
    for a in out.iter_mut() {
        if a.secret {
            n += 1;
            a.value = Some(if n == 1 {
                "PNEUMATIC_SECRET".into()
            } else {
                format!("PNEUMATIC_SECRET_{n}")
            });
        }
    }
    out
}

fn rs(s: &str) -> String {
    // a Rust string literal; raw strings keep selectors with quotes readable
    if s.contains('"') && !s.contains("\"#") {
        format!("r#\"{s}\"#")
    } else {
        format!("{s:?}")
    }
}

/// Generate a Rust test file from already coalesced steps.
pub fn generate(start_url: &str, steps: &[Action], name: &str) -> String {
    generate_with(start_url, steps, name, None)
}

/// Assertion steps [`generate`] writes: the action name and what it checks.
pub const ASSERTIONS: &[(&str, &str)] = &[
    ("expect_text", "element text equals value"),
    ("expect_contains", "element text contains value"),
    ("expect_value", "field value equals value"),
    ("expect_visible", "element is visible"),
    ("expect_hidden", "element is hidden or gone"),
    ("expect_title", "page title equals value"),
];

/// Like [`generate`]; with `base_url`, addresses under it are written relative to it, so the
/// test runs against any environment: `t.goto("/path")`, resolved against the runner's
/// `--base-url`.
pub fn generate_with(
    start_url: &str,
    steps: &[Action],
    name: &str,
    base_url: Option<&str>,
) -> String {
    generate_suite(
        &[TestSteps {
            name,
            start_url,
            steps,
        }],
        base_url,
    )
}

/// One test for [`generate_suite`].
#[derive(Debug, Clone, Copy)]
pub struct TestSteps<'a> {
    pub name: &'a str,
    pub start_url: &'a str,
    pub steps: &'a [Action],
}

/// Like [`generate_with`], for several tests in one file (names must differ after
/// [`sanitize_ident`]).
pub fn generate_suite(tests: &[TestSteps], base_url: Option<&str>) -> String {
    let base = base_url
        .map(|b| b.trim_end_matches('/'))
        .filter(|b| !b.is_empty());
    // the path under the base URL, when there is one and the address is under it
    let relative = |url: &str| -> Option<String> {
        let b = base?;
        let rest = url.strip_prefix(b)?;
        if rest.is_empty() {
            Some("/".into())
        } else if rest.starts_with(['/', '?', '#']) {
            Some(rest.to_string())
        } else {
            None
        }
    };
    let mut bodies: Vec<Vec<String>> = vec![Vec::new(); tests.len()];
    let all_steps = || tests.iter().flat_map(|t| t.steps.iter());
    let has_secret = all_steps().any(|a| a.secret);
    let has_expect = all_steps().any(|a| a.action.starts_with("expect_"));
    // the uploads folder, when a step names files in one
    let upload_dir = all_steps()
        .find(|a| a.action == "upload" && a.value.is_some())
        .and_then(|a| a.value.clone());
    let sel = |a: &Action| a.selector.clone().unwrap_or_default();
    // an expected or typed value: a literal, or an environment variable read for secrets
    let rs_val = |a: &Action| -> String {
        if a.secret {
            format!(
                "std::env::var({:?})?.as_str()",
                a.value.as_deref().unwrap_or("PNEUMATIC_SECRET")
            )
        } else {
            rs(a.value.as_deref().unwrap_or(""))
        }
    };
    let rs_goto = |url: &str| match relative(url) {
        Some(r) => format!("page.goto(&t.url({})).await?;", rs(&r)),
        None => format!("page.goto({}).await?;", rs(url)),
    };
    let steps = tests
        .iter()
        .enumerate()
        .flat_map(|(i, t)| t.steps.iter().map(move |a| (i, a)));
    for (ti, a) in steps {
        let line = match a.action.as_str() {
            "goto" => rs_goto(a.url.as_deref().unwrap_or("")),
            "click" => format!("page.click({}).await?;", rs(&sel(a))),
            "dblclick" => format!("page.dblclick({}).await?;", rs(&sel(a))),
            "right_click" => {
                format!("page.right_click({}).await?;", rs(&sel(a)))
            }
            "hover" => format!("page.hover({}, None).await?;", rs(&sel(a))),
            "drag" => format!(
                "page.drag_to({}, {}, &Default::default()).await?;",
                rs(&sel(a)),
                rs(a.value.as_deref().unwrap_or(""))
            ),
            "drag_by" => format!(
                "page.drag_by({}, {}, {}, &Default::default()).await?;",
                rs(&sel(a)),
                num(a.values.first()),
                num(a.values.get(1))
            ),
            "upload" => format!(
                "page.set_input_files({}, &[{}]).await?;",
                rs(&sel(a)),
                a.values
                    .iter()
                    .map(|v| match a.value {
                        Some(_) => format!("upload_file({})", rs(v)),
                        None => format!("std::path::PathBuf::from({})", rs(v)),
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            "check" => format!("page.set_checked({}, true).await?;", rs(&sel(a))),
            "uncheck" => {
                format!("page.set_checked({}, false).await?;", rs(&sel(a)))
            }
            "fill" if a.secret => format!(
                "page.fill({}, &std::env::var({:?})?).await?;",
                rs(&sel(a)),
                a.value.as_deref().unwrap_or("PNEUMATIC_SECRET")
            ),
            "fill" => format!(
                "page.fill({}, {}).await?;",
                rs(&sel(a)),
                rs(a.value.as_deref().unwrap_or(""))
            ),
            "select" => format!(
                "page.select_option({}, &[{}]).await?;",
                rs(&sel(a)),
                a.values
                    .iter()
                    .map(|v| rs(v))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            "press" => match &a.selector {
                Some(s) => format!(
                    "page.press_on({}, {}).await?;",
                    rs(s),
                    rs(a.key.as_deref().unwrap_or("Enter"))
                ),
                None => format!(
                    "page.press({}).await?;",
                    rs(a.key.as_deref().unwrap_or("Enter"))
                ),
            },
            "expect_text" => format!(
                "expect(&page, {}).to_have_text({}).await?;",
                rs(&sel(a)),
                rs_val(a)
            ),
            "expect_contains" => format!(
                "expect(&page, {}).to_contain_text({}).await?;",
                rs(&sel(a)),
                rs_val(a)
            ),
            "expect_value" => format!(
                "expect(&page, {}).to_have_value({}).await?;",
                rs(&sel(a)),
                rs_val(a)
            ),
            "expect_visible" => {
                format!("expect(&page, {}).to_be_visible().await?;", rs(&sel(a)))
            }
            "expect_hidden" => {
                format!("expect(&page, {}).to_be_hidden().await?;", rs(&sel(a)))
            }
            "expect_title" => format!(
                "pneumatic_test::expect_page(&page).to_have_title({}).await?;",
                rs_val(a)
            ),
            "wait" => format!(
                "tokio::time::sleep(std::time::Duration::from_millis({})).await;",
                ms(a.value.as_deref())
            ),
            "todo" => format!("// TODO: {}", one_line(a.value.as_deref())),
            other => format!("// unsupported step: {}", one_line(Some(other))),
        };
        bodies[ti].push(line);
    }
    let fnames: Vec<String> = tests.iter().map(|t| sanitize_ident(t.name)).collect();
    let mut s = String::new();
    s.push_str(if has_expect {
        "// Recorded with pneumatic-codegen. Review the selectors.\n"
    } else {
        "// Recorded with pneumatic-codegen. Review the selectors and add assertions.\n"
    });
    if has_secret {
        s.push_str(
            "// Secret values are read from environment variables; set them before running.\n",
        );
    }
    s.push_str("// Save as tests/<name>.rs with `[[test]] name = \"<name>\" harness = false` in Cargo.toml.\n");
    if has_expect {
        s.push_str("use pneumatic_test::{TestContext, expect};\n\n");
    } else {
        s.push_str("// Assert with pneumatic_test::expect(&page, \"#id\").to_have_text(\"...\").await?;\nuse pneumatic_test::TestContext;\n\n");
    }
    if let Some(d) = &upload_dir {
        s.push_str(UPLOAD_NOTE_RS);
        s.push_str(&format!("const UPLOAD_DIR: &str = {};\n\n", rs(d)));
        s.push_str(
            "fn upload_file(name: &str) -> std::path::PathBuf {\n    \
             std::env::var_os(\"PNEUMATIC_UPLOAD_DIR\")\n        \
             .map_or_else(|| UPLOAD_DIR.into(), std::path::PathBuf::from)\n        \
             .join(name)\n}\n\n",
        );
    }
    for ((t, body), fname) in tests.iter().zip(&bodies).zip(&fnames) {
        s.push_str(&format!(
            "async fn {fname}(t: TestContext) -> anyhow::Result<()> {{\n"
        ));
        match relative(t.start_url) {
            Some(r) => s.push_str(&format!("    let page = t.goto({}).await?;\n", rs(&r))),
            None => {
                s.push_str("    let page = t.page().await?;\n");
                s.push_str(&format!("    page.goto({}).await?;\n", rs(t.start_url)));
            }
        }
        for l in body {
            s.push_str(&format!("    {l}\n"));
        }
        s.push_str("    Ok(())\n}\n\n");
    }
    s.push_str(&format!("pneumatic_test::main!({});\n", fnames.join(", ")));
    s
}

const UPLOAD_NOTE_RS: &str = "// Uploads: the steps name files in UPLOAD_DIR (the PNEUMATIC_UPLOAD_DIR environment variable\n\
     // overrides it). Put synthetic test files with those names there, never real records.\n";

/// A lower_snake_case identifier for a test name (also used for its file name).
pub fn sanitize_ident(s: &str) -> String {
    let mut out: String = s
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    while out.contains("__") {
        out = out.replace("__", "_");
    }
    let out = out.trim_matches('_').to_string();
    if out.is_empty() || out.starts_with(|c: char| c.is_ascii_digit()) {
        format!("recorded_{out}")
    } else {
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(action: &str, sel: &str) -> Action {
        Action {
            action: action.into(),
            selector: Some(sel.into()),
            ..Default::default()
        }
    }

    #[test]
    fn typing_becomes_one_fill() {
        let mut f1 = a("fill", "label=\"Name\"");
        f1.value = Some("A".into());
        let mut f2 = f1.clone();
        f2.value = Some("Al".into());
        let mut f3 = f1.clone();
        f3.value = Some("Alice".into());
        let steps = coalesce(&[f1, f2, f3, a("click", "role=button[name=\"Save\"]")]);
        assert_eq!(steps.len(), 2);
        assert_eq!(steps[0].value.as_deref(), Some("Alice"));
    }

    #[test]
    fn a_double_click_replaces_its_two_clicks() {
        let steps = coalesce(&[
            a("click", "#other"),
            a("click", "#row"),
            a("click", "#row"),
            a("dblclick", "#row"),
        ]);
        let names: Vec<&str> = steps.iter().map(|s| s.action.as_str()).collect();
        assert_eq!(names, ["click", "dblclick"]);
    }

    #[test]
    fn mouse_steps() {
        let mut drag = a("drag", "#card");
        drag.value = Some("#done".into());
        let mut by = a("drag_by", "#thumb");
        by.values = vec!["40".into(), "-5.5".into()];
        let mut up = a("upload", "#file");
        up.values = vec!["files/report.csv".into()];
        let steps = [
            a("dblclick", "#row"),
            a("right_click", "#row"),
            a("hover", "#menu"),
            drag,
            by,
            up,
        ];
        let rs = generate("http://x/", &steps, "mouse");
        assert!(rs.contains(r##"page.dblclick("#row").await?;"##), "{rs}");
        assert!(rs.contains(r##"page.right_click("#row").await?;"##));
        assert!(rs.contains(r##"page.hover("#menu", None).await?;"##));
        assert!(rs.contains(r##"page.drag_to("#card", "#done", &Default::default()).await?;"##));
        assert!(
            rs.contains(r##"page.drag_by("#thumb", 40.0, -5.5, &Default::default()).await?;"##)
        );
        assert!(rs.contains(r##"page.set_input_files("#file", &[std::path::PathBuf::from("files/report.csv")]).await?;"##), "{rs}");
        assert!(!rs.contains("unsupported"));
    }

    /// What the page recorder sends for a drag onto a target, a drag by an offset and an
    /// upload opened from a button, as pneumatic-codegen turns it into steps.
    fn recorded_drags_and_uploads() -> Vec<Action> {
        let mut drag = a("drag", "testid=\"card-1\"");
        drag.value = Some("role=listitem[name=\"Done\"]".into());
        let mut by = a("drag_by", "role=slider[name=\"Volume\"]");
        by.values = vec!["60".into(), "0".into()];
        let mut up = a("upload", "label=\"Attachments\"");
        up.values = vec![
            "report.csv".into(),
            "C:\\Users\\x\\scan.png".into(),
            "..".into(),
        ];
        up.dedupe = true;
        upload_from(&mut up, UPLOAD_DIR);
        coalesce(&[
            drag,
            by,
            a("click", "role=button[name=\"Choose files\"]"),
            up,
        ])
    }

    #[test]
    fn recorded_upload_keeps_names_and_drops_the_chooser_click() {
        let steps = recorded_drags_and_uploads();
        let names: Vec<&str> = steps.iter().map(|s| s.action.as_str()).collect();
        assert_eq!(names, ["drag", "drag_by", "upload"]);
        assert_eq!(steps[2].values, ["report.csv", "scan.png"]);
        assert_eq!(steps[2].value.as_deref(), Some(UPLOAD_DIR));
        // without the chooser mark, a click before an upload stays
        let mut up = a("upload", "#f");
        upload_from(&mut up, UPLOAD_DIR);
        assert_eq!(coalesce(&[a("click", "#next"), up]).len(), 2);
    }

    #[test]
    fn recorded_drags_and_uploads_in_code() {
        let steps = recorded_drags_and_uploads();
        let rs = generate("http://x/", &steps, "attach");
        assert!(rs.contains(r##"page.drag_to(r#"testid="card-1""#, r#"role=listitem[name="Done"]"#, &Default::default()).await?;"##), "{rs}");
        assert!(rs.contains(r##"page.drag_by(r#"role=slider[name="Volume"]"#, 60.0, 0.0, &Default::default()).await?;"##), "{rs}");
        assert!(
            rs.contains(r#"const UPLOAD_DIR: &str = "fixtures/uploads";"#),
            "{rs}"
        );
        assert!(rs.contains(r#"std::env::var_os("PNEUMATIC_UPLOAD_DIR")"#));
        assert!(rs.contains(r##"page.set_input_files(r#"label="Attachments""#, &[upload_file("report.csv"), upload_file("scan.png")]).await?;"##), "{rs}");
        assert!(!rs.contains("Choose files"), "{rs}");
        // the folder is defined before the steps use it
        assert!(rs.find("const UPLOAD_DIR") < rs.find("set_input_files"));
        // paths without an uploads folder (converted scripts) are kept as written
        let mut conv = a("upload", "#f");
        conv.values = vec!["files/a.txt".into()];
        let rs = generate("http://x/", &[conv], "c");
        assert!(
            rs.contains(r#"std::path::PathBuf::from("files/a.txt")"#) && !rs.contains("UPLOAD_DIR"),
            "{rs}"
        );
    }

    #[test]
    fn keyboard_toggle_after_click_is_dropped() {
        let mut dup = a("check", "#agree");
        dup.dedupe = true;
        let steps = coalesce(&[a("check", "#agree"), dup]);
        assert_eq!(steps.len(), 1);
    }

    #[test]
    fn secrets_never_reach_the_script() {
        let mut pw = a("fill", "label=\"Password\"");
        pw.secret = true;
        pw.value = Some(String::new());
        let mut pw2 = a("fill", "label=\"PIN\"");
        pw2.secret = true;
        let steps = coalesce(&[pw, pw2]);
        assert_eq!(steps[0].value.as_deref(), Some("PNEUMATIC_SECRET"));
        assert_eq!(steps[1].value.as_deref(), Some("PNEUMATIC_SECRET_2"));
        let rs = generate("http://127.0.0.1:8080/", &steps, "login");
        assert!(rs.starts_with("// Recorded"), "{rs}");
        assert!(rs.contains("std::env::var(\"PNEUMATIC_SECRET\")?"), "{rs}");
        assert!(rs.contains("std::env::var(\"PNEUMATIC_SECRET_2\")?"));
    }

    #[test]
    fn rust_output() {
        let mut fill = a("fill", "label=\"Record number\"");
        fill.value = Some("42".into());
        let mut sel = a("select", "#status");
        sel.values = vec!["open".into()];
        let mut press = a("press", "#q");
        press.key = Some("Enter".into());
        let code = generate(
            "http://127.0.0.1:8080/",
            &[fill, a("click", "role=button[name=\"Search\"]"), sel, press],
            "Record search",
        );
        assert!(code.contains("async fn record_search(t: TestContext)"));
        assert!(code.contains(r##"page.fill(r#"label="Record number""#, "42").await?;"##));
        assert!(code.contains(r##"page.click(r#"role=button[name="Search"]"#).await?;"##));
        assert!(code.contains(r##"page.select_option("#status", &["open"]).await?;"##));
        assert!(code.contains(r##"page.press_on("#q", "Enter").await?;"##));
        assert!(
            code.trim_end()
                .ends_with("pneumatic_test::main!(record_search);")
        );
    }

    #[test]
    fn a_page_cannot_write_code_through_an_action_name() {
        // any script on a recorded page can call the recorder's binding with what it likes
        for nl in ["\n", "\r\n", "\r"] {
            let step = a(&format!("x{nl}std::process::exit(7);//"), "#a");
            let code = generate("http://x/", &[step], "x");
            let line = code.lines().find(|l| l.contains("exit(7)")).unwrap();
            assert!(line.trim_start().starts_with("//"), "{code}");
            assert!(!line.trim_end().contains('\r'), "{code}");
        }
    }

    #[test]
    fn rust_output_quotes_safely() {
        let mut fill = a("fill", "label=\"Name\"");
        fill.value = Some("O'Brien \\ \"x\"".into());
        // a raw string cannot hold `"#`: written escaped instead
        let mut hash = a("fill", "#n");
        hash.value = Some("a\"#b".into());
        let code = generate("http://x/", &[fill, hash, a("uncheck", "#a")], "x");
        assert!(
            code.contains(r##"page.fill(r#"label="Name""#, r#"O'Brien \ "x""#).await?;"##),
            "{code}"
        );
        assert!(
            code.contains(r##"page.fill("#n", "a\"#b").await?;"##),
            "{code}"
        );
        assert!(code.contains(r##"page.set_checked("#a", false).await?;"##));
    }

    fn expect_step(action: &str, sel: Option<&str>, value: Option<&str>) -> Action {
        Action {
            action: action.into(),
            selector: sel.map(Into::into),
            value: value.map(Into::into),
            ..Default::default()
        }
    }

    #[test]
    fn assertions() {
        let steps = vec![
            expect_step("expect_text", Some("#result .name"), Some("Example, Alice")),
            expect_step("expect_contains", Some("#status"), Some("Saved")),
            expect_step(
                "expect_value",
                Some("label=\"Record number\""),
                Some("REC-1"),
            ),
            expect_step("expect_visible", Some("role=button[name=\"Save\"]"), None),
            expect_step("expect_hidden", Some(".spinner"), None),
            expect_step("expect_title", None, Some("Records")),
        ];
        let r = generate("http://x/", &steps, "t");
        assert!(
            r.contains("use pneumatic_test::{TestContext, expect};"),
            "{r}"
        );
        assert!(r.contains(
            r##"expect(&page, "#result .name").to_have_text("Example, Alice").await?;"##
        ));
        assert!(r.contains(r##"expect(&page, "#status").to_contain_text("Saved").await?;"##));
        assert!(r.contains(
            r##"expect(&page, r#"label="Record number""#).to_have_value("REC-1").await?;"##
        ));
        assert!(
            r.contains(r##"expect(&page, r#"role=button[name="Save"]"#).to_be_visible().await?;"##)
        );
        assert!(r.contains(r#"expect(&page, ".spinner").to_be_hidden().await?;"#));
        assert!(
            r.contains(r#"pneumatic_test::expect_page(&page).to_have_title("Records").await?;"#)
        );
        assert!(!r.contains("unsupported"));
    }

    #[test]
    fn secret_expectations_read_the_environment() {
        let mut e = expect_step("expect_text", Some("#ssn"), Some("123-45-6789"));
        e.secret = true;
        let steps = coalesce(&[e]);
        let r = generate("http://x/", &steps, "t");
        assert!(!r.contains("6789"), "{r}");
        assert!(
            r.contains(r#"to_have_text(std::env::var("PNEUMATIC_SECRET")?.as_str())"#),
            "{r}"
        );
    }

    #[test]
    fn base_url_makes_addresses_relative() {
        let mut nav = a("goto", "");
        nav.selector = None;
        nav.url = Some("http://127.0.0.1:8099/records?id=1".into());
        let mut away = nav.clone();
        away.url = Some("https://other.example.test/x".into());
        let steps = vec![nav, away];
        let base = Some("http://127.0.0.1:8099/");
        let r = generate_with("http://127.0.0.1:8099/", &steps, "t", base);
        assert!(r.contains(r#"let page = t.goto("/").await?;"#), "{r}");
        assert!(r.contains(r#"page.goto(&t.url("/records?id=1")).await?;"#));
        assert!(r.contains(r#"page.goto("https://other.example.test/x").await?;"#));
        let l = generate_with("http://127.0.0.1:8099/login", &[], "t", base);
        assert!(l.contains(r#"let page = t.goto("/login").await?;"#), "{l}");
        // a look-alike host is not under the base
        let z = generate_with("http://127.0.0.1:80999/", &[], "t", base);
        assert!(
            z.contains(r#"page.goto("http://127.0.0.1:80999/").await?;"#),
            "{z}"
        );
    }

    #[test]
    fn idents() {
        assert_eq!(sanitize_ident("Record search!"), "record_search");
        assert_eq!(sanitize_ident("2fa"), "recorded_2fa");
    }
}
