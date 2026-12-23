//! The runner's reliability options on tests that need no browser (docs/reliability.md):
//!
//! ```text
//! cargo run -p pneumatic-runner --example reliability_demo -- --retries 2
//! DEMO_APP_DOWN=1 cargo run -p pneumatic-runner --example reliability_demo -- --breaker 3 --heartbeat out/heartbeat.json
//! cargo run -p pneumatic-runner --example reliability_demo -- --resume
//! ```
//!
//! - "admits a patient" creates test data, removed after the test by `Runner::cleanup`.
//! - "ward census" shows a wrong value: with `--retries`, it is not retried (a real bug).
//! - "discharge letter" fails once, then passes: retried (timing).
//! - With `DEMO_APP_DOWN=1` the pages refuse connections, as when the server is down: the
//!   breaker stops the run and the rest are blocked. `--resume` later runs only those.

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use anyhow::bail;
use pneumatic_test::{Runner, Test, TestContext};

fn app_down() -> bool {
    std::env::var("DEMO_APP_DOWN").is_ok_and(|v| v == "1")
}

async fn open(page: &str) -> anyhow::Result<()> {
    tokio::time::sleep(Duration::from_millis(150)).await;
    if app_down() {
        bail!("navigating to http://ward.test/{page}: net::ERR_CONNECTION_REFUSED");
    }
    Ok(())
}

fn admits_a_patient(t: TestContext) -> pneumatic_test::TestFuture {
    Box::pin(async move {
        open("admit").await?;
        let name = t.unique("Test Patient");
        // the API would answer with the new record's id
        let id = format!("{}", 4100 + name.len());
        t.created("patient", &id);
        t.created("bed-booking", &format!("B-{id}"));
        t.annotate(&format!("admitted {name}"));
        Ok(())
    })
}

fn ward_census(_t: TestContext) -> pneumatic_test::TestFuture {
    Box::pin(async move {
        open("census").await?;
        bail!("expected 24 occupied beds, got 23")
    })
}

static LETTER: AtomicU32 = AtomicU32::new(0);

fn discharge_letter(_t: TestContext) -> pneumatic_test::TestFuture {
    Box::pin(async move {
        open("discharge").await?;
        if LETTER.fetch_add(1, Ordering::SeqCst) == 0 {
            bail!("the letter preview was still loading");
        }
        Ok(())
    })
}

fn page(name: &'static str) -> Test {
    Test::from_fn(name, move |_| Box::pin(open(name)))
}

fn main() {
    Runner::new(vec![
        Test::from_fn("admits a patient", admits_a_patient),
        Test::from_fn("ward census", ward_census),
        Test::from_fn("discharge letter", discharge_letter),
        page("medication list"),
        page("lab results"),
        page("allergies"),
        page("handover notes"),
    ])
    .cleanup("patient", |r| {
        Box::pin(async move {
            println!("        cleanup: DELETE /api/patients/{} ({})", r.id, r.run);
            Ok(())
        })
    })
    .cleanup("bed-booking", |r| {
        Box::pin(async move {
            println!("        cleanup: DELETE /api/bed-bookings/{}", r.id);
            Ok(())
        })
    })
    .exit()
}
