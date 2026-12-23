//! Personal data the browser keeps after you move on: in page addresses (which end up in
//! history, server logs and bookmarks), in the `Referer` header sent to other sites, in
//! IndexedDB, and in responses the browser or a proxy may cache because they lack
//! `Cache-Control: no-store`.
//!
//! Web storage and cookies are covered by the personal-data scan (`sensitive`), and pages that
//! come back with the Back button after logout by the logout session check, so this module
//! does not repeat them.
//!
//! Like the other scans, this is passive: it reads what the browser already has. Values are
//! reported masked, with where they were found.

use serde::{Deserialize, Serialize};

use crate::security::{Finding, Severity};
use crate::sensitive::{Scanner, sensitive_key};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RequestRef {
    pub url: String,
    pub referer: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct IdbRecord {
    pub db: String,
    pub store: String,
    pub key: String,
    /// the record as JSON text
    pub text: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CachedResponse {
    pub url: String,
    pub resource_type: String,
    /// lower-cased headers: `cache-control`, `pragma`, `expires`
    pub cache_control: String,
    #[serde(default)]
    pub pragma: String,
    #[serde(default)]
    pub expires: String,
    /// the body text (or a part of it) to scan
    pub body: String,
}

/// Everything the check looks at, gathered from the browser by [`collect`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PersistenceFacts {
    pub page_url: String,
    /// addresses in this tab's back/forward history
    pub history: Vec<String>,
    pub requests: Vec<RequestRef>,
    pub indexed_db: Vec<IdbRecord>,
    pub responses: Vec<CachedResponse>,
}

fn origin(url: &str) -> String {
    url::Url::parse(url)
        .map(|u| u.origin().ascii_serialization())
        .unwrap_or_default()
}

/// Strip the address down to scheme, host and path, without query and fragment and with
/// personal data in the path masked, so the report never repeats a value.
pub fn safe_url(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(u) => {
            let path = crate::trace::mask_url(Scanner::default_ref(), u.path());
            let mut s = format!("{}{path}", u.origin().ascii_serialization());
            if u.query().is_some() {
                s.push_str("?...");
            }
            s
        }
        Err(_) => "(address)".into(),
    }
}

/// Personal data in an address: values matching a pattern anywhere (decoded), and query
/// parameters whose name says what they hold (`?dob=`, `?mrn=`).
pub fn url_hits(scanner: &Scanner, url: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let decoded = percent_decode(url);
    for (name, masked, _) in scanner.find(&decoded, url) {
        out.push((name, masked));
    }
    if let Ok(u) = url::Url::parse(url) {
        for (k, v) in u.query_pairs() {
            if v.is_empty()
                || out
                    .iter()
                    .any(|(_, m)| !m.is_empty() && v.contains(m.trim_start_matches('*')))
            {
                continue;
            }
            if let Some(word) = sensitive_key(&k)
                && !matches!(word, "token" | "secret" | "password" | "passwd" | "apikey")
                && scanner.find(&v, &k).is_empty()
            {
                out.push((format!("parameter {k}"), crate::sensitive::mask_by_key(&v)));
            }
        }
    }
    out
}

pub(crate) fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(hex) = s.get(i + 1..i + 3)
            && let Ok(b) = u8::from_str_radix(hex, 16)
        {
            out.push(b);
            i += 3;
            continue;
        }
        out.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Is a response allowed to be stored? `None` when it is safe (`no-store`).
fn cache_risk(r: &CachedResponse) -> Option<(Severity, String)> {
    let cc = r.cache_control.to_ascii_lowercase();
    if cc.contains("no-store") {
        return None;
    }
    if cc.contains("public") {
        return Some((
            Severity::High,
            format!(
                "Cache-Control is \"{}\": shared caches may keep it",
                r.cache_control
            ),
        ));
    }
    let max_age = cc
        .split(',')
        .filter_map(|p| {
            p.trim()
                .strip_prefix("max-age=")
                .or_else(|| p.trim().strip_prefix("s-maxage="))
        })
        .filter_map(|v| v.trim().parse::<i64>().ok())
        .max();
    if max_age.unwrap_or(0) > 0 && !cc.contains("private") {
        return Some((
            Severity::High,
            format!(
                "Cache-Control is \"{}\" without private or no-store",
                r.cache_control
            ),
        ));
    }
    Some((
        Severity::Medium,
        if cc.is_empty() {
            "no Cache-Control header, so the browser may keep it on disk".into()
        } else {
            format!(
                "Cache-Control is \"{}\" without no-store, so the browser may keep it on disk",
                r.cache_control
            )
        },
    ))
}

