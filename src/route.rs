//! Network mocking, like Playwright's `page.route`: answer matching requests with canned
//! responses, abort them, or let them through with changes. Uses the DevTools `Fetch` domain,
//! the same interception the resource blocking in [`crate::driver::BlockOptions`] uses, so the
//! two share one listener per tab.
//!
//! ```no_run
//! # async fn demo(tab: &pneumatic::Tab) -> anyhow::Result<()> {
//! use pneumatic::route::{Route, RouteAction};
//! tab.route(Route::new("**/api/records*")?.fulfill_json(200, &serde_json::json!([]))).await?;
//! tab.route(Route::new("**/*.{png,jpg}")?.abort()).await?;
//! # Ok(()) }
//! ```
//!
//! Patterns are globs (`*` stops at `/`, `**` crosses it), `re:<regex>`, or an exact URL. The
//! newest matching route wins, as in Playwright. Matching and action choice are plain functions,
//! unit tested here; the browser side is exercised by the integration tests when a browser is
//! available.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use anyhow::{Result, anyhow};
use base64::Engine;
use chromiumoxide::Page;
use chromiumoxide::cdp::browser_protocol::fetch::{
    ContinueRequestParams, EnableParams as FetchEnableParams, EventRequestPaused,
    FailRequestParams, FulfillRequestParams, HeaderEntry, RequestPattern,
};
use chromiumoxide::cdp::browser_protocol::network::{
    ErrorReason, GetRequestPostDataParams, ResourceType,
};
use futures::StreamExt;
use regex::Regex;
use tokio::task::JoinHandle;

/// Which URLs a route applies to.
#[derive(Debug, Clone)]
pub enum UrlPattern {
    Glob(globset::GlobMatcher, String),
    Regex(Regex),
    Exact(String),
}

impl UrlPattern {
    /// `re:...` is a regex, a string with `*`, `?`, `[` or `{` is a glob, anything else must
    /// match the whole URL.
    pub fn parse(p: &str) -> Result<Self> {
        if let Some(r) = p.strip_prefix("re:") {
            return Ok(UrlPattern::Regex(Regex::new(r)?));
        }
        if p.contains(['*', '?', '[', '{']) {
            let g = globset::GlobBuilder::new(p)
                .literal_separator(true)
                .backslash_escape(true)
                .build()
                .map_err(|e| anyhow!("bad URL glob `{p}`: {e}"))?;
            return Ok(UrlPattern::Glob(g.compile_matcher(), p.to_string()));
        }
        Ok(UrlPattern::Exact(p.to_string()))
    }

    pub fn matches(&self, url: &str) -> bool {
        match self {
            UrlPattern::Glob(g, _) => {
                // Playwright ignores the query for globs without `?` and the hash always
                let no_hash = url.split('#').next().unwrap_or(url);
                g.is_match(no_hash) || g.is_match(no_hash.split('?').next().unwrap_or(no_hash))
            }
            UrlPattern::Regex(r) => r.is_match(url),
            UrlPattern::Exact(e) => url.split('#').next() == Some(e.as_str()),
        }
    }

    pub fn source(&self) -> String {
        match self {
            UrlPattern::Glob(_, s) | UrlPattern::Exact(s) => s.clone(),
            UrlPattern::Regex(r) => format!("re:{}", r.as_str()),
        }
    }
}

/// The request a route sees.
#[derive(Debug, Clone, Default)]
pub struct RequestInfo {
    pub url: String,
    pub method: String,
    pub resource_type: String,
    pub headers: BTreeMap<String, String>,
    pub post_data: Option<Vec<u8>>,
}

