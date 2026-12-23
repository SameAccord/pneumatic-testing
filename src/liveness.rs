//! Whether a tab and its browser can still be used, so a crash fails the running call at once
//! instead of after the whole timeout.
//!
//! Chromium reports a renderer crash on the page's own session (`Inspector.targetCrashed`) and
//! a closed tab with `Inspector.detached`. A browser that exits or is killed shows up as an
//! error on the DevTools socket, and [`crate::Driver::launch`] also watches the browser's
//! process. chromiumoxide itself does neither: when the socket closes its handler just stops
//! answering, and every command in flight waits out its request timeout.
//!
//! Each [`crate::Driver`] has one [`Liveness`]; each of its tabs has a child of it. Calls that
//! talk to the page race [`Liveness::guard`] against the moment the tab or the browser is
//! gone, and fail with [`crate::ErrorKind::TabCrashed`], [`crate::ErrorKind::TabClosed`] or
//! [`crate::ErrorKind::BrowserGone`].

use std::future::Future;
use std::sync::Arc;

use tokio::sync::watch;

use crate::error::{Error, ErrorKind};

/// Why a tab or a browser can no longer be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Gone {
    /// The tab's renderer process crashed.
    TabCrashed,
    /// The tab was closed; the reason Chromium gave, if any.
    TabClosed(String),
    /// The browser exited, was killed or its DevTools connection closed.
    Browser(String),
    /// The browser or the tab stopped answering (see [`crate::frozen`]); what and for how long.
    Frozen(String),
}

impl Gone {
    pub fn kind(&self) -> ErrorKind {
        match self {
            Gone::TabCrashed => ErrorKind::TabCrashed,
            Gone::TabClosed(_) => ErrorKind::TabClosed,
            Gone::Browser(_) => ErrorKind::BrowserGone,
            Gone::Frozen(_) => ErrorKind::Unresponsive,
        }
    }

    /// The error a call gets when it runs into this.
    pub fn error(&self) -> Error {
        let msg = match self {
            Gone::TabCrashed => "the tab's renderer process crashed (out of memory, a browser \
                                 bug or a killed process): open a new tab"
                .to_string(),
            Gone::TabClosed(why) if why.is_empty() => "the tab was closed".to_string(),
            Gone::TabClosed(why) => format!("the tab was closed ({why})"),
            Gone::Browser(why) => format!("the browser is gone: {why}"),
            Gone::Frozen(why) => why.clone(),
        };
        Error::new(self.kind(), msg)
    }
}

/// See the [module documentation](self).
#[derive(Debug)]
pub struct Liveness {
    tx: watch::Sender<Option<Gone>>,
    parent: Option<Arc<Liveness>>,
}

impl Liveness {
    /// A browser's liveness.
    pub fn root() -> Arc<Self> {
        Arc::new(Self {
            tx: watch::Sender::new(None),
            parent: None,
        })
    }

    /// A tab's liveness: gone when the tab is, or when `parent` (its browser) is.
    pub fn child(parent: &Arc<Self>) -> Arc<Self> {
        Arc::new(Self {
            tx: watch::Sender::new(None),
            parent: Some(parent.clone()),
        })
    }

    /// Record that this tab or browser is gone. The first reason stays; returns whether this
    /// call set it.
    pub fn mark(&self, gone: Gone) -> bool {
        let set = self.set(&gone);
        if set {
            tracing::warn!("{}", gone.error());
        }
        set
    }

    /// [`Liveness::mark`] for an end that was asked for ([`crate::Driver::close`]): not
    /// worth a warning.
    pub fn mark_closed(&self, gone: Gone) -> bool {
        let set = self.set(&gone);
        if set {
            tracing::debug!("{}", gone.error());
        }
        set
    }

    fn set(&self, gone: &Gone) -> bool {
        self.tx.send_if_modified(|v| {
            if v.is_none() {
                *v = Some(gone.clone());
                true
            } else {
                false
            }
        })
    }

    /// Why it is gone, `None` while it can be used. A lost browser comes first: when the
    /// whole browser died, that is the reason the tab stopped too.
    pub fn gone(&self) -> Option<Gone> {
        if let Some(g) = self.parent.as_ref().and_then(|p| p.own()) {
            return Some(g);
        }
        self.own()
    }

    fn own(&self) -> Option<Gone> {
        self.tx.borrow().clone()
    }

    /// Fail now if gone.
    pub fn check(&self) -> anyhow::Result<()> {
        match self.gone() {
            Some(g) => Err(g.error().into()),
            None => Ok(()),
        }
    }

