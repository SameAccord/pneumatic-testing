//! One page type for every browser engine, so the same test runs in Chrome, Edge, Firefox and
//! WebKit.
//!
//! [`crate::Tab`] (Chrome and Edge over DevTools) has the full API: network mocks, traces,
//! scans, the fake clock, emulation, PDFs. [`crate::firefox::FirefoxTab`] and
//! [`crate::webkit::WebKitTab`] have the core of it.
//! [`AnyPage`] is that core, the same calls on either, with web-first assertions through
//! [`AnyPage::expect`]. Reach the engine's own type with [`AnyPage::chrome`] or
//! [`AnyPage::firefox`] for anything else.
//!
//! ```no_run
//! # async fn demo(page: pneumatic::AnyPage) -> anyhow::Result<()> {
//! page.goto("http://127.0.0.1:8099/login").await?;
//! page.fill("label=Username", "qa.user").await?;
//! page.click("role=button[name=Sign in]").await?;
//! page.expect("#welcome").to_contain_text("qa.user").await?;
//! page.expect_page().to_have_url(regex::Regex::new("/home$")?).await?;
//! # Ok(()) }
//! ```

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, bail};
use serde_json::Value;

use crate::blazor::{BlazorState, BlazorWait};
use crate::expect::{Cond, DEFAULT_TIMEOUT, TextMatch, check, poll};
use crate::firefox::FirefoxTab;
use crate::tab::{State, Tab};
use crate::webkit::WebKitTab;

/// A page in any engine. Cheap to clone.
#[derive(Clone)]
pub enum AnyPage {
    Chrome(Arc<Tab>),
    Firefox(Arc<FirefoxTab>),
    WebKit(Arc<WebKitTab>),
}

impl From<Arc<WebKitTab>> for AnyPage {
    fn from(t: Arc<WebKitTab>) -> Self {
        AnyPage::WebKit(t)
    }
}
impl From<Arc<Tab>> for AnyPage {
    fn from(t: Arc<Tab>) -> Self {
        AnyPage::Chrome(t)
    }
}
impl From<Arc<FirefoxTab>> for AnyPage {
    fn from(t: Arc<FirefoxTab>) -> Self {
        AnyPage::Firefox(t)
    }
}

macro_rules! both {
    ($self:ident, $t:ident => $e:expr) => {
        match $self {
            AnyPage::Chrome($t) => $e,
            AnyPage::Firefox($t) => $e,
            AnyPage::WebKit($t) => $e,
        }
    };
}

