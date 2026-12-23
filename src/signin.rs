//! Sign in once per role, save the login state, and start later tests already signed in.
//!
//! For applications behind Entra ID (Azure AD), ADFS or another single sign-on page: a person
//! signs in once in a visible browser window, as each test role (nurse, pharmacist, admin...),
//! with multi-factor authentication if the tenant asks for it. Pneumatic waits until the
//! application's own page is showing, then saves the cookies and storage
//! ([`crate::storage_state`]) to `auth/<role>.json`. Tests load that file instead of signing
//! in.
//!
//! **Pneumatic never types a password here.** It only watches for the signed-in page. The
//! saved file holds live session tokens: keep it out of git (`auth/` is in `.gitignore`),
//! on the test machine, and for test accounts only.
//!
//! What this does not get past:
//! - Conditional Access that binds tokens to a device (token protection, compliant or
//!   hybrid-joined device rules, Primary Refresh Token sign-in): a copied state may be refused
//!   on another machine or in another browser profile. Sign in on the machine that runs the
//!   tests.
//! - Sessions that end: the file is only as good as the session's lifetime (sign-in frequency
//!   policies, idle timeouts). [`freshness`] says when to sign in again.
//!
//! Applications that use Windows sign-in (Kerberos/NTLM) need none of this: run the tests as
//! the test account and set [`crate::LaunchOptions::auth_server_allowlist`].
//!
//! ```no_run
//! # async fn demo() -> anyhow::Result<()> {
//! use pneumatic::{Driver, LaunchOptions, signin};
//! let driver = Driver::launch(LaunchOptions { headless: false, ..Default::default() }).await?;
//! let opts = signin::SignInOptions::new(
//!     "nurse",
//!     "https://ehr.test/",
//!     signin::SignedIn::UrlStartsWith("https://ehr.test/home".into()),
//! );
//! let saved = signin::sign_in_and_save(&driver, &opts).await?;
//! driver.close().await?;
//!
//! // later, in a test
//! let driver = Driver::launch(LaunchOptions::default()).await?;
//! let (_ctx, tab) = signin::open_as(&driver, "auth".as_ref(), "nurse").await?;
//! tab.goto("https://ehr.test/home").await?;
//! # Ok(()) }
//! ```

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result, bail};

use crate::driver::{BrowserContext, Driver};
use crate::storage_state::StorageState;
use crate::tab::Tab;

/// Default folder for saved roles (in `.gitignore`).
pub const DEFAULT_DIR: &str = "auth";

/// When the person has finished signing in.
#[derive(Debug, Clone, PartialEq)]
pub enum SignedIn {
    /// The page's address starts with this (the application's own page, not the sign-in
    /// page: a sign-in page's address often holds the application's address in its query).
    UrlStartsWith(String),
    /// An element of the signed-in page is visible (any selector Pneumatic takes).
    Visible(String),
    /// The person presses Enter in the console.
    Enter,
}

/// One role's sign-in.
#[derive(Debug, Clone)]
pub struct SignInOptions {
    /// Role name, used as the file name: letters, digits, `-`, `_` and `.`.
    pub role: String,
    /// Where to start: the application's address (it redirects to the sign-in page).
    pub url: String,
    pub signed_in: SignedIn,
    /// How long the person has (default 10 minutes).
    pub timeout: Duration,
    /// Folder for the state files (default `auth`).
    pub dir: PathBuf,
}

impl SignInOptions {
    pub fn new(role: &str, url: &str, signed_in: SignedIn) -> Self {
        Self {
            role: role.to_string(),
            url: url.to_string(),
            signed_in,
            timeout: Duration::from_secs(600),
            dir: PathBuf::from(DEFAULT_DIR),
        }
    }
}

/// A saved role.
#[derive(Debug, Clone)]
pub struct SavedRole {
    pub path: PathBuf,
    /// cookie names and storage counts, never values
    pub summary: String,
}

