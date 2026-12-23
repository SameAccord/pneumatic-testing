//! The steps on a real browser tab, and on the runner's test context.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Result, bail};
use pneumatic::{Tab, TextMatch, expect, expect_page};

use super::run::{Act, BoxFut, Expect, Host, ScriptPage};
use super::step::ClickKind;
use crate::TestContext;

/// Text that matches the words in any case and spacing.
fn loose(text: &str) -> Result<TextMatch> {
    let words: Vec<String> = text.split_whitespace().map(regex::escape).collect();
    TextMatch::regex(&format!("(?i){}", words.join(r"\s+")))
}

impl ScriptPage for Tab {
    fn timeout(&self) -> Duration {
        Tab::timeout(self)
    }
    fn goto<'a>(&'a self, url: &'a str) -> BoxFut<'a, ()> {
        Box::pin(Tab::goto(self, url))
    }
    fn back(&self) -> BoxFut<'_, ()> {
        Box::pin(Tab::back(self))
    }
    fn reload(&self) -> BoxFut<'_, ()> {
        Box::pin(Tab::reload(self))
    }
    fn count<'a>(&'a self, selector: &'a str) -> BoxFut<'a, usize> {
        Box::pin(Tab::count(self, selector))
    }
    fn texts<'a>(&'a self, selector: &'a str) -> BoxFut<'a, Vec<String>> {
        Box::pin(Tab::all_texts(self, selector))
    }
    fn read<'a>(&'a self, selector: &'a str, field: bool) -> BoxFut<'a, String> {
        Box::pin(async move {
            if field {
                self.input_value(selector).await
            } else {
                self.text(selector).await
            }
        })
    }
    fn act<'a>(&'a self, selector: &'a str, act: &'a Act) -> BoxFut<'a, ()> {
        Box::pin(async move {
            match act {
                Act::Click(ClickKind::Single) => self.click(selector).await,
                Act::Click(ClickKind::Double) => self.dblclick(selector).await,
                Act::Click(ClickKind::Right) => self.right_click(selector).await,
                Act::Hover => self.hover(selector, None).await,
                Act::Fill(t) => self.fill(selector, t).await,
                Act::Press(k) => self.press_on(selector, k).await,
                Act::Select(o) => {
                    // the option as written, else with a capital first letter ("nurse", "Nurse")
                    match self.select_option(selector, &[o.as_str()]).await {
                        Ok(()) => Ok(()),
                        Err(e) => {
                            let mut c = o.chars();
                            let cap: String = match c.next() {
                                Some(f) => f.to_uppercase().chain(c).collect(),
                                None => String::new(),
                            };
                            if cap != *o
                                && self.select_option(selector, &[cap.as_str()]).await.is_ok()
                            {
                                return Ok(());
                            }
                            Err(e)
                        }
                    }
                }
                Act::SetChecked(on) => self.set_checked(selector, *on).await,
                Act::Upload(p) => {
                    self.set_input_files(selector, std::slice::from_ref(p))
                        .await
                }
            }
        })
    }
    fn press<'a>(&'a self, key: &'a str) -> BoxFut<'a, ()> {
        Box::pin(Tab::press(self, key))
    }
    fn expect<'a>(
        &'a self,
        selector: Option<&'a str>,
        e: &'a Expect,
        negate: bool,
    ) -> BoxFut<'a, ()> {
        Box::pin(async move {
            let t = Tab::timeout(self);
            if let Some(sel) = selector {
                let mut a = expect(self, sel).timeout(t);
                if negate {
                    a = a.not();
                }
                return match e {
                    Expect::Text { text, exact: true } => a.to_have_text(text.as_str()).await,
                    Expect::Text { text, exact: false } => a.to_contain_text(loose(text)?).await,
                    Expect::FieldText(text) => a.to_have_value(loose(text)?).await,
                    Expect::Value(v) => a.to_have_value(v.as_str()).await,
                    Expect::Visible => a.to_be_visible().await,
                    Expect::Enabled => a.to_be_enabled().await,
                    Expect::Disabled => a.to_be_disabled().await,
                    Expect::Ticked => a.to_be_checked().await,
                    Expect::Empty => a.to_be_empty().await,
                    Expect::Focused => a.to_be_focused().await,
                    Expect::Count(n) => a.to_have_count(*n).await,
                    Expect::PageText(_) | Expect::Title { .. } | Expect::Url(_) => {
                        bail!("{e:?} is a check on the whole page")
                    }
                };
            }
            match e {
                Expect::PageText(text) => {
                    let mut a = expect(self, "body").timeout(t);
                    if negate {
                        a = a.not();
                    }
                    a.to_contain_text(loose(text)?).await
                }
                Expect::Title { text, exact } => {
                    let mut a = expect_page(self).timeout(t);
                    if negate {
                        a = a.not();
                    }
                    if *exact {
                        a.to_have_title(text.as_str()).await
                    } else {
                        a.to_have_title(loose(text)?).await
                    }
                }
                Expect::Url(u) => {
                    let mut a = expect_page(self).timeout(t);
                    if negate {
                        a = a.not();
                    }
                    a.to_have_url(TextMatch::contains(u.as_str())).await
                }
                other => bail!("{other:?} needs an element"),
            }
        })
    }
    fn grid<'a>(&'a self, selector: &'a str) -> BoxFut<'a, pneumatic::grid::GridData> {
        Box::pin(Tab::read_grid(self, selector, None))
    }
    fn screenshot<'a>(&'a self, path: &'a Path) -> BoxFut<'a, ()> {
        Box::pin(async move {
            let png = Tab::screenshot(self, true).await?;
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::write(path, png)?;
            Ok(())
        })
    }
}