/// A canned response.
#[derive(Debug, Clone)]
pub struct Fulfill {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// Changes to a request that is allowed through.
#[derive(Debug, Clone, Default)]
pub struct Overrides {
    pub url: Option<String>,
    pub method: Option<String>,
    /// replace these headers (others stay)
    pub headers: Vec<(String, String)>,
    pub post_data: Option<Vec<u8>>,
}

pub type Handler = Arc<dyn Fn(&RequestInfo) -> RouteAction + Send + Sync>;

#[derive(Clone)]
pub enum RouteAction {
    Fulfill(Fulfill),
    /// Fail the request with a network error (`failed`, `aborted`, `timedout`,
    /// `accessdenied`, `connectionrefused`, `internetdisconnected`, `blockedbyclient`...).
    Abort(String),
    Continue(Overrides),
    /// Decide per request.
    Handler(Handler),
    /// Skip this route and let an older matching route (or the network) decide.
    Fallback,
}

impl std::fmt::Debug for RouteAction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RouteAction::Fulfill(x) => write!(f, "Fulfill({})", x.status),
            RouteAction::Abort(r) => write!(f, "Abort({r})"),
            RouteAction::Continue(_) => write!(f, "Continue"),
            RouteAction::Handler(_) => write!(f, "Handler"),
            RouteAction::Fallback => write!(f, "Fallback"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Route {
    pub pattern: UrlPattern,
    /// only this method (`GET`, `POST`...), any when `None`
    pub method: Option<String>,
    pub action: RouteAction,
    /// stop after this many uses (Playwright's `times`)
    pub times: Option<usize>,
}

impl Route {
    pub fn new(pattern: &str) -> Result<Self> {
        Ok(Self {
            pattern: UrlPattern::parse(pattern)?,
            method: None,
            action: RouteAction::Continue(Overrides::default()),
            times: None,
        })
    }
    pub fn method(mut self, m: &str) -> Self {
        self.method = Some(m.to_ascii_uppercase());
        self
    }
    pub fn times(mut self, n: usize) -> Self {
        self.times = Some(n);
        self
    }
    pub fn fulfill(mut self, status: u16, content_type: &str, body: impl Into<Vec<u8>>) -> Self {
        self.action = RouteAction::Fulfill(Fulfill {
            status,
            headers: vec![("content-type".into(), content_type.into())],
            body: body.into(),
        });
        self
    }
    pub fn fulfill_json(self, status: u16, value: &serde_json::Value) -> Self {
        let body = serde_json::to_vec(value).unwrap_or_default();
        self.fulfill(status, "application/json", body)
    }
    pub fn fulfill_with(mut self, f: Fulfill) -> Self {
        self.action = RouteAction::Fulfill(f);
        self
    }
    pub fn abort(mut self) -> Self {
        self.action = RouteAction::Abort("failed".into());
        self
    }
    pub fn abort_with(mut self, reason: &str) -> Self {
        self.action = RouteAction::Abort(reason.into());
        self
    }
    pub fn continue_with(mut self, o: Overrides) -> Self {
        self.action = RouteAction::Continue(o);
        self
    }
    pub fn handler(
        mut self,
        f: impl Fn(&RequestInfo) -> RouteAction + Send + Sync + 'static,
    ) -> Self {
        self.action = RouteAction::Handler(Arc::new(f));
        self
    }

    fn applies(&self, req: &RequestInfo) -> bool {
        self.times != Some(0)
            && self
                .method
                .as_ref()
                .is_none_or(|m| m.eq_ignore_ascii_case(&req.method))
            && self.pattern.matches(&req.url)
    }
}

/// One intercepted request and what happened to it, for asserting that a mock was used.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Routed {
    pub url: String,
    pub method: String,
    pub pattern: Option<String>,
    pub outcome: String,
}

/// What to do with a paused request: blocked resource types first, then the newest matching
/// route, else continue unchanged. Counts down `times` on the route used.
pub fn decide(
    routes: &mut [Route],
    blocked_types: &[String],
    req: &RequestInfo,
) -> (RouteAction, Option<String>) {
    if blocked_types
        .iter()
        .any(|t| t.eq_ignore_ascii_case(&req.resource_type))
    {
        return (RouteAction::Abort("blockedbyclient".into()), None);
    }
    for r in routes.iter_mut().rev() {
        if !r.applies(req) {
            continue;
        }
        let action = match &r.action {
            RouteAction::Handler(h) => h(req),
            other => other.clone(),
        };
        if matches!(action, RouteAction::Fallback) {
            continue;
        }
        if let Some(t) = r.times.as_mut() {
            *t -= 1;
        }
        return (action, Some(r.pattern.source()));
    }
    (RouteAction::Continue(Overrides::default()), None)
}

pub fn error_reason(s: &str) -> ErrorReason {
    match s.to_ascii_lowercase().as_str() {
        "aborted" => ErrorReason::Aborted,
        "timedout" => ErrorReason::TimedOut,
        "accessdenied" => ErrorReason::AccessDenied,
        "connectionclosed" => ErrorReason::ConnectionClosed,
        "connectionreset" => ErrorReason::ConnectionReset,
        "connectionrefused" => ErrorReason::ConnectionRefused,
        "connectionaborted" => ErrorReason::ConnectionAborted,
        "connectionfailed" => ErrorReason::ConnectionFailed,
        "namenotresolved" => ErrorReason::NameNotResolved,
        "internetdisconnected" => ErrorReason::InternetDisconnected,
        "addressunreachable" => ErrorReason::AddressUnreachable,
        "blockedbyclient" => ErrorReason::BlockedByClient,
        "blockedbyresponse" => ErrorReason::BlockedByResponse,
        _ => ErrorReason::Failed,
    }
}

fn resource_type_name(t: &ResourceType) -> String {
    serde_json::to_value(t)
        .ok()
        .and_then(|v| v.as_str().map(String::from))
        .unwrap_or_default()
}

/// What the browser should pause, as `(URL patterns, resource types)`: everything (`*`) when
/// the gate is on or a route is a regex, else one DevTools pattern per route and the blocked
/// types. Both empty means interception can be off.
pub fn pause_patterns(
    gate: bool,
    routes: &[UrlPattern],
    blocked_types: &[String],
) -> (Vec<String>, Vec<String>) {
    let mut urls: Vec<String> = Vec::new();
    let mut all = gate;
    for r in routes {
        match devtools_pattern(r) {
            Some(p) => {
                if !urls.contains(&p) {
                    urls.push(p);
                }
            }
            None => all = true,
        }
    }
    if all {
        // `*` pauses every request, so the blocked types are covered too
        return (vec!["*".into()], Vec::new());
    }
    let mut types: Vec<String> = Vec::new();
    for t in blocked_types {
        if !types.contains(t) {
            types.push(t.clone());
        }
    }
    (urls, types)
}

/// A DevTools `Fetch` URL pattern (`*` any run of characters, `?` one, `\` escapes) that
/// matches at least every URL `p` matches, so narrowing never misses a request; the route's
/// own matcher still decides. `None` when there is no such pattern short of `*` (regexes).
pub fn devtools_pattern(p: &UrlPattern) -> Option<String> {
    let escape = |s: &str| {
        let mut o = String::with_capacity(s.len());
        for c in s.chars() {
            if matches!(c, '*' | '?' | '\\') {
                o.push('\\');
            }
            o.push(c);
        }
        o
    };
    match p {
        // the browser leaves the fragment off; a query must match exactly anyway
        UrlPattern::Exact(e) => Some(escape(e.split('#').next().unwrap_or(e))),
        UrlPattern::Regex(_) => None,
        UrlPattern::Glob(_, g) => {
            let mut o = String::new();
            let mut chars = g.chars().peekable();
            while let Some(c) = chars.next() {
                match c {
                    // `*` and `**` both become DevTools' `*`, which also crosses `/`
                    '*' => {
                        while chars.peek() == Some(&'*') {
                            chars.next();
                        }
                        if !o.ends_with('*') || o.ends_with("\\*") {
                            o.push('*');
                        }
                    }
                    '?' => o.push('?'),
                    '\\' => {
                        o.push('\\');
                        if let Some(n) = chars.next() {
                            o.push(n);
                        }
                    }
                    // `[abc]` is one character; `{a,b}` any of several runs: a wildcard each
                    '[' => {
                        for n in chars.by_ref() {
                            if n == ']' {
                                break;
                            }
                        }
                        o.push('?');
                    }
                    '{' => {
                        let mut depth = 1;
                        for n in chars.by_ref() {
                            match n {
                                '{' => depth += 1,
                                '}' => {
                                    depth -= 1;
                                    if depth == 0 {
                                        break;
                                    }
                                }
                                _ => {}
                            }
                        }
                        if !o.ends_with('*') {
                            o.push('*');
                        }
                    }
                    c => o.push(c),
                }
            }
            // globs also match the URL without its query and hash
            if !o.ends_with('*') {
                o.push('*');
            }
            Some(o)
        }
    }
}

const MAX_LOG: usize = 500;

/// Decides, before it is sent, whether a request may go out at all: `Err(reason)` stops it.
/// Used by pneumatic-mcp to keep the browser on allowed origins (see [`crate::guard`]). Runs before
/// routes and blocked types, so a mock can't send a refused request on.
pub type RequestGate = Arc<dyn Fn(&str) -> std::result::Result<(), String> + Send + Sync>;

/// A request the gate stopped before it was sent.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Refused {
    pub url: String,
    pub method: String,
    /// `Document` for a page or frame navigation (including form posts and redirects),
    /// `Fetch`/`XHR` for scripts, `Image`, `Script`...
    pub resource_type: String,
    pub reason: String,
}

