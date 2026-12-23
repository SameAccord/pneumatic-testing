//! Outcomes, known issues and --resume without a browser: five stand-in tests whose bodies
//! only succeed, fail or wait, so every status can be shown in a few seconds.
//!
//! ```text
//! cargo run -p pneumatic-runner --example outcomes_demo -- --retries 1
//! ```
//!
//! See docs/outcomes.md.

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use anyhow::anyhow;
use pneumatic_test::{Runner, Test};

static MED_LIST_TRIES: AtomicU32 = AtomicU32::new(0);

fn main() {
    let tests = vec![
        Test::from_fn("sign in as a nurse", |_| Box::pin(async { Ok(()) })),
        // fails the first time only: flaky with --retries 1
        Test::from_fn("medication list loads", |_| {
            Box::pin(async {
                if MED_LIST_TRIES.fetch_add(1, Ordering::SeqCst) == 0 {
                    Err(anyhow!("Timeout 5000ms waiting for `#med-list`"))
                } else {
                    Ok(())
                }
            })
        }),
        Test::from_fn("search patients by name", |_| {
            Box::pin(async {
                Err(anyhow!(
                    "Timeout 30000ms waiting for `#results` (name contained an accent)"
                ))
            })
        }),
        Test::from_fn("print the MAR", |_| {
            Box::pin(async { Err(anyhow!("expected 12 rows on the MAR, got 0")) })
        }),
        Test::from_fn("discharge summary opens", |_| {
            Box::pin(async {
                // slow, so a run can be stopped part-way to try --resume
                tokio::time::sleep(Duration::from_secs(
                    std::env::var("DEMO_SLOW_S")
                        .ok()
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(0),
                ))
                .await;
                Ok(())
            })
        }),
    ];
    std::process::exit(Runner::new(tests).run_main());
}
