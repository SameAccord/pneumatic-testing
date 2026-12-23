//! Web-first assertions, like Playwright's `expect(locator)`: each one re-reads the page until
//! the condition holds or the timeout (5 s by default) runs out, so tests do not need sleeps.
//!
//! ```no_run
//! # async fn demo(tab: &pneumatic::Tab) -> anyhow::Result<()> {
//! use pneumatic::expect::{expect, expect_page};
//! expect(tab, "#status").to_have_text("Saved").await?;
//! expect(tab, "role=button[name=\"Delete\"]").not().to_be_visible().await?;
//! expect(tab, ".row").to_have_count(3).await?;
//! expect_page(tab).to_have_url(regex::Regex::new("/records/\\d+$")?).await?;
//! # Ok(()) }
//! ```
//!
//! The matching rules are plain functions over the page probe ([`check`]), so they are unit
//! tested without a browser.

use std::future::Future;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use regex::Regex;
use serde_json::Value;

use crate::tab::Tab;

/// Playwright's default `expect` timeout.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);
const POLL_MS: [u64; 5] = [0, 100, 250, 500, 1000];

/// How a text is compared. A `&str` means an exact match after whitespace is collapsed
/// (Playwright's rule); use [`TextMatch::contains`] or a [`Regex`] for looser checks.
#[derive(Debug, Clone)]
pub enum TextMatch {
    Exact(String),
    Contains(String),
    Regex(Regex),
}

impl TextMatch {
    pub fn contains(s: impl Into<String>) -> Self {
        TextMatch::Contains(s.into())
    }
    pub fn regex(re: &str) -> Result<Self> {
        Ok(TextMatch::Regex(Regex::new(re)?))
    }
    pub fn matches(&self, actual: &str) -> bool {
        match self {
            TextMatch::Exact(e) => normalize(actual) == normalize(e),
            TextMatch::Contains(e) => normalize(actual).contains(&normalize(e)),
            TextMatch::Regex(r) => r.is_match(actual),
        }
    }
    /// Same as [`TextMatch::matches`] but without collapsing whitespace (values, URLs,
    /// attributes are compared as they are).
    pub fn matches_raw(&self, actual: &str) -> bool {
        match self {
            TextMatch::Exact(e) => actual == e,
            TextMatch::Contains(e) => actual.contains(e.as_str()),
            TextMatch::Regex(r) => r.is_match(actual),
        }
    }
    /// How a failure shows the expected text: `"Saved"`, `containing "Save"`, `/^Sav/`.
    pub fn describe(&self) -> String {
        match self {
            TextMatch::Exact(e) => format!("{e:?}"),
            TextMatch::Contains(e) => format!("containing {e:?}"),
            TextMatch::Regex(r) => format!("matching /{}/", r.as_str()),
        }
    }
}

impl From<&str> for TextMatch {
    fn from(s: &str) -> Self {
        TextMatch::Exact(s.to_string())
    }
}
impl From<String> for TextMatch {
    fn from(s: String) -> Self {
        TextMatch::Exact(s)
    }
}
impl From<&String> for TextMatch {
    fn from(s: &String) -> Self {
        TextMatch::Exact(s.clone())
    }
}
impl From<Regex> for TextMatch {
    fn from(r: Regex) -> Self {
        TextMatch::Regex(r)
    }
}