/// Schemes that never leave the machine: the gate lets these through (a page's `data:`
/// images, `blob:` downloads). The browser does not send them to the network.
pub fn is_local_scheme(url: &str) -> bool {
    let scheme = url.split(':').next().unwrap_or("").to_ascii_lowercase();
    matches!(scheme.as_str(), "data" | "blob" | "about")
}

/// The gate's verdict for one request (local schemes always pass).
pub fn gate_allows(gate: &RequestGate, url: &str) -> std::result::Result<(), String> {
    if is_local_scheme(url) {
        return Ok(());
    }
    gate(url)
}

/// Per-tab interception state. Owned by [`crate::Tab`].
#[derive(Default)]
pub struct Router {
    routes: Mutex<Vec<Route>>,
    blocked: Mutex<Vec<String>>,
    listener: Mutex<Option<JoinHandle<()>>>,
    log: Mutex<Vec<Routed>>,
    gate: Mutex<Option<RequestGate>>,
    refused: Mutex<Vec<Refused>>,
    /// the pause patterns last sent with `Fetch.enable` (`None`: interception is off)
    enabled: Mutex<Option<Vec<String>>>,
}

impl Router {
    /// Turn interception on (or update it) for the current routes and blocked types, and off
    /// when nothing needs it. Every paused request costs a round trip to this process, so the
    /// browser is asked to pause only what a route, a blocked type or the gate can act on.
    pub(crate) async fn sync(self: &Arc<Self>, page: &Page) -> Result<()> {
        let gate = self.gate.lock().unwrap().is_some();
        let sources: Vec<UrlPattern> = self
            .routes
            .lock()
            .unwrap()
            .iter()
            .map(|r| r.pattern.clone())
            .collect();
        let blocked = self.blocked.lock().unwrap().clone();
        let (urls, types) = pause_patterns(gate, &sources, &blocked);
        let key: Vec<String> = urls
            .iter()
            .map(|u| format!("url:{u}"))
            .chain(types.iter().map(|t| format!("type:{t}")))
            .collect();
        {
            let mut last = self.enabled.lock().unwrap();
            if *last == Some(key.clone()) || (key.is_empty() && last.is_none()) {
                // already so: no round trip (unroute on a tab that never routed, or the same
                // pattern again)
                return Ok(());
            }
            *last = (!key.is_empty()).then(|| key.clone());
        }
        if key.is_empty() {
            page.execute(chromiumoxide::cdp::browser_protocol::fetch::DisableParams::default())
                .await?;
            if let Some(h) = self.listener.lock().unwrap().take() {
                h.abort();
            }
            return Ok(());
        }
        let patterns: Vec<RequestPattern> = urls
            .iter()
            .map(|u| RequestPattern::builder().url_pattern(u.clone()).build())
            .chain(
                types
                    .iter()
                    .filter_map(|t| {
                        serde_json::from_value(serde_json::Value::String(t.clone())).ok()
                    })
                    .map(|t: ResourceType| RequestPattern::builder().resource_type(t).build()),
            )
            .collect();
        let need_listener = self.listener.lock().unwrap().is_none();
        if need_listener {
            let mut stream = page.event_listener::<EventRequestPaused>().await?;
            let me = self.clone();
            let page2 = page.clone();
            let h = tokio::spawn(async move {
                while let Some(ev) = stream.next().await {
                    me.handle(&page2, &ev).await;
                }
            });
            *self.listener.lock().unwrap() = Some(h);
        }
        if let Err(e) = page
            .execute(FetchEnableParams::builder().patterns(patterns).build())
            .await
        {
            *self.enabled.lock().unwrap() = None;
            return Err(e.into());
        }
        Ok(())
    }

