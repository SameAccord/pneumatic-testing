//! Serve requests from a recorded HAR file, like Playwright's `page.route_from_har`, or record
//! one to serve later. Tests then run against fixed data with no back end: a lab-results
//! screen with yesterday's results, a ward list that never changes under the test.
//!
//! ```no_run
//! # async fn demo(tab: &pneumatic::Tab) -> anyhow::Result<()> {
//! use pneumatic::har_replay::{HarOptions, NotFound};
//! // record once against a test server...
//! let rec = tab
//!     .route_from_har("fixtures/results.har", HarOptions::default().url("**/api/**").update(true))
//!     .await?;
//! tab.goto("https://ehr.test/results/TEST-0042").await?;
//! rec.save().await?;
//!
//! // ...then replay: matching API calls are answered from the file
//! let har = tab
//!     .route_from_har("fixtures/results.har", HarOptions::default().url("**/api/**").not_found(NotFound::Abort))
//!     .await?;
//! tab.goto("https://ehr.test/results/TEST-0042").await?;
//! assert!(har.misses().is_empty(), "{:?}", har.misses());
//! # Ok(()) }
//! ```
//!
//! Matching, as in Playwright: the method and the full URL (without the `#fragment`) must be
//! the same, and for requests with a body the body too (JSON bodies are compared as JSON, so
//! spacing and key order do not matter); [`HarOptions::match_body`] `false` ignores bodies.
//! When several entries match (a page that polls), they are served in the order recorded and
//! the last one repeats. A request with no entry is aborted ([`NotFound::Abort`], the default) or
//! goes on to older routes and the network ([`NotFound::Fallback`]). [`HarOptions::url`] limits
//! the route to matching URLs; other requests are not touched.
//!
//! Responses are served with their recorded status, headers and body (`content.text`, base64
//! when `content.encoding` says so, or Playwright's `_file` next to the HAR). `Content-Length`,
//! `Content-Encoding` and `Transfer-Encoding` are left out because the body is served decoded.
//! Redirects are served as recorded (the browser follows the `Location`).
//!
//! Recording ([`HarOptions::update`]) lets requests go to the network and writes every
//! request and response matching [`HarOptions::url`], with bodies, when
//! [`HarReplay::save`] is called (or the handle is dropped). `Cookie` and `Authorization`
//! request headers are left out of the file (matching does not use them); response headers,
//! including `Set-Cookie`, and bodies are kept as they were. **A HAR holds whatever the server
//! sent**: record only synthetic test data, and keep HAR files with real data out of version
//! control.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow};
use base64::Engine;
use chromiumoxide::cdp::browser_protocol::network::GetResponseBodyParams;
use serde_json::{Value, json};
use tokio::task::JoinHandle;

use crate::netevents::NetworkEvent;
use crate::route::{Fulfill, RequestInfo, Route, RouteAction, UrlPattern};
use crate::tab::Tab;

/// What to do with a request the HAR has no entry for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NotFound {
    /// fail it as a network error (Playwright's default)
    #[default]
    Abort,
    /// let older routes or the network answer it
    Fallback,
}

/// Options for [`Tab::route_from_har`].
#[derive(Debug, Clone)]
pub struct HarOptions {
    /// only requests whose URL matches this glob (`**/api/**`), `re:` regex or exact URL;
    /// every request when `None`
    pub url: Option<String>,
    pub not_found: NotFound,
    /// record to the file instead of serving from it
    pub update: bool,
    /// compare request bodies too (default `true`, as Playwright)
    pub match_body: bool,
}

impl Default for HarOptions {
    fn default() -> Self {
        Self {
            url: None,
            not_found: NotFound::Abort,
            update: false,
            match_body: true,
        }
    }
}

