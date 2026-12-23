//! `http_replay`: take a request the page sent, change its parameters, headers, body or the
//! role whose cookies it carries, and send it again. The pen-test agent uses it where a fixed
//! check script would not fit: "does this API still answer when the clerk's cookie asks for the
//! nurse's record?".
//!
//! It sends only to origins the browser may open, only with --allow-active-checks, and a
//! request that changes data (anything but GET, HEAD and OPTIONS) only with `allow_write`.
//! Redirects are not followed. The response comes back with personal data masked.
use std::collections::BTreeMap;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use pneumatic::observe::Observations;
use pneumatic::storage_state::StateCookie;
use serde_json::Value;

/// A request the page sent, as far as it was kept.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Captured {
    /// `#1`, `#2`... in the order the responses came
    pub n: usize,
    pub request_id: String,
    pub method: String,
    pub url: String,
    pub status: i64,
    pub resource_type: String,
    /// request headers: kept for requests that change data (never Cookie or Authorization)
    pub headers: BTreeMap<String, String>,
    pub body: Option<Vec<u8>>,
    pub body_missing: bool,
}

/// The page's document, XHR and fetch requests that got a response.
pub fn captured(obs: &Observations) -> Vec<Captured> {
    obs.responses
        .iter()
        .filter(|r| matches!(r.resource_type.as_str(), "Document" | "XHR" | "Fetch"))
        .enumerate()
        .map(|(i, r)| {
            let w = obs.writes.iter().find(|w| w.request_id == r.request_id);
            Captured {
                n: i + 1,
                request_id: r.request_id.clone(),
                method: obs
                    .method_of(&r.request_id)
                    .map(str::to_string)
                    .or_else(|| w.map(|w| w.method.clone()))
                    .unwrap_or_else(|| "GET".into()),
                url: r.url.clone(),
                status: r.status,
                resource_type: r.resource_type.clone(),
                headers: w.map(|w| w.headers.clone()).unwrap_or_default(),
                body: w.and_then(|w| w.body.clone()),
                body_missing: w.map(|w| w.body_missing).unwrap_or(false),
            }
        })
        .collect()
}

/// `#3`, `3` or a request id.
pub fn pick<'a>(all: &'a [Captured], which: &str) -> Option<&'a Captured> {
    let w = which.trim().trim_start_matches('#');
    if let Ok(n) = w.parse::<usize>() {
        return all.iter().find(|c| c.n == n);
    }
    all.iter().find(|c| c.request_id == which.trim())
}

pub fn list(all: &[Captured], filter: Option<&str>) -> String {
    let f = filter.map(str::to_lowercase);
    let lines: Vec<String> = all
        .iter()
        .filter(|c| {
            f.as_ref().is_none_or(|f| {
                c.url.to_lowercase().contains(f) || c.method.eq_ignore_ascii_case(f)
            })
        })
        .map(|c| {
            let body = match (&c.body, c.body_missing) {
                (Some(b), _) => format!(", body {} bytes", b.len()),
                (None, true) => ", body too large to replay".into(),
                _ => String::new(),
            };
            format!(
                "#{} {} {} -> {} ({}{body})",
                c.n,
                c.method,
                super::shown_url(&c.url),
                c.status,
                c.resource_type
            )
        })
        .collect();
    if lines.is_empty() {
        "No document, XHR or fetch requests recorded on this page yet.".into()
    } else {
        lines.join("\n")
    }
}

pub fn is_write(method: &str) -> bool {
    !matches!(
        method.to_ascii_uppercase().as_str(),
        "GET" | "HEAD" | "OPTIONS"
    )
}

/// Set (Some) or remove (None) query parameters.
pub fn set_query(url: &str, changes: &BTreeMap<String, Option<String>>) -> Result<String> {
    if changes.is_empty() {
        return Ok(url.to_string());
    }
    let mut u = url::Url::parse(url).with_context(|| format!("bad URL {url}"))?;
    let mut pairs: Vec<(String, String)> = u
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    for (k, v) in changes {
        match v {
            None => pairs.retain(|(pk, _)| pk != k),
            Some(v) => match pairs.iter_mut().find(|(pk, _)| pk == k) {
                Some(p) => p.1 = v.clone(),
                None => pairs.push((k.clone(), v.clone())),
            },
        }
    }
    if pairs.is_empty() {
        u.set_query(None);
    } else {
        u.query_pairs_mut().clear().extend_pairs(pairs);
    }
    Ok(u.to_string())
}

