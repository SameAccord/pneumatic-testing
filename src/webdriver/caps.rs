//! New Session capability processing: `alwaysMatch` merged with each `firstMatch`, the first
//! that names a browser pneumatic drives wins, and `goog:chromeOptions` / `ms:edgeOptions`
//! become [`LaunchOptions`](crate::LaunchOptions).

use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Map, Value, json};

use super::error::{ErrorCode, WdError};
use crate::channel::Channel;

/// Session timeouts (W3C defaults: implicit 0, page load 300 s, script 30 s; `script: None`
/// means scripts never time out).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Timeouts {
    pub implicit: Duration,
    pub page_load: Duration,
    pub script: Option<Duration>,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            implicit: Duration::ZERO,
            page_load: Duration::from_secs(300),
            script: Some(Duration::from_secs(30)),
        }
    }
}

impl Timeouts {
    pub fn to_json(self) -> Value {
        json!({
            "implicit": self.implicit.as_millis() as u64,
            "pageLoad": self.page_load.as_millis() as u64,
            "script": self.script.map(|d| d.as_millis() as u64),
        })
    }

    /// Apply a Set Timeouts body (or the `timeouts` capability) on top of these.
    pub fn update(&mut self, v: &Value) -> Result<(), WdError> {
        let obj = v
            .as_object()
            .ok_or_else(|| WdError::invalid_argument("timeouts must be an object"))?;
        let ms = |key: &str, val: &Value| -> Result<Duration, WdError> {
            val.as_u64()
                .filter(|n| *n <= 9_007_199_254_740_991)
                .map(Duration::from_millis)
                .ok_or_else(|| {
                    WdError::invalid_argument(format!(
                        "timeout `{key}` must be a whole number of milliseconds, got {val}"
                    ))
                })
        };
        for (k, val) in obj {
            match k.as_str() {
                "implicit" => self.implicit = ms(k, val)?,
                "pageLoad" => self.page_load = ms(k, val)?,
                "script" if val.is_null() => self.script = None,
                "script" => self.script = Some(ms(k, val)?),
                // JSON Wire's {"type": "implicit", "ms": 5000}
                "type" | "ms" => {}
                other => {
                    return Err(WdError::invalid_argument(format!(
                        "unknown timeout `{other}` (implicit, pageLoad, script)"
                    )));
                }
            }
        }
        if let (Some(t), Some(n)) = (obj.get("type").and_then(Value::as_str), obj.get("ms")) {
            let d = ms(t, n)?;
            match t {
                "implicit" => self.implicit = d,
                "page load" | "pageLoad" => self.page_load = d,
                "script" => self.script = Some(d),
                _ => {}
            }
        }
        Ok(())
    }
}

/// What a New Session asked for, ready to launch (or attach).
#[derive(Debug, Clone, PartialEq)]
pub struct SessionConfig {
    /// `None`: auto-detect (no browserName and no server default)
    pub channel: Option<Channel>,
    pub executable: Option<PathBuf>,
    pub headless: bool,
    pub args: Vec<String>,
    pub window_size: Option<(u32, u32)>,
    /// `goog:chromeOptions.debuggerAddress`: attach to a running browser instead of launching
    pub debugger_address: Option<String>,
    pub accept_insecure_certs: bool,
    pub page_load_strategy: String,
    pub unhandled_prompt: String,
    pub timeouts: Timeouts,
    /// How long element actions auto-wait for their element (`pneumatic:options.actionTimeout`)
    pub action_timeout: Duration,
    /// Options for the vendor key echoed in the returned capabilities
    pub vendor_key: &'static str,
}

/// Server-wide defaults and overrides (command-line flags).
#[derive(Debug, Clone, Default)]
pub struct ServerDefaults {
    /// `--browser`: every session uses this browser, whatever the client asks for
    pub force_channel: Option<Channel>,
    /// `--headless`: every session is headless
    pub force_headless: bool,
    /// Refuse sessions that name a program to run: a `binary`, or a browser switch that starts
    /// one. With `--browser`, and when other machines can reach the server.
    pub refuse_client_binary: bool,
    /// default for `pneumatic:options.actionTimeout`
    pub action_timeout: Option<Duration>,
}

/// Chromium switches whose value is a command line.
const STARTS_PROGRAMS: &[&str] = &[
    "--browser-subprocess-path",
    "--gpu-launcher",
    "--nacl-gdb",
    "--nacl-loader-cmd-prefix",
    "--ppapi-plugin-launcher",
    "--renderer-cmd-prefix",
    "--utility-cmd-prefix",
    "--zygote-cmd-prefix",
];

pub const DEFAULT_ACTION_TIMEOUT: Duration = Duration::from_secs(5);

