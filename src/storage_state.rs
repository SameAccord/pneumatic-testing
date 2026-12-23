//! Saved login state: cookies plus localStorage/sessionStorage, written to a JSON file after
//! a login and loaded into new contexts so tests skip the login screen. The file uses
//! Playwright's `storage_state` layout (`cookies`, `origins[].localStorage`), so a file saved by
//! Python Playwright loads here and the other way round (`sessionStorage` is an extra key that
//! Playwright ignores).
//!
//! **These files hold live session tokens.** Anyone with the file is signed in as that user
//! until the session ends. Keep them out of git (`.gitignore` has `.auth/` and `*.auth.json`),
//! keep them on the test machine, and only save test-account sessions.

use std::path::Path;

use anyhow::{Context, Result};
use chromiumoxide::cdp::browser_protocol::network::{
    CookieParam, CookieSameSite, GetCookiesParams, SetCookiesParams, TimeSinceEpoch,
};
use serde::{Deserialize, Serialize};

use crate::observe::enum_str;
use crate::tab::Tab;

const MARK: &str = "__pneumatic_state_applied";

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct StateCookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    /// seconds since the epoch; -1 for a session cookie
    pub expires: f64,
    pub http_only: bool,
    pub secure: bool,
    /// "Strict", "Lax" or "None"
    pub same_site: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct NameValue {
    pub name: String,
    pub value: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct OriginState {
    pub origin: String,
    pub local_storage: Vec<NameValue>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub session_storage: Vec<NameValue>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct StorageState {
    pub cookies: Vec<StateCookie>,
    pub origins: Vec<OriginState>,
}

/// Write a file that holds a secret. On Unix only its owner may read it, also when it was there
/// before with wider permissions; on Windows it has those of its folder.
pub fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        // `mode` counts for a new file only
        f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        f.write_all(data)
    }
    #[cfg(not(unix))]
    std::fs::write(path, data)
}

/// Create a folder in the shared temp folder for this user only. On Unix, refuses one that
/// somebody else made first (they could read what is written there, or point it elsewhere with
/// links); on Windows the temp folder is the user's own.
pub fn private_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::{Error, ErrorKind};
        use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
        match std::fs::DirBuilder::new().mode(0o700).create(dir) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
        let m = std::fs::symlink_metadata(dir)?;
        // SAFETY: geteuid takes nothing and cannot fail
        if !m.is_dir() || m.uid() != unsafe { libc::geteuid() } {
            return Err(Error::new(
                ErrorKind::PermissionDenied,
                "is a link or belongs to another user",
            ));
        }
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
    }
    #[cfg(not(unix))]
    std::fs::create_dir_all(dir)
}

impl StorageState {
    pub fn load(path: &Path) -> Result<Self> {
        let t = std::fs::read_to_string(path)
            .with_context(|| format!("reading login state {}", path.display()))?;
        serde_json::from_str(&t).context("login state file is not storage_state JSON")
    }

    /// Write the file readable by the current user only (on Unix).
    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(d) = path.parent()
            && !d.as_os_str().is_empty()
        {
            std::fs::create_dir_all(d)?;
        }
        let text = serde_json::to_string_pretty(self)?;
        write_private(path, text.as_bytes()).with_context(|| format!("writing {}", path.display()))
    }

    /// Names only (never values), for logs and tool output.
    pub fn summary(&self) -> String {
        let cookies = self
            .cookies
            .iter()
            .map(|c| c.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let origins = self
            .origins
            .iter()
            .map(|o| {
                format!(
                    "{} ({} localStorage, {} sessionStorage)",
                    o.origin,
                    o.local_storage.len(),
                    o.session_storage.len()
                )
            })
            .collect::<Vec<_>>()
            .join("; ");
        format!(
            "{} cookie(s): {cookies}. Storage: {}",
            self.cookies.len(),
            if origins.is_empty() { "none" } else { &origins }
        )
    }

    /// Script that puts the storage back once per tab, before the app's own scripts run.
    pub(crate) fn init_script(&self) -> Option<String> {
        if self.origins.is_empty() {
            return None;
        }
        let data = serde_json::to_string(&self.origins).ok()?;
        Some(format!(
            r#"(() => {{ try {{
  const O = {data};
  const o = O.find(x => x.origin === location.origin);
  if (!o || sessionStorage.getItem('{MARK}')) return;
  for (const kv of o.localStorage || []) localStorage.setItem(kv.name, kv.value);
  for (const kv of o.sessionStorage || []) sessionStorage.setItem(kv.name, kv.value);
  sessionStorage.setItem('{MARK}', '1');
}} catch (e) {{}} }})();"#
        ))
    }

    pub(crate) fn cookie_params(&self) -> Vec<CookieParam> {
        self.cookies
            .iter()
            .map(|c| {
                let mut p = CookieParam::new(c.name.clone(), c.value.clone());
                p.domain = Some(c.domain.clone());
                p.path = Some(if c.path.is_empty() {
                    "/".into()
                } else {
                    c.path.clone()
                });
                p.secure = Some(c.secure);
                p.http_only = Some(c.http_only);
                p.same_site = match c.same_site.as_str() {
                    "Strict" => Some(CookieSameSite::Strict),
                    "Lax" => Some(CookieSameSite::Lax),
                    "None" => Some(CookieSameSite::None),
                    _ => None,
                };
                if c.expires > 0.0 {
                    p.expires = Some(TimeSinceEpoch::new(c.expires));
                }
                p
            })
            .collect()
    }
}

