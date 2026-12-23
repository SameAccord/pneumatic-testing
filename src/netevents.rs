//! Live network events while a test runs, like Playwright's `page.on("request")`,
//! `page.on("response")`, `page.on("requestfinished")` and `page.on("requestfailed")`.
//!
//! ```no_run
//! # async fn demo(tab: &pneumatic::Tab) -> anyhow::Result<()> {
//! use futures::StreamExt;
//! use pneumatic::netevents::NetworkEvent;
//!
//! // a callback for each request as it leaves
//! let l = tab.on_request(|r| println!("{r}")).await?;
//! // or a stream of every event
//! let mut events = tab.network_events().await?;
//! tab.click("role=button[name=Save]").await?;
//! while let Some(ev) = events.next().await {
//!     if let NetworkEvent::Response(r) = &ev && r.url.contains("/api/save") {
//!         assert_eq!(r.status, 200);
//!         break;
//!     }
//! }
//! l.remove();
//! # Ok(()) }
//! ```
//!
//! Events for one request come in order: [`NetworkEvent::Request`], then
//! [`NetworkEvent::Response`], then [`NetworkEvent::RequestFinished`] or
//! [`NetworkEvent::RequestFailed`] (a request can fail before or after its response, as when
//! the page is left mid-download). A redirect gives a response and a "finished" for the first
//! address, then a new request with [`RequestEvent::redirected_from`] set. A request stopped by
//! a route ([`crate::route`]), the request gate or the browser (blocked, cancelled, offline)
//! comes as [`NetworkEvent::RequestFailed`]. Bodies: [`crate::Tab::response_body`] with the
//! event's `request_id`, once the request has finished.
//!
//! Callbacks run on a background task as events arrive; keep them short (send the event on a
//! channel to do slow work). Listening starts with the first subscription: earlier traffic is in
//! [`crate::Tab::observations`].
//!
//! Personal data: the events carry what the page really sent and received, as Playwright's do.
//! What pneumatic itself writes about them is masked: their `Display` and `Debug` output
//! (so `println!("{ev}")` and `{ev:?}` in a log) mask query values, headers and bodies with the
//! sensitive-data scanner ([`crate::sensitive`]) and hide `Authorization` and cookie headers,
//! the same masking traces use.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::task::{Context, Poll};

use anyhow::Result;
use base64::Engine;
use chromiumoxide::Page;
use chromiumoxide::cdp::browser_protocol::network::{
    EventLoadingFailed, EventLoadingFinished, EventRequestWillBeSent, EventResponseReceived,
    Headers, ResourceType,
};
use futures::{FutureExt, Stream, StreamExt};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::observe::now;
use crate::sensitive::{Scanner, mask_by_key, sensitive_key};
use crate::tab::Tab;

/// A request as it leaves the page (`page.on("request")`).
#[derive(Clone, PartialEq)]
pub struct RequestEvent {
    /// DevTools request id; the same on the response and the finished or failed event
    pub request_id: String,
    pub url: String,
    pub method: String,
    /// header names lower-cased
    pub headers: BTreeMap<String, String>,
    /// the body, when the browser included it (large uploads are left out)
    pub post_data: Option<Vec<u8>>,
    /// `Document`, `XHR`, `Fetch`, `Script`, `Image`, `WebSocket`...
    pub resource_type: String,
    pub frame_id: Option<String>,
    /// a page or frame navigation
    pub is_navigation: bool,
    /// the address that redirected here
    pub redirected_from: Option<String>,
    /// seconds since the Unix epoch
    pub time: f64,
}

/// A response's status and headers (`page.on("response")`); the body comes later with
/// [`crate::Tab::response_body`].
#[derive(Clone, PartialEq)]
pub struct ResponseEvent {
    pub request_id: String,
    pub url: String,
    pub method: String,
    pub status: i64,
    pub status_text: String,
    /// header names lower-cased
    pub headers: BTreeMap<String, String>,
    pub mime_type: String,
    pub resource_type: String,
    pub from_cache: bool,
    pub from_service_worker: bool,
    pub remote_address: Option<String>,
    pub time: f64,
}

/// A request whose response arrived in full (`page.on("requestfinished")`).
#[derive(Clone, PartialEq)]
pub struct FinishedEvent {
    pub request_id: String,
    pub url: String,
    pub method: String,
    pub resource_type: String,
    /// the response's status, when one was seen
    pub status: Option<i64>,
    /// bytes received, compressed
    pub encoded_bytes: f64,
    /// from the request leaving to the last byte, when both were seen
    pub duration_ms: Option<f64>,
    pub time: f64,
}

