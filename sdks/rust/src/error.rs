use std::error::Error as StdError;
use std::fmt;
use std::time::Duration;

/// The category of a failed call, for callers that branch on the cause.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ErrorKind {
    /// The server rejected the request as malformed.
    InvalidRequest,
    /// The server needs a bearer token and none was accepted.
    Unauthenticated,
    /// The token is valid but not allowed to do this.
    Forbidden,
    /// The resource does not exist in this namespace.
    NotFound,
    /// The request conflicts with the current state.
    Conflict,
    /// The request or the stored value is over a size limit.
    TooLarge,
    /// The server asked the caller to slow down.
    RateLimited,
    /// The cursor is unknown or expired.
    CursorInvalid,
    /// The server cannot take the request right now.
    Unavailable,
    /// The server failed while handling the request.
    Internal,
    /// The call belongs to the hosted edition and this server is the local one.
    NotAvailableOnEdition,
    /// The client configuration is invalid; nothing was sent.
    Config,
    /// No usable response arrived.
    Transport,
    /// The call ran past its timeout.
    Timeout,
    /// The response did not match the expected shape.
    Decode,
}

impl ErrorKind {
    fn describe(self) -> &'static str {
        match self {
            Self::InvalidRequest => "invalid request",
            Self::Unauthenticated => "unauthenticated",
            Self::Forbidden => "forbidden",
            Self::NotFound => "not found",
            Self::Conflict => "conflict",
            Self::TooLarge => "too large",
            Self::RateLimited => "rate limited",
            Self::CursorInvalid => "cursor invalid",
            Self::Unavailable => "unavailable",
            Self::Internal => "server error",
            Self::NotAvailableOnEdition => "not available on this edition",
            Self::Config => "invalid client configuration",
            Self::Transport => "transport failure",
            Self::Timeout => "timed out",
            Self::Decode => "unexpected response",
        }
    }

    fn from_code(code: &str) -> Option<Self> {
        Some(match code {
            "invalid_request" => Self::InvalidRequest,
            "unauthenticated" => Self::Unauthenticated,
            "forbidden" => Self::Forbidden,
            "not_found" => Self::NotFound,
            "conflict" => Self::Conflict,
            "too_large" => Self::TooLarge,
            "rate_limited" => Self::RateLimited,
            "cursor_invalid" => Self::CursorInvalid,
            "unavailable" => Self::Unavailable,
            "internal" => Self::Internal,
            "not_available_on_edition" => Self::NotAvailableOnEdition,
            _ => return None,
        })
    }

    fn from_status(status: u16) -> Self {
        match status {
            401 => Self::Unauthenticated,
            403 => Self::Forbidden,
            404 => Self::NotFound,
            409 => Self::Conflict,
            413 => Self::TooLarge,
            429 => Self::RateLimited,
            503 => Self::Unavailable,
            500..=599 => Self::Internal,
            _ => Self::InvalidRequest,
        }
    }
}

/// A failed call.
///
/// `Display` and `Debug` name the kind and the status only. They never include a
/// response body, a token or a prompt. [`Error::message`] returns the server's own
/// message for callers who choose to show it.
pub struct Error {
    kind: ErrorKind,
    status: Option<u16>,
    code: Option<String>,
    message: Option<String>,
    detail: Option<&'static str>,
    retry_after: Option<Duration>,
    request_sent: bool,
    source: Option<Box<dyn StdError + Send + Sync>>,
}

impl Error {
    fn new(kind: ErrorKind) -> Self {
        Self {
            kind,
            status: None,
            code: None,
            message: None,
            detail: None,
            retry_after: None,
            request_sent: false,
            source: None,
        }
    }

    pub(crate) fn config(detail: &'static str) -> Self {
        Self {
            detail: Some(detail),
            ..Self::new(ErrorKind::Config)
        }
    }

    pub(crate) fn invalid_request(detail: &'static str) -> Self {
        Self {
            detail: Some(detail),
            ..Self::new(ErrorKind::InvalidRequest)
        }
    }

    pub(crate) fn too_large(detail: &'static str) -> Self {
        Self {
            detail: Some(detail),
            ..Self::new(ErrorKind::TooLarge)
        }
    }

    pub(crate) fn decode(status: u16, error: &serde_json::Error) -> Self {
        let detail = match error.classify() {
            serde_json::error::Category::Syntax | serde_json::error::Category::Eof => {
                "the response is not valid json"
            }
            serde_json::error::Category::Data => "the response does not match the expected shape",
            serde_json::error::Category::Io => "the response could not be read",
        };
        Self {
            status: Some(status),
            detail: Some(detail),
            request_sent: true,
            ..Self::new(ErrorKind::Decode)
        }
    }

    pub(crate) fn unexpected_status(status: u16) -> Self {
        Self {
            status: Some(status),
            detail: Some("the server answered with a status this call does not expect"),
            request_sent: true,
            ..Self::new(ErrorKind::Transport)
        }
    }

    pub(crate) fn oversized_response() -> Self {
        Self {
            detail: Some("the response is over the size limit"),
            request_sent: true,
            ..Self::new(ErrorKind::TooLarge)
        }
    }

    pub(crate) fn transport(error: reqwest::Error) -> Self {
        let error = error.without_url();
        let kind = if error.is_timeout() {
            ErrorKind::Timeout
        } else {
            ErrorKind::Transport
        };
        Self {
            request_sent: !(error.is_connect() || error.is_builder()),
            source: Some(Box::new(error)),
            ..Self::new(kind)
        }
    }

