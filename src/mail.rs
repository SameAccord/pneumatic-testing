//! Email as a test step: check the mail the application sends, and send test mail into it.
//!
//! Point the application's SMTP settings at a mail catcher instead of a real mail server.
//! [Mailpit](https://mailpit.axllent.org) is the one supported here: it takes mail over SMTP
//! (port 1025), keeps it, and has a web page (port 8025) and an HTTP API that these steps read.
//! Nothing reaches a real inbox. (MailHog, the older tool, has not been updated since 2020;
//! Mailpit replaced it. [`MailCatcher`] keeps the backend behind one type so another can be
//! added.)
//!
//! ```no_run
//! # async fn demo() -> anyhow::Result<()> {
//! use std::time::Duration;
//! use pneumatic::mail::{MailCatcher, MailQuery};
//!
//! let inbox = MailCatcher::mailpit("http://testsql01:8025")?;
//! inbox.delete_all().await?;                    // start the test with an empty inbox
//! // ... the test asks the application for a password reset ...
//! let mail = inbox
//!     .wait_for(&MailQuery::to("qa.nurse@example.test").subject_contains("Reset"),
//!               Duration::from_secs(30))
//!     .await?;
//! mail.expect_body_contains("expires in 15 minutes")?;
//! let link = mail.expect_link(r"/reset\?token=")?;   // then open it in the browser
//! mail.expect_attachment("summary.pdf")?;
//! # let _ = link; Ok(()) }
//! ```
//!
//! [`SmtpSender`] sends a plain SMTP message (no TLS, no sign-in): to a catcher, or into an
//! application that reads a mailbox through a test relay. It refuses any host but this
//! computer unless told otherwise ([`SmtpSender::allow_remote`]), so a test cannot mail real
//! people by mistake.
//!
//! Messages mask addresses and personal data (see [`crate::sensitive`]); they never quote a
//! mail's body.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::command::mask;

/// Default Mailpit web address.
pub const DEFAULT_MAILPIT: &str = "http://127.0.0.1:8025";
/// Default Mailpit SMTP address.
pub const DEFAULT_SMTP: &str = "127.0.0.1:1025";

// ---------------------------------------------------------------------------------------------
// Reading: the catcher
// ---------------------------------------------------------------------------------------------

/// A mail catcher to read from.
#[derive(Debug, Clone)]
pub struct MailCatcher {
    base: url::Url,
    http: reqwest::Client,
    auth: Option<(String, String)>,
    /// how many of the newest messages a search looks through
    pub scan_limit: usize,
    /// time between looks while waiting
    pub poll: Duration,
}

/// One address on a mail.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Address {
    pub name: String,
    pub address: String,
}

/// A file attached to a mail.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    pub name: String,
    pub content_type: String,
    pub size: u64,
    /// the catcher's ID for the part, to download it with [`MailCatcher::attachment`]
    pub part: String,
}

/// A mail, as the catcher kept it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Mail {
    pub id: String,
    pub from: Address,
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    pub bcc: Vec<Address>,
    pub subject: String,
    /// when the catcher received it (RFC 3339)
    pub created: String,
    pub text: String,
    pub html: String,
    pub attachments: Vec<Attachment>,
}

/// Which mail to look for. Every condition given must hold.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MailQuery {
    /// an address on To, Cc or Bcc (case ignored)
    pub to: Option<String>,
    pub from: Option<String>,
    pub subject_contains: Option<String>,
    /// a regular expression on the subject
    pub subject_matches: Option<String>,
    /// text in the plain or HTML body
    pub body_contains: Option<String>,
    /// leave out mail whose ID is in here (see [`MailCatcher::seen`])
    #[serde(skip)]
    pub not_in: HashSet<String>,
}

impl MailQuery {
    pub fn any() -> Self {
        Self::default()
    }
    pub fn to(address: &str) -> Self {
        Self {
            to: Some(address.to_string()),
            ..Default::default()
        }
    }
    pub fn from(mut self, address: &str) -> Self {
        self.from = Some(address.to_string());
        self
    }
    pub fn subject_contains(mut self, text: &str) -> Self {
        self.subject_contains = Some(text.to_string());
        self
    }
    pub fn subject_matches(mut self, pattern: &str) -> Self {
        self.subject_matches = Some(pattern.to_string());
        self
    }
    pub fn body_contains(mut self, text: &str) -> Self {
        self.body_contains = Some(text.to_string());
        self
    }
    /// Only mail that was not there when `seen` was taken.
    pub fn newer_than(mut self, seen: &HashSet<String>) -> Self {
        self.not_in = seen.clone();
        self
    }

    /// The query as messages show it, addresses and text masked.
    pub fn describe(&self) -> String {
        let mut parts = Vec::new();
        if let Some(t) = &self.to {
            parts.push(format!("to {}", mask_addr(t)));
        }
        if let Some(f) = &self.from {
            parts.push(format!("from {}", mask_addr(f)));
        }
        if let Some(s) = &self.subject_contains {
            parts.push(format!("subject containing {}", mask(&format!("{s:?}"))));
        }
        if let Some(s) = &self.subject_matches {
            parts.push(format!("subject matching /{}/", mask(s)));
        }
        if self.body_contains.is_some() {
            parts.push("the body text given".into());
        }
        if parts.is_empty() {
            if self.not_in.is_empty() {
                "any mail"
            } else {
                "any new mail"
            }
            .into()
        } else {
            format!("mail {}", parts.join(", "))
        }
    }