/// A request that failed (`page.on("requestfailed")`): network error, aborted by a route,
/// blocked, cancelled because the page moved on.
#[derive(Clone, PartialEq)]
pub struct FailedEvent {
    pub request_id: String,
    pub url: String,
    pub method: String,
    pub resource_type: String,
    /// the browser's error, e.g. `net::ERR_FAILED`, `net::ERR_CONNECTION_REFUSED`
    pub error: String,
    pub canceled: bool,
    /// why the browser blocked it (`mixed-content`, `inspector`...), if it did
    pub blocked_reason: Option<String>,
    pub time: f64,
}

/// One network event.
#[derive(Clone, PartialEq)]
pub enum NetworkEvent {
    Request(RequestEvent),
    Response(ResponseEvent),
    RequestFinished(FinishedEvent),
    RequestFailed(FailedEvent),
}

impl NetworkEvent {
    /// `request`, `response`, `requestfinished` or `requestfailed` (Playwright's event names).
    pub fn kind(&self) -> &'static str {
        match self {
            NetworkEvent::Request(_) => "request",
            NetworkEvent::Response(_) => "response",
            NetworkEvent::RequestFinished(_) => "requestfinished",
            NetworkEvent::RequestFailed(_) => "requestfailed",
        }
    }
    pub fn request_id(&self) -> &str {
        match self {
            NetworkEvent::Request(e) => &e.request_id,
            NetworkEvent::Response(e) => &e.request_id,
            NetworkEvent::RequestFinished(e) => &e.request_id,
            NetworkEvent::RequestFailed(e) => &e.request_id,
        }
    }
    pub fn url(&self) -> &str {
        match self {
            NetworkEvent::Request(e) => &e.url,
            NetworkEvent::Response(e) => &e.url,
            NetworkEvent::RequestFinished(e) => &e.url,
            NetworkEvent::RequestFailed(e) => &e.url,
        }
    }
}

// ---------- masked output ----------

fn masked_url(url: &str) -> String {
    crate::trace::mask_url(Scanner::default_ref(), url)
}

/// Header values with credentials hidden and personal data masked.
pub fn masked_headers(h: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let sc = Scanner::default_ref();
    h.iter()
        .map(|(k, v)| {
            let secret = matches!(
                k.as_str(),
                "authorization" | "proxy-authorization" | "cookie" | "set-cookie"
            ) || sensitive_key(k).is_some();
            let v = if secret {
                mask_by_key(v)
            } else {
                sc.mask_text(v)
            };
            (k.clone(), v)
        })
        .collect()
}

fn masked_body(b: &[u8]) -> String {
    let t = String::from_utf8_lossy(&b[..b.len().min(2000)]);
    let mut s = Scanner::default_ref().mask_text(&t);
    if b.len() > 2000 {
        s.push_str(&format!("… ({} bytes)", b.len()));
    }
    s
}

impl std::fmt::Display for RequestEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "request {} {} ({})",
            self.method,
            masked_url(&self.url),
            self.resource_type
        )
    }
}
impl std::fmt::Display for ResponseEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "response {} {} {} ({})",
            self.status,
            self.method,
            masked_url(&self.url),
            self.mime_type
        )
    }
}
impl std::fmt::Display for FinishedEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "requestfinished {} {}",
            self.method,
            masked_url(&self.url)
        )?;
        if let Some(s) = self.status {
            write!(f, " {s}")?;
        }
        if let Some(d) = self.duration_ms {
            write!(f, " in {d:.0} ms")?;
        }
        Ok(())
    }
}
impl std::fmt::Display for FailedEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "requestfailed {} {}: {}",
            self.method,
            masked_url(&self.url),
            self.error
        )
    }
}
impl std::fmt::Display for NetworkEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NetworkEvent::Request(e) => e.fmt(f),
            NetworkEvent::Response(e) => e.fmt(f),
            NetworkEvent::RequestFinished(e) => e.fmt(f),
            NetworkEvent::RequestFailed(e) => e.fmt(f),
        }
    }
}

