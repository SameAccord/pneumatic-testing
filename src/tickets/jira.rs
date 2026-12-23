//! Jira Cloud (REST API v3) and Jira Data Center (v2), read-only.
//!
//! Settings come from environment variables ([`JiraConfig::from_env`]):
//!
//! | Variable | |
//! |---|---|
//! | `JIRA_URL` | `https://yourcompany.atlassian.net` (or your Data Center address) |
//! | `JIRA_EMAIL` + `JIRA_API_TOKEN` | Jira Cloud: your account's email and an API token (Basic) |
//! | `JIRA_TOKEN` | Jira Data Center: a personal access token (Bearer) |
//! | `JIRA_API_VERSION` | `3` (default with an email) or `2` (default with `JIRA_TOKEN`) |
//! | `JIRA_ACCEPTANCE_FIELD` | the acceptance-criteria field, by id (`customfield_10035`) or name; default: any field whose name has "acceptance" in it |
//!
//! Credentials are only sent over HTTPS (plain HTTP only to this machine, for tests), only to
//! `JIRA_URL`'s own host, and never appear in errors.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine as _;
use serde_json::Value;

use super::{Attachment, Comment, CriteriaSource, Link, Ticket, criteria, safe_file_name, text};

/// How requests authenticate. Never printed.
#[derive(Clone)]
pub enum JiraAuth {
    /// Jira Cloud: email and API token
    Basic { email: String, token: String },
    /// Jira Data Center: personal access token
    Bearer(String),
}

impl std::fmt::Debug for JiraAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            JiraAuth::Basic { email, .. } => write!(f, "Basic({email}, <redacted>)"),
            JiraAuth::Bearer(_) => f.write_str("Bearer(<redacted>)"),
        }
    }
}

impl JiraAuth {
    fn header(&self) -> String {
        match self {
            JiraAuth::Basic { email, token } => format!(
                "Basic {}",
                base64::engine::general_purpose::STANDARD.encode(format!("{email}:{token}"))
            ),
            JiraAuth::Bearer(t) => format!("Bearer {t}"),
        }
    }
    fn secret(&self) -> &str {
        match self {
            JiraAuth::Basic { token, .. } => token,
            JiraAuth::Bearer(t) => t,
        }
    }
}

#[derive(Debug, Clone)]
pub struct JiraConfig {
    /// without a trailing slash
    pub base_url: String,
    pub auth: JiraAuth,
    /// 3 (Cloud, rich text as ADF) or 2 (Data Center, wiki markup)
    pub api_version: u8,
    /// the acceptance-criteria field, by id or name
    pub acceptance_field: Option<String>,
    /// attachments larger than this are not downloaded (default 25 MB)
    pub max_attachment_bytes: u64,
}

pub const SETUP_HELP: &str = "Set JIRA_URL (https://yourcompany.atlassian.net) and either \
JIRA_EMAIL + JIRA_API_TOKEN (Jira Cloud; an API token from \
https://id.atlassian.com/manage-profile/security/api-tokens) or JIRA_TOKEN (Jira Data Center, a \
personal access token), in the environment pneumatic-mcp starts in.";

