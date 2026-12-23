//! W3C WebDriver errors: the spec's error codes, their HTTP status, the JSON shape clients
//! expect (`{"value": {"error", "message", "stacktrace"}}`), and the mapping from pneumatic's
//! own errors (auto-wait timeouts, page script errors) to the closest code.

use serde_json::{Value, json};

/// The error codes of the W3C WebDriver spec ("Errors" table), as sent on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorCode {
    DetachedShadowRoot,
    ElementClickIntercepted,
    ElementNotInteractable,
    InsecureCertificate,
    InvalidArgument,
    InvalidCookieDomain,
    InvalidElementState,
    InvalidSelector,
    InvalidSessionId,
    JavascriptError,
    MoveTargetOutOfBounds,
    NoSuchAlert,
    NoSuchCookie,
    NoSuchElement,
    NoSuchFrame,
    NoSuchWindow,
    NoSuchShadowRoot,
    ScriptTimeout,
    SessionNotCreated,
    StaleElementReference,
    Timeout,
    UnableToSetCookie,
    UnexpectedAlertOpen,
    UnknownCommand,
    UnknownError,
    UnknownMethod,
    UnsupportedOperation,
}

impl ErrorCode {
    pub const ALL: [ErrorCode; 27] = [
        ErrorCode::DetachedShadowRoot,
        ErrorCode::ElementClickIntercepted,
        ErrorCode::ElementNotInteractable,
        ErrorCode::InsecureCertificate,
        ErrorCode::InvalidArgument,
        ErrorCode::InvalidCookieDomain,
        ErrorCode::InvalidElementState,
        ErrorCode::InvalidSelector,
        ErrorCode::InvalidSessionId,
        ErrorCode::JavascriptError,
        ErrorCode::MoveTargetOutOfBounds,
        ErrorCode::NoSuchAlert,
        ErrorCode::NoSuchCookie,
        ErrorCode::NoSuchElement,
        ErrorCode::NoSuchFrame,
        ErrorCode::NoSuchWindow,
        ErrorCode::NoSuchShadowRoot,
        ErrorCode::ScriptTimeout,
        ErrorCode::SessionNotCreated,
        ErrorCode::StaleElementReference,
        ErrorCode::Timeout,
        ErrorCode::UnableToSetCookie,
        ErrorCode::UnexpectedAlertOpen,
        ErrorCode::UnknownCommand,
        ErrorCode::UnknownError,
        ErrorCode::UnknownMethod,
        ErrorCode::UnsupportedOperation,
    ];

    /// The code's JSON string, e.g. `no such element`.
    pub fn as_str(self) -> &'static str {
        use ErrorCode::*;
        match self {
            DetachedShadowRoot => "detached shadow root",
            ElementClickIntercepted => "element click intercepted",
            ElementNotInteractable => "element not interactable",
            InsecureCertificate => "insecure certificate",
            InvalidArgument => "invalid argument",
            InvalidCookieDomain => "invalid cookie domain",
            InvalidElementState => "invalid element state",
            InvalidSelector => "invalid selector",
            InvalidSessionId => "invalid session id",
            JavascriptError => "javascript error",
            MoveTargetOutOfBounds => "move target out of bounds",
            NoSuchAlert => "no such alert",
            NoSuchCookie => "no such cookie",
            NoSuchElement => "no such element",
            NoSuchFrame => "no such frame",
            NoSuchWindow => "no such window",
            NoSuchShadowRoot => "no such shadow root",
            ScriptTimeout => "script timeout",
            SessionNotCreated => "session not created",
            StaleElementReference => "stale element reference",
            Timeout => "timeout",
            UnableToSetCookie => "unable to set cookie",
            UnexpectedAlertOpen => "unexpected alert open",
            UnknownCommand => "unknown command",
            UnknownError => "unknown error",
            UnknownMethod => "unknown method",
            UnsupportedOperation => "unsupported operation",
        }
    }

    /// The HTTP status the spec gives the code.
    pub fn http_status(self) -> u16 {
        use ErrorCode::*;
        match self {
            ElementClickIntercepted
            | ElementNotInteractable
            | InsecureCertificate
            | InvalidArgument
            | InvalidCookieDomain
            | InvalidElementState
            | InvalidSelector => 400,
            DetachedShadowRoot
            | InvalidSessionId
            | NoSuchAlert
            | NoSuchCookie
            | NoSuchElement
            | NoSuchFrame
            | NoSuchWindow
            | NoSuchShadowRoot
            | StaleElementReference
            | UnknownCommand => 404,
            UnknownMethod => 405,
            JavascriptError
            | MoveTargetOutOfBounds
            | ScriptTimeout
            | SessionNotCreated
            | Timeout
            | UnableToSetCookie
            | UnexpectedAlertOpen
            | UnknownError
            | UnsupportedOperation => 500,
        }
    }

    /// The code for a wire string (from the page helpers), `unknown error` when unknown.
    pub fn parse(s: &str) -> ErrorCode {
        Self::ALL
            .into_iter()
            .find(|c| c.as_str() == s)
            .unwrap_or(ErrorCode::UnknownError)
    }
}

