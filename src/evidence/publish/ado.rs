//! Azure DevOps Test Plans (REST API 7.1).
//!
//! 1. `POST {org}/{project}/_apis/test/points` with the case IDs: the test points of those cases,
//!    kept when they are in the plan (and suite, if given).
//! 2. `POST .../_apis/test/runs` with the plan and the point IDs: an automated run.
//! 3. `GET .../_apis/test/Runs/{run}/results`: the result created for each point.
//! 4. `PATCH .../_apis/test/Runs/{run}/results`: outcome, duration and message of each.
//! 5. `PATCH .../_apis/test/runs/{run}`: state `Completed`.
//!
//! The run then shows under the plan's test points with these outcomes. A case can have several
//! points (configurations, suites): each gets the case's combined result.

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use super::{Auth, CaseResult, Client, Request, RunInfo, Summary, with_offset};
use crate::report::Outcome;

#[derive(Debug, Clone, Default)]
pub struct AdoOptions {
    /// `https://dev.azure.com/ORG` or an Azure DevOps Server collection URL.
    pub org_url: String,
    pub project: String,
    pub plan_id: u64,
    pub suite_id: Option<u64>,
    /// Name of the test run; default: the run's name.
    pub run_name: Option<String>,
    /// Build to attach the run to (`BUILD_BUILDID` in a pipeline).
    pub build_id: Option<String>,
}

const API: (&str, &str) = ("api-version", "7.1");

fn api(org: &str, project: &str, segs: &[&str], query: &[(&str, &str)]) -> Result<String> {
    let mut u = url::Url::parse(org.trim_end_matches('/'))
        .with_context(|| format!("bad organisation URL {org}"))?;
    {
        let mut p = u
            .path_segments_mut()
            .map_err(|_| anyhow::anyhow!("bad organisation URL {org}"))?;
        p.pop_if_empty();
        p.push(project);
        for s in segs {
            p.push(s);
        }
    }
    {
        let mut q = u.query_pairs_mut();
        for (k, v) in query {
            q.append_pair(k, v);
        }
    }
    Ok(u.to_string())
}

fn id_of(v: &Value) -> Option<u64> {
    match v {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => s.parse().ok(),
        _ => None,
    }
}

fn outcome(o: Outcome) -> &'static str {
    match o {
        Outcome::Passed => "Passed",
        Outcome::Failed => "Failed",
        Outcome::Error => "Error",
        Outcome::Skipped => "NotExecuted",
    }
}

