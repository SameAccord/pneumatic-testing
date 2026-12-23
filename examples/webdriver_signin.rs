//! Sign in to the fixture app and search a record through pneumatic-webdriver, speaking plain W3C
//! WebDriver over HTTP (the requests Selenium and other clients send), and use the rest of the
//! supported commands along the way. CI runs it against Chrome and Edge.
//!
//! ```text
//! cargo run --example fixture_server -- 127.0.0.1:8099
//! cargo run --bin pneumatic-webdriver -- --port 4444
//! cargo run --example webdriver_signin
//! ```
//!
//! Environment: WD_URL (default http://127.0.0.1:4444), FIXTURE_URL (default
//! http://127.0.0.1:8099), WD_BROWSER (chrome or msedge, default chrome), WD_HEADLESS=1 to add
//! --headless=new, WD_ARGS for more browser flags (e.g. --no-sandbox in a Linux container). The
//! fixture app's users and records are synthetic.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail, ensure};
use base64::Engine;
use serde_json::{Value, json};

const ELEMENT: &str = "element-6066-11e4-a52e-4f735466cecf";
const ENTER: &str = "\u{E007}";
const BACKSPACE: &str = "\u{E003}";

/// A WebDriver error response: its code ("no such element", "stale element reference"...).
#[derive(Debug)]
struct WdError {
    status: u16,
    error: String,
    message: String,
}

impl std::fmt::Display for WdError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "HTTP {} {}: {}", self.status, self.error, self.message)
    }
}

impl std::error::Error for WdError {}

/// The WebDriver error code of `e`, if it is one.
fn code(e: &anyhow::Error) -> Option<&str> {
    e.downcast_ref::<WdError>().map(|w| w.error.as_str())
}