fn normalize(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// One condition on a locator.
#[derive(Debug, Clone)]
pub enum Cond {
    Attached,
    Visible,
    /// not visible, or not in the page at all
    Hidden,
    Enabled,
    Disabled,
    Editable,
    Checked,
    Focused,
    /// no text (or an empty input)
    Empty,
    Text(TextMatch),
    /// substring match (a `TextMatch::Exact` given here is treated as "contains")
    ContainsText(TextMatch),
    /// the text of every match, in order
    Texts(Vec<TextMatch>),
    Value(TextMatch),
    /// selected values of a `<select multiple>`
    Values(Vec<TextMatch>),
    Count(usize),
    Attribute(String, TextMatch),
    /// the class attribute as a whole (`Exact`), or one class name (`Contains`)
    Class(TextMatch),
    /// the element has this class among others
    ContainsClass(String),
}

impl Cond {
    /// How a failure names the condition: `to have text "Saved"`.
    pub fn name(&self) -> String {
        match self {
            Cond::Attached => "to be attached".into(),
            Cond::Visible => "to be visible".into(),
            Cond::Hidden => "to be hidden".into(),
            Cond::Enabled => "to be enabled".into(),
            Cond::Disabled => "to be disabled".into(),
            Cond::Editable => "to be editable".into(),
            Cond::Checked => "to be checked".into(),
            Cond::Focused => "to be focused".into(),
            Cond::Empty => "to be empty".into(),
            Cond::Text(t) => format!("to have text {}", t.describe()),
            Cond::ContainsText(t) => format!("to contain text {}", t.describe()),
            Cond::Texts(t) => format!(
                "to have texts [{}]",
                t.iter()
                    .map(|x| x.describe())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Cond::Value(t) => format!("to have value {}", t.describe()),
            Cond::Values(t) => format!(
                "to have values [{}]",
                t.iter()
                    .map(|x| x.describe())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Cond::Count(n) => format!("to have count {n}"),
            Cond::Attribute(a, t) => format!("to have attribute {a}={}", t.describe()),
            Cond::Class(t) => format!("to have class {}", t.describe()),
            Cond::ContainsClass(c) => format!("to contain class {c:?}"),
        }
    }

    /// The attribute the probe must read, if any.
    pub fn attr(&self) -> Option<&str> {
        match self {
            Cond::Attribute(a, _) => Some(a),
            _ => None,
        }
    }
}

fn b(v: &Value, k: &str) -> bool {
    v.get(k).and_then(Value::as_bool).unwrap_or(false)
}
fn s<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str)
}
fn strs(v: &Value, k: &str) -> Vec<String> {
    v.get(k)
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|x| x.as_str().unwrap_or("").to_string())
                .collect()
        })
        .unwrap_or_default()
}

/// Does the probe satisfy `cond`? Returns `(passed, what was actually there)`.
pub fn check(cond: &Cond, probe: &Value) -> (bool, String) {
    let attached = b(probe, "attached");
    let count = probe.get("count").and_then(Value::as_u64).unwrap_or(0) as usize;
    let missing = || (false, "no element matches".to_string());
    match cond {
        Cond::Count(n) => (count == *n, format!("{count} element(s)")),
        Cond::Hidden => {
            let vis = attached && b(probe, "visible");
            (!vis, if vis { "visible" } else { "hidden" }.into())
        }
        Cond::Texts(want) => {
            let got = strs(probe, "texts");
            let ok = got.len() == want.len() && want.iter().zip(&got).all(|(w, g)| w.matches(g));
            (ok, format!("{got:?}"))
        }
        _ if !attached => missing(),
        Cond::Attached => (true, "attached".into()),
        Cond::Visible => {
            let v = b(probe, "visible");
            (v, if v { "visible" } else { "hidden" }.into())
        }
        Cond::Enabled => {
            let v = b(probe, "enabled");
            (v, if v { "enabled" } else { "disabled" }.into())
        }
        Cond::Disabled => {
            let v = b(probe, "enabled");
            (!v, if v { "enabled" } else { "disabled" }.into())
        }
        Cond::Editable => {
            let v = b(probe, "editable");
            (v, if v { "editable" } else { "not editable" }.into())
        }
        Cond::Checked => {
            let v = b(probe, "checked");
            (v, if v { "checked" } else { "unchecked" }.into())
        }
        Cond::Focused => {
            let v = b(probe, "focused");
            (v, if v { "focused" } else { "not focused" }.into())
        }
        Cond::Empty => {
            let text = s(probe, "text").unwrap_or("");
            let value = s(probe, "value").unwrap_or("");
            let empty = text.trim().is_empty() && value.is_empty();
            (empty, format!("text {text:?}, value {value:?}"))
        }
        Cond::Text(t) => {
            let a = s(probe, "text").unwrap_or("");
            (t.matches(a), format!("{a:?}"))
        }
        Cond::ContainsText(t) => {
            let a = s(probe, "text").unwrap_or("");
            let ok = match t {
                TextMatch::Exact(e) => TextMatch::Contains(e.clone()).matches(a),
                other => other.matches(a),
            };
            (ok, format!("{a:?}"))
        }
        Cond::Value(t) => match s(probe, "value") {
            Some(a) => (t.matches_raw(a), format!("{a:?}")),
            None => (false, "element has no value".into()),
        },
        Cond::Values(want) => {
            let got = strs(probe, "values");
            let ok =
                got.len() == want.len() && want.iter().zip(&got).all(|(w, g)| w.matches_raw(g));
            (ok, format!("{got:?}"))
        }
        Cond::Attribute(_, t) => match s(probe, "attr") {
            Some(a) => (t.matches_raw(a), format!("{a:?}")),
            None => (false, "attribute not set".into()),
        },
        Cond::Class(t) => {
            let classes = strs(probe, "classes");
            let joined = classes.join(" ");
            let ok = match t {
                TextMatch::Exact(e) => normalize(e) == joined,
                TextMatch::Contains(c) => classes.iter().any(|x| x == c),
                TextMatch::Regex(r) => r.is_match(&joined),
            };
            (ok, format!("{joined:?}"))
        }
        Cond::ContainsClass(c) => {
            let classes = strs(probe, "classes");
            (
                classes.iter().any(|x| x == c),
                format!("{:?}", classes.join(" ")),
            )
        }
    }
}