/// Set values in a JSON body by JSON pointer (`/patient/id`); the last part may be new.
pub fn set_json(body: &[u8], changes: &BTreeMap<String, Value>) -> Result<Vec<u8>> {
    let mut v: Value = serde_json::from_slice(body).context("the body is not JSON")?;
    for (ptr, new) in changes {
        if ptr.is_empty() || ptr == "/" {
            v = new.clone();
            continue;
        }
        if !ptr.starts_with('/') {
            bail!("json_set keys are JSON pointers such as /patient/id, not {ptr}");
        }
        let (parent, last) = ptr.rsplit_once('/').expect("starts with /");
        let last = last.replace("~1", "/").replace("~0", "~");
        let target = if parent.is_empty() {
            Some(&mut v)
        } else {
            v.pointer_mut(parent)
        };
        match target {
            Some(Value::Object(m)) => {
                m.insert(last, new.clone());
            }
            Some(Value::Array(a)) => {
                let i: usize = last
                    .parse()
                    .with_context(|| format!("{ptr}: an array index must be a number"))?;
                if i < a.len() {
                    a[i] = new.clone();
                } else {
                    a.push(new.clone());
                }
            }
            _ => bail!("{ptr}: there is no object or array at {parent} in the body"),
        }
    }
    Ok(serde_json::to_vec(&v)?)
}

/// Set (Some) or remove (None) fields of an `application/x-www-form-urlencoded` body.
pub fn set_form(body: &[u8], changes: &BTreeMap<String, Option<String>>) -> Vec<u8> {
    let mut pairs: Vec<(String, String)> = url::form_urlencoded::parse(body)
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    for (k, v) in changes {
        match v {
            None => pairs.retain(|(pk, _)| pk != k),
            Some(v) => match pairs.iter_mut().find(|(pk, _)| pk == k) {
                Some(p) => p.1 = v.clone(),
                None => pairs.push((k.clone(), v.clone())),
            },
        }
    }
    url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(pairs)
        .finish()
        .into_bytes()
}

/// The Cookie header a browser would send to `url` from `cookies`.
pub fn cookie_header(cookies: &[StateCookie], url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    let host = u.host_str()?.to_ascii_lowercase();
    let path = u.path();
    let https = u.scheme() == "https";
    let parts: Vec<String> = cookies
        .iter()
        .filter(|c| {
            let d = c.domain.trim_start_matches('.').to_ascii_lowercase();
            let domain_ok = host == d || host.ends_with(&format!(".{d}"));
            let p = if c.path.is_empty() {
                "/"
            } else {
                c.path.as_str()
            };
            let path_ok = path.starts_with(p);
            domain_ok
                && path_ok
                && (!c.secure || https || host == "localhost" || host == "127.0.0.1")
        })
        .map(|c| format!("{}={}", c.name, c.value))
        .collect();
    (!parts.is_empty()).then(|| parts.join("; "))
}

/// Most of a response that is read; the rest is left on the wire.
const MAX_BODY: usize = 5 * 1024 * 1024;

/// Headers that say where a request goes or where it ends. Set by hand they would take it past
/// the address check (`Host`), or hide a second request in it.
const FIXED: &[&str] = &[
    "host",
    "content-length",
    "connection",
    "transfer-encoding",
    "te",
    "trailer",
    "upgrade",
];

/// Headers never copied from the captured request: the client sets them itself.
const DROP: &[&str] = &[
    "host",
    "content-length",
    "connection",
    "cookie",
    "accept-encoding",
    "transfer-encoding",
    "keep-alive",
];

/// What to send.
#[derive(Debug, Clone, Default)]
pub struct Outgoing {
    pub method: String,
    pub url: String,
    pub headers: BTreeMap<String, String>,
    pub body: Option<Vec<u8>>,
}

