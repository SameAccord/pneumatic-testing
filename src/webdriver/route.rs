//! The WebDriver endpoint table: HTTP method and path to a [`Command`]. Pure, so the table
//! can be tested without a browser. Paths may carry the old `/wd/hub` prefix (Selenium Grid 3
//! URLs); it is ignored.

use super::error::{ErrorCode, WdError};

/// A WebDriver command with the ids taken from its path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Status,
    NewSession,
    DeleteSession,
    GetTimeouts,
    SetTimeouts,
    NavigateTo,
    GetCurrentUrl,
    Back,
    Forward,
    Refresh,
    GetTitle,
    GetWindowHandle,
    CloseWindow,
    SwitchToWindow,
    GetWindowHandles,
    NewWindow,
    SwitchToFrame,
    SwitchToParentFrame,
    GetWindowRect,
    SetWindowRect,
    MaximizeWindow,
    MinimizeWindow,
    FullscreenWindow,
    GetActiveElement,
    FindElement,
    FindElements,
    FindElementFromElement(String),
    FindElementsFromElement(String),
    FindElementFromShadowRoot(String),
    FindElementsFromShadowRoot(String),
    GetElementShadowRoot(String),
    IsElementSelected(String),
    IsElementDisplayed(String),
    GetElementAttribute(String, String),
    GetElementProperty(String, String),
    GetElementCssValue(String, String),
    GetElementText(String),
    GetElementTagName(String),
    GetElementRect(String),
    IsElementEnabled(String),
    GetComputedRole(String),
    GetComputedLabel(String),
    ElementClick(String),
    ElementClear(String),
    ElementSendKeys(String),
    GetPageSource,
    ExecuteScript,
    ExecuteAsyncScript,
    GetAllCookies,
    GetNamedCookie(String),
    AddCookie,
    DeleteCookie(String),
    DeleteAllCookies,
    PerformActions,
    ReleaseActions,
    DismissAlert,
    AcceptAlert,
    GetAlertText,
    SendAlertText,
    TakeScreenshot,
    TakeElementScreenshot(String),
    PrintPage,
    /// Selenium Grid's `se/file`: a zipped local file to type into a file input
    UploadFile,
}

/// A routed request: the command and the session id from the path, if any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Routed {
    pub command: Command,
    pub session: Option<String>,
}