    fn header_match(&self, m: &Mail) -> Result<bool> {
        if self.not_in.contains(&m.id) {
            return Ok(false);
        }
        if let Some(t) = &self.to {
            let hit =
                m.to.iter()
                    .chain(&m.cc)
                    .chain(&m.bcc)
                    .any(|a| a.address.eq_ignore_ascii_case(t.trim()));
            if !hit {
                return Ok(false);
            }
        }
        if let Some(f) = &self.from
            && !m.from.address.eq_ignore_ascii_case(f.trim())
        {
            return Ok(false);
        }
        if let Some(s) = &self.subject_contains
            && !m.subject.contains(s.as_str())
        {
            return Ok(false);
        }
        if let Some(p) = &self.subject_matches {
            let re =
                regex::Regex::new(p).with_context(|| format!("bad regular expression {p:?}"))?;
            if !re.is_match(&m.subject) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn body_match(&self, m: &Mail) -> bool {
        match &self.body_contains {
            Some(b) => m.text.contains(b.as_str()) || m.html.contains(b.as_str()),
            None => true,
        }
    }
}

impl MailCatcher {
    /// A Mailpit server by its web address (`http://host:8025`).
    pub fn mailpit(base: &str) -> Result<Self> {
        let mut base = url::Url::parse(base.trim())
            .with_context(|| format!("bad mail catcher address {base:?}"))?;
        if !matches!(base.scheme(), "http" | "https") {
            bail!("the mail catcher address must start with http:// or https://");
        }
        if !base.path().ends_with('/') {
            let p = format!("{}/", base.path());
            base.set_path(&p);
        }
        let mut b = reqwest::Client::builder().timeout(Duration::from_secs(15));
        if is_local(base.host_str().unwrap_or("")) {
            b = b.no_proxy();
        }
        Ok(Self {
            base,
            http: b.build()?,
            auth: None,
            scan_limit: 200,
            poll: Duration::from_millis(500),
        })
    }

    /// Sign in to the API (Mailpit's `--ui-auth-file`).
    pub fn basic_auth(mut self, user: &str, password: &str) -> Self {
        self.auth = Some((user.to_string(), password.to_string()));
        self
    }

    fn url(&self, path: &str) -> Result<url::Url> {
        Ok(self.base.join(path)?)
    }

    async fn send(&self, req: reqwest::RequestBuilder, what: &str) -> Result<Vec<u8>> {
        let req = match &self.auth {
            Some((u, p)) => req.basic_auth(u, Some(p)),
            None => req,
        };
        let resp = req
            .send()
            .await
            .with_context(|| format!("mail catcher at {}: {what}", self.base))?;
        let status = resp.status();
        let body = resp.bytes().await?.to_vec();
        if !status.is_success() {
            bail!(
                "mail catcher at {}: {what} answered {status}{}",
                self.base,
                if status.as_u16() == 401 {
                    " (it needs a user name and password: basic_auth)"
                } else {
                    ""
                }
            );
        }
        Ok(body)
    }

    async fn get_json(&self, path: &str, what: &str) -> Result<Value> {
        let body = self.send(self.http.get(self.url(path)?), what).await?;
        serde_json::from_slice(&body)
            .with_context(|| format!("mail catcher at {}: {what}: not JSON", self.base))
    }

    /// The newest mail, headers only (no body), newest first, up to [`Self::scan_limit`].
    pub async fn list(&self) -> Result<Vec<Mail>> {
        let v = self
            .get_json(
                &format!("api/v1/messages?limit={}", self.scan_limit),
                "listing messages",
            )
            .await?;
        Ok(v.get("messages")
            .and_then(Value::as_array)
            .map(|a| a.iter().map(mailpit_mail).collect())
            .unwrap_or_default())
    }

    /// One whole mail by ID (body and attachments included).
    pub async fn get(&self, id: &str) -> Result<Mail> {
        let v = self
            .get_json(&format!("api/v1/message/{}", seg(id)), "reading a message")
            .await?;
        Ok(mailpit_mail(&v))
    }

    /// IDs of the mail there now: pass to [`MailQuery::newer_than`] to wait only for new mail
    /// without clearing anyone else's.
    pub async fn seen(&self) -> Result<HashSet<String>> {
        Ok(self.list().await?.into_iter().map(|m| m.id).collect())
    }

    /// Every mail that matches now, newest first, bodies included.
    pub async fn find(&self, q: &MailQuery) -> Result<Vec<Mail>> {
        let mut out = Vec::new();
        for m in self.list().await? {
            if q.header_match(&m)? {
                let full = self.get(&m.id).await?;
                if q.body_match(&full) {
                    out.push(full);
                }
            }
        }
        Ok(out)
    }

    /// Wait for the first mail that matches (newest first), for up to `limit`.
    pub async fn wait_for(&self, q: &MailQuery, limit: Duration) -> Result<Mail> {
        let start = Instant::now();
        loop {
            if let Some(m) = self.find(q).await?.into_iter().next() {
                return Ok(m);
            }
            if start.elapsed() >= limit {
                let all = self.list().await.unwrap_or_default();
                return Err(anyhow!(
                    "waited {:.0} s for {} and none arrived ({} mail in the catcher{})",
                    limit.as_secs_f64(),
                    q.describe(),
                    all.len(),
                    recent(&all)
                ));
            }
            tokio::time::sleep(self.poll).await;
        }
    }

    /// Expect no matching mail to arrive within `quiet` (a mail that must not be sent).
    pub async fn expect_none(&self, q: &MailQuery, quiet: Duration) -> Result<()> {
        let start = Instant::now();
        loop {
            let found = self.find(q).await?;
            if let Some(m) = found.first() {
                bail!(
                    "expected no {}, but one arrived (subject {})",
                    q.describe(),
                    mask(&format!("{:?}", m.subject))
                );
            }
            if start.elapsed() >= quiet {
                return Ok(());
            }
            tokio::time::sleep(self.poll).await;
        }
    }

    /// How many match now.
    pub async fn count(&self, q: &MailQuery) -> Result<usize> {
        Ok(self.find(q).await?.len())
    }

    /// Download an attachment's bytes.
    pub async fn attachment(&self, mail: &Mail, name: &str) -> Result<Vec<u8>> {
        let a = mail.expect_attachment(name)?;
        self.send(
            self.http.get(self.url(&format!(
                "api/v1/message/{}/part/{}",
                seg(&mail.id),
                seg(&a.part)
            ))?),
            "downloading an attachment",
        )
        .await
    }

    /// Delete every mail in the catcher. Shared catchers: prefer [`Self::seen`] with
    /// [`MailQuery::newer_than`], or [`Self::delete`] for your own.
    pub async fn delete_all(&self) -> Result<()> {
        self.send(
            self.http.delete(self.url("api/v1/messages")?),
            "deleting messages",
        )
        .await
        .map(|_| ())
    }

    /// Delete these mails.
    pub async fn delete(&self, ids: &[String]) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let body = serde_json::to_vec(&serde_json::json!({ "IDs": ids }))?;
        self.send(
            self.http
                .delete(self.url("api/v1/messages")?)
                .header("content-type", "application/json")
                .body(body),
            "deleting messages",
        )
        .await
        .map(|_| ())
    }
}

fn seg(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

fn recent(all: &[Mail]) -> String {
    if all.is_empty() {
        return String::new();
    }
    let subjects: Vec<String> = all
        .iter()
        .take(5)
        .map(|m| {
            format!(
                "{} to {}",
                mask(&format!("{:?}", m.subject)),
                m.to.first()
                    .map(|a| mask_addr(&a.address))
                    .unwrap_or_default()
            )
        })
        .collect();
    format!("; newest: {}", subjects.join("; "))
}

fn is_local(host: &str) -> bool {
    let h = host.trim_matches(['[', ']']);
    h.eq_ignore_ascii_case("localhost")
        || h.parse::<std::net::IpAddr>()
            .map(|ip| ip.is_loopback())
            .unwrap_or(false)
}

fn mask_addr(a: &str) -> String {
    crate::sensitive::mask("email", a.trim())
}

fn s(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or("").to_string()
}

fn addr(v: &Value) -> Address {
    Address {
        name: s(v, "Name"),
        address: s(v, "Address"),
    }
}

fn addrs(v: &Value, k: &str) -> Vec<Address> {
    v.get(k)
        .and_then(Value::as_array)
        .map(|a| a.iter().map(addr).collect())
        .unwrap_or_default()
}

/// A Mailpit message (summary from the list, or the whole message).
fn mailpit_mail(v: &Value) -> Mail {
    let created = {
        let c = s(v, "Created");
        if c.is_empty() { s(v, "Date") } else { c }
    };
    Mail {
        id: s(v, "ID"),
        from: v.get("From").map(addr).unwrap_or_default(),
        to: addrs(v, "To"),
        cc: addrs(v, "Cc"),
        bcc: addrs(v, "Bcc"),
        subject: s(v, "Subject"),
        created,
        text: s(v, "Text"),
        html: s(v, "HTML"),
        attachments: v
            .get("Attachments")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .map(|p| Attachment {
                        name: s(p, "FileName"),
                        content_type: s(p, "ContentType"),
                        size: p.get("Size").and_then(Value::as_u64).unwrap_or(0),
                        part: s(p, "PartID"),
                    })
                    .collect()
            })
            .unwrap_or_default(),
    }
}

