//! Read a HAR file (HTTP Archive 1.2) into the same observations a live tab records, so the
//! passive scans can run on traffic from any tool: a Chrome or Edge DevTools export, Playwright's
//! `recordHar`, Selenium Wire, BrowserMob, Fiddler, Charles, OWASP ZAP.
//!
//! ```no_run
//! use pneumatic::{har, recorded, ScanKind, ScanOptions};
//! let pages = har::load("session.har".as_ref())?;
//! for p in &pages {
//!     for f in recorded::run(p, &recorded::SUPPORTED, &ScanOptions::default()) {
//!         println!("{}", f.line());
//!     }
//! }
//! # anyhow::Ok(())
//! ```
//!
//! Entries are grouped into pages by the HAR's `pages` list when it has one, otherwise by top
//! level documents. A resource's type comes from Chrome's `_resourceType` when present, then from
//! the `Sec-Fetch-Dest` request header, then from the MIME type. TLS details come from
//! Playwright's `_securityDetails` when present. A "sanitized" DevTools export leaves out
//! cookies and `Authorization` headers, so the cookie checks have nothing to look at in one.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result};
use base64::Engine;
use serde::Deserialize;

use crate::observe::{MixedRequest, Observations, RefererInfo, RequestSeen, ResponseInfo, TlsInfo};
use crate::recorded::{RecordedCookie, RecordedPage};
use crate::security::CookieFact;

