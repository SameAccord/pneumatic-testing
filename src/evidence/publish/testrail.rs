//! TestRail (API v2): `add_results_for_cases` into an existing run, or into a new run made
//! with `add_run` for exactly the cases being published.
//!
//! Status IDs: 1 passed, 5 failed (failed and errored tests). Skipped tests are left out:
//! TestRail cannot set a result back to Untested, and "blocked" or "retest" would claim more
//! than a skip says. Credentials: `TESTRAIL_USER` and `TESTRAIL_API_KEY`.

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use super::{Auth, CaseResult, Client, Request, RunInfo, Summary};
use crate::report::Outcome;

#[derive(Debug, Clone, Default)]
pub struct TestRailOptions {
    /// `https://example.testrail.io`
    pub url: String,
    /// Add results to this run...
    pub run_id: Option<u64>,
    /// ...or make a new run in this project (and suite, for multi-suite projects).
    pub project_id: Option<u64>,
    pub suite_id: Option<u64>,
    /// Name of a new run; default: the run's name.
    pub run_name: Option<String>,
}

fn endpoint(base: &str, path: &str) -> String {
    format!("{}/index.php?/api/v2/{path}", base.trim_end_matches('/'))
}

/// TestRail's elapsed format: `1m 5s`; at least 1 second.
fn elapsed(s: f64) -> String {
    let total = s.ceil().max(1.0) as u64;
    match (total / 60, total % 60) {
        (0, s) => format!("{s}s"),
        (m, 0) => format!("{m}m"),
        (m, s) => format!("{m}m {s}s"),
    }
}

pub async fn publish(
    client: &mut Client,
    auth: &Auth,
    opts: &TestRailOptions,
    cases: &[CaseResult],
    info: &RunInfo,
) -> Result<Summary> {
    let mut summary = Summary::default();
    let mut results = Vec::new();
    let mut ids = Vec::new();
    for c in cases {
        let Ok(id) = c.case_id.parse::<u64>() else {
            summary.not_published.push(format!(
                "testrail:{} is not a case number ({})",
                c.case_id,
                c.tests.join(", ")
            ));
            continue;
        };
        let status = match c.outcome {
            Outcome::Passed => 1,
            Outcome::Failed | Outcome::Error => 5,
            Outcome::Skipped => {
                summary.not_published.push(format!(
                    "testrail:C{id}: skipped, so no result is added ({})",
                    c.tests.join(", ")
                ));
                continue;
            }
        };
        let mut comment = c.comment.clone();
        if !c.error.is_empty() {
            comment.push_str("\n\n");
            comment.push_str(&c.error);
        }
        if !info.environments.is_empty() {
            comment.push_str(&format!("\n\nBrowsers: {}", info.environments.join(", ")));
        }
        ids.push(id);
        results.push(json!({
            "case_id": id,
            "status_id": status,
            "comment": comment,
            "elapsed": elapsed(c.duration_s),
        }));
    }
    if results.is_empty() {
        summary.lines.push("TestRail: no results to add".into());
        return Ok(summary);
    }
    let run_id = match (opts.run_id, opts.project_id) {
        (Some(r), _) => r,
        (None, Some(p)) => {
            let mut body = json!({
                "name": opts.run_name.clone().unwrap_or_else(|| info.name.clone()),
                "description": info.description,
                "include_all": false,
                "case_ids": ids,
            });
            if let Some(s) = opts.suite_id {
                body["suite_id"] = json!(s);
            }
            let run = client
                .send(
                    Request::new("POST", endpoint(&opts.url, &format!("add_run/{p}")), auth)
                        .json(body),
                    || json!({ "id": 777, "url": "(dry run)" }),
                )
                .await?;
            let id = run["id"]
                .as_u64()
                .context("TestRail did not return a run id")?;
            summary.lines.push(format!("TestRail: made run {id}"));
            id
        }
        (None, None) => bail!("TestRail needs --run-id N or --project-id N"),
    };
    let n = results.len();
    client
        .send(
            Request::new(
                "POST",
                endpoint(&opts.url, &format!("add_results_for_cases/{run_id}")),
                auth,
            )
            .json(json!({ "results": results })),
            || Value::Array(Vec::new()),
        )
        .await?;
    summary
        .lines
        .push(format!("TestRail: {n} result(s) added to run {run_id}"));
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::super::tests::{map, runs};
    use super::super::{System, collect, fake};
    use super::*;

    #[test]
    fn elapsed_format() {
        assert_eq!(elapsed(0.0), "1s");
        assert_eq!(elapsed(1.2), "2s");
        assert_eq!(elapsed(65.0), "1m 5s");
        assert_eq!(elapsed(120.0), "2m");
    }

    #[tokio::test]
    async fn new_run_and_results_against_a_fake_server() {
        let route: fake::Route = Arc::new(|s: &fake::Seen| {
            if s.path == "/tr/index.php?/api/v2/add_run/3" {
                (200, json!({"id": 88}).to_string())
            } else if s.path == "/tr/index.php?/api/v2/add_results_for_cases/88" {
                (200, "[]".into())
            } else {
                (404, json!({"error": "no"}).to_string())
            }
        });
        let (base, seen) = fake::start(route).await;
        let (cases, _) = collect(&runs(), &map(), System::Testrail);
        let auth = Auth::Basic {
            user: "qa@example.test".into(),
            secret: "tr-key".into(),
        };
        let opts = TestRailOptions {
            url: format!("{base}/tr"),
            project_id: Some(3),
            suite_id: Some(4),
            ..Default::default()
        };
        let mut client = Client::real().unwrap();
        let s = publish(&mut client, &auth, &opts, &cases, &RunInfo::of(&runs()))
            .await
            .unwrap();
        assert_eq!(s.lines[1], "TestRail: 2 result(s) added to run 88");
        let seen = seen.lock().unwrap().clone();
        assert_eq!(seen.len(), 2);
        let run = seen[0].json();
        assert_eq!(run["case_ids"], json!([501, 502]));
        assert_eq!(run["suite_id"], 4);
        assert_eq!(run["include_all"], false);
        let r = seen[1].json();
        assert_eq!(r["results"][0]["case_id"], 501);
        assert_eq!(r["results"][0]["status_id"], 1);
        assert_eq!(r["results"][0]["elapsed"], "2s");
        assert!(
            seen[1]
                .header("authorization")
                .unwrap()
                .starts_with("Basic ")
        );

        // an error response is reported with its status, without the key
        let bad = TestRailOptions {
            url: format!("{base}/tr"),
            run_id: Some(1),
            ..Default::default()
        };
        let err = publish(&mut client, &auth, &bad, &cases, &RunInfo::of(&runs()))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("404"), "{err}");
        assert!(!err.contains("tr-key"));
    }
}