    async fn wait_own(&self) -> Gone {
        let mut rx = self.tx.subscribe();
        // clone out of the borrow before awaiting again: the borrow is not Send
        let seen = rx.wait_for(Option::is_some).await.map(|v| v.clone());
        match seen {
            Ok(Some(g)) => g,
            // the sender lives as long as `self`, which this future borrows
            _ => std::future::pending().await,
        }
    }

    /// Resolves once this tab or its browser is gone.
    pub async fn wait(&self) -> Gone {
        match &self.parent {
            None => self.wait_own().await,
            Some(p) => {
                tokio::select! {
                    g = p.wait_own() => g,
                    g = self.wait_own() => self.gone().unwrap_or(g),
                }
            }
        }
    }

    /// Run `f`, but fail at once with the reason if the tab or the browser is (or becomes)
    /// gone before it finishes.
    pub async fn guard<T>(&self, f: impl Future<Output = anyhow::Result<T>>) -> anyhow::Result<T> {
        self.check()?;
        tokio::select! {
            biased;
            g = self.wait() => Err(g.error().into()),
            r = f => r.map_err(|e| self.explain(e)),
        }
    }

    /// A tab's command failing because its channel is gone, while the browser is fine, means
    /// the tab was closed: chromiumoxide drops a page's channel when its target goes away,
    /// which looks the same as the whole connection being lost. Record it and say so.
    fn explain(&self, e: anyhow::Error) -> anyhow::Error {
        let Some(parent) = &self.parent else {
            return e;
        };
        if crate::error::kind_of(&e) != ErrorKind::BrowserGone || parent.own().is_some() {
            return e;
        }
        self.mark(Gone::TabClosed(String::new()));
        match self.gone() {
            Some(g) => g.error().into(),
            None => e,
        }
    }
}

/// Whether an error means the tab (or browser) cannot be used again, so a polling loop should
/// stop instead of trying again.
pub(crate) fn is_final(e: &anyhow::Error) -> bool {
    crate::error::kind_of(e).tab_is_gone()
}

/// An error from the DevTools socket that means the connection is over (not a message that
/// failed to parse, which the handler skips). Returns the reason to report.
pub(crate) fn socket_lost(e: &chromiumoxide::error::CdpError) -> Option<String> {
    use async_tungstenite::tungstenite::Error as Ws;
    use chromiumoxide::error::CdpError;
    match e {
        CdpError::Ws(w) => match w {
            Ws::ConnectionClosed | Ws::AlreadyClosed => {
                Some("the DevTools connection to the browser closed".into())
            }
            Ws::Io(io) => Some(format!(
                "the DevTools connection to the browser failed: {io}"
            )),
            Ws::Protocol(p) => Some(format!("the DevTools connection to the browser broke: {p}")),
            _ => None,
        },
        _ => None,
    }
}

/// Drive chromiumoxide's handler until the socket is lost, then mark the browser gone. Other
/// errors (a message that did not parse) are logged and skipped: stopping on them would stall
/// every command.
pub(crate) fn spawn_handler(
    mut handler: chromiumoxide::Handler,
    liveness: Arc<Liveness>,
) -> tokio::task::JoinHandle<()> {
    use futures::StreamExt;
    tokio::spawn(async move {
        while let Some(r) = handler.next().await {
            if let Err(e) = r {
                if let Some(why) = socket_lost(&e) {
                    liveness.mark(Gone::Browser(why));
                    break;
                }
                tracing::debug!("cdp handler: {e}");
            }
        }
        // the stream ended: chromiumoxide closed it after Browser.close
        liveness.mark(Gone::Browser(
            "the DevTools connection to the browser ended".into(),
        ));
    })
}

/// Watch a launched browser's process and mark the browser gone when it exits. The socket
/// usually says so first; this catches a clean close of the socket, which chromiumoxide's
/// handler does not report.
pub(crate) fn spawn_process_watch(
    pid: u32,
    liveness: Arc<Liveness>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = liveness.wait() => return,
                _ = tokio::time::sleep(std::time::Duration::from_millis(500)) => {}
            }
            let alive = tokio::task::spawn_blocking(move || crate::watchdog::process_alive(pid))
                .await
                .unwrap_or(true);
            if !alive {
                liveness.mark(Gone::Browser(format!(
                    "the browser process (pid {pid}) exited or was killed"
                )));
                return;
            }
        }
    })
}