impl std::fmt::Debug for RequestEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RequestEvent")
            .field("request_id", &self.request_id)
            .field("url", &masked_url(&self.url))
            .field("method", &self.method)
            .field("headers", &masked_headers(&self.headers))
            .field("post_data", &self.post_data.as_deref().map(masked_body))
            .field("resource_type", &self.resource_type)
            .field("is_navigation", &self.is_navigation)
            .field(
                "redirected_from",
                &self.redirected_from.as_deref().map(masked_url),
            )
            .finish()
    }
}
impl std::fmt::Debug for ResponseEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResponseEvent")
            .field("request_id", &self.request_id)
            .field("url", &masked_url(&self.url))
            .field("method", &self.method)
            .field("status", &self.status)
            .field("headers", &masked_headers(&self.headers))
            .field("mime_type", &self.mime_type)
            .field("resource_type", &self.resource_type)
            .field("from_cache", &self.from_cache)
            .finish()
    }
}
impl std::fmt::Debug for FinishedEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FinishedEvent")
            .field("request_id", &self.request_id)
            .field("url", &masked_url(&self.url))
            .field("method", &self.method)
            .field("status", &self.status)
            .field("encoded_bytes", &self.encoded_bytes)
            .field("duration_ms", &self.duration_ms)
            .finish()
    }
}
impl std::fmt::Debug for FailedEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FailedEvent")
            .field("request_id", &self.request_id)
            .field("url", &masked_url(&self.url))
            .field("method", &self.method)
            .field("error", &self.error)
            .field("canceled", &self.canceled)
            .field("blocked_reason", &self.blocked_reason)
            .finish()
    }
}
impl std::fmt::Debug for NetworkEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NetworkEvent::Request(e) => e.fmt(f),
            NetworkEvent::Response(e) => e.fmt(f),
            NetworkEvent::RequestFinished(e) => e.fmt(f),
            NetworkEvent::RequestFailed(e) => e.fmt(f),
        }
    }
}

// ---------- turning DevTools events into these ----------

fn enum_str<T: serde::Serialize>(v: &T) -> String {
    serde_json::to_value(v)
        .ok()
        .and_then(|v| v.as_str().map(String::from))
        .unwrap_or_default()
}