impl Tab {
    /// Cookies for every origin this tab has talked to, plus the current origin's
    /// localStorage and sessionStorage. Call it right after a successful login.
    pub async fn storage_state(&self) -> Result<StorageState> {
        let mut urls: Vec<String> = Vec::new();
        let cur = self.url().await.unwrap_or_default();
        for u in std::iter::once(cur.as_str()).chain(
            self.observations()
                .responses
                .iter()
                .filter(|r| matches!(r.resource_type.as_str(), "Document" | "XHR" | "Fetch"))
                .map(|r| r.url.as_str()),
        ) {
            if let Some(o) = origin_of(u)
                && !urls.contains(&o)
            {
                urls.push(o);
            }
        }
        let mut p = GetCookiesParams::default();
        if !urls.is_empty() {
            p.urls = Some(urls.iter().map(|o| format!("{o}/")).collect());
        }
        let cookies = self
            .page()
            .execute(p)
            .await?
            .result
            .cookies
            .into_iter()
            .map(|c| StateCookie {
                name: c.name,
                value: c.value,
                domain: c.domain,
                path: c.path,
                expires: if c.session { -1.0 } else { c.expires },
                http_only: c.http_only,
                secure: c.secure,
                same_site: c.same_site.as_ref().map(enum_str).unwrap_or_default(),
            })
            .collect();
        let mut origins = Vec::new();
        if let Some(origin) = origin_of(&cur) {
            let items: Vec<crate::sensitive::StorageItem> =
                serde_json::from_value(self.helpers("L.storageItems()").await?).unwrap_or_default();
            let mut o = OriginState {
                origin,
                ..Default::default()
            };
            for it in items {
                if it.key == MARK {
                    continue;
                }
                let kv = NameValue {
                    name: it.key,
                    value: it.text,
                };
                if it.area == "sessionStorage" {
                    o.session_storage.push(kv);
                } else {
                    o.local_storage.push(kv);
                }
            }
            if !o.local_storage.is_empty() || !o.session_storage.is_empty() {
                origins.push(o);
            }
        }
        Ok(StorageState { cookies, origins })
    }

    /// Load a saved state into this tab's context before the first navigation: cookies go
    /// into the context's cookie jar, storage is restored when a page of that origin loads.
    pub async fn set_storage_state(&self, state: &StorageState) -> Result<()> {
        let cookies = state.cookie_params();
        if !cookies.is_empty() {
            self.page().execute(SetCookiesParams::new(cookies)).await?;
        }
        if let Some(s) = state.init_script() {
            self.page().evaluate_on_new_document(s).await?;
        }
        Ok(())
    }
}

pub(crate) fn origin_of(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let host = rest.split(['/', '?', '#']).next()?;
    Some(format!("{scheme}://{host}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_playwright_files_and_round_trips() {
        // the layout Python Playwright's context.storage_state(path=...) writes
        let pw = r#"{"cookies":[{"name":"sid","value":"v","domain":"localhost","path":"/","expires":-1,"httpOnly":true,"secure":false,"sameSite":"Lax"}],
                    "origins":[{"origin":"http://localhost:8080","localStorage":[{"name":"auth_token","value":"t"}]}]}"#;
        let s: StorageState = serde_json::from_str(pw).unwrap();
        assert_eq!(s.cookies[0].name, "sid");
        assert!(s.cookies[0].http_only);
        assert_eq!(s.origins[0].local_storage[0].name, "auth_token");
        let back = serde_json::to_string(&s).unwrap();
        assert!(!back.contains("sessionStorage"), "omitted when empty");
        assert_eq!(serde_json::from_str::<StorageState>(&back).unwrap(), s);
        let p = s.cookie_params();
        assert_eq!(p[0].same_site, Some(CookieSameSite::Lax));
        assert!(
            p[0].expires.is_none(),
            "session cookie stays a session cookie"
        );
        assert!(s.init_script().unwrap().contains("auth_token"));
        assert_eq!(
            s.summary(),
            "1 cookie(s): sid. Storage: http://localhost:8080 (1 localStorage, 0 sessionStorage)"
        );
        assert!(!s.summary().contains("\"t\""));
    }

    #[test]
    fn saves_private_file() {
        let dir = std::env::temp_dir().join(format!("pneumatic-state-{}", std::process::id()));
        let p = dir.join("user.auth.json");
        let s = StorageState::default();
        s.save(&p).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        assert_eq!(StorageState::load(&p).unwrap(), s);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn origins() {
        assert_eq!(
            origin_of("http://127.0.0.1:8080/app?x=1").as_deref(),
            Some("http://127.0.0.1:8080")
        );
        assert_eq!(origin_of("about:blank"), None);
    }
}