/// An error to send back to the client.
#[derive(Debug, Clone, PartialEq)]
pub struct WdError {
    pub code: ErrorCode,
    pub message: String,
}

impl WdError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn invalid_argument(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::InvalidArgument, message)
    }

    pub fn unsupported(what: &str) -> Self {
        Self::new(
            ErrorCode::UnsupportedOperation,
            format!("{what} is not supported by pneumatic-webdriver yet (see docs/webdriver.md)"),
        )
    }

    /// The response body: `{"value": {"error", "message", "stacktrace"}}`.
    pub fn body(&self) -> Value {
        json!({
            "value": {
                "error": self.code.as_str(),
                "message": self.message,
                "stacktrace": "",
            }
        })
    }

    pub fn status(&self) -> u16 {
        self.code.http_status()
    }
}

impl std::fmt::Display for WdError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code.as_str(), self.message)
    }
}

impl std::error::Error for WdError {}

/// The closest WebDriver code for an error from [`crate::Tab`]. Element actions use the
/// `ref=` selector of a known element, so "no element matches" means the element left the
/// page (stale), and the auto-wait's last reason tells interactable from intercepted.
pub fn classify(message: &str) -> ErrorCode {
    let m = message;
    if m.contains("another element would receive the click")
        || m.contains("another element covers the frame")
    {
        ErrorCode::ElementClickIntercepted
    } else if m.contains("no element matches") {
        ErrorCode::StaleElementReference
    } else if m.contains("element is not visible")
        || m.contains("element is disabled")
        || m.contains("element is moving")
    {
        ErrorCode::ElementNotInteractable
    } else if m.contains("element is not editable") || m.contains("not a file input") {
        ErrorCode::InvalidElementState
    } else if m.contains("bad selector") {
        ErrorCode::InvalidSelector
    } else if m.contains("page script error") {
        ErrorCode::JavascriptError
    } else if m.contains("net::ERR_CERT") {
        ErrorCode::InsecureCertificate
    } else if m.starts_with("Timeout ") || m.contains("timed out") {
        ErrorCode::Timeout
    } else {
        ErrorCode::UnknownError
    }
}

impl From<anyhow::Error> for WdError {
    fn from(e: anyhow::Error) -> Self {
        // the first line: the diagnosis pneumatic adds to timeouts follows on later lines
        let full = format!("{e:#}");
        WdError::new(classify(&full), full)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_round_trip_and_have_spec_statuses() {
        for c in ErrorCode::ALL {
            assert_eq!(ErrorCode::parse(c.as_str()), c);
        }
        assert_eq!(ErrorCode::parse("no such thing"), ErrorCode::UnknownError);
        assert_eq!(ErrorCode::NoSuchElement.http_status(), 404);
        assert_eq!(ErrorCode::StaleElementReference.http_status(), 404);
        assert_eq!(ErrorCode::InvalidSessionId.http_status(), 404);
        assert_eq!(ErrorCode::UnknownCommand.http_status(), 404);
        assert_eq!(ErrorCode::UnknownMethod.http_status(), 405);
        assert_eq!(ErrorCode::InvalidArgument.http_status(), 400);
        assert_eq!(ErrorCode::ElementClickIntercepted.http_status(), 400);
        assert_eq!(ErrorCode::Timeout.http_status(), 500);
        assert_eq!(ErrorCode::ScriptTimeout.http_status(), 500);
        assert_eq!(ErrorCode::JavascriptError.http_status(), 500);
    }

    #[test]
    fn error_body_has_the_spec_shape() {
        let e = WdError::new(ErrorCode::NoSuchElement, "nothing matches #x");
        assert_eq!(
            e.body(),
            json!({"value": {"error": "no such element", "message": "nothing matches #x", "stacktrace": ""}})
        );
        assert_eq!(e.status(), 404);
    }

    #[test]
    fn tab_errors_map_to_webdriver_codes() {
        let cases = [
            (
                "Timeout 5000ms waiting for `ref=x` to be stable-click: another element would receive the click: div#overlay",
                ErrorCode::ElementClickIntercepted,
            ),
            (
                "Timeout 5000ms waiting for `ref=x` to be editable: element is not visible",
                ErrorCode::ElementNotInteractable,
            ),
            (
                "Timeout 0ms waiting for `ref=x` to be enabled: element is disabled",
                ErrorCode::ElementNotInteractable,
            ),
            (
                "Timeout 0ms waiting for `ref=x` to be editable: element is not editable",
                ErrorCode::InvalidElementState,
            ),
            (
                "Timeout 10ms waiting for `ref=x` to be visible: no element matches",
                ErrorCode::StaleElementReference,
            ),
            (
                "Timeout 300000ms navigating to http://x.test/",
                ErrorCode::Timeout,
            ),
            (
                "page script error: ReferenceError: foo is not defined",
                ErrorCode::JavascriptError,
            ),
            ("something else entirely", ErrorCode::UnknownError),
        ];
        for (msg, want) in cases {
            assert_eq!(classify(msg), want, "{msg}");
        }
        let e: WdError = anyhow::anyhow!("page script error: boom").into();
        assert_eq!(e.code, ErrorCode::JavascriptError);
    }
}