impl HarOptions {
    pub fn url(mut self, pattern: &str) -> Self {
        self.url = Some(pattern.to_string());
        self
    }
    pub fn not_found(mut self, n: NotFound) -> Self {
        self.not_found = n;
        self
    }
    pub fn update(mut self, on: bool) -> Self {
        self.update = on;
        self
    }
    pub fn match_body(mut self, on: bool) -> Self {
        self.match_body = on;
        self
    }
}

/// One recorded exchange, as served.
#[derive(Debug, Clone, PartialEq)]
pub struct HarEntry {
    pub method: String,
    pub url: String,
    pub post_data: Option<String>,
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

fn strip_fragment(url: &str) -> &str {
    url.split('#').next().unwrap_or(url)
}

/// Headers not to replay: the body is served whole and decoded.
fn replayable(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    !n.starts_with(':')
        && !matches!(
            n.as_str(),
            "content-length" | "content-encoding" | "transfer-encoding" | "connection"
        )
}

/// The entries of a HAR file.
#[derive(Debug, Clone, Default)]
pub struct HarArchive {
    pub entries: Vec<HarEntry>,
}

impl HarArchive {
    pub fn load(path: &Path) -> Result<Self> {
        let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        let text = String::from_utf8_lossy(&bytes);
        let text = text.trim_start_matches('\u{feff}');
        Self::parse(text, path.parent().unwrap_or(Path::new(".")))
    }

    /// Parse HAR text; `_file` bodies are read from `base_dir`.
    pub fn parse(text: &str, base_dir: &Path) -> Result<Self> {
        let v: Value = serde_json::from_str(text).map_err(|e| anyhow!("not a HAR file: {e}"))?;
        let list = v
            .pointer("/log/entries")
            .and_then(Value::as_array)
            .ok_or_else(|| anyhow!("not a HAR file: no log.entries"))?;
        let mut entries = Vec::new();
        for e in list {
            let req = &e["request"];
            let resp = &e["response"];
            let s = |v: &Value| v.as_str().unwrap_or("").to_string();
            let headers = resp["headers"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .map(|h| (s(&h["name"]), s(&h["value"])))
                        .filter(|(n, _)| replayable(n))
                        .collect()
                })
                .unwrap_or_default();
            let content = &resp["content"];
            let body = if let Some(f) = content["_file"].as_str() {
                // a `_file` name must stay inside the HAR's folder
                // (on Windows `/x` and `C:x` are not "absolute", but leave it all the same)
                if f.contains("..")
                    || !Path::new(f)
                        .components()
                        .all(|c| matches!(c, std::path::Component::Normal(_)))
                {
                    return Err(anyhow!(
                        "HAR entry body file `{f}` is outside the HAR's folder"
                    ));
                }
                let p = base_dir.join(f);
                std::fs::read(&p).with_context(|| format!("reading {}", p.display()))?
            } else {
                let text = content["text"].as_str().unwrap_or("");
                if content["encoding"].as_str() == Some("base64") {
                    base64::engine::general_purpose::STANDARD
                        .decode(text.trim())
                        .unwrap_or_default()
                } else {
                    text.as_bytes().to_vec()
                }
            };
            let status = resp["status"].as_u64().unwrap_or(200).clamp(100, 599) as u16;
            entries.push(HarEntry {
                method: s(&req["method"]).to_ascii_uppercase(),
                url: strip_fragment(&s(&req["url"])).to_string(),
                post_data: req["postData"]["text"].as_str().map(String::from),
                status,
                headers,
                body,
            });
        }
        Ok(Self { entries })
    }

    /// The entries for a request, in recorded order.
    pub fn candidates(
        &self,
        method: &str,
        url: &str,
        body: Option<&[u8]>,
        match_body: bool,
    ) -> Vec<usize> {
        let url = strip_fragment(url);
        let same: Vec<usize> = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.method.eq_ignore_ascii_case(method) && e.url == url)
            .map(|(i, _)| i)
            .collect();
        let has_body = body.is_some_and(|b| !b.is_empty());
        if !match_body || !has_body {
            return same;
        }
        let body = body.unwrap_or_default();
        same.into_iter()
            .filter(|i| {
                self.entries[*i]
                    .post_data
                    .as_deref()
                    .is_some_and(|p| bodies_equal(p.as_bytes(), body))
            })
            .collect()
    }
}

