use std::future::Future;

use crate::core::access::{Access, Denied, GraphName};
use serde_json::Value;

pub mod dispatch;
pub mod tools;

pub use crate::service::fault::ServiceCode;
pub use dispatch::{dispatch_mcp, dispatch_mcp_with_read_only};
pub use tools::{
    MEMORY_READ_ONLY_ENV, core_tools, is_memory_read_only_env, is_read_only_tool,
    is_read_only_tool_name, is_read_only_value, read_only_tool_message, tools,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrKind {
    Range,
    Service(ServiceCode),
    Internal,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpError {
    pub kind: ErrKind,
    pub msg: String,
}

impl McpError {
    pub fn new(kind: ErrKind, msg: impl Into<String>) -> Self {
        Self {
            kind,
            msg: msg.into(),
        }
    }

    pub fn bad_request(msg: impl Into<String>) -> Self {
        Self::new(ErrKind::Service(ServiceCode::BadRequest), msg)
    }

    pub fn range(msg: impl Into<String>) -> Self {
        Self::new(ErrKind::Range, msg)
    }

    pub fn internal(msg: impl Into<String>) -> Self {
        Self::new(ErrKind::Internal, msg)
    }

    #[must_use]
    pub fn code(&self) -> &'static str {
        match self.kind {
            ErrKind::Range | ErrKind::Service(ServiceCode::BadRequest) => "invalid_request",
            ErrKind::Service(ServiceCode::Forbidden) => "forbidden",
            ErrKind::Service(ServiceCode::NotFound) => "not_found",
            ErrKind::Service(ServiceCode::Conflict) => "conflict",
            ErrKind::Service(ServiceCode::RateLimited) => "rate_limited",
            ErrKind::Service(ServiceCode::TooLarge) => "too_large",
            ErrKind::Service(ServiceCode::CursorInvalid) => "cursor_invalid",
            ErrKind::Service(ServiceCode::Unavailable) => "unavailable",
            ErrKind::Service(ServiceCode::Warming) => "warming",
            ErrKind::Internal => "internal",
        }
    }
}

impl std::fmt::Display for McpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.msg)
    }
}

impl std::error::Error for McpError {}

impl From<Denied> for McpError {
    fn from(denied: Denied) -> Self {
        Self::new(ErrKind::Service(ServiceCode::Forbidden), denied.to_string())
    }
}

#[derive(Clone, Copy)]
pub struct Ctx<'a> {
    pub access: &'a Access,
    pub graph: &'a GraphName,
    pub core: bool,
}

pub type McpResult = Result<Value, McpError>;

pub struct RouteCall<'a> {
    pub key: &'static str,
    pub graph: Option<&'a str>,
    pub id: Option<&'a str>,
    pub query: Vec<(&'static str, String)>,
    pub body: Value,
}

pub trait McpBackend: Send + Sync {
    fn route(&self, ctx: &Ctx<'_>, call: &RouteCall<'_>) -> impl Future<Output = McpResult> + Send;

    fn route_asked(
        &self,
        ctx: &Ctx<'_>,
        call: &RouteCall<'_>,
        _asked: &Value,
    ) -> impl Future<Output = McpResult> + Send {
        self.route(ctx, call)
    }

    fn answered(
        &self,
        _ctx: &Ctx<'_>,
        _graph: Option<&str>,
        _asked: &Value,
    ) -> impl Future<Output = Result<Option<Value>, McpError>> + Send {
        std::future::ready(Ok(None))
    }
}