/// Largest body kept for the scans.
pub const MAX_BODY_BYTES: usize = 5_000_000;

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Har {
    log: Log,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Log {
    pages: Vec<HarPage>,
    entries: Vec<Entry>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct HarPage {
    id: String,
    title: String,
    started_date_time: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Entry {
    pageref: Option<String>,
    started_date_time: String,
    request: Request,
    response: Response,
    #[serde(rename = "_resourceType")]
    resource_type: Option<String>,
    #[serde(rename = "_securityDetails")]
    security_details: Option<SecurityDetails>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Request {
    method: String,
    url: String,
    headers: Vec<NameValue>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Response {
    #[serde(deserialize_with = "lenient_i64")]
    status: i64,
    headers: Vec<NameValue>,
    cookies: Vec<HarCookie>,
    content: Content,
    #[serde(rename = "_securityDetails")]
    security_details: Option<SecurityDetails>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Content {
    mime_type: String,
    text: Option<String>,
    encoding: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct NameValue {
    name: String,
    value: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct HarCookie {
    name: String,
    value: String,
    domain: Option<String>,
    http_only: Option<bool>,
    secure: Option<bool>,
    same_site: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct SecurityDetails {
    protocol: String,
    subject_name: String,
    issuer: String,
    #[serde(deserialize_with = "lenient_f64")]
    valid_to: f64,
}

fn lenient_i64<'de, D: serde::Deserializer<'de>>(d: D) -> Result<i64, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    Ok(match v {
        serde_json::Value::Number(n) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f as i64))
            .unwrap_or(0),
        serde_json::Value::String(s) => s.trim().parse().unwrap_or(0),
        _ => 0,
    })
}

fn lenient_f64<'de, D: serde::Deserializer<'de>>(d: D) -> Result<f64, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    Ok(match v {
        serde_json::Value::Number(n) => n.as_f64().unwrap_or(0.0),
        serde_json::Value::String(s) => s.trim().parse().unwrap_or(0.0),
        _ => 0.0,
    })
}

/// Read a HAR file.
pub fn load(path: &Path) -> Result<Vec<RecordedPage>> {
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    // DevTools on Windows has written HAR files with a byte order mark
    let text = String::from_utf8_lossy(&bytes);
    parse(text.trim_start_matches('\u{feff}'))
        .with_context(|| format!("reading {} as HAR", path.display()))
}

/// Parse HAR text into pages.
pub fn parse(text: &str) -> Result<Vec<RecordedPage>> {
    let har: Har = serde_json::from_str(text).context("not HAR JSON")?;
    if har.log.entries.is_empty() {
        return Ok(Vec::new());
    }
    let groups = group(&har.log);
    let mut out = Vec::new();
    for (page, entries) in groups {
        if entries.is_empty() {
            continue;
        }
        out.push(build_page(page, &entries));
    }
    Ok(out)
}

/// Entries split into pages: by `pageref` when the HAR lists pages, then at each top-level
/// navigation. Playwright and some other tools write one HAR page per browser tab, so a tab that
/// went from the sign-in page to the app is two pages here. A top-level navigation is a request
/// with `Sec-Fetch-Dest: document`, or, in a HAR without pages, any document that is not an
/// iframe. A redirect chain stays together.
type Group<'a> = (Option<&'a HarPage>, Vec<(usize, &'a Entry)>);

fn group(log: &Log) -> Vec<Group<'_>> {
    let mut entries: Vec<(usize, &Entry)> = log.entries.iter().enumerate().collect();
    entries.sort_by(|a, b| {
        parse_time(&a.1.started_date_time)
            .partial_cmp(&parse_time(&b.1.started_date_time))
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.0.cmp(&b.0))
    });
    let by_ref = !log.pages.is_empty() && entries.iter().any(|(_, e)| e.pageref.is_some());
    let mut tabs: Vec<Group<'_>> = Vec::new();
    if by_ref {
        tabs = log.pages.iter().map(|p| (Some(p), Vec::new())).collect();
        let mut last = 0usize;
        for (i, e) in entries {
            let at = e
                .pageref
                .as_deref()
                .and_then(|r| log.pages.iter().position(|p| p.id == r))
                .unwrap_or(last);
            tabs[at].1.push((i, e));
            last = at;
        }
    } else {
        tabs.push((None, entries));
    }
    let mut out = Vec::new();
    for (page, list) in tabs {
        let mut first = true;
        let mut cur: Vec<(usize, &Entry)> = Vec::new();
        let mut after_redirect = false;
        for (i, e) in list {
            let top = match header(&e.request.headers, "sec-fetch-dest") {
                Some(d) => d.eq_ignore_ascii_case("document"),
                // a HAR with pages already has one per navigation (DevTools)
                None => !by_ref && resource_type(e) == "Document",
            };
            if top && !after_redirect && !cur.is_empty() {
                out.push((if first { page } else { None }, std::mem::take(&mut cur)));
                first = false;
            }
            if top {
                after_redirect = (300..400).contains(&e.response.status);
            }
            cur.push((i, e));
        }
        if !cur.is_empty() {
            out.push((if first { page } else { None }, cur));
        }
    }
    out
}

fn header<'a>(h: &'a [NameValue], name: &str) -> Option<&'a str> {
    h.iter()
        .find(|nv| nv.name.eq_ignore_ascii_case(name))
        .map(|nv| nv.value.as_str())
}

/// CDP's resource type name for an entry.
fn resource_type(e: &Entry) -> String {
    if let Some(t) = e.resource_type.as_deref().filter(|t| !t.is_empty()) {
        return match t.to_ascii_lowercase().as_str() {
            "xhr" => "XHR".into(),
            "websocket" => "WebSocket".into(),
            "texttrack" => "TextTrack".into(),
            "eventsource" => "EventSource".into(),
            "signedexchange" => "SignedExchange".into(),
            "cspviolationreport" => "CSPViolationReport".into(),
            other => {
                let mut c = other.chars();
                c.next()
                    .map(|f| f.to_ascii_uppercase().to_string() + c.as_str())
                    .unwrap_or_default()
            }
        };
    }
    if let Some(dest) = header(&e.request.headers, "sec-fetch-dest") {
        let t = match dest.to_ascii_lowercase().as_str() {
            "document" | "iframe" | "frame" | "embed" | "object" => "Document",
            "script" | "worker" | "sharedworker" | "serviceworker" => "Script",
            "style" => "Stylesheet",
            "image" => "Image",
            "font" => "Font",
            "audio" | "video" | "track" => "Media",
            "manifest" => "Manifest",
            "empty" => "Fetch",
            _ => "",
        };
        if !t.is_empty() {
            return t.into();
        }
    }
    let m = e.response.content.mime_type.to_ascii_lowercase();
    if m.contains("html") && e.request.method.eq_ignore_ascii_case("GET") {
        "Document"
    } else if m.contains("json") || m.contains("xml") {
        "XHR"
    } else if m.contains("javascript") || m.contains("ecmascript") {
        "Script"
    } else if m.contains("css") {
        "Stylesheet"
    } else if m.starts_with("image/") {
        "Image"
    } else if m.starts_with("font/") || m.contains("woff") {
        "Font"
    } else {
        "Other"
    }
    .into()
}

fn texty(mime: &str) -> bool {
    let m = mime.to_ascii_lowercase();
    m.is_empty()
        || m.contains("json")
        || m.starts_with("text/")
        || m.contains("javascript")
        || m.contains("xml")
        || m.contains("html")
}

fn body_text(c: &Content) -> Option<String> {
    let text = c.text.as_deref()?;
    if !texty(&c.mime_type) {
        return None;
    }
    let s = if c
        .encoding
        .as_deref()
        .is_some_and(|e| e.eq_ignore_ascii_case("base64"))
    {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(text.trim())
            .ok()?;
        String::from_utf8(bytes).ok()?
    } else {
        text.to_string()
    };
    (s.len() <= MAX_BODY_BYTES).then_some(s)
}

fn host_of(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
        .unwrap_or_default()
}

/// Does a cookie for `domain` go to `host`?
fn domain_match(host: &str, domain: &str) -> bool {
    let d = domain.trim_start_matches('.').to_ascii_lowercase();
    !d.is_empty() && (host == d || host.ends_with(&format!(".{d}")))
}

/// One `Set-Cookie` value.
pub fn parse_set_cookie(header: &str, default_domain: &str) -> Option<RecordedCookie> {
    let mut parts = header.split(';');
    let (name, value) = parts.next()?.split_once('=')?;
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    let mut c = RecordedCookie {
        fact: CookieFact {
            name: name.to_string(),
            domain: default_domain.to_string(),
            ..Default::default()
        },
        value: value.trim().trim_matches('"').to_string(),
    };
    for p in parts {
        let (k, v) = p.split_once('=').unwrap_or((p, ""));
        match k.trim().to_ascii_lowercase().as_str() {
            "secure" => c.fact.secure = true,
            "httponly" => c.fact.http_only = true,
            "domain" if !v.trim().is_empty() => c.fact.domain = v.trim().to_string(),
            "samesite" => {
                let v = v.trim().to_ascii_lowercase();
                c.fact.same_site = match v.as_str() {
                    "strict" => "Strict",
                    "lax" => "Lax",
                    "none" => "None",
                    _ => "",
                }
                .into();
            }
            _ => {}
        }
    }
    Some(c)
}

fn build_page(page: Option<&HarPage>, entries: &[(usize, &Entry)]) -> RecordedPage {
    let types: Vec<String> = entries.iter().map(|(_, e)| resource_type(e)).collect();
    let docs: Vec<usize> = (0..entries.len())
        .filter(|&i| types[i] == "Document")
        .collect();
    let main = docs
        .iter()
        .copied()
        .find(|&i| !(300..400).contains(&entries[i].1.response.status))
        .or_else(|| docs.first().copied());
    // the documents up to the main one are its redirect chain
    let history: Vec<String> = match main {
        Some(m) => docs
            .iter()
            .copied()
            .filter(|&i| i <= m)
            .map(|i| entries[i].1.request.url.clone())
            .collect(),
        None => Vec::new(),
    };
    let url = main
        .map(|i| entries[i].1.request.url.clone())
        .or_else(|| page.map(|p| p.title.clone()).filter(|t| t.contains("://")))
        .unwrap_or_else(|| entries[0].1.request.url.clone());
    let time = page
        .map(|p| parse_time(&p.started_date_time))
        .filter(|t| *t > 0.0)
        .unwrap_or_else(|| parse_time(&entries[0].1.started_date_time));
    let page_host = host_of(&url);
    let https = url.starts_with("https://");

    let mut obs = Observations::default();
    let mut bodies = BTreeMap::new();
    let mut cookies: Vec<RecordedCookie> = Vec::new();
    for (n, (i, e)) in entries.iter().enumerate() {
        let rt = types[n].clone();
        let id = format!("har-{i}");
        let t = parse_time(&e.started_date_time);
        let req_url = e.request.url.clone();
        obs.requests.push(RequestSeen {
            request_id: id.clone(),
            time: t,
            url: req_url.clone(),
            method: e.request.method.clone(),
            resource_type: rt.clone(),
        });
        if matches!(rt.as_str(), "Document" | "XHR" | "Fetch") {
            obs.record_method(id.clone(), e.request.method.clone());
        }
        if let Some(r) = header(&e.request.headers, "referer") {
            obs.referers.push(RefererInfo {
                url: req_url.clone(),
                referer: r.to_string(),
                resource_type: rt.clone(),
            });
        }
        if https && req_url.starts_with("http://") {
            let active = matches!(
                rt.as_str(),
                "Script" | "Stylesheet" | "XHR" | "Fetch" | "Document" | "Font" | "WebSocket"
            );
            obs.mixed_content.push(MixedRequest {
                url: req_url.clone(),
                kind: if active {
                    "blockable"
                } else {
                    "optionally-blockable"
                }
                .into(),
                resource_type: rt.clone(),
            });
        }
        let r = &e.response;
        if r.status <= 0 {
            // never answered (blocked, failed or cancelled)
            continue;
        }
        let keep = matches!(rt.as_str(), "Document" | "XHR" | "Fetch");
        let mut headers: BTreeMap<String, String> = BTreeMap::new();
        for h in &r.headers {
            let k = h.name.to_ascii_lowercase();
            if !keep && !(rt == "Script" && (k == "sourcemap" || k == "x-sourcemap")) {
                continue;
            }
            headers
                .entry(k.clone())
                .and_modify(|v| {
                    v.push_str(if k == "set-cookie" { "\n" } else { ", " });
                    v.push_str(&h.value);
                })
                .or_insert_with(|| h.value.clone());
        }
        // Playwright writes `{}` for plain HTTP
        let sd = e
            .security_details
            .as_ref()
            .or(r.security_details.as_ref())
            .filter(|d| !d.protocol.is_empty());
        obs.responses.push(ResponseInfo {
            request_id: id.clone(),
            time: t,
            url: req_url.clone(),
            status: r.status,
            mime: r
                .content
                .mime_type
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_string(),
            resource_type: rt.clone(),
            headers,
            security_state: String::new(),
            tls: sd.map(|d| TlsInfo {
                protocol: d.protocol.clone(),
                cipher: String::new(),
                subject: d.subject_name.clone(),
                issuer: d.issuer.clone(),
                valid_to: d.valid_to,
            }),
        });
        if matches!(rt.as_str(), "Document" | "XHR" | "Fetch" | "Script")
            && !(300..400).contains(&r.status)
            && r.status != 204
            && let Some(b) = body_text(&r.content)
        {
            bodies.insert(id.clone(), b);
        }
        // cookies the server set that the page would hold
        let host = host_of(&req_url);
        let mut set: Vec<RecordedCookie> = r
            .headers
            .iter()
            .filter(|h| h.name.eq_ignore_ascii_case("set-cookie"))
            .flat_map(|h| h.value.lines().map(str::to_string).collect::<Vec<_>>())
            .filter_map(|v| parse_set_cookie(&v, &host))
            .collect();
        if set.is_empty() {
            set = r
                .cookies
                .iter()
                .filter(|c| !c.name.is_empty())
                .map(|c| RecordedCookie {
                    fact: CookieFact {
                        name: c.name.clone(),
                        domain: c.domain.clone().unwrap_or_else(|| host.clone()),
                        secure: c.secure.unwrap_or(false),
                        http_only: c.http_only.unwrap_or(false),
                        same_site: c.same_site.clone().unwrap_or_default(),
                    },
                    value: c.value.clone(),
                })
                .collect();
        }
        for c in set {
            if !domain_match(&page_host, &c.fact.domain) {
                continue;
            }
            cookies.retain(|o| !(o.fact.name == c.fact.name && o.fact.domain == c.fact.domain));
            cookies.push(c);
        }
    }
    RecordedPage {
        url,
        time,
        obs,
        bodies,
        cookies,
        history,
    }
}

/// RFC 3339 / ISO 8601 date-time (`2026-12-16T10:11:12.345Z`, `+01:00` offsets) to seconds
/// since the Unix epoch; 0 when it does not parse.
pub fn parse_time(s: &str) -> f64 {
    fn num(s: &str) -> Option<i64> {
        s.parse().ok()
    }
    let s = s.trim();
    let Some((date, time)) = s.split_once(['T', ' ']) else {
        return 0.0;
    };
    let d: Vec<&str> = date.split('-').collect();
    let (Some(y), Some(mo), Some(da)) = (
        d.first().and_then(|x| num(x)),
        d.get(1).and_then(|x| num(x)),
        d.get(2).and_then(|x| num(x)),
    ) else {
        return 0.0;
    };
    // split off the zone
    let (clock, offset) = if let Some(c) = time.strip_suffix(['Z', 'z']) {
        (c, 0i64)
    } else if let Some(i) = time.rfind(['+', '-']) {
        let (c, z) = time.split_at(i);
        let sign = if z.starts_with('-') { -1 } else { 1 };
        let z = &z[1..];
        let (zh, zm) = z
            .split_once(':')
            .or_else(|| z.split_at_checked(2))
            .unwrap_or((z, ""));
        (
            c,
            sign * (num(zh).unwrap_or(0) * 3600 + num(zm).unwrap_or(0) * 60),
        )
    } else {
        (time, 0)
    };
    let c: Vec<&str> = clock.split(':').collect();
    let h = c.first().and_then(|x| num(x)).unwrap_or(0);
    let mi = c.get(1).and_then(|x| num(x)).unwrap_or(0);
    let sec: f64 = c.get(2).and_then(|x| x.parse().ok()).unwrap_or(0.0);
    // days from civil (Howard Hinnant)
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = if y2 >= 0 { y2 } else { y2 - 399 } / 400;
    let yoe = y2 - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + da - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    (days * 86_400 + h * 3600 + mi * 60 - offset) as f64 + sec
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recorded;
    use crate::scans::{ScanKind, ScanOptions};

    #[test]
    fn times() {
        assert_eq!(parse_time("1970-01-01T00:00:00Z"), 0.0);
        assert_eq!(parse_time("2026-12-16T10:00:00.500Z"), 1_797_415_200.5);
        assert_eq!(parse_time("2026-12-16T11:00:00+01:00"), 1_797_415_200.0);
        assert_eq!(parse_time("2026-12-16T05:00:00-05:00"), 1_797_415_200.0);
        assert_eq!(parse_time("nonsense"), 0.0);
    }

    #[test]
    fn set_cookie() {
        let c = parse_set_cookie(
            "sid=abc; Path=/; Secure; HttpOnly; SameSite=lax",
            "app.example.test",
        )
        .unwrap();
        assert_eq!(c.fact.name, "sid");
        assert_eq!(c.value, "abc");
        assert!(c.fact.secure && c.fact.http_only);
        assert_eq!(c.fact.same_site, "Lax");
        assert_eq!(c.fact.domain, "app.example.test");
        let c = parse_set_cookie("pref=1; Domain=.example.test", "app.example.test").unwrap();
        assert_eq!(c.fact.domain, ".example.test");
        assert!(!c.fact.secure);
        assert!(parse_set_cookie("garbage", "x").is_none());
        assert!(domain_match("app.example.test", ".example.test"));
        assert!(!domain_match("app.example.test", "other.test"));
    }

    #[allow(clippy::too_many_arguments)]
    fn entry(
        page: Option<&str>,
        t: &str,
        url: &str,
        rtype: Option<&str>,
        status: i64,
        mime: &str,
        headers: &str,
        body: &str,
    ) -> String {
        format!(
            r#"{{"pageref":{pr},"startedDateTime":"{t}","request":{{"method":"GET","url":"{url}","headers":[{{"name":"Referer","value":"https://app.example.test/patients?ssn=123-45-6789"}}]}},
            "response":{{"status":{status},"headers":{headers},"cookies":[],"content":{{"mimeType":"{mime}","text":{body}}}}}{rt}}}"#,
            pr = page.map(|p| format!("\"{p}\"")).unwrap_or("null".into()),
            body = serde_json::to_string(body).unwrap(),
            rt = rtype
                .map(|r| format!(r#","_resourceType":"{r}""#))
                .unwrap_or_default(),
        )
    }

    fn sample(with_pages: bool) -> String {
        let p = |id: &'static str| with_pages.then_some(id);
        let doc_headers = r#"[{"name":"Content-Type","value":"text/html"},{"name":"Server","value":"Kestrel"},{"name":"X-Powered-By","value":"ASP.NET"},
            {"name":"set-cookie","value":"session=synthetic-session-1; Path=/"},{"name":"Set-Cookie","value":"tracker=1; Domain=ads.example.test"}]"#;
        let entries = [
            entry(
                p("page_1"),
                "2026-12-16T10:00:00.000Z",
                "https://app.example.test/login",
                Some("document"),
                302,
                "text/html",
                "[]",
                "",
            ),
            entry(
                p("page_1"),
                "2026-12-16T10:00:00.100Z",
                "https://app.example.test/home",
                None,
                200,
                "text/html; charset=utf-8",
                doc_headers,
                r#"<html><body><form action="http://app.example.test/post" method="post"><input type="password" name="pw"></form>
                <input type="hidden" name="ssn" value="123-45-6789"></body></html>"#,
            ),
            entry(
                p("page_1"),
                "2026-12-16T10:00:00.200Z",
                "http://cdn.example.test/lib.js",
                Some("script"),
                200,
                "application/javascript",
                "[]",
                "var a=1;",
            ),
            entry(
                p("page_1"),
                "2026-12-16T10:00:00.300Z",
                "https://app.example.test/api/patient/7",
                Some("fetch"),
                500,
                "application/json",
                r#"[{"name":"Access-Control-Allow-Origin","value":"*"}]"#,
                r#"{"error":"System.NullReferenceException: Object reference not set\n   at App.Controllers.PatientController.Get() in C:\\src\\App\\PatientController.cs:line 42"}"#,
            ),
            entry(
                p("page_2"),
                "2026-12-16T10:01:00.000Z",
                "https://app.example.test/next",
                Some("document"),
                200,
                "text/html",
                "[]",
                "<p>ok</p>",
            ),
        ];
        let pages = if with_pages {
            r#""pages":[{"id":"page_1","title":"https://app.example.test/login","startedDateTime":"2026-12-16T10:00:00.000Z"},
                       {"id":"page_2","title":"Next","startedDateTime":"2026-12-16T10:01:00.000Z"}],"#
        } else {
            ""
        };
        format!(
            r#"{{"log":{{"version":"1.2",{pages}"entries":[{}]}}}}"#,
            entries.join(",")
        )
    }

    #[test]
    fn pages_from_pagerefs_and_from_documents() {
        for with_pages in [true, false] {
            let pages = parse(&sample(with_pages)).unwrap();
            assert_eq!(pages.len(), 2, "with_pages={with_pages}");
            let p = &pages[0];
            assert_eq!(
                p.url, "https://app.example.test/home",
                "the redirect target is the page"
            );
            assert_eq!(
                p.history,
                [
                    "https://app.example.test/login",
                    "https://app.example.test/home"
                ]
            );
            assert_eq!(p.time, parse_time("2026-12-16T10:00:00.000Z"));
            assert_eq!(p.obs.responses.len(), 4);
            let home = &p.obs.responses[1];
            assert_eq!(
                home.resource_type, "Document",
                "inferred from the MIME type"
            );
            assert_eq!(home.mime, "text/html");
            assert_eq!(home.headers["server"], "Kestrel");
            assert!(home.headers["set-cookie"].contains('\n'));
            assert_eq!(
                p.obs.responses[2].headers.len(),
                0,
                "scripts keep only source map headers"
            );
            assert_eq!(p.obs.mixed_content.len(), 1);
            assert_eq!(p.obs.mixed_content[0].kind, "blockable");
            assert_eq!(
                p.cookies.len(),
                1,
                "the ads.example.test cookie is not the page's"
            );
            assert_eq!(p.cookies[0].fact.name, "session");
            assert!(p.html().unwrap().contains("type=\"password\""));
            assert_eq!(pages[1].url, "https://app.example.test/next");
        }
    }

    #[test]
    fn scans_find_the_issues() {
        let pages = parse(&sample(true)).unwrap();
        let f = recorded::run(&pages[0], &recorded::SUPPORTED, &ScanOptions::default());
        let ids: Vec<String> = f
            .iter()
            .map(|f| format!("{}/{}", f.scan.name(), f.finding.id))
            .collect();
        for want in [
            "security/header.csp_missing",
            "security/cookie.secure",
            "security/form.password_http_action",
            "security/cors.wildcard",
            "leaks/leak-stack-dotnet",
        ] {
            assert!(
                ids.iter().any(|i| i.starts_with(want)),
                "{want} missing from {ids:?}"
            );
        }
        assert!(
            ids.iter()
                .any(|i| i.starts_with("security/transport.mixed_content")),
            "{ids:?}"
        );
        assert!(
            ids.iter()
                .any(|i| i.starts_with("sensitive/sensitive-ssn-hidden")),
            "{ids:?}"
        );
        assert!(ids.iter().any(|i| i.starts_with("persistence/")), "{ids:?}");
        // never the full value
        let all = serde_json::to_string(&f).unwrap();
        assert!(!all.contains("123-45-6789"), "{all}");
        assert!(!all.contains("synthetic-session-1"), "{all}");
        // the clean second page has no CSP either, but no cookies, forms or leaks
        let f2 = recorded::run(&pages[1], &[ScanKind::Leaks], &ScanOptions::default());
        assert!(f2.is_empty(), "{f2:?}");
    }

    #[test]
    fn one_har_page_per_tab_is_split_at_navigations() {
        let e = |t: &str, url: &str, dest: &str, status: i64| {
            format!(
                r#"{{"pageref":"page@1","startedDateTime":"{t}","request":{{"method":"GET","url":"{url}","headers":[{{"name":"sec-fetch-dest","value":"{dest}"}}]}},
                "response":{{"status":{status},"headers":[],"content":{{"mimeType":"text/html","text":"<p>x</p>"}}}},"_securityDetails":{{}}}}"#
            )
        };
        let har = format!(
            r#"{{"log":{{"pages":[{{"id":"page@1","title":"Last title","startedDateTime":"2026-12-16T10:00:00Z"}}],"entries":[{}]}}}}"#,
            [
                e("2026-12-16T10:00:00Z", "http://a.test/", "document", 200),
                e("2026-12-16T10:00:01Z", "http://a.test/frame", "iframe", 200),
                e("2026-12-16T10:00:02Z", "http://a.test/go", "document", 302),
                e("2026-12-16T10:00:03Z", "http://a.test/app", "document", 200),
                e(
                    "2026-12-16T10:00:04Z",
                    "http://a.test/error",
                    "document",
                    500
                ),
            ]
            .join(",")
        );
        let pages = parse(&har).unwrap();
        let urls: Vec<&str> = pages.iter().map(|p| p.url.as_str()).collect();
        assert_eq!(
            urls,
            ["http://a.test/", "http://a.test/app", "http://a.test/error"]
        );
        assert_eq!(pages[1].history, ["http://a.test/go", "http://a.test/app"]);
        assert_eq!(pages[1].time, parse_time("2026-12-16T10:00:02Z"));
        assert!(pages[0].obs.responses.iter().all(|r| r.tls.is_none()));
    }

    #[test]
    fn empty_and_bad_input() {
        assert!(parse(r#"{"log":{"entries":[]}}"#).unwrap().is_empty());
        assert!(parse("not json").is_err());
    }
}
