//! Dialogs, opened windows, network waits, file upload, frames and device settings for
//! [`Tab`].

use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use chromiumoxide::cdp::browser_protocol::dom::SetFileInputFilesParams;
use chromiumoxide::cdp::browser_protocol::emulation::{
    ClearGeolocationOverrideParams, MediaFeature, SetDeviceMetricsOverrideParams,
    SetEmulatedMediaParams, SetGeolocationOverrideParams, SetLocaleOverrideParams,
    SetTimezoneOverrideParams, SetTouchEmulationEnabledParams, SetUserAgentOverrideParams,
};
use chromiumoxide::cdp::browser_protocol::page::{FrameTree, GetFrameTreeParams};
use chromiumoxide::cdp::js_protocol::runtime::EvaluateParams;
use serde::Serialize;

use super::Tab;
use crate::emulation::{ColorScheme, Device, Emulation, Geolocation};
use crate::events::{DialogAnswer, DialogSeen, WindowOpened};
use crate::observe::{RequestSeen, ResponseInfo, now};
use crate::route::UrlPattern;

/// A frame in the page, outermost first (see [`Tab::frames`]).
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct FrameInfo {
    pub id: String,
    /// the frame element's `name` attribute
    pub name: String,
    pub url: String,
    /// 0 for the page itself, 1 for its iframes...
    pub depth: usize,
}

/// A selector that looks inside the frame `frame` matches: `frame_selector("#editor",
/// "button")` finds buttons in the `#editor` iframe. Nest calls for frames inside frames. Frames
/// from another origin work too (see [`crate::frames`]).
pub fn frame_selector(frame: &str, inner: &str) -> String {
    format!("{frame} >> enter-frame >> {inner}")
}

impl Tab {
    pub(crate) fn set_action_mark(&self, t: f64) {
        if let Ok(mut g) = self.action_mark.lock() {
            *g = t;
        }
    }

    /// When the last action (click, fill, goto...) started, in seconds since the Unix epoch.
    pub fn action_mark(&self) -> f64 {
        self.action_mark.lock().map(|g| *g).unwrap_or(0.0)
    }

    // ---------- dialogs ----------

    /// Answer every dialog this way from now on (`None` goes back to the default: dismiss,
    /// and accept `beforeunload`). Answers queued with [`Tab::answer_next_dialog`] come first.
    pub fn set_dialog_handler(&self, answer: Option<DialogAnswer>) {
        if let Ok(mut g) = self.events.policy.lock() {
            g.always = answer;
        }
    }

    /// Answer the next dialog this way (once). Call before the action that opens it.
    pub fn answer_next_dialog(&self, answer: DialogAnswer) {
        if let Ok(mut g) = self.events.policy.lock() {
            g.next.push_back(answer);
        }
    }