/// Bodies are equal as bytes, or as JSON when both are JSON.
pub fn bodies_equal(a: &[u8], b: &[u8]) -> bool {
    if a == b {
        return true;
    }
    match (
        serde_json::from_slice::<Value>(a),
        serde_json::from_slice::<Value>(b),
    ) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

#[derive(Default)]
struct ReplayState {
    archive: HarArchive,
    /// how many times each entry list was served, by `method url body`
    served_by_key: HashMap<String, usize>,
    served: usize,
    misses: Vec<String>,
}

impl ReplayState {
    fn answer(&mut self, req: &RequestInfo, opts: &HarOptions) -> RouteAction {
        let found = self.archive.candidates(
            &req.method,
            &req.url,
            req.post_data.as_deref(),
            opts.match_body,
        );
        if found.is_empty() {
            if self.misses.len() < 500 {
                self.misses.push(format!(
                    "{} {}",
                    req.method,
                    crate::trace::mask_url(crate::sensitive::Scanner::default_ref(), &req.url)
                ));
            }
            return match opts.not_found {
                NotFound::Abort => RouteAction::Abort("failed".into()),
                NotFound::Fallback => RouteAction::Fallback,
            };
        }
        let key = format!("{:?}", found);
        let n = self.served_by_key.entry(key).or_insert(0);
        let e = &self.archive.entries[found[(*n).min(found.len() - 1)]];
        *n += 1;
        self.served += 1;
        RouteAction::Fulfill(Fulfill {
            status: e.status,
            headers: e.headers.clone(),
            body: e.body.clone(),
        })
    }
}

/// A request and response being recorded.
#[derive(Debug, Clone, Default)]
struct Recorded {
    started: f64,
    method: String,
    url: String,
    request_headers: Vec<(String, String)>,
    post_data: Option<Vec<u8>>,
    resource_type: String,
    status: i64,
    status_text: String,
    response_headers: Vec<(String, String)>,
    mime: String,
    body: Option<Vec<u8>>,
    finished: f64,
}

#[derive(Default)]
struct RecordState {
    open: HashMap<String, Recorded>,
    done: Vec<Recorded>,
    fetches: Vec<JoinHandle<()>>,
    saved: bool,
}

/// Largest body recorded (bigger ones are written without their body).
pub const MAX_RECORDED_BODY: usize = 20 * 1024 * 1024;

/// What [`Tab::route_from_har`] returns: counts in replay, the recording in update mode.
pub struct HarReplay {
    path: PathBuf,
    replay: Option<Arc<Mutex<ReplayState>>>,
    record: Option<Arc<Mutex<RecordState>>>,
    listener: Option<crate::netevents::Listener>,
}

impl HarReplay {
    /// How many requests were answered from the file.
    pub fn served(&self) -> usize {
        self.replay
            .as_ref()
            .map(|r| r.lock().unwrap().served)
            .unwrap_or(0)
    }

    /// Requests the file had no entry for, as `METHOD url` (query values masked).
    pub fn misses(&self) -> Vec<String> {
        self.replay
            .as_ref()
            .map(|r| r.lock().unwrap().misses.clone())
            .unwrap_or_default()
    }

    /// How many exchanges have been recorded so far (update mode).
    pub fn recorded(&self) -> usize {
        self.record
            .as_ref()
            .map(|r| r.lock().unwrap().done.len())
            .unwrap_or(0)
    }

    /// Update mode: wait for bodies still being read (up to 5 s) and write the HAR file.
    /// Returns its path; `None` in replay mode.
    pub async fn save(&self) -> Result<Option<PathBuf>> {
        let Some(rec) = &self.record else {
            return Ok(None);
        };
        let fetches = std::mem::take(&mut rec.lock().unwrap().fetches);
        let _ =
            tokio::time::timeout(Duration::from_secs(5), futures::future::join_all(fetches)).await;
        write_har(&self.path, rec)?;
        Ok(Some(self.path.clone()))
    }
}

impl Drop for HarReplay {
    fn drop(&mut self) {
        if let Some(l) = self.listener.take() {
            l.remove();
        }
        if let Some(rec) = &self.record
            && !rec.lock().unwrap().saved
            && let Err(e) = write_har(&self.path, rec)
        {
            tracing::warn!("writing {}: {e}", self.path.display());
        }
    }
}

/// ISO 8601 UTC time for `startedDateTime`.
fn iso_time(t: f64) -> String {
    let ms = (t * 1000.0).max(0.0) as i64;
    let secs = ms.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60,
        ms.rem_euclid(1000)
    )
}