impl Mail {
    /// Every link in the mail: `href`s in the HTML, then addresses in the text, each once.
    pub fn links(&self) -> Vec<String> {
        static HREF: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
        static BARE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
        let href = HREF.get_or_init(|| {
            regex::Regex::new(r#"(?i)href\s*=\s*(?:"([^"]*)"|'([^']*)')"#).unwrap()
        });
        let bare = BARE.get_or_init(|| regex::Regex::new(r#"https?://[^\s<>"')\]]+"#).unwrap());
        let mut out: Vec<String> = Vec::new();
        let mut push = |l: String| {
            let l = l.trim().to_string();
            if !l.is_empty() && !out.contains(&l) {
                out.push(l);
            }
        };
        for c in href.captures_iter(&self.html) {
            let raw = c
                .get(1)
                .or_else(|| c.get(2))
                .map(|m| m.as_str())
                .unwrap_or("");
            push(unescape(raw));
        }
        for m in bare.find_iter(&self.text) {
            push(m.as_str().trim_end_matches(['.', ',', ';']).to_string());
        }
        out
    }

    fn fail(&self, what: &str) -> anyhow::Error {
        anyhow!(
            "mail {} (subject {}): {what}",
            self.id,
            mask(&format!("{:?}", self.subject))
        )
    }

    pub fn expect_subject_contains(&self, text: &str) -> Result<&Self> {
        if !self.subject.contains(text) {
            return Err(self.fail(&format!(
                "expected the subject to contain {}",
                mask(&format!("{text:?}"))
            )));
        }
        Ok(self)
    }

    /// The plain or HTML body contains this text.
    pub fn expect_body_contains(&self, text: &str) -> Result<&Self> {
        if !(self.text.contains(text) || self.html.contains(text)) {
            return Err(self.fail(&format!(
                "expected the body to contain {}",
                mask(&format!("{text:?}"))
            )));
        }
        Ok(self)
    }

    pub fn expect_body_not_contains(&self, text: &str) -> Result<&Self> {
        if self.text.contains(text) || self.html.contains(text) {
            return Err(self.fail(&format!(
                "expected the body not to contain {}",
                mask(&format!("{text:?}"))
            )));
        }
        Ok(self)
    }

    /// The mail went to this address (To, Cc or Bcc).
    pub fn expect_to(&self, address: &str) -> Result<&Self> {
        if !self
            .to
            .iter()
            .chain(&self.cc)
            .chain(&self.bcc)
            .any(|a| a.address.eq_ignore_ascii_case(address.trim()))
        {
            return Err(self.fail(&format!("expected it to go to {}", mask_addr(address))));
        }
        Ok(self)
    }

    /// The first link matching a regular expression.
    pub fn expect_link(&self, pattern: &str) -> Result<String> {
        let re = regex::Regex::new(pattern)
            .with_context(|| format!("bad regular expression {pattern:?}"))?;
        let links = self.links();
        links
            .iter()
            .find(|l| re.is_match(l))
            .cloned()
            .ok_or_else(|| {
                self.fail(&format!(
                    "expected a link matching /{}/ ({} link(s) in it)",
                    mask(pattern),
                    links.len()
                ))
            })
    }

    /// An attachment by file name (case ignored).
    pub fn expect_attachment(&self, name: &str) -> Result<&Attachment> {
        self.attachments
            .iter()
            .find(|a| a.name.eq_ignore_ascii_case(name))
            .ok_or_else(|| {
                let names: Vec<String> = self.attachments.iter().map(|a| mask(&a.name)).collect();
                self.fail(&format!(
                    "expected an attachment named {} (it has: {})",
                    mask(name),
                    if names.is_empty() {
                        "none".into()
                    } else {
                        names.join(", ")
                    }
                ))
            })
    }

    pub fn expect_attachments(&self, n: usize) -> Result<&Self> {
        if self.attachments.len() != n {
            return Err(self.fail(&format!(
                "expected {n} attachment(s), it has {}",
                self.attachments.len()
            )));
        }
        Ok(self)
    }
}

fn unescape(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
}

// ---------------------------------------------------------------------------------------------
// Sending: plain SMTP
// ---------------------------------------------------------------------------------------------

/// A mail to send.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OutgoingMail {
    pub from: String,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub subject: String,
    pub text: String,
    /// an HTML body as well as the text one
    pub html: Option<String>,
    #[serde(skip)]
    pub attachments: Vec<OutgoingAttachment>,
}

/// A file to attach.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OutgoingAttachment {
    pub name: String,
    pub content_type: String,
    pub bytes: Vec<u8>,
}

impl OutgoingMail {
    pub fn new(from: &str, to: &str, subject: &str, text: &str) -> Self {
        Self {
            from: from.into(),
            to: vec![to.into()],
            subject: subject.into(),
            text: text.into(),
            ..Default::default()
        }
    }
    pub fn cc(mut self, a: &str) -> Self {
        self.cc.push(a.into());
        self
    }
    pub fn html(mut self, html: &str) -> Self {
        self.html = Some(html.into());
        self
    }
    pub fn attach(mut self, name: &str, content_type: &str, bytes: Vec<u8>) -> Self {
        self.attachments.push(OutgoingAttachment {
            name: name.into(),
            content_type: content_type.into(),
            bytes,
        });
        self
    }

