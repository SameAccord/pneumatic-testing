//! Session checks. **These act on the app** (they log out, replay the old session cookie in a
//! fresh context, and wait out the idle timeout), so they are off unless the caller passes
//! `allow_active: true` (the MCP server needs `--allow-active-checks`). Use them on test
//! environments with test accounts only, never on production.
//!
//! Logout check: after logout, (1) the back button should not show the protected page,
//! (2) opening the protected URL directly should not show it, and (3) the cookies and storage
//! from before logout, replayed in a new context, should no longer work (the server must end
//! the session, not just the browser). Idle check: after the configured idle time with no
//! input, the session should be over.
//!
//! Reports name cookies and storage keys, never their values.

use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use chromiumoxide::cdp::browser_protocol::network::Cookie;
use serde::{Deserialize, Serialize};

use crate::driver::Driver;
use crate::security::{Finding, SecurityReport, Severity};
use crate::storage_state::StorageState;
use crate::tab::Tab;

pub const GATE: &str = "Session checks act on the app (they log out, replay the old session and \
wait out the idle timeout). They are for test environments only and are off by default: pass \
allow_active: true in the library, or start pneumatic-mcp with --allow-active-checks.";

pub const NOTE: &str = "Active checks run on a test environment with a test account. They \
log out and replay the pre-logout cookies and storage in a fresh context; nothing else is \
sent. Supports a pen test, does not replace one.";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Logout {
    /// click this element (a Sign out button or link)
    Click(String),
    /// open this URL
    Url(String),
}

#[derive(Debug, Clone)]
pub struct LogoutCheck {
    pub allow_active: bool,
    /// a page that needs a signed-in user
    pub protected_url: String,
    /// selector that is visible only when signed in (for example `text=Sign out` or `#user-banner`)
    pub signed_in_marker: String,
    pub logout: Logout,
    /// how long to give the page after each step
    pub settle: Duration,
}