    /// Dialogs the page showed and how each was answered, oldest first.
    pub fn dialogs(&self) -> Vec<DialogSeen> {
        self.events
            .dialogs
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    /// Dialogs shown since `mark` (seconds since the Unix epoch).
    pub fn dialogs_since(&self, mark: f64) -> Vec<DialogSeen> {
        self.dialogs()
            .into_iter()
            .filter(|d| d.time >= mark)
            .collect()
    }

    /// Wait for a dialog to open after `mark` and return it (it is already answered).
    pub async fn wait_for_dialog_since(&self, mark: f64, timeout: Duration) -> Result<DialogSeen> {
        let _busy = self.begin_busy("wait_for_dialog", "");
        let start = Instant::now();
        loop {
            if let Some(d) = self.dialogs_since(mark).into_iter().next() {
                return Ok(d);
            }
            if start.elapsed() >= timeout {
                let msg = format!("no dialog opened within {} ms", timeout.as_millis());
                return Err(self.timeout_error("wait_for_dialog", "", msg, None).await);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Queue `answer`, run `action` and return the dialog it opened, like Playwright's
    /// `page.expect_event("dialog")`.
    pub async fn expect_dialog<T>(
        &self,
        answer: DialogAnswer,
        action: impl Future<Output = Result<T>>,
    ) -> Result<(T, DialogSeen)> {
        let mark = now();
        self.answer_next_dialog(answer);
        let out = action.await?;
        let d = self.wait_for_dialog_since(mark, self.timeout).await?;
        Ok((out, d))
    }

    /// Windows the page asked to open (`window.open`, `target="_blank"`), oldest first. Take
    /// one over with [`crate::Driver::wait_for_popup`].
    pub fn windows_opened(&self) -> Vec<WindowOpened> {
        self.events
            .opened
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    // ---------- network waits ----------

    /// Wait for a response whose URL matches `pattern` (a glob like `**/api/save*`, `re:` and
    /// a regex, or the whole URL) that arrived after the last action started, and return it.
    /// Like Playwright's `page.wait_for_response`; for a response to a later action use
    /// [`Tab::expect_response`].
    pub async fn wait_for_response(
        &self,
        pattern: &str,
        timeout: Duration,
    ) -> Result<ResponseInfo> {
        self.wait_for_response_since(self.action_mark(), pattern, timeout)
            .await
    }

    /// [`Tab::wait_for_response`] counting from `mark` (seconds since the Unix epoch).
    pub async fn wait_for_response_since(
        &self,
        mark: f64,
        pattern: &str,
        timeout: Duration,
    ) -> Result<ResponseInfo> {
        let p = UrlPattern::parse(pattern)?;
        self.poll(
            timeout,
            &format!("no response matching `{pattern}`"),
            || {
                self.obs.lock().ok().and_then(|g| {
                    g.responses
                        .iter()
                        .find(|r| r.time >= mark && p.matches(&r.url))
                        .cloned()
                })
            },
        )
        .await
    }

    /// Wait for a request whose URL matches `pattern` sent after the last action started.
    pub async fn wait_for_request(&self, pattern: &str, timeout: Duration) -> Result<RequestSeen> {
        self.wait_for_request_since(self.action_mark(), pattern, timeout)
            .await
    }

    /// [`Tab::wait_for_request`] counting from `mark`.
    pub async fn wait_for_request_since(
        &self,
        mark: f64,
        pattern: &str,
        timeout: Duration,
    ) -> Result<RequestSeen> {
        let p = UrlPattern::parse(pattern)?;
        self.poll(timeout, &format!("no request matching `{pattern}`"), || {
            self.obs.lock().ok().and_then(|g| {
                g.requests
                    .iter()
                    .find(|r| r.time >= mark && p.matches(&r.url))
                    .cloned()
            })
        })
        .await
    }

    /// Run `action` and wait for a response matching `pattern` that it caused, like
    /// Playwright's `page.expect_response`.
    pub async fn expect_response<T>(
        &self,
        pattern: &str,
        action: impl Future<Output = Result<T>>,
    ) -> Result<(T, ResponseInfo)> {
        UrlPattern::parse(pattern)?;
        let mark = now();
        let out = action.await?;
        let r = self
            .wait_for_response_since(mark, pattern, self.timeout)
            .await?;
        Ok((out, r))
    }

    /// Run `action` and wait for a request matching `pattern` that it sent.
    pub async fn expect_request<T>(
        &self,
        pattern: &str,
        action: impl Future<Output = Result<T>>,
    ) -> Result<(T, RequestSeen)> {
        UrlPattern::parse(pattern)?;
        let mark = now();
        let out = action.await?;
        let r = self
            .wait_for_request_since(mark, pattern, self.timeout)
            .await?;
        Ok((out, r))
    }

    async fn poll<T>(&self, timeout: Duration, what: &str, f: impl Fn() -> Option<T>) -> Result<T> {
        let _busy = self.begin_busy("wait_for_network", what);
        let start = Instant::now();
        loop {
            if let Some(v) = f() {
                return Ok(v);
            }
            if start.elapsed() >= timeout {
                let msg = format!("{what} within {} ms", timeout.as_millis());
                return Err(self.timeout_error("wait_for_network", "", msg, None).await);
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    // ---------- file upload ----------

    /// Put these files in a file input (`<input type="file">`), like Playwright's
    /// `set_input_files`. The input may be hidden (most styled upload buttons hide it). An
    /// empty list clears it. The page gets `input` and `change` events as if a person picked
    /// the files.
    pub async fn set_input_files(&self, selector: &str, files: &[PathBuf]) -> Result<()> {
        let mut abs = Vec::new();
        for f in files {
            let p = std::fs::canonicalize(f)
                .map_err(|e| anyhow!("can't upload {}: {e}", f.display()))?;
            if !p.is_file() {
                bail!("can't upload {}: not a file", f.display());
            }
            abs.push(p.to_string_lossy().into_owned());
        }
        let names = files
            .iter()
            .map(|f| {
                f.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default()
            })
            .collect::<Vec<_>>()
            .join(", ");
        self.traced("set_input_files", selector, &names, async move {
            self.wait_internal(selector, "attached", false).await?;
            let sel = serde_json::to_string(selector)?;
            let expr = format!(
                "(() => {{ const e = window.__pneumatic.first({sel}); \
                 if (!e) throw new Error('no element matches the selector'); \
                 if (!(e.tagName === 'INPUT' && (e.type || '').toLowerCase() === 'file')) \
                 throw new Error('not a file input: <' + e.tagName.toLowerCase() + '>'); \
                 if (!e.multiple && {n} > 1) throw new Error('this input takes one file'); \
                 return e; }})()",
                n = abs.len()
            );
            let params = EvaluateParams::builder()
                .expression(expr)
                .return_by_value(false)
                .build()
                .map_err(|e| anyhow!(e))?;
            let r = self.page.execute(params).await?.result;
            if let Some(ex) = r.exception_details {
                let msg = ex.exception.and_then(|e| e.description).unwrap_or(ex.text);
                bail!("set_input_files {selector}: {msg}");
            }
            let id = r
                .result
                .object_id
                .ok_or_else(|| anyhow!("set_input_files {selector}: no element"))?;
            let mut p = SetFileInputFilesParams::new(abs);
            p.object_id = Some(id);
            self.page.execute(p).await?;
            Ok(())
        })
        .await
    }

    // ---------- frames ----------

    /// The page's frames, the page first, then each iframe after its parent.
    pub async fn frames(&self) -> Result<Vec<FrameInfo>> {
        let tree = self.page.execute(GetFrameTreeParams::default()).await?;
        let mut out = Vec::new();
        fn walk(t: &FrameTree, depth: usize, out: &mut Vec<FrameInfo>) {
            out.push(FrameInfo {
                id: t.frame.id.inner().clone(),
                name: t.frame.name.clone().unwrap_or_default(),
                url: t.frame.url.clone(),
                depth,
            });
            for c in t.child_frames.iter().flatten() {
                walk(c, depth + 1, out);
            }
        }
        walk(&tree.result.frame_tree, 0, &mut out);
        Ok(out)
    }

    // ---------- device settings ----------

    /// Apply device and environment settings (see [`crate::emulation`]). Size and user agent
    /// apply now; reload the page if it chose its layout or read the user agent at load.
    pub async fn emulate(&self, e: &Emulation) -> Result<()> {
        if let Some(d) = &e.device {
            self.emulate_device(d).await?;
        }
        if let Some((w, h)) = e.viewport {
            let mobile = e.device.as_ref().is_some_and(|d| d.mobile);
            let scale = e.device.as_ref().map_or(1.0, |d| d.scale);
            self.set_viewport(w, h, scale, mobile).await?;
        }
        if let Some(ua) = &e.user_agent {
            self.set_user_agent(ua).await?;
        }
        if let Some(g) = e.geolocation {
            self.set_geolocation(Some(g)).await?;
        }
        if let Some(tz) = &e.timezone {
            self.set_timezone(tz).await?;
        }
        if let Some(l) = &e.locale {
            self.set_locale(l).await?;
        }
        if let Some(c) = e.color_scheme {
            self.set_color_scheme(c).await?;
        }
        if let Some(n) = &e.network {
            self.set_network(n).await?;
        }
        if let Some(off) = e.offline {
            self.set_offline(off).await?;
        }
        Ok(())
    }

    /// Size, pixel ratio, mobile layout, touch and user agent (unless empty) of a device
    /// ([`crate::emulation::device`] has built-in ones).
    pub async fn emulate_device(&self, d: &Device) -> Result<()> {
        self.set_viewport(d.width, d.height, d.scale, d.mobile)
            .await?;
        let mut t = SetTouchEmulationEnabledParams::new(d.touch);
        if d.touch {
            t.max_touch_points = Some(5);
        }
        self.page.execute(t).await?;
        if d.user_agent.is_empty() {
            return Ok(());
        }
        self.set_user_agent(&d.user_agent).await
    }

    /// Page size in CSS pixels, with its pixel ratio and mobile layout.
    pub async fn set_viewport(
        &self,
        width: u32,
        height: u32,
        scale: f64,
        mobile: bool,
    ) -> Result<()> {
        if width == 0 || height == 0 || !scale.is_finite() || scale <= 0.0 {
            bail!("viewport needs a width, height and pixel ratio above zero");
        }
        let p =
            SetDeviceMetricsOverrideParams::new(i64::from(width), i64::from(height), scale, mobile);
        self.page.execute(p).await?;
        *self.viewport_scale.lock().unwrap() = scale;
        Ok(())
    }

    /// Back to the window's own page size and pixel ratio.
    pub async fn clear_viewport(&self) -> Result<()> {
        self.page
            .execute(
                chromiumoxide::cdp::browser_protocol::emulation::ClearDeviceMetricsOverrideParams::default(),
            )
            .await?;
        *self.viewport_scale.lock().unwrap() = 1.0;
        Ok(())
    }

    /// The `User-Agent` header and `navigator.userAgent`. Keeps a language set with
    /// [`Tab::set_locale`].
    pub async fn set_user_agent(&self, ua: &str) -> Result<()> {
        let mut o = self.ua_override.lock().unwrap().clone();
        o.user_agent = Some(ua.to_string());
        self.send_ua_override(o).await
    }

    /// `Emulation.setUserAgentOverride` sets the user agent and the language together (a call
    /// without `acceptLanguage` clears the language), so both are sent every time.
    async fn send_ua_override(&self, mut o: super::UaOverride) -> Result<()> {
        let ua = match &o.user_agent {
            Some(ua) => ua.clone(),
            // no override yet: keep the browser's own user agent
            None => self.page.user_agent().await?,
        };
        let mut p = SetUserAgentOverrideParams::new(ua.clone());
        p.accept_language = o.accept_language.clone();
        self.page.execute(p).await?;
        o.user_agent = Some(ua);
        *self.ua_override.lock().unwrap() = o;
        Ok(())
    }

    /// Where `navigator.geolocation` says the device is (`None` stops pretending). The page
    /// also needs the `geolocation` permission: [`crate::Driver::grant_permissions`].
    pub async fn set_geolocation(&self, g: Option<Geolocation>) -> Result<()> {
        match g {
            Some(g) => {
                let p = SetGeolocationOverrideParams::builder()
                    .latitude(g.latitude)
                    .longitude(g.longitude)
                    .accuracy(g.accuracy)
                    .build();
                self.page.execute(p).await?;
            }
            None => {
                self.page
                    .execute(ClearGeolocationOverrideParams::default())
                    .await?;
            }
        }
        Ok(())
    }

    /// Time zone by IANA name (`Europe/London`).
    pub async fn set_timezone(&self, tz: &str) -> Result<()> {
        self.page
            .execute(SetTimezoneOverrideParams::new(tz.to_string()))
            .await
            .map_err(|e| anyhow!("time zone `{tz}`: {e}"))?;
        Ok(())
    }

    /// Locale for `Intl`, `navigator.language` and the `Accept-Language` header (`de-DE`).
    /// `Emulation.setLocaleOverride` only reaches `Intl`; the language comes from the user
    /// agent override, as in Playwright.
    pub async fn set_locale(&self, locale: &str) -> Result<()> {
        let p = SetLocaleOverrideParams {
            locale: Some(locale.to_string()),
        };
        self.page
            .execute(p)
            .await
            .map_err(|e| anyhow!("locale `{locale}`: {e}"))?;
        let mut o = self.ua_override.lock().unwrap().clone();
        o.accept_language = Some(locale.to_string());
        self.send_ua_override(o)
            .await
            .map_err(|e| anyhow!("locale `{locale}`: {e}"))
    }

    /// `prefers-color-scheme` for CSS and `matchMedia`.
    pub async fn set_color_scheme(&self, c: ColorScheme) -> Result<()> {
        let p = SetEmulatedMediaParams {
            media: None,
            features: Some(vec![MediaFeature::new("prefers-color-scheme", c.css())]),
        };
        self.page.execute(p).await?;
        Ok(())
    }

    /// Cut the tab off from the network (`navigator.onLine` turns false, requests fail) or
    /// put it back. A slow network set with [`Tab::set_network`] stays.
    pub async fn set_offline(&self, offline: bool) -> Result<()> {
        let mut n = self.network.lock().unwrap().clone();
        n.offline = offline;
        self.send_network(n).await
    }

    /// Slow the tab's network down: a delay before each response and capped bandwidth
    /// ([`crate::emulation::network`] has presets: `slow-3g`, `3g`, `4g`, `hospital-wifi`,
    /// `vpn`). [`crate::emulation::NetworkConditions::none`] puts it back to full speed.
    /// Applies to requests started from now on.
    pub async fn set_network(&self, n: &crate::emulation::NetworkConditions) -> Result<()> {
        self.send_network(n.clone()).await
    }

    /// The network conditions in force (full speed unless set).
    pub fn network(&self) -> crate::emulation::NetworkConditions {
        self.network.lock().unwrap().clone()
    }

    // `Network.emulateNetworkConditions` is marked deprecated in the protocol in favour of an
    // experimental per-rule command, but it is the one every current Chrome and Edge accepts.
    #[allow(deprecated)]
    async fn send_network(&self, n: crate::emulation::NetworkConditions) -> Result<()> {
        use chromiumoxide::cdp::browser_protocol::network::EmulateNetworkConditionsParams;
        let p = EmulateNetworkConditionsParams::new(
            n.offline,
            n.latency_ms,
            n.download_bytes_per_s(),
            n.upload_bytes_per_s(),
        );
        self.page.execute(p).await?;
        *self.network.lock().unwrap() = n;
        Ok(())
    }
}

/// Paths of files to upload that are inside `dir`, or an error naming the first that isn't.
/// Symlinks and `..` are resolved first, so they can't lead out of the folder.
pub fn files_inside(dir: &Path, files: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let root =
        std::fs::canonicalize(dir).map_err(|e| anyhow!("upload folder {}: {e}", dir.display()))?;
    let mut out = Vec::new();
    for f in files {
        let joined = if f.is_absolute() {
            f.clone()
        } else {
            root.join(f)
        };
        let p = std::fs::canonicalize(&joined)
            .map_err(|e| anyhow!("can't upload {}: {e}", f.display()))?;
        if !p.starts_with(&root) {
            bail!(
                "{} is outside the upload folder {}",
                f.display(),
                root.display()
            );
        }
        if !p.is_file() {
            bail!("can't upload {}: not a file", f.display());
        }
        out.push(p);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_selectors_nest() {
        assert_eq!(
            frame_selector(&frame_selector("#outer", "#inner"), "button"),
            "#outer >> enter-frame >> #inner >> enter-frame >> button"
        );
    }

    #[test]
    fn uploads_stay_inside_the_folder() {
        let base = std::env::temp_dir().join(format!("pneumatic-upload-{}", std::process::id()));
        let dir = base.join("allowed");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "a").unwrap();
        std::fs::write(base.join("secret.txt"), "s").unwrap();
        let ok = files_inside(&dir, &[PathBuf::from("a.txt")]).unwrap();
        assert!(ok[0].ends_with("a.txt"));
        let abs = dir.join("a.txt");
        assert!(files_inside(&dir, &[abs]).is_ok());
        let e = files_inside(&dir, &[PathBuf::from("../secret.txt")])
            .unwrap_err()
            .to_string();
        assert!(e.contains("outside"), "{e}");
        let e = files_inside(&dir, &[base.join("secret.txt")])
            .unwrap_err()
            .to_string();
        assert!(e.contains("outside"), "{e}");
        assert!(files_inside(&dir, &[PathBuf::from("missing.txt")]).is_err());
        #[cfg(unix)]
        {
            let link = dir.join("link.txt");
            let _ = std::fs::remove_file(&link);
            std::os::unix::fs::symlink(base.join("secret.txt"), &link).unwrap();
            let e = files_inside(&dir, &[PathBuf::from("link.txt")])
                .unwrap_err()
                .to_string();
            assert!(e.contains("outside"), "{e}");
        }
        std::fs::remove_dir_all(&base).unwrap();
    }
}
