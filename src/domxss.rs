//! DOM XSS: where input from the URL and the page's fields ends up. **This acts on the app**:
//! it opens the app's pages with a marker in their parameters and types it into their fields
//! (without submitting, unless `press_enter`), so it is off unless the caller passes
//! `allow_active: true` (pneumatic-mcp needs `--allow-active-checks`). Test environments only.
//!
//! Before any page script runs, every new document gets hooks on the dangerous sinks:
//! `innerHTML` / `outerHTML` / `insertAdjacentHTML`, `document.write`, `iframe.srcdoc`,
//! `createContextualFragment`, `DOMParser`, `eval`, `Function`, `setTimeout` and
//! `setInterval` with a string, `<script>` `src` and `text`, `on*` attributes and
//! `javascript:` URLs set with `setAttribute`, and navigations (the Navigation API sees
//! `location` assignments). Then a unique marker, wrapped as `<pneumatic-x-MARKER>` so that HTML
//! parsing shows, is sent through each query parameter, the URL fragment, an extra parameter,
//! and each visible text field. A hook that sees the marker records the sink and the calling
//! line; a `<pneumatic-x-MARKER>` element in the DOM afterwards means the input was parsed as HTML.
//!
//! Wrapping `eval` turns direct `eval` calls into indirect ones (global scope); the rare app
//! that relies on direct `eval` may misbehave during this check. Reports show the sink, the
//! source and a short masked snippet around the marker, never whole values.

use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::access;
use crate::driver::Driver;
use crate::security::{Finding, SecurityReport, Severity, mask_finding};
use crate::tab::Tab;

pub const NOTE: &str = "Active check on a test environment: a marker was sent through URL \
parameters, the fragment and text fields (not submitted) while hooks watched the DOM and script \
sinks. Supports a pen test, does not replace one.";

fn yes() -> bool {
    true
}
fn d_pages() -> usize {
    5
}
fn d_probes() -> usize {
    60
}
fn d_settle() -> u64 {
    1000
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct XssSpec {
    /// Pages to try besides the ones the test opened.
    #[serde(default)]
    pub pages: Vec<String>,
    /// URLs never opened: by default anything that looks like logout, delete, reset...
    #[serde(default = "access::default_skip")]
    pub skip: Vec<String>,
    /// Send the marker through query parameters (and one extra parameter). Default true.
    #[serde(default = "yes")]
    pub params: bool,
    /// Send it through the URL fragment. Default true.
    #[serde(default = "yes")]
    pub hash: bool,
    /// Type it into visible text fields. Default true.
    #[serde(default = "yes")]
    pub inputs: bool,
    /// Press Enter in each field after typing (submits search forms). Default false.
    #[serde(default)]
    pub press_enter: bool,
    /// At most this many pages. Default 5.
    #[serde(default = "d_pages")]
    pub max_pages: usize,
    /// At most this many page loads and fields in all. Default 60.
    #[serde(default = "d_probes")]
    pub max_probes: usize,
    /// Time to let the page react, in milliseconds. Default 1000.
    #[serde(default = "d_settle")]
    pub settle_ms: u64,
}

impl Default for XssSpec {
    fn default() -> Self {
        serde_json::from_str("{}").expect("defaults")
    }
}

impl XssSpec {
    pub fn from_file(path: &std::path::Path) -> Result<Self> {
        let s =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        serde_json::from_str(&s).with_context(|| format!("parsing {}", path.display()))
    }
}

#[derive(Debug, Clone)]
pub struct XssCheck {
    pub allow_active: bool,
    pub spec: XssSpec,
}

/// A fresh marker: `pneumatic` and 8 letters or digits.
pub fn marker() -> String {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut x = (n as u64) ^ ((n >> 64) as u64) ^ 0x9e37_79b9_7f4a_7c15;
    let abc = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let mut s = String::from("pneumatic");
    for _ in 0..8 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        s.push(abc[(x % abc.len() as u64) as usize] as char);
    }
    s
}

/// What is sent: the marker, quotes and a tag, so escaping and HTML parsing both show.
pub fn payload(m: &str) -> String {
    format!("{m}\"'><pneumatic-x-{m}></pneumatic-x-{m}>")
}

