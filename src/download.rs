//! Getting files (PDFs, exports) out of the browser two ways:
//!
//! - [`crate::driver::Driver::download`]: let the browser download the file for real, as a
//!   click on a link or button does, and wait for it to finish (`Browser.setDownloadBehavior`
//!   with download events). Works for buttons that build the file in script or post a form.
//! - [`crate::tab::Tab::fetch_bytes`] / [`crate::tab::Tab::link_bytes`]: fetch the link's
//!   address from inside the page with its cookies. No download folder, and works for links
//!   that open the PDF in the browser's viewer instead of downloading it.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use chromiumoxide::cdp::browser_protocol::browser::{
    DownloadProgressState, EventDownloadProgress, EventDownloadWillBegin,
    SetDownloadBehaviorBehavior, SetDownloadBehaviorParams,
};
use futures::StreamExt;
use serde::{Deserialize, Serialize};

use crate::driver::{BrowserContext, Driver};
use crate::tab::Tab;

/// A finished download.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Download {
    pub url: String,
    pub suggested_filename: String,
    /// where it was saved (the suggested name, made safe; `name (2).pdf` if taken)
    pub path: PathBuf,
    pub bytes: u64,
}

/// A response fetched from inside the page.
#[derive(Debug, Clone)]
pub struct Fetched {
    pub status: u16,
    pub url: String,
    pub content_type: String,
    pub disposition: String,
    pub bytes: Vec<u8>,
}

impl Fetched {
    /// The file name from `Content-Disposition`, else the last part of the address.
    pub fn file_name(&self) -> String {
        let from_disp = self
            .disposition
            .split(';')
            .filter_map(|p| {
                p.trim()
                    .strip_prefix("filename=")
                    .or_else(|| p.trim().strip_prefix("filename*=UTF-8''"))
            })
            .next()
            .map(|n| n.trim_matches('"').to_string());
        let name = from_disp.unwrap_or_else(|| {
            self.url
                .split(['?', '#'])
                .next()
                .unwrap_or("")
                .rsplit('/')
                .next()
                .unwrap_or("")
                .to_string()
        });
        safe_file_name(&name)
    }
    pub fn is_pdf(&self) -> bool {
        self.content_type.to_ascii_lowercase().contains("pdf") || self.bytes.starts_with(b"%PDF")
    }
    /// Save into `dir` under [`Fetched::file_name`].
    pub fn save_in(&self, dir: &Path) -> Result<PathBuf> {
        std::fs::create_dir_all(dir)?;
        let path = free_path(dir, &self.file_name());
        std::fs::write(&path, &self.bytes)?;
        Ok(path)
    }
}

/// A name that is safe on Windows and Linux.
pub fn safe_file_name(name: &str) -> String {
    let n: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || "._- ()".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    let n = n.trim().trim_matches('.').to_string();
    if n.is_empty() { "download".into() } else { n }
}

fn free_path(dir: &Path, name: &str) -> PathBuf {
    let p = dir.join(name);
    if !p.exists() {
        return p;
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) => (s.to_string(), format!(".{e}")),
        None => (name.to_string(), String::new()),
    };
    (2..)
        .map(|i| dir.join(format!("{stem} ({i}){ext}")))
        .find(|p| !p.exists())
        .unwrap()
}