#[allow(clippy::too_many_arguments)]
pub fn build(
    c: &Captured,
    method: Option<&str>,
    url: Option<&str>,
    query: &BTreeMap<String, Option<String>>,
    headers: &BTreeMap<String, Option<String>>,
    body: Option<&str>,
    json_set: &BTreeMap<String, Value>,
    form_set: &BTreeMap<String, Option<String>>,
    cookie: Option<String>,
) -> Result<Outgoing> {
    let method = method.unwrap_or(&c.method).to_ascii_uppercase();
    let url = set_query(url.unwrap_or(&c.url), query)?;
    let mut h: BTreeMap<String, String> = c
        .headers
        .iter()
        .filter(|(k, _)| !DROP.contains(&k.as_str()) && !k.starts_with(':'))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let mut b = match body {
        Some(s) => Some(s.as_bytes().to_vec()),
        None => {
            if c.body_missing {
                bail!(
                    "request #{} had a body too large to keep: give body to replay it",
                    c.n
                );
            }
            c.body.clone()
        }
    };
    if !json_set.is_empty() {
        let src = b.as_deref().unwrap_or(b"{}");
        b = Some(set_json(src, json_set)?);
        h.entry("content-type".into())
            .or_insert_with(|| "application/json".into());
    }
    if !form_set.is_empty() {
        b = Some(set_form(b.as_deref().unwrap_or(b""), form_set));
        h.entry("content-type".into())
            .or_insert_with(|| "application/x-www-form-urlencoded".into());
    }
    if let Some(ck) = cookie {
        h.insert("cookie".into(), ck);
    }
    for (k, v) in headers {
        let k = k.trim().to_ascii_lowercase();
        match v {
            Some(_) if FIXED.contains(&k.as_str()) => {
                bail!("the {k} header cannot be set: it is worked out from the URL and the body")
            }
            Some(v) => {
                h.insert(k, v.clone());
            }
            None => {
                h.remove(&k);
            }
        }
    }
    Ok(Outgoing {
        method,
        url,
        headers: h,
        body: b,
    })
}

/// The answer, with only what a tester needs.
#[derive(Debug, Clone, Default)]
pub struct Answer {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub length: usize,
    pub body: String,
    pub ms: u128,
}

/// Response headers worth showing; Set-Cookie shows the cookie's name only.
const SHOW: &[&str] = &[
    "content-type",
    "location",
    "www-authenticate",
    "cache-control",
    "x-frame-options",
    "content-security-policy",
    "access-control-allow-origin",
    "access-control-allow-credentials",
];

