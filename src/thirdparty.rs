//! Third-party scripts: where the page's code comes from, whether it is pinned with
//! Subresource Integrity, and whether it is an old library with known holes. Passive: it reads
//! the DOM, the scripts the tab loaded and the libraries' own version properties.
//!
//! - one `third-party-script` (info) per outside origin that served a script;
//! - `sri-missing` (medium) for `<script src>` from another origin without `integrity`, and
//!   `sri-missing-style` (low) for such stylesheets: if that CDN is compromised, its code runs
//!   with the app's rights;
//! - `vulnerable-library` (medium) and `eol-library` (low) for versions found at run time
//!   (`jQuery.fn.jquery`, `angular.version`...) or in file names and CDN paths
//!   (`jquery-1.12.4.min.js`, `/ajax/libs/lodash.js/4.17.15/`, `lodash@4.17.15`).
//!
//! The advisory table is small, in the spirit of retire.js, and dated: it lists widely used
//! libraries' best-known fixed versions as of late 2026. Use retire.js, `npm audit` or a
//! dependency scanner for the full picture.

use std::collections::BTreeMap;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::observe::Observations;
use crate::security::{Finding, SecurityReport, Severity, mask_finding};
use crate::tab::Tab;

pub const NOTE: &str = "Passive check of where scripts come from (outside origins, Subresource \
Integrity) and of library versions against a small dated advisory table. Use retire.js or a \
dependency scanner for the full picture.";

/// What the page told about its scripts.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ScriptFacts {
    pub url: String,
    pub scripts: Vec<Tag>,
    pub styles: Vec<Tag>,
    /// library name -> version, read from the libraries themselves
    pub libs: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Tag {
    pub src: String,
    pub integrity: String,
}

const FACTS_JS: &str = r#"(() => {
  const v = (f) => { try { const x = f(); return typeof x === 'string' && x ? x : null; } catch (e) { return null; } };
  const libs = {};
  const put = (k, x) => { if (x) libs[k] = x; };
  put('jquery', v(() => window.jQuery.fn.jquery));
  put('jquery-ui', v(() => window.jQuery.ui.version));
  put('bootstrap', v(() => window.bootstrap.Tooltip.VERSION) || v(() => window.jQuery.fn.tooltip.Constructor.VERSION));
  put('angularjs', v(() => window.angular.version.full));
  if (window._ && typeof window._.cloneDeep === 'function') put('lodash', v(() => window._.VERSION));
  else put('underscore', v(() => window._.VERSION));
  put('moment', v(() => window.moment.version));
  put('handlebars', v(() => window.Handlebars.VERSION));
  put('dompurify', v(() => window.DOMPurify.version));
  put('vue', v(() => window.Vue.version));
  put('knockout', v(() => window.ko.version));
  put('react', v(() => window.React.version));
  return {
    url: location.href,
    scripts: [...document.querySelectorAll('script[src]')].map(s => ({ src: s.src, integrity: s.integrity || '' })),
    styles: [...document.querySelectorAll('link[rel~="stylesheet"][href]')].map(l => ({ src: l.href, integrity: l.integrity || '' })),
    libs,
  };
})()"#;

/// A known problem: versions from `from` (inclusive) below `below` are affected.
struct Advisory {
    lib: &'static str,
    from: &'static str,
    below: &'static str,
    eol: bool,
    ids: &'static str,
    what: &'static str,
}