/// Listen on a page for its renderer crashing (`Inspector.targetCrashed`) and for the page
/// being closed or taken over (`Inspector.detached`).
pub(crate) async fn watch_page(
    page: &chromiumoxide::Page,
    liveness: Arc<Liveness>,
) -> anyhow::Result<Vec<tokio::task::JoinHandle<()>>> {
    use chromiumoxide::cdp::browser_protocol::inspector::{
        EnableParams, EventDetached, EventTargetCrashed,
    };
    use futures::StreamExt;
    let mut crashed = page.event_listener::<EventTargetCrashed>().await?;
    let mut detached = page.event_listener::<EventDetached>().await?;
    // the Inspector domain sends both events only once enabled
    if let Err(e) = page.execute(EnableParams::default()).await {
        tracing::debug!("Inspector.enable: {e}");
    }
    let l1 = liveness.clone();
    let t1 = tokio::spawn(async move {
        if crashed.next().await.is_some() {
            l1.mark(Gone::TabCrashed);
        }
    });
    let t2 = tokio::spawn(async move {
        if let Some(ev) = detached.next().await {
            let reason = ev.reason.clone();
            // Chromium says "Render process gone." when the renderer died under the page
            if reason.to_ascii_lowercase().contains("render process gone") {
                liveness.mark(Gone::TabCrashed);
            } else {
                liveness.mark(Gone::TabClosed(reason));
            }
        }
    });
    Ok(vec![t1, t2])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorExt;
    use std::time::Duration;

    #[tokio::test]
    async fn guard_passes_results_through() {
        let l = Liveness::root();
        let r = l.guard(async { Ok(7) }).await.unwrap();
        assert_eq!(r, 7);
        assert!(l.gone().is_none());
    }

    #[tokio::test]
    async fn crash_ends_a_pending_call_at_once() {
        let browser = Liveness::root();
        let tab = Liveness::child(&browser);
        let t2 = tab.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            t2.mark(Gone::TabCrashed);
        });
        let start = std::time::Instant::now();
        let e = tab
            .guard(async {
                tokio::time::sleep(Duration::from_secs(30)).await;
                Ok(())
            })
            .await
            .unwrap_err();
        assert!(start.elapsed() < Duration::from_secs(5));
        assert_eq!(e.kind(), ErrorKind::TabCrashed);
        assert!(e.to_string().contains("crashed"));
        // the browser is fine: a sibling tab still works
        let other = Liveness::child(&browser);
        assert!(other.check().is_ok());
    }

    #[tokio::test]
    async fn lost_browser_ends_every_tab() {
        let browser = Liveness::root();
        let a = Liveness::child(&browser);
        let b = Liveness::child(&browser);
        let br = browser.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            br.mark(Gone::Browser("process exited".into()));
        });
        let wait_a = a.guard(std::future::pending::<anyhow::Result<()>>());
        let e = tokio::time::timeout(Duration::from_secs(5), wait_a)
            .await
            .expect("guard returned")
            .unwrap_err();
        assert_eq!(e.kind(), ErrorKind::BrowserGone);
        assert_eq!(b.check().unwrap_err().kind(), ErrorKind::BrowserGone);
        assert!(is_final(&e));
    }

    #[tokio::test]
    async fn first_reason_stays_and_browser_wins() {
        let browser = Liveness::root();
        let tab = Liveness::child(&browser);
        assert!(tab.mark(Gone::TabCrashed));
        assert!(!tab.mark(Gone::TabClosed("target_closed".into())));
        assert_eq!(tab.gone(), Some(Gone::TabCrashed));
        browser.mark(Gone::Browser("killed".into()));
        assert_eq!(tab.gone(), Some(Gone::Browser("killed".into())));
    }

    #[tokio::test]
    async fn lost_page_channel_with_a_live_browser_is_a_closed_tab() {
        let browser = Liveness::root();
        let tab = Liveness::child(&browser);
        let e = tab
            .guard::<()>(async { Err(chromiumoxide::error::CdpError::NoResponse.into()) })
            .await
            .unwrap_err();
        assert_eq!(e.kind(), ErrorKind::TabClosed);
        assert!(browser.gone().is_none());
        // on the browser itself the same error means the browser
        let e = browser
            .guard::<()>(async { Err(chromiumoxide::error::CdpError::NoResponse.into()) })
            .await
            .unwrap_err();
        assert_eq!(e.kind(), ErrorKind::BrowserGone);
    }

    #[tokio::test]
    async fn already_gone_fails_before_running() {
        let l = Liveness::root();
        l.mark(Gone::TabClosed(String::new()));
        let ran = std::sync::atomic::AtomicBool::new(false);
        let e = l
            .guard(async {
                ran.store(true, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            })
            .await
            .unwrap_err();
        assert!(!ran.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(e.to_string(), "the tab was closed");
    }
}