pub async fn publish(
    client: &mut Client,
    auth: &Auth,
    opts: &AdoOptions,
    cases: &[CaseResult],
    info: &RunInfo,
) -> Result<Summary> {
    let mut summary = Summary::default();
    if opts.project.trim().is_empty() || opts.plan_id == 0 {
        bail!("Azure DevOps needs --project and --plan");
    }
    let mut case_ids = Vec::new();
    for c in cases {
        match c.case_id.parse::<u64>() {
            Ok(n) => case_ids.push(n),
            Err(_) => summary.not_published.push(format!(
                "ado:{} is not a test case number ({})",
                c.case_id,
                c.tests.join(", ")
            )),
        }
    }
    if case_ids.is_empty() {
        summary
            .lines
            .push("Azure DevOps: no test cases to publish".into());
        return Ok(summary);
    }

    // 1. points of these cases in the plan
    let plan = opts.plan_id;
    let suite = opts.suite_id;
    let sim_ids = case_ids.clone();
    let points = client
        .send(
            Request::new(
                "POST",
                api(
                    &opts.org_url,
                    &opts.project,
                    &["_apis", "test", "points"],
                    &[API],
                )?,
                auth,
            )
            .json(json!({ "pointsFilter": { "testcaseIds": case_ids } })),
            move || {
                json!({ "points": sim_ids.iter().map(|c| json!({
                    "id": 900_000 + c, "testCase": {"id": c.to_string()},
                    "testPlan": {"id": plan.to_string()},
                    "suite": {"id": suite.unwrap_or(0).to_string()}
                })).collect::<Vec<_>>() })
            },
        )
        .await?;
    let mut point_case: BTreeMap<u64, u64> = BTreeMap::new();
    for p in points["points"].as_array().into_iter().flatten() {
        let (Some(pid), Some(cid)) = (id_of(&p["id"]), id_of(&p["testCase"]["id"])) else {
            continue;
        };
        if id_of(&p["testPlan"]["id"]) != Some(plan) {
            continue;
        }
        if let Some(s) = suite
            && id_of(&p["suite"]["id"]) != Some(s)
        {
            continue;
        }
        point_case.insert(pid, cid);
    }
    for c in &case_ids {
        if !point_case.values().any(|v| v == c) {
            summary.not_published.push(format!(
                "ado:{c}: no test point in plan {plan}{} (add the case to the plan)",
                suite.map(|s| format!(", suite {s}")).unwrap_or_default()
            ));
        }
    }
    if point_case.is_empty() {
        summary
            .lines
            .push("Azure DevOps: none of the cases are in the plan; nothing published".into());
        return Ok(summary);
    }

    // 2. the run
    let name = opts.run_name.clone().unwrap_or_else(|| info.name.clone());
    let mut body = json!({
        "name": name,
        "plan": { "id": plan.to_string() },
        "pointIds": point_case.keys().collect::<Vec<_>>(),
        "automated": true,
        "state": "InProgress",
        "startedDate": with_offset(&info.started_at),
        "comment": info.description,
    });
    if let Some(b) = &opts.build_id {
        body["build"] = json!({ "id": b });
    }
    let run = client
        .send(
            Request::new(
                "POST",
                api(
                    &opts.org_url,
                    &opts.project,
                    &["_apis", "test", "runs"],
                    &[API],
                )?,
                auth,
            )
            .json(body),
            || json!({ "id": 4242, "webAccessUrl": "https://dev.azure.com/(dry run)" }),
        )
        .await?;
    let run_id = id_of(&run["id"]).context("Azure DevOps did not return a run id")?;
    let run_str = run_id.to_string();

    // 3. the results it created, by point
    let mut result_point: Vec<(u64, u64)> = Vec::new();
    let mut skip = 0usize;
    loop {
        let skip_s = skip.to_string();
        let sim: Vec<Value> = if skip == 0 {
            point_case
                .keys()
                .enumerate()
                .map(|(i, p)| json!({ "id": 100_000 + i as u64, "testPoint": {"id": p.to_string()} }))
                .collect()
        } else {
            Vec::new()
        };
        let page = client
            .send(
                Request::new(
                    "GET",
                    api(
                        &opts.org_url,
                        &opts.project,
                        &["_apis", "test", "Runs", &run_str, "results"],
                        &[API, ("$top", "1000"), ("$skip", &skip_s)],
                    )?,
                    auth,
                ),
                move || json!({ "value": sim, "count": 0 }),
            )
            .await?;
        let items = page["value"].as_array().cloned().unwrap_or_default();
        for r in &items {
            if let (Some(rid), Some(pid)) = (id_of(&r["id"]), id_of(&r["testPoint"]["id"])) {
                result_point.push((rid, pid));
            }
        }
        if items.len() < 1000 {
            break;
        }
        skip += items.len();
    }
    let by_case: BTreeMap<&str, &CaseResult> =
        cases.iter().map(|c| (c.case_id.as_str(), c)).collect();

    // 4. outcomes
    let completed = with_offset(&info.finished_at);
    let updates: Vec<Value> = result_point
        .iter()
        .filter_map(|(rid, pid)| {
            let cid = point_case.get(pid)?.to_string();
            let c = by_case.get(cid.as_str())?;
            let mut u = json!({
                "id": rid,
                "outcome": outcome(c.outcome),
                "state": "Completed",
                "durationInMs": (c.duration_s * 1000.0).round() as u64,
                "completedDate": completed,
                "comment": c.comment,
            });
            if !c.error.is_empty() {
                u["errorMessage"] = Value::String(c.error.clone());
            }
            Some(u)
        })
        .collect();
    for chunk in updates.chunks(500) {
        let n = chunk.len();
        client
            .send(
                Request::new(
                    "PATCH",
                    api(
                        &opts.org_url,
                        &opts.project,
                        &["_apis", "test", "Runs", &run_str, "results"],
                        &[API],
                    )?,
                    auth,
                )
                .json(Value::Array(chunk.to_vec())),
                move || json!({ "count": n }),
            )
            .await?;
    }

    // 5. complete the run
    client
        .send(
            Request::new(
                "PATCH",
                api(
                    &opts.org_url,
                    &opts.project,
                    &["_apis", "test", "runs", &run_str],
                    &[API],
                )?,
                auth,
            )
            .json(json!({ "state": "Completed", "completedDate": completed })),
            || json!({}),
        )
        .await?;
    summary.lines.push(format!(
        "Azure DevOps: run {run_id} in plan {plan}: {} result(s) for {} test point(s){}",
        updates.len(),
        point_case.len(),
        run["webAccessUrl"]
            .as_str()
            .map(|u| format!(" ({u})"))
            .unwrap_or_default()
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
    async fn full_flow_against_a_fake_server() {
        let route: fake::Route = Arc::new(|s: &fake::Seen| {
            let p = s.path.as_str();
            if p.starts_with("/org/My%20Project/_apis/test/points") {
                (
                    200,
                    json!({"points": [
                        {"id": 11, "testCase": {"id": "101"}, "testPlan": {"id": "7"}, "suite": {"id": "8"}},
                        {"id": 12, "testCase": {"id": "102"}, "testPlan": {"id": "7"}, "suite": {"id": "8"}},
                        {"id": 13, "testCase": {"id": "103"}, "testPlan": {"id": "7"}, "suite": {"id": "8"}},
                        {"id": 99, "testCase": {"id": "104"}, "testPlan": {"id": "3"}, "suite": {"id": "1"}}
                    ]})
                    .to_string(),
                )
            } else if p.starts_with("/org/My%20Project/_apis/test/runs?") {
                (
                    200,
                    json!({"id": 55, "webAccessUrl": "http://x/run/55"}).to_string(),
                )
            } else if p.starts_with("/org/My%20Project/_apis/test/Runs/55/results?")
                && s.method == "GET"
            {
                (
                    200,
                    json!({"value": [
                        {"id": 100000, "testPoint": {"id": "11"}},
                        {"id": 100001, "testPoint": {"id": "12"}},
                        {"id": 100002, "testPoint": {"id": "13"}}
                    ]})
                    .to_string(),
                )
            } else {
                (200, "{}".into())
            }
        });
        let (base, seen) = fake::start(route).await;
        let (cases, _) = collect(&runs(), &map(), System::Ado);
        let auth = Auth::Basic {
            user: String::new(),
            secret: "pat-secret-value".into(),
        };
        let opts = AdoOptions {
            org_url: format!("{base}/org"),
            project: "My Project".into(),
            plan_id: 7,
            suite_id: Some(8),
            build_id: Some("321".into()),
            ..Default::default()
        };
        let mut client = Client::real().unwrap();
        let s = publish(&mut client, &auth, &opts, &cases, &RunInfo::of(&runs()))
            .await
            .unwrap();
        assert!(
            s.lines[0].contains("run 55 in plan 7: 3 result(s)"),
            "{s:?}"
        );
        assert_eq!(s.not_published.len(), 1);
        assert!(s.not_published[0].contains("ado:104"));
        let seen = seen.lock().unwrap().clone();
        let calls: Vec<String> = seen
            .iter()
            .map(|s| format!("{} {}", s.method, s.path.split('?').next().unwrap()))
            .collect();
        assert_eq!(
            calls,
            [
                "POST /org/My%20Project/_apis/test/points",
                "POST /org/My%20Project/_apis/test/runs",
                "GET /org/My%20Project/_apis/test/Runs/55/results",
                "PATCH /org/My%20Project/_apis/test/Runs/55/results",
                "PATCH /org/My%20Project/_apis/test/runs/55",
            ]
        );
        for s in &seen {
            assert_eq!(
                s.header("authorization"),
                Some("Basic OnBhdC1zZWNyZXQtdmFsdWU=") // base64(":pat-secret-value")
            );
            assert!(s.path.contains("api-version=7.1"));
        }
        assert_eq!(
            seen[0].json()["pointsFilter"]["testcaseIds"],
            json!([101, 102, 103, 104])
        );
        let run = seen[1].json();
        assert_eq!(run["pointIds"], json!([11, 12, 13]));
        assert_eq!(run["plan"]["id"], "7");
        assert_eq!(run["build"]["id"], "321");
        assert_eq!(run["automated"], true);
        let upd = seen[3].json();
        let by_id = |id: u64| {
            upd.as_array()
                .unwrap()
                .iter()
                .find(|u| u["id"] == id)
                .unwrap()
                .clone()
        };
        assert_eq!(by_id(100000)["outcome"], "Error"); // banner failed in Edge
        assert_eq!(by_id(100001)["outcome"], "Failed");
        assert_eq!(by_id(100002)["outcome"], "NotExecuted");
        assert_eq!(by_id(100001)["durationInMs"], 2000);
        assert!(!seen[3].body.contains("123-45-6789"));
        assert_eq!(seen[4].json()["state"], "Completed");
    }

    #[tokio::test]
    async fn dry_run_prints_requests_without_the_token() {
        let (cases, _) = collect(&runs(), &map(), System::Ado);
        let auth = Auth::Basic {
            user: String::new(),
            secret: "pat-secret-value".into(),
        };
        let opts = AdoOptions {
            org_url: "https://dev.azure.com/org".into(),
            project: "P".into(),
            plan_id: 7,
            ..Default::default()
        };
        let mut client = Client::dry_run();
        let s = publish(&mut client, &auth, &opts, &cases, &RunInfo::of(&runs()))
            .await
            .unwrap();
        assert!(s.lines[0].contains("run 4242"), "{s:?}");
        let log = &client.log;
        assert!(log.contains("POST https://dev.azure.com/org/P/_apis/test/points?api-version=7.1"));
        assert!(log.contains("Authorization: Basic <redacted>"));
        assert!(
            log.contains("PATCH https://dev.azure.com/org/P/_apis/test/runs/4242?api-version=7.1")
        );
        assert!(!log.contains("pat-secret-value"));
        assert!(!log.contains("OnBhdC1zZWNyZXQtdmFsdWU="));
        assert!(!log.contains("123-45-6789"));
    }
}