/// One request on its own connection; returns the status and the JSON body.
fn http(host: &str, method: &str, path: &str, body: Option<&Value>) -> Result<(u16, Value)> {
    let mut s = TcpStream::connect(host).with_context(|| format!("connect to {host}"))?;
    s.set_read_timeout(Some(Duration::from_secs(120)))?;
    let body = body.map(Value::to_string).unwrap_or_default();
    write!(
        s,
        "{method} {path} HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json; charset=utf-8\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )?;
    let mut raw = Vec::new();
    s.read_to_end(&mut raw)?;
    let text = String::from_utf8(raw).context("response is not UTF-8")?;
    let (head, body) = text
        .split_once("\r\n\r\n")
        .ok_or_else(|| anyhow!("{method} {path}: no end of headers"))?;
    let status = head
        .split_whitespace()
        .nth(1)
        .ok_or_else(|| anyhow!("{method} {path}: no status line"))?
        .parse()?;
    let json = if body.trim().is_empty() {
        Value::Null
    } else {
        serde_json::from_str(body).with_context(|| format!("{method} {path}: body is not JSON"))?
    };
    Ok((status, json))
}

struct Wd {
    host: String,
    session: String,
}

impl Wd {
    fn cmd(&self, method: &str, path: &str, body: Option<Value>) -> Result<Value> {
        let full = format!("/session/{}{path}", self.session);
        let (status, v) = http(&self.host, method, &full, body.as_ref())?;
        let value = v.get("value").cloned().unwrap_or(Value::Null);
        if status != 200 {
            let s = |k: &str| {
                value
                    .get(k)
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string()
            };
            return Err(WdError {
                status,
                error: s("error"),
                message: s("message"),
            }
            .into());
        }
        Ok(value)
    }
    fn get(&self, path: &str) -> Result<Value> {
        self.cmd("GET", path, None)
    }
    fn post(&self, path: &str, body: Value) -> Result<Value> {
        self.cmd("POST", path, Some(body))
    }
    fn delete(&self, path: &str) -> Result<Value> {
        self.cmd("DELETE", path, None)
    }

    fn goto(&self, url: &str) -> Result<()> {
        self.post("/url", json!({ "url": url })).map(drop)
    }
    fn url(&self) -> Result<String> {
        string(self.get("/url")?)
    }
    fn title(&self) -> Result<String> {
        string(self.get("/title")?)
    }
    fn implicit_wait(&self, ms: u64) -> Result<()> {
        self.post("/timeouts", json!({ "implicit": ms })).map(drop)
    }
    fn find(&self, using: &str, value: &str) -> Result<String> {
        element_id(&self.post("/element", json!({ "using": using, "value": value }))?)
    }
    fn css(&self, selector: &str) -> Result<String> {
        self.find("css selector", selector)
    }
    fn find_all(&self, selector: &str) -> Result<Vec<String>> {
        let v = self.post(
            "/elements",
            json!({ "using": "css selector", "value": selector }),
        )?;
        v.as_array()
            .ok_or_else(|| anyhow!("not a list: {v}"))?
            .iter()
            .map(element_id)
            .collect()
    }
    fn el(&self, id: &str, what: &str) -> Result<Value> {
        self.get(&format!("/element/{id}/{what}"))
    }
    fn text(&self, id: &str) -> Result<String> {
        string(self.el(id, "text")?)
    }
    fn value(&self, id: &str) -> Result<String> {
        string(self.el(id, "property/value")?)
    }
    fn send_keys(&self, id: &str, text: &str) -> Result<()> {
        self.post(&format!("/element/{id}/value"), json!({ "text": text }))
            .map(drop)
    }
    fn click(&self, id: &str) -> Result<()> {
        self.post(&format!("/element/{id}/click"), json!({}))
            .map(drop)
    }
    fn script(&self, script: &str, args: Value) -> Result<Value> {
        self.post("/execute/sync", json!({ "script": script, "args": args }))
    }
    fn cookie(&self, name: &str) -> Result<Option<Value>> {
        match self.get(&format!("/cookie/{name}")) {
            Ok(v) => Ok(Some(v)),
            Err(e) if code(&e) == Some("no such cookie") => Ok(None),
            Err(e) => Err(e),
        }
    }
    fn handles(&self) -> Result<Vec<String>> {
        let v = self.get("/window/handles")?;
        serde_json::from_value(v).context("window handles")
    }
    fn switch_to_window(&self, handle: &str) -> Result<()> {
        self.post("/window", json!({ "handle": handle })).map(drop)
    }
    fn screenshot(&self, path: &str) -> Result<Vec<u8>> {
        let b64 = string(self.get(path)?)?;
        Ok(base64::engine::general_purpose::STANDARD.decode(b64)?)
    }
}

fn string(v: Value) -> Result<String> {
    match v {
        Value::String(s) => Ok(s),
        other => bail!("expected a string, got {other}"),
    }
}

fn element_id(v: &Value) -> Result<String> {
    v.get(ELEMENT)
        .and_then(Value::as_str)
        .map(String::from)
        .ok_or_else(|| anyhow!("not an element reference: {v}"))
}

fn element_ref(id: &str) -> Value {
    json!({ ELEMENT: id })
}

/// Poll `f` every 100 ms for up to 10 s. WebDriver errors count as "not yet".
fn wait_until(what: &str, mut f: impl FnMut() -> Result<bool>) -> Result<()> {
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        match f() {
            Ok(true) => return Ok(()),
            Ok(false) => {}
            Err(e) if code(&e).is_some() => {}
            Err(e) => return Err(e),
        }
        if Instant::now() > end {
            bail!("timed out after 10 s waiting for {what}");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn env(name: &str, default: &str) -> String {
    std::env::var(name)
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| default.to_string())
}

fn main() -> Result<()> {
    let wd_url = env("WD_URL", "http://127.0.0.1:4444");
    let host = wd_url
        .trim_start_matches("http://")
        .trim_end_matches('/')
        .to_string();
    let app = env("FIXTURE_URL", "http://127.0.0.1:8099")
        .trim_end_matches('/')
        .to_string();
    let browser = env("WD_BROWSER", "chrome");

    let mut args: Vec<String> = env("WD_ARGS", "")
        .split_whitespace()
        .map(String::from)
        .collect();
    if env("WD_HEADLESS", "") == "1" {
        args.insert(0, "--headless=new".into());
    }
    let (name, vendor) = if browser == "msedge" {
        ("MicrosoftEdge", "ms:edgeOptions")
    } else {
        ("chrome", "goog:chromeOptions")
    };
    // the shape Selenium 4 sends for webdriver.Remote(options=...)
    let caps = json!({ "capabilities": {
        "firstMatch": [{}],
        "alwaysMatch": { "browserName": name, "pageLoadStrategy": "normal", vendor: { "args": args } },
    }});

    let started = Instant::now();
    let (status, v) = http(&host, "POST", "/session", Some(&caps))?;
    ensure!(status == 200, "new session: HTTP {status}: {v}");
    let session = string(v["value"]["sessionId"].clone())?;
    let c = &v["value"]["capabilities"];
    println!(
        "session {session}: {} {}",
        c["browserName"], c["browserVersion"]
    );
    let wd = Wd {
        host: host.clone(),
        session,
    };

    let mut steps = 0;
    let result = run(&wd, &app, &mut steps);
    let quit = wd.delete("");
    match result {
        Ok(()) => {
            quit?;
            println!(
                "PASS: {steps} steps in {:.1} s",
                started.elapsed().as_secs_f64()
            );
            Ok(())
        }
        Err(e) => {
            eprintln!("FAIL after {steps} steps: {e:#}");
            Err(e)
        }
    }
}

fn run(wd: &Wd, app: &str, steps: &mut usize) -> Result<()> {
    let mut step = |name: &str| {
        *steps += 1;
        println!("  ok  {name}");
    };
    wd.implicit_wait(5000)?;

    // ---- sign in ----
    wd.goto(&format!("{app}/"))?;
    ensure!(wd.title()? == "Fixture Records", "title {:?}", wd.title()?);
    step("navigate and title");

    // the form is drawn 500 ms after load: the implicit wait finds it
    let user = wd.css("#username")?;
    wd.send_keys(&user, "clerk.sample")?;
    ensure!(wd.value(&user)? == "clerk.sample");
    wd.post(&format!("/element/{user}/clear"), json!({}))?;
    ensure!(wd.value(&user)?.is_empty());
    wd.send_keys(&user, "clerk.sample")?;
    wd.send_keys(&wd.css("input[type=password]")?, "not-a-real-password")?;
    step("find (implicit wait), send keys, clear, property");

    wd.click(&wd.find("xpath", "//button[normalize-space()='Sign in']")?)?;
    wait_until("the URL to contain /app", || Ok(wd.url()?.contains("/app")))?;
    ensure!(wd.url()? == format!("{app}/app"), "url {}", wd.url()?);
    step("click by XPath, wait for the URL");

    // ---- search: the page covers itself with an overlay twice; clicks auto-wait ----
    let record = wd.css("#record")?;
    wd.send_keys(&record, "REC-0042")?;
    let go = wd.css("#go")?;
    ensure!(wd.el(&go, "enabled")? == json!(true) && wd.el(&go, "displayed")? == json!(true));
    wd.click(&go)?;
    wait_until("the record's name", || {
        Ok(wd
            .text(&wd.css("#result .name")?)?
            .contains("Example, Alice"))
    })?;
    ensure!(wd.text(&wd.find("tag name", "h1")?)? == "Record search");
    let rows = wd.find_all("#activity tbody tr")?.len();
    ensure!(rows == 500, "{rows} activity rows");
    step("search a record through the overlay, text, find elements");

    ensure!(wd.el(&wd.find("link text", "Sign out")?, "name")? == json!("a"));
    let href = string(wd.el(&wd.find("partial link text", "Sign")?, "attribute/href")?)?;
    ensure!(href.ends_with("/logout"), "href {href}");
    ensure!(wd.el(&wd.css(".hero")?, "attribute/class")? == json!("hero"));
    let email = wd.css("[name=\"contactEmail\"]")?;
    ensure!(wd.el(&email, "property/type")? == json!("hidden"));
    ensure!(wd.el(&email, "displayed")? == json!(false));
    step("link text, partial link text, class, name, attributes, properties");

    // ---- scripts ----
    let el = wd.script("return document.querySelector('#record')", json!([]))?;
    ensure!(element_id(&el)? == record, "script returned {el}");
    let joined = wd.script(
        "return arguments[0].id + arguments[1]",
        json!([element_ref(&record), "!"]),
    )?;
    ensure!(joined == json!("record!"), "{joined}");
    let list = wd.script("return [1, 'two', {three: 3}, null]", json!([]))?;
    ensure!(list == json!([1, "two", { "three": 3 }, null]), "{list}");
    let async_v = wd.post(
        "/execute/async",
        json!({ "script": "const done = arguments[arguments.length - 1]; setTimeout(() => done(42), 50)", "args": [] }),
    )?;
    ensure!(async_v == json!(42), "{async_v}");
    match wd.script("throw new Error('boom')", json!([])) {
        Err(e) if code(&e) == Some("javascript error") && e.to_string().contains("boom") => {}
        other => bail!("expected a JavaScript error, got {other:?}"),
    }
    step("execute script: elements in and out, async, errors");

    // ---- cookies, screenshot ----
    let sid = wd.cookie("sid")?.ok_or_else(|| anyhow!("no sid cookie"))?;
    ensure!(sid["httpOnly"] == json!(true), "{sid}");
    wd.post(
        "/cookie",
        json!({ "cookie": { "name": "wd_check", "value": "1", "path": "/" } }),
    )?;
    ensure!(wd.cookie("wd_check")?.map(|c| c["value"].clone()) == Some(json!("1")));
    wd.delete("/cookie/wd_check")?;
    ensure!(wd.cookie("wd_check")?.is_none());
    let png = wd.screenshot("/screenshot")?;
    ensure!(png.starts_with(b"\x89PNG\r\n\x1a\n") && png.len() > 1000);
    ensure!(
        wd.screenshot(&format!("/element/{record}/screenshot"))?
            .starts_with(b"\x89PNG")
    );
    step("cookies, page and element screenshots");

    // ---- errors and timeouts ----
    wd.implicit_wait(0)?;
    match wd.css("#not-on-the-page") {
        Err(e) if code(&e) == Some("no such element") => {}
        other => bail!("expected no such element, got {other:?}"),
    }
    wd.post("/refresh", json!({}))?;
    match wd.value(&record) {
        Err(e) if code(&e) == Some("stale element reference") => {}
        other => bail!("expected a stale element, got {other:?}"),
    }
    wd.implicit_wait(5000)?;
    ensure!(wd.get("/timeouts")?["implicit"].as_f64() == Some(5000.0));
    step("no such element, stale element after refresh, timeouts");

    // ---- keys ----
    let record = wd.css("#record")?;
    wd.send_keys(&record, &format!("REC-0043{ENTER}"))?;
    wd.send_keys(&record, &format!("{BACKSPACE}{BACKSPACE}44"))?;
    ensure!(
        wd.value(&record)? == "REC-0044",
        "value {:?}",
        wd.value(&record)?
    );
    step("special keys");

    // ---- windows ----
    let main_window = string(wd.get("/window")?)?;
    let tab = string(wd.post("/window/new", json!({ "type": "tab" }))?["handle"].clone())?;
    wd.switch_to_window(&tab)?;
    ensure!(wd.handles()?.len() == 2);
    wd.goto(&format!("{app}/popup"))?;
    wd.click(&wd.css("#link")?)?;
    wait_until("a third window", || Ok(wd.handles()?.len() == 3))?;
    let last = wd.handles()?.pop().unwrap();
    wd.switch_to_window(&last)?;
    wait_until("the child page's title", || Ok(wd.title()? == "Child page"))?;
    ensure!(wd.text(&wd.css("#via")?)? == "link");
    wd.delete("/window")?;
    wd.switch_to_window(&main_window)?;
    ensure!(wd.handles()?.len() == 2);
    step("new window, pop-up, switch, close");

    // ---- frames ----
    wd.goto(&format!("{app}/frames"))?;
    // by name, as Selenium's switch_to.frame("editor") does: find it by id or name
    let editor = wd.css("[id=\"editor\"], [name=\"editor\"]")?;
    wd.post("/frame", json!({ "id": element_ref(&editor) }))?;
    wd.send_keys(&wd.css("#name")?, "Sample")?;
    wd.click(&wd.css("#save")?)?;
    ensure!(wd.text(&wd.css("#out")?)? == "Saved Sample");
    wd.post(
        "/frame",
        json!({ "id": element_ref(&wd.css("iframe.preview")?) }),
    )?;
    wd.click(&wd.css("#deep")?)?;
    let deep = wd.script(
        "return document.getElementById('deep').textContent",
        json!([]),
    )?;
    ensure!(deep == json!("Deep clicked"), "{deep}");
    wd.post("/frame/parent", json!({}))?;
    ensure!(wd.text(&wd.css("#out")?)? == "Saved Sample");
    wd.post("/frame", json!({ "id": null }))?;
    ensure!(wd.text(&wd.css("#top")?)? == "Top page");
    step("frames: by element, nested, parent, default content");

    // ---- file upload: send keys to a file input ----
    wd.goto(&format!("{app}/upload"))?;
    let dir = std::env::temp_dir().join(format!("pneumatic-wd-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("sample.txt");
    std::fs::write(&path, "synthetic")?;
    let sent = wd.send_keys(&wd.css("#one")?, &path.to_string_lossy());
    let files = sent.and_then(|()| wd.text(&wd.css("#files")?));
    let _ = std::fs::remove_dir_all(&dir);
    ensure!(files? == "one:sample.txt:9");
    step("file upload");

    // ---- actions ----
    wd.goto(&format!("{app}/mouse"))?;
    let dbl = wd.css("#dbl")?;
    wd.post(
        "/actions",
        json!({ "actions": [{
            "type": "pointer", "id": "mouse", "parameters": { "pointerType": "mouse" },
            "actions": [
                { "type": "pointerMove", "duration": 250, "origin": element_ref(&dbl), "x": 0, "y": 0 },
                { "type": "pointerDown", "button": 0 },
                { "type": "pointerUp", "button": 0 },
            ],
        }]}),
    )?;
    wd.delete("/actions")?;
    let log = wd.text(&wd.css("#log")?)?;
    ensure!(
        log.contains("dbl:click:1") && !log.contains("untrusted"),
        "log {log}"
    );
    step("actions: move to element and click");

    // ---- navigation history, window size, sign out ----
    wd.post("/back", json!({}))?;
    wait_until("the URL to contain /upload", || {
        Ok(wd.url()?.contains("/upload"))
    })?;
    wd.post("/forward", json!({}))?;
    wait_until("the URL to contain /mouse", || {
        Ok(wd.url()?.contains("/mouse"))
    })?;
    wd.post("/window/rect", json!({ "width": 1000, "height": 700 }))?;
    let rect = wd.get("/window/rect")?;
    ensure!(
        rect["width"].as_f64() == Some(1000.0) && rect["height"].as_f64() == Some(700.0),
        "{rect}"
    );
    step("back, forward, window size");

    wd.goto(&format!("{app}/app"))?;
    wd.click(&wd.find("link text", "Sign out")?)?;
    wait_until("the sign-in page's title", || {
        Ok(wd.title()? == "Fixture Records")
    })?;
    wait_until("the sign-in page's URL", || {
        Ok(wd.url()? == format!("{app}/"))
    })?;
    ensure!(wd.cookie("sid")?.is_none());
    step("sign out");
    Ok(())
}