/// Send it. `any_certificate` as the browser was told (`--ignore-https-errors`).
pub async fn send(o: &Outgoing, any_certificate: bool) -> Result<Answer> {
    let client = reqwest::Client::builder()
        .user_agent(concat!("pneumatic-mcp-replay/", env!("CARGO_PKG_VERSION")))
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .danger_accept_invalid_certs(any_certificate)
        .build()
        .context("building the HTTP client")?;
    let m = reqwest::Method::from_bytes(o.method.as_bytes())
        .with_context(|| format!("bad method {}", o.method))?;
    let mut rb = client.request(m, &o.url);
    for (k, v) in &o.headers {
        rb = rb.header(k.as_str(), v.as_str());
    }
    if let Some(b) = &o.body {
        rb = rb.body(b.clone());
    }
    let t = std::time::Instant::now();
    let mut resp = rb
        .send()
        .await
        .with_context(|| format!("{} {}", o.method, o.url))?;
    let status = resp.status().as_u16();
    let mut headers = Vec::new();
    for (k, v) in resp.headers() {
        let k = k.as_str().to_ascii_lowercase();
        let v = v.to_str().unwrap_or("").to_string();
        if k == "set-cookie" {
            let name = v.split('=').next().unwrap_or("").to_string();
            headers.push((k, format!("{name}=...")));
        } else if SHOW.contains(&k.as_str()) {
            headers.push((k, v));
        }
    }
    let mut bytes = Vec::new();
    while bytes.len() < MAX_BODY
        && let Some(part) = resp.chunk().await.context("reading the response")?
    {
        bytes.extend_from_slice(&part);
    }
    let length = bytes.len();
    let text = String::from_utf8_lossy(&bytes[..bytes.len().min(64 * 1024)]).to_string();
    Ok(Answer {
        status,
        headers,
        length,
        body: text,
        ms: t.elapsed().as_millis(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn cap() -> Captured {
        Captured {
            n: 1,
            request_id: "r1".into(),
            method: "POST".into(),
            url: "https://app.test/api/orders?patient=17&x=1".into(),
            status: 200,
            resource_type: "Fetch".into(),
            headers: BTreeMap::from([
                ("content-type".into(), "application/json".into()),
                ("x-xsrf-token".into(), "abc".into()),
                ("content-length".into(), "20".into()),
            ]),
            body: Some(br#"{"patient":{"id":17},"qty":1}"#.to_vec()),
            body_missing: false,
        }
    }

    #[test]
    fn headers_that_steer_the_request_are_refused() {
        let send = |name: &str| {
            let none = BTreeMap::new();
            let h = BTreeMap::from([(name.to_string(), Some("x".to_string()))]);
            let j = BTreeMap::new();
            build(&cap(), None, None, &none, &h, None, &j, &none, None)
        };
        assert!(send("Host").is_err());
        assert!(send("Transfer-Encoding").is_err());
        assert_eq!(send("X-Role").unwrap().headers["x-role"], "x");
    }

    #[test]
    fn query_parameters_are_set_and_removed() {
        let q = BTreeMap::from([
            ("patient".to_string(), Some("18".to_string())),
            ("x".to_string(), None),
            ("new".to_string(), Some("a b".to_string())),
        ]);
        assert_eq!(
            set_query("https://app.test/api/orders?patient=17&x=1", &q).unwrap(),
            "https://app.test/api/orders?patient=18&new=a+b"
        );
    }

    #[test]
    fn json_bodies_change_by_pointer() {
        let b = set_json(
            br#"{"patient":{"id":17},"lines":[1,2]}"#,
            &BTreeMap::from([
                ("/patient/id".to_string(), json!(18)),
                ("/lines/1".to_string(), json!(9)),
                ("/role".to_string(), json!("admin")),
            ]),
        )
        .unwrap();
        let v: Value = serde_json::from_slice(&b).unwrap();
        assert_eq!(
            v,
            json!({"patient": {"id": 18}, "lines": [1, 9], "role": "admin"})
        );
        assert!(set_json(b"{}", &BTreeMap::from([("/a/b".to_string(), json!(1))])).is_err());
        assert!(set_json(b"not json", &BTreeMap::new()).is_err());
    }

    #[test]
    fn form_bodies_change_by_name() {
        let b = set_form(
            b"a=1&b=2",
            &BTreeMap::from([
                ("a".to_string(), Some("x y".to_string())),
                ("b".to_string(), None),
            ]),
        );
        assert_eq!(String::from_utf8(b).unwrap(), "a=x+y");
    }

    #[test]
    fn cookies_follow_domain_path_and_secure() {
        let c = |name: &str, domain: &str, path: &str, secure: bool| StateCookie {
            name: name.into(),
            value: "v".into(),
            domain: domain.into(),
            path: path.into(),
            secure,
            ..Default::default()
        };
        let all = vec![
            c("a", ".app.test", "/", false),
            c("b", "other.test", "/", false),
            c("c", "app.test", "/admin", false),
            c("d", "app.test", "/", true),
        ];
        assert_eq!(
            cookie_header(&all, "http://www.app.test/api").as_deref(),
            Some("a=v")
        );
        assert_eq!(
            cookie_header(&all, "https://app.test/admin/x").as_deref(),
            Some("a=v; c=v; d=v")
        );
        assert_eq!(cookie_header(&all, "http://nothing.test/"), None);
    }

    #[test]
    fn build_keeps_tokens_drops_hop_headers_and_applies_changes() {
        let o = build(
            &cap(),
            None,
            None,
            &BTreeMap::from([("x".to_string(), None)]),
            &BTreeMap::from([
                ("X-XSRF-Token".to_string(), None),
                ("X-Extra".to_string(), Some("1".to_string())),
            ]),
            None,
            &BTreeMap::from([("/patient/id".to_string(), json!(18))]),
            &BTreeMap::new(),
            Some("session=clerk".into()),
        )
        .unwrap();
        assert_eq!(o.method, "POST");
        assert_eq!(o.url, "https://app.test/api/orders?patient=17");
        assert_eq!(
            o.headers.get("cookie").map(String::as_str),
            Some("session=clerk")
        );
        assert!(!o.headers.contains_key("content-length"));
        assert!(!o.headers.contains_key("x-xsrf-token"));
        assert_eq!(o.headers.get("x-extra").map(String::as_str), Some("1"));
        let v: Value = serde_json::from_slice(o.body.as_ref().unwrap()).unwrap();
        assert_eq!(v["patient"]["id"], 18);
        let mut big = cap();
        big.body = None;
        big.body_missing = true;
        let e = build(
            &big,
            None,
            None,
            &BTreeMap::new(),
            &BTreeMap::new(),
            None,
            &BTreeMap::new(),
            &BTreeMap::new(),
            None,
        );
        assert!(e.is_err());
    }

    #[test]
    fn picks_by_number_or_id_and_lists() {
        let all = vec![cap()];
        assert!(
            pick(&all, "#1").is_some() && pick(&all, "1").is_some() && pick(&all, "r1").is_some()
        );
        assert!(pick(&all, "#2").is_none());
        assert!(list(&all, Some("orders")).starts_with("#1 POST"));
        assert!(list(&all, Some("nothing")).starts_with("No "));
        assert!(is_write("post") && !is_write("GET"));
    }
}