    /// The whole message (headers and MIME body), CRLF line endings.
    pub fn to_mime(&self) -> Result<String> {
        for a in std::iter::once(&self.from).chain(&self.to).chain(&self.cc) {
            check_addr(a)?;
        }
        if self.to.is_empty() && self.cc.is_empty() {
            bail!("the mail has no recipient");
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        let id = format!("{}.{}", now.as_nanos(), std::process::id());
        let mut h = String::new();
        h.push_str(&format!("From: <{}>\r\n", self.from));
        if !self.to.is_empty() {
            h.push_str(&format!("To: {}\r\n", angle(&self.to)));
        }
        if !self.cc.is_empty() {
            h.push_str(&format!("Cc: {}\r\n", angle(&self.cc)));
        }
        h.push_str(&format!("Subject: {}\r\n", header_text(&self.subject)));
        h.push_str(&format!("Date: {}\r\n", rfc2822(now.as_secs())));
        h.push_str(&format!(
            "Message-ID: <pneumatic.{id}@pneumatic.invalid>\r\n"
        ));
        h.push_str("MIME-Version: 1.0\r\n");
        h.push_str("X-Mailer: pneumatic\r\n");

        let text_part = |body: &str, kind: &str| {
            format!(
                "Content-Type: text/{kind}; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\n\r\n{}",
                b64_lines(body.as_bytes())
            )
        };
        let content = match &self.html {
            Some(html) => {
                let b = format!("pneumatic-alt-{id}");
                format!(
                    "Content-Type: multipart/alternative; boundary=\"{b}\"\r\n\r\n--{b}\r\n{}--{b}\r\n{}--{b}--\r\n",
                    text_part(&self.text, "plain"),
                    text_part(html, "html")
                )
            }
            None => text_part(&self.text, "plain"),
        };
        if self.attachments.is_empty() {
            h.push_str(&content);
        } else {
            let b = format!("pneumatic-mixed-{id}");
            h.push_str(&format!(
                "Content-Type: multipart/mixed; boundary=\"{b}\"\r\n\r\n--{b}\r\n{content}"
            ));
            for a in &self.attachments {
                let name = a.name.replace(['"', '\r', '\n'], "");
                let ct = if a.content_type.is_empty() {
                    "application/octet-stream"
                } else {
                    a.content_type.as_str()
                };
                h.push_str(&format!(
                    "--{b}\r\nContent-Type: {ct}; name=\"{name}\"\r\nContent-Disposition: attachment; filename=\"{name}\"\r\nContent-Transfer-Encoding: base64\r\n\r\n{}",
                    b64_lines(&a.bytes)
                ));
            }
            h.push_str(&format!("--{b}--\r\n"));
        }
        Ok(h)
    }
}

fn check_addr(a: &str) -> Result<()> {
    let a = a.trim();
    if a.is_empty()
        || !a.contains('@')
        || a.chars()
            .any(|c| c.is_whitespace() || matches!(c, '<' | '>' | ',' | ';'))
    {
        bail!("{} is not a plain email address", mask_addr(a));
    }
    Ok(())
}

fn angle(list: &[String]) -> String {
    list.iter()
        .map(|a| format!("<{}>", a.trim()))
        .collect::<Vec<_>>()
        .join(", ")
}

fn header_text(s: &str) -> String {
    let s = s.replace(['\r', '\n'], " ");
    if s.is_ascii() {
        s
    } else {
        format!(
            "=?UTF-8?B?{}?=",
            base64::engine::general_purpose::STANDARD.encode(s.as_bytes())
        )
    }
}

fn b64_lines(bytes: &[u8]) -> String {
    let enc = base64::engine::general_purpose::STANDARD.encode(bytes);
    let mut out = String::with_capacity(enc.len() + enc.len() / 76 * 2 + 2);
    for chunk in enc.as_bytes().chunks(76) {
        out.push_str(std::str::from_utf8(chunk).unwrap_or(""));
        out.push_str("\r\n");
    }
    out
}

/// `Mon, 21 Dec 2026 22:56:47 +0000`
fn rfc2822(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (y, m, d) = civil(days);
    const WD: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MO: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    format!(
        "{}, {d:02} {} {y} {:02}:{:02}:{:02} +0000",
        WD[(days.rem_euclid(7)) as usize],
        MO[(m - 1) as usize],
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// Days since 1970-01-01 to (year, month, day) (Howard Hinnant's algorithm).
fn civil(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Sends mail over plain SMTP. See the module docs.
#[derive(Debug, Clone)]
pub struct SmtpSender {
    host: String,
    port: u16,
    allow_remote: bool,
    pub timeout: Duration,
    /// the name given in `EHLO`
    pub helo: String,
}

impl SmtpSender {
    /// `host:port` (default port 25; Mailpit listens on 1025).
    pub fn new(addr: &str) -> Result<Self> {
        let addr = addr.trim();
        let (host, port) = match addr.rsplit_once(':') {
            Some((h, p)) if !h.contains(':') || h.ends_with(']') => (
                h.trim_matches(['[', ']']).to_string(),
                p.parse()
                    .with_context(|| format!("bad SMTP port in {addr:?}"))?,
            ),
            _ => (addr.trim_matches(['[', ']']).to_string(), 25),
        };
        if host.is_empty() {
            bail!("no SMTP host given");
        }
        Ok(Self {
            host,
            port,
            allow_remote: false,
            timeout: Duration::from_secs(30),
            helo: "pneumatic.invalid".into(),
        })
    }

    /// Allow a host other than this computer (a test relay or a catcher on another server).
    pub fn allow_remote(mut self, yes: bool) -> Self {
        self.allow_remote = yes;
        self
    }

    /// Send; returns the server's answer to the message (often its queue ID).
    pub async fn send(&self, mail: &OutgoingMail) -> Result<String> {
        if !self.allow_remote && !is_local(&self.host) {
            bail!(
                "SMTP host {} is not this computer; sending there needs `--smtp-allow-remote` \
                 (or `smtp-allow-remote = true` in pneumatic.toml), so a test cannot mail real \
                 people by mistake",
                self.host
            );
        }
        let data = mail.to_mime()?;
        tokio::time::timeout(self.timeout, self.dialogue(mail, &data))
            .await
            .map_err(|_| anyhow!("SMTP {}:{}: timed out", self.host, self.port))?
            .with_context(|| format!("SMTP {}:{}", self.host, self.port))
    }

    async fn dialogue(&self, mail: &OutgoingMail, data: &str) -> Result<String> {
        let stream = tokio::net::TcpStream::connect((self.host.as_str(), self.port)).await?;
        let (r, mut w) = stream.into_split();
        let mut r = BufReader::new(r);
        expect(&mut r, 220, "greeting").await?;
        w.write_all(format!("EHLO {}\r\n", self.helo).as_bytes())
            .await?;
        if reply(&mut r).await?.0 != 250 {
            w.write_all(format!("HELO {}\r\n", self.helo).as_bytes())
                .await?;
            expect(&mut r, 250, "HELO").await?;
        }
        w.write_all(format!("MAIL FROM:<{}>\r\n", mail.from.trim()).as_bytes())
            .await?;
        expect(&mut r, 250, "MAIL FROM").await?;
        for to in mail.to.iter().chain(&mail.cc) {
            w.write_all(format!("RCPT TO:<{}>\r\n", to.trim()).as_bytes())
                .await?;
            let (code, text) = reply(&mut r).await?;
            if !(250..=251).contains(&code) {
                bail!(
                    "the server refused recipient {}: {code} {}",
                    mask_addr(to),
                    mask(&text)
                );
            }
        }
        w.write_all(b"DATA\r\n").await?;
        expect(&mut r, 354, "DATA").await?;
        let mut body = String::with_capacity(data.len() + 16);
        for line in data.split("\r\n") {
            if line.starts_with('.') {
                body.push('.');
            }
            body.push_str(line);
            body.push_str("\r\n");
        }
        // `data` ends with CRLF, so the split left one empty line too many
        if body.ends_with("\r\n\r\n") {
            body.truncate(body.len() - 2);
        }
        body.push_str(".\r\n");
        w.write_all(body.as_bytes()).await?;
        let answer = expect(&mut r, 250, "the message").await?;
        let _ = w.write_all(b"QUIT\r\n").await;
        Ok(answer)
    }
}

async fn reply<R: tokio::io::AsyncBufRead + Unpin>(r: &mut R) -> Result<(u16, String)> {
    let mut text = String::new();
    loop {
        let mut line = String::new();
        if r.read_line(&mut line).await? == 0 {
            bail!("the server closed the connection");
        }
        let code: u16 = line
            .get(..3)
            .and_then(|c| c.parse().ok())
            .ok_or_else(|| anyhow!("not an SMTP reply: {}", mask(line.trim())))?;
        text.push_str(line.get(4..).unwrap_or("").trim());
        if line.as_bytes().get(3) != Some(&b'-') {
            return Ok((code, text));
        }
        text.push(' ');
    }
}

async fn expect<R: tokio::io::AsyncBufRead + Unpin>(
    r: &mut R,
    want: u16,
    at: &str,
) -> Result<String> {
    let (code, text) = reply(r).await?;
    if code != want {
        bail!(
            "{at}: expected {want}, the server said {code} {}",
            mask(&text)
        );
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::io::AsyncReadExt;
    use tokio::net::TcpListener;

    #[test]
    fn dates() {
        assert_eq!(rfc2822(0), "Thu, 01 Jan 1970 00:00:00 +0000");
        // 2026-12-21T22:56:47Z
        assert_eq!(rfc2822(1_797_893_807), "Mon, 21 Dec 2026 22:56:47 +0000");
        assert_eq!(rfc2822(951_782_400), "Tue, 29 Feb 2000 00:00:00 +0000");
    }

    #[test]
    fn mime_message() {
        let m = OutgoingMail::new(
            "qa@example.test",
            "app@example.test",
            "Résumé ready",
            "line one\n.dot",
        )
        .cc("lead@example.test")
        .html("<p>hi</p>")
        .attach("a.csv", "text/csv", b"x,y\n1,2\n".to_vec());
        let mime = m.to_mime().unwrap();
        assert!(mime.contains("From: <qa@example.test>\r\n"));
        assert!(mime.contains("To: <app@example.test>\r\nCc: <lead@example.test>\r\n"));
        assert!(mime.contains("Subject: =?UTF-8?B?"));
        assert!(mime.contains("multipart/mixed") && mime.contains("multipart/alternative"));
        assert!(mime.contains("filename=\"a.csv\""));
        assert!(mime.lines().all(|l| l.len() <= 998));
        assert!(OutgoingMail::new("bad", "x@y", "s", "t").to_mime().is_err());
        assert!(
            OutgoingMail::new("a@b", "x@y>\r\nBcc: <evil@z", "s", "t")
                .to_mime()
                .is_err()
        );
        let header_injection = OutgoingMail::new("a@b", "x@y", "hi\r\nBcc: evil@z", "t")
            .to_mime()
            .unwrap();
        assert!(!header_injection.contains("\r\nBcc:"));
    }

    #[test]
    fn links_and_checks() {
        let m = Mail {
            id: "abc".into(),
            subject: "Reset your password".into(),
            to: vec![Address {
                name: "".into(),
                address: "QA.Nurse@example.test".into(),
            }],
            html: r#"<a href="https://app.test/reset?token=1&amp;u=2">Reset</a> <a href='/help'>?</a>"#
                .into(),
            text: "Or open https://app.test/reset?token=1&u=2. Thanks".into(),
            attachments: vec![Attachment {
                name: "Summary.pdf".into(),
                content_type: "application/pdf".into(),
                size: 10,
                part: "2".into(),
            }],
            ..Default::default()
        };
        assert_eq!(
            m.links(),
            vec![
                "https://app.test/reset?token=1&u=2".to_string(),
                "/help".to_string()
            ]
        );
        assert_eq!(
            m.expect_link(r"token=").unwrap(),
            "https://app.test/reset?token=1&u=2"
        );
        m.expect_to("qa.nurse@example.test").unwrap();
        m.expect_subject_contains("Reset").unwrap();
        m.expect_body_contains("Thanks").unwrap();
        m.expect_attachment("summary.pdf").unwrap();
        m.expect_attachments(1).unwrap();
        let e = m
            .expect_to("other.person@example.test")
            .unwrap_err()
            .to_string();
        assert!(!e.contains("other.person"), "{e}");
        assert!(m.expect_link("nope").is_err());
        assert!(m.expect_body_not_contains("Thanks").is_err());
    }

    #[test]
    fn query_matching() {
        let m = Mail {
            id: "1".into(),
            from: Address {
                name: "".into(),
                address: "noreply@app.test".into(),
            },
            cc: vec![Address {
                name: "".into(),
                address: "a@b.test".into(),
            }],
            subject: "Order 42 signed".into(),
            text: "body".into(),
            ..Default::default()
        };
        assert!(MailQuery::to("A@B.test").header_match(&m).unwrap());
        assert!(
            MailQuery::any()
                .from("noreply@app.test")
                .subject_matches(r"Order \d+")
                .header_match(&m)
                .unwrap()
        );
        assert!(!MailQuery::to("x@y").header_match(&m).unwrap());
        let seen: HashSet<String> = ["1".to_string()].into();
        assert!(!MailQuery::any().newer_than(&seen).header_match(&m).unwrap());
        assert!(MailQuery::any().body_contains("bo").body_match(&m));
        assert!(
            MailQuery::any()
                .subject_matches("(")
                .header_match(&m)
                .is_err()
        );
        let d = MailQuery::to("jane.public@example.test").describe();
        assert!(!d.contains("jane.public"), "{d}");
    }

    #[test]
    fn smtp_refuses_remote_hosts_by_default() {
        let s = SmtpSender::new("mail.example.com:25").unwrap();
        let e = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(s.send(&OutgoingMail::new("a@b.test", "c@d.test", "s", "t")))
            .unwrap_err()
            .to_string();
        assert!(e.contains("--smtp-allow-remote"), "{e}");
        let s = SmtpSender::new("[::1]:1025").unwrap();
        assert_eq!((s.host.as_str(), s.port), ("::1", 1025));
        assert_eq!(SmtpSender::new("relay").unwrap().port, 25);
        assert!(is_local("localhost") && is_local("127.0.0.5") && !is_local("10.0.0.1"));
    }

    /// A tiny SMTP server: answers every command and records the message.
    async fn fake_smtp() -> (u16, Arc<Mutex<Vec<String>>>) {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let log = Arc::new(Mutex::new(Vec::new()));
        let log2 = log.clone();
        tokio::spawn(async move {
            let (s, _) = l.accept().await.unwrap();
            let (r, mut w) = s.into_split();
            let mut r = BufReader::new(r);
            w.write_all(b"220 fake ESMTP\r\n").await.unwrap();
            let mut in_data = false;
            loop {
                let mut line = String::new();
                if r.read_line(&mut line).await.unwrap_or(0) == 0 {
                    break;
                }
                log2.lock().unwrap().push(line.clone());
                if in_data {
                    if line == ".\r\n" {
                        in_data = false;
                        w.write_all(b"250 2.0.0 Ok: queued as ABC123\r\n")
                            .await
                            .unwrap();
                    }
                    continue;
                }
                let up = line.to_ascii_uppercase();
                let answer: &[u8] = if up.starts_with("EHLO") {
                    b"250-fake\r\n250-SIZE 1000000\r\n250 8BITMIME\r\n"
                } else if up.starts_with("DATA") {
                    in_data = true;
                    b"354 go ahead\r\n"
                } else if up.starts_with("QUIT") {
                    w.write_all(b"221 bye\r\n").await.unwrap();
                    break;
                } else if up.contains("REFUSE") {
                    b"550 no such user\r\n"
                } else {
                    b"250 ok\r\n"
                };
                w.write_all(answer).await.unwrap();
            }
        });
        (port, log)
    }

    #[tokio::test]
    async fn smtp_send_round_trip() {
        let (port, log) = fake_smtp().await;
        let s = SmtpSender::new(&format!("127.0.0.1:{port}")).unwrap();
        let answer = s
            .send(&OutgoingMail::new(
                "qa@example.test",
                "app@example.test",
                "Test",
                "first\n.leading dot\nlast",
            ))
            .await
            .unwrap();
        assert!(answer.contains("ABC123"), "{answer}");
        let log = log.lock().unwrap().join("");
        assert!(log.contains("MAIL FROM:<qa@example.test>"));
        assert!(log.contains("RCPT TO:<app@example.test>"));
        assert!(log.contains("Subject: Test\r\n"));
        // the body is base64, so the leading dot is inside the encoding; the message ends
        // with exactly one terminator
        assert_eq!(log.matches("\r\n.\r\n").count(), 1);

        let (port, _) = fake_smtp().await;
        let e = SmtpSender::new(&format!("127.0.0.1:{port}"))
            .unwrap()
            .send(&OutgoingMail::new(
                "qa@example.test",
                "refuse@example.test",
                "x",
                "y",
            ))
            .await
            .unwrap_err();
        assert!(format!("{e:#}").contains("refused recipient"), "{e:#}");
    }

    /// A tiny Mailpit: the list, message, part and delete endpoints, over HTTP/1.1.
    async fn fake_mailpit(messages: Value) -> (String, Arc<Mutex<Vec<String>>>) {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        let log = Arc::new(Mutex::new(Vec::new()));
        let log2 = log.clone();
        let state = Arc::new(Mutex::new(messages));
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = l.accept().await else {
                    break;
                };
                let log = log2.clone();
                let state = state.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    let head_end = loop {
                        let n = s.read(&mut tmp).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            break p + 4;
                        }
                    };
                    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
                    let len: usize = head
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|v| v.trim().parse().unwrap_or(0))
                        })
                        .unwrap_or(0);
                    while buf.len() < head_end + len {
                        let n = s.read(&mut tmp).await.unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    let body = String::from_utf8_lossy(&buf[head_end..]).to_string();
                    let first = head.lines().next().unwrap_or("").to_string();
                    log.lock().unwrap().push(format!("{first} {body}"));
                    let mut parts = first.split(' ');
                    let (method, path) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
                    let all = state.lock().unwrap().clone();
                    let (status, out): (&str, Vec<u8>) = if method == "GET"
                        && path.starts_with("/api/v1/messages")
                    {
                        let summaries: Vec<Value> = all
                            .as_array()
                            .unwrap()
                            .iter()
                            .map(|m| {
                                let mut m = m.clone();
                                let o = m.as_object_mut().unwrap();
                                o.remove("Text");
                                o.remove("HTML");
                                m
                            })
                            .collect();
                        ("200 OK", serde_json::to_vec(&serde_json::json!({"messages": summaries, "total": summaries.len()})).unwrap())
                    } else if method == "GET" && path.contains("/part/") {
                        ("200 OK", b"%PDF-1.4 fake".to_vec())
                    } else if method == "GET" && path.starts_with("/api/v1/message/") {
                        let id = path.trim_start_matches("/api/v1/message/");
                        match all.as_array().unwrap().iter().find(|m| m["ID"] == id) {
                            Some(m) => ("200 OK", serde_json::to_vec(m).unwrap()),
                            None => ("404 Not Found", b"{}".to_vec()),
                        }
                    } else if method == "DELETE" {
                        *state.lock().unwrap() = serde_json::json!([]);
                        ("200 OK", b"ok".to_vec())
                    } else {
                        ("404 Not Found", b"{}".to_vec())
                    };
                    let resp = format!(
                        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                        out.len()
                    );
                    let _ = s.write_all(resp.as_bytes()).await;
                    let _ = s.write_all(&out).await;
                    let _ = s.shutdown().await;
                });
            }
        });
        (base, log)
    }

    #[tokio::test]
    async fn mailpit_wait_find_attachment_and_delete() {
        let (base, log) = fake_mailpit(serde_json::json!([
            {
                "ID": "m2", "Subject": "Reset your password", "Created": "2026-12-21T22:00:00Z",
                "From": {"Name": "App", "Address": "noreply@app.test"},
                "To": [{"Name": "", "Address": "qa.nurse@example.test"}],
                "Cc": [], "Bcc": [],
                "Text": "Open https://app.test/reset?token=abc to reset.",
                "HTML": "<a href=\"https://app.test/reset?token=abc\">Reset</a>",
                "Attachments": [{"PartID": "2", "FileName": "summary.pdf", "ContentType": "application/pdf", "Size": 13}]
            },
            {
                "ID": "m1", "Subject": "Welcome", "Created": "2026-12-21T21:00:00Z",
                "From": {"Name": "", "Address": "noreply@app.test"},
                "To": [{"Name": "", "Address": "someone@example.test"}],
                "Text": "hi", "HTML": "", "Attachments": []
            }
        ]))
        .await;
        let mut inbox = MailCatcher::mailpit(&base).unwrap();
        inbox.poll = Duration::from_millis(20);

        let m = inbox
            .wait_for(
                &MailQuery::to("QA.Nurse@example.test").subject_contains("Reset"),
                Duration::from_secs(2),
            )
            .await
            .unwrap();
        assert_eq!(m.id, "m2");
        assert_eq!(
            m.expect_link("token=").unwrap(),
            "https://app.test/reset?token=abc"
        );
        assert_eq!(
            inbox.attachment(&m, "summary.pdf").await.unwrap(),
            b"%PDF-1.4 fake"
        );
        assert_eq!(
            inbox
                .count(&MailQuery::any().from("noreply@app.test"))
                .await
                .unwrap(),
            2
        );
        assert_eq!(
            inbox
                .count(&MailQuery::any().body_contains("reset."))
                .await
                .unwrap(),
            1
        );

        let seen = inbox.seen().await.unwrap();
        let e = inbox
            .wait_for(
                &MailQuery::any().newer_than(&seen),
                Duration::from_millis(100),
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("for any new mail and none arrived"), "{e}");
        assert!(e.contains("2 mail in the catcher"), "{e}");
        assert!(!e.contains("qa.nurse"), "addresses are masked: {e}");

        inbox
            .expect_none(
                &MailQuery::to("nobody@example.test"),
                Duration::from_millis(60),
            )
            .await
            .unwrap();
        assert!(
            inbox
                .expect_none(
                    &MailQuery::to("someone@example.test"),
                    Duration::from_millis(10)
                )
                .await
                .is_err()
        );

        inbox.delete_all().await.unwrap();
        assert!(inbox.list().await.unwrap().is_empty());
        assert!(
            log.lock()
                .unwrap()
                .iter()
                .any(|l| l.starts_with("DELETE /api/v1/messages"))
        );
    }

    #[tokio::test]
    async fn mailpit_errors_name_the_problem() {
        assert!(MailCatcher::mailpit("ftp://x").is_err());
        assert!(MailCatcher::mailpit("not a url").is_err());
        // nothing listens on port 9 here
        let inbox = MailCatcher::mailpit("http://127.0.0.1:9").unwrap();
        let e = format!("{:#}", inbox.list().await.unwrap_err());
        assert!(e.contains("mail catcher at http://127.0.0.1:9/"), "{e}");
    }
}