/// Percent-decode one path segment (cookie and attribute names may be encoded).
pub fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2]))
        {
            out.push(h * 16 + l);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

fn split(path: &str) -> Vec<String> {
    let path = path.split(['?', '#']).next().unwrap_or("");
    let mut segs: Vec<String> = path
        .split('/')
        .filter(|s| !s.is_empty())
        .map(percent_decode)
        .collect();
    if segs.len() >= 2 && segs[0] == "wd" && segs[1] == "hub" {
        segs.drain(..2);
    }
    segs
}

/// Match one method and segment list. `None` when nothing matches.
fn table(method: &str, segs: &[&str]) -> Option<(Command, Option<String>)> {
    use Command::*;
    let s = |id: &str| Some(id.to_string());
    let e = |id: &str| id.to_string();
    Some(match (method, segs) {
        ("GET", ["status"]) => (Status, None),
        ("POST", ["session"]) => (NewSession, None),
        ("DELETE", ["session", sid]) => (DeleteSession, s(sid)),
        ("GET", ["session", sid, "timeouts"]) => (GetTimeouts, s(sid)),
        ("POST", ["session", sid, "timeouts"]) => (SetTimeouts, s(sid)),
        ("POST", ["session", sid, "url"]) => (NavigateTo, s(sid)),
        ("GET", ["session", sid, "url"]) => (GetCurrentUrl, s(sid)),
        ("POST", ["session", sid, "back"]) => (Back, s(sid)),
        ("POST", ["session", sid, "forward"]) => (Forward, s(sid)),
        ("POST", ["session", sid, "refresh"]) => (Refresh, s(sid)),
        ("GET", ["session", sid, "title"]) => (GetTitle, s(sid)),
        ("GET", ["session", sid, "window"]) => (GetWindowHandle, s(sid)),
        ("DELETE", ["session", sid, "window"]) => (CloseWindow, s(sid)),
        ("POST", ["session", sid, "window"]) => (SwitchToWindow, s(sid)),
        ("GET", ["session", sid, "window", "handles"]) => (GetWindowHandles, s(sid)),
        ("POST", ["session", sid, "window", "new"]) => (NewWindow, s(sid)),
        ("POST", ["session", sid, "frame"]) => (SwitchToFrame, s(sid)),
        ("POST", ["session", sid, "frame", "parent"]) => (SwitchToParentFrame, s(sid)),
        ("GET", ["session", sid, "window", "rect"]) => (GetWindowRect, s(sid)),
        ("POST", ["session", sid, "window", "rect"]) => (SetWindowRect, s(sid)),
        ("POST", ["session", sid, "window", "maximize"]) => (MaximizeWindow, s(sid)),
        ("POST", ["session", sid, "window", "minimize"]) => (MinimizeWindow, s(sid)),
        ("POST", ["session", sid, "window", "fullscreen"]) => (FullscreenWindow, s(sid)),
        ("GET", ["session", sid, "element", "active"]) => (GetActiveElement, s(sid)),
        ("POST", ["session", sid, "element"]) => (FindElement, s(sid)),
        ("POST", ["session", sid, "elements"]) => (FindElements, s(sid)),
        ("POST", ["session", sid, "element", id, "element"]) => {
            (FindElementFromElement(e(id)), s(sid))
        }
        ("POST", ["session", sid, "element", id, "elements"]) => {
            (FindElementsFromElement(e(id)), s(sid))
        }
        ("POST", ["session", sid, "shadow", id, "element"]) => {
            (FindElementFromShadowRoot(e(id)), s(sid))
        }
        ("POST", ["session", sid, "shadow", id, "elements"]) => {
            (FindElementsFromShadowRoot(e(id)), s(sid))
        }
        ("GET", ["session", sid, "element", id, "shadow"]) => (GetElementShadowRoot(e(id)), s(sid)),
        ("GET", ["session", sid, "element", id, "selected"]) => (IsElementSelected(e(id)), s(sid)),
        ("GET", ["session", sid, "element", id, "displayed"]) => {
            (IsElementDisplayed(e(id)), s(sid))
        }
        ("GET", ["session", sid, "element", id, "attribute", name]) => {
            (GetElementAttribute(e(id), e(name)), s(sid))
        }
        ("GET", ["session", sid, "element", id, "property", name]) => {
            (GetElementProperty(e(id), e(name)), s(sid))
        }
        ("GET", ["session", sid, "element", id, "css", name]) => {
            (GetElementCssValue(e(id), e(name)), s(sid))
        }
        ("GET", ["session", sid, "element", id, "text"]) => (GetElementText(e(id)), s(sid)),
        ("GET", ["session", sid, "element", id, "name"]) => (GetElementTagName(e(id)), s(sid)),
        ("GET", ["session", sid, "element", id, "rect"]) => (GetElementRect(e(id)), s(sid)),
        ("GET", ["session", sid, "element", id, "enabled"]) => (IsElementEnabled(e(id)), s(sid)),
        ("GET", ["session", sid, "element", id, "computedrole"]) => {
            (GetComputedRole(e(id)), s(sid))
        }
        ("GET", ["session", sid, "element", id, "computedlabel"]) => {
            (GetComputedLabel(e(id)), s(sid))
        }
        ("POST", ["session", sid, "element", id, "click"]) => (ElementClick(e(id)), s(sid)),
        ("POST", ["session", sid, "element", id, "clear"]) => (ElementClear(e(id)), s(sid)),
        ("POST", ["session", sid, "element", id, "value"]) => (ElementSendKeys(e(id)), s(sid)),
        ("GET", ["session", sid, "element", id, "screenshot"]) => {
            (TakeElementScreenshot(e(id)), s(sid))
        }
        ("GET", ["session", sid, "source"]) => (GetPageSource, s(sid)),
        ("POST", ["session", sid, "execute", "sync"]) => (ExecuteScript, s(sid)),
        ("POST", ["session", sid, "execute", "async"]) => (ExecuteAsyncScript, s(sid)),
        ("GET", ["session", sid, "cookie"]) => (GetAllCookies, s(sid)),
        ("POST", ["session", sid, "cookie"]) => (AddCookie, s(sid)),
        ("DELETE", ["session", sid, "cookie"]) => (DeleteAllCookies, s(sid)),
        ("GET", ["session", sid, "cookie", name]) => (GetNamedCookie(e(name)), s(sid)),
        ("DELETE", ["session", sid, "cookie", name]) => (DeleteCookie(e(name)), s(sid)),
        ("POST", ["session", sid, "actions"]) => (PerformActions, s(sid)),
        ("DELETE", ["session", sid, "actions"]) => (ReleaseActions, s(sid)),
        ("POST", ["session", sid, "alert", "dismiss"]) => (DismissAlert, s(sid)),
        ("POST", ["session", sid, "alert", "accept"]) => (AcceptAlert, s(sid)),
        ("GET", ["session", sid, "alert", "text"]) => (GetAlertText, s(sid)),
        ("POST", ["session", sid, "alert", "text"]) => (SendAlertText, s(sid)),
        ("GET", ["session", sid, "screenshot"]) => (TakeScreenshot, s(sid)),
        ("POST", ["session", sid, "print"]) => (PrintPage, s(sid)),
        ("POST", ["session", sid, "se", "file"]) => (UploadFile, s(sid)),
        _ => return None,
    })
}

/// Route a request. An unknown path is `unknown command` (404); a known path with another
/// method is `unknown method` (405).
pub fn route(method: &str, path: &str) -> Result<Routed, WdError> {
    let owned = split(path);
    let segs: Vec<&str> = owned.iter().map(String::as_str).collect();
    let method = method.to_ascii_uppercase();
    if let Some((command, session)) = table(&method, &segs) {
        return Ok(Routed { command, session });
    }
    if ["GET", "POST", "DELETE"]
        .iter()
        .any(|m| *m != method && table(m, &segs).is_some())
    {
        return Err(WdError::new(
            ErrorCode::UnknownMethod,
            format!("{method} is not allowed on {path}"),
        ));
    }
    Err(WdError::new(
        ErrorCode::UnknownCommand,
        format!("unknown command: {method} {path}"),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use Command::*;

    fn ok(method: &str, path: &str) -> (Command, Option<String>) {
        let r = route(method, path).unwrap_or_else(|e| panic!("{method} {path}: {e}"));
        (r.command, r.session)
    }

    #[test]
    fn routes_the_commands_selenium_sends() {
        let sid = Some("abc".to_string());
        assert_eq!(ok("GET", "/status"), (Status, None));
        assert_eq!(ok("POST", "/session"), (NewSession, None));
        assert_eq!(ok("DELETE", "/session/abc"), (DeleteSession, sid.clone()));
        assert_eq!(ok("POST", "/session/abc/url"), (NavigateTo, sid.clone()));
        assert_eq!(ok("GET", "/session/abc/url"), (GetCurrentUrl, sid.clone()));
        assert_eq!(ok("GET", "/session/abc/title"), (GetTitle, sid.clone()));
        assert_eq!(
            ok("POST", "/session/abc/element"),
            (FindElement, sid.clone())
        );
        assert_eq!(
            ok("POST", "/session/abc/elements"),
            (FindElements, sid.clone())
        );
        assert_eq!(
            ok("POST", "/session/abc/element/e1/elements"),
            (FindElementsFromElement("e1".into()), sid.clone())
        );
        assert_eq!(
            ok("GET", "/session/abc/element/active"),
            (GetActiveElement, sid.clone())
        );
        assert_eq!(
            ok("POST", "/session/abc/element/e1/click"),
            (ElementClick("e1".into()), sid.clone())
        );
        assert_eq!(
            ok("POST", "/session/abc/element/e1/value"),
            (ElementSendKeys("e1".into()), sid.clone())
        );
        assert_eq!(
            ok("GET", "/session/abc/element/e1/attribute/data-x"),
            (
                GetElementAttribute("e1".into(), "data-x".into()),
                sid.clone()
            )
        );
        assert_eq!(
            ok("GET", "/session/abc/element/e1/css/background-color"),
            (
                GetElementCssValue("e1".into(), "background-color".into()),
                sid.clone()
            )
        );
        assert_eq!(
            ok("POST", "/session/abc/execute/sync"),
            (ExecuteScript, sid.clone())
        );
        assert_eq!(
            ok("GET", "/session/abc/window/handles"),
            (GetWindowHandles, sid.clone())
        );
        assert_eq!(
            ok("POST", "/session/abc/window"),
            (SwitchToWindow, sid.clone())
        );
        assert_eq!(
            ok("DELETE", "/session/abc/window"),
            (CloseWindow, sid.clone())
        );
        assert_eq!(
            ok("POST", "/session/abc/frame/parent"),
            (SwitchToParentFrame, sid.clone())
        );
        assert_eq!(
            ok("DELETE", "/session/abc/cookie/sid%20x"),
            (DeleteCookie("sid x".into()), sid.clone())
        );
        assert_eq!(
            ok("POST", "/session/abc/se/file"),
            (UploadFile, sid.clone())
        );
        assert_eq!(ok("GET", "/session/abc/screenshot"), (TakeScreenshot, sid));
    }

    #[test]
    fn ignores_the_grid_prefix_query_and_trailing_slash() {
        assert_eq!(ok("POST", "/wd/hub/session"), (NewSession, None));
        assert_eq!(
            ok("GET", "/wd/hub/session/s1/url/?x=1"),
            (GetCurrentUrl, Some("s1".into()))
        );
        assert_eq!(ok("get", "/status"), (Status, None));
    }

    #[test]
    fn unknown_paths_and_methods_get_spec_errors() {
        let e = route("GET", "/session/abc/nothing").unwrap_err();
        assert_eq!(e.code, ErrorCode::UnknownCommand);
        assert_eq!(e.status(), 404);
        let e = route("PUT", "/session/abc/url").unwrap_err();
        assert_eq!(e.code, ErrorCode::UnknownMethod);
        assert_eq!(e.status(), 405);
        let e = route("GET", "/session").unwrap_err();
        assert_eq!(e.code, ErrorCode::UnknownMethod);
    }

    #[test]
    fn percent_decoding() {
        assert_eq!(percent_decode("a%2Fb%20c"), "a/b c");
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("%zz"), "%zz");
        assert_eq!(percent_decode("%C3%A9"), "é");
    }
}
