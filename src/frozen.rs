//! A browser, or a tab, that is still running but has stopped answering: frozen, not crashed.
//!
//! [`crate::liveness`] notices a browser that exits, a renderer that crashes and a tab that
//! closes. A process that hangs (a deadlock, a suspended process, a GPU or driver hang, a
//! virtual machine paused under it) sends no such signal: every command just waits out its
//! timeout, and a scheduled check holds the server's only browser slot for minutes. Two probes
//! close that gap:
//!
//! - **The browser** ([`crate::LaunchOptions::freeze_timeout`], on by default, 20 s): the
//!   browser's own DevTools HTTP endpoint (`/json/version`) is asked every few seconds. It is
//!   answered by the browser process's I/O thread, so it keeps answering while pages are busy;
//!   when it has not answered for the whole limit the browser is frozen.
//! - **A tab's page** ([`crate::LaunchOptions::page_freeze_timeout`], off by default): the page
//!   is asked to evaluate `1`. A page whose main thread never comes back (an endless script
//!   loop, a stuck renderer) does not answer. Probes pause while a JavaScript dialog is open,
//!   since a dialog blocks the page on purpose. Off by default because a page that works hard
//!   for a long time is the page's business in a test suite; pneumatic-monitor turns it on.
//!
//! Either one fails every call in flight at once with [`crate::ErrorKind::Unresponsive`],
//! the same way a crash does; [`crate::Driver::close`] then kills the frozen browser.
//!
//! A probe only counts time it actually spent waiting for an answer: a machine that slept, or
//! a probe that could not be sent, does not add up to a freeze.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::liveness::{Gone, Liveness};

/// How often to probe and how long one probe waits, for a freeze limit.
pub(crate) fn probe_timing(limit: Duration) -> (Duration, Duration) {
    // four or more probes inside the limit, never more often than twice a second
    let every = (limit / 4).clamp(Duration::from_millis(500), Duration::from_secs(5));
    (every, every)
}

/// Counts the time spent waiting on probes that got no answer; one answer resets it.
#[derive(Debug, Default)]
pub(crate) struct Stall {
    waited: Duration,
}

impl Stall {
    /// A probe answered.
    pub fn answered(&mut self) {
        self.waited = Duration::ZERO;
    }
    /// A probe waited `d` and got nothing. Returns the total time without an answer.
    pub fn missed(&mut self, d: Duration) -> Duration {
        self.waited += d;
        self.waited
    }
}

/// The DevTools HTTP address of a browser from its WebSocket URL
/// (`ws://127.0.0.1:9222/devtools/browser/..`).
pub(crate) fn http_addr(ws_url: &str) -> Option<SocketAddr> {
    let u = url::Url::parse(ws_url).ok()?;
    let host = u.host_str()?;
    let port = u.port_or_known_default()?;
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let ip: std::net::IpAddr = if host.eq_ignore_ascii_case("localhost") {
        std::net::Ipv4Addr::LOCALHOST.into()
    } else {
        host.parse().ok()?
    };
    Some(SocketAddr::new(ip, port))
}

