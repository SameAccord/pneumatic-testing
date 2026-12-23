//! App-down breaker: when the application stops answering, stop the run and mark the tests
//! that did not run as `blocked`, so the night's report says "the application was down" once
//! instead of listing 300 failures.
//!
//! - **Before the run**, with `--health-url URL`, the runner asks the URL. No answer, or a
//!   5xx, blocks every test at once.
//! - **During the run**, a failure that looks like the application or the machine and not
//!   the test (triage says `environment`; a navigation that could not connect; a 502, 503 or
//!   504) counts toward `--breaker N` (default 5). Any other result resets the count.
//! - **At N in a row**, the runner asks the health URL. If the application answers, the count
//!   starts again and the run goes on (the failures were the machine's, and they are already
//!   reported). If it does not, or there is no health URL, the breaker trips: no new test
//!   starts, the ones running finish, and the rest are reported as `blocked` with the reason.
//!   The run exits 1.
//!
//! Blocked results are not written to the result journal, so `--resume` runs them once the
//! application is back.

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use pneumatic::ErrorKind;
use pneumatic::triage::FailureKind;
use regex::Regex;

/// Failures in a row (that look like the application or the machine) that trip the breaker.
pub const DEFAULT_LIMIT: usize = 5;
const PROBE_TIMEOUT: Duration = Duration::from_secs(15);

pub struct Breaker {
    limit: usize,
    health_url: Option<String>,
    streak: AtomicUsize,
    tripped: Mutex<Option<String>>,
    /// one health check at a time
    probing: tokio::sync::Mutex<()>,
}

impl Breaker {
    /// `limit` 0 turns the in-run breaker off (the health check before the run still runs).
    pub fn new(limit: usize, health_url: Option<String>) -> Self {
        Self {
            limit,
            health_url,
            streak: AtomicUsize::new(0),
            tripped: Mutex::new(None),
            probing: tokio::sync::Mutex::new(()),
        }
    }

    /// Why the run stopped, once the breaker has tripped.
    pub fn tripped(&self) -> Option<String> {
        self.tripped.lock().ok().and_then(|t| t.clone())
    }

    fn trip(&self, why: String) {
        if let Ok(mut t) = self.tripped.lock()
            && t.is_none()
        {
            *t = Some(why);
        }
    }

    /// Ask the health URL before the run. Returns the reason when the application is down
    /// (the breaker is then tripped), or what the check saw.
    pub async fn preflight(&self) -> Option<Result<String, String>> {
        let url = self.health_url.as_deref()?;
        let res = probe(url).await;
        if let Err(why) = &res {
            self.trip(format!("health check before the run: {why}"));
        }
        Some(res)
    }

    /// Count one finished test. `app_down` is [`looks_like_app_down`] for it; `counts` is
    /// false for a skipped or blocked test (it says nothing either way).
    pub async fn record(&self, app_down: bool, counts: bool) {
        if !counts || self.tripped().is_some() {
            return;
        }
        if !app_down {
            self.streak.store(0, Ordering::SeqCst);
            return;
        }
        let n = self.streak.fetch_add(1, Ordering::SeqCst) + 1;
        if self.limit == 0 || n < self.limit {
            return;
        }
        let _one = self.probing.lock().await;
        if self.tripped().is_some() || self.streak.load(Ordering::SeqCst) < self.limit {
            // another worker checked while this one waited
            return;
        }
        match self.health_url.as_deref() {
            Some(url) => match probe(url).await {
                Ok(_) => self.streak.store(0, Ordering::SeqCst),
                Err(why) => self.trip(format!(
                    "{n} failures in a row looked like the application or the machine, and the \
                     health check failed: {why}"
                )),
            },
            None => self.trip(format!(
                "{n} failures in a row looked like the application or the machine (no \
                 --health-url to check whether the application is up)"
            )),
        }
    }
}

/// Whether a failure looks like the application or the machine rather than the test: triage
/// says environment, a navigation could not connect, or the message names a gateway error or
/// a refused connection.
pub fn looks_like_app_down(
    triage: Option<FailureKind>,
    error_kind: Option<ErrorKind>,
    message: &str,
) -> bool {
    if triage == Some(FailureKind::Environment) || error_kind == Some(ErrorKind::Navigation) {
        return true;
    }
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)ERR_CONNECTION_(REFUSED|RESET|CLOSED|TIMED_OUT)|ERR_NAME_NOT_RESOLVED|ERR_ADDRESS_UNREACHABLE|ERR_INTERNET_DISCONNECTED|\b(502|503|504)\b.*(gateway|unavailable)|(bad gateway|service unavailable|gateway time-?out)",
        )
        .expect("static regex")
    })
    .is_match(message)
}

