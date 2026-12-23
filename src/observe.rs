//! Passive recording of what a tab sees: responses (with headers for documents and API calls),
//! mixed-content requests, console messages, uncaught exceptions and browser log entries.
//! Bounded, so a long soak run does not grow memory.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use anyhow::Result;
use chromiumoxide::Page;
use chromiumoxide::cdp::browser_protocol::log::EventEntryAdded;
use chromiumoxide::cdp::browser_protocol::network::{
    EventLoadingFailed, EventLoadingFinished, EventRequestWillBeSent, EventResponseReceived,
    EventWebSocketCreated, EventWebSocketFrameSent, ResourceType,
};
use chromiumoxide::cdp::js_protocol::runtime::{EventConsoleApiCalled, EventExceptionThrown};
use futures::StreamExt;
use serde::Serialize;
use tokio::task::JoinHandle;

pub const MAX_RESPONSES: usize = 500;
pub const MAX_CONSOLE: usize = 500;

/// A request and the page address it told the server it came from.
#[derive(Debug, Clone, Serialize, Default)]
pub struct RefererInfo {
    pub url: String,
    pub referer: String,
    pub resource_type: String,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct TlsInfo {
    pub protocol: String,
    pub cipher: String,
    pub subject: String,
    pub issuer: String,
    /// seconds since the Unix epoch
    pub valid_to: f64,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct ResponseInfo {
    /// CDP request id; lets scans fetch the body later with `Network.getResponseBody`
    pub request_id: String,
    /// seconds since the Unix epoch when the response arrived
    pub time: f64,
    pub url: String,
    pub status: i64,
    pub mime: String,
    pub resource_type: String,
    /// lower-cased header names; kept for documents, XHR and fetch (scripts keep only
    /// `sourcemap` / `x-sourcemap`)
    pub headers: BTreeMap<String, String>,
    pub security_state: String,
    pub tls: Option<TlsInfo>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct ConsoleEntry {
    /// seconds since the Unix epoch
    pub time: f64,
    /// log, info, warning, error, exception, or a browser log level
    pub level: String,
    /// console, exception, or the browser log source (network, security, violation...)
    pub source: String,
    pub text: String,
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct MixedRequest {
    pub url: String,
    pub kind: String,
    pub resource_type: String,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct Observations {
    pub responses: Vec<ResponseInfo>,
    /// requests that carried a `Referer` header (for the personal-data persistence check)
    pub referers: Vec<RefererInfo>,
    pub console: Vec<ConsoleEntry>,
    pub mixed_content: Vec<MixedRequest>,
    /// HTTP method of each document, XHR and fetch request, by request id (for the access
    /// check, which only replays GET requests)
    pub methods: Vec<RequestMethod>,
    /// every request the page sent, newest last (for [`crate::Tab::wait_for_request`])
    pub requests: Vec<RequestSeen>,
    /// requests sent that have not finished or failed yet, by request id (for timeout
    /// reports: what the page was still waiting for)
    pub pending: BTreeMap<String, RequestSeen>,
    /// requests that change data (document, XHR and fetch requests that are not GET, HEAD or
    /// OPTIONS) with their headers and body, for the CSRF check. In memory only: never
    /// serialized, never reported. `Authorization` and `Cookie` headers are not kept.
    #[serde(skip)]
    pub writes: Vec<WriteSeen>,
    /// text frames the page sent on its WebSockets (SignalR invocations), for the SignalR
    /// check. In memory only, like `writes`.
    #[serde(skip)]
    pub ws_sent: Vec<WsFrame>,
    #[serde(skip)]
    #[doc(hidden)]
    pub ws_urls: BTreeMap<String, String>,
    pub dropped: usize,
}

/// Most requests kept in [`Observations::writes`] and frames in [`Observations::ws_sent`].
pub const MAX_WRITES: usize = 100;
/// Longest request body or frame kept; longer ones are left out (they can't be replayed).
pub const MAX_BODY: usize = 64 * 1024;

/// A request that changes data, as it left the page.
#[derive(Debug, Clone, Default)]
pub struct WriteSeen {
    pub request_id: String,
    pub url: String,
    pub method: String,
    pub resource_type: String,
    /// lower-cased names, without `authorization` and `cookie`
    pub headers: BTreeMap<String, String>,
    pub body: Option<Vec<u8>>,
    /// the request had a body that was not recorded (too large): it can't be replayed
    pub body_missing: bool,
}

/// A text frame sent on a WebSocket.
#[derive(Debug, Clone, Default)]
pub struct WsFrame {
    /// the socket's URL
    pub url: String,
    pub payload: String,
}

/// Most requests kept in [`Observations::pending`]; a page that opens more without finishing
/// them loses the oldest.
pub const MAX_PENDING: usize = 300;

/// A request as it left the page.
#[derive(Debug, Clone, Serialize, Default)]
pub struct RequestSeen {
    pub request_id: String,
    /// seconds since the Unix epoch
    pub time: f64,
    pub url: String,
    pub method: String,
    pub resource_type: String,
}

/// The HTTP method a request used.
#[derive(Debug, Clone, Serialize, Default)]
pub struct RequestMethod {
    pub request_id: String,
    pub method: String,
}

impl Observations {
    pub fn clear(&mut self) {
        *self = Self::default();
    }
    /// The HTTP method of a recorded request, if it was seen.
    pub fn method_of(&self, request_id: &str) -> Option<&str> {
        self.methods
            .iter()
            .rev()
            .find(|m| m.request_id == request_id)
            .map(|m| m.method.as_str())
    }
    /// Note the HTTP method of a request (the recorder does this for every document, XHR and
    /// fetch request).
    pub fn record_method(&mut self, request_id: impl Into<String>, method: impl Into<String>) {
        if self.methods.len() >= MAX_RESPONSES * 2 {
            self.methods.remove(0);
        }
        self.methods.push(RequestMethod {
            request_id: request_id.into(),
            method: method.into(),
        });
    }
    /// Requests still in flight, oldest first. Long-lived connections (WebSocket,
    /// EventSource) are left out: they stay open by design. So is the browser's own
    /// favicon fetch: Edge on Windows can leave it open for the whole test, and the page
    /// never waits on it. Nor are `data:` and `blob:` URLs: they never reach the network, and
    /// Chrome often reports them starting but not finishing, so a page that draws pictures
    /// from them (canvas exports, inline images) looked stuck on dozens of "requests".
    pub fn in_flight(&self) -> Vec<RequestSeen> {
        let mut v: Vec<RequestSeen> = self
            .pending
            .values()
            .filter(|r| !matches!(r.resource_type.as_str(), "WebSocket" | "EventSource"))
            .filter(|r| !is_browser_favicon(r))
            .filter(|r| !r.url.starts_with("data:") && !r.url.starts_with("blob:"))
            .cloned()
            .collect();
        v.sort_by(|a, b| a.time.total_cmp(&b.time));
        v
    }
    fn start_pending(&mut self, r: RequestSeen) {
        if self.pending.len() >= MAX_PENDING
            && !self.pending.contains_key(&r.request_id)
            && let Some(oldest) = self
                .pending
                .values()
                .min_by(|a, b| a.time.total_cmp(&b.time))
                .map(|o| o.request_id.clone())
        {
            self.pending.remove(&oldest);
        }
        self.pending.insert(r.request_id.clone(), r);
    }
    fn end_pending(&mut self, request_id: &str) {
        self.pending.remove(request_id);
    }
    fn push_request(&mut self, r: RequestSeen) {
        if self.requests.len() >= MAX_RESPONSES {
            self.requests.remove(0);
            self.dropped += 1;
        }
        self.requests.push(r);
    }
    /// Keep a request that changes data (see [`Observations::writes`]).
    pub fn record_write(&mut self, w: WriteSeen) {
        if self.writes.len() >= MAX_WRITES {
            self.writes.remove(0);
        }
        self.writes.push(w);
    }
    /// Keep a text frame the page sent on a WebSocket (see [`Observations::ws_sent`]).
    pub fn record_ws_sent(&mut self, url: &str, payload: &str) {
        if payload.len() > MAX_BODY {
            return;
        }
        if self.ws_sent.len() >= MAX_WRITES {
            self.ws_sent.remove(0);
        }
        self.ws_sent.push(WsFrame {
            url: url.into(),
            payload: payload.into(),
        });
    }
    pub fn last_document(&self) -> Option<&ResponseInfo> {
        self.responses
            .iter()
            .rev()
            .find(|r| r.resource_type == "Document")
    }
    fn push_response(&mut self, r: ResponseInfo) {
        if self.responses.len() >= MAX_RESPONSES {
            // keep documents, drop the oldest non-document entry
            if let Some(i) = self
                .responses
                .iter()
                .position(|x| x.resource_type != "Document")
            {
                self.responses.remove(i);
            } else {
                self.responses.remove(0);
            }
            self.dropped += 1;
        }
        self.responses.push(r);
    }
    /// Record a response (the recorder calls this for every `Network.responseReceived`).
    pub(crate) fn on_response(&mut self, ev: &EventResponseReceived, time: f64) {
        let r = &ev.response;
        let rt = ev.r#type.clone();
        let keep_headers = matches!(
            rt,
            ResourceType::Document | ResourceType::Xhr | ResourceType::Fetch
        );
        let is_script = matches!(rt, ResourceType::Script);
        let mut headers = BTreeMap::new();
        if (keep_headers || is_script)
            && let Some(map) = r.headers.inner().as_object()
        {
            for (k, v) in map {
                let lk = k.to_ascii_lowercase();
                if is_script && lk != "sourcemap" && lk != "x-sourcemap" {
                    continue;
                }
                let v = v
                    .as_str()
                    .map(String::from)
                    .unwrap_or_else(|| v.to_string());
                headers.insert(lk, truncate(&v, 2000));
            }
        }
        let tls = r.security_details.as_ref().map(|d| TlsInfo {
            protocol: d.protocol.clone(),
            cipher: d.cipher.clone(),
            subject: d.subject_name.clone(),
            issuer: d.issuer.clone(),
            valid_to: num(&d.valid_to),
        });
        self.push_response(ResponseInfo {
            request_id: ev.request_id.inner().clone(),
            time,
            url: truncate(&r.url, 2000),
            status: r.status,
            mime: r.mime_type.clone(),
            resource_type: enum_str(&rt),
            headers,
            security_state: enum_str(&r.security_state),
            tls,
        });
    }

    /// Record a request as it leaves (the recorder calls this for every
    /// `Network.requestWillBeSent`).
    pub(crate) fn on_request(&mut self, ev: &EventRequestWillBeSent, time: f64) {
        let resource_type = ev.r#type.as_ref().map(enum_str).unwrap_or_default();
        let seen = RequestSeen {
            request_id: ev.request_id.inner().clone(),
            time,
            url: truncate(&ev.request.url, 2000),
            method: ev.request.method.clone(),
            resource_type: resource_type.clone(),
        };
        self.start_pending(seen.clone());
        self.push_request(seen);
        if matches!(
            ev.r#type,
            Some(ResourceType::Document | ResourceType::Xhr | ResourceType::Fetch)
        ) {
            self.record_method(ev.request_id.inner().clone(), ev.request.method.clone());
            if !matches!(ev.request.method.as_str(), "GET" | "HEAD" | "OPTIONS") {
                self.record_write(write_seen(ev));
            }
        }
        if let Some(referer) = ev.request.headers.inner().as_object().and_then(|h| {
            h.iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("referer"))
                .and_then(|(_, v)| v.as_str().map(String::from))
        }) && self.referers.len() < MAX_RESPONSES
        {
            self.referers.push(RefererInfo {
                url: truncate(&ev.request.url, 2000),
                referer: truncate(&referer, 2000),
                resource_type: resource_type.clone(),
            });
        }
        let kind = ev
            .request
            .mixed_content_type
            .as_ref()
            .map(enum_str)
            .unwrap_or_default();
        if !kind.is_empty() && kind != "none" && self.mixed_content.len() < 200 {
            self.mixed_content.push(MixedRequest {
                url: truncate(&ev.request.url, 500),
                kind,
                resource_type,
            });
        }
    }

    /// Add network events recorded elsewhere (raw CDP: `method` and its `params`, received at
    /// `time`), skipping requests and responses already recorded here. Used by the sidecar,
    /// which records a new page before the driver has taken it over. Returns how many were
    /// added.
    pub fn replay(&mut self, events: &[(String, serde_json::Value, f64)]) -> usize {
        let mut added = 0;
        for (method, params, time) in events {
            match method.as_str() {
                "Network.requestWillBeSent" => {
                    let Ok(ev) = serde_json::from_value::<EventRequestWillBeSent>(params.clone())
                    else {
                        continue;
                    };
                    // a redirect reuses the request id, so compare the address too
                    let id = ev.request_id.inner();
                    if self
                        .requests
                        .iter()
                        .any(|r| &r.request_id == id && r.url == ev.request.url)
                    {
                        continue;
                    }
                    self.on_request(&ev, *time);
                    added += 1;
                }
                "Network.responseReceived" => {
                    let Ok(ev) = serde_json::from_value::<EventResponseReceived>(params.clone())
                    else {
                        continue;
                    };
                    if self
                        .responses
                        .iter()
                        .any(|r| &r.request_id == ev.request_id.inner())
                    {
                        continue;
                    }
                    self.on_response(&ev, *time);
                    added += 1;
                }
                "Network.loadingFinished" | "Network.loadingFailed" => {
                    if let Some(id) = params["requestId"].as_str() {
                        self.end_pending(id);
                    }
                }
                _ => {}
            }
        }
        if added > 0 {
            self.requests.sort_by(|a, b| a.time.total_cmp(&b.time));
            self.responses.sort_by(|a, b| a.time.total_cmp(&b.time));
        }
        added
    }

    fn push_console(&mut self, c: ConsoleEntry) {
        if self.console.len() >= MAX_CONSOLE {
            self.console.remove(0);
            self.dropped += 1;
        }
        self.console.push(c);
    }
}

pub(crate) fn enum_str<T: Serialize>(v: &T) -> String {
    serde_json::to_value(v)
        .ok()
        .and_then(|v| v.as_str().map(String::from))
        .unwrap_or_default()
}

fn num<T: Serialize>(v: &T) -> f64 {
    serde_json::to_value(v)
        .ok()
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0)
}

pub(crate) fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn truncate(s: &str, n: usize) -> String {
    if s.len() <= n {
        s.to_string()
    } else {
        let mut end = n;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}…", &s[..end])
    }
}

pub(crate) async fn attach(
    page: &Page,
    obs: Arc<Mutex<Observations>>,
) -> Result<Vec<JoinHandle<()>>> {
    let mut tasks = Vec::new();

    let mut responses = page.event_listener::<EventResponseReceived>().await?;
    let o = obs.clone();
    tasks.push(tokio::spawn(async move {
        while let Some(ev) = responses.next().await {
            if let Ok(mut g) = o.lock() {
                g.on_response(&ev, now());
            }
        }
    }));

    let mut requests = page.event_listener::<EventRequestWillBeSent>().await?;
    let o = obs.clone();
    tasks.push(tokio::spawn(async move {
        while let Some(ev) = requests.next().await {
            if let Ok(mut g) = o.lock() {
                g.on_request(&ev, now());
            }
        }
    }));

    let mut finished = page.event_listener::<EventLoadingFinished>().await?;
    let o = obs.clone();
    tasks.push(tokio::spawn(async move {
        while let Some(ev) = finished.next().await {
            if let Ok(mut g) = o.lock() {
                g.end_pending(ev.request_id.inner());
            }
        }
    }));
    let mut failed = page.event_listener::<EventLoadingFailed>().await?;
    let o = obs.clone();
    tasks.push(tokio::spawn(async move {
        while let Some(ev) = failed.next().await {
            if let Ok(mut g) = o.lock() {
                g.end_pending(ev.request_id.inner());
            }
        }
    }));

    let mut console = page.event_listener::<EventConsoleApiCalled>().await?;
    let o = obs.clone();
    tasks.push(tokio::spawn(async move {
        while let Some(ev) = console.next().await {
            let text = ev
                .args
                .iter()
                .map(|a| {
                    a.value
                        .as_ref()
                        .map(|v| {
                            v.as_str()
                                .map(String::from)
                                .unwrap_or_else(|| v.to_string())
                        })
                        .or_else(|| a.description.clone())
                        .unwrap_or_default()
                })
                .collect::<Vec<_>>()
                .join(" ");
            let url = ev
                .stack_trace
                .as_ref()
                .and_then(|s| s.call_frames.first().map(|f| f.url.clone()))
                .unwrap_or_default();
            if let Ok(mut g) = o.lock() {
                g.push_console(ConsoleEntry {
                    time: now(),
                    level: enum_str(&ev.r#type),
                    source: "console".into(),
                    text: truncate(&text, 4000),
                    url,
                });
            }
        }
    }));

    let mut exceptions = page.event_listener::<EventExceptionThrown>().await?;
    let o = obs.clone();
    tasks.push(tokio::spawn(async move {
        while let Some(ev) = exceptions.next().await {
            let d = &ev.exception_details;
            let text = d
                .exception
                .as_ref()
                .and_then(|e| e.description.clone())
                .unwrap_or_else(|| d.text.clone());
            if let Ok(mut g) = o.lock() {
                g.push_console(ConsoleEntry {
                    time: now(),
                    level: "exception".into(),
                    source: "exception".into(),
                    text: truncate(&text, 4000),
                    url: d.url.clone().unwrap_or_default(),
                });
            }
        }
    }));

    let mut log = page.event_listener::<EventEntryAdded>().await?;
    let o = obs.clone();
    tasks.push(tokio::spawn(async move {
        while let Some(ev) = log.next().await {
            let e = &ev.entry;
            if let Ok(mut g) = o.lock() {
                g.push_console(ConsoleEntry {
                    time: now(),
                    level: enum_str(&e.level),
                    source: enum_str(&e.source),
                    text: truncate(&e.text, 4000),
                    url: e.url.clone().unwrap_or_default(),
                });
            }
        }
    }));

    let mut created = page.event_listener::<EventWebSocketCreated>().await?;
    let o = obs.clone();
    tasks.push(tokio::spawn(async move {
        while let Some(ev) = created.next().await {
            if let Ok(mut g) = o.lock() {
                if g.ws_urls.len() >= MAX_WRITES
                    && let Some(k) = g.ws_urls.keys().next().cloned()
                {
                    g.ws_urls.remove(&k);
                }
                g.ws_urls
                    .insert(ev.request_id.inner().clone(), ev.url.clone());
            }
        }
    }));
    let mut frames = page.event_listener::<EventWebSocketFrameSent>().await?;
    let o = obs.clone();
    tasks.push(tokio::spawn(async move {
        while let Some(ev) = frames.next().await {
            // opcode 1 is a text frame; SignalR's JSON protocol uses only those
            if ev.response.opcode != 1.0 {
                continue;
            }
            if let Ok(mut g) = o.lock() {
                let url = g
                    .ws_urls
                    .get(ev.request_id.inner())
                    .cloned()
                    .unwrap_or_default();
                g.record_ws_sent(&url, &ev.response.payload_data);
            }
        }
    }));

    Ok(tasks)
}

/// The parts of a request that changes data that a replay needs.
fn write_seen(ev: &EventRequestWillBeSent) -> WriteSeen {
    let headers = ev
        .request
        .headers
        .inner()
        .as_object()
        .map(|o| {
            o.iter()
                .map(|(k, v)| (k.to_ascii_lowercase(), v.as_str().unwrap_or("").to_string()))
                .filter(|(k, _)| k != "authorization" && k != "cookie")
                .collect()
        })
        .unwrap_or_default();
    let body: Option<Vec<u8>> = ev.request.post_data_entries.as_ref().map(|es| {
        es.iter()
            .filter_map(|e| e.bytes.as_ref())
            .flat_map(|b| {
                let s: &str = b.as_ref();
                base64::Engine::decode(&base64::engine::general_purpose::STANDARD, s)
                    .unwrap_or_default()
            })
            .collect()
    });
    WriteSeen {
        request_id: ev.request_id.inner().clone(),
        url: ev.request.url.clone(),
        method: ev.request.method.clone(),
        resource_type: ev.r#type.as_ref().map(enum_str).unwrap_or_default(),
        headers,
        // bodies too large for the event (has_post_data without entries) or over the cap
        // can't be replayed faithfully and are dropped
        body_missing: (ev.request.has_post_data == Some(true) && body.is_none())
            || body.as_ref().is_some_and(|b| b.len() > MAX_BODY),
        body: body.filter(|b| b.len() <= MAX_BODY),
    }
}

/// The browser's own favicon request (not one the page made): type `Other` and a path
/// ending in `/favicon.ico`.
fn is_browser_favicon(r: &RequestSeen) -> bool {
    if r.resource_type != "Other" {
        return false;
    }
    let path = r.url.split(['?', '#']).next().unwrap_or("");
    path.ends_with("/favicon.ico")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_adds_what_was_missed_once() {
        let req = serde_json::json!({
            "requestId": "1", "loaderId": "1", "documentURL": "http://a.test/", "timestamp": 1.0,
            "wallTime": 1.0, "initiator": {"type": "other"}, "redirectHasExtraInfo": false,
            "type": "Document",
            "request": {"url": "http://a.test/", "method": "GET", "headers": {"Referer": "http://b.test/"},
                        "initialPriority": "VeryHigh", "referrerPolicy": "no-referrer", "mixedContentType": "none"}
        });
        let resp = serde_json::json!({
            "requestId": "1", "loaderId": "1", "timestamp": 1.1, "type": "Document", "hasExtraInfo": false,
            "response": {"url": "http://a.test/", "status": 200, "statusText": "OK",
                         "headers": {"Server": "Kestrel", "Content-Type": "text/html"},
                         "mimeType": "text/html", "charset": "utf-8", "connectionReused": false, "connectionId": 1,
                         "encodedDataLength": 10, "securityState": "neutral"}
        });
        let events = vec![
            ("Network.requestWillBeSent".to_string(), req, 10.0),
            ("Network.responseReceived".to_string(), resp, 10.1),
            (
                "Network.loadingFinished".to_string(),
                serde_json::json!({"requestId": "1"}),
                10.2,
            ),
            (
                "Page.frameNavigated".to_string(),
                serde_json::json!({}),
                10.3,
            ),
        ];
        let mut o = Observations::default();
        assert_eq!(o.replay(&events), 2);
        assert_eq!(o.responses.len(), 1);
        assert_eq!(o.responses[0].headers["server"], "Kestrel");
        assert_eq!(o.responses[0].resource_type, "Document");
        assert_eq!(o.responses[0].time, 10.1);
        assert_eq!(o.requests.len(), 1);
        assert_eq!(o.referers.len(), 1);
        assert_eq!(o.method_of("1"), Some("GET"));
        assert!(o.pending.is_empty());
        // the live recorder saw them too: nothing twice
        assert_eq!(o.replay(&events), 0);
        assert_eq!(o.responses.len(), 1);
    }

    fn req(id: &str, t: f64, rt: &str) -> RequestSeen {
        RequestSeen {
            request_id: id.into(),
            time: t,
            url: format!("https://app.test/{id}"),
            method: "GET".into(),
            resource_type: rt.into(),
        }
    }

    #[test]
    fn in_flight_leaves_out_data_and_blob_urls() {
        let mut o = Observations::default();
        let mut inline = req("img", 1.0, "Image");
        inline.url = "data:image/png;base64,iVBORw0KGgo=".into();
        o.start_pending(inline);
        let mut blob = req("blob", 1.5, "Image");
        blob.url = "blob:http://app.test/5f1c".into();
        o.start_pending(blob);
        o.start_pending(req("api", 2.0, "Fetch"));
        let f = o.in_flight();
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].request_id, "api");
    }

    #[test]
    fn in_flight_tracks_unfinished_requests() {
        let mut o = Observations::default();
        o.start_pending(req("b", 2.0, "Fetch"));
        o.start_pending(req("a", 1.0, "XHR"));
        o.start_pending(req("ws", 0.5, "WebSocket"));
        o.end_pending("b");
        let f = o.in_flight();
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].request_id, "a");
    }

    #[test]
    fn in_flight_leaves_out_the_browser_favicon() {
        let mut o = Observations::default();
        o.start_pending(req("favicon.ico", 1.0, "Other"));
        // the page's own fetch of the same path still counts
        o.start_pending(req("favicon.ico?v=2", 2.0, "Fetch"));
        let f = o.in_flight();
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].resource_type, "Fetch");
    }

    #[test]
    fn pending_is_bounded() {
        let mut o = Observations::default();
        for i in 0..(MAX_PENDING + 10) {
            o.start_pending(req(&i.to_string(), i as f64, "Fetch"));
        }
        assert_eq!(o.pending.len(), MAX_PENDING);
        assert!(!o.pending.contains_key("0"));
    }
}