fn browser_channel(name: &str) -> Result<Option<Channel>, String> {
    let n = name.trim().to_ascii_lowercase();
    Ok(match n.as_str() {
        "" | "any" => None,
        "chrome" | "googlechrome" | "google-chrome" => Some(Channel::Chrome),
        "msedge" | "microsoftedge" | "edge" | "microsoft-edge" => Some(Channel::Msedge),
        "chromium" => Some(Channel::Chromium),
        other => match Channel::parse(other) {
            Ok(c) => Some(c),
            Err(_) => {
                return Err(format!(
                    "pneumatic-webdriver drives Chrome and Edge; browserName `{name}` is not supported"
                ));
            }
        },
    })
}

/// Process the New Session body. Errors are `session not created` (nothing matched) or
/// `invalid argument` (malformed capabilities).
pub fn match_capabilities(body: &Value, d: &ServerDefaults) -> Result<SessionConfig, WdError> {
    let empty = Map::new();
    let (always, firsts): (&Map<String, Value>, Vec<Map<String, Value>>) = match body
        .get("capabilities")
    {
        Some(c) => {
            let always = match c.get("alwaysMatch") {
                None | Some(Value::Null) => &empty,
                Some(Value::Object(m)) => m,
                Some(_) => return Err(WdError::invalid_argument("alwaysMatch must be an object")),
            };
            let firsts = match c.get("firstMatch") {
                None | Some(Value::Null) => vec![Map::new()],
                Some(Value::Array(a)) if a.is_empty() => vec![Map::new()],
                Some(Value::Array(a)) => a
                    .iter()
                    .map(|v| {
                        v.as_object().cloned().ok_or_else(|| {
                            WdError::invalid_argument("firstMatch entries must be objects")
                        })
                    })
                    .collect::<Result<_, _>>()?,
                Some(_) => return Err(WdError::invalid_argument("firstMatch must be a list")),
            };
            (always, firsts)
        }
        // JSON Wire Protocol clients (Selenium 3)
        None => match body.get("desiredCapabilities").and_then(Value::as_object) {
            Some(m) => (m, vec![Map::new()]),
            None => (&empty, vec![Map::new()]),
        },
    };
    let mut reasons = Vec::new();
    for f in firsts {
        let mut merged = always.clone();
        for (k, v) in f {
            if merged.contains_key(&k) {
                return Err(WdError::invalid_argument(format!(
                    "capability `{k}` is in both alwaysMatch and firstMatch"
                )));
            }
            merged.insert(k, v);
        }
        match config_for(&merged, d) {
            Ok(c) => return Ok(c),
            Err(Reject::Invalid(e)) => return Err(e),
            Err(Reject::NoMatch(r)) => reasons.push(r),
        }
    }
    Err(WdError::new(
        ErrorCode::SessionNotCreated,
        format!("no capabilities matched: {}", reasons.join("; ")),
    ))
}

enum Reject {
    NoMatch(String),
    Invalid(WdError),
}

