//! Service error codes and the fault type every service call returns.

use crate::core::pagination::PagingError;
use crate::store::port::StoreError;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServiceCode {
    Forbidden,
    NotFound,
    BadRequest,
    Conflict,
    RateLimited,
    TooLarge,
    CursorInvalid,
    Unavailable,
}

impl ServiceCode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            ServiceCode::Forbidden => "forbidden",
            ServiceCode::NotFound => "not_found",
            ServiceCode::BadRequest => "bad_request",
            ServiceCode::Conflict => "conflict",
            ServiceCode::RateLimited => "rate_limited",
            ServiceCode::TooLarge => "too_large",
            ServiceCode::CursorInvalid => "cursor_invalid",
            ServiceCode::Unavailable => "unavailable",
        }
    }

    #[must_use]
    pub fn parse(code: &str) -> Option<Self> {
        match code {
            "forbidden" => Some(ServiceCode::Forbidden),
            "not_found" => Some(ServiceCode::NotFound),
            "bad_request" => Some(ServiceCode::BadRequest),
            "conflict" => Some(ServiceCode::Conflict),
            "rate_limited" => Some(ServiceCode::RateLimited),
            "too_large" => Some(ServiceCode::TooLarge),
            "cursor_invalid" => Some(ServiceCode::CursorInvalid),
            "unavailable" => Some(ServiceCode::Unavailable),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceError {
    pub code: ServiceCode,
    pub msg: String,
}

impl ServiceError {
    #[must_use]
    pub fn new(code: ServiceCode, msg: impl Into<String>) -> Self {
        Self {
            code,
            msg: msg.into(),
        }
    }
}

impl std::fmt::Display for ServiceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.msg)
    }
}

impl std::error::Error for ServiceError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fault {
    Service(ServiceError),
    Range(String),
    NotAllowed(String),
    Internal(String),
}

impl Fault {
    #[must_use]
    pub fn service(code: ServiceCode, msg: impl Into<String>) -> Self {
        Fault::Service(ServiceError::new(code, msg))
    }

    #[must_use]
    pub fn bad_request(msg: impl Into<String>) -> Self {
        Fault::service(ServiceCode::BadRequest, msg)
    }

    #[must_use]
    pub fn not_found(msg: impl Into<String>) -> Self {
        Fault::service(ServiceCode::NotFound, msg)
    }

    #[must_use]
    pub fn cursor_invalid(msg: impl Into<String>) -> Self {
        Fault::service(ServiceCode::CursorInvalid, msg)
    }

    #[must_use]
    pub fn range(msg: impl Into<String>) -> Self {
        Fault::Range(msg.into())
    }

    #[must_use]
    pub fn unavailable(msg: impl Into<String>) -> Self {
        Fault::service(ServiceCode::Unavailable, msg)
    }

    #[must_use]
    pub fn internal(msg: impl Into<String>) -> Self {
        Fault::Internal(msg.into())
    }

    #[must_use]
    pub fn message(&self) -> &str {
        match self {
            Fault::Service(err) => &err.msg,
            Fault::Range(msg) | Fault::NotAllowed(msg) | Fault::Internal(msg) => msg,
        }
    }
}

impl std::fmt::Display for Fault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for Fault {}

impl From<PagingError> for Fault {
    fn from(err: PagingError) -> Self {
        if err.is_cursor() {
            Fault::cursor_invalid(err.message)
        } else {
            Fault::Range(err.message)
        }
    }
}

impl From<StoreError> for Fault {
    fn from(err: StoreError) -> Self {
        if err.is_busy() {
            return Fault::service(ServiceCode::Unavailable, "storage is busy; retry shortly");
        }
        Fault::Internal(err.to_string())
    }
}

impl From<crate::core::access::Denied> for Fault {
    fn from(denied: crate::core::access::Denied) -> Self {
        Fault::service(ServiceCode::Forbidden, denied.to_string())
    }
}

impl From<ServiceError> for Fault {
    fn from(err: ServiceError) -> Self {
        Fault::Service(err)
    }
}