const HOOK_JS: &str = r#"(() => {
  const M = '__PNEUMATIC_MARKER__';
  if (window.__pneumaticXss) return;
  const hits = [];
  Object.defineProperty(window, '__pneumaticXss', { value: { hits }, enumerable: false });
  const where = () => {
    const lines = (new Error().stack || '').split('\n').map(l => l.trim()).filter(l => l.startsWith('at '));
    return lines.slice(2, 4).join(' | ').slice(0, 300);
  };
  const seen = (sink, v, cond) => {
    try {
      const s = typeof v === 'string' ? v : (v == null ? '' : String(v));
      const i = s.indexOf(M);
      if (i < 0 || (cond && !cond(s)) || hits.length >= 100) return;
      hits.push({ sink, snippet: s.slice(Math.max(0, i - 40), i + M.length + 40), raw: s.includes('<pneumatic-x-' + M), stack: where(), url: location.href });
    } catch (e) {}
  };
  const setter = (proto, prop, sink) => {
    const d = proto && Object.getOwnPropertyDescriptor(proto, prop);
    if (!d || !d.set) return;
    Object.defineProperty(proto, prop, Object.assign({}, d, { set(v) { seen(sink, v); return d.set.call(this, v); } }));
  };
  const method = (obj, prop, sink, which) => {
    const f = obj && obj[prop];
    if (typeof f !== 'function') return;
    obj[prop] = function (...a) { (which ? which(a) : a).forEach(x => seen(sink, x)); return f.apply(this, a); };
  };
  setter(Element.prototype, 'innerHTML', 'innerHTML');
  setter(Element.prototype, 'outerHTML', 'outerHTML');
  setter(window.ShadowRoot && ShadowRoot.prototype, 'innerHTML', 'innerHTML');
  setter(HTMLIFrameElement.prototype, 'srcdoc', 'iframe.srcdoc');
  setter(HTMLScriptElement.prototype, 'src', 'script.src');
  setter(HTMLScriptElement.prototype, 'text', 'script.text');
  method(Element.prototype, 'insertAdjacentHTML', 'insertAdjacentHTML', a => [a[1]]);
  method(Document.prototype, 'write', 'document.write');
  method(Document.prototype, 'writeln', 'document.write');
  method(Range.prototype, 'createContextualFragment', 'createContextualFragment');
  method(DOMParser.prototype, 'parseFromString', 'DOMParser', a => [a[0]]);
  const setAttr = Element.prototype.setAttribute;
  Element.prototype.setAttribute = function (n, v) {
    const name = String(n).toLowerCase();
    if (name.startsWith('on')) seen('on' + name.slice(2) + ' attribute', v);
    else if (['href', 'src', 'action', 'formaction', 'xlink:href'].includes(name)) seen(name + ' (javascript:)', v, s => /^\s*javascript:/i.test(s));
    else if (name === 'srcdoc') seen('iframe.srcdoc', v);
    return setAttr.call(this, n, v);
  };
  const ev = window.eval;
  window.eval = function (x) { seen('eval', x); return ev(x); };
  const F = window.Function;
  window.Function = new Proxy(F, {
    construct(t, a) { a.forEach(x => seen('Function', x)); return Reflect.construct(t, a); },
    apply(t, th, a) { a.forEach(x => seen('Function', x)); return Reflect.apply(t, th, a); },
  });
  for (const n of ['setTimeout', 'setInterval']) {
    const f = window[n];
    window[n] = function (h, ...r) { if (typeof h === 'string') seen(n + '(string)', h); return f.call(this, h, ...r); };
  }
  if (window.navigation && navigation.addEventListener) {
    navigation.addEventListener('navigate', e => {
      const u = (e.destination && e.destination.url) || '';
      seen(/^\s*javascript:/i.test(u) ? 'navigation (javascript:)' : 'navigation', u);
    });
  }
})();"#;

const COLLECT_JS: &str = r#"((m) => ({
  hits: (window.__pneumaticXss && window.__pneumaticXss.hits) || [],
  element: !!document.querySelector('pneumatic-x-' + m),
}))"#;

