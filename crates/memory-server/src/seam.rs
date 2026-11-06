use std::future::Future;
use std::pin::Pin;

use memory_core::access::AccessContext;
use memory_core::js_json::JsonValue;

use crate::transport::ParsedUrl;

pub type Fut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fail {
    pub status: u16,
    pub message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServiceCode {
    Forbidden,
    NotFound,
    BadRequest,
    Conflict,
    RateLimited,
    TooLarge,
}

impl Fail {
    #[must_use]
    pub fn new(status: u16, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }

    #[must_use]
    pub fn service(code: ServiceCode, message: impl Into<String>) -> Self {
        let status = match code {
            ServiceCode::Forbidden => 403,
            ServiceCode::NotFound => 404,
            ServiceCode::Conflict => 409,
            ServiceCode::RateLimited => 429,
            ServiceCode::TooLarge => 413,
            ServiceCode::BadRequest => 400,
        };
        Self::new(status, message)
    }

    #[must_use]
    pub fn range(message: impl Into<String>) -> Self {
        Self::new(400, message)
    }

    #[must_use]
    pub fn other(message: impl Into<String>) -> Self {
        Self::new(500, message)
    }
}

pub enum Out {
    Json(JsonValue),
    Paged {
        body: JsonValue,
        next_cursor: Option<String>,
        total: u64,
        limit: u64,
    },
}

pub struct Call<'a> {
    pub key: &'a str,
    pub access: &'a AccessContext<'a>,
    pub body: &'a JsonValue,
    pub url: &'a ParsedUrl,
}

pub struct McpCall<'a> {
    pub access: &'a AccessContext<'a>,
    pub rpc: &'a JsonValue,
}

pub trait Backend: Send + Sync + 'static {
    fn refresh(&self) -> Fut<'_, Result<(), Fail>>;
    fn call<'a>(&'a self, call: &'a Call<'a>) -> Fut<'a, Result<Out, Fail>>;
    fn mcp<'a>(&'a self, call: &'a McpCall<'a>) -> Fut<'a, Result<JsonValue, Fail>>;
}