fn config_for(caps: &Map<String, Value>, d: &ServerDefaults) -> Result<SessionConfig, Reject> {
    let invalid = |m: String| Reject::Invalid(WdError::invalid_argument(m));
    let name = caps
        .get("browserName")
        .and_then(Value::as_str)
        .unwrap_or("");
    let mut channel = browser_channel(name).map_err(Reject::NoMatch)?;
    if let Some(p) = caps.get("platformName").and_then(Value::as_str) {
        let here = if cfg!(windows) {
            "windows"
        } else if cfg!(target_os = "macos") {
            "mac"
        } else {
            "linux"
        };
        let p = p.to_ascii_lowercase();
        if p != "any" && p != here && !(here == "mac" && p == "macos") {
            return Err(Reject::NoMatch(format!(
                "platformName `{p}` (this server runs on {here})"
            )));
        }
    }
    if d.force_channel.is_some() {
        channel = d.force_channel;
    }
    let edge = matches!(
        channel,
        Some(Channel::Msedge | Channel::MsedgeBeta | Channel::MsedgeDev | Channel::MsedgeCanary)
    );
    // the vendor block for this browser, else the other one (Selenium's Edge options are
    // Chromium options under another key)
    let (vendor_key, vendor) = {
        let order: [&'static str; 2] = if edge {
            ["ms:edgeOptions", "goog:chromeOptions"]
        } else {
            ["goog:chromeOptions", "ms:edgeOptions"]
        };
        let found = order.iter().find_map(|k| caps.get(*k).map(|v| (*k, v)));
        match found {
            Some((k, Value::Object(m))) => (k, m.clone()),
            Some((k, Value::Null)) => (k, Map::new()),
            Some((k, _)) => return Err(invalid(format!("{k} must be an object"))),
            None => (order[0], Map::new()),
        }
    };
    let mut cfg = SessionConfig {
        channel,
        executable: None,
        headless: d.force_headless,
        args: Vec::new(),
        window_size: None,
        debugger_address: None,
        accept_insecure_certs: caps
            .get("acceptInsecureCerts")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        page_load_strategy: caps
            .get("pageLoadStrategy")
            .and_then(Value::as_str)
            .unwrap_or("normal")
            .to_string(),
        unhandled_prompt: caps
            .get("unhandledPromptBehavior")
            .and_then(Value::as_str)
            .unwrap_or("dismiss and notify")
            .to_string(),
        timeouts: Timeouts::default(),
        action_timeout: d.action_timeout.unwrap_or(DEFAULT_ACTION_TIMEOUT),
        vendor_key,
    };
    if !["normal", "eager", "none"].contains(&cfg.page_load_strategy.as_str()) {
        return Err(invalid(format!(
            "pageLoadStrategy `{}` (normal, eager, none)",
            cfg.page_load_strategy
        )));
    }
    if let Some(t) = caps.get("timeouts") {
        cfg.timeouts.update(t).map_err(Reject::Invalid)?;
    }
    if let Some(b) = vendor.get("binary").and_then(Value::as_str)
        && !b.is_empty()
    {
        if d.refuse_client_binary {
            return Err(invalid(format!(
                "{vendor_key}.binary is not accepted: this server chooses the browser"
            )));
        }
        cfg.executable = Some(PathBuf::from(b));
    }
    if let Some(a) = vendor.get("debuggerAddress").and_then(Value::as_str) {
        cfg.debugger_address = Some(a.to_string());
    }
    if let Some(args) = vendor.get("args") {
        let args = args
            .as_array()
            .ok_or_else(|| invalid(format!("{vendor_key}.args must be a list")))?;
        for a in args {
            let a = a
                .as_str()
                .ok_or_else(|| invalid(format!("{vendor_key}.args must be strings")))?;
            let flag = format!("--{}", a.trim().trim_start_matches('-'));
            let (key, value) = match flag.split_once('=') {
                Some((k, v)) => (k.to_string(), Some(v.to_string())),
                None => (flag.clone(), None),
            };
            if d.refuse_client_binary
                && STARTS_PROGRAMS.contains(&key.to_ascii_lowercase().as_str())
            {
                return Err(invalid(format!(
                    "the browser switch {key} is not accepted: it starts another program"
                )));
            }
            match key.as_str() {
                "--headless" => cfg.headless = true,
                "--window-size" => {
                    let size = value.as_deref().and_then(|v| {
                        let (w, h) = v.split_once([',', 'x'])?;
                        Some((w.trim().parse().ok()?, h.trim().parse().ok()?))
                    });
                    match size {
                        Some(s) => cfg.window_size = Some(s),
                        None => return Err(invalid(format!("bad {flag}"))),
                    }
                }
                // the driver owns the profile and the DevTools connection
                "--user-data-dir" | "--remote-debugging-port" | "--remote-debugging-pipe" => {
                    tracing::warn!("ignoring {flag}: pneumatic-webdriver sets it itself");
                }
                _ => cfg.args.push(flag),
            }
        }
    }
    if let Some(ext) = caps.get("pneumatic:options") {
        let ext = ext
            .as_object()
            .ok_or_else(|| invalid("pneumatic:options must be an object".into()))?;
        if let Some(v) = ext.get("actionTimeout") {
            let ms = v.as_u64().ok_or_else(|| {
                invalid("pneumatic:options.actionTimeout must be milliseconds".into())
            })?;
            cfg.action_timeout = Duration::from_millis(ms);
        }
        if let Some(h) = ext.get("headless").and_then(Value::as_bool) {
            cfg.headless = h || d.force_headless;
        }
    }
    Ok(cfg)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn selenium_chrome(args: Value) -> Value {
        // what Selenium for Python 4 sends for webdriver.Remote(options=ChromeOptions())
        json!({"capabilities": {"firstMatch": [{}], "alwaysMatch": {
            "browserName": "chrome", "pageLoadStrategy": "normal",
            "goog:chromeOptions": {"extensions": [], "args": args}}}})
    }

    #[test]
    fn chrome_options_from_selenium() {
        let c = match_capabilities(
            &selenium_chrome(json!([
                "--headless=new",
                "window-size=1024,768",
                "--lang=en-GB"
            ])),
            &ServerDefaults::default(),
        )
        .unwrap();
        assert_eq!(c.channel, Some(Channel::Chrome));
        assert!(c.headless);
        assert_eq!(c.window_size, Some((1024, 768)));
        assert_eq!(c.args, vec!["--lang=en-GB".to_string()]);
        assert_eq!(c.page_load_strategy, "normal");
        assert_eq!(c.timeouts, Timeouts::default());
        assert_eq!(c.vendor_key, "goog:chromeOptions");
        assert_eq!(c.action_timeout, DEFAULT_ACTION_TIMEOUT);
        let headed =
            match_capabilities(&selenium_chrome(json!([])), &ServerDefaults::default()).unwrap();
        assert!(!headed.headless);
    }

    #[test]
    fn edge_firstmatch_and_server_overrides() {
        let body = json!({"capabilities": {
            "alwaysMatch": {"timeouts": {"implicit": 2000}},
            "firstMatch": [{"browserName": "firefox"},
                           {"browserName": "MicrosoftEdge", "ms:edgeOptions": {"binary": "C:/edge/msedge.exe", "args": ["headless"]}}]}});
        let c = match_capabilities(&body, &ServerDefaults::default()).unwrap();
        assert_eq!(c.channel, Some(Channel::Msedge));
        assert_eq!(c.executable, Some(PathBuf::from("C:/edge/msedge.exe")));
        assert!(c.headless);
        assert_eq!(c.timeouts.implicit, Duration::from_secs(2));
        assert_eq!(c.vendor_key, "ms:edgeOptions");

        let forced = ServerDefaults {
            force_channel: Some(Channel::Msedge),
            force_headless: true,
            action_timeout: Some(Duration::from_secs(1)),
            refuse_client_binary: false,
        };
        let c = match_capabilities(&selenium_chrome(json!([])), &forced).unwrap();
        assert_eq!(c.channel, Some(Channel::Msedge));
        assert!(c.headless);
        assert_eq!(c.action_timeout, Duration::from_secs(1));
    }

    #[test]
    fn a_server_that_chooses_the_browser_starts_no_other_program() {
        let locked = ServerDefaults {
            refuse_client_binary: true,
            ..ServerDefaults::default()
        };
        let binary = json!({"capabilities": {"alwaysMatch": {
            "browserName": "chrome", "goog:chromeOptions": {"binary": "C:\\evil.exe"}
        }}});
        assert!(match_capabilities(&binary, &locked).is_err());
        assert!(match_capabilities(&binary, &ServerDefaults::default()).is_ok());
        let switch = selenium_chrome(json!(["--renderer-cmd-prefix=C:\\evil.exe"]));
        assert!(match_capabilities(&switch, &locked).is_err());
        let zygote = selenium_chrome(json!(["--zygote-cmd-prefix=/tmp/evil"]));
        assert!(match_capabilities(&zygote, &locked).is_err());
        assert!(match_capabilities(&selenium_chrome(json!(["--lang=de"])), &locked).is_ok());
    }

    #[test]
    fn rejects_what_it_cannot_drive() {
        let body = json!({"capabilities": {"alwaysMatch": {"browserName": "firefox"}}});
        let e = match_capabilities(&body, &ServerDefaults::default()).unwrap_err();
        assert_eq!(e.code, ErrorCode::SessionNotCreated);
        assert!(e.message.contains("firefox"), "{}", e.message);

        let body = json!({"capabilities": {"alwaysMatch": {"browserName": "chrome"},
                                           "firstMatch": [{"browserName": "chrome"}]}});
        let e = match_capabilities(&body, &ServerDefaults::default()).unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidArgument);

        let body = json!({"capabilities": {"alwaysMatch": {"timeouts": {"implicit": -1}}}});
        let e = match_capabilities(&body, &ServerDefaults::default()).unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidArgument);
    }

    #[test]
    fn legacy_and_empty_bodies() {
        let c = match_capabilities(&json!({}), &ServerDefaults::default()).unwrap();
        assert_eq!(c.channel, None);
        let c = match_capabilities(
            &json!({"desiredCapabilities": {"browserName": "chrome", "pneumatic:options": {"actionTimeout": 0}}}),
            &ServerDefaults::default(),
        )
        .unwrap();
        assert_eq!(c.channel, Some(Channel::Chrome));
        assert_eq!(c.action_timeout, Duration::ZERO);
    }

    #[test]
    fn timeouts_update_and_json() {
        let mut t = Timeouts::default();
        t.update(&json!({"implicit": 5000, "script": null}))
            .unwrap();
        assert_eq!(t.implicit, Duration::from_secs(5));
        assert_eq!(t.script, None);
        assert_eq!(
            t.to_json(),
            json!({"implicit": 5000, "pageLoad": 300000, "script": null})
        );
        assert!(t.update(&json!({"pageLoad": "x"})).is_err());
        assert!(t.update(&json!({"bogus": 1})).is_err());
        t.update(&json!({"type": "page load", "ms": 1000})).unwrap();
        assert_eq!(t.page_load, Duration::from_secs(1));
    }
}