/// Call `probe` until `pass(result)` holds, or fail after `timeout` with the last reading.
pub async fn poll<T, F, Fut, P>(
    timeout: Duration,
    mut probe: F,
    mut pass: P,
) -> Result<T, (T, bool)>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = T>,
    P: FnMut(&T) -> bool,
{
    let start = Instant::now();
    let mut i = 0;
    loop {
        let r = probe().await;
        if pass(&r) {
            return Ok(r);
        }
        if start.elapsed() >= timeout {
            return Err((r, true));
        }
        let wait = Duration::from_millis(POLL_MS[i.min(POLL_MS.len() - 1)]);
        let left = timeout.saturating_sub(start.elapsed());
        tokio::time::sleep(wait.min(left)).await;
        i += 1;
    }
}

/// `expect(locator)`: assertions on what a selector matches.
pub struct LocatorAssertions<'a> {
    tab: &'a Tab,
    selector: String,
    negate: bool,
    timeout: Duration,
    message: Option<String>,
}

/// Start an assertion on `selector` in `tab`. Any selector the actions take works, including
/// `role=`, `label=`, `text=` and chains (`.card >> text=Save`).
pub fn expect<'a>(tab: &'a Tab, selector: &str) -> LocatorAssertions<'a> {
    LocatorAssertions {
        tab,
        selector: selector.to_string(),
        negate: false,
        timeout: DEFAULT_TIMEOUT,
        message: None,
    }
}

impl<'a> LocatorAssertions<'a> {
    /// Expect the opposite (`expect(..).not().to_be_visible()`).
    #[allow(clippy::should_implement_trait)] // Playwright's name
    pub fn not(mut self) -> Self {
        self.negate = !self.negate;
        self
    }
    pub fn timeout(mut self, t: Duration) -> Self {
        self.timeout = t;
        self
    }
    /// A message to put in front of the failure, like Playwright's `expect(x, "message")`.
    pub fn message(mut self, m: impl Into<String>) -> Self {
        self.message = Some(m.into());
        self
    }