fn env(k: &str) -> Option<String> {
    std::env::var(k)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// The largest issue read, comments and all.
const MAX_ISSUE_BYTES: usize = 50 * 1024 * 1024;

impl JiraConfig {
    pub fn from_env() -> Result<Self> {
        let base = env("JIRA_URL")
            .or_else(|| env("JIRA_BASE_URL"))
            .ok_or_else(|| anyhow!("JIRA_URL is not set. {SETUP_HELP}"))?;
        let auth = match (env("JIRA_EMAIL"), env("JIRA_API_TOKEN"), env("JIRA_TOKEN")) {
            (Some(email), Some(token), _) => JiraAuth::Basic { email, token },
            (_, _, Some(t)) => JiraAuth::Bearer(t),
            _ => bail!("no Jira credentials. {SETUP_HELP}"),
        };
        let api_version = match env("JIRA_API_VERSION").as_deref() {
            Some("2") => 2,
            Some("3") => 3,
            Some(v) => bail!("JIRA_API_VERSION={v}: use 2 or 3"),
            None => match auth {
                JiraAuth::Basic { .. } => 3,
                JiraAuth::Bearer(_) => 2,
            },
        };
        Self::new(base, auth, api_version).map(|mut c| {
            c.acceptance_field = env("JIRA_ACCEPTANCE_FIELD");
            c
        })
    }

    pub fn new(base_url: impl Into<String>, auth: JiraAuth, api_version: u8) -> Result<Self> {
        let base_url = base_url.into().trim().trim_end_matches('/').to_string();
        check_url(&base_url)?;
        Ok(Self {
            base_url,
            auth,
            api_version,
            acceptance_field: None,
            max_attachment_bytes: 25 << 20,
        })
    }
}

/// `scheme://host:port` of a URL, lower-cased.
fn origin(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let host = rest.split(['/', '?', '#']).next()?;
    if host.is_empty() || host.contains('@') {
        return None;
    }
    Some(format!(
        "{}://{}",
        scheme.to_ascii_lowercase(),
        host.to_ascii_lowercase()
    ))
}

fn check_url(url: &str) -> Result<()> {
    let o = origin(url).ok_or_else(|| anyhow!("{url:?} is not a valid http(s) address"))?;
    if o.starts_with("https://") {
        return Ok(());
    }
    if let Some(hostport) = o.strip_prefix("http://") {
        let host = if hostport.starts_with('[') {
            hostport.split(']').next().map(|h| format!("{h}]"))
        } else {
            hostport.split(':').next().map(str::to_string)
        }
        .unwrap_or_default();
        if matches!(host.as_str(), "localhost" | "127.0.0.1" | "[::1]") {
            return Ok(());
        }
        bail!("{url} uses plain HTTP: Jira credentials are only sent over HTTPS");
    }
    bail!("{url}: only http(s) addresses")
}

/// A read-only Jira client.
pub struct Jira {
    cfg: JiraConfig,
    http: reqwest::Client,
}

impl Jira {
    pub fn new(cfg: JiraConfig) -> Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(60))
            .user_agent(concat!("pneumatic-qa/", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(Self { cfg, http })
    }

    pub fn from_env() -> Result<Self> {
        Self::new(JiraConfig::from_env()?)
    }

    pub fn config(&self) -> &JiraConfig {
        &self.cfg
    }

    fn redact(&self, s: &str) -> String {
        let secret = self.cfg.auth.secret();
        if secret.len() >= 4 {
            s.replace(secret, "<redacted>")
        } else {
            s.to_string()
        }
    }

    async fn get(&self, url: &str) -> Result<reqwest::Response> {
        check_url(url)?;
        if origin(url) != origin(&self.cfg.base_url) {
            bail!(
                "not sending Jira credentials to {url}: it is not on {}",
                self.cfg.base_url
            );
        }
        let resp = self
            .http
            .get(url)
            .header("Authorization", self.cfg.auth.header())
            .header("Accept", "application/json")
            .send()
            .await
            .map_err(|e| anyhow!("GET {url}: {}", self.redact(&e.without_url().to_string())))?;
        let status = resp.status();
        if status.is_success() {
            return Ok(resp);
        }
        let body = resp.text().await.unwrap_or_default();
        let detail = serde_json::from_str::<Value>(&body)
            .ok()
            .and_then(|v| {
                let mut msgs: Vec<String> = v
                    .get("errorMessages")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(|m| m.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                if let Some(o) = v.get("errors").and_then(Value::as_object) {
                    msgs.extend(
                        o.iter()
                            .map(|(k, m)| format!("{k}: {}", m.as_str().unwrap_or(""))),
                    );
                }
                (!msgs.is_empty()).then(|| msgs.join("; "))
            })
            .unwrap_or_else(|| body.chars().take(300).collect());
        let detail = crate::sensitive::Scanner::default_ref().mask_text(&self.redact(&detail));
        let hint = match status.as_u16() {
            401 => match self.cfg.auth {
                JiraAuth::Basic { .. } => {
                    " (check JIRA_EMAIL and JIRA_API_TOKEN: an API token, not your password)"
                }
                JiraAuth::Bearer(_) => " (check JIRA_TOKEN)",
            },
            403 => " (this account may not see the project)",
            404 => " (no such issue, or this account cannot see it)",
            _ => "",
        };
        bail!("Jira answered {status}{hint}: {detail}")
    }

    /// The issue, with its comments, attachments, links and acceptance criteria.
    pub async fn issue(&self, key: &str) -> Result<Ticket> {
        let key = super::normalize_key(key)?;
        let url = format!(
            "{}/rest/api/{}/issue/{key}?expand=names&fields=*all",
            self.cfg.base_url, self.cfg.api_version
        );
        let mut resp = self.get(&url).await?;
        let mut body = Vec::new();
        while let Some(part) = resp
            .chunk()
            .await
            .map_err(|e| anyhow!("reading Jira's answer: {}", e.without_url()))?
        {
            body.extend_from_slice(&part);
            if body.len() > MAX_ISSUE_BYTES {
                bail!("Jira's answer for {key} is larger than {MAX_ISSUE_BYTES} bytes");
            }
        }
        let v: Value = serde_json::from_slice(&body).context("Jira's answer is not JSON")?;
        Ok(parse_issue(
            &v,
            &self.cfg.base_url,
            self.cfg.acceptance_field.as_deref(),
        ))
    }

    /// Download an attachment into `dir` as `<id>-<name>`; a file already there with the same
    /// size is reused. Refused above [`JiraConfig::max_attachment_bytes`].
    pub async fn download(&self, a: &Attachment, dir: &Path) -> Result<PathBuf> {
        if a.size > self.cfg.max_attachment_bytes {
            bail!(
                "{} is {} (limit {})",
                a.filename,
                super::human_size(a.size),
                super::human_size(self.cfg.max_attachment_bytes)
            );
        }
        std::fs::create_dir_all(dir)?;
        let id = safe_file_name(&a.id);
        let path = dir.join(format!("{id}-{}", safe_file_name(&a.filename)));
        if std::fs::metadata(&path).is_ok_and(|m| m.len() == a.size && a.size > 0) {
            return Ok(path);
        }
        let mut resp = self.get(&a.content_url).await?;
        let tmp = path.with_extension("part");
        let mut bytes = Vec::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| anyhow!("downloading {}: {}", a.filename, e.without_url()))?
        {
            bytes.extend_from_slice(&chunk);
            if bytes.len() as u64 > self.cfg.max_attachment_bytes {
                bail!("{} is larger than the limit", a.filename);
            }
        }
        std::fs::write(&tmp, &bytes)?;
        std::fs::rename(&tmp, &path)?;
        Ok(path)
    }
}

fn s<'a>(v: &'a Value, path: &[&str]) -> &'a str {
    let mut cur = v;
    for p in path {
        cur = match cur.get(p) {
            Some(c) => c,
            None => return "",
        };
    }
    cur.as_str().unwrap_or("")
}

