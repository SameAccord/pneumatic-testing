//! What the agent did in the browser, kept as test steps: every successful navigation, click,
//! fill, choice, key press and `browser_expect` assertion, each with a stable selector (never a
//! snapshot ref) and the element's fingerprint for healing later. `test_generate` turns it into
//! a Rust test (`pneumatic_test`) plus a `<name>.locators.json` file.

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use pneumatic::codegen::{self, Action};
use pneumatic::sensitive::Scanner;
use serde_json::{Map, Value};

pub struct Step {
    pub action: Action,
    pub fingerprint: Option<Value>,
}

#[derive(Default)]
pub struct Recording {
    steps: Vec<Step>,
}

/// Steps kept at most; older ones are dropped (an agent exploring for hours).
const MAX_STEPS: usize = 500;

impl Recording {
    pub fn push(&mut self, action: Action, fingerprint: Option<Value>) {
        if self.steps.len() >= MAX_STEPS {
            self.steps.remove(0);
        }
        self.steps.push(Step {
            action,
            fingerprint,
        });
    }

    pub fn goto(&mut self, url: &str) {
        self.push(
            Action {
                action: "goto".into(),
                url: Some(url.to_string()),
                ..Default::default()
            },
            None,
        );
    }

    pub fn clear(&mut self) -> usize {
        std::mem::take(&mut self.steps).len()
    }

    /// The steps a generated test will have, as a numbered list (secret values never shown).
    pub fn describe(&self) -> String {
        let steps = codegen::coalesce(&self.actions());
        // like generate: the test starts at the first page opened
        let steps = match steps.iter().position(|a| a.action == "goto") {
            Some(i) => &steps[i..],
            None => &steps[..0],
        };
        if steps.is_empty() {
            return "(nothing yet: start with browser_navigate)".into();
        }
        steps
            .iter()
            .enumerate()
            .map(|(i, a)| {
                let mut l = format!("{}. {}", i + 1, a.action);
                if let Some(u) = &a.url {
                    l.push_str(&format!(" {u}"));
                }
                if let Some(s) = &a.selector {
                    l.push_str(&format!(" `{s}`"));
                }
                if let Some(v) = &a.value {
                    if a.secret {
                        l.push_str(&format!(" (secret, from ${v})"));
                    } else {
                        l.push_str(&format!(" {:?}", Scanner::default_ref().mask_text(v)));
                    }
                }
                if !a.values.is_empty() {
                    l.push_str(&format!(" {:?}", a.values));
                }
                if let Some(k) = &a.key {
                    l.push_str(&format!(" {k}"));
                }
                l
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn actions(&self) -> Vec<Action> {
        self.steps.iter().map(|s| s.action.clone()).collect()
    }

    /// The test as code, and the fingerprints of the elements it uses (selector -> fingerprint,
    /// text masked).
    pub fn generate(&self, name: &str, base_url: Option<&str>) -> Result<(String, Value)> {
        let mut actions = self.actions();
        let Some(first) = actions.iter().position(|a| a.action == "goto") else {
            bail!("nothing recorded yet: start with browser_navigate");
        };
        // the test starts at the first page opened; anything before it is dropped
        let start = actions[first].url.clone().unwrap_or_default();
        actions.drain(..=first);
        let steps = codegen::coalesce(&actions);
        let code = codegen::generate_with(&start, &steps, name, base_url);
        let mut locators = Map::new();
        for s in &self.steps {
            if let (Some(sel), Some(fp)) = (&s.action.selector, &s.fingerprint) {
                locators.insert(sel.clone(), mask_strings(fp));
            }
        }
        Ok((code, Value::Object(locators)))
    }
}

/// Personal-data-like text in a fingerprint (a patient name on a button, say) is masked
/// before it is written anywhere.
fn mask_strings(v: &Value) -> Value {
    match v {
        Value::String(s) => Value::String(Scanner::default_ref().mask_text(s)),
        Value::Array(a) => Value::Array(a.iter().map(mask_strings).collect()),
        Value::Object(o) => Value::Object(
            o.iter()
                .map(|(k, v)| (k.clone(), mask_strings(v)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// File name of a generated test: `<name>.rs`.
pub fn file_name(name: &str) -> String {
    format!("{}.rs", codegen::sanitize_ident(name))
}

/// Write the test and its locators file into `dir`; returns both paths.
pub fn save(dir: &Path, name: &str, code: &str, locators: &Value) -> Result<(PathBuf, PathBuf)> {
    std::fs::create_dir_all(dir)?;
    let test = dir.join(file_name(name));
    let loc = dir.join(format!("{}.locators.json", codegen::sanitize_ident(name)));
    std::fs::write(&test, code)?;
    std::fs::write(&loc, serde_json::to_string_pretty(locators)?)?;
    Ok((test, loc))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn act(action: &str, sel: &str, value: Option<&str>) -> Action {
        Action {
            action: action.into(),
            selector: Some(sel.into()),
            value: value.map(Into::into),
            ..Default::default()
        }
    }

    #[test]
    fn generates_from_the_first_page_with_fingerprints() {
        let mut r = Recording::default();
        assert!(r.generate("x", None).is_err());
        r.push(act("click", "#early", None), None);
        r.goto("http://127.0.0.1:8099/");
        r.push(
            act("fill", "label=\"Record number\"", Some("REC-1")),
            Some(json!({"role": "textbox", "label": "Record number"})),
        );
        r.push(
            act("click", "role=button[name=\"Search\"]", None),
            Some(json!({"role": "button", "name": "Search", "text": "Patient 123-45-6789"})),
        );
        r.push(
            act("expect_text", "#result .name", Some("Example, Alice")),
            None,
        );
        let (code, loc) = r
            .generate("record search", Some("http://127.0.0.1:8099"))
            .unwrap();
        assert!(
            code.contains("async fn record_search(t: TestContext)"),
            "{code}"
        );
        assert!(code.contains(r#"let page = t.goto("/").await?;"#));
        assert!(
            !code.contains("#early"),
            "steps before the first page are dropped"
        );
        assert!(code.contains(r#"to_have_text("Example, Alice")"#));
        assert_eq!(loc["label=\"Record number\""]["label"], "Record number");
        let masked = loc["role=button[name=\"Search\"]"]["text"]
            .as_str()
            .unwrap();
        assert!(!masked.contains("123-45"), "{masked}");
        assert!(
            r.describe()
                .contains("2. fill `label=\"Record number\"` \"REC-1\"")
        );
        assert_eq!(file_name("record search"), "record_search.rs");
        assert_eq!(r.clear(), 5);
        assert_eq!(r.clear(), 0);
    }

    #[test]
    fn secrets_stay_out_of_the_listing() {
        let mut r = Recording::default();
        r.goto("http://127.0.0.1:8099/");
        let mut pw = act("fill", "label=\"Password\"", Some(""));
        pw.secret = true;
        r.push(pw, None);
        assert!(
            r.describe().contains("(secret, from $PNEUMATIC_SECRET)"),
            "{}",
            r.describe()
        );
    }
}