/// The page of a test that has only file lines: it opens no browser, and a browser step (which
/// such a test does not have) says so.
pub struct NoBrowser;

impl NoBrowser {
    fn no<T>(&self) -> BoxFut<'_, T>
    where
        T: Send + 'static,
    {
        Box::pin(async { bail!("this test opened no browser (it has only file lines)") })
    }
}

impl ScriptPage for NoBrowser {
    fn timeout(&self) -> Duration {
        Duration::from_secs(5)
    }
    fn goto<'a>(&'a self, _: &'a str) -> BoxFut<'a, ()> {
        self.no()
    }
    fn back(&self) -> BoxFut<'_, ()> {
        self.no()
    }
    fn reload(&self) -> BoxFut<'_, ()> {
        self.no()
    }
    fn count<'a>(&'a self, _: &'a str) -> BoxFut<'a, usize> {
        self.no()
    }
    fn texts<'a>(&'a self, _: &'a str) -> BoxFut<'a, Vec<String>> {
        self.no()
    }
    fn read<'a>(&'a self, _: &'a str, _: bool) -> BoxFut<'a, String> {
        self.no()
    }
    fn act<'a>(&'a self, _: &'a str, _: &'a Act) -> BoxFut<'a, ()> {
        self.no()
    }
    fn press<'a>(&'a self, _: &'a str) -> BoxFut<'a, ()> {
        self.no()
    }
    fn expect<'a>(&'a self, _: Option<&'a str>, _: &'a Expect, _: bool) -> BoxFut<'a, ()> {
        self.no()
    }
    fn screenshot<'a>(&'a self, _: &'a Path) -> BoxFut<'a, ()> {
        self.no()
    }
}

/// An address that needs no base: `https://...`, `about:blank`, `data:...`.
pub fn is_absolute(p: &str) -> bool {
    p.contains("://") || p.starts_with("about:") || p.starts_with("data:")
}

/// A path on the file's `Site:` address, for runs without `--base-url`.
pub fn on_site(site: Option<&str>, path: &str) -> Result<String> {
    match site {
        Some(site) => {
            let base = url::Url::parse(site)
                .map_err(|e| anyhow::anyhow!("Site: {site:?} is not an address: {e}"))?;
            Ok(base.join(path)?.to_string())
        }
        None => bail!(
            "\"{path}\" is a path, and the run has no base address: pass --base-url, or add a \
             line like \"Site: http://127.0.0.1:8098\" to the file"
        ),
    }
}

/// The runner's side of a script test.
pub struct ContextHost {
    pub t: TestContext,
    /// the file's `Site:`, for runs without `--base-url`
    pub site: Option<String>,
}

impl Host for ContextHost {
    fn test_name(&self) -> &str {
        self.t.name()
    }
    fn url(&self, path: &str) -> Result<String> {
        let p = path.trim();
        if is_absolute(p) {
            return Ok(p.to_string());
        }
        if self.t.base_url().is_some() {
            return Ok(self.t.url(p));
        }
        on_site(self.site.as_deref(), p)
    }
    fn unique(&self, prefix: &str) -> String {
        self.t.unique(prefix)
    }
    fn note(&self, line: &str) {
        self.t.annotate(line);
    }
    fn screenshot_path(&self, name: &str) -> Result<PathBuf> {
        let safe: String = name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '-'
                }
            })
            .collect();
        self.t.output_path(&format!("{safe}.png"))
    }
    fn step<'a>(&'a self, title: &'a str, f: BoxFut<'a, ()>) -> BoxFut<'a, ()> {
        Box::pin(self.t.step(title, f))
    }
    fn download<'a>(&'a self, selector: &'a str) -> BoxFut<'a, PathBuf> {
        Box::pin(async move {
            let page = self.t.page().await?;
            self.t
                .download(&page, selector, Duration::from_secs(60))
                .await
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        assert!(is_absolute("https://example.com/x"));
        assert!(is_absolute("about:blank"));
        assert!(!is_absolute("/ward/"));
        assert_eq!(
            on_site(Some("http://127.0.0.1:8098"), "/ward/").unwrap(),
            "http://127.0.0.1:8098/ward/"
        );
        assert_eq!(
            on_site(Some("http://host/app/"), "orders.html").unwrap(),
            "http://host/app/orders.html"
        );
        let e = on_site(None, "/ward/").unwrap_err().to_string();
        assert!(e.contains("--base-url"), "{e}");
        let e = on_site(Some("not an address"), "/x")
            .unwrap_err()
            .to_string();
        assert!(e.contains("is not an address"), "{e}");
    }

    #[test]
    fn loose_text_ignores_case_and_spacing() {
        let m = loose("Order added: Tylenol (500 mg)").unwrap();
        assert!(m.matches("ORDER  ADDED: tylenol\n(500 mg) today"));
        assert!(!m.matches("Order added: Ibuprofen"));
    }
}