impl AnyPage {
    /// `chromium` (Chrome, Edge), `firefox` or `webkit`.
    pub fn engine(&self) -> &'static str {
        match self {
            AnyPage::Chrome(_) => "chromium",
            AnyPage::Firefox(_) => "firefox",
            AnyPage::WebKit(_) => "webkit",
        }
    }
    /// The Chrome or Edge tab, for the DevTools-only API (mocks, traces, scans...).
    pub fn chrome(&self) -> Option<&Arc<Tab>> {
        match self {
            AnyPage::Chrome(t) => Some(t),
            _ => None,
        }
    }
    pub fn firefox(&self) -> Option<&Arc<FirefoxTab>> {
        match self {
            AnyPage::Firefox(t) => Some(t),
            _ => None,
        }
    }
    pub fn webkit(&self) -> Option<&Arc<WebKitTab>> {
        match self {
            AnyPage::WebKit(t) => Some(t),
            _ => None,
        }
    }
    /// The Chrome or Edge tab, or an error naming the engine for a Chrome-only step.
    pub fn require_chrome(&self, what: &str) -> Result<&Arc<Tab>> {
        match self {
            AnyPage::Chrome(t) => Ok(t),
            other => bail!(
                "{what} needs Chrome or Edge (DevTools); this page runs in {}",
                other.engine()
            ),
        }
    }

    pub async fn goto(&self, url: &str) -> Result<()> {
        both!(self, t => t.goto(url).await)
    }
    pub async fn reload(&self) -> Result<()> {
        both!(self, t => t.reload().await)
    }
    pub async fn back(&self) -> Result<()> {
        both!(self, t => t.back().await)
    }
    pub async fn forward(&self) -> Result<()> {
        both!(self, t => t.forward().await)
    }
    pub async fn url(&self) -> Result<String> {
        both!(self, t => t.url().await)
    }
    pub async fn title(&self) -> Result<String> {
        both!(self, t => t.title().await)
    }
    pub async fn evaluate(&self, expression: &str) -> Result<Value> {
        both!(self, t => t.evaluate(expression).await)
    }
    pub async fn wait_for_function(&self, expression: &str) -> Result<Value> {
        both!(self, t => t.wait_for_function(expression).await)
    }
    pub async fn wait_for(&self, selector: &str, state: State) -> Result<Value> {
        both!(self, t => t.wait_for(selector, state).await)
    }
    pub async fn click(&self, selector: &str) -> Result<()> {
        both!(self, t => t.click(selector).await)
    }
    pub async fn dblclick(&self, selector: &str) -> Result<()> {
        both!(self, t => t.dblclick(selector).await)
    }
    pub async fn hover(&self, selector: &str) -> Result<()> {
        match self {
            AnyPage::Chrome(t) => t.hover(selector, None).await,
            AnyPage::Firefox(t) => t.hover(selector).await,
            AnyPage::WebKit(t) => t.hover(selector).await,
        }
    }
    pub async fn fill(&self, selector: &str, text: &str) -> Result<()> {
        both!(self, t => t.fill(selector, text).await)
    }
    pub async fn type_text(&self, selector: &str, text: &str, delay: Duration) -> Result<()> {
        both!(self, t => t.type_text(selector, text, delay).await)
    }
    pub async fn press(&self, combo: &str) -> Result<()> {
        both!(self, t => t.press(combo).await)
    }
    pub async fn press_on(&self, selector: &str, combo: &str) -> Result<()> {
        both!(self, t => t.press_on(selector, combo).await)
    }
    pub async fn select_option(&self, selector: &str, values: &[&str]) -> Result<()> {
        both!(self, t => t.select_option(selector, values).await)
    }
    pub async fn set_checked(&self, selector: &str, checked: bool) -> Result<()> {
        both!(self, t => t.set_checked(selector, checked).await)
    }
    pub async fn text(&self, selector: &str) -> Result<String> {
        both!(self, t => t.text(selector).await)
    }
    pub async fn input_value(&self, selector: &str) -> Result<String> {
        both!(self, t => t.input_value(selector).await)
    }
    pub async fn attribute(&self, selector: &str, name: &str) -> Result<Option<String>> {
        both!(self, t => t.attribute(selector, name).await)
    }
    /// Matches of `selector` right now (no waiting).
    pub async fn count(&self, selector: &str) -> Result<usize> {
        match self {
            AnyPage::Chrome(t) => t.count(selector).await,
            other => {
                let p = other.probe(selector, None).await?;
                Ok(p.get("count").and_then(Value::as_u64).unwrap_or(0) as usize)
            }
        }
    }
    /// Is the first match visible right now (no waiting)?
    pub async fn is_visible(&self, selector: &str) -> Result<bool> {
        match self {
            AnyPage::Chrome(t) => t.is_visible(selector).await,
            other => Ok(check(&Cond::Visible, &other.probe(selector, None).await?).0),
        }
    }
    /// PNG bytes.
    pub async fn screenshot(&self, full_page: bool) -> Result<Vec<u8>> {
        both!(self, t => t.screenshot(full_page).await)
    }
    /// Wait for Blazor before every action (see [`BlazorWait`]); `None` turns it off.
    pub fn set_blazor_wait(&self, w: Option<BlazorWait>) {
        both!(self, t => t.set_blazor_wait(w))
    }
    pub async fn wait_for_blazor(&self, o: &BlazorWait) -> Result<BlazorState> {
        both!(self, t => t.wait_for_blazor(o).await)
    }

    async fn probe(&self, selector: &str, attr: Option<&str>) -> Result<Value> {
        both!(self, t => t.probe(selector, attr).await)
    }

    /// Web-first assertions on `selector`, retried until they hold (5 s by default).
    pub fn expect(&self, selector: &str) -> AnyAssertions<'_> {
        AnyAssertions {
            page: self,
            selector: selector.to_string(),
            negate: false,
            timeout: DEFAULT_TIMEOUT,
            message: None,
        }
    }
    /// Assertions on the page's URL and title.
    pub fn expect_page(&self) -> AnyPageAssertions<'_> {
        AnyPageAssertions {
            page: self,
            negate: false,
            timeout: DEFAULT_TIMEOUT,
        }
    }
}

/// [`AnyPage::expect`]: the same conditions and messages as [`crate::expect`].
pub struct AnyAssertions<'a> {
    page: &'a AnyPage,
    selector: String,
    negate: bool,
    timeout: Duration,
    message: Option<String>,
}