/// Judge the facts. Every value in the findings is masked.
pub fn analyze(facts: &PersistenceFacts, scanner: &Scanner) -> Vec<Finding> {
    let mut out = Vec::new();
    let page = &safe_url(&facts.page_url);
    let mut seen_urls = std::collections::BTreeSet::new();
    let mut urls: Vec<(&str, &str)> = vec![(facts.page_url.as_str(), "the current address")];
    urls.extend(
        facts
            .history
            .iter()
            .map(|u| (u.as_str(), "the tab's history")),
    );
    for (u, where_) in urls {
        if u.is_empty() || !seen_urls.insert(u.to_string()) {
            continue;
        }
        let hits = url_hits(scanner, u);
        if !hits.is_empty() {
            out.push(Finding {
                id: "persist.url".into(),
                severity: Severity::High,
                title: format!("Personal data in a page address ({where_})"),
                detail: "Values in addresses are kept in browser history, server and proxy logs, bookmarks and Referer headers. Send them in the request body or keep them server-side.".into(),
                evidence: format!(
                    "{}: {}",
                    safe_url(u),
                    hits.iter().map(|(n, m)| format!("{n} {m}")).collect::<Vec<_>>().join(", ")
                ),
                url: page.clone(),
            });
        }
    }
    let mut seen_ref = std::collections::BTreeSet::new();
    for r in &facts.requests {
        let hits = url_hits(scanner, &r.referer);
        if hits.is_empty() {
            continue;
        }
        let to = origin(&r.url);
        let from = origin(&r.referer);
        if !seen_ref.insert((to.clone(), safe_url(&r.referer))) {
            continue;
        }
        let cross = !to.is_empty() && to != from;
        out.push(Finding {
            id: "persist.referer".into(),
            severity: if cross { Severity::High } else { Severity::Low },
            title: if cross {
                format!("Personal data sent to {to} in the Referer header")
            } else {
                "Personal data in the Referer header (same site)".into()
            },
            detail: "The address of the page, with its values, goes out with each request it makes. Remove the values from the address or set Referrer-Policy: no-referrer or same-origin.".into(),
            evidence: format!(
                "{} -> {}: {}",
                safe_url(&r.referer),
                safe_url(&r.url),
                hits.iter().map(|(n, m)| format!("{n} {m}")).collect::<Vec<_>>().join(", ")
            ),
            url: page.clone(),
        });
    }
    for rec in &facts.indexed_db {
        let hits = scanner.find(&rec.text, &format!("{} {}", rec.store, rec.key));
        let key_word = sensitive_key(&rec.store).or_else(|| sensitive_key(&rec.key));
        if hits.is_empty() && key_word.is_none() {
            continue;
        }
        let what = if hits.is_empty() {
            format!(
                "a store or key named for {}",
                key_word.unwrap_or("personal data")
            )
        } else {
            hits.iter()
                .map(|(n, m, _)| format!("{n} {m}"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        out.push(Finding {
            id: "persist.indexeddb".into(),
            severity: if hits.is_empty() { Severity::Medium } else { Severity::High },
            title: format!("Personal data kept in IndexedDB ({} / {})", rec.db, rec.store),
            detail: "IndexedDB stays on disk after the tab closes and after logout unless the app clears it.".into(),
            evidence: format!("{}/{}[{}]: {what}", rec.db, rec.store, crate::sensitive::mask_by_key(&rec.key)),
            url: page.clone(),
        });
    }
    for r in &facts.responses {
        let hits = scanner.find(&r.body, &r.url);
        if hits.is_empty() {
            continue;
        }
        if let Some((sev, why)) = cache_risk(r) {
            let names: std::collections::BTreeSet<String> =
                hits.iter().map(|(n, _, _)| n.clone()).collect();
            out.push(Finding {
                id: "persist.cache".into(),
                severity: sev,
                title: format!(
                    "Response with personal data can be cached ({})",
                    if r.resource_type.is_empty() {
                        "response"
                    } else {
                        &r.resource_type
                    }
                ),
                detail: format!(
                    "{why}. Responses that carry personal data should send Cache-Control: no-store."
                ),
                evidence: format!(
                    "{}: holds {}",
                    safe_url(&r.url),
                    names.into_iter().collect::<Vec<_>>().join(", ")
                ),
                url: page.clone(),
            });
        }
    }
    out
}

pub const NOTE: &str = "Passive check of what the browser keeps: addresses and history, Referer headers, IndexedDB and cache headers on responses with personal data. Web storage and cookies are in the personal-data scan; Back after logout is in the logout session check. It supports a pen test and does not replace one.";

pub fn report(url: &str, findings: Vec<Finding>) -> crate::security::SecurityReport {
    crate::security::SecurityReport {
        url: url.into(),
        findings,
        note: NOTE.into(),
    }
}

/// Gather the facts from a tab: its history, recorded requests and responses (bodies of
/// documents, XHR and fetch), and up to `max_idb` IndexedDB records.
pub async fn collect(tab: &crate::tab::Tab, max_idb: usize) -> anyhow::Result<PersistenceFacts> {
    use chromiumoxide::cdp::browser_protocol::page::GetNavigationHistoryParams;
    let page_url = tab.url().await.unwrap_or_default();
    let history = match tab
        .page()
        .execute(GetNavigationHistoryParams::default())
        .await
    {
        Ok(h) => h.result.entries.iter().map(|e| e.url.clone()).collect(),
        Err(_) => Vec::new(),
    };
    let obs = tab.observations();
    let requests = obs
        .referers
        .iter()
        .map(|r| RequestRef {
            url: r.url.clone(),
            referer: r.referer.clone(),
        })
        .collect();
    let mut responses = Vec::new();
    for (r, body) in
        crate::sensitive::bodies(tab, 40, 2_000_000, &["Document", "XHR", "Fetch"]).await
    {
        responses.push(CachedResponse {
            url: r.url.clone(),
            resource_type: r.resource_type.clone(),
            cache_control: r.headers.get("cache-control").cloned().unwrap_or_default(),
            pragma: r.headers.get("pragma").cloned().unwrap_or_default(),
            expires: r.headers.get("expires").cloned().unwrap_or_default(),
            body,
        });
    }
    let indexed_db: Vec<IdbRecord> = serde_json::from_value(
        tab.helpers(&format!("await L.indexedDbDump({max_idb})"))
            .await?,
    )
    .unwrap_or_default();
    Ok(PersistenceFacts {
        page_url,
        history,
        requests,
        indexed_db,
        responses,
    })
}

/// Collect and judge in one step.
pub async fn scan(
    tab: &crate::tab::Tab,
    scanner: &Scanner,
) -> anyhow::Result<crate::security::SecurityReport> {
    let facts = collect(tab, 500).await?;
    Ok(report(&safe_url(&facts.page_url), analyze(&facts, scanner)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issues_and_clean() {
        let s = Scanner::default_ref();
        let bad = PersistenceFacts {
            page_url: "https://app.example.test/records?ssn=123-45-6789".into(),
            history: vec![
                "https://app.example.test/search?dob=01%2F02%2F1980&name=x".into(),
                "https://app.example.test/home".into(),
            ],
            requests: vec![RequestRef {
                url: "https://cdn.other.test/lib.js".into(),
                referer: "https://app.example.test/records?ssn=123-45-6789".into(),
            }],
            indexed_db: vec![IdbRecord {
                db: "app".into(),
                store: "people".into(),
                key: "1".into(),
                text: r#"{"email":"alice@example.com"}"#.into(),
            }],
            responses: vec![
                CachedResponse {
                    url: "https://app.example.test/api/person/1".into(),
                    resource_type: "XHR".into(),
                    cache_control: "max-age=600".into(),
                    body: r#"{"ssn":"123-45-6789"}"#.into(),
                    ..Default::default()
                },
                CachedResponse {
                    url: "https://app.example.test/api/person/2".into(),
                    resource_type: "XHR".into(),
                    cache_control: String::new(),
                    body: r#"{"phone":"(555) 010-0199"}"#.into(),
                    ..Default::default()
                },
            ],
        };
        let f = analyze(&bad, s);
        let ids: Vec<&str> = f.iter().map(|f| f.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "persist.url",
                "persist.url",
                "persist.referer",
                "persist.indexeddb",
                "persist.cache",
                "persist.cache"
            ],
            "{f:#?}"
        );
        assert_eq!(f[2].severity, Severity::High);
        assert_eq!(f[4].severity, Severity::High);
        assert_eq!(f[5].severity, Severity::Medium);
        let all = format!("{f:?}");
        assert!(
            !all.contains("123-45-6789") && !all.contains("alice@example.com"),
            "{all}"
        );

        let clean = PersistenceFacts {
            page_url: "https://app.example.test/records/view".into(),
            history: vec!["https://app.example.test/home".into()],
            requests: vec![RequestRef {
                url: "https://cdn.other.test/lib.js".into(),
                referer: "https://app.example.test/".into(),
            }],
            indexed_db: vec![IdbRecord {
                db: "app".into(),
                store: "settings".into(),
                key: "theme".into(),
                text: "\"dark\"".into(),
            }],
            responses: vec![CachedResponse {
                url: "https://app.example.test/api/person/1".into(),
                resource_type: "XHR".into(),
                cache_control: "no-store".into(),
                body: r#"{"ssn":"123-45-6789"}"#.into(),
                ..Default::default()
            }],
        };
        assert!(analyze(&clean, s).is_empty());
    }
}
