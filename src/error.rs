//! What kind of failure an error is, so callers can act on it without reading the message.
//!
//! Every public function still returns `anyhow::Result`. Where a failure starts (a timeout, a
//! crashed tab, a lost browser, a bad selector, a page script that threw) a typed
//! [`Error`] or [`crate::TimeoutError`] goes into the chain, and errors from the DevTools
//! connection are recognised too. [`ErrorExt::kind`] walks the chain and names the kind:
//!
//! ```no_run
//! # async fn demo(tab: &pneumatic::Tab) -> anyhow::Result<()> {
//! use pneumatic::{ErrorExt, ErrorKind};
//! match tab.click("#save").await {
//!     Ok(()) => {}
//!     Err(e) if e.kind() == ErrorKind::Timeout => { /* the page never got there */ }
//!     Err(e) if e.kind().tab_is_gone() => { /* open a new tab, or a new browser */ }
//!     Err(e) => return Err(e),
//! }
//! # Ok(()) }
//! ```

use std::fmt;

/// The kind of failure. New kinds may be added, so match with a `_` arm.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorKind {
    /// Waited for the page, an element or an assertion and the time ran out. The
    /// [`crate::Diagnosis`] says why (see [`crate::diagnosis_of`]): element missing, covered,
    /// disabled, a slow request, a disconnected Blazor circuit...
    Timeout,
    /// The tab's renderer process crashed ("Aw, Snap!"). The tab cannot be used again; open a
    /// new one. The browser itself is usually still fine.
    TabCrashed,
    /// The tab was closed (by the page, the test or someone else) while it was being used.
    TabClosed,
    /// The browser is gone: its process exited or was killed, or the DevTools connection to it
    /// closed. Launch a new one.
    BrowserGone,
    /// The browser or the tab is still running but stopped answering: frozen, not crashed
    /// (a hung process, an endless script). Like [`ErrorKind::BrowserGone`] it cannot be used
    /// again; see [`crate::frozen`].
    Unresponsive,
    /// The browser could not be started or found.
    Launch,
    /// A navigation failed (DNS, connection refused, certificate, aborted...), not a timeout.
    Navigation,
    /// The selector itself is invalid (bad CSS, bad XPath, unknown engine).
    Selector,
    /// A script run in the page threw.
    PageScript,
    /// The browser refused a DevTools command (bad parameters, an unsupported command).
    Protocol,
    /// Anything else: I/O, files, a check that failed, a bug.
    Other,
}

impl ErrorKind {
    /// The tab (or the whole browser) can no longer be used: retrying on it will not help.
    pub fn tab_is_gone(self) -> bool {
        matches!(
            self,
            ErrorKind::TabCrashed
                | ErrorKind::TabClosed
                | ErrorKind::BrowserGone
                | ErrorKind::Unresponsive
        )
    }

    /// Short snake_case name, as reports and JSON use it.
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorKind::Timeout => "timeout",
            ErrorKind::TabCrashed => "tab_crashed",
            ErrorKind::TabClosed => "tab_closed",
            ErrorKind::BrowserGone => "browser_gone",
            ErrorKind::Unresponsive => "unresponsive",
            ErrorKind::Launch => "launch",
            ErrorKind::Navigation => "navigation",
            ErrorKind::Selector => "selector",
            ErrorKind::PageScript => "page_script",
            ErrorKind::Protocol => "protocol",
            ErrorKind::Other => "other",
        }
    }
}

impl ErrorKind {
    /// The kind named by [`ErrorKind::as_str`].
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "timeout" => ErrorKind::Timeout,
            "tab_crashed" => ErrorKind::TabCrashed,
            "tab_closed" => ErrorKind::TabClosed,
            "browser_gone" => ErrorKind::BrowserGone,
            "unresponsive" => ErrorKind::Unresponsive,
            "launch" => ErrorKind::Launch,
            "navigation" => ErrorKind::Navigation,
            "selector" => ErrorKind::Selector,
            "page_script" => ErrorKind::PageScript,
            "protocol" => ErrorKind::Protocol,
            "other" => ErrorKind::Other,
            _ => return None,
        })
    }
}

impl serde::Serialize for ErrorKind {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

impl<'de> serde::Deserialize<'de> for ErrorKind {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Ok(ErrorKind::parse(&s).unwrap_or(ErrorKind::Other))
    }
}

impl fmt::Display for ErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A failure of a known kind. It travels inside `anyhow::Error` like any other error; get the
/// kind back with [`ErrorExt::kind`].
#[derive(Debug, Clone)]
pub struct Error {
    kind: ErrorKind,
    message: String,
}