/// `<dir>/<role>.json`, after checking the role name is a plain file name.
pub fn state_path(dir: &Path, role: &str) -> Result<PathBuf> {
    let ok = !role.is_empty()
        && role.len() <= 64
        && !role.starts_with('.')
        && role
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if !ok {
        bail!(
            "role name `{role}`: use letters, digits, `-`, `_` and `.` only (it becomes the file \
             name)"
        );
    }
    Ok(dir.join(format!("{role}.json")))
}

/// Open the application in a fresh context of a **headed** browser, wait for the person to
/// sign in, then save the state to `<dir>/<role>.json`.
pub async fn sign_in_and_save(driver: &Driver, o: &SignInOptions) -> Result<SavedRole> {
    let path = state_path(&o.dir, &o.role)?;
    if driver.options().headless {
        bail!(
            "signing in needs a person and a visible window: launch with headless: false \
             (pneumatic-doctor signin does)"
        );
    }
    let ctx = driver.new_context().await?;
    let tab = driver.new_tab_in(&ctx).await?;
    tab.goto(&o.url)
        .await
        .with_context(|| format!("opening {}", o.url))?;
    wait_signed_in(&tab, &o.signed_in, o.timeout).await?;
    // let the application finish writing its tokens and cookies
    tokio::time::sleep(Duration::from_secs(1)).await;
    let state = tab.storage_state().await?;
    if state.cookies.is_empty() && state.origins.is_empty() {
        bail!(
            "signed in, but the page has no cookies or storage to save: the application may \
             keep its session somewhere Pneumatic does not save (memory only)"
        );
    }
    state.save(&path)?;
    let summary = state.summary();
    let _ = driver.close_context(ctx).await;
    Ok(SavedRole { path, summary })
}