impl Driver {
    /// Run `action` (a click) and wait for the download it starts, saved in `dir`. `ctx` is the
    /// context the tab belongs to (`None` for the default one). Fails if no download starts or
    /// finishes within `timeout`, or the browser cancels it.
    pub async fn download<F, Fut>(
        &self,
        ctx: Option<&BrowserContext>,
        dir: &Path,
        timeout: Duration,
        action: F,
    ) -> Result<Download>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<()>>,
    {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        let dir = dir.canonicalize()?;
        let mut begin = self
            .browser()
            .event_listener::<EventDownloadWillBegin>()
            .await?;
        let mut progress = self
            .browser()
            .event_listener::<EventDownloadProgress>()
            .await?;
        let mut p = SetDownloadBehaviorParams::builder()
            .behavior(SetDownloadBehaviorBehavior::AllowAndName)
            .download_path(dir.to_string_lossy().to_string())
            .events_enabled(true);
        if let Some(c) = ctx {
            p = p.browser_context_id(c.id.clone());
        }
        self.browser()
            .execute(p.build().map_err(|e| anyhow!(e))?)
            .await?;
        let deadline = tokio::time::Instant::now() + timeout;
        action().await?;
        let will = tokio::time::timeout_at(deadline, begin.next())
            .await
            .map_err(|_| anyhow!("no download started within {}s", timeout.as_secs_f64()))?
            .context("download events stopped")?;
        let bytes = loop {
            let ev = tokio::time::timeout_at(deadline, progress.next())
                .await
                .map_err(|_| {
                    anyhow!(
                        "download of {} did not finish within {}s",
                        will.suggested_filename,
                        timeout.as_secs_f64()
                    )
                })?
                .context("download events stopped")?;
            if ev.guid != will.guid {
                continue;
            }
            match ev.state {
                DownloadProgressState::Completed => break ev.received_bytes as u64,
                DownloadProgressState::Canceled => bail!(
                    "the browser cancelled the download of {}",
                    will.suggested_filename
                ),
                _ => {}
            }
        };
        let tmp = dir.join(&will.guid);
        let path = free_path(&dir, &safe_file_name(&will.suggested_filename));
        std::fs::rename(&tmp, &path)
            .with_context(|| format!("moving {} to {}", tmp.display(), path.display()))?;
        Ok(Download {
            url: will.url.clone(),
            suggested_filename: will.suggested_filename.clone(),
            path,
            bytes,
        })
    }
}

impl Tab {
    /// Fetch an address from inside the page, with its cookies (same rules as the page's own
    /// requests, so cross-site addresses need CORS).
    pub async fn fetch_bytes(&self, url: &str) -> Result<Fetched> {
        #[derive(Deserialize)]
        struct R {
            status: u16,
            url: String,
            #[serde(rename = "type")]
            ty: String,
            disposition: String,
            b64: String,
        }
        let v = self
            .helpers(&format!(
                "await L.fetchBase64({})",
                serde_json::to_string(url)?
            ))
            .await?;
        let r: R = serde_json::from_value(v)?;
        Ok(Fetched {
            status: r.status,
            url: r.url,
            content_type: r.ty,
            disposition: r.disposition,
            bytes: base64::engine::general_purpose::STANDARD.decode(r.b64)?,
        })
    }

    /// Fetch what a link (or the link around an element) points to, without downloading.
    pub async fn link_bytes(&self, selector: &str) -> Result<Fetched> {
        let href = self
            .helpers(&format!("L.hrefOf({})", serde_json::to_string(selector)?))
            .await?;
        let Some(href) = href.as_str().filter(|h| !h.is_empty()) else {
            bail!(
                "{selector} has no link address; use a real download (Driver::download) for buttons"
            )
        };
        let f = self.fetch_bytes(href).await?;
        if !(200..300).contains(&f.status) {
            bail!("{href} answered {}", f.status);
        }
        Ok(f)
    }

    /// Read a PDF that a link points to.
    #[cfg(feature = "pdf")]
    pub async fn pdf_from_link(&self, selector: &str) -> Result<crate::pdf::Pdf> {
        let f = self.link_bytes(selector).await?;
        if !f.is_pdf() {
            bail!("{} is not a PDF (content type {:?})", f.url, f.content_type);
        }
        crate::pdf::read(&f.bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        let f = Fetched {
            status: 200,
            url: "https://x.test/files/report.pdf?id=1".into(),
            content_type: "application/pdf".into(),
            disposition: "attachment; filename=\"Statement March.pdf\"".into(),
            bytes: b"%PDF-1.4".to_vec(),
        };
        assert_eq!(f.file_name(), "Statement March.pdf");
        assert!(f.is_pdf());
        let g = Fetched {
            disposition: String::new(),
            ..f.clone()
        };
        assert_eq!(g.file_name(), "report.pdf");
        assert_eq!(safe_file_name("../../etc/passwd"), "_.._etc_passwd");
        let dir = std::env::temp_dir().join(format!("pneumatic-dl-test-{}", std::process::id()));
        let a = f.save_in(&dir).unwrap();
        let b = f.save_in(&dir).unwrap();
        assert_ne!(a, b);
        assert!(b.to_string_lossy().ends_with("Statement March (2).pdf"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
