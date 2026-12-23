//! Jira Xray: one Test Execution per publish, from Xray's JSON import format.
//!
//! - Cloud: `POST {xray}/api/v2/authenticate` with the API key (`XRAY_CLIENT_ID`,
//!   `XRAY_CLIENT_SECRET`) gives a token, then `POST {xray}/api/v2/import/execution`. `{xray}` is
//!   `https://xray.cloud.getxray.app` unless `--xray-url` names a regional address.
//! - Server/Data Center: `POST {jira}/rest/raven/1.0/import/execution` with a Jira personal
//!   access token (`JIRA_TOKEN`).
//!
//! Statuses: Cloud `PASSED`/`FAILED`/`TODO`, Server `PASS`/`FAIL`/`TODO` (skipped tests are
//! sent as `TODO` with the reason in the comment).

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use super::{Auth, CaseResult, Client, Request, RunInfo, Summary, with_offset};
use crate::report::Outcome;

pub const CLOUD_URL: &str = "https://xray.cloud.getxray.app";

#[derive(Debug, Clone)]
pub enum Target {
    /// Xray Cloud at this base URL, with the API key's client id and secret.
    Cloud {
        base_url: String,
        client_id: String,
        client_secret: String,
    },
    /// Jira Server/Data Center at this URL, with a personal access token.
    Server { jira_url: String, auth: Auth },
}

#[derive(Debug, Clone, Default)]
pub struct XrayOptions {
    /// Jira project key for a new Test Execution.
    pub project: Option<String>,
    /// Test Plan to link the execution to.
    pub test_plan: Option<String>,
    /// Update this Test Execution instead of creating one.
    pub test_execution: Option<String>,
    /// Summary of a new Test Execution; default: the run's name.
    pub summary: Option<String>,
}

/// The import body (also what `--dry-run` shows).
pub fn body(cases: &[CaseResult], info: &RunInfo, opts: &XrayOptions, cloud: bool) -> Value {
    let status = |o: Outcome| match (o, cloud) {
        (Outcome::Passed, true) => "PASSED",
        (Outcome::Passed, false) => "PASS",
        (Outcome::Failed | Outcome::Error, true) => "FAILED",
        (Outcome::Failed | Outcome::Error, false) => "FAIL",
        (Outcome::Skipped, _) => "TODO",
    };
    let mut info_v = json!({
        "summary": opts.summary.clone().unwrap_or_else(|| info.name.clone()),
        "description": info.description,
        "startDate": with_offset(&info.started_at),
        "finishDate": with_offset(&info.finished_at),
    });
    if !info.environments.is_empty() {
        info_v["testEnvironments"] = json!(info.environments);
    }
    if let Some(p) = &opts.project {
        info_v["project"] = json!(p);
    }
    if let Some(p) = &opts.test_plan {
        info_v["testPlanKey"] = json!(p);
    }
    let tests: Vec<Value> = cases
        .iter()
        .map(|c| {
            json!({
                "testKey": c.case_id,
                "status": status(c.outcome),
                "comment": c.comment,
            })
        })
        .collect();
    let mut b = json!({ "info": info_v, "tests": tests });
    if let Some(k) = &opts.test_execution {
        b["testExecutionKey"] = json!(k);
    }
    b
}