    /// Whether the browser is pausing any requests for this tab.
    pub fn intercepting(&self) -> bool {
        self.enabled.lock().unwrap().is_some()
    }

    pub(crate) fn set_gate(&self, gate: Option<RequestGate>) {
        *self.gate.lock().unwrap() = gate;
    }

    pub(crate) fn has_gate(&self) -> bool {
        self.gate.lock().unwrap().is_some()
    }

    /// Requests the gate stopped since the last call (oldest first).
    pub(crate) fn take_refused(&self) -> Vec<Refused> {
        std::mem::take(&mut *self.refused.lock().unwrap())
    }

    pub(crate) fn set_blocked(&self, types: Vec<String>) {
        *self.blocked.lock().unwrap() = types;
    }

    pub(crate) fn add(&self, r: Route) {
        self.routes.lock().unwrap().push(r);
    }

    /// Remove routes with this pattern (all routes when `None`). Returns how many.
    pub(crate) fn remove(&self, pattern: Option<&str>) -> usize {
        let mut g = self.routes.lock().unwrap();
        let before = g.len();
        match pattern {
            Some(p) => g.retain(|r| r.pattern.source() != p),
            None => g.clear(),
        }
        before - g.len()
    }

    pub fn routed(&self) -> Vec<Routed> {
        self.log.lock().unwrap().clone()
    }