fn headers_of(h: &Headers) -> BTreeMap<String, String> {
    h.inner()
        .as_object()
        .map(|o| {
            o.iter()
                .map(|(k, v)| {
                    (
                        k.to_ascii_lowercase(),
                        v.as_str()
                            .map(String::from)
                            .unwrap_or_else(|| v.to_string()),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

/// A DevTools event, as the hub sorts them.
#[derive(Debug, Clone)]
pub(crate) enum Raw {
    Request(Arc<EventRequestWillBeSent>),
    Response(Arc<EventResponseReceived>),
    Finished(Arc<EventLoadingFinished>),
    Failed(Arc<EventLoadingFailed>),
}

impl Raw {
    /// The browser's monotonic time, and an order for events stamped the same.
    fn key(&self) -> (f64, u8) {
        match self {
            Raw::Request(e) => (*e.timestamp.inner(), 0),
            Raw::Response(e) => (*e.timestamp.inner(), 1),
            Raw::Finished(e) => (*e.timestamp.inner(), 2),
            Raw::Failed(e) => (*e.timestamp.inner(), 3),
        }
    }
}

#[derive(Debug, Clone)]
struct Pending {
    url: String,
    method: String,
    resource_type: String,
    status: Option<i64>,
    /// browser monotonic seconds when it left
    started: f64,
}

/// Request state between events: the URL and method of each open request (finished and failed
/// events carry only the id). Bounded.
#[derive(Default)]
pub(crate) struct Tracker {
    open: HashMap<String, Pending>,
    order: VecDeque<String>,
    /// events that came before the one they follow (a response before its request, a
    /// "finished" before its response), held until it comes or [`HOLD`] passes
    held: Vec<(std::time::Instant, Raw)>,
}

/// How long an event waits for the one it follows before it is delivered anyway.
pub(crate) const HOLD: std::time::Duration = std::time::Duration::from_millis(300);

const MAX_OPEN: usize = 5000;

impl Tracker {
    fn remember(&mut self, id: &str, p: Pending) {
        if !self.open.contains_key(id) {
            self.order.push_back(id.to_string());
        }
        self.open.insert(id.to_string(), p);
        while self.open.len() > MAX_OPEN {
            match self.order.pop_front() {
                Some(old) => {
                    self.open.remove(&old);
                }
                None => break,
            }
        }
    }

    fn take(&mut self, id: &str) -> Option<Pending> {
        let p = self.open.remove(id);
        if p.is_some()
            && let Some(i) = self.order.iter().position(|x| x == id)
        {
            self.order.remove(i);
        }
        p
    }

    /// Whether `raw` must wait: each event type comes on its own channel, so a response can be
    /// read before its request, or a "finished" before its response.
    fn early(&self, raw: &Raw) -> bool {
        match raw {
            Raw::Response(e) => !self.open.contains_key(e.request_id.inner()),
            Raw::Finished(e) => self
                .open
                .get(e.request_id.inner())
                .is_some_and(|p| p.status.is_none()),
            _ => false,
        }
    }

    /// Take a DevTools event: the events to deliver now, in order (held ones included once
    /// what they wait for has come).
    pub(crate) fn push(&mut self, raw: Raw, now: std::time::Instant) -> Vec<NetworkEvent> {
        if self.early(&raw) {
            self.held.push((now, raw));
            return Vec::new();
        }
        let mut out = self.translate(&raw);
        // what was waiting may go now (a response lets its "finished" go)
        while let Some(i) = self.held.iter().position(|(_, r)| !self.early(r)) {
            let (_, r) = self.held.remove(i);
            out.extend(self.translate(&r));
        }
        out
    }

    /// Deliver held events older than [`HOLD`] (their request started before listening, or
    /// the browser never sent the event they wait for).
    pub(crate) fn flush(&mut self, now: std::time::Instant) -> Vec<NetworkEvent> {
        let mut out = Vec::new();
        while let Some(i) = self
            .held
            .iter()
            .position(|(t, _)| now.duration_since(*t) >= HOLD)
        {
            let (_, r) = self.held.remove(i);
            out.extend(self.translate(&r));
        }
        out
    }

    /// The events one DevTools event stands for (a redirect is three).
    pub(crate) fn translate(&mut self, raw: &Raw) -> Vec<NetworkEvent> {
        let t = now();
        let mut out = Vec::new();
        match raw {
            Raw::Request(e) => {
                let id = e.request_id.inner().clone();
                let resource_type = e.r#type.as_ref().map(enum_str).unwrap_or_default();
                let mut redirected_from = None;
                if let Some(r) = &e.redirect_response {
                    let prev = self.take(&id);
                    let method = prev
                        .as_ref()
                        .map(|p| p.method.clone())
                        .unwrap_or_else(|| e.request.method.clone());
                    out.push(NetworkEvent::Response(ResponseEvent {
                        request_id: id.clone(),
                        url: r.url.clone(),
                        method: method.clone(),
                        status: r.status,
                        status_text: r.status_text.clone(),
                        headers: headers_of(&r.headers),
                        mime_type: r.mime_type.clone(),
                        resource_type: resource_type.clone(),
                        from_cache: r.from_disk_cache == Some(true),
                        from_service_worker: r.from_service_worker == Some(true),
                        remote_address: r.remote_ip_address.clone(),
                        time: t,
                    }));
                    out.push(NetworkEvent::RequestFinished(FinishedEvent {
                        request_id: id.clone(),
                        url: r.url.clone(),
                        method,
                        resource_type: resource_type.clone(),
                        status: Some(r.status),
                        encoded_bytes: r.encoded_data_length,
                        duration_ms: prev.map(|p| (*e.timestamp.inner() - p.started) * 1000.0),
                        time: t,
                    }));
                    redirected_from = Some(r.url.clone());
                }
                let post_data = e.request.post_data_entries.as_ref().map(|es| {
                    es.iter()
                        .filter_map(|x| x.bytes.as_ref())
                        .flat_map(|b| {
                            let s: &str = b.as_ref();
                            base64::engine::general_purpose::STANDARD
                                .decode(s)
                                .unwrap_or_default()
                        })
                        .collect::<Vec<u8>>()
                });
                let url = format!(
                    "{}{}",
                    e.request.url,
                    e.request.url_fragment.clone().unwrap_or_default()
                );
                self.remember(
                    &id,
                    Pending {
                        url: url.clone(),
                        method: e.request.method.clone(),
                        resource_type: resource_type.clone(),
                        status: None,
                        started: *e.timestamp.inner(),
                    },
                );
                out.push(NetworkEvent::Request(RequestEvent {
                    is_navigation: matches!(e.r#type, Some(ResourceType::Document))
                        && e.loader_id.inner() == e.request_id.inner(),
                    request_id: id,
                    url,
                    method: e.request.method.clone(),
                    headers: headers_of(&e.request.headers),
                    post_data,
                    resource_type,
                    frame_id: e.frame_id.as_ref().map(|f| f.inner().clone()),
                    redirected_from,
                    time: t,
                }));
            }
            Raw::Response(e) => {
                let id = e.request_id.inner().clone();
                let r = &e.response;
                let method = match self.open.get_mut(&id) {
                    Some(p) => {
                        p.status = Some(r.status);
                        p.method.clone()
                    }
                    None => String::new(),
                };
                out.push(NetworkEvent::Response(ResponseEvent {
                    request_id: id,
                    url: r.url.clone(),
                    method,
                    status: r.status,
                    status_text: r.status_text.clone(),
                    headers: headers_of(&r.headers),
                    mime_type: r.mime_type.clone(),
                    resource_type: enum_str(&e.r#type),
                    from_cache: r.from_disk_cache == Some(true),
                    from_service_worker: r.from_service_worker == Some(true),
                    remote_address: r.remote_ip_address.clone(),
                    time: t,
                }));
            }
            Raw::Finished(e) => {
                let id = e.request_id.inner().clone();
                let p = self.take(&id);
                out.push(NetworkEvent::RequestFinished(FinishedEvent {
                    url: p.as_ref().map(|p| p.url.clone()).unwrap_or_default(),
                    method: p.as_ref().map(|p| p.method.clone()).unwrap_or_default(),
                    resource_type: p
                        .as_ref()
                        .map(|p| p.resource_type.clone())
                        .unwrap_or_default(),
                    status: p.as_ref().and_then(|p| p.status),
                    duration_ms: p.map(|p| (*e.timestamp.inner() - p.started) * 1000.0),
                    request_id: id,
                    encoded_bytes: e.encoded_data_length,
                    time: t,
                }));
            }
            Raw::Failed(e) => {
                let id = e.request_id.inner().clone();
                let p = self.take(&id);
                out.push(NetworkEvent::RequestFailed(FailedEvent {
                    url: p.as_ref().map(|p| p.url.clone()).unwrap_or_default(),
                    method: p.as_ref().map(|p| p.method.clone()).unwrap_or_default(),
                    resource_type: enum_str(&e.r#type),
                    error: e.error_text.clone(),
                    canceled: e.canceled == Some(true),
                    blocked_reason: e.blocked_reason.as_ref().map(enum_str),
                    request_id: id,
                    time: t,
                }));
            }
        }
        out
    }
}

/// Sort a batch of events that arrived together into the browser's order: each event type
/// comes on its own channel, so a response can be read before its request.
pub(crate) fn sort_batch(batch: &mut [Raw]) {
    batch.sort_by(|a, b| {
        let (ta, ra) = a.key();
        let (tb, rb) = b.key();
        ta.partial_cmp(&tb)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(ra.cmp(&rb))
    });
}

// ---------- the hub ----------

/// A subscriber; returns `false` to be removed (its stream was dropped).
type Sink = Arc<dyn Fn(&NetworkEvent) -> bool + Send + Sync>;

/// Delivers a tab's network events to its subscribers. One per tab, started on first use.
pub(crate) struct Hub {
    subs: Mutex<Vec<(u64, Sink)>>,
    next: AtomicU64,
}

impl Hub {
    async fn start(page: &Page) -> Result<(Arc<Hub>, JoinHandle<()>)> {
        let reqs = page.event_listener::<EventRequestWillBeSent>().await?;
        let resps = page.event_listener::<EventResponseReceived>().await?;
        let fins = page.event_listener::<EventLoadingFinished>().await?;
        let fails = page.event_listener::<EventLoadingFailed>().await?;
        let merged = futures::stream::select_all(vec![
            reqs.map(Raw::Request).boxed(),
            resps.map(Raw::Response).boxed(),
            fins.map(Raw::Finished).boxed(),
            fails.map(Raw::Failed).boxed(),
        ]);
        let hub = Arc::new(Hub {
            subs: Mutex::new(Vec::new()),
            next: AtomicU64::new(1),
        });
        let weak = Arc::downgrade(&hub);
        let task = tokio::spawn(run(merged, weak));
        Ok((hub, task))
    }

    pub(crate) fn subscribe(self: &Arc<Self>, sink: Sink) -> u64 {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        self.subs.lock().unwrap().push((id, sink));
        id
    }

    fn unsubscribe(&self, id: u64) -> bool {
        let mut g = self.subs.lock().unwrap();
        let before = g.len();
        g.retain(|(i, _)| *i != id);
        g.len() != before
    }

    fn emit(&self, ev: &NetworkEvent) {
        let subs: Vec<(u64, Sink)> = self.subs.lock().unwrap().clone();
        let mut gone = Vec::new();
        for (id, f) in subs {
            // a panicking callback must not stop the events for everyone else
            let ok = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(ev)));
            match ok {
                Ok(true) => {}
                Ok(false) => gone.push(id),
                Err(_) => tracing::warn!("a network event callback panicked on {ev}"),
            }
        }
        if !gone.is_empty() {
            self.subs.lock().unwrap().retain(|(i, _)| !gone.contains(i));
        }
    }
}

async fn run(mut merged: impl Stream<Item = Raw> + Unpin, hub: Weak<Hub>) {
    let mut tracker = Tracker::default();
    loop {
        let first = if tracker.held.is_empty() {
            merged.next().await
        } else {
            // wake up to deliver held events that waited long enough
            match tokio::time::timeout(HOLD / 3, merged.next()).await {
                Ok(x) => x,
                Err(_) => {
                    let Some(hub) = hub.upgrade() else { return };
                    for ev in tracker.flush(std::time::Instant::now()) {
                        hub.emit(&ev);
                    }
                    continue;
                }
            }
        };
        let Some(first) = first else { return };
        let mut batch = vec![first];
        // everything already waiting on the other channels joins this batch
        while let Some(Some(more)) = merged.next().now_or_never() {
            batch.push(more);
            if batch.len() >= 1000 {
                break;
            }
        }
        sort_batch(&mut batch);
        let Some(hub) = hub.upgrade() else { return };
        let now = std::time::Instant::now();
        let mut evs = Vec::new();
        for raw in batch {
            evs.extend(tracker.push(raw, now));
        }
        evs.extend(tracker.flush(now));
        for ev in evs {
            tracing::trace!("{ev}");
            hub.emit(&ev);
        }
    }
}

/// A callback added with [`Tab::on_request`] and friends; it stays until [`Listener::remove`]
/// or the tab is dropped.
#[derive(Debug)]
pub struct Listener {
    hub: Weak<Hub>,
    id: u64,
}

impl std::fmt::Debug for Hub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Hub({} subscribers)",
            self.subs.lock().map(|s| s.len()).unwrap_or(0)
        )
    }
}

impl Listener {
    /// Stop calling the callback. Returns whether it was still registered.
    pub fn remove(self) -> bool {
        self.hub.upgrade().is_some_and(|h| h.unsubscribe(self.id))
    }
}

/// Every network event of a tab as a [`Stream`] (see [`Tab::network_events`]). Dropping it
/// stops the subscription.
pub struct NetworkEvents {
    rx: mpsc::UnboundedReceiver<NetworkEvent>,
}

impl Stream for NetworkEvents {
    type Item = NetworkEvent;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<NetworkEvent>> {
        self.rx.poll_recv(cx)
    }
}

impl NetworkEvents {
    /// The next event of `kind` (`request`, `response`, `requestfinished`, `requestfailed`)
    /// whose URL contains `url_part`, or `None` after `timeout`.
    pub async fn next_matching(
        &mut self,
        kind: &str,
        url_part: &str,
        timeout: std::time::Duration,
    ) -> Option<NetworkEvent> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            match tokio::time::timeout_at(deadline, self.rx.recv()).await {
                Ok(Some(ev)) if ev.kind() == kind && ev.url().contains(url_part) => {
                    return Some(ev);
                }
                Ok(Some(_)) => continue,
                Ok(None) | Err(_) => return None,
            }
        }
    }
}

impl Tab {
    /// This tab's event hub, started on first use.
    pub(crate) async fn network_hub(&self) -> Result<Arc<Hub>> {
        let mut g = self.addons.net.lock().await;
        if let Some(h) = &*g {
            return Ok(h.clone());
        }
        let (hub, task) = Hub::start(self.page()).await?;
        self.addons.tasks.lock().unwrap().push(task);
        *g = Some(hub.clone());
        Ok(hub)
    }

    /// Call `f` for every network event (requests, responses, finished and failed requests)
    /// from now on. See [`crate::netevents`].
    pub async fn on_network_event(
        &self,
        f: impl Fn(&NetworkEvent) + Send + Sync + 'static,
    ) -> Result<Listener> {
        let hub = self.network_hub().await?;
        let id = hub.subscribe(Arc::new(move |e| {
            f(e);
            true
        }));
        Ok(Listener {
            hub: Arc::downgrade(&hub),
            id,
        })
    }

    /// `page.on("request")`: `f` gets each request as it leaves the page.
    pub async fn on_request(
        &self,
        f: impl Fn(&RequestEvent) + Send + Sync + 'static,
    ) -> Result<Listener> {
        self.on_network_event(move |e| {
            if let NetworkEvent::Request(r) = e {
                f(r)
            }
        })
        .await
    }

    /// `page.on("response")`: `f` gets each response's status and headers as they arrive.
    pub async fn on_response(
        &self,
        f: impl Fn(&ResponseEvent) + Send + Sync + 'static,
    ) -> Result<Listener> {
        self.on_network_event(move |e| {
            if let NetworkEvent::Response(r) = e {
                f(r)
            }
        })
        .await
    }

    /// `page.on("requestfinished")`: `f` gets each request whose response arrived in full.
    pub async fn on_request_finished(
        &self,
        f: impl Fn(&FinishedEvent) + Send + Sync + 'static,
    ) -> Result<Listener> {
        self.on_network_event(move |e| {
            if let NetworkEvent::RequestFinished(r) = e {
                f(r)
            }
        })
        .await
    }

    /// `page.on("requestfailed")`: `f` gets each request that failed (network error, aborted
    /// by a route, blocked, cancelled).
    pub async fn on_request_failed(
        &self,
        f: impl Fn(&FailedEvent) + Send + Sync + 'static,
    ) -> Result<Listener> {
        self.on_network_event(move |e| {
            if let NetworkEvent::RequestFailed(r) = e {
                f(r)
            }
        })
        .await
    }

    /// Every network event from now on, as a stream (unbounded: read it, or drop it).
    pub async fn network_events(&self) -> Result<NetworkEvents> {
        let hub = self.network_hub().await?;
        let (tx, rx) = mpsc::unbounded_channel();
        hub.subscribe(Arc::new(move |e| tx.send(e.clone()).is_ok()));
        Ok(NetworkEvents { rx })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn req(id: &str, url: &str, ts: f64, redirect: Option<serde_json::Value>) -> Raw {
        let mut v = json!({
            "requestId": id, "loaderId": id, "documentURL": url,
            "request": {"url": url, "method": "POST", "headers": {"Authorization": "Bearer abc.def", "X-Mrn": "MRN 1234567"},
                        "initialPriority": "High", "referrerPolicy": "no-referrer",
                        "postDataEntries": [{"bytes": base64::engine::general_purpose::STANDARD.encode("ssn=123-45-6789")}]},
            "timestamp": ts, "wallTime": 0.0, "initiator": {"type": "other"},
            "redirectHasExtraInfo": false, "type": "Document", "frameId": "F1"
        });
        if let Some(r) = redirect {
            v["redirectResponse"] = r;
        }
        Raw::Request(Arc::new(serde_json::from_value(v).unwrap()))
    }

    fn response_json(url: &str, status: i64) -> serde_json::Value {
        json!({"url": url, "status": status, "statusText": "OK", "headers": {"Content-Type": "text/html"},
               "mimeType": "text/html", "charset": "", "connectionReused": false, "connectionId": 0.0,
               "encodedDataLength": 10.0, "securityState": "neutral"})
    }

    fn resp(id: &str, url: &str, ts: f64) -> Raw {
        Raw::Response(Arc::new(
            serde_json::from_value(
                json!({"requestId": id, "loaderId": id, "timestamp": ts, "type": "Document",
                "response": response_json(url, 200), "hasExtraInfo": false}),
            )
            .unwrap(),
        ))
    }

    fn fin(id: &str, ts: f64) -> Raw {
        Raw::Finished(Arc::new(
            serde_json::from_value(
                json!({"requestId": id, "timestamp": ts, "encodedDataLength": 99.0}),
            )
            .unwrap(),
        ))
    }

    fn fail(id: &str, ts: f64) -> Raw {
        Raw::Failed(Arc::new(
            serde_json::from_value(json!({"requestId": id, "timestamp": ts, "type": "Fetch",
                "errorText": "net::ERR_FAILED", "canceled": false}))
            .unwrap(),
        ))
    }

    #[test]
    fn a_batch_is_put_back_in_browser_order() {
        // read off three channels in the wrong order
        let mut b = vec![
            fin("1", 3.0),
            resp("1", "http://a.test/", 2.0),
            req("1", "http://a.test/", 1.0, None),
        ];
        sort_batch(&mut b);
        let mut t = Tracker::default();
        let kinds: Vec<&str> = b
            .iter()
            .flat_map(|r| t.translate(r))
            .map(|e| e.kind())
            .collect();
        assert_eq!(kinds, ["request", "response", "requestfinished"]);
        // same timestamp: request before response before finished
        let mut b = vec![fin("2", 5.0), resp("2", "u", 5.0), req("2", "u", 5.0, None)];
        sort_batch(&mut b);
        assert!(matches!(b[0], Raw::Request(_)) && matches!(b[2], Raw::Finished(_)));
    }

    #[test]
    fn events_read_too_early_wait_for_the_one_they_follow() {
        let t0 = std::time::Instant::now();
        let mut t = Tracker::default();
        let kinds = |v: Vec<NetworkEvent>| v.iter().map(|e| e.kind()).collect::<Vec<_>>();
        assert_eq!(kinds(t.push(req("1", "u", 1.0, None), t0)), ["request"]);
        // "finished" read before the response: held
        assert!(t.push(fin("1", 1.3), t0).is_empty());
        assert_eq!(
            kinds(t.push(resp("1", "u", 1.2), t0)),
            ["response", "requestfinished"]
        );
        // a response before its request: held, then both in order
        assert!(t.push(resp("2", "v", 2.1), t0).is_empty());
        assert_eq!(
            kinds(t.push(req("2", "v", 2.0, None), t0)),
            ["request", "response"]
        );
        // a response for a request from before listening goes out after the hold
        assert!(t.push(resp("3", "w", 3.0), t0).is_empty());
        assert!(t.flush(t0 + HOLD / 2).is_empty());
        assert_eq!(kinds(t.flush(t0 + HOLD)), ["response"]);
        // a failure does not wait for a response
        t.push(req("4", "x", 4.0, None), t0);
        assert_eq!(kinds(t.push(fail("4", 4.1), t0)), ["requestfailed"]);
    }

    #[test]
    fn finished_and_failed_carry_the_request() {
        let mut t = Tracker::default();
        t.translate(&req("7", "http://a.test/x?q=1", 1.0, None));
        t.translate(&resp("7", "http://a.test/x?q=1", 1.2));
        let ev = t.translate(&fin("7", 1.5)).remove(0);
        match ev {
            NetworkEvent::RequestFinished(f) => {
                assert_eq!(f.url, "http://a.test/x?q=1");
                assert_eq!(f.method, "POST");
                assert_eq!(f.status, Some(200));
                assert!((f.duration_ms.unwrap() - 500.0).abs() < 1e-6);
            }
            other => panic!("{other:?}"),
        }
        t.translate(&req("8", "http://a.test/api", 2.0, None));
        match t.translate(&fail("8", 2.1)).remove(0) {
            NetworkEvent::RequestFailed(f) => {
                assert_eq!(f.url, "http://a.test/api");
                assert_eq!(f.error, "net::ERR_FAILED");
            }
            other => panic!("{other:?}"),
        }
        assert!(t.open.is_empty());
    }

    #[test]
    fn a_redirect_is_response_finished_then_a_new_request() {
        let mut t = Tracker::default();
        t.translate(&req("9", "http://a.test/old", 1.0, None));
        let evs = t.translate(&req(
            "9",
            "http://a.test/new",
            1.1,
            Some(response_json("http://a.test/old", 302)),
        ));
        let kinds: Vec<&str> = evs.iter().map(|e| e.kind()).collect();
        assert_eq!(kinds, ["response", "requestfinished", "request"]);
        match &evs[2] {
            NetworkEvent::Request(r) => {
                assert_eq!(r.redirected_from.as_deref(), Some("http://a.test/old"));
                assert!(r.is_navigation);
                assert_eq!(r.post_data.as_deref(), Some(&b"ssn=123-45-6789"[..]));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn printed_events_are_masked() {
        let mut t = Tracker::default();
        let ev = t
            .translate(&req(
                "3",
                "http://a.test/p?ssn=123-45-6789&page=2",
                1.0,
                None,
            ))
            .remove(0);
        let shown = format!("{ev} {ev:?}");
        assert!(!shown.contains("123-45-6789"), "{shown}");
        assert!(!shown.contains("abc.def"), "{shown}");
        assert!(shown.contains("page=2"), "{shown}");
        // the event itself keeps the real values for the test to check
        match ev {
            NetworkEvent::Request(r) => {
                assert!(r.url.contains("123-45-6789"));
                assert_eq!(r.headers["authorization"], "Bearer abc.def");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_open_request_table_is_bounded() {
        let mut t = Tracker::default();
        for i in 0..(MAX_OPEN + 10) {
            t.translate(&req(&i.to_string(), "u", i as f64, None));
        }
        assert_eq!(t.open.len(), MAX_OPEN);
        assert!(!t.open.contains_key("0"));
    }
}