/// One probe: does the browser answer `GET /json/version` within `wait`?
pub(crate) async fn browser_answers(addr: SocketAddr, wait: Duration) -> bool {
    let probe = async {
        let mut s = tokio::net::TcpStream::connect(addr).await?;
        let req =
            format!("GET /json/version HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
        s.write_all(req.as_bytes()).await?;
        let mut buf = [0u8; 16];
        let mut got = 0;
        while got < 12 {
            let n = s.read(&mut buf[got..]).await?;
            if n == 0 {
                break;
            }
            got += n;
        }
        std::io::Result::Ok(buf[..got].starts_with(b"HTTP/1."))
    };
    matches!(tokio::time::timeout(wait, probe).await, Ok(Ok(true)))
}

fn frozen_message(what: &str, waited: Duration) -> String {
    format!(
        "{what} stopped answering for {} s: it is frozen (still running, not crashed)",
        waited.as_secs()
    )
}

/// Probe a browser's DevTools endpoint until it is gone; mark it frozen when it has not
/// answered for `limit`.
pub(crate) fn spawn_browser_probe(
    addr: SocketAddr,
    liveness: Arc<Liveness>,
    limit: Duration,
) -> tokio::task::JoinHandle<()> {
    let (every, wait) = probe_timing(limit);
    tokio::spawn(async move {
        let mut stall = Stall::default();
        loop {
            tokio::select! {
                _ = liveness.wait() => return,
                _ = tokio::time::sleep(every) => {}
            }
            let t = Instant::now();
            if browser_answers(addr, wait).await {
                stall.answered();
                continue;
            }
            if liveness.gone().is_some() {
                return;
            }
            let waited = stall.missed(t.elapsed().min(wait));
            if waited >= limit {
                liveness.mark(Gone::Frozen(frozen_message("the browser", waited)));
                return;
            }
        }
    })
}

/// Probe a page's main thread until the tab is gone; mark the tab frozen when it has not
/// answered for `limit`. Paused while a JavaScript dialog is open.
///
/// A page of a frozen browser does not answer either. With `browser` (its DevTools address and
/// liveness) the browser is asked before the page is blamed, and marked instead when it is the
/// one that is frozen: the two have different causes and different people to call.
pub(crate) async fn spawn_page_probe(
    page: &chromiumoxide::Page,
    liveness: Arc<Liveness>,
    browser: Option<(SocketAddr, Arc<Liveness>)>,
    limit: Duration,
) -> anyhow::Result<Vec<tokio::task::JoinHandle<()>>> {
    use chromiumoxide::cdp::browser_protocol::page::{
        EventJavascriptDialogClosed, EventJavascriptDialogOpening,
    };
    use chromiumoxide::cdp::js_protocol::runtime::EvaluateParams;
    use futures::StreamExt;
    use std::sync::atomic::{AtomicBool, Ordering};

    let dialog = Arc::new(AtomicBool::new(false));
    let mut opening = page
        .event_listener::<EventJavascriptDialogOpening>()
        .await?;
    let mut closed = page.event_listener::<EventJavascriptDialogClosed>().await?;
    let d1 = dialog.clone();
    let t1 = tokio::spawn(async move {
        while opening.next().await.is_some() {
            d1.store(true, Ordering::SeqCst);
        }
    });
    let d2 = dialog.clone();
    let t2 = tokio::spawn(async move {
        while closed.next().await.is_some() {
            d2.store(false, Ordering::SeqCst);
        }
    });

    let page = page.clone();
    let (every, wait) = probe_timing(limit);
    let t3 = tokio::spawn(async move {
        let mut stall = Stall::default();
        loop {
            tokio::select! {
                _ = liveness.wait() => return,
                _ = tokio::time::sleep(every) => {}
            }
            if dialog.load(Ordering::SeqCst) {
                stall.answered();
                continue;
            }
            let t = Instant::now();
            let params = EvaluateParams::builder()
                .expression("1")
                .return_by_value(true)
                .build()
                .expect("expression is set");
            match tokio::time::timeout(wait, page.execute(params)).await {
                Ok(Ok(_)) => stall.answered(),
                Ok(Err(e)) => {
                    // the page refused (navigating, its context replaced): it answered;
                    // a closed page or a lost browser ends the probe
                    if crate::liveness::is_final(&anyhow::Error::from(e)) {
                        return;
                    }
                    stall.answered()
                }
                Err(_) => {
                    if liveness.gone().is_some() || dialog.load(Ordering::SeqCst) {
                        stall.answered();
                        continue;
                    }
                    let waited = stall.missed(t.elapsed().min(wait));
                    if waited >= limit {
                        match &browser {
                            Some((addr, b)) if !browser_answers(*addr, wait).await => {
                                b.mark(Gone::Frozen(frozen_message("the browser", waited)))
                            }
                            _ => liveness.mark(Gone::Frozen(frozen_message("the page", waited))),
                        };
                        return;
                    }
                }
            }
        }
    });
    Ok(vec![t1, t2, t3])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::{ErrorExt, ErrorKind};

    #[test]
    fn timing_stays_sensible() {
        assert_eq!(
            probe_timing(Duration::from_secs(20)),
            (Duration::from_secs(5), Duration::from_secs(5))
        );
        assert_eq!(
            probe_timing(Duration::from_secs(8)).0,
            Duration::from_secs(2)
        );
        assert_eq!(
            probe_timing(Duration::from_millis(400)).0,
            Duration::from_millis(500)
        );
        assert_eq!(
            probe_timing(Duration::from_secs(600)).0,
            Duration::from_secs(5)
        );
    }

    #[test]
    fn one_answer_resets_the_stall() {
        let mut s = Stall::default();
        assert_eq!(s.missed(Duration::from_secs(3)), Duration::from_secs(3));
        assert_eq!(s.missed(Duration::from_secs(3)), Duration::from_secs(6));
        s.answered();
        assert_eq!(s.missed(Duration::from_secs(1)), Duration::from_secs(1));
    }

    #[test]
    fn reads_the_devtools_address() {
        assert_eq!(
            http_addr("ws://127.0.0.1:9222/devtools/browser/abc"),
            Some("127.0.0.1:9222".parse().unwrap())
        );
        assert_eq!(
            http_addr("ws://localhost:41000/devtools/browser/x"),
            Some("127.0.0.1:41000".parse().unwrap())
        );
        assert_eq!(
            http_addr("ws://[::1]:9333/devtools/browser/x"),
            Some("[::1]:9333".parse().unwrap())
        );
        assert_eq!(http_addr("not a url"), None);
        // a remote browser by name is not probed (no DNS lookups from a probe)
        assert_eq!(http_addr("ws://browsers.internal:9222/x"), None);
    }

    /// A server that accepts connections and never answers: what a suspended browser looks
    /// like from outside (the kernel still completes the TCP handshake).
    async fn silent_server() -> (SocketAddr, tokio::task::JoinHandle<()>) {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let t = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((s, _)) = l.accept().await {
                held.push(s);
            }
        });
        (addr, t)
    }

    async fn answering_server() -> (SocketAddr, tokio::task::JoinHandle<()>) {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let t = tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                tokio::spawn(async move {
                    let mut b = [0u8; 512];
                    let _ = s.read(&mut b).await;
                    let _ = s
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}")
                        .await;
                });
            }
        });
        (addr, t)
    }

    #[tokio::test]
    async fn probe_tells_answering_from_silent() {
        let (ok, t1) = answering_server().await;
        let (silent, t2) = silent_server().await;
        assert!(browser_answers(ok, Duration::from_secs(2)).await);
        assert!(!browser_answers(silent, Duration::from_millis(300)).await);
        t1.abort();
        t2.abort();
    }

    #[tokio::test]
    async fn a_silent_browser_fails_a_pending_call_as_unresponsive() {
        let (silent, t) = silent_server().await;
        let browser = Liveness::root();
        let tab = Liveness::child(&browser);
        let _probe = spawn_browser_probe(silent, browser.clone(), Duration::from_secs(2));
        let started = Instant::now();
        // a call that would otherwise wait a minute
        let r: anyhow::Result<()> = tab
            .guard(async {
                tokio::time::sleep(Duration::from_secs(60)).await;
                Ok(())
            })
            .await;
        let e = r.unwrap_err();
        assert_eq!(e.kind(), ErrorKind::Unresponsive, "{e:#}");
        assert!(e.kind().tab_is_gone());
        assert!(format!("{e:#}").contains("frozen"), "{e:#}");
        assert!(started.elapsed() < Duration::from_secs(10));
        t.abort();
    }

    #[tokio::test]
    async fn an_answering_browser_is_left_alone() {
        let (ok, t) = answering_server().await;
        let browser = Liveness::root();
        let probe = spawn_browser_probe(ok, browser.clone(), Duration::from_secs(1));
        tokio::time::sleep(Duration::from_millis(2500)).await;
        assert!(browser.gone().is_none());
        // closing the browser ends the probe
        browser.mark_closed(Gone::Browser("closed".into()));
        tokio::time::timeout(Duration::from_secs(2), probe)
            .await
            .expect("probe ends when the browser is closed")
            .unwrap();
        t.abort();
    }
}