const TAG_INPUTS_JS: &str = r#"(() => {
  const ok = ['text', 'search', 'url', 'email', 'tel', ''];
  const els = [...document.querySelectorAll('input, textarea')]
    .filter(e => e.tagName === 'TEXTAREA' || ok.includes((e.getAttribute('type') || '').toLowerCase()))
    .filter(e => !e.disabled && !e.readOnly && e.getClientRects().length > 0)
    .slice(0, 20);
  return els.map((e, i) => {
    e.setAttribute('data-pneumatic-xss', String(i));
    return e.name || e.id || e.getAttribute('aria-label') || e.placeholder || (e.tagName.toLowerCase() + ' ' + (i + 1));
  });
})()"#;

/// A sink that saw the marker.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Hit {
    pub sink: String,
    /// around the marker, masked before it is reported
    pub snippet: String,
    /// the `<pneumatic-x-...>` tag arrived unescaped
    pub raw: bool,
    /// the calling lines
    pub stack: String,
    pub url: String,
}

/// Where the marker went in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "name", rename_all = "lowercase")]
pub enum Source {
    Param(String),
    Hash,
    Field(String),
}

impl Source {
    pub fn label(&self) -> String {
        match self {
            Source::Param(p) => format!("query parameter `{p}`"),
            Source::Hash => "URL fragment".into(),
            Source::Field(f) => format!("field `{f}`"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Probe {
    /// the page, masked
    pub page: String,
    pub source: Source,
    pub hits: Vec<Hit>,
    /// a `<pneumatic-x-...>` element was in the DOM afterwards
    pub element: bool,
    pub error: Option<String>,
}

/// How a sink is rated.
pub fn sink_class(sink: &str) -> &'static str {
    let s = sink.to_ascii_lowercase();
    if s.contains("javascript:")
        || s == "eval"
        || s == "function"
        || s.ends_with("(string)")
        || s.starts_with("script.")
        || s.ends_with(" attribute")
    {
        "code"
    } else if s == "navigation" {
        "navigation"
    } else {
        "html"
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct XssReport {
    pub probes: Vec<Probe>,
    pub notes: Vec<String>,
    pub report: SecurityReport,
}

impl XssReport {
    pub fn to_markdown(&self) -> String {
        let mut out =
            String::from("| Page | Source | Sinks reached | HTML injected |\n|---|---|---|---|\n");
        for p in &self.probes {
            let mut sinks: Vec<String> = p
                .hits
                .iter()
                .map(|h| format!("{}{}", h.sink, if h.raw { " (raw)" } else { "" }))
                .collect();
            sinks.dedup();
            out.push_str(&format!(
                "| {} | {} | {} | {} |\n",
                p.page.replace('|', "\\|"),
                p.source.label(),
                if sinks.is_empty() {
                    p.error
                        .clone()
                        .map(|e| format!("- ({e})"))
                        .unwrap_or_else(|| "-".into())
                } else {
                    sinks.join(", ").replace('|', "\\|")
                },
                if p.element { "YES" } else { "no" }
            ));
        }
        for n in &self.notes {
            out.push_str(&format!("\n- {n}"));
        }
        out.push_str("\n\n");
        out.push_str(&self.report.to_markdown());
        out
    }
}

pub fn analyze(probes: Vec<Probe>, marker: &str, notes: Vec<String>, page_url: &str) -> XssReport {
    let sc = crate::sensitive::Scanner::default_ref();
    let mut findings: Vec<Finding> = Vec::new();
    let mut push = |f: Finding| {
        if !findings
            .iter()
            .any(|x| x.id == f.id && x.url == f.url && x.title == f.title)
        {
            findings.push(f);
        }
    };
    let short = |s: &str| sc.mask_text(&s.replace(marker, "MARKER"));
    for p in &probes {
        let src = p.source.label();
        let first_stack = p
            .hits
            .iter()
            .map(|h| h.stack.clone())
            .find(|s| !s.is_empty())
            .unwrap_or_default();
        if p.element {
            let sinks: Vec<&str> = p
                .hits
                .iter()
                .filter(|h| sink_class(&h.sink) == "html")
                .map(|h| h.sink.as_str())
                .collect();
            push(Finding {
                id: "xss-html-injection".into(),
                severity: Severity::High,
                title: format!("Input from the {src} is parsed as HTML"),
                detail: "A tag sent through this input became an element in the page, so a script-carrying tag would too (cross-site scripting, OWASP A03). Encode output (textContent, Razor's default encoding), never build HTML from input; MarkupString and innerHTML need sanitized input.".into(),
                evidence: if sinks.is_empty() {
                    "element found in the DOM (server-side reflection or a sink not hooked)".into()
                } else {
                    format!("through {}; {}", sinks.join(", "), first_stack)
                },
                url: p.page.clone(),
            });
        }
        for h in &p.hits {
            match sink_class(&h.sink) {
                "code" => push(Finding {
                    id: "dom-xss-code-sink".into(),
                    severity: Severity::High,
                    title: format!("Input from the {src} reaches {}", h.sink),
                    detail: "The input is run as code (or set as a script address or javascript: URL). Never pass input to eval, Function, string timers, script elements or event-handler attributes.".into(),
                    evidence: format!("{} at {}", short(&h.snippet), h.stack),
                    url: p.page.clone(),
                }),
                "html" if h.raw && !p.element => push(Finding {
                    id: "dom-xss-html-sink".into(),
                    severity: Severity::Medium,
                    title: format!("Input from the {src} reaches {} unescaped", h.sink),
                    detail: "Unescaped input reached an HTML sink. No element showed up in the page this time (a detached node or a later sanitizer), but the code path builds HTML from input; use textContent or a sanitizer such as DOMPurify.".into(),
                    evidence: format!("{} at {}", short(&h.snippet), h.stack),
                    url: p.page.clone(),
                }),
                "navigation" => push(Finding {
                    id: "dom-navigation-sink".into(),
                    severity: Severity::Low,
                    title: format!("The page navigates to an address built from the {src}"),
                    detail: "Script sends the browser to an address that contains the input. If the whole address can be set, this is an open redirect (or script, with a javascript: URL); allow only local paths.".into(),
                    evidence: format!("{} at {}", short(&h.snippet), h.stack),
                    url: p.page.clone(),
                }),
                _ => {}
            }
        }
    }
    for f in &mut findings {
        mask_finding(f);
    }
    findings.sort_by_key(|f| std::cmp::Reverse(f.severity));
    let probes = probes
        .into_iter()
        .map(|mut p| {
            for h in &mut p.hits {
                h.snippet = short(&h.snippet);
                h.stack = short(&h.stack);
                h.url = crate::trace::mask_url(sc, &h.url.replace(marker, "MARKER"));
            }
            p
        })
        .collect();
    XssReport {
        probes,
        notes,
        report: SecurityReport {
            url: crate::trace::mask_url(sc, page_url),
            findings,
            note: NOTE.into(),
        },
    }
}

/// The URLs to send the marker through, one per source.
pub fn url_sources(page: &str, m: &str, spec: &XssSpec) -> Vec<(Source, String)> {
    let Ok(u) = url::Url::parse(page) else {
        return Vec::new();
    };
    let p = payload(m);
    let mut out = Vec::new();
    if spec.params {
        let pairs: Vec<(String, String)> = u
            .query_pairs()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        for (i, (k, _)) in pairs.iter().enumerate() {
            let mut v = u.clone();
            v.query_pairs_mut().clear().extend_pairs(
                pairs
                    .iter()
                    .enumerate()
                    .map(|(j, (a, b))| (a.as_str(), if i == j { p.as_str() } else { b.as_str() })),
            );
            v.set_fragment(None);
            out.push((Source::Param(k.clone()), v.to_string()));
        }
        // code that reads the whole query string
        let mut v = u.clone();
        v.query_pairs_mut().append_pair("pneumatic", &p);
        v.set_fragment(None);
        out.push((Source::Param("pneumatic (added)".into()), v.to_string()));
    }
    if spec.hash {
        let mut v = u.clone();
        v.set_fragment(Some(&p));
        out.push((Source::Hash, v.to_string()));
    }
    out
}

#[derive(Debug, Clone, Default, Deserialize)]
struct Collected {
    #[serde(default)]
    hits: Vec<Hit>,
    #[serde(default)]
    element: bool,
}

async fn collect(t: &Tab, m: &str) -> Collected {
    t.eval(&format!(
        "{COLLECT_JS}({})",
        serde_json::to_string(m).unwrap_or_default()
    ))
    .await
    .ok()
    .and_then(|v| serde_json::from_value(v).ok())
    .unwrap_or_default()
}

fn err_line(e: &anyhow::Error) -> String {
    format!("{e:#}")
        .lines()
        .next()
        .unwrap_or("")
        .chars()
        .take(120)
        .collect()
}

/// Send the marker through the pages `tab` opened, as the signed-in user in a fresh context.
pub async fn check(driver: &Driver, tab: &Tab, o: &XssCheck) -> Result<XssReport> {
    access::gate(o.allow_active)?;
    let page_url = tab.url().await?;
    let base = access::origin_of(&page_url)?;
    let skip = access::patterns(&o.spec.skip)?;
    let framework = Regex::new(access::FRAMEWORK).expect("framework regex");
    let mut pages: Vec<String> = Vec::new();
    let obs = tab.observations();
    let docs = obs
        .responses
        .iter()
        .filter(|r| r.resource_type == "Document" && (200..300).contains(&r.status))
        .map(|r| r.url.clone())
        .chain(std::iter::once(page_url.clone()))
        .chain(o.spec.pages.iter().cloned());
    for d in docs {
        let Ok(u) = base.join(&d) else { continue };
        let s = u.to_string();
        if !access::same_origin(&u, &base)
            || framework.is_match(u.path())
            || skip.iter().any(|p| p.matches(&s))
            || s.ends_with('…')
            || pages
                .iter()
                .any(|p| access::path_of(p) == access::path_of(&s))
        {
            continue;
        }
        pages.push(s);
    }
    let mut notes = Vec::new();
    if pages.len() > o.spec.max_pages {
        notes.push(format!(
            "{} page(s) left out: over max_pages",
            pages.len() - o.spec.max_pages
        ));
        pages.truncate(o.spec.max_pages);
    }
    if pages.is_empty() {
        bail!("nothing to check: the tab has not opened a page of the app yet");
    }
    let m = marker();
    let hook = HOOK_JS.replace("__PNEUMATIC_MARKER__", &m);
    let me = tab.storage_state().await?;
    let settle = Duration::from_millis(o.spec.settle_ms.min(30_000));
    let sc = crate::sensitive::Scanner::default_ref();
    let (ctx, t) = access::fresh_tab(driver, Some(&me), &[]).await?;
    let res = async {
        t.page().evaluate_on_new_document(hook.as_str()).await?;
        let mut probes = Vec::new();
        let mut budget = o.spec.max_probes;
        'pages: for page in &pages {
            let shown = crate::trace::mask_url(sc, page);
            for (source, url) in url_sources(page, &m, &o.spec) {
                if budget == 0 {
                    notes.push("stopped at max_probes".into());
                    break 'pages;
                }
                budget -= 1;
                let _ = t.goto("about:blank").await;
                let error = t.goto(&url).await.err().map(|e| err_line(&e));
                tokio::time::sleep(settle).await;
                let c = collect(&t, &m).await;
                probes.push(Probe {
                    page: shown.clone(),
                    source,
                    hits: c.hits,
                    element: c.element,
                    error,
                });
            }
            if !o.spec.inputs {
                continue;
            }
            let _ = t.goto("about:blank").await;
            t.goto(page).await?;
            tokio::time::sleep(settle).await;
            let names: Vec<String> = t
                .eval(TAG_INPUTS_JS)
                .await
                .ok()
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default();
            for (i, name) in names.iter().enumerate() {
                if budget == 0 {
                    notes.push("stopped at max_probes".into());
                    break 'pages;
                }
                budget -= 1;
                if i > 0 {
                    // a clean page for each field, so one field's marker can't be blamed on another
                    let _ = t.goto("about:blank").await;
                    t.goto(page).await?;
                    tokio::time::sleep(settle).await;
                    let _ = t.eval(TAG_INPUTS_JS).await;
                }
                let sel = format!("[data-pneumatic-xss=\"{i}\"]");
                let mut error = t.fill(&sel, &payload(&m)).await.err().map(|e| err_line(&e));
                if error.is_none() && o.spec.press_enter {
                    error = t.press_on(&sel, "Enter").await.err().map(|e| err_line(&e));
                }
                tokio::time::sleep(settle).await;
                let c = collect(&t, &m).await;
                probes.push(Probe {
                    page: shown.clone(),
                    source: Source::Field(name.clone()),
                    hits: c.hits,
                    element: c.element,
                    error,
                });
            }
        }
        anyhow::Ok(probes)
    }
    .await;
    let _ = t.close().await;
    let _ = driver.close_context(ctx).await;
    let probes = res?;
    Ok(analyze(probes, &m, notes, &page_url))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markers_and_payloads() {
        let m = marker();
        assert!(
            m.starts_with("pneumatic")
                && m.len() == 17
                && m.chars().all(|c| c.is_ascii_alphanumeric())
        );
        assert!(payload(&m).contains(&format!("<pneumatic-x-{m}>")));
        assert!(HOOK_JS.contains("__PNEUMATIC_MARKER__"));
    }

    #[test]
    fn sources_cover_params_hash_and_an_extra_param() {
        let s = url_sources(
            "https://a.test/search?q=x&page=2#top",
            "pneumaticabc12345",
            &XssSpec::default(),
        );
        let kinds: Vec<String> = s.iter().map(|(k, _)| k.label()).collect();
        assert_eq!(
            kinds,
            vec![
                "query parameter `q`",
                "query parameter `page`",
                "query parameter `pneumatic (added)`",
                "URL fragment"
            ]
        );
        assert!(
            s[0].1.contains("q=pneumaticabc12345")
                && s[0].1.contains("page=2")
                && !s[0].1.contains("#top")
        );
        assert!(s[3].1.contains("#pneumaticabc12345"));
        let none = XssSpec {
            params: false,
            hash: false,
            ..Default::default()
        };
        assert!(url_sources("https://a.test/", "m", &none).is_empty());
    }

    #[test]
    fn sinks_are_rated() {
        assert_eq!(sink_class("eval"), "code");
        assert_eq!(sink_class("setTimeout(string)"), "code");
        assert_eq!(sink_class("href (javascript:)"), "code");
        assert_eq!(sink_class("onerror attribute"), "code");
        assert_eq!(sink_class("innerHTML"), "html");
        assert_eq!(sink_class("navigation"), "navigation");
    }

    #[test]
    fn findings_from_probes() {
        let m = "pneumaticabc12345";
        let hit = |sink: &str, raw: bool| Hit {
            sink: sink.into(),
            snippet: format!("Hello {m}\"'><pneumatic-x-{m}> SSN 123-45-6789"),
            raw,
            stack: "at render (https://a.test/app.js:10:5)".into(),
            url: "https://a.test/search".into(),
        };
        let probes = vec![
            Probe {
                page: "https://a.test/search".into(),
                source: Source::Param("q".into()),
                hits: vec![hit("innerHTML", true)],
                element: true,
                error: None,
            },
            Probe {
                page: "https://a.test/search".into(),
                source: Source::Hash,
                hits: vec![hit("eval", false)],
                element: false,
                error: None,
            },
            Probe {
                page: "https://a.test/search".into(),
                source: Source::Field("name".into()),
                hits: vec![hit("innerHTML", false)],
                element: false,
                error: None,
            },
            Probe {
                page: "https://a.test/other".into(),
                source: Source::Field("x".into()),
                hits: vec![hit("insertAdjacentHTML", true)],
                element: false,
                error: None,
            },
        ];
        let r = analyze(probes, m, vec![], "https://a.test/search");
        let ids: Vec<_> = r.report.findings.iter().map(|f| f.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "xss-html-injection",
                "dom-xss-code-sink",
                "dom-xss-html-sink"
            ]
        );
        let all = serde_json::to_string(&r).unwrap();
        assert!(!all.contains("123-45-6789"), "snippets are masked");
        assert!(!all.contains(m), "the marker is replaced in reports");
        assert!(r.to_markdown().contains("innerHTML (raw)"));
    }
}