fn texty(mime: &str) -> bool {
    let m = mime.to_ascii_lowercase();
    m.starts_with("text/")
        || m.contains("json")
        || m.contains("xml")
        || m.contains("javascript")
        || m.contains("x-www-form-urlencoded")
        || m.contains("svg")
}

fn har_headers(h: &[(String, String)]) -> Value {
    Value::Array(
        h.iter()
            .map(|(n, v)| json!({ "name": n, "value": v }))
            .collect(),
    )
}

fn entry_json(r: &Recorded) -> Value {
    let content = match &r.body {
        Some(b) if texty(&r.mime) && std::str::from_utf8(b).is_ok() => json!({
            "size": b.len(), "mimeType": r.mime, "text": String::from_utf8_lossy(b),
        }),
        Some(b) => json!({
            "size": b.len(), "mimeType": r.mime,
            "text": base64::engine::general_purpose::STANDARD.encode(b), "encoding": "base64",
        }),
        None => json!({ "size": 0, "mimeType": r.mime }),
    };
    let query: Vec<Value> = url::Url::parse(&r.url)
        .map(|u| {
            u.query_pairs()
                .map(|(k, v)| json!({ "name": k, "value": v }))
                .collect()
        })
        .unwrap_or_default();
    let mut request = json!({
        "method": r.method, "url": r.url, "httpVersion": "HTTP/1.1",
        "headers": har_headers(&r.request_headers), "queryString": query, "cookies": [],
        "headersSize": -1, "bodySize": r.post_data.as_ref().map_or(0, |b| b.len()),
    });
    if let Some(b) = &r.post_data {
        let mime = r
            .request_headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case("content-type"))
            .map(|(_, v)| v.clone())
            .unwrap_or_default();
        request["postData"] = json!({ "mimeType": mime, "text": String::from_utf8_lossy(b) });
    }
    let location = r
        .response_headers
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case("location"))
        .map(|(_, v)| v.clone())
        .unwrap_or_default();
    let time = ((r.finished - r.started) * 1000.0).max(0.0);
    json!({
        "startedDateTime": iso_time(r.started),
        "time": time,
        "request": request,
        "response": {
            "status": r.status, "statusText": r.status_text, "httpVersion": "HTTP/1.1",
            "headers": har_headers(&r.response_headers), "cookies": [], "content": content,
            "redirectURL": location, "headersSize": -1,
            "bodySize": r.body.as_ref().map_or(-1, |b| b.len() as i64),
        },
        "cache": {},
        "timings": { "send": 0, "wait": time, "receive": 0 },
        "_resourceType": r.resource_type,
    })
}