    /// Wait until `cond` holds (or does not, after `.not()`).
    pub async fn to(self, cond: Cond) -> Result<()> {
        // an `ocr=` selector that cannot work fails now instead of after the whole timeout
        if let Some(sel) = crate::ocr::OcrSelector::parse(&self.selector) {
            sel?;
            crate::ocr::check_available(None)?;
        }
        let tab = self.tab;
        let _busy = tab.begin_busy("expect", &self.selector);
        let sel = self.selector.clone();
        let attr = cond.attr().map(String::from);
        let negate = self.negate;
        let r = poll(
            self.timeout,
            || {
                let sel = sel.clone();
                let attr = attr.clone();
                async move { tab.probe(&sel, attr.as_deref()).await }
            },
            |r| match r {
                Ok(p) => check(&cond, p).0 != negate,
                // the tab crashed or closed: stop now, there is nothing left to wait for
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
                let lead = self
                    .message
                    .as_ref()
                    .map(|m| format!("{m}\n"))
                    .unwrap_or_default();
                let msg = format!(
                    "{lead}expect(`{}`){} {} failed after {}ms\n  actual: {actual}",
                    self.selector,
                    if negate { ".not" } else { "" },
                    cond.name(),
                    self.timeout.as_millis()
                );
                Err(tab.timeout_error("expect", &self.selector, msg, None).await)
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
    /// The text of every match, in order (Playwright's `to_have_text([...])`).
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
    pub async fn to_have_values<T: Into<TextMatch>>(
        self,
        t: impl IntoIterator<Item = T>,
    ) -> Result<()> {
        self.to(Cond::Values(t.into_iter().map(Into::into).collect()))
            .await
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

    /// Compare a screenshot of the first match with a saved baseline; see [`crate::visual`].
    pub async fn to_have_screenshot(
        self,
        name: &str,
        opts: &crate::visual::ScreenshotOptions,
    ) -> Result<()> {
        crate::visual::assert_element_screenshot(self.tab, &self.selector, name, opts).await
    }

    /// The accessibility tree under the first match contains `expected`, an outline in the
    /// format [`Tab::aria_snapshot`] prints (Playwright's `to_match_aria_snapshot`). Partial:
    /// left-out names, states and children are not checked, and `/regex/` names match a
    /// pattern; see [`crate::aria`]. A failure shows a diff.
    pub async fn to_match_aria_snapshot(self, expected: &str) -> Result<()> {
        crate::aria::expect_aria(
            self.tab,
            &self.selector,
            self.negate,
            self.timeout,
            self.message.as_deref(),
            crate::aria::Expected::Inline(expected),
        )
        .await
    }

    /// [`LocatorAssertions::to_match_aria_snapshot`] with the expected outline kept in
    /// `<snapshot dir>/<name>.aria.yml`: written on the first run (which fails) and with
    /// `PNEUMATIC_UPDATE_SNAPSHOTS=1` / `--update-snapshots`, as screenshot baselines are.
    pub async fn to_match_aria_snapshot_file(
        self,
        name: &str,
        opts: &crate::aria::AriaSnapshotOptions,
    ) -> Result<()> {
        crate::aria::expect_aria(
            self.tab,
            &self.selector,
            self.negate,
            self.timeout,
            self.message.as_deref(),
            crate::aria::Expected::File(name, opts),
        )
        .await
    }
}

/// `expect(page)`: assertions on the URL and title.
pub struct PageAssertions<'a> {
    tab: &'a Tab,
    negate: bool,
    timeout: Duration,
}

pub fn expect_page(tab: &Tab) -> PageAssertions<'_> {
    PageAssertions {
        tab,
        negate: false,
        timeout: DEFAULT_TIMEOUT,
    }
}

impl<'a> PageAssertions<'a> {
    #[allow(clippy::should_implement_trait)] // Playwright's name
    pub fn not(mut self) -> Self {
        self.negate = !self.negate;
        self
    }
    pub fn timeout(mut self, t: Duration) -> Self {
        self.timeout = t;
        self
    }

    async fn check_str<F, Fut>(self, what: &str, t: TextMatch, read: F) -> Result<()>
    where
        F: Fn() -> Fut,
        Fut: Future<Output = Result<String>>,
    {
        let _busy = self.tab.begin_busy("expect_page", what);
        let negate = self.negate;
        let r = poll(self.timeout, &read, |r| match r {
            Ok(a) => t.matches_raw(a) != negate,
            Err(e) => crate::liveness::is_final(e),
        })
        .await;
        match r {
            Ok(Err(e)) => Err(e),
            Ok(_) => Ok(()),
            Err((last, _)) => {
                let msg = format!(
                    "expect(page){} to have {what} {} failed after {}ms\n  actual: {}",
                    if negate { ".not" } else { "" },
                    t.describe(),
                    self.timeout.as_millis(),
                    match last {
                        Ok(a) => format!("{a:?}"),
                        Err(e) => format!("error: {e}"),
                    }
                );
                Err(self.tab.timeout_error("expect_page", what, msg, None).await)
            }
        }
    }

    pub async fn to_have_url(self, t: impl Into<TextMatch>) -> Result<()> {
        let tab = self.tab;
        self.check_str("URL", t.into(), || tab.url()).await
    }
    pub async fn to_have_title(self, t: impl Into<TextMatch>) -> Result<()> {
        let tab = self.tab;
        self.check_str("title", t.into(), || tab.title()).await
    }

    /// Compare a screenshot of the page with a saved baseline; see [`crate::visual`].
    pub async fn to_have_screenshot(
        self,
        name: &str,
        opts: &crate::visual::ScreenshotOptions,
    ) -> Result<()> {
        crate::visual::assert_page_screenshot(self.tab, name, opts).await
    }
}

/// `expect(column)`: assertions on every cell of a table or grid column. `selector` is the
/// table, grid or list; `col` is a header name or a 1-based index (`None` reads every match of
/// the selector as one column). The column is re-read until the check passes or time runs out.
///
/// ```no_run
/// # async fn demo(tab: &pneumatic::Tab) -> anyhow::Result<()> {
/// use pneumatic::expect::expect_column;
/// expect_column(tab, "#orders", "Date").to_match_format("date:MM/DD/YYYY").await?;
/// expect_column(tab, "#orders", "Total").to_match_format("currency:$:2").await?;
/// expect_column(tab, "#orders", "Name").to_be_sorted("asc natural").await?;
/// # Ok(()) }
/// ```
pub struct ColumnAssertions<'a> {
    tab: &'a Tab,
    selector: String,
    col: Option<String>,
    timeout: Duration,
    message: Option<String>,
}

/// Start an assertion on one column of the table or grid at `selector`.
pub fn expect_column<'a>(tab: &'a Tab, selector: &str, col: &str) -> ColumnAssertions<'a> {
    ColumnAssertions {
        tab,
        selector: selector.to_string(),
        col: if col.is_empty() {
            None
        } else {
            Some(col.to_string())
        },
        timeout: DEFAULT_TIMEOUT,
        message: None,
    }
}