async fn wait_signed_in(tab: &Tab, until: &SignedIn, timeout: Duration) -> Result<()> {
    if *until == SignedIn::Enter {
        use tokio::io::AsyncBufReadExt;
        eprintln!("Sign in in the browser window, then press Enter here.");
        let mut line = String::new();
        let mut stdin = tokio::io::BufReader::new(tokio::io::stdin());
        return match tokio::time::timeout(timeout, stdin.read_line(&mut line)).await {
            Ok(r) => r.map(|_| ()).context("reading the console"),
            Err(_) => bail!("nobody pressed Enter within {}s", timeout.as_secs()),
        };
    }
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let done = match until {
            SignedIn::UrlStartsWith(prefix) => tab
                .url()
                .await
                .map(|u| u.starts_with(prefix.as_str()))
                .unwrap_or(false),
            SignedIn::Visible(sel) => tab.is_visible(sel).await.unwrap_or(false),
            SignedIn::Enter => unreachable!(),
        };
        if done {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            bail!(
                "not signed in within {}s (waiting for {until:?}); the page is at {}",
                timeout.as_secs(),
                tab.url().await.unwrap_or_default()
            );
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// A new context and tab, already signed in as `role` from `<dir>/<role>.json`. Navigate
/// after this (the state is applied before the first page loads).
pub async fn open_as(driver: &Driver, dir: &Path, role: &str) -> Result<(BrowserContext, Tab)> {
    let path = state_path(dir, role)?;
    let state = StorageState::load(&path).with_context(|| {
        format!("role `{role}` has no saved sign-in: run `pneumatic-doctor signin --role {role} ...` first")
    })?;
    let ctx = driver.new_context().await?;
    let tab = driver.new_tab_in(&ctx).await?;
    tab.set_storage_state(&state).await?;
    Ok((ctx, tab))
}

/// Whether a saved role is still worth using.
#[derive(Debug, Clone, PartialEq)]
pub enum Freshness {
    Missing,
    /// `expires`: the earliest expiry of the persistent cookies, seconds since the epoch
    Fresh {
        expires: Option<f64>,
    },
    /// sign in again
    Stale {
        reason: String,
    },
}

/// Judge a saved role file: older than `max_age`, or every persistent cookie expired, means
/// sign in again. A session that the server ended early is not visible in the file; a test
/// that lands on the sign-in page tells you that.
pub fn freshness(path: &Path, max_age: Duration, now: SystemTime) -> Freshness {
    let Ok(meta) = std::fs::metadata(path) else {
        return Freshness::Missing;
    };
    let Ok(state) = StorageState::load(path) else {
        return Freshness::Stale {
            reason: "the file is not a saved login state".into(),
        };
    };
    if let Ok(modified) = meta.modified()
        && let Ok(age) = now.duration_since(modified)
        && age > max_age
    {
        return Freshness::Stale {
            reason: format!(
                "saved {} min ago (limit {} min)",
                age.as_secs() / 60,
                max_age.as_secs() / 60
            ),
        };
    }
    judge_cookies(&state, now)
}

fn judge_cookies(state: &StorageState, now: SystemTime) -> Freshness {
    let now_s = now
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    let persistent: Vec<f64> = state
        .cookies
        .iter()
        .map(|c| c.expires)
        .filter(|e| *e > 0.0)
        .collect();
    if !persistent.is_empty() && persistent.iter().all(|e| *e <= now_s) {
        return Freshness::Stale {
            reason: "every saved cookie has expired".into(),
        };
    }
    Freshness::Fresh {
        expires: persistent
            .iter()
            .copied()
            .filter(|e| *e > now_s)
            .reduce(f64::min),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage_state::StateCookie;

    #[test]
    fn role_names_are_file_names() {
        let d = Path::new("auth");
        assert_eq!(
            state_path(d, "nurse").unwrap(),
            Path::new("auth").join("nurse.json")
        );
        assert!(state_path(d, "charge_nurse-2.ward").is_ok());
        for bad in ["", "../admin", "a/b", r"a\b", ".hidden", "nurse 1", "x:y"] {
            assert!(state_path(d, bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn freshness_from_age_and_cookies() {
        let dir = std::env::temp_dir().join(format!("pneumatic-signin-{}", std::process::id()));
        let path = state_path(&dir, "nurse").unwrap();
        let now = SystemTime::now();
        assert_eq!(
            freshness(&path, Duration::from_secs(3600), now),
            Freshness::Missing
        );
        let now_s = now.duration_since(UNIX_EPOCH).unwrap().as_secs_f64();
        let cookie = |expires: f64| StateCookie {
            name: "sid".into(),
            value: "v".into(),
            domain: "ehr.test".into(),
            path: "/".into(),
            expires,
            ..Default::default()
        };
        let st = StorageState {
            cookies: vec![cookie(-1.0), cookie(now_s + 7200.0), cookie(now_s + 600.0)],
            origins: Vec::new(),
        };
        st.save(&path).unwrap();
        // the expiry goes through JSON, which may round its last digit
        match freshness(&path, Duration::from_secs(3600), now) {
            Freshness::Fresh { expires: Some(e) } => assert!((e - (now_s + 600.0)).abs() < 1e-3),
            other => panic!("expected fresh, got {other:?}"),
        }
        // too old
        let later = now + Duration::from_secs(7200);
        assert!(matches!(
            freshness(&path, Duration::from_secs(3600), later),
            Freshness::Stale { .. }
        ));
        // every persistent cookie expired
        let expired = StorageState {
            cookies: vec![cookie(-1.0), cookie(now_s - 5.0)],
            origins: Vec::new(),
        };
        assert!(matches!(
            judge_cookies(&expired, now),
            Freshness::Stale { .. }
        ));
        // session cookies only: age decides
        let session = StorageState {
            cookies: vec![cookie(-1.0)],
            origins: Vec::new(),
        };
        assert_eq!(
            judge_cookies(&session, now),
            Freshness::Fresh { expires: None }
        );
        std::fs::write(&path, "not json").unwrap();
        assert!(matches!(
            freshness(&path, Duration::from_secs(3600), now),
            Freshness::Stale { .. }
        ));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
