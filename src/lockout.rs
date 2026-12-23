//! Login lockout and rate limits. **This acts on the app**: it signs in with wrong passwords
//! again and again, which is meant to lock the account. Off unless the caller passes
//! `allow_active: true` (pneumatic-mcp needs `--allow-active-checks`). Use a test account that may
//! be locked, on a test environment; unlock it afterwards.
//!
//! The sign-in form is filled with the test user name and a fresh wrong password (random, never
//! a real one) up to `attempts` times, each from a freshly loaded sign-in page. After each try
//! it looks for a sign that the app noticed: HTTP 429 or 423, a `Retry-After` header, the
//! `locked_marker` you give, a CAPTCHA, wording such as "locked" or "too many attempts", or
//! answers that slow down sharply. With none of these after every attempt, the sign-in can be
//! guessed at full speed (OWASP A07).

use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::access;
use crate::driver::Driver;
use crate::security::{Finding, SecurityReport, Severity, mask_finding};
use crate::tab::Tab;

pub const NOTE: &str = "Active check on a test environment: wrong passwords were sent for one \
test account until the app locked, slowed or challenged it. The account may now be locked. \
Supports a pen test, does not replace one.";

#[derive(Debug, Clone)]
pub struct LockoutCheck {
    pub allow_active: bool,
    pub login_url: String,
    pub username_selector: String,
    pub password_selector: String,
    pub submit_selector: String,
    /// the test account to lock
    pub username: String,
    /// wrong passwords to send at most (default 10, at most 50)
    pub attempts: u32,
    /// selector shown when the account is locked or the app asks the user to wait
    pub locked_marker: Option<String>,
    /// time to give the page after each submit
    pub settle: Duration,
}

impl LockoutCheck {
    pub fn new(login_url: &str, username: &str) -> Self {
        Self {
            allow_active: false,
            login_url: login_url.into(),
            username_selector:
                "input[type=email], input[name*=user i], input[name*=email i], input[type=text]"
                    .into(),
            password_selector: "input[type=password]".into(),
            submit_selector: "button[type=submit], input[type=submit]".into(),
            username: username.into(),
            attempts: 10,
            locked_marker: None,
            settle: Duration::from_millis(1500),
        }
    }
}

/// What one attempt showed.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Attempt {
    pub n: u32,
    /// the status of the answer to the submit (0 when none was seen, as for a Blazor circuit)
    pub status: i64,
    pub retry_after: bool,
    pub marker: bool,
    pub captcha: bool,
    pub locked_text: bool,
    /// time from the click to the first answer, in milliseconds
    pub ms: u64,
    pub error: Option<String>,
}

/// Why the app is taken to have noticed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Signal {
    RateLimited,
    Locked,
    Captcha,
    LockedText,
    SlowedDown,
}

impl Signal {
    pub fn label(&self) -> &'static str {
        match self {
            Signal::RateLimited => "rate limited (429/423 or Retry-After)",
            Signal::Locked => "locked marker shown",
            Signal::Captcha => "CAPTCHA shown",
            Signal::LockedText => "page says locked / too many attempts",
            Signal::SlowedDown => "answers slowed down sharply",
        }
    }
}