    async fn handle(&self, page: &Page, ev: &EventRequestPaused) {
        let req = RequestInfo {
            url: ev.request.url.clone(),
            method: ev.request.method.clone(),
            resource_type: resource_type_name(&ev.resource_type),
            headers: ev
                .request
                .headers
                .inner()
                .as_object()
                .map(|o| {
                    o.iter()
                        .map(|(k, v)| (k.to_ascii_lowercase(), v.as_str().unwrap_or("").into()))
                        .collect()
                })
                .unwrap_or_default(),
            post_data: ev.request.post_data_entries.as_ref().map(|es| {
                es.iter()
                    .filter_map(|e| e.bytes.as_ref())
                    .flat_map(|b| {
                        let s: &str = b.as_ref();
                        base64::engine::general_purpose::STANDARD
                            .decode(s)
                            .unwrap_or_default()
                    })
                    .collect()
            }),
        };
        let gate = self.gate.lock().unwrap().clone();
        if let Some(g) = gate
            && let Err(reason) = gate_allows(&g, &req.url)
        {
            let r = page
                .execute(FailRequestParams::new(
                    ev.request_id.clone(),
                    ErrorReason::BlockedByClient,
                ))
                .await;
            if let Err(e) = r {
                tracing::debug!("gate {}: {e}", req.url);
            }
            let mut refused = self.refused.lock().unwrap();
            if refused.len() < MAX_LOG {
                refused.push(Refused {
                    url: req.url,
                    method: req.method,
                    resource_type: req.resource_type,
                    reason,
                });
            }
            return;
        }
        // the browser leaves big bodies (uploads, large JSON) out of the event: ask for it, so
        // a handler reading `post_data` sees it (files in a multipart body come back without
        // their bytes, as DevTools gives them)
        let mut req = req;
        if req.post_data.is_none()
            && ev.request.has_post_data == Some(true)
            && self
                .routes
                .lock()
                .unwrap()
                .iter()
                .any(|r| matches!(r.action, RouteAction::Handler(_)) && r.applies(&req))
            && let Some(nid) = ev.network_id.clone()
        {
            match page.execute(GetRequestPostDataParams::new(nid)).await {
                Ok(r) => req.post_data = Some(r.result.post_data.clone().into_bytes()),
                Err(e) => tracing::debug!("request body of {}: {e}", req.url),
            }
        }
        let (action, pattern) = {
            let blocked = self.blocked.lock().unwrap().clone();
            let mut routes = self.routes.lock().unwrap();
            decide(&mut routes, &blocked, &req)
        };
        let id = ev.request_id.clone();
        let outcome;
        let r = match action {
            RouteAction::Fulfill(f) => {
                outcome = format!("fulfilled {}", f.status);
                let mut p = FulfillRequestParams::new(id, f.status as i64);
                p.response_headers = Some(
                    f.headers
                        .iter()
                        .map(|(k, v)| HeaderEntry {
                            name: k.clone(),
                            value: v.clone(),
                        })
                        .collect(),
                );
                p.body = Some(
                    base64::engine::general_purpose::STANDARD
                        .encode(&f.body)
                        .into(),
                );
                page.execute(p).await.map(|_| ())
            }
            RouteAction::Abort(reason) => {
                outcome = format!("aborted {reason}");
                page.execute(FailRequestParams::new(id, error_reason(&reason)))
                    .await
                    .map(|_| ())
            }
            RouteAction::Continue(o) => {
                outcome = if o.url.is_some()
                    || o.method.is_some()
                    || !o.headers.is_empty()
                    || o.post_data.is_some()
                {
                    "continued with changes".into()
                } else {
                    "continued".into()
                };
                let mut p = ContinueRequestParams::new(id);
                p.url = o.url;
                p.method = o.method;
                if let Some(d) = o.post_data {
                    p.post_data = Some(base64::engine::general_purpose::STANDARD.encode(d).into());
                }
                if !o.headers.is_empty() {
                    let mut h = req.headers.clone();
                    for (k, v) in o.headers {
                        h.insert(k.to_ascii_lowercase(), v);
                    }
                    p.headers = Some(
                        h.into_iter()
                            .map(|(name, value)| HeaderEntry { name, value })
                            .collect(),
                    );
                }
                page.execute(p).await.map(|_| ())
            }
            RouteAction::Handler(_) | RouteAction::Fallback => {
                unreachable!("decide resolves these")
            }
        };
        if let Err(e) = r {
            tracing::debug!("route {}: {e}", req.url);
        }
        // blocked images and fonts are not worth logging
        if pattern.is_some() {
            let mut log = self.log.lock().unwrap();
            if log.len() < MAX_LOG {
                log.push(Routed {
                    url: req.url,
                    method: req.method,
                    pattern,
                    outcome,
                });
            }
        }
    }
}

