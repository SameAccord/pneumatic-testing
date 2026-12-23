//! Run several passive scans in one call and get one list of findings back, with a severity
//! gate. The test runner (`pneumatic_test`), pneumatic-monitor and the MCP server all use this, so a
//! finding reads the same wherever it shows up.
//!
//! Every scan here is passive: it reads what the test run already produced. The active session
//! checks in [`crate::session`] are not part of this list on purpose.

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::a11y::{self, A11yOptions, Impact};
use crate::security::{Finding, Severity};
use crate::sensitive::SensitiveOptions;
use crate::tab::Tab;
use crate::{leaks, overshare, security, sensitive};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ScanKind {
    /// Headers, cookies, TLS, mixed content, forms, disclosure in URLs, console and storage.
    Security,
    /// Personal data (configurable patterns) in the page, storage and API bodies; masked.
    Sensitive,
    /// API responses that send more than the page shows.
    Overshare,
    /// Stack traces, SQL errors, internal paths and versions in responses.
    Leaks,
    /// axe-core accessibility rules.
    A11y,
    /// Personal data the browser keeps: addresses and history, Referer, IndexedDB, cache headers.
    Persistence,
    /// Format and sort rules from a rules file (`ScanOptions::formats`); nothing without one.
    Formats,
    /// Layout rules (`ScanOptions::layout`); nothing without them.
    Layout,
    /// Outside script origins, missing Subresource Integrity, old libraries with known holes.
    Scripts,
}

impl ScanKind {
    pub const ALL: [ScanKind; 9] = [
        ScanKind::Security,
        ScanKind::Sensitive,
        ScanKind::Overshare,
        ScanKind::Leaks,
        ScanKind::A11y,
        ScanKind::Persistence,
        ScanKind::Formats,
        ScanKind::Layout,
        ScanKind::Scripts,
    ];

    pub fn name(self) -> &'static str {
        match self {
            ScanKind::Security => "security",
            ScanKind::Sensitive => "sensitive",
            ScanKind::Overshare => "overshare",
            ScanKind::Leaks => "leaks",
            ScanKind::A11y => "a11y",
            ScanKind::Persistence => "persistence",
            ScanKind::Formats => "formats",
            ScanKind::Layout => "layout",
            ScanKind::Scripts => "scripts",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s.trim().to_ascii_lowercase().as_str() {
            "security" | "headers" | "cookies" => ScanKind::Security,
            "sensitive" | "pii" | "personal" | "personal-data" => ScanKind::Sensitive,
            "overshare" | "over-sharing" | "api" => ScanKind::Overshare,
            "leaks" | "errors" | "leaky-errors" => ScanKind::Leaks,
            "a11y" | "accessibility" | "axe" => ScanKind::A11y,
            "persistence" | "persist" | "left-behind" | "cache" => ScanKind::Persistence,
            "formats" | "format" | "sort" => ScanKind::Formats,
            "layout" => ScanKind::Layout,
            "scripts" | "third-party" | "thirdparty" | "sri" | "libraries" => ScanKind::Scripts,
            _ => return None,
        })
    }

    /// `"all"`, `"none"` or a comma-separated list.
    pub fn parse_list(s: &str) -> Result<Vec<ScanKind>> {
        let s = s.trim();
        if s.is_empty() || s.eq_ignore_ascii_case("none") {
            return Ok(Vec::new());
        }
        if s.eq_ignore_ascii_case("all") {
            return Ok(ScanKind::ALL.to_vec());
        }
        let mut out = Vec::new();
        for part in s.split(',').filter(|p| !p.trim().is_empty()) {
            let k = ScanKind::parse(part).ok_or_else(|| {
                anyhow::anyhow!(
                    "unknown scan '{}': use security, sensitive, overshare, leaks, a11y, persistence, formats, layout, scripts, all or none",
                    part.trim()
                )
            })?;
            if !out.contains(&k) {
                out.push(k);
            }
        }
        Ok(out)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ScanOptions {
    pub sensitive: SensitiveOptions,
    pub a11y: A11yOptions,
    /// Response bodies to read for the overshare and leak scans.
    pub max_bodies: usize,
    /// Format and sort rules for the `formats` scan.
    pub formats: Option<crate::format::Rules>,
    /// Layout rules for the `layout` scan.
    pub layout: Vec<crate::layout::LayoutRule>,
}

impl Default for ScanOptions {
    fn default() -> Self {
        Self {
            sensitive: SensitiveOptions::default(),
            a11y: A11yOptions::wcag21aa(),
            max_bodies: 50,
            formats: None,
            layout: Vec::new(),
        }
    }
}

/// A finding with the scan it came from.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanFinding {
    pub scan: ScanKind,
    #[serde(flatten)]
    pub finding: Finding,
}

impl ScanFinding {
    /// One line for a report: `HIGH security/missing-csp: Title (url)`.
    pub fn line(&self) -> String {
        let f = &self.finding;
        let mut s = format!(
            "{} {}/{}: {}",
            f.severity.label(),
            self.scan.name(),
            f.id,
            f.title
        );
        if !f.url.is_empty() {
            s.push_str(&format!(" ({})", f.url));
        }
        s
    }
}

/// axe impact on the same scale as the security findings.
pub fn impact_severity(i: Option<Impact>) -> Severity {
    match i {
        Some(Impact::Critical) | Some(Impact::Serious) => Severity::High,
        Some(Impact::Moderate) => Severity::Medium,
        Some(Impact::Minor) => Severity::Low,
        None => Severity::Info,
    }
}

fn tag(scan: ScanKind, findings: Vec<Finding>, out: &mut Vec<ScanFinding>) {
    out.extend(findings.into_iter().map(|mut finding| {
        security::mask_finding(&mut finding);
        ScanFinding { scan, finding }
    }));
}