/// GET the health URL: `Ok("HTTP 200 in 0.12 s")`, or `Err` with why it is down (no answer,
/// a 5xx). Any status below 500 is an answer: a 401 or 404 still means the server is up.
pub async fn probe(url: &str) -> Result<String, String> {
    let client = reqwest::Client::builder()
        .timeout(PROBE_TIMEOUT)
        .build()
        .map_err(|e| format!("could not make an HTTP client: {e}"))?;
    let started = std::time::Instant::now();
    match client.get(url).send().await {
        Ok(r) if r.status().is_server_error() => Err(format!("GET {url}: HTTP {}", r.status())),
        Ok(r) => Ok(format!(
            "GET {url}: HTTP {} in {:.2} s",
            r.status().as_u16(),
            started.elapsed().as_secs_f64()
        )),
        Err(e) => {
            // the innermost cause says the most (connection refused, timed out...)
            let mut src: &dyn std::error::Error = &e;
            while let Some(s) = src.source() {
                src = s;
            }
            let why = if e.is_timeout() {
                format!("no answer in {} s", PROBE_TIMEOUT.as_secs())
            } else {
                src.to_string()
            };
            Err(format!("GET {url}: {why}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_looks_like_the_app_being_down() {
        assert!(looks_like_app_down(
            Some(FailureKind::Environment),
            None,
            "x"
        ));
        assert!(looks_like_app_down(None, Some(ErrorKind::Navigation), "x"));
        for m in [
            "navigating to http://ward.test/: net::ERR_CONNECTION_REFUSED",
            "net::ERR_NAME_NOT_RESOLVED",
            "HTTP 503 Service Unavailable",
            "502 Bad Gateway",
        ] {
            assert!(looks_like_app_down(None, None, m), "{m}");
        }
        for m in [
            "expected 12 rows, got 0",
            "Timeout 30000ms waiting for `#results`",
            "page showed 503 patients",
        ] {
            assert!(!looks_like_app_down(None, None, m), "{m}");
        }
        assert!(!looks_like_app_down(Some(FailureKind::RealBug), None, "x"));
    }

    #[tokio::test]
    async fn trips_after_the_limit_without_a_health_url() {
        let b = Breaker::new(3, None);
        b.record(true, true).await;
        b.record(true, true).await;
        // a skipped test does not reset, a pass or a real failure does
        b.record(false, false).await;
        assert!(b.tripped().is_none());
        b.record(false, true).await;
        b.record(true, true).await;
        b.record(true, true).await;
        assert!(b.tripped().is_none());
        b.record(true, true).await;
        let why = b.tripped().unwrap();
        assert!(why.contains("3 failures in a row"), "{why}");
        assert!(why.contains("no --health-url"), "{why}");
    }

    #[tokio::test]
    async fn off_at_zero() {
        let b = Breaker::new(0, None);
        for _ in 0..20 {
            b.record(true, true).await;
        }
        assert!(b.tripped().is_none());
    }

    /// A one-shot HTTP server answering `status`, on a free port.
    async fn server(status: &'static str) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf).await;
                let _ = s
                    .write_all(
                        format!(
                            "HTTP/1.1 {status}\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok"
                        )
                        .as_bytes(),
                    )
                    .await;
            }
        });
        format!("http://{addr}/health")
    }

    /// A port nothing listens on.
    async fn closed() -> String {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        drop(l);
        format!("http://{addr}/health")
    }

    #[tokio::test]
    async fn the_health_check_decides() {
        // up (a 404 is still an answer): the count starts again
        let up = server("404 Not Found").await;
        assert!(probe(&up).await.unwrap().contains("HTTP 404"));
        let b = Breaker::new(2, Some(up));
        assert!(b.preflight().await.unwrap().is_ok());
        for _ in 0..6 {
            b.record(true, true).await;
        }
        assert!(b.tripped().is_none());

        // a 503: down
        let down = server("503 Service Unavailable").await;
        let b = Breaker::new(2, Some(down));
        b.record(true, true).await;
        b.record(true, true).await;
        let why = b.tripped().unwrap();
        assert!(why.contains("HTTP 503"), "{why}");

        // nothing listening, before the run
        let b = Breaker::new(2, Some(closed().await));
        assert!(b.preflight().await.unwrap().is_err());
        assert!(
            b.tripped()
                .unwrap()
                .starts_with("health check before the run")
        );
    }
}