/// The first sign of throttling in attempt `i` (given the attempts before it).
pub fn signal(history: &[Attempt], a: &Attempt) -> Option<Signal> {
    if matches!(a.status, 429 | 423) || a.retry_after {
        return Some(Signal::RateLimited);
    }
    if a.marker {
        return Some(Signal::Locked);
    }
    if a.captcha {
        return Some(Signal::Captcha);
    }
    if a.locked_text {
        return Some(Signal::LockedText);
    }
    // progressive delay: at least 2 s and three times the first answers' median
    let mut first: Vec<u64> = history
        .iter()
        .take(3)
        .filter(|h| h.error.is_none())
        .map(|h| h.ms)
        .collect();
    first.sort_unstable();
    if let Some(&m) = first.get(first.len() / 2)
        && a.ms >= 2000
        && a.ms >= m.max(1) * 3
    {
        return Some(Signal::SlowedDown);
    }
    None
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LockoutReport {
    pub attempts: Vec<Attempt>,
    /// the attempt and the sign that the app noticed, if any
    pub noticed: Option<(u32, Signal)>,
    pub report: SecurityReport,
}

impl LockoutReport {
    pub fn to_markdown(&self) -> String {
        let mut out = String::from("| Attempt | Status | Time | Sign |\n|---|---|---|---|\n");
        for a in &self.attempts {
            let sign = match &self.noticed {
                Some((n, s)) if *n == a.n => s.label().to_string(),
                _ => a.error.clone().unwrap_or_else(|| "-".into()),
            };
            out.push_str(&format!(
                "| {} | {} | {} ms | {} |\n",
                a.n,
                if a.status == 0 {
                    "-".into()
                } else {
                    a.status.to_string()
                },
                a.ms,
                sign.replace('|', "\\|")
            ));
        }
        out.push('\n');
        out.push_str(&self.report.to_markdown());
        out
    }
}

pub fn analyze(attempts: Vec<Attempt>, login_url: &str) -> LockoutReport {
    let mut noticed = None;
    for (i, a) in attempts.iter().enumerate() {
        if let Some(s) = signal(&attempts[..i], a) {
            noticed = Some((a.n, s));
            break;
        }
    }
    let ok = attempts.iter().filter(|a| a.error.is_none()).count();
    let mut findings = Vec::new();
    if noticed.is_none() && ok > 0 {
        findings.push(Finding {
            id: "login-no-throttling".into(),
            severity: Severity::Medium,
            title: format!("{ok} wrong passwords in a row were answered as usual"),
            detail: "The sign-in neither locked the account, nor slowed down, nor asked for a CAPTCHA, nor answered 429. Passwords can be guessed at full speed (OWASP A07). Turn on lockout (lockoutOnFailure: true in ASP.NET Core Identity's PasswordSignInAsync) and add rate limiting by account and by client.".into(),
            evidence: format!("{} attempts, last status {}", attempts.len(), attempts.last().map(|a| a.status).unwrap_or(0)),
            url: login_url.into(),
        });
    } else if let Some((n, s)) = &noticed {
        findings.push(Finding {
            id: "login-throttled".into(),
            severity: Severity::Info,
            title: format!("Sign-in was throttled after {n} wrong password(s)"),
            detail: "Good. The test account may now be locked: unlock it before the next run."
                .into(),
            evidence: s.label().into(),
            url: login_url.into(),
        });
    }
    if ok == 0 {
        findings.push(Finding {
            id: "login-check-failed".into(),
            severity: Severity::Info,
            title: "No attempt could be made".into(),
            detail:
                "Every attempt failed before submitting; check the selectors and the sign-in URL."
                    .into(),
            evidence: attempts
                .first()
                .and_then(|a| a.error.clone())
                .unwrap_or_default(),
            url: login_url.into(),
        });
    }
    for f in &mut findings {
        mask_finding(f);
    }
    LockoutReport {
        attempts,
        noticed,
        report: SecurityReport {
            url: crate::trace::mask_url(crate::sensitive::Scanner::default_ref(), login_url),
            findings,
            note: NOTE.into(),
        },
    }
}

fn locked_re() -> &'static Regex {
    static R: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    R.get_or_init(|| {
        Regex::new(
            r"(?i)locked|too many (attempts|requests|tries|failed)|try again (later|in)|temporarily (blocked|disabled|unavailable)|verify you are (a )?human|account (has been )?(disabled|suspended)",
        )
        .expect("regex")
    })
}

const CAPTCHA_JS: &str = r#"!!document.querySelector('iframe[src*="recaptcha"],iframe[src*="hcaptcha"],iframe[src*="turnstile"],iframe[src*="captcha" i],.g-recaptcha,.h-captcha,.cf-turnstile,[id*="captcha" i],[class*="captcha" i]')"#;

fn wrong_password(n: u32) -> String {
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("pneumatic-wrong-{:x}-{n}!", t % 0xffff_ffff)
}