/// Run the chosen scans on what `tab` has seen. A scan that errors becomes an `Info` finding
/// (`scan-error`) so one broken scan does not hide the others.
pub async fn run(tab: &Tab, kinds: &[ScanKind], opts: &ScanOptions) -> Vec<ScanFinding> {
    let mut out = Vec::new();
    for &k in kinds {
        let res: Result<Vec<Finding>> = match k {
            ScanKind::Security => security::scan(tab).await.map(|r| r.findings),
            ScanKind::Sensitive => sensitive::scan(tab, &opts.sensitive)
                .await
                .map(|(r, _)| r.findings),
            ScanKind::Overshare => overshare::check(tab, opts.max_bodies)
                .await
                .map(|r| r.report.findings),
            ScanKind::Leaks => leaks::scan(tab, opts.max_bodies).await.map(|r| r.findings),
            ScanKind::A11y => a11y::scan(tab, &opts.a11y).await.map(|r| {
                let url = r.url.clone();
                r.violations
                    .into_iter()
                    .map(|v| Finding {
                        id: v.id.clone(),
                        severity: impact_severity(v.impact),
                        title: v.help.clone(),
                        detail: format!("{} ({} element(s))", v.description, v.node_count),
                        evidence: v
                            .nodes
                            .first()
                            .map(|n| n.target.to_string())
                            .unwrap_or_default(),
                        url: url.clone(),
                    })
                    .collect()
            }),
            ScanKind::Scripts => crate::thirdparty::scan(tab).await.map(|r| r.findings),
            ScanKind::Persistence | ScanKind::Formats | ScanKind::Layout => Ok(Vec::new()),
        };
        let res = match k {
            ScanKind::Persistence => match crate::sensitive::Scanner::new(&opts.sensitive) {
                Ok(sc) => crate::persistence::scan(tab, &sc).await.map(|r| r.findings),
                Err(e) => Err(e),
            },
            ScanKind::Formats => match &opts.formats {
                None => Ok(Vec::new()),
                Some(rules) => {
                    let url = tab.url().await.unwrap_or_default();
                    crate::format::check_rules(tab, rules)
                        .await
                        .map(|(f, s)| crate::format::rule_findings(rules, &f, &s, &url))
                }
            },
            ScanKind::Layout if opts.layout.is_empty() => Ok(Vec::new()),
            ScanKind::Layout => {
                let url = tab.url().await.unwrap_or_default();
                crate::layout::check(tab, &opts.layout)
                    .await
                    .map(|i| crate::layout::to_findings(&i, &url))
            }
            _ => res,
        };
        match res {
            Ok(f) => tag(k, f, &mut out),
            Err(e) => out.push(ScanFinding {
                scan: k,
                finding: Finding {
                    id: "scan-error".into(),
                    severity: Severity::Info,
                    title: format!("{} scan did not run", k.name()),
                    detail: e.to_string(),
                    evidence: String::new(),
                    url: String::new(),
                },
            }),
        }
    }
    out
}

/// Findings at or above `gate`; `None` never fails.
pub fn over_gate(findings: &[ScanFinding], gate: Option<Severity>) -> Vec<&ScanFinding> {
    match gate {
        None => Vec::new(),
        Some(g) => findings
            .iter()
            .filter(|f| f.finding.severity >= g && f.finding.id != "scan-error")
            .collect(),
    }
}

/// Parse a `--fail-on` value: a severity, or `none`/`off`/`never`.
pub fn parse_gate(s: &str) -> Result<Option<Severity>> {
    let t = s.trim().to_ascii_lowercase();
    if matches!(t.as_str(), "" | "none" | "off" | "never") {
        return Ok(None);
    }
    Severity::parse(&t).map(Some).ok_or_else(|| {
        anyhow::anyhow!("unknown severity '{s}': use info, low, medium, high or none")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(sev: Severity, id: &str) -> ScanFinding {
        ScanFinding {
            scan: ScanKind::Security,
            finding: Finding {
                id: id.into(),
                severity: sev,
                title: "t".into(),
                detail: String::new(),
                evidence: String::new(),
                url: "http://localhost/".into(),
            },
        }
    }

    #[test]
    fn parses_lists() {
        assert_eq!(ScanKind::parse_list("all").unwrap().len(), 9);
        assert!(ScanKind::parse_list("none").unwrap().is_empty());
        assert_eq!(
            ScanKind::parse_list("pii, headers,pii").unwrap(),
            vec![ScanKind::Sensitive, ScanKind::Security]
        );
        assert!(ScanKind::parse_list("bogus").is_err());
    }

    #[test]
    fn gate_filters_by_severity() {
        let all = vec![
            f(Severity::Low, "a"),
            f(Severity::Medium, "b"),
            f(Severity::High, "c"),
            f(Severity::High, "scan-error"),
        ];
        assert_eq!(over_gate(&all, None).len(), 0);
        assert_eq!(over_gate(&all, Some(Severity::Medium)).len(), 2);
        assert_eq!(over_gate(&all, Some(Severity::Info)).len(), 3);
        assert_eq!(parse_gate("off").unwrap(), None);
        assert_eq!(parse_gate("HIGH").unwrap(), Some(Severity::High));
        assert!(parse_gate("loud").is_err());
    }

    #[test]
    fn impact_maps() {
        assert_eq!(impact_severity(Some(Impact::Critical)), Severity::High);
        assert_eq!(impact_severity(Some(Impact::Minor)), Severity::Low);
        assert_eq!(
            f(Severity::High, "x").line(),
            "HIGH security/x: t (http://localhost/)"
        );
    }
}