    pub(crate) fn from_response(status: u16, retry_after: Option<Duration>, body: &[u8]) -> Self {
        let envelope = serde_json::from_slice::<serde_json::Value>(body)
            .ok()
            .and_then(|v| v.get("error").cloned());
        let text = |key: &str| {
            envelope
                .as_ref()
                .and_then(|e| e.get(key))
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        };
        let code = text("code");
        let kind = code
            .as_deref()
            .and_then(ErrorKind::from_code)
            .unwrap_or_else(|| ErrorKind::from_status(status));
        Self {
            status: Some(status),
            code,
            message: text("message"),
            retry_after,
            request_sent: true,
            ..Self::new(kind)
        }
    }

    /// The category of the failure.
    pub fn kind(&self) -> ErrorKind {
        self.kind
    }

    /// The HTTP status, when a response arrived.
    pub fn status(&self) -> Option<u16> {
        self.status
    }

    /// The server's error code, such as `not_found`, when it sent one.
    pub fn code(&self) -> Option<&str> {
        self.code.as_deref()
    }

    /// The server's own message. It can name request details, so show it with care.
    pub fn message(&self) -> Option<&str> {
        self.message.as_deref()
    }

    /// How long the server asked the caller to wait, for a rate-limited call.
    pub fn retry_after(&self) -> Option<Duration> {
        self.retry_after
    }

    /// Whether the request may have reached the server.
    ///
    /// It is `false` only when nothing was sent: a configuration error, an
    /// oversized body or a connection that never opened.
    pub fn request_sent(&self) -> bool {
        self.request_sent
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.kind.describe())?;
        if let Some(detail) = self.detail {
            write!(f, ": {detail}")?;
        }
        if let Some(status) = self.status {
            write!(f, " (status {status})")?;
        }
        Ok(())
    }
}

impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Error")
            .field("kind", &self.kind)
            .field("status", &self.status)
            .field("code", &self.code)
            .field("request_sent", &self.request_sent)
            .finish()
    }
}

impl StdError for Error {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match &self.source {
            Some(e) => Some(e.as_ref()),
            None => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(code: &str, message: &str) -> Vec<u8> {
        serde_json::json!({"error": {"code": code, "message": message}})
            .to_string()
            .into_bytes()
    }

    #[test]
    fn a_server_code_decides_the_kind() {
        for (code, kind) in [
            ("invalid_request", ErrorKind::InvalidRequest),
            ("unauthenticated", ErrorKind::Unauthenticated),
            ("forbidden", ErrorKind::Forbidden),
            ("not_found", ErrorKind::NotFound),
            ("conflict", ErrorKind::Conflict),
            ("too_large", ErrorKind::TooLarge),
            ("rate_limited", ErrorKind::RateLimited),
            ("cursor_invalid", ErrorKind::CursorInvalid),
            ("unavailable", ErrorKind::Unavailable),
            ("internal", ErrorKind::Internal),
            ("not_available_on_edition", ErrorKind::NotAvailableOnEdition),
        ] {
            let err = Error::from_response(400, None, &body(code, "m"));
            assert_eq!(err.kind(), kind, "{code}");
            assert_eq!(err.code(), Some(code));
        }
    }

    #[test]
    fn the_status_decides_the_kind_without_an_envelope() {
        for (status, kind) in [
            (400, ErrorKind::InvalidRequest),
            (401, ErrorKind::Unauthenticated),
            (403, ErrorKind::Forbidden),
            (404, ErrorKind::NotFound),
            (409, ErrorKind::Conflict),
            (413, ErrorKind::TooLarge),
            (429, ErrorKind::RateLimited),
            (503, ErrorKind::Unavailable),
            (500, ErrorKind::Internal),
            (502, ErrorKind::Internal),
        ] {
            let err = Error::from_response(status, None, b"<html>nope</html>");
            assert_eq!(err.kind(), kind, "{status}");
            assert_eq!(err.status(), Some(status));
            assert_eq!(err.code(), None);
        }
    }

    #[test]
    fn an_unknown_code_falls_back_to_the_status() {
        let err = Error::from_response(404, None, &body("brand_new", "m"));
        assert_eq!(err.kind(), ErrorKind::NotFound);
        assert_eq!(err.code(), Some("brand_new"));
    }

    #[test]
    fn display_and_debug_never_carry_the_body() {
        let err = Error::from_response(400, None, &body("invalid_request", "secret-prompt-text"));
        assert_eq!(err.message(), Some("secret-prompt-text"));
        assert!(!err.to_string().contains("secret-prompt-text"));
        assert!(!format!("{err:?}").contains("secret-prompt-text"));
        assert_eq!(err.to_string(), "invalid request (status 400)");
    }

    #[test]
    fn a_decode_error_does_not_echo_the_value() {
        let bad = serde_json::from_str::<u32>("\"secret-value\"");
        let Err(source) = bad else {
            panic!("expected a decode failure");
        };
        let err = Error::decode(200, &source);
        assert!(!err.to_string().contains("secret-value"));
        assert!(std::error::Error::source(&err).is_none());
        assert_eq!(err.kind(), ErrorKind::Decode);
    }

    #[test]
    fn the_error_is_send_sync_and_static() {
        fn check<T: Send + Sync + 'static>() {}
        check::<Error>();
    }
}