async fn attempt(t: &Tab, o: &LockoutCheck, n: u32) -> Attempt {
    let mut a = Attempt {
        n,
        ..Default::default()
    };
    let r = async {
        t.goto(&o.login_url).await?;
        t.fill(&o.username_selector, &o.username).await?;
        t.fill(&o.password_selector, &wrong_password(n)).await?;
        t.clear_observations();
        let start = Instant::now();
        let clicked = crate::observe::now();
        t.click(&o.submit_selector).await?;
        tokio::time::sleep(o.settle).await;
        let obs = t.observations();
        let first = obs.responses.iter().find(|r| {
            r.time >= clicked
                && matches!(
                    r.resource_type.as_str(),
                    "Document" | "XHR" | "Xhr" | "Fetch"
                )
        });
        if let Some(r) = first {
            a.status = r.status;
            a.retry_after = r.headers.contains_key("retry-after");
            a.ms = ((r.time - clicked) * 1000.0).max(0.0) as u64;
        } else {
            a.ms = start.elapsed().saturating_sub(o.settle).as_millis() as u64;
        }
        if obs
            .responses
            .iter()
            .any(|r| r.time >= clicked && matches!(r.status, 429 | 423))
        {
            a.status = obs
                .responses
                .iter()
                .find(|r| matches!(r.status, 429 | 423))
                .map(|r| r.status)
                .unwrap_or(a.status);
        }
        if let Some(m) = &o.locked_marker {
            a.marker = t.is_visible(m).await.unwrap_or(false);
        }
        a.captcha = t
            .eval(CAPTCHA_JS)
            .await
            .ok()
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let text = t
            .eval("document.body ? document.body.innerText : ''")
            .await
            .ok()
            .and_then(|v| v.as_str().map(String::from))
            .unwrap_or_default();
        a.locked_text = locked_re().is_match(&text);
        anyhow::Ok(())
    }
    .await;
    if let Err(e) = r {
        a.error = Some(
            format!("{e:#}")
                .lines()
                .next()
                .unwrap_or("")
                .chars()
                .take(160)
                .collect(),
        );
    }
    a
}

/// Send wrong passwords for `o.username` until the app reacts or `o.attempts` run out. Runs in
/// a fresh context with no session.
pub async fn check(driver: &Driver, o: &LockoutCheck) -> Result<LockoutReport> {
    access::gate(o.allow_active)?;
    access::origin_of(&o.login_url)?;
    if o.username.trim().is_empty() {
        bail!("give the test account's user name");
    }
    let n = o.attempts.clamp(1, 50);
    let (ctx, t) = access::fresh_tab(driver, None, &[]).await?;
    let mut attempts: Vec<Attempt> = Vec::new();
    for i in 1..=n {
        let a = attempt(&t, o, i).await;
        let stop = signal(&attempts, &a).is_some();
        // two failures before anything was submitted: the selectors are wrong
        let broken = a.error.is_some() && attempts.last().is_some_and(|l| l.error.is_some());
        attempts.push(a);
        if stop || broken {
            break;
        }
    }
    let _ = t.close().await;
    let _ = driver.close_context(ctx).await;
    Ok(analyze(attempts, &o.login_url))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(n: u32, status: i64, ms: u64) -> Attempt {
        Attempt {
            n,
            status,
            ms,
            ..Default::default()
        }
    }

    #[test]
    fn signals() {
        let h = vec![at(1, 200, 300), at(2, 200, 320), at(3, 200, 310)];
        assert_eq!(signal(&h, &at(4, 429, 50)), Some(Signal::RateLimited));
        assert_eq!(signal(&h, &at(4, 200, 2500)), Some(Signal::SlowedDown));
        assert_eq!(signal(&h, &at(4, 200, 900)), None);
        let mut a = at(4, 200, 300);
        a.locked_text = true;
        assert_eq!(signal(&h, &a), Some(Signal::LockedText));
        assert!(locked_re().is_match("Your account is locked out. Try again in 5 minutes."));
        assert!(!locked_re().is_match("Invalid login attempt."));
    }

    #[test]
    fn reports() {
        let r = analyze(
            (1..=10).map(|n| at(n, 200, 300)).collect(),
            "https://a.test/login",
        );
        assert_eq!(r.report.findings[0].id, "login-no-throttling");
        assert_eq!(r.report.findings[0].severity, Severity::Medium);
        let mut v: Vec<Attempt> = (1..=5).map(|n| at(n, 200, 300)).collect();
        v.push(at(6, 429, 20));
        let r = analyze(v, "https://a.test/login");
        assert_eq!(r.noticed, Some((6, Signal::RateLimited)));
        assert_eq!(r.report.findings[0].id, "login-throttled");
        assert!(r.to_markdown().contains("rate limited"));
        assert!(wrong_password(3).starts_with("pneumatic-wrong-"));
    }
}