impl<'a> ColumnAssertions<'a> {
    pub fn timeout(mut self, t: Duration) -> Self {
        self.timeout = t;
        self
    }
    pub fn message(mut self, m: impl Into<String>) -> Self {
        self.message = Some(m.into());
        self
    }

    fn lead(&self) -> String {
        self.message
            .as_ref()
            .map(|m| format!("{m}\n"))
            .unwrap_or_default()
    }

    async fn run<T, F>(&self, check: F) -> Result<T, (Result<T>, ())>
    where
        F: Fn(&crate::format::ColumnData) -> T,
        T: Okish,
    {
        let tab = self.tab;
        let _busy = tab.begin_busy("expect_column", &self.selector);
        let sel = self.selector.clone();
        let col = self.col.clone();
        let r = poll(
            self.timeout,
            || {
                let sel = sel.clone();
                let col = col.clone();
                let check = &check;
                async move { tab.column(&sel, col.as_deref()).await.map(|c| check(&c)) }
            },
            |r| match r {
                Ok(v) => v.passed(),
                Err(e) => crate::liveness::is_final(e),
            },
        )
        .await;
        match r {
            Ok(Err(e)) => Err((Err(e), ())),
            Ok(v) => Ok(v.expect("passed")),
            Err((last, _)) => Err((last, ())),
        }
    }

    /// Every cell matches `rule` (a [`crate::format::FormatRule`] or a spec such as
    /// `"date:MM/DD/YYYY"`, `"decimal:2"`, `"currency:$:2"`, `"phone"`), and the column is
    /// consistent. The failure lists the first rows that break it.
    pub async fn to_match_format(self, rule: impl IntoRule) -> Result<()> {
        let rule = rule.into_rule()?;
        let name = self.name();
        let r = self
            .run(|c| crate::format::check_column(&name, &rule, &c.cells))
            .await;
        match r {
            Ok(_) => Ok(()),
            Err((Ok(rep), _)) => bail!(
                "{}expect_column(`{name}`).to_match_format({}) failed after {}ms\n{}",
                self.lead(),
                rule.describe(),
                self.timeout.as_millis(),
                rep.summary(10)
            ),
            Err((Err(e), _)) => bail!("{}expect_column(`{name}`): {e}", self.lead()),
        }
    }

    /// The column is sorted as `spec` says (`"asc"`, `"desc numeric"`,
    /// `"asc date:MM/DD/YYYY nulls-last"`, ...). The failure names the first rows out of order.
    pub async fn to_be_sorted(self, spec: impl IntoSort) -> Result<()> {
        let spec = spec.into_sort()?;
        let name = self.name();
        let r = self
            .run(|c| crate::sorting::check_sorted(&name, &spec, &c.cells))
            .await;
        match r {
            Ok(_) => Ok(()),
            Err((Ok(rep), _)) => bail!(
                "{}expect_column(`{name}`).to_be_sorted({}) failed after {}ms\n{}",
                self.lead(),
                spec.describe(),
                self.timeout.as_millis(),
                rep.summary(5)
            ),
            Err((Err(e), _)) => bail!("{}expect_column(`{name}`): {e}", self.lead()),
        }
    }