/// `2026-12-17T10:04:00.000+0000` to `2026-12-17 10:04`.
fn short_time(t: &str) -> String {
    let mut out: String = t.chars().take(16).collect();
    if out.len() > 10 {
        out = out.replacen('T', " ", 1);
    }
    out
}

/// The text of a field's value: rich text, a plain string, an option, a user, a list.
pub fn field_text(v: &Value) -> String {
    match v {
        Value::String(st) => text::wiki_to_markdown(st),
        Value::Object(o) => {
            if o.get("type").and_then(Value::as_str) == Some("doc") {
                return text::to_markdown(v);
            }
            for k in ["value", "name", "displayName"] {
                if let Some(x) = o.get(k).and_then(Value::as_str) {
                    let mut t = x.to_string();
                    if let Some(child) = o.get("child") {
                        let c = field_text(child);
                        if !c.is_empty() {
                            t = format!("{t} / {c}");
                        }
                    }
                    return t;
                }
            }
            String::new()
        }
        Value::Array(a) => a
            .iter()
            .map(field_text)
            .filter(|t| !t.is_empty())
            .collect::<Vec<_>>()
            .join(", "),
        _ => String::new(),
    }
}

/// Fields not worth showing an agent.
const SKIP_FIELDS: &[&str] = &["rank", "flagged", "development"];

