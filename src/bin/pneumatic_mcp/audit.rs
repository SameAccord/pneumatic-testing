//! A line per tool call in `<output-dir>/audit.jsonl`: when, which tool, its arguments
//! (masked, typed and sent values as a length only), whether it worked and how long it took.
//! Reviewers can see what an agent did with the browser, without what it typed.

use std::io::Write;
use std::path::Path;
use std::sync::Mutex;

use pneumatic::sensitive::{Scanner, mask_for_report, sensitive_key};
use serde_json::{Map, Value, json};

pub struct Audit {
    file: Option<Mutex<std::fs::File>>,
}

impl Audit {
    pub fn off() -> Self {
        Self { file: None }
    }

    pub fn open(path: &Path) -> anyhow::Result<Self> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        let f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?;
        Ok(Self {
            file: Some(Mutex::new(f)),
        })
    }

    pub fn record(
        &self,
        tool: &str,
        args: Option<&Map<String, Value>>,
        ok: bool,
        ms: u128,
        error: Option<&str>,
    ) {
        let Some(f) = &self.file else { return };
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let mut line = json!({
            "ts": ts,
            "tool": tool,
            "args": redact(tool, args),
            "ok": ok,
            "ms": ms,
        });
        if let Some(e) = error {
            let first = e.lines().next().unwrap_or("");
            line["error"] = Value::String(mask_for_report(first));
        }
        if let Ok(mut f) = f.lock() {
            let _ = writeln!(f, "{line}");
        }
    }
}

/// Arguments that hold what is typed into the page or sent to the server.
const SENT: &[&str] = &[
    "text",
    "value",
    "values",
    "promptText",
    "body",
    "headers",
    "form_set",
    "json_set",
    "query",
];

/// Tools whose `text` and `value` are looked for on the page, not typed into it.
const LOOKS: &[&str] = &["browser_wait_for", "browser_expect", "browser_tabs"];

/// Arguments as logged: what was typed or sent becomes its length, everything else is masked.
pub fn redact(tool: &str, args: Option<&Map<String, Value>>) -> Value {
    let Some(args) = args else {
        return Value::Null;
    };
    let looks = LOOKS.contains(&tool);
    Value::Object(
        args.iter()
            .map(|(k, v)| {
                let sent = SENT.contains(&k.as_str()) && !looks;
                // one letter at a time spells a password as well
                let letter = k == "key" && v.as_str().is_some_and(|s| s.chars().count() == 1);
                (k.clone(), hide(k, v, sent || letter))
            })
            .collect(),
    )
}

fn hide(key: &str, v: &Value, hidden: bool) -> Value {
    let hidden = hidden || is_secret_name(key);
    match v {
        Value::String(s) if hidden => json!(format!("({} characters)", s.chars().count())),
        Value::Number(_) if hidden => json!("(a number)"),
        Value::String(s) if s.contains("://") => {
            json!(pneumatic::trace::mask_url(Scanner::default_ref(), s))
        }
        Value::String(s) => json!(mask_for_report(s)),
        Value::Array(a) => a.iter().map(|v| hide(key, v, hidden)).collect(),
        Value::Object(o) => Value::Object(
            o.iter()
                .map(|(k, v)| (mask_for_report(k), hide(k, v, hidden)))
                .collect(),
        ),
        v => v.clone(),
    }
}

/// `password`, `api_token`... but not `password_selector`, which names a field.
fn is_secret_name(key: &str) -> bool {
    matches!(
        sensitive_key(key),
        Some("password" | "passwd" | "secret" | "token" | "apikey")
    ) && !key.ends_with("selector")
        && !key.ends_with("names")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_text_and_personal_data_never_reach_the_log() {
        let args: Map<String, Value> =
            serde_json::from_str(r#"{"ref":"e3","text":"hunter2-secret"}"#).unwrap();
        let v = redact("browser_type", Some(&args));
        assert_eq!(v["text"], "(14 characters)");
        assert_eq!(v["ref"], "e3");
        let args: Map<String, Value> =
            serde_json::from_str(r#"{"url":"http://127.0.0.1/p?ssn=123-45-6789"}"#).unwrap();
        let v = redact("browser_navigate", Some(&args));
        assert!(!v.to_string().contains("123-45"), "{v}");
        let args: Map<String, Value> = serde_json::from_str(
            r#"{"url":"http://a.test/x?token=zqzq1","body":"pin=zqzq2","key":"z",
                "headers":{"X-Key":"zqzq3"},"json_set":{"/a":"zqzq4","/n":7},"values":["zqzq5"],
                "spec":{"accounts":[{"user":"nurse","password":"zqzq6"}]},
                "password_selector":"input.login"}"#,
        )
        .unwrap();
        let v = redact("http_replay", Some(&args));
        assert!(!v.to_string().contains("zqzq"), "{v}");
        assert_eq!(v["key"], "(1 characters)");
        assert_eq!(v["json_set"]["/n"], "(a number)");
        assert_eq!(v["spec"]["accounts"][0]["user"], "nurse");
        assert_eq!(v["password_selector"], "input.login");
        // what is only looked for stays readable, and a named key is no text
        let args: Map<String, Value> =
            serde_json::from_str(r#"{"text":"Saved","key":"Enter"}"#).unwrap();
        let v = redact("browser_expect", Some(&args));
        assert_eq!((&v["text"], &v["key"]), (&json!("Saved"), &json!("Enter")));

        let dir = std::env::temp_dir().join(format!("pneumatic-audit-{}", std::process::id()));
        let path = dir.join("audit.jsonl");
        let a = Audit::open(&path).unwrap();
        a.record(
            "browser_click",
            Some(&args),
            false,
            12,
            Some("boom 123-45-6789\nmore"),
        );
        let text = std::fs::read_to_string(&path).unwrap();
        let line: Value = serde_json::from_str(text.trim()).unwrap();
        assert_eq!(line["tool"], "browser_click");
        assert_eq!(line["ok"], false);
        assert!(!text.contains("123-45"), "{text}");
        assert!(!text.contains("more"));
        let _ = std::fs::remove_dir_all(dir);
    }
}