    /// The column holds exactly `expected`, in order. With `numeric`, 12.7 and 12.70 count as
    /// the same value, so only real value differences (12.7 vs 12.07) fail; without it the text
    /// must match too, so a formatting difference fails as well.
    pub async fn to_have_values<S: AsRef<str>>(self, expected: &[S], numeric: bool) -> Result<()> {
        let expected: Vec<String> = expected.iter().map(|s| s.as_ref().to_string()).collect();
        let name = self.name();
        let r = self
            .run(|c| crate::format::compare_column(&name, &c.cells, &expected, numeric))
            .await;
        match r {
            Ok(_) => Ok(()),
            Err((Ok(rep), _)) => bail!(
                "{}expect_column(`{name}`).to_have_values failed after {}ms\n{}",
                self.lead(),
                self.timeout.as_millis(),
                rep.summary(10)
            ),
            Err((Err(e), _)) => bail!("{}expect_column(`{name}`): {e}", self.lead()),
        }
    }

    fn name(&self) -> String {
        match &self.col {
            Some(c) => format!("{} column {c}", self.selector),
            None => self.selector.clone(),
        }
    }
}

/// A check result that can say whether it passed.
pub trait Okish {
    fn passed(&self) -> bool;
}
impl Okish for crate::format::ColumnReport {
    fn passed(&self) -> bool {
        self.ok()
    }
}
impl Okish for crate::sorting::SortReport {
    fn passed(&self) -> bool {
        self.ok()
    }
}

/// Anything that names a format rule: a rule, or a spec string.
pub trait IntoRule {
    fn into_rule(self) -> Result<crate::format::FormatRule>;
}
impl IntoRule for crate::format::FormatRule {
    fn into_rule(self) -> Result<crate::format::FormatRule> {
        Ok(self)
    }
}
impl IntoRule for &str {
    fn into_rule(self) -> Result<crate::format::FormatRule> {
        crate::format::FormatRule::parse(self)
    }
}

/// Anything that names a sort order: a spec, or a spec string.
pub trait IntoSort {
    fn into_sort(self) -> Result<crate::sorting::SortSpec>;
}
impl IntoSort for crate::sorting::SortSpec {
    fn into_sort(self) -> Result<crate::sorting::SortSpec> {
        Ok(self)
    }
}
impl IntoSort for &str {
    fn into_sort(self) -> Result<crate::sorting::SortSpec> {
        crate::sorting::SortSpec::parse(self)
    }
}

/// `expect(pdf)`: assertions on a PDF read with [`crate::pdf::read`].
#[cfg(feature = "pdf")]
pub struct PdfAssertions<'a> {
    pdf: &'a crate::pdf::Pdf,
    negate: bool,
}

#[cfg(feature = "pdf")]
pub fn expect_pdf(pdf: &crate::pdf::Pdf) -> PdfAssertions<'_> {
    PdfAssertions { pdf, negate: false }
}

#[cfg(feature = "pdf")]
impl<'a> PdfAssertions<'a> {
    #[allow(clippy::should_implement_trait)] // Playwright's name
    pub fn not(mut self) -> Self {
        self.negate = !self.negate;
        self
    }

    /// The PDF's text contains `needle` (whitespace collapsed, case kept).
    pub fn to_contain_text(&self, needle: &str) -> Result<()> {
        if self.pdf.contains_text(needle) != self.negate {
            return Ok(());
        }
        let mut sample: String = self.pdf.text().chars().take(400).collect();
        if sample.is_empty() {
            sample = if !self.pdf.looks_scanned().is_empty() {
                "(no text: the PDF looks scanned; reading it needs OCR)".into()
            } else {
                "(no text found)".into()
            };
        }
        bail!(
            "expect(pdf){}.to_contain_text({needle:?}) failed\n  text starts: {sample}",
            if self.negate { ".not" } else { "" }
        )
    }