fn write_har(path: &Path, rec: &Arc<Mutex<RecordState>>) -> Result<()> {
    let mut g = rec.lock().unwrap();
    let mut done = g.done.clone();
    done.sort_by(|a, b| {
        a.started
            .partial_cmp(&b.started)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let har = json!({
        "log": {
            "version": "1.2",
            "creator": { "name": "pneumatic", "version": env!("CARGO_PKG_VERSION") },
            "pages": [],
            "entries": done.iter().map(entry_json).collect::<Vec<_>>(),
        }
    });
    if let Some(d) = path.parent()
        && !d.as_os_str().is_empty()
    {
        std::fs::create_dir_all(d)?;
    }
    std::fs::write(path, serde_json::to_vec_pretty(&har)?)
        .with_context(|| format!("writing {}", path.display()))?;
    g.saved = true;
    Ok(())
}

fn header_list(h: &BTreeMap<String, String>, drop_credentials: bool) -> Vec<(String, String)> {
    h.iter()
        .filter(|(k, _)| {
            !drop_credentials
                || !matches!(
                    k.as_str(),
                    "cookie" | "authorization" | "proxy-authorization"
                )
        })
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

impl Tab {
    /// Serve requests from the HAR file at `path` (or record it, with
    /// [`HarOptions::update`]). See [`crate::har_replay`]. Serving uses a route
    /// ([`crate::route`]): routes added later are checked first.
    pub async fn route_from_har(
        &self,
        path: impl AsRef<Path>,
        opts: HarOptions,
    ) -> Result<HarReplay> {
        let path = path.as_ref().to_path_buf();
        let filter = match &opts.url {
            Some(p) => Some(UrlPattern::parse(p)?),
            None => None,
        };
        if opts.update {
            return self.record_har(path, filter).await;
        }
        let archive = HarArchive::load(&path)?;
        let state = Arc::new(Mutex::new(ReplayState {
            archive,
            ..Default::default()
        }));
        let s2 = state.clone();
        let o2 = opts.clone();
        let route = Route::new(opts.url.as_deref().unwrap_or("re:.*"))?
            .handler(move |req| s2.lock().unwrap().answer(req, &o2));
        self.route(route).await?;
        Ok(HarReplay {
            path,
            replay: Some(state),
            record: None,
            listener: None,
        })
    }

    async fn record_har(&self, path: PathBuf, filter: Option<UrlPattern>) -> Result<HarReplay> {
        let rec = Arc::new(Mutex::new(RecordState::default()));
        let r2 = rec.clone();
        let page = self.page().clone();
        let listener = self
            .on_network_event(move |ev| {
                let wanted = |url: &str| filter.as_ref().is_none_or(|f| f.matches(url));
                let mut g = r2.lock().unwrap();
                match ev {
                    NetworkEvent::Request(r) if wanted(&r.url) => {
                        g.open.insert(
                            r.request_id.clone(),
                            Recorded {
                                started: r.time,
                                method: r.method.clone(),
                                url: strip_fragment(&r.url).to_string(),
                                request_headers: header_list(&r.headers, true),
                                post_data: r.post_data.clone(),
                                resource_type: r.resource_type.clone(),
                                ..Default::default()
                            },
                        );
                    }
                    NetworkEvent::Response(r) => {
                        if let Some(x) = g.open.get_mut(&r.request_id) {
                            // a redirect's response belongs to the hop it ends
                            if x.url == strip_fragment(&r.url) {
                                x.status = r.status;
                                x.status_text = r.status_text.clone();
                                x.response_headers = header_list(&r.headers, false);
                                x.mime = r.mime_type.clone();
                            }
                        }
                    }
                    NetworkEvent::RequestFinished(f) => {
                        let Some(mut x) = g.open.remove(&f.request_id) else {
                            return;
                        };
                        x.finished = f.time;
                        // a redirect hop: no body to read
                        if (300..400).contains(&x.status) {
                            g.done.push(x);
                            return;
                        }
                        let page = page.clone();
                        let id = f.request_id.clone();
                        let r3 = r2.clone();
                        let h = tokio::spawn(async move {
                            let got = page
                                .execute(GetResponseBodyParams::new(
                                    chromiumoxide::cdp::browser_protocol::network::RequestId::new(
                                        id,
                                    ),
                                ))
                                .await;
                            if let Ok(r) = got {
                                let b = if r.result.base64_encoded {
                                    base64::engine::general_purpose::STANDARD
                                        .decode(&r.result.body)
                                        .unwrap_or_default()
                                } else {
                                    r.result.body.clone().into_bytes()
                                };
                                if b.len() <= MAX_RECORDED_BODY {
                                    x.body = Some(b);
                                }
                            }
                            r3.lock().unwrap().done.push(x);
                        });
                        g.fetches.push(h);
                    }
                    NetworkEvent::RequestFailed(f) => {
                        g.open.remove(&f.request_id);
                    }
                    _ => {}
                }
            })
            .await?;
        Ok(HarReplay {
            path,
            replay: None,
            record: Some(rec),
            listener: Some(listener),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HAR: &str = r#"{"log": {"version": "1.2", "entries": [
      {"request": {"method": "GET", "url": "http://ehr.test/api/beds?ward=4", "headers": []},
       "response": {"status": 200, "headers": [{"name": "Content-Type", "value": "application/json"},
                    {"name": "Content-Length", "value": "999"}, {"name": "content-encoding", "value": "gzip"}],
                    "content": {"mimeType": "application/json", "text": "[1]"}}},
      {"request": {"method": "GET", "url": "http://ehr.test/api/beds?ward=4", "headers": []},
       "response": {"status": 200, "headers": [], "content": {"mimeType": "application/json", "text": "[1,2]"}}},
      {"request": {"method": "POST", "url": "http://ehr.test/api/search", "headers": [],
                   "postData": {"mimeType": "application/json", "text": "{\"mrn\": \"TEST-1\", \"page\": 1}"}},
       "response": {"status": 201, "headers": [], "content": {"text": "b2s=", "encoding": "base64"}}},
      {"request": {"method": "GET", "url": "http://ehr.test/old#frag"},
       "response": {"status": 302, "headers": [{"name": "Location", "value": "/new"}], "content": {}}}
    ]}}"#;

    fn req(method: &str, url: &str, body: Option<&str>) -> RequestInfo {
        RequestInfo {
            url: url.into(),
            method: method.into(),
            post_data: body.map(|b| b.as_bytes().to_vec()),
            ..Default::default()
        }
    }

    fn fulfilled(a: RouteAction) -> Fulfill {
        match a {
            RouteAction::Fulfill(f) => f,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn parses_and_cleans_entries() {
        let a = HarArchive::parse(HAR, Path::new(".")).unwrap();
        assert_eq!(a.entries.len(), 4);
        assert_eq!(
            a.entries[0].headers,
            vec![("Content-Type".into(), "application/json".into())]
        );
        assert_eq!(a.entries[2].body, b"ok");
        assert_eq!(a.entries[3].url, "http://ehr.test/old");
        assert!(HarArchive::parse("{}", Path::new(".")).is_err());
        assert!(HarArchive::parse("nope", Path::new(".")).is_err());
    }

    #[test]
    fn serves_in_recorded_order_then_repeats_the_last() {
        let mut s = ReplayState {
            archive: HarArchive::parse(HAR, Path::new(".")).unwrap(),
            ..Default::default()
        };
        let o = HarOptions::default();
        let r = req("GET", "http://ehr.test/api/beds?ward=4", None);
        assert_eq!(fulfilled(s.answer(&r, &o)).body, b"[1]");
        assert_eq!(fulfilled(s.answer(&r, &o)).body, b"[1,2]");
        assert_eq!(fulfilled(s.answer(&r, &o)).body, b"[1,2]");
        assert_eq!(s.served, 3);
        // a fragment is ignored
        let f = fulfilled(s.answer(&req("GET", "http://ehr.test/old#x", None), &o));
        assert_eq!(f.status, 302);
    }

    #[test]
    fn bodies_match_as_json() {
        let mut s = ReplayState {
            archive: HarArchive::parse(HAR, Path::new(".")).unwrap(),
            ..Default::default()
        };
        let o = HarOptions::default();
        let hit = req(
            "POST",
            "http://ehr.test/api/search",
            Some(r#"{"page":1,"mrn":"TEST-1"}"#),
        );
        assert_eq!(fulfilled(s.answer(&hit, &o)).status, 201);
        let other = req(
            "POST",
            "http://ehr.test/api/search",
            Some(r#"{"mrn":"TEST-2"}"#),
        );
        assert!(matches!(s.answer(&other, &o), RouteAction::Abort(_)));
        assert_eq!(s.misses, vec!["POST http://ehr.test/api/search"]);
        // bodies ignored
        let loose = HarOptions::default().match_body(false);
        assert_eq!(fulfilled(s.answer(&other, &loose)).status, 201);
    }

    #[test]
    fn misses_abort_or_fall_back() {
        let mut s = ReplayState {
            archive: HarArchive::parse(HAR, Path::new(".")).unwrap(),
            ..Default::default()
        };
        let r = req("GET", "http://ehr.test/api/beds?ward=5&mrn=123456789", None);
        assert!(matches!(
            s.answer(&r, &HarOptions::default()),
            RouteAction::Abort(_)
        ));
        let fb = HarOptions::default().not_found(NotFound::Fallback);
        assert!(matches!(s.answer(&r, &fb), RouteAction::Fallback));
        // the method counts
        assert!(matches!(
            s.answer(&req("DELETE", "http://ehr.test/api/beds?ward=4", None), &fb),
            RouteAction::Fallback
        ));
        // misses are listed with sensitive query values masked
        assert!(!s.misses[0].contains("123456789"), "{:?}", s.misses);
    }

    #[test]
    fn file_bodies_stay_in_the_har_folder() {
        let bad = r#"{"log":{"entries":[{"request":{"method":"GET","url":"http://a.test/"},
            "response":{"status":200,"content":{"_file":"../secret.txt"}}}]}}"#;
        let e = HarArchive::parse(bad, Path::new("."))
            .unwrap_err()
            .to_string();
        assert!(e.contains("outside"), "{e}");
    }

    #[test]
    fn recorded_entries_write_a_har_that_reads_back() {
        let d = std::env::temp_dir().join(format!("pneumatic-har-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let p = d.join("rec.har");
        let rec = Arc::new(Mutex::new(RecordState::default()));
        rec.lock().unwrap().done = vec![
            Recorded {
                started: 1_797_465_600.5,
                method: "POST".into(),
                url: "http://ehr.test/api/save".into(),
                request_headers: vec![("content-type".into(), "application/json".into())],
                post_data: Some(br#"{"a":1}"#.to_vec()),
                status: 200,
                status_text: "OK".into(),
                response_headers: vec![("content-type".into(), "application/json".into())],
                mime: "application/json".into(),
                body: Some(br#"{"ok":true}"#.to_vec()),
                finished: 1_797_465_600.75,
                ..Default::default()
            },
            Recorded {
                started: 1_797_465_601.0,
                method: "GET".into(),
                url: "http://ehr.test/logo.png".into(),
                status: 200,
                mime: "image/png".into(),
                body: Some(vec![0x89, b'P', b'N', b'G', 0xff]),
                ..Default::default()
            },
        ];
        write_har(&p, &rec).unwrap();
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(text.contains("2026-12-17T00:00:00.500Z"), "{text}");
        let a = HarArchive::load(&p).unwrap();
        assert_eq!(a.entries.len(), 2);
        assert_eq!(a.entries[0].body, br#"{"ok":true}"#);
        assert_eq!(a.entries[1].body, vec![0x89, b'P', b'N', b'G', 0xff]);
        assert_eq!(
            a.candidates(
                "POST",
                "http://ehr.test/api/save",
                Some(br#"{ "a": 1 }"#),
                true
            ),
            vec![0]
        );
        let _ = std::fs::remove_dir_all(&d);
    }
}
