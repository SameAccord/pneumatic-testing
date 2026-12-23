//! Over-sharing API check: compares the JSON the app's API calls returned (recorded XHR/fetch
//! responses) with what the page actually shows, and lists fields that came back but are never
//! shown, ranking sensitive ones (SSN, DOB, phone, tokens...) higher. Values are never reported,
//! only field paths and masked values.
//!
//! Limitation: Blazor Server sends UI updates over a SignalR websocket, not JSON API calls, so
//! this check covers the XHR/fetch APIs a page calls (Blazor WebAssembly, REST endpoints,
//! dashboards), not the server-side render batches.

use std::sync::Arc;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::security::{Finding, SecurityReport, Severity};
use crate::sensitive::{self, Scanner, mask_by_key, sensitive_key, strip_query};
use crate::tab::Tab;

pub const NOTE: &str = "Compares recorded JSON API responses with the text and field values \
shown on the page. A field counts as shown when its value (or every word of it, or an ISO date \
as m/d/yyyy) appears on the page. Values shorter than 3 characters and booleans are not judged. \
Blazor Server UI updates travel over a SignalR websocket and are not covered.";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnshownField {
    pub path: String,
    /// why it is sensitive (pattern or key word), if it is
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sensitive: Option<String>,
    pub masked: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EndpointResult {
    pub url: String,
    pub status: i64,
    pub fields: usize,
    pub shown: usize,
    pub not_judged: usize,
    pub not_shown: Vec<UnshownField>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OvershareReport {
    pub url: String,
    pub endpoints: Vec<EndpointResult>,
    pub report: SecurityReport,
}

impl OvershareReport {
    pub fn to_markdown(&self) -> String {
        let mut out = self.report.to_markdown();
        out.push_str("\n## Endpoints\n\n| Endpoint | Fields | Shown | Not shown | Not judged |\n|---|---|---|---|---|\n");
        for e in &self.endpoints {
            out.push_str(&format!(
                "| {} {} | {} | {} | {} | {} |\n",
                e.status,
                e.url,
                e.fields,
                e.shown,
                e.not_shown.len(),
                e.not_judged
            ));
        }
        for e in &self.endpoints {
            if e.not_shown.is_empty() {
                continue;
            }
            out.push_str(&format!("\n**{}** returned but did not show:\n", e.url));
            for f in &e.not_shown {
                out.push_str(&format!(
                    "- `{}` {}{}\n",
                    f.path,
                    f.masked,
                    f.sensitive
                        .as_ref()
                        .map(|s| format!(" (sensitive: {s})"))
                        .unwrap_or_default()
                ));
            }
        }
        out
    }
}

/// Leaves of a JSON value as (path, last key, value as text). Arrays are capped at 50 items.
pub fn flatten(v: &Value) -> Vec<(String, String, String)> {
    fn walk(v: &Value, path: &str, key: &str, out: &mut Vec<(String, String, String)>) {
        if out.len() >= 5000 {
            return;
        }
        match v {
            Value::Object(m) => {
                for (k, x) in m {
                    walk(x, &format!("{path}.{k}"), k, out);
                }
            }
            Value::Array(a) => {
                for (i, x) in a.iter().take(50).enumerate() {
                    walk(x, &format!("{path}[{i}]"), key, out);
                }
            }
            Value::Null => {}
            Value::String(s) => out.push((path.into(), key.into(), s.clone())),
            other => out.push((path.into(), key.into(), other.to_string())),
        }
    }
    let mut out = Vec::new();
    walk(v, "$", "", &mut out);
    out
}

fn norm(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Is this value visible in the (normalized) page text? `None` when it cannot be judged.
pub fn is_shown(page: &str, value: &str) -> Option<bool> {
    let v = norm(value);
    if v.chars().count() < 3 || v == "true" || v == "false" {
        return None;
    }
    if page.contains(&v) {
        return Some(true);
    }
    // ISO date shown as m/d/yyyy or mm/dd/yyyy
    // `get`: the value is the server's, and may have other characters at these places
    if v.as_bytes().get(4) == Some(&b'-')
        && v.as_bytes().get(7) == Some(&b'-')
        && let (Some(y), Some(m), Some(d)) = (v.get(0..4), v.get(5..7), v.get(8..10))
    {
        let short = format!(
            "{}/{}/{y}",
            m.trim_start_matches('0'),
            d.trim_start_matches('0')
        );
        if page.contains(&format!("{m}/{d}/{y}")) || page.contains(&short) {
            return Some(true);
        }
    }
    // "Example, Alice" shown as "Alice Example": every word present
    let words: Vec<&str> = v
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.len() >= 2)
        .collect();
    Some(words.len() >= 2 && words.iter().all(|w| page.contains(w)))
}

/// Compare one response body with the page text.
pub fn analyze_body(
    scanner: &Scanner,
    page: &str,
    body: &Value,
) -> (usize, usize, usize, Vec<UnshownField>) {
    let page = norm(page);
    let leaves = flatten(body);
    let (mut shown, mut unjudged) = (0, 0);
    let mut not_shown = Vec::new();
    for (path, key, value) in &leaves {
        match is_shown(&page, value) {
            None => unjudged += 1,
            Some(true) => shown += 1,
            Some(false) => {
                let by_pattern = scanner.find(value, path).into_iter().next();
                let by_key = sensitive_key(key).or_else(|| sensitive_key(path));
                let (sensitive, masked) = match (by_pattern, by_key) {
                    (Some((p, m, _)), _) => (Some(p), m),
                    (None, Some(k)) => (Some(k.to_string()), mask_by_key(value)),
                    (None, None) => (None, mask_by_key(value)),
                };
                not_shown.push(UnshownField {
                    path: path.clone(),
                    sensitive,
                    masked,
                });
            }
        }
    }
    (leaves.len(), shown, unjudged, not_shown)
}

fn severity_of(reason: &str) -> Severity {
    match reason {
        "ssn" | "card" | "password" | "passwd" | "secret" | "token" | "apikey" | "creditcard"
        | "cardnumber" | "social" => Severity::High,
        _ => Severity::Medium,
    }
}

pub fn findings_for(url: &str, endpoints: &[EndpointResult]) -> Vec<Finding> {
    let mut out = Vec::new();
    for e in endpoints {
        let sens: Vec<&UnshownField> = e
            .not_shown
            .iter()
            .filter(|f| f.sensitive.is_some())
            .collect();
        if !sens.is_empty() {
            let sev = sens
                .iter()
                .map(|f| severity_of(f.sensitive.as_deref().unwrap_or("")))
                .max()
                .unwrap_or(Severity::Medium);
            out.push(Finding {
                id: "api-overshare-sensitive".into(),
                severity: sev,
                title: format!(
                    "{} returns {} sensitive field{} the page never shows",
                    e.url,
                    sens.len(),
                    if sens.len() == 1 { "" } else { "s" }
                ),
                detail: "The API sends data the screen does not need. Anyone with the session (or a browser extension, or the network log) can read it. Ask whether the endpoint can return only what the screen shows.".into(),
                evidence: sens
                    .iter()
                    .take(8)
                    .map(|f| format!("{} = {} ({})", f.path, f.masked, f.sensitive.as_deref().unwrap_or("")))
                    .collect::<Vec<_>>()
                    .join("; "),
                url: url.into(),
            });
        }
        let other = e.not_shown.len() - sens.len();
        if other > 0 {
            out.push(Finding {
                id: "api-overshare-fields".into(),
                severity: Severity::Info,
                title: format!(
                    "{} returns {other} other field(s) the page never shows",
                    e.url
                ),
                detail: "Not sensitive by name or pattern; listed so you can judge them.".into(),
                evidence: e
                    .not_shown
                    .iter()
                    .filter(|f| f.sensitive.is_none())
                    .take(10)
                    .map(|f| f.path.clone())
                    .collect::<Vec<_>>()
                    .join(", "),
                url: url.into(),
            });
        }
    }
    out.iter_mut().for_each(crate::security::mask_finding);
    out.sort_by_key(|f| std::cmp::Reverse(f.severity));
    out
}

/// Run the check on the current page and the JSON responses this tab recorded.
pub async fn check(tab: &Tab, max_bodies: usize) -> Result<OvershareReport> {
    let scanner = Scanner::default_ref();
    let page = Arc::new(
        tab.helpers("L.pageText()")
            .await?
            .as_str()
            .unwrap_or("")
            .to_string(),
    );
    let url = tab.url().await.unwrap_or_default();
    let mut endpoints = Vec::new();
    for (r, body) in sensitive::bodies(tab, max_bodies, 5_000_000, &["XHR", "Fetch"]).await {
        let Ok(json) = serde_json::from_str::<Value>(&body) else {
            continue;
        };
        let (fields, shown, not_judged, not_shown) = analyze_body(scanner, &page, &json);
        endpoints.push(EndpointResult {
            url: strip_query(&r.url),
            status: r.status,
            fields,
            shown,
            not_judged,
            not_shown,
        });
    }
    let url = crate::trace::mask_url(crate::sensitive::Scanner::default_ref(), &url);
    let findings = findings_for(&url, &endpoints);
    let mut note = NOTE.to_string();
    if endpoints.is_empty() {
        note.push_str(" No JSON API responses were recorded (or Chrome no longer holds their bodies): run the flow, then call this before navigating away.");
    }
    Ok(OvershareReport {
        url: url.clone(),
        endpoints,
        report: SecurityReport {
            url,
            findings,
            note,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_returned_but_unshown_fields() {
        let page = "Record search\nExample, Alice 03/12/1984\nREC-0042";
        let body = serde_json::json!({
            "id": "REC-0042", "name": "Alice Example", "dob": "1984-03-12",
            "ssn": "123-45-6789", "phone": "(555) 010-0199",
            "address": "12 Elm Street", "ward": "4B", "internalId": "a81f-22c9",
            "active": true
        });
        let (fields, shown, unjudged, not) = analyze_body(Scanner::default_ref(), page, &body);
        assert_eq!(fields, 9);
        assert_eq!(shown, 3, "id, name (as words), dob (as m/d/yyyy)");
        assert_eq!(unjudged, 2, "ward is 2 chars, active is a boolean");
        let paths: Vec<_> = not
            .iter()
            .map(|f| (f.path.as_str(), f.sensitive.as_deref()))
            .collect();
        assert_eq!(
            paths,
            vec![
                ("$.address", Some("address")),
                ("$.internalId", None),
                ("$.phone", Some("phone")),
                ("$.ssn", Some("ssn")),
            ]
        );
        let all = serde_json::to_string(&not).unwrap();
        assert!(!all.contains("078-05") && !all.contains("Elm") && !all.contains("a81f"));
        let eps = vec![EndpointResult {
            url: "http://x.test/api/record".into(),
            status: 200,
            fields,
            shown,
            not_judged: unjudged,
            not_shown: not,
        }];
        let f = findings_for("http://x.test/app", &eps);
        assert_eq!(f[0].severity, Severity::High);
        assert_eq!(f[1].severity, Severity::Info);
    }

    #[test]
    fn flatten_paths() {
        let v = serde_json::json!({"a": [{"b": 1}, {"b": null}], "c": "x"});
        let f = flatten(&v);
        assert_eq!(
            f,
            vec![
                ("$.a[0].b".into(), "b".into(), "1".into()),
                ("$.c".into(), "c".into(), "x".into())
            ]
        );
    }
}