const ADVISORIES: &[Advisory] = &[
    Advisory {
        lib: "jquery",
        from: "0",
        below: "3.5.0",
        eol: false,
        ids: "CVE-2020-11022, CVE-2020-11023",
        what: "XSS when HTML from an untrusted source is passed to .html(), .append() and friends",
    },
    Advisory {
        lib: "jquery-ui",
        from: "0",
        below: "1.13.2",
        eol: false,
        ids: "CVE-2021-41182, CVE-2021-41183, CVE-2021-41184, CVE-2022-31160",
        what: "XSS through widget options",
    },
    Advisory {
        lib: "bootstrap",
        from: "3.0.0",
        below: "3.4.1",
        eol: false,
        ids: "CVE-2019-8331",
        what: "XSS in the tooltip and popover data-template, data-content and data-title options",
    },
    Advisory {
        lib: "bootstrap",
        from: "4.0.0",
        below: "4.3.1",
        eol: false,
        ids: "CVE-2019-8331",
        what: "XSS in the tooltip and popover data-template, data-content and data-title options",
    },
    Advisory {
        lib: "bootstrap",
        from: "0",
        below: "5.0.0",
        eol: true,
        ids: "end of life",
        what: "Bootstrap 3 and 4 no longer get fixes",
    },
    Advisory {
        lib: "angularjs",
        from: "0",
        below: "2.0.0",
        eol: false,
        ids: "CVE-2022-25844, CVE-2023-26116 and others (end of life since 2022)",
        what: "AngularJS 1.x is end of life and has known issues that will not be fixed",
    },
    Advisory {
        lib: "lodash",
        from: "0",
        below: "4.17.21",
        eol: false,
        ids: "CVE-2020-8203, CVE-2021-23337",
        what: "prototype pollution and code injection through _.template",
    },
    Advisory {
        lib: "underscore",
        from: "1.3.2",
        below: "1.12.1",
        eol: false,
        ids: "CVE-2021-23358",
        what: "code injection through _.template",
    },
    Advisory {
        lib: "moment",
        from: "0",
        below: "2.29.4",
        eol: false,
        ids: "CVE-2022-24785, CVE-2022-31129",
        what: "path traversal in locale loading and slow parsing of long inputs (ReDoS)",
    },
    Advisory {
        lib: "handlebars",
        from: "0",
        below: "4.7.7",
        eol: false,
        ids: "CVE-2021-23369, CVE-2021-23383",
        what: "code execution when compiling untrusted templates",
    },
    Advisory {
        lib: "dompurify",
        from: "0",
        below: "2.5.4",
        eol: false,
        ids: "CVE-2024-45801",
        what: "sanitizer bypass (prototype pollution through nesting depth)",
    },
    Advisory {
        lib: "dompurify",
        from: "3.0.0",
        below: "3.2.4",
        eol: false,
        ids: "CVE-2024-45801, CVE-2025-26791",
        what: "sanitizer bypasses",
    },
    Advisory {
        lib: "knockout",
        from: "0",
        below: "3.5.0",
        eol: false,
        ids: "CVE-2019-14862",
        what: "XSS through attribute bindings",
    },
    Advisory {
        lib: "vue",
        from: "2.0.0",
        below: "3.0.0",
        eol: true,
        ids: "end of life since 2023-12-31",
        what: "Vue 2 no longer gets fixes",
    },
];

/// `1.12.4` -> [1, 12, 4]; a suffix after `-` or `+` is ignored.
pub fn parse_version(v: &str) -> Vec<u64> {
    v.trim()
        .trim_start_matches(['v', 'V'])
        .split(['-', '+'])
        .next()
        .unwrap_or("")
        .split('.')
        .map(|p| {
            p.chars()
                .take_while(|c| c.is_ascii_digit())
                .collect::<String>()
                .parse()
                .unwrap_or(0)
        })
        .collect()
}

fn cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let (mut x, mut y) = (parse_version(a), parse_version(b));
    let n = x.len().max(y.len());
    x.resize(n, 0);
    y.resize(n, 0);
    x.cmp(&y)
}

/// The advisories that apply to `lib` at `version`.
fn advisories(lib: &str, version: &str) -> Vec<&'static Advisory> {
    ADVISORIES
        .iter()
        .filter(|a| a.lib == lib && cmp(version, a.from).is_ge() && cmp(version, a.below).is_lt())
        .collect()
}

fn lib_name(s: &str) -> Option<&'static str> {
    Some(match s.to_ascii_lowercase().trim_end_matches(".js") {
        "jquery" => "jquery",
        "jquery-ui" | "jqueryui" | "jquery.ui" => "jquery-ui",
        "bootstrap" | "twitter-bootstrap" => "bootstrap",
        "angular" | "angularjs" | "angular.js" => "angularjs",
        "lodash" | "lodash.js" => "lodash",
        "underscore" | "underscore.js" => "underscore",
        "moment" | "moment.js" => "moment",
        "handlebars" | "handlebars.js" => "handlebars",
        "dompurify" | "purify" => "dompurify",
        "vue" => "vue",
        "knockout" => "knockout",
        _ => return None,
    })
}

/// Library and version from a script URL: file names (`jquery-1.12.4.min.js`,
/// `jquery.ui-1.12.1.js`), cdnjs (`/ajax/libs/lodash.js/4.17.15/`), Google
/// (`/ajax/libs/jquery/3.4.1/`) and jsDelivr or unpkg (`lodash@4.17.15`).
pub fn from_url(url: &str) -> Option<(&'static str, String)> {
    static PATH: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static FILE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let path = PATH.get_or_init(|| {
        Regex::new(r"(?i)/(?:ajax/libs/)?([a-z][a-z.\-]*?)(?:@|/)v?(\d+\.\d+\.\d+)(?:[/@]|$)")
            .expect("re")
    });
    let file = FILE.get_or_init(|| {
        Regex::new(r"(?i)/([a-z][a-z.\-]*?)[.\-]v?(\d+\.\d+\.\d+)(?:\.min|\.slim|\.slim\.min)?\.js(?:\?|#|$)").expect("re")
    });
    let p = url.split(['?', '#']).next().unwrap_or(url);
    for re in [file, path] {
        for c in re.captures_iter(p) {
            if let Some(l) = lib_name(&c[1]) {
                return Some((l, c[2].to_string()));
            }
        }
    }
    None
}