#[derive(Debug, Clone)]
pub struct IdleCheck {
    pub allow_active: bool,
    pub protected_url: String,
    pub signed_in_marker: String,
    /// the timeout the app is configured with
    pub idle: Duration,
    /// extra wait on top of `idle`
    pub grace: Duration,
    /// Move the page's clock on instead of waiting (see [`crate::clock`]): the page's own
    /// idle timer is checked in seconds, not `idle + grace`. The server's clock does not
    /// move, so its session timeout is left unchecked; run without this for that part.
    pub fake_clock: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Step {
    pub name: String,
    pub passed: bool,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionReport {
    pub steps: Vec<Step>,
    pub report: SecurityReport,
}

impl SessionReport {
    pub fn to_markdown(&self) -> String {
        let mut out = String::from("| Step | Result | Detail |\n|---|---|---|\n");
        for s in &self.steps {
            out.push_str(&format!(
                "| {} | {} | {} |\n",
                s.name,
                if s.passed { "pass" } else { "FAIL" },
                s.detail.replace('|', "\\|")
            ));
        }
        out.push('\n');
        out.push_str(&self.report.to_markdown());
        out
    }
}

/// Fails with [`GATE`] unless active checks were turned on.
pub fn gate(allow_active: bool) -> Result<()> {
    if !allow_active {
        bail!(GATE);
    }
    Ok(())
}

/// Poll until `selector` is visible or `within` runs out.
pub async fn visible_within(tab: &Tab, selector: &str, within: Duration) -> bool {
    let start = Instant::now();
    loop {
        if tab.is_visible(selector).await.unwrap_or(false) {
            return true;
        }
        if start.elapsed() >= within {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
}

fn finding(
    id: &str,
    sev: Severity,
    title: &str,
    detail: &str,
    evidence: String,
    url: &str,
) -> Finding {
    Finding {
        id: id.into(),
        severity: sev,
        title: title.into(),
        detail: detail.into(),
        evidence,
        url: url.into(),
    }
}

fn to_state(cookies: Vec<Cookie>, storage: StorageState) -> StorageState {
    StorageState {
        cookies: cookies
            .into_iter()
            .map(|c| crate::storage_state::StateCookie {
                name: c.name,
                value: c.value,
                domain: c.domain,
                path: c.path,
                expires: if c.session { -1.0 } else { c.expires },
                http_only: c.http_only,
                secure: c.secure,
                same_site: c
                    .same_site
                    .as_ref()
                    .map(crate::observe::enum_str)
                    .unwrap_or_default(),
            })
            .collect(),
        origins: storage.origins,
    }
}

/// Log out and check that the session really ended. The tab must already be signed in.
pub async fn logout_check(driver: &Driver, tab: &Tab, o: &LogoutCheck) -> Result<SessionReport> {
    gate(o.allow_active)?;
    let url = o.protected_url.as_str();
    let mut steps = Vec::new();
    let mut findings = Vec::new();

    tab.goto(url).await?;
    if !visible_within(tab, &o.signed_in_marker, tab.timeout()).await {
        bail!(
            "`{}` is not visible on {url}: sign in first, or pick a marker that only shows when signed in",
            o.signed_in_marker
        );
    }
    steps.push(Step {
        name: "signed in".into(),
        passed: true,
        detail: format!("`{}` visible on the protected page", o.signed_in_marker),
    });
    if let Some(doc) = tab.observations().last_document() {
        let cc = doc
            .headers
            .get("cache-control")
            .cloned()
            .unwrap_or_default();
        if !cc.contains("no-store") {
            findings.push(finding(
                "session-cacheable-page",
                Severity::Low,
                "Protected page can be cached",
                "Without Cache-Control: no-store, the browser may keep a copy of the page and show it from the back button or history after logout.",
                format!("Cache-Control: {}", if cc.is_empty() { "(not set)" } else { &cc }),
                url,
            ));
        }
    }

    // what an attacker who copied the session before logout would hold
    let before = to_state(tab.page().get_cookies().await?, tab.storage_state().await?);
    let names = before
        .cookies
        .iter()
        .map(|c| c.name.clone())
        .chain(before.origins.iter().flat_map(|o| {
            o.local_storage
                .iter()
                .chain(&o.session_storage)
                .map(|kv| format!("storage:{}", kv.name))
        }))
        .collect::<Vec<_>>()
        .join(", ");

    match &o.logout {
        Logout::Click(sel) => tab.click(sel).await?,
        Logout::Url(u) => tab.goto(u).await?,
    }
    tokio::time::sleep(o.settle).await;
    let still = visible_within(tab, &o.signed_in_marker, Duration::from_millis(300)).await;
    steps.push(Step {
        name: "logout".into(),
        passed: !still,
        detail: if still {
            "the signed-in marker is still visible after logout".into()
        } else {
            "signed-in marker gone".into()
        },
    });
    if still {
        findings.push(finding(
            "session-logout-no-effect",
            Severity::Medium,
            "Logout did not appear to sign out",
            "The signed-in marker stayed visible after the logout step. Check the logout selector, or the app's logout.",
            o.signed_in_marker.clone(),
            url,
        ));
    }

    tab.back().await?;
    tokio::time::sleep(o.settle).await;
    let back = visible_within(tab, &o.signed_in_marker, Duration::from_millis(300)).await;
    steps.push(Step {
        name: "back button".into(),
        passed: !back,
        detail: if back {
            "protected content shown after Back".into()
        } else {
            "no protected content after Back".into()
        },
    });
    if back {
        findings.push(finding(
            "session-back-button",
            Severity::Medium,
            "Back button shows protected content after logout",
            "The page came back from the browser cache or the app still treats the tab as signed in. Send Cache-Control: no-store on protected pages and clear client state on logout.",
            format!("Back from logout to {url}"),
            url,
        ));
    }

    tab.goto(url).await?;
    tokio::time::sleep(o.settle).await;
    let direct = visible_within(tab, &o.signed_in_marker, Duration::from_millis(300)).await;
    steps.push(Step {
        name: "direct URL".into(),
        passed: !direct,
        detail: if direct {
            "protected page opened after logout".into()
        } else {
            "protected page did not open".into()
        },
    });
    if direct {
        findings.push(finding(
            "session-direct-url",
            Severity::High,
            "Protected page opens after logout",
            "Opening the URL after logout still shows protected content in the same browser.",
            url.to_string(),
            url,
        ));
    }

    // replay the pre-logout cookies and storage in a clean context
    let ctx = driver.new_context().await?;
    let result = async {
        let t2 = driver.new_tab_in(&ctx).await?;
        t2.set_storage_state(&before).await?;
        t2.goto(url).await?;
        tokio::time::sleep(o.settle).await;
        let ok = visible_within(&t2, &o.signed_in_marker, Duration::from_millis(500)).await;
        t2.close().await?;
        anyhow::Ok(ok)
    }
    .await;
    let _ = driver.close_context(ctx).await;
    let replay = result?;
    steps.push(Step {
        name: "replay old session".into(),
        passed: !replay,
        detail: if replay {
            format!("pre-logout session still works in a new context (replayed: {names})")
        } else {
            format!("pre-logout session rejected (replayed: {names})")
        },
    });
    if replay {
        findings.push(finding(
            "session-not-invalidated",
            Severity::High,
            "Old session still works after logout",
            "Logout cleared the browser but the server did not end the session: anyone who copied the cookie or token before logout can keep using it. The server should invalidate the session on logout.",
            format!("Replayed (names only): {names}"),
            url,
        ));
    }

    findings.sort_by_key(|f| std::cmp::Reverse(f.severity));
    Ok(SessionReport {
        steps,
        report: SecurityReport {
            url: url.into(),
            findings,
            note: NOTE.into(),
        },
    })
}

/// Stay idle up to the configured limit plus grace, watching (without sending any input) for
/// the page to sign out, then reload to see whether the server ended the session. Reports when
/// the page logged off ("logged off after 15m 2s, limit 15m"). Takes at most `idle + grace`.
pub async fn idle_check(tab: &Tab, o: &IdleCheck) -> Result<SessionReport> {
    gate(o.allow_active)?;
    if o.fake_clock {
        return idle_check_fake_clock(tab, o).await;
    }
    let url = o.protected_url.as_str();
    tab.goto(url).await?;
    if !visible_within(tab, &o.signed_in_marker, tab.timeout()).await {
        bail!(
            "`{}` is not visible on {url}: sign in first, or pick a marker that only shows when signed in",
            o.signed_in_marker
        );
    }
    let wait = o.idle + o.grace;
    let start = tokio::time::Instant::now();
    // reading the DOM is not user activity: apps count keys, clicks and mouse moves
    let poll = Duration::from_secs(1).min(wait.max(Duration::from_millis(100)));
    let mut client_off = None;
    while start.elapsed() < wait {
        tokio::time::sleep(poll.min(wait.saturating_sub(start.elapsed()))).await;
        if !visible_within(tab, &o.signed_in_marker, Duration::from_millis(200)).await {
            client_off = Some(start.elapsed());
            break;
        }
    }
    if client_off.is_none() && start.elapsed() < wait {
        tokio::time::sleep(wait - start.elapsed()).await;
    }
    tab.goto(url).await?;
    let server = visible_within(tab, &o.signed_in_marker, Duration::from_secs(2)).await;
    let (steps, findings) = idle_verdict(o.idle, o.grace, client_off, server, url);
    Ok(SessionReport {
        steps,
        report: SecurityReport {
            url: url.into(),
            findings,
            note: NOTE.into(),
        },
    })
}

/// The idle check on a fake clock: the clock goes in before the page loads (so the page's
/// idle timer runs on it), then moves on in steps, watching for the page to sign out.
async fn idle_check_fake_clock(tab: &Tab, o: &IdleCheck) -> Result<SessionReport> {
    use crate::clock::ClockOptions;
    let url = o.protected_url.as_str();
    // running, so the page loads as usual; each step below pauses it while timers fire
    tab.clock().install(&ClockOptions::default()).await?;
    tab.goto(url).await?;
    if !visible_within(tab, &o.signed_in_marker, tab.timeout()).await {
        bail!(
            "`{}` is not visible on {url}: sign in first, or pick a marker that only shows when signed in",
            o.signed_in_marker
        );
    }
    let wait = o.idle + o.grace;
    // about 300 steps whatever the timeout, at least 1 s each: the answer is that precise
    let step = Duration::from_secs(1).max(wait / 300);
    let mut moved = Duration::ZERO;
    let mut client_off = None;
    while moved < wait {
        let d = step.min(wait - moved);
        // a sign-out that navigates replaces the page (and its clock); the new page carries
        // the time on, and the marker check below sees it
        if let Err(e) = tab.clock().run_for(d).await {
            tracing::debug!("idle clock step: {e}");
        }
        moved += d;
        if !visible_within(tab, &o.signed_in_marker, Duration::from_millis(300)).await {
            client_off = Some(moved);
            break;
        }
    }
    let (steps, findings) = idle_verdict_page_only(o.idle, o.grace, client_off, url);
    Ok(SessionReport {
        steps,
        report: SecurityReport {
            url: url.into(),
            findings,
            note: NOTE.into(),
        },
    })
}

/// Judge an idle run on a fake clock: only the open page's sign-out can be judged, because
/// the server's clock did not move.
pub fn idle_verdict_page_only(
    limit: Duration,
    grace: Duration,
    client_off: Option<Duration>,
    url: &str,
) -> (Vec<Step>, Vec<Finding>) {
    let (mut steps, _) = idle_verdict(limit, grace, client_off, false, url);
    steps[0].detail = "no input sent; the page's clock was moved on (fake clock)".into();
    steps[2] = Step {
        name: "server session timeout".into(),
        passed: true,
        detail: "not checked: the fake clock moves only the page's time. Run without the \
                 fake clock to wait it out"
            .into(),
    };
    let mut findings = Vec::new();
    if client_off.is_none() {
        findings.push(finding(
            "session-idle-page",
            Severity::Low,
            "Open page did not sign out after the idle time",
            "With the page's clock moved past the idle timeout plus grace and no input, the page kept showing protected content. If the app is meant to sign out on its own (a client-side idle timer), it did not; if only the server ends the session, run the check without the fake clock.",
            format!("limit {} + grace {}", human(limit), human(grace)),
            url,
        ));
    }
    (steps, findings)
}

/// `15m 2s`, `45s`, `1h 0m 5s`
pub fn human(d: Duration) -> String {
    let s = d.as_secs();
    let (h, m, sec) = (s / 3600, (s % 3600) / 60, s % 60);
    if h > 0 {
        format!("{h}h {m}m {sec}s")
    } else if m > 0 && sec == 0 {
        format!("{m}m")
    } else if m > 0 {
        format!("{m}m {sec}s")
    } else {
        format!("{sec}s")
    }
}

/// Judge an idle run: `client_off` is when the open page stopped showing the signed-in marker
/// (`None` if it never did within `limit + grace`), `server_active` whether the page still
/// opened after a reload at the end.
pub fn idle_verdict(
    limit: Duration,
    grace: Duration,
    client_off: Option<Duration>,
    server_active: bool,
    url: &str,
) -> (Vec<Step>, Vec<Finding>) {
    let mut steps = vec![Step {
        name: format!("idle up to {}", human(limit + grace)),
        passed: true,
        detail: "no input sent; the page was only read".into(),
    }];
    let mut findings = Vec::new();
    match client_off {
        Some(at) => steps.push(Step {
            name: "page logged off".into(),
            passed: at <= limit + grace,
            detail: format!("after {} (limit {})", human(at), human(limit)),
        }),
        None => steps.push(Step {
            name: "page logged off".into(),
            passed: false,
            detail: format!(
                "still showing protected content after {} (limit {})",
                human(limit + grace),
                human(limit)
            ),
        }),
    }
    steps.push(Step {
        name: "reload after idle".into(),
        passed: !server_active,
        detail: if server_active {
            "protected page still opens".into()
        } else {
            "session ended".into()
        },
    });
    if server_active {
        findings.push(finding(
            "session-idle-timeout",
            Severity::Medium,
            "Session still active after the idle timeout",
            "After waiting the configured idle time plus grace with no input, the protected page still opened. Check the server's session timeout setting.",
            format!("limit {} + grace {}", human(limit), human(grace)),
            url,
        ));
    } else if client_off.is_none() {
        findings.push(finding(
            "session-idle-client",
            Severity::Low,
            "Open page keeps showing data after the session times out",
            "The server ended the session, but the page on screen kept showing protected content until it was reloaded. Consider a client-side timeout that clears the screen.",
            format!("limit {} + grace {}", human(limit), human(grace)),
            url,
        ));
    }
    (steps, findings)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn off_unless_turned_on() {
        let e = gate(false).unwrap_err().to_string();
        assert!(e.contains("test environments only"));
        assert!(gate(true).is_ok());
    }

    #[test]
    fn idle_verdicts() {
        let m = |s| Duration::from_secs(s);
        let (steps, f) = idle_verdict(m(900), m(30), Some(m(902)), false, "u");
        assert!(f.is_empty() && steps.iter().all(|s| s.passed));
        assert_eq!(steps[1].detail, "after 15m 2s (limit 15m)");
        let (_, f) = idle_verdict(m(900), m(30), None, false, "u");
        assert_eq!(f[0].id, "session-idle-client");
        let (_, f) = idle_verdict(m(900), m(30), None, true, "u");
        assert_eq!(f[0].id, "session-idle-timeout");
        assert_eq!(human(m(3605)), "1h 0m 5s");
        assert_eq!(human(m(45)), "45s");
    }

    #[test]
    fn page_only_verdicts_never_judge_the_server() {
        let m = |s| Duration::from_secs(s);
        let (steps, f) = idle_verdict_page_only(m(900), m(30), Some(m(900)), "u");
        assert!(f.is_empty() && steps.iter().all(|s| s.passed));
        assert!(steps[2].detail.starts_with("not checked"));
        let (steps, f) = idle_verdict_page_only(m(900), m(30), None, "u");
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].id, "session-idle-page");
        assert!(!steps[1].passed);
    }
}