pub async fn publish(
    client: &mut Client,
    target: &Target,
    opts: &XrayOptions,
    cases: &[CaseResult],
    info: &RunInfo,
) -> Result<Summary> {
    let mut summary = Summary::default();
    if cases.is_empty() {
        summary.lines.push("Xray: no test cases to publish".into());
        return Ok(summary);
    }
    if opts.project.is_none() && opts.test_execution.is_none() {
        bail!("Xray needs --project KEY (new Test Execution) or --test-execution KEY");
    }
    let (url, auth, cloud) = match target {
        Target::Cloud {
            base_url,
            client_id,
            client_secret,
        } => {
            let base = base_url.trim_end_matches('/');
            client.add_secret(client_secret);
            let mut req = Request::new("POST", format!("{base}/api/v2/authenticate"), &Auth::None)
                .json(json!({ "client_id": client_id, "client_secret": client_secret }));
            req.secret_fields = &["client_secret"];
            let token = client
                .send(req, || json!("dry-run-token"))
                .await
                .context("Xray Cloud authentication")?;
            let token = token
                .as_str()
                .context("Xray Cloud did not return a token")?
                .trim_matches('"')
                .to_string();
            client.add_secret(&token);
            (
                format!("{base}/api/v2/import/execution"),
                Auth::Bearer(token),
                true,
            )
        }
        Target::Server { jira_url, auth } => (
            format!(
                "{}/rest/raven/1.0/import/execution",
                jira_url.trim_end_matches('/')
            ),
            auth.clone(),
            false,
        ),
    };
    let resp = client
        .send(
            Request::new("POST", url, &auth).json(body(cases, info, opts, cloud)),
            || json!({ "id": "10000", "key": "DRYRUN-1" }),
        )
        .await?;
    let key = resp["key"]
        .as_str()
        .or_else(|| resp["testExecIssue"]["key"].as_str())
        .unwrap_or("(no key returned)");
    summary.lines.push(format!(
        "Xray {}: Test Execution {key} with {} test(s)",
        if cloud { "Cloud" } else { "Server" },
        cases.len()
    ));
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::super::tests::{map, runs};
    use super::super::{System, collect, fake};
    use super::*;

    #[tokio::test]
    async fn cloud_and_server_against_a_fake_server() {
        let route: fake::Route = Arc::new(|s: &fake::Seen| match s.path.as_str() {
            "/api/v2/authenticate" => (200, "\"tok-from-xray\"".into()),
            "/api/v2/import/execution" => (200, json!({"id": "1", "key": "MED-100"}).to_string()),
            "/jira/rest/raven/1.0/import/execution" => (
                200,
                json!({"testExecIssue": {"id": "2", "key": "MED-101"}}).to_string(),
            ),
            _ => (404, "{}".into()),
        });
        let (base, seen) = fake::start(route).await;
        let (cases, _) = collect(&runs(), &map(), System::Xray);
        assert_eq!(cases.len(), 3);
        let info = RunInfo::of(&runs());
        let opts = XrayOptions {
            project: Some("MED".into()),
            test_plan: Some("MED-50".into()),
            ..Default::default()
        };
        let mut client = Client::real().unwrap();
        let s = publish(
            &mut client,
            &Target::Cloud {
                base_url: base.clone(),
                client_id: "id".into(),
                client_secret: "xray-secret".into(),
            },
            &opts,
            &cases,
            &info,
        )
        .await
        .unwrap();
        assert!(s.lines[0].contains("MED-100"), "{s:?}");
        let s = publish(
            &mut client,
            &Target::Server {
                jira_url: format!("{base}/jira/"),
                auth: Auth::Bearer("jira-pat".into()),
            },
            &opts,
            &cases,
            &info,
        )
        .await
        .unwrap();
        assert!(s.lines[0].contains("MED-101"));
        let seen = seen.lock().unwrap().clone();
        assert_eq!(seen.len(), 3);
        assert_eq!(seen[0].json()["client_secret"], "xray-secret");
        assert_eq!(
            seen[1].header("authorization"),
            Some("Bearer tok-from-xray")
        );
        let b = seen[1].json();
        assert_eq!(b["info"]["project"], "MED");
        assert_eq!(b["info"]["testPlanKey"], "MED-50");
        assert_eq!(b["info"]["testEnvironments"], json!(["chrome", "edge"]));
        assert_eq!(b["info"]["startDate"], "2026-12-17T09:00:00+00:00");
        let st: Vec<(String, String)> = b["tests"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| {
                (
                    t["testKey"].as_str().unwrap().into(),
                    t["status"].as_str().unwrap().into(),
                )
            })
            .collect();
        assert_eq!(
            st,
            [
                ("MED-1".to_string(), "PASSED".to_string()),
                ("MED-2".into(), "FAILED".into()),
                ("MED-3".into(), "PASSED".into())
            ]
        );
        assert_eq!(seen[2].header("authorization"), Some("Bearer jira-pat"));
        assert_eq!(seen[2].json()["tests"][2]["status"], "PASS");
        assert!(!seen[1].body.contains("123-45-6789"));
    }

    #[tokio::test]
    async fn dry_run_hides_the_client_secret() {
        let (cases, _) = collect(&runs(), &map(), System::Xray);
        let mut client = Client::dry_run();
        publish(
            &mut client,
            &Target::Cloud {
                base_url: CLOUD_URL.into(),
                client_id: "id".into(),
                client_secret: "xray-secret".into(),
            },
            &XrayOptions {
                test_execution: Some("MED-9".into()),
                ..Default::default()
            },
            &cases,
            &RunInfo::of(&runs()),
        )
        .await
        .unwrap();
        assert!(
            client
                .log
                .contains("POST https://xray.cloud.getxray.app/api/v2/authenticate")
        );
        assert!(client.log.contains("\"client_secret\": \"<redacted>\""));
        assert!(client.log.contains("\"testExecutionKey\": \"MED-9\""));
        assert!(!client.log.contains("xray-secret"), "{}", client.log);
    }
}