fn origin(u: &str) -> Option<String> {
    let u = url::Url::parse(u).ok()?;
    matches!(u.scheme(), "http" | "https").then(|| u.origin().ascii_serialization())
}

/// Findings from the page's facts and the scripts the tab loaded.
pub fn analyze(facts: &ScriptFacts, obs: &Observations) -> SecurityReport {
    let page_origin = origin(&facts.url).unwrap_or_default();
    let mut findings = Vec::new();
    let mut script_urls: Vec<String> = facts.scripts.iter().map(|s| s.src.clone()).collect();
    for r in &obs.responses {
        if r.resource_type == "Script" && !script_urls.contains(&r.url) {
            script_urls.push(r.url.clone());
        }
    }
    // outside origins
    let mut by_origin: BTreeMap<String, Vec<&String>> = BTreeMap::new();
    for u in &script_urls {
        if let Some(o) = origin(u)
            && o != page_origin
        {
            by_origin.entry(o).or_default().push(u);
        }
    }
    for (o, urls) in &by_origin {
        findings.push(Finding {
            id: "third-party-script".into(),
            severity: Severity::Info,
            title: format!("Scripts load from {o}"),
            detail: "Code from this origin runs with the app's rights. Keep the list short and known; a Content-Security-Policy script-src can enforce it.".into(),
            evidence: format!("{} script(s), for example {}", urls.len(), urls[0]),
            url: facts.url.clone(),
        });
    }
    // Subresource Integrity, grouped by origin
    for (kind, tags, id, sev) in [
        ("script", &facts.scripts, "sri-missing", Severity::Medium),
        (
            "stylesheet",
            &facts.styles,
            "sri-missing-style",
            Severity::Low,
        ),
    ] {
        let mut missing: BTreeMap<String, Vec<&str>> = BTreeMap::new();
        for t in tags.iter() {
            if let Some(o) = origin(&t.src)
                && o != page_origin
                && t.integrity.trim().is_empty()
            {
                missing.entry(o).or_default().push(&t.src);
            }
        }
        for (o, srcs) in missing {
            findings.push(Finding {
                id: id.into(),
                severity: sev,
                title: format!("{} {kind}(s) from {o} without Subresource Integrity", srcs.len()),
                detail: format!("Without an integrity hash the browser runs whatever {o} serves. If that host or CDN is compromised, so is the app. Add integrity=\"sha384-...\" and crossorigin=\"anonymous\", or serve the file from the app's own origin."),
                evidence: srcs.iter().take(3).copied().collect::<Vec<_>>().join(", "),
                url: facts.url.clone(),
            });
        }
    }
    // library versions: run-time values win over file names
    let mut libs: BTreeMap<&'static str, (String, String)> = BTreeMap::new();
    for (k, v) in &facts.libs {
        if let Some(l) = lib_name(k) {
            libs.insert(l, (v.clone(), "reported by the library".into()));
        }
    }
    for u in &script_urls {
        if let Some((l, v)) = from_url(u) {
            libs.entry(l).or_insert((v, u.clone()));
        }
    }
    for (lib, (version, source)) in &libs {
        for a in advisories(lib, version) {
            findings.push(Finding {
                id: if a.eol { "eol-library" } else { "vulnerable-library" }.into(),
                severity: if a.eol { Severity::Low } else { Severity::Medium },
                title: format!("{lib} {version}: {}", a.what),
                detail: if a.eol {
                    format!("{lib} {version} is past its end of life ({}). Plan the move to a supported version.", a.ids)
                } else {
                    format!("Versions below {} are affected ({}). Upgrade to {} or later.", a.below, a.ids, a.below)
                },
                evidence: format!("version {version} ({source})"),
                url: facts.url.clone(),
            });
        }
    }
    for f in &mut findings {
        mask_finding(f);
    }
    findings.sort_by_key(|f| std::cmp::Reverse(f.severity));
    SecurityReport {
        url: crate::trace::mask_url(crate::sensitive::Scanner::default_ref(), &facts.url),
        findings,
        note: NOTE.into(),
    }
}