    /// The PDF's label/value pairs and tables match what the page shows now. The page side is
    /// read once with [`crate::inventory::capture`]; the failure lists each difference and says
    /// whether it is a value difference or only a formatting one.
    pub async fn to_match_page(
        &self,
        tab: &Tab,
        opts: &crate::pdf::CompareOptions,
    ) -> Result<crate::pdf::PdfCompare> {
        let inv = crate::inventory::capture(tab).await?;
        let cmp = crate::pdf::compare_with_page(self.pdf, &inv, opts);
        if cmp.ok() != self.negate {
            return Ok(cmp);
        }
        bail!(
            "expect(pdf){}.to_match_page failed\n{}",
            if self.negate { ".not" } else { "" },
            cmp.summary(15)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn probe() -> Value {
        json!({
            "count": 2, "attached": true, "visible": true, "enabled": false, "editable": false,
            "checked": true, "focused": false, "text": "  Saved \n record ",
            "texts": ["Saved record", "Other"], "value": "42", "values": null,
            "attr": "submit", "classes": ["btn", "primary"]
        })
    }

    #[test]
    fn state_conditions() {
        let p = probe();
        assert!(check(&Cond::Visible, &p).0);
        assert!(!check(&Cond::Hidden, &p).0);
        assert!(check(&Cond::Disabled, &p).0);
        assert!(!check(&Cond::Enabled, &p).0);
        assert!(check(&Cond::Checked, &p).0);
        assert!(!check(&Cond::Focused, &p).0);
        assert!(check(&Cond::Count(2), &p).0);
        assert_eq!(check(&Cond::Count(3), &p).1, "2 element(s)");
    }

    #[test]
    fn missing_element() {
        let p = json!({"count": 0, "attached": false, "texts": []});
        assert!(check(&Cond::Hidden, &p).0, "absent counts as hidden");
        assert!(check(&Cond::Count(0), &p).0);
        let (ok, why) = check(&Cond::Visible, &p);
        assert!(!ok);
        assert_eq!(why, "no element matches");
        assert!(!check(&Cond::Text("x".into()), &p).0);
        assert!(check(&Cond::Texts(vec![]), &p).0);
    }

    #[test]
    fn text_rules_follow_playwright() {
        let p = probe();
        assert!(
            check(&Cond::Text("Saved record".into()), &p).0,
            "whitespace collapsed"
        );
        assert!(
            !check(&Cond::Text("Saved".into()), &p).0,
            "exact is the whole text"
        );
        assert!(check(&Cond::ContainsText("Saved".into()), &p).0);
        assert!(check(&Cond::Text(TextMatch::regex("^\\s*Saved").unwrap()), &p).0);
        assert!(
            check(
                &Cond::Texts(vec!["Saved record".into(), "Other".into()]),
                &p
            )
            .0
        );
        assert!(!check(&Cond::Texts(vec!["Saved record".into()]), &p).0);
    }

    #[test]
    fn value_attribute_class() {
        let p = probe();
        assert!(check(&Cond::Value("42".into()), &p).0);
        assert!(!check(&Cond::Value(" 42".into()), &p).0, "values are raw");
        assert!(check(&Cond::Attribute("type".into(), "submit".into()), &p).0);
        let p2 = json!({"count":1,"attached":true,"attr":null,"classes":[]});
        assert_eq!(
            check(&Cond::Attribute("type".into(), "x".into()), &p2).1,
            "attribute not set"
        );
        assert!(check(&Cond::Class("btn primary".into()), &p).0);
        assert!(!check(&Cond::Class("btn".into()), &p).0);
        assert!(check(&Cond::ContainsClass("primary".into()), &p).0);
        assert!(check(&Cond::Class(TextMatch::contains("btn")), &p).0);
    }

    #[test]
    fn empty() {
        let p = json!({"count":1,"attached":true,"text":"  ","value":""});
        assert!(check(&Cond::Empty, &p).0);
        let p = json!({"count":1,"attached":true,"text":"","value":"x"});
        assert!(!check(&Cond::Empty, &p).0);
    }

    #[tokio::test]
    async fn poll_retries_until_pass() {
        let mut n = 0;
        let r = poll(
            Duration::from_secs(2),
            || {
                n += 1;
                let v = n;
                async move { v }
            },
            |v| *v >= 3,
        )
        .await;
        assert_eq!(r.unwrap(), 3);
    }

    #[tokio::test]
    async fn poll_times_out_with_last_value() {
        let start = Instant::now();
        let r = poll(Duration::from_millis(150), || async { 7 }, |_| false).await;
        assert_eq!(r.unwrap_err().0, 7);
        assert!(start.elapsed() < Duration::from_millis(600));
    }
}