impl Drop for Router {
    fn drop(&mut self) {
        if let Some(h) = self.listener.lock().unwrap().take() {
            h.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// DevTools' own matching (`base::MatchPattern`): `*` any run, `?` one character,
    /// backslash escapes.
    fn devtools_match(pat: &str, s: &str) -> bool {
        fn go(p: &[char], s: &[char]) -> bool {
            match p.first() {
                None => s.is_empty(),
                Some('*') => (0..=s.len()).any(|i| go(&p[1..], &s[i..])),
                Some('?') => !s.is_empty() && go(&p[1..], &s[1..]),
                Some('\\') if p.len() > 1 => s.first() == Some(&p[1]) && go(&p[2..], &s[1..]),
                Some(c) => s.first() == Some(c) && go(&p[1..], &s[1..]),
            }
        }
        let (p, s): (Vec<char>, Vec<char>) = (pat.chars().collect(), s.chars().collect());
        go(&p, &s)
    }

    #[test]
    fn pause_patterns_never_miss_what_a_route_matches() {
        let urls = [
            "http://h.test/api/records",
            "http://h.test/api/records?page=2",
            "http://h.test/api/records/7",
            "https://cdn.test/img/logo.png",
            "https://cdn.test/img/a/b/c.jpg",
            "http://h.test/app.css",
            "http://h.test/x*y",
            "http://h.test/",
        ];
        for g in [
            "**/api/records*",
            "**/api/records",
            "**/*.{png,jpg}",
            "https://cdn.test/img/*.png",
            "**/app.[cj]ss",
            "http://h.test/x\\*y",
            "http://h.test/api/records?page=2",
            "http://h.test/",
            "**/{api,img}/**",
        ] {
            let p = UrlPattern::parse(g).unwrap();
            let d = devtools_pattern(&p).unwrap();
            for u in urls {
                if p.matches(u) {
                    assert!(
                        devtools_match(&d, u),
                        "{g} matches {u} but pause pattern {d} does not"
                    );
                }
            }
        }
        assert_eq!(
            devtools_pattern(&UrlPattern::parse("**/api/records*").unwrap()).unwrap(),
            "*/api/records*"
        );
        // narrowed: an unrelated request is not paused
        let d = devtools_pattern(&UrlPattern::parse("**/api/records").unwrap()).unwrap();
        assert!(!devtools_match(&d, "http://h.test/app.css"));
        assert!(devtools_pattern(&UrlPattern::parse("re:records").unwrap()).is_none());
    }

    #[test]
    fn pause_only_what_needs_it() {
        let r = |g: &str| UrlPattern::parse(g).unwrap();
        let none: (Vec<String>, Vec<String>) = (vec![], vec![]);
        assert_eq!(pause_patterns(false, &[], &[]), none);
        assert_eq!(
            pause_patterns(false, &[], &["Image".into(), "Image".into()]),
            (vec![], vec!["Image".to_string()])
        );
        assert_eq!(
            pause_patterns(false, &[r("**/api/*"), r("**/api/*")], &["Font".into()]),
            (vec!["*/api/*".to_string()], vec!["Font".to_string()])
        );
        let all = (vec!["*".to_string()], vec![]);
        assert_eq!(pause_patterns(true, &[], &["Font".into()]), all);
        assert_eq!(pause_patterns(false, &[r("re:api")], &[]), all);
    }

    fn req(url: &str) -> RequestInfo {
        RequestInfo {
            url: url.into(),
            method: "GET".into(),
            resource_type: "XHR".into(),
            ..Default::default()
        }
    }

    #[test]
    fn gate_passes_local_schemes_only() {
        let gate: RequestGate = Arc::new(|u: &str| {
            if u.starts_with("http://127.0.0.1") {
                Ok(())
            } else {
                Err(format!("refused {u}"))
            }
        });
        assert!(gate_allows(&gate, "http://127.0.0.1:8099/app").is_ok());
        assert!(gate_allows(&gate, "data:image/png;base64,AA==").is_ok());
        assert!(gate_allows(&gate, "blob:http://127.0.0.1/1234").is_ok());
        assert!(gate_allows(&gate, "https://evil.example.org/x").is_err());
        assert!(gate_allows(&gate, "ws://evil.example.org/x").is_err());
        assert!(gate_allows(&gate, "file:///etc/passwd").is_err());
    }

    #[test]
    fn glob_rules() {
        let p = UrlPattern::parse("**/api/records*").unwrap();
        assert!(p.matches("http://127.0.0.1:8080/api/records?id=4"));
        assert!(p.matches("https://x.test/v1/api/records"));
        assert!(!p.matches("https://x.test/api/other"));
        let one = UrlPattern::parse("https://x.test/*.js").unwrap();
        assert!(one.matches("https://x.test/app.js"));
        assert!(!one.matches("https://x.test/lib/app.js"), "* stops at /");
        let alt = UrlPattern::parse("**/*.{png,jpg}").unwrap();
        assert!(alt.matches("https://x.test/a/b.png"));
        assert!(alt.matches("https://x.test/a/b.jpg#top"));
        assert!(!alt.matches("https://x.test/a/b.gif"));
    }

    #[test]
    fn regex_and_exact() {
        let r = UrlPattern::parse(r"re:/api/record\?id=\d+$").unwrap();
        assert!(r.matches("http://h/api/record?id=42"));
        assert!(!r.matches("http://h/api/record?id=x"));
        let e = UrlPattern::parse("http://h/page").unwrap();
        assert!(e.matches("http://h/page#frag"));
        assert!(!e.matches("http://h/page2"));
        assert!(UrlPattern::parse("re:(").is_err());
    }

    #[test]
    fn newest_route_wins_and_method_filters() {
        let mut routes = vec![
            Route::new("**/api/**").unwrap().abort(),
            Route::new("**/api/records")
                .unwrap()
                .method("post")
                .fulfill(201, "text/plain", "ok"),
        ];
        let (a, p) = decide(&mut routes, &[], &req("http://h/api/records"));
        assert!(
            matches!(a, RouteAction::Abort(_)),
            "GET skips the POST-only route"
        );
        assert_eq!(p.as_deref(), Some("**/api/**"));
        let mut post = req("http://h/api/records");
        post.method = "POST".into();
        let (a, _) = decide(&mut routes, &[], &post);
        assert!(matches!(a, RouteAction::Fulfill(ref f) if f.status == 201));
    }

    #[test]
    fn times_counts_down() {
        let mut routes = vec![Route::new("**/x").unwrap().abort().times(1)];
        let (a, _) = decide(&mut routes, &[], &req("http://h/x"));
        assert!(matches!(a, RouteAction::Abort(_)));
        let (a, p) = decide(&mut routes, &[], &req("http://h/x"));
        assert!(matches!(a, RouteAction::Continue(_)));
        assert!(p.is_none());
    }

    #[test]
    fn handler_and_fallback() {
        let mut routes = vec![
            Route::new("**/*")
                .unwrap()
                .fulfill(200, "text/plain", "older"),
            Route::new("**/*").unwrap().handler(|r| {
                if r.url.ends_with("/skip") {
                    RouteAction::Fallback
                } else {
                    RouteAction::Abort("accessdenied".into())
                }
            }),
        ];
        let (a, _) = decide(&mut routes, &[], &req("http://h/skip"));
        assert!(matches!(a, RouteAction::Fulfill(ref f) if f.body == b"older"));
        let (a, _) = decide(&mut routes, &[], &req("http://h/other"));
        assert!(matches!(a, RouteAction::Abort(ref r) if r == "accessdenied"));
    }

    #[test]
    fn blocked_types_win() {
        let mut routes = vec![
            Route::new("**/*")
                .unwrap()
                .fulfill(200, "image/png", vec![1]),
        ];
        let mut r = req("http://h/a.png");
        r.resource_type = "Image".into();
        let (a, p) = decide(&mut routes, &["Image".into()], &r);
        assert!(matches!(a, RouteAction::Abort(ref x) if x == "blockedbyclient"));
        assert!(p.is_none());
    }

    #[test]
    fn json_fulfill_and_reasons() {
        let r = Route::new("**/a")
            .unwrap()
            .fulfill_json(404, &serde_json::json!({"error": "none"}));
        match r.action {
            RouteAction::Fulfill(f) => {
                assert_eq!(f.status, 404);
                assert_eq!(f.body, br#"{"error":"none"}"#);
                assert_eq!(f.headers[0].1, "application/json");
            }
            _ => panic!(),
        }
        assert_eq!(error_reason("TimedOut"), ErrorReason::TimedOut);
        assert_eq!(error_reason("whatever"), ErrorReason::Failed);
        assert_eq!(resource_type_name(&ResourceType::Xhr), "XHR");
    }
}