impl AnyAssertions<'_> {
    #[allow(clippy::should_implement_trait)] // Playwright's name
    pub fn not(mut self) -> Self {
        self.negate = !self.negate;
        self
    }
    pub fn timeout(mut self, t: Duration) -> Self {
        self.timeout = t;
        self
    }
    pub fn message(mut self, m: impl Into<String>) -> Self {
        self.message = Some(m.into());
        self
    }

    /// Wait until `cond` holds (or does not, after `.not()`).
    pub async fn to(self, cond: Cond) -> Result<()> {
        if let AnyPage::Chrome(tab) = self.page {
            let mut e = crate::expect::expect(tab, &self.selector).timeout(self.timeout);
            if self.negate {
                e = e.not();
            }
            if let Some(m) = self.message {
                e = e.message(m);
            }
            return e.to(cond).await;
        }
        let page = self.page;
        let sel = self.selector.clone();
        let attr = cond.attr().map(String::from);
        let negate = self.negate;
        let r = poll(
            self.timeout,
            || {
                let sel = sel.clone();
                let attr = attr.clone();
                async move { page.probe(&sel, attr.as_deref()).await }
            },
            |r| match r {
                Ok(p) => check(&cond, p).0 != negate,
                Err(e) => crate::liveness::is_final(e),
            },
        )
        .await;
        match r {
            Ok(Err(e)) => Err(e),
            Ok(_) => Ok(()),
            Err((last, _)) => {
                let actual = match &last {
                    Ok(p) => check(&cond, p).1,
                    Err(e) => format!("error: {e}"),
                };
                let lead = self.message.map(|m| format!("{m}\n")).unwrap_or_default();
                bail!(
                    "{lead}expect(`{}`){} {} failed after {}ms ({})\n  actual: {actual}",
                    self.selector,
                    if negate { ".not" } else { "" },
                    cond.name(),
                    self.timeout.as_millis(),
                    page.engine()
                )
            }
        }
    }

    pub async fn to_be_attached(self) -> Result<()> {
        self.to(Cond::Attached).await
    }
    pub async fn to_be_visible(self) -> Result<()> {
        self.to(Cond::Visible).await
    }
    pub async fn to_be_hidden(self) -> Result<()> {
        self.to(Cond::Hidden).await
    }
    pub async fn to_be_enabled(self) -> Result<()> {
        self.to(Cond::Enabled).await
    }
    pub async fn to_be_disabled(self) -> Result<()> {
        self.to(Cond::Disabled).await
    }
    pub async fn to_be_editable(self) -> Result<()> {
        self.to(Cond::Editable).await
    }
    pub async fn to_be_checked(self) -> Result<()> {
        self.to(Cond::Checked).await
    }
    pub async fn to_be_focused(self) -> Result<()> {
        self.to(Cond::Focused).await
    }
    pub async fn to_be_empty(self) -> Result<()> {
        self.to(Cond::Empty).await
    }
    pub async fn to_have_text(self, t: impl Into<TextMatch>) -> Result<()> {
        self.to(Cond::Text(t.into())).await
    }
    pub async fn to_contain_text(self, t: impl Into<TextMatch>) -> Result<()> {
        self.to(Cond::ContainsText(t.into())).await
    }
    pub async fn to_have_texts<T: Into<TextMatch>>(
        self,
        t: impl IntoIterator<Item = T>,
    ) -> Result<()> {
        self.to(Cond::Texts(t.into_iter().map(Into::into).collect()))
            .await
    }
    pub async fn to_have_value(self, t: impl Into<TextMatch>) -> Result<()> {
        self.to(Cond::Value(t.into())).await
    }
    pub async fn to_have_count(self, n: usize) -> Result<()> {
        self.to(Cond::Count(n)).await
    }
    pub async fn to_have_attribute(self, name: &str, t: impl Into<TextMatch>) -> Result<()> {
        self.to(Cond::Attribute(name.to_string(), t.into())).await
    }
    pub async fn to_have_class(self, t: impl Into<TextMatch>) -> Result<()> {
        self.to(Cond::Class(t.into())).await
    }
    pub async fn to_contain_class(self, class: &str) -> Result<()> {
        self.to(Cond::ContainsClass(class.to_string())).await
    }
}

/// [`AnyPage::expect_page`].
pub struct AnyPageAssertions<'a> {
    page: &'a AnyPage,
    negate: bool,
    timeout: Duration,
}

impl AnyPageAssertions<'_> {
    #[allow(clippy::should_implement_trait)] // Playwright's name
    pub fn not(mut self) -> Self {
        self.negate = !self.negate;
        self
    }
    pub fn timeout(mut self, t: Duration) -> Self {
        self.timeout = t;
        self
    }
    pub async fn to_have_url(self, t: impl Into<TextMatch>) -> Result<()> {
        let page = self.page;
        self.check("URL", t.into(), || page.url()).await
    }
    pub async fn to_have_title(self, t: impl Into<TextMatch>) -> Result<()> {
        let page = self.page;
        self.check("title", t.into(), || page.title()).await
    }

    async fn check<F, Fut>(self, what: &str, t: TextMatch, read: F) -> Result<()>
    where
        F: Fn() -> Fut,
        Fut: std::future::Future<Output = Result<String>>,
    {
        let negate = self.negate;
        let r = poll(self.timeout, &read, |r| match r {
            Ok(a) => t.matches_raw(a) != negate,
            Err(e) => crate::liveness::is_final(e),
        })
        .await;
        match r {
            Ok(Err(e)) => Err(e),
            Ok(_) => Ok(()),
            Err((last, _)) => bail!(
                "expect(page){} to have {what} {} failed after {}ms ({})\n  actual: {}",
                if negate { ".not" } else { "" },
                t.describe(),
                self.timeout.as_millis(),
                self.page.engine(),
                match last {
                    Ok(a) => format!("{a:?}"),
                    Err(e) => format!("error: {e}"),
                }
            ),
        }
    }
}