impl Error {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    pub fn kind(&self) -> ErrorKind {
        self.kind
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

/// `err.kind()` on `anyhow::Error`.
pub trait ErrorExt {
    /// The kind of the first typed error in the chain (outermost first), [`ErrorKind::Other`]
    /// when there is none.
    fn kind(&self) -> ErrorKind;
}

impl ErrorExt for anyhow::Error {
    fn kind(&self) -> ErrorKind {
        kind_of(self)
    }
}

/// The kind of an error; see [`ErrorExt::kind`].
pub fn kind_of(err: &anyhow::Error) -> ErrorKind {
    // anyhow's own downcast also looks inside `.context(...)` layers, which `chain()` hands
    // out wrapped; it checks the outermost context first
    if let Some(p) = err.downcast_ref::<Error>() {
        return p.kind;
    }
    if err
        .downcast_ref::<crate::diagnose::TimeoutError>()
        .is_some()
    {
        return ErrorKind::Timeout;
    }
    for e in err.chain() {
        if let Some(k) = kind_of_one(e) {
            return k;
        }
    }
    ErrorKind::Other
}

fn kind_of_one(e: &(dyn std::error::Error + 'static)) -> Option<ErrorKind> {
    if let Some(p) = e.downcast_ref::<Error>() {
        return Some(p.kind);
    }
    if e.downcast_ref::<crate::diagnose::TimeoutError>().is_some() {
        return Some(ErrorKind::Timeout);
    }
    if let Some(c) = e.downcast_ref::<chromiumoxide::error::CdpError>() {
        return Some(cdp_kind(c));
    }
    None
}

fn cdp_kind(e: &chromiumoxide::error::CdpError) -> ErrorKind {
    use chromiumoxide::error::CdpError as C;
    match e {
        // the socket closed, or the handler task that owns it ended
        C::Ws(_) | C::ChannelSendError(_) | C::NoResponse => ErrorKind::BrowserGone,
        C::LaunchExit(..) | C::LaunchTimeout(_) | C::LaunchIo(..) => ErrorKind::Launch,
        C::Timeout => ErrorKind::Timeout,
        C::JavascriptException(_) => ErrorKind::PageScript,
        C::Chrome(err) => chrome_message_kind(&err.message),
        C::ChromeMessage(m) => chrome_message_kind(m),
        _ => ErrorKind::Other,
    }
}

/// Errors the browser answers a command with. Navigation failures come back from
/// `Page.navigate` as `net::ERR_...`; a closed target as "No target with given id" or
/// "Target closed".
fn chrome_message_kind(m: &str) -> ErrorKind {
    let l = m.to_ascii_lowercase();
    if l.contains("net::err_") {
        ErrorKind::Navigation
    } else if l.contains("target closed")
        || l.contains("no target with given id")
        || l.contains("session with given id not found")
    {
        ErrorKind::TabClosed
    } else {
        ErrorKind::Protocol
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_error_survives_context() {
        let e: anyhow::Error = Error::new(ErrorKind::TabCrashed, "renderer crashed").into();
        let e = e.context("clicking #save").context("step 3");
        assert_eq!(e.kind(), ErrorKind::TabCrashed);
        assert!(e.kind().tab_is_gone());
        assert_eq!(format!("{e:#}"), "step 3: clicking #save: renderer crashed");
    }

    #[test]
    fn outermost_typed_error_wins() {
        let inner: anyhow::Error = Error::new(ErrorKind::PageScript, "x is not defined").into();
        let e = inner.context(Error::new(ErrorKind::Selector, "bad selector"));
        assert_eq!(e.kind(), ErrorKind::Selector);
    }

    #[test]
    fn plain_errors_are_other() {
        let e = anyhow::anyhow!("something");
        assert_eq!(e.kind(), ErrorKind::Other);
        assert!(!e.kind().tab_is_gone());
        let io: anyhow::Error = std::io::Error::other("disk").into();
        assert_eq!(kind_of(&io), ErrorKind::Other);
    }

    #[test]
    fn devtools_errors_are_recognised() {
        use chromiumoxide::error::CdpError;
        let gone: anyhow::Error = CdpError::NoResponse.into();
        assert_eq!(gone.kind(), ErrorKind::BrowserGone);
        let t: anyhow::Error = CdpError::Timeout.into();
        assert_eq!(t.kind(), ErrorKind::Timeout);
        let nav: anyhow::Error = CdpError::msg("net::ERR_CONNECTION_REFUSED").into();
        assert_eq!(nav.kind(), ErrorKind::Navigation);
        let closed: anyhow::Error = CdpError::msg("No target with given id found").into();
        assert_eq!(closed.kind(), ErrorKind::TabClosed);
        let other: anyhow::Error = CdpError::msg("Invalid parameters").into();
        assert_eq!(other.kind(), ErrorKind::Protocol);
    }

    #[test]
    fn timeout_error_is_a_timeout() {
        let e: anyhow::Error = crate::diagnose::TimeoutError {
            message: "Timeout 5000ms".into(),
            diagnosis: Default::default(),
        }
        .into();
        assert_eq!(e.kind(), ErrorKind::Timeout);
    }

    #[test]
    fn names_are_snake_case() {
        assert_eq!(ErrorKind::BrowserGone.to_string(), "browser_gone");
        assert_eq!(ErrorKind::TabCrashed.as_str(), "tab_crashed");
    }
}