fn link(relation: &str, issue: &Value) -> Link {
    Link {
        relation: relation.to_string(),
        key: s(issue, &["key"]).to_string(),
        summary: s(issue, &["fields", "summary"]).to_string(),
        status: s(issue, &["fields", "status", "name"]).to_string(),
        issue_type: s(issue, &["fields", "issuetype", "name"]).to_string(),
    }
}

/// An issue from Jira's REST answer (`/issue/KEY?expand=names&fields=*all`).
pub fn parse_issue(v: &Value, base_url: &str, acceptance_field: Option<&str>) -> Ticket {
    let f = v.get("fields").cloned().unwrap_or(Value::Null);
    let names: BTreeMap<String, String> = v
        .get("names")
        .and_then(Value::as_object)
        .map(|o| {
            o.iter()
                .filter_map(|(k, n)| n.as_str().map(|n| (k.clone(), n.to_string())))
                .collect()
        })
        .unwrap_or_default();
    let name_of = |id: &str| names.get(id).cloned().unwrap_or_else(|| id.to_string());
    let key = s(v, &["key"]).to_string();
    let list = |k: &str, sub: &str| -> Vec<String> {
        f.get(k)
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|x| {
                        if sub.is_empty() {
                            x.as_str()
                        } else {
                            x.get(sub).and_then(Value::as_str)
                        }
                    })
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    };

    let mut t = Ticket {
        url: format!("{}/browse/{key}", base_url.trim_end_matches('/')),
        key,
        summary: s(&f, &["summary"]).to_string(),
        issue_type: s(&f, &["issuetype", "name"]).to_string(),
        status: s(&f, &["status", "name"]).to_string(),
        priority: s(&f, &["priority", "name"]).to_string(),
        labels: list("labels", ""),
        components: list("components", "name"),
        fix_versions: list("fixVersions", "name"),
        assignee: s(&f, &["assignee", "displayName"]).to_string(),
        reporter: s(&f, &["reporter", "displayName"]).to_string(),
        created: short_time(s(&f, &["created"])),
        updated: short_time(s(&f, &["updated"])),
        description: f.get("description").map(field_text).unwrap_or_default(),
        environment: f.get("environment").map(field_text).unwrap_or_default(),
        ..Default::default()
    };

    if let Some(c) = f.get("comment") {
        t.comments = c
            .get("comments")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .map(|c| Comment {
                        author: s(c, &["author", "displayName"]).to_string(),
                        created: short_time(s(c, &["created"])),
                        body: c.get("body").map(field_text).unwrap_or_default(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        t.comments_total = c
            .get("total")
            .and_then(Value::as_u64)
            .map(|n| n as usize)
            .unwrap_or(t.comments.len());
    }

    if let Some(a) = f.get("attachment").and_then(Value::as_array) {
        t.attachments = a
            .iter()
            .map(|a| Attachment {
                id: match a.get("id") {
                    Some(Value::String(x)) => x.clone(),
                    Some(Value::Number(n)) => n.to_string(),
                    _ => String::new(),
                },
                filename: s(a, &["filename"]).to_string(),
                mime_type: s(a, &["mimeType"]).to_string(),
                size: a.get("size").and_then(Value::as_u64).unwrap_or(0),
                content_url: s(a, &["content"]).to_string(),
                created: short_time(s(a, &["created"])),
                author: s(a, &["author", "displayName"]).to_string(),
                inline: false,
            })
            .collect();
    }

    if let Some(p) = f.get("parent").filter(|p| p.is_object()) {
        t.links.push(link("parent", p));
    }
    if let Some(a) = f.get("subtasks").and_then(Value::as_array) {
        t.links.extend(a.iter().map(|x| link("sub-task", x)));
    }
    if let Some(a) = f.get("issuelinks").and_then(Value::as_array) {
        for l in a {
            if let Some(o) = l.get("outwardIssue") {
                t.links.push(link(s(l, &["type", "outward"]), o));
            } else if let Some(i) = l.get("inwardIssue") {
                t.links.push(link(s(l, &["type", "inward"]), i));
            }
        }
    }

    // acceptance criteria: the configured field, a field named like one, the description
    let wanted = acceptance_field.map(|w| w.trim().to_ascii_lowercase());
    let mut ac_field: Option<String> = None;
    if let Some(obj) = f.as_object() {
        for (id, val) in obj {
            let name = name_of(id);
            let matches = match &wanted {
                Some(w) => id.to_ascii_lowercase() == *w || name.to_ascii_lowercase() == *w,
                None => name.to_ascii_lowercase().contains("acceptance"),
            };
            if matches {
                let txt = field_text(val);
                let items = criteria::items(&txt);
                if !items.is_empty() {
                    t.acceptance_criteria = items;
                    t.criteria_source = CriteriaSource::Field(name.clone());
                    ac_field = Some(id.clone());
                    break;
                }
            }
        }
        // other fields with text in them
        for (id, val) in obj {
            if !id.starts_with("customfield_") || Some(id) == ac_field.as_ref() {
                continue;
            }
            let name = name_of(id);
            if SKIP_FIELDS.contains(&name.to_ascii_lowercase().as_str()) {
                continue;
            }
            let txt = field_text(val);
            if txt.chars().filter(|c| c.is_alphabetic()).count() < 3 {
                continue;
            }
            let txt: String = txt.chars().take(4000).collect();
            t.other_fields.push((name, txt));
            if t.other_fields.len() >= 25 {
                break;
            }
        }
        t.other_fields.sort();
    }
    if t.acceptance_criteria.is_empty()
        && let Some((items, src)) = criteria::from_description(&t.description)
    {
        t.acceptance_criteria = items;
        t.criteria_source = src;
    }
    t.mark_inline();
    t
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn issue_json(base: &str) -> Value {
        json!({
            "key": "PROJ-7",
            "names": {"customfield_10035": "Acceptance Criteria", "customfield_10050": "Steps to reproduce",
                      "customfield_10019": "Rank", "customfield_10016": "Story point estimate"},
            "fields": {
                "summary": "Show the patient banner",
                "issuetype": {"name": "Story"}, "status": {"name": "In Review"}, "priority": {"name": "High"},
                "labels": ["ward", "banner"], "components": [{"name": "Charting"}],
                "assignee": {"displayName": "Dev One"}, "reporter": {"displayName": "PO Two"},
                "created": "2026-12-15T09:30:00.000+0000", "updated": "2026-12-17T10:04:12.000+0000",
                "description": {"type":"doc","version":1,"content":[
                    {"type":"paragraph","content":[{"type":"text","text":"As a nurse I want the banner."}]},
                    {"type":"mediaSingle","content":[{"type":"media","attrs":{"type":"file","id":"m1","alt":"mockup.png"}}]}]},
                "customfield_10035": {"type":"doc","version":1,"content":[{"type":"bulletList","content":[
                    {"type":"listItem","content":[{"type":"paragraph","content":[{"type":"text","text":"Banner shows name and MRN"}]}]},
                    {"type":"listItem","content":[{"type":"paragraph","content":[{"type":"text","text":"SSN is never shown"}]}]}]}]},
                "customfield_10050": "1. Open a chart\n2. Look at the top",
                "customfield_10019": "0|i0001:",
                "customfield_10016": 3.0,
                "comment": {"total": 3, "comments": [
                    {"author": {"displayName": "QA"}, "created": "2026-12-16T08:00:00.000+0000", "body": "Also check *allergies*"}]},
                "attachment": [
                    {"id": "10001", "filename": "mockup.png", "mimeType": "image/png", "size": 8,
                     "content": format!("{base}/rest/api/3/attachment/content/10001"), "created": "2026-12-15T09:31:00.000+0000",
                     "author": {"displayName": "PO Two"}},
                    {"id": "10002", "filename": "../evil.txt", "mimeType": "text/plain", "size": 5,
                     "content": "https://elsewhere.test/steal"}],
                "parent": {"key": "PROJ-1", "fields": {"summary": "Charting epic", "status": {"name": "Open"}}},
                "subtasks": [{"key": "PROJ-8", "fields": {"summary": "API", "status": {"name": "Done"}}}],
                "issuelinks": [{"type": {"inward": "is blocked by", "outward": "blocks"},
                                "inwardIssue": {"key": "PROJ-3", "fields": {"summary": "Login", "status": {"name": "Done"}}}}]
            }
        })
    }

    #[test]
    fn parses_fields_criteria_links_and_attachments() {
        let t = parse_issue(&issue_json("https://x.test"), "https://x.test/", None);
        assert_eq!(t.key, "PROJ-7");
        assert_eq!(t.url, "https://x.test/browse/PROJ-7");
        assert_eq!(t.status, "In Review");
        assert_eq!(t.components, ["Charting"]);
        assert_eq!(t.created, "2026-12-15 09:30");
        assert_eq!(
            t.acceptance_criteria,
            ["Banner shows name and MRN", "SSN is never shown"]
        );
        assert_eq!(
            t.criteria_source,
            CriteriaSource::Field("Acceptance Criteria".into())
        );
        assert_eq!(
            t.other_fields,
            [(
                "Steps to reproduce".to_string(),
                "1. Open a chart\n2. Look at the top".to_string()
            )]
        );
        assert_eq!(t.comments_total, 3);
        assert_eq!(t.comments[0].body, "Also check **allergies**");
        assert!(t.attachments[0].inline);
        let rel: Vec<String> = t
            .links
            .iter()
            .map(|l| format!("{} {}", l.relation, l.key))
            .collect();
        assert_eq!(
            rel,
            ["parent PROJ-1", "sub-task PROJ-8", "is blocked by PROJ-3"]
        );
    }

    #[test]
    fn criteria_from_the_description_when_no_field() {
        let mut v = issue_json("https://x.test");
        v["fields"]
            .as_object_mut()
            .unwrap()
            .remove("customfield_10035");
        v["fields"]["description"] =
            json!("h3. Acceptance criteria\n* shows the MRN\n* hides the SSN");
        let t = parse_issue(&v, "https://x.test", None);
        assert_eq!(t.acceptance_criteria, ["shows the MRN", "hides the SSN"]);
        assert_eq!(
            t.criteria_source,
            CriteriaSource::Section("Acceptance criteria".into())
        );
        // a configured field that is empty falls back to the description too
        let t = parse_issue(&v, "https://x.test", Some("customfield_99999"));
        assert_eq!(t.acceptance_criteria.len(), 2);
    }

    #[test]
    fn urls_and_credentials() {
        assert!(check_url("https://x.atlassian.net").is_ok());
        assert!(check_url("http://127.0.0.1:9").is_ok());
        assert!(check_url("http://jira.example.com").is_err());
        assert!(check_url("ftp://x").is_err());
        assert!(check_url("https://user@evil.test").is_err());
        let auth = JiraAuth::Basic {
            email: "a@b.test".into(),
            token: "sekret-token".into(),
        };
        assert!(!format!("{auth:?}").contains("sekret"));
    }

    /// A fake Jira: answers each request from `routes` (path prefix → status, body, where
    /// `{BASE}` becomes the server's own address) and keeps the request lines and Authorization
    /// headers it saw.
    async fn fake_jira(
        routes: Vec<(&'static str, u16, Vec<u8>)>,
    ) -> (String, Arc<Mutex<Vec<(String, String)>>>) {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen2 = seen.clone();
        let base2 = base.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = l.accept().await else {
                    return;
                };
                let mut buf = vec![0u8; 16384];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let line = req.lines().next().unwrap_or("").to_string();
                let auth = req
                    .lines()
                    .find_map(|l| {
                        l.strip_prefix("authorization: ")
                            .or_else(|| l.strip_prefix("Authorization: "))
                    })
                    .unwrap_or("")
                    .to_string();
                let path = line.split(' ').nth(1).unwrap_or("").to_string();
                seen2.lock().unwrap().push((line, auth));
                let (status, body) = routes
                    .iter()
                    .find(|(p, _, _)| path.starts_with(p))
                    .map(|(_, s, b)| {
                        let b = String::from_utf8_lossy(b).replace("{BASE}", &base2);
                        (*s, b.into_bytes())
                    })
                    .unwrap_or((
                        404,
                        br#"{"errorMessages":["Issue does not exist"]}"#.to_vec(),
                    ));
                let head = format!(
                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(head.as_bytes()).await;
                let _ = sock.write_all(&body).await;
            }
        });
        (base, seen)
    }

    #[tokio::test]
    async fn reads_an_issue_and_downloads_attachments() {
        let issue = serde_json::to_vec(&issue_json("{BASE}")).unwrap();
        let (base2, seen2) = fake_jira(vec![
            ("/rest/api/3/issue/PROJ-7", 200, issue),
            (
                "/rest/api/3/attachment/content/10001",
                200,
                b"PNGBYTES".to_vec(),
            ),
        ])
        .await;
        let mut cfg = JiraConfig::new(
            &base2,
            JiraAuth::Basic {
                email: "qa@x.test".into(),
                token: "tok-123456".into(),
            },
            3,
        )
        .unwrap();
        cfg.max_attachment_bytes = 1 << 20;
        let jira = Jira::new(cfg).unwrap();
        let t = jira.issue("proj-7").await.unwrap();
        assert_eq!(t.summary, "Show the patient banner");
        let dir = std::env::temp_dir().join(format!("pneumatic-jira-{}", std::process::id()));
        let p = jira.download(&t.attachments[0], &dir).await.unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"PNGBYTES");
        assert!(p.ends_with("10001-mockup.png"));
        // cached: a second download does not ask again
        let before = seen2.lock().unwrap().len();
        jira.download(&t.attachments[0], &dir).await.unwrap();
        assert_eq!(seen2.lock().unwrap().len(), before);
        // credentials never go to another host
        let err = jira.download(&t.attachments[1], &dir).await.unwrap_err();
        assert!(
            err.to_string().contains("not sending Jira credentials"),
            "{err}"
        );
        let reqs = seen2.lock().unwrap().clone();
        assert!(
            reqs[0]
                .0
                .starts_with("GET /rest/api/3/issue/PROJ-7?expand=names&fields=*all")
        );
        assert!(reqs.iter().all(|(_, a)| a.starts_with("Basic ")));
        // errors explain, without the token
        let err = jira.issue("PROJ-404").await.unwrap_err().to_string();
        assert!(
            err.contains("404") && err.contains("Issue does not exist"),
            "{err}"
        );
        assert!(!err.contains("tok-123456"));
        assert!(jira.issue("../../x").await.is_err());
        let _ = std::fs::remove_dir_all(dir);
    }
}