/// Check the current page and everything the tab loaded.
pub async fn scan(tab: &Tab) -> anyhow::Result<SecurityReport> {
    let facts: ScriptFacts = serde_json::from_value(tab.eval(FACTS_JS).await?)?;
    Ok(analyze(&facts, &tab.observations()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::observe::ResponseInfo;

    #[test]
    fn versions_compare() {
        assert_eq!(parse_version("v1.12.4-beta"), vec![1, 12, 4]);
        assert!(cmp("3.4.1", "3.5.0").is_lt());
        assert!(cmp("3.5", "3.5.0").is_eq());
        assert!(cmp("10.0.0", "9.9.9").is_gt());
        assert_eq!(advisories("jquery", "3.5.0").len(), 0);
        assert_eq!(advisories("jquery", "1.12.4").len(), 1);
        assert_eq!(
            advisories("bootstrap", "4.1.0").len(),
            2,
            "vulnerable and end of life"
        );
        assert_eq!(advisories("bootstrap", "5.3.3").len(), 0);
        assert_eq!(advisories("dompurify", "3.1.0").len(), 1);
        assert_eq!(advisories("underscore", "1.2.0").len(), 0);
    }

    #[test]
    fn versions_from_urls() {
        let f = |u: &str| from_url(u).map(|(l, v)| format!("{l} {v}"));
        assert_eq!(
            f("https://code.jquery.com/jquery-1.12.4.min.js").as_deref(),
            Some("jquery 1.12.4")
        );
        assert_eq!(
            f("https://cdnjs.cloudflare.com/ajax/libs/lodash.js/4.17.15/lodash.min.js").as_deref(),
            Some("lodash 4.17.15")
        );
        assert_eq!(
            f("https://ajax.googleapis.com/ajax/libs/jquery/3.4.1/jquery.min.js").as_deref(),
            Some("jquery 3.4.1")
        );
        assert_eq!(
            f("https://cdn.jsdelivr.net/npm/bootstrap@4.1.3/dist/js/bootstrap.min.js").as_deref(),
            Some("bootstrap 4.1.3")
        );
        assert_eq!(
            f("https://unpkg.com/moment@2.29.1/moment.js").as_deref(),
            Some("moment 2.29.1")
        );
        assert_eq!(f("https://a.test/js/site.js?v=1.2.3"), None);
        assert_eq!(f("https://a.test/_framework/blazor.server.js"), None);
    }

    #[test]
    fn findings() {
        let facts = ScriptFacts {
            url: "https://app.example.test/records".into(),
            scripts: vec![
                Tag {
                    src: "https://app.example.test/js/site.js".into(),
                    integrity: String::new(),
                },
                Tag {
                    src: "https://code.jquery.com/jquery-1.12.4.min.js".into(),
                    integrity: String::new(),
                },
                Tag {
                    src: "https://cdn.jsdelivr.net/npm/bootstrap@5.3.3/dist/js/bootstrap.min.js"
                        .into(),
                    integrity: "sha384-x".into(),
                },
            ],
            styles: vec![Tag {
                src: "https://cdn.jsdelivr.net/npm/bootstrap@5.3.3/dist/css/bootstrap.min.css"
                    .into(),
                integrity: String::new(),
            }],
            libs: [
                ("jquery".to_string(), "1.12.4".to_string()),
                ("angularjs".into(), "1.8.2".into()),
            ]
            .into_iter()
            .collect(),
        };
        let mut obs = Observations::default();
        obs.responses.push(ResponseInfo {
            url: "https://cdn.example.net/lodash@4.17.15/lodash.min.js".into(),
            resource_type: "Script".into(),
            status: 200,
            ..Default::default()
        });
        let r = analyze(&facts, &obs);
        let ids: Vec<(&str, Severity)> = r.report_ids();
        assert!(ids.contains(&("sri-missing", Severity::Medium)));
        assert!(ids.contains(&("sri-missing-style", Severity::Low)));
        assert_eq!(
            ids.iter()
                .filter(|(i, _)| *i == "vulnerable-library")
                .count(),
            3,
            "jquery, angularjs, lodash"
        );
        assert_eq!(
            ids.iter()
                .filter(|(i, _)| *i == "third-party-script")
                .count(),
            3
        );
        let sri = r.findings.iter().find(|f| f.id == "sri-missing").unwrap();
        assert!(sri.title.contains("code.jquery.com") && !sri.evidence.contains("bootstrap"));
    }

    trait Ids {
        fn report_ids(&self) -> Vec<(&str, Severity)>;
    }
    impl Ids for SecurityReport {
        fn report_ids(&self) -> Vec<(&str, Severity)> {
            self.findings
                .iter()
                .map(|f| (f.id.as_str(), f.severity))
                .collect()
        }
    }
}
