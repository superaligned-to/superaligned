use std::future::Future;

use bfm_core::access::{Access, Admin, CatalogPermit, Denied, GraphName, Need, Permit};
use serde_json::Value;

pub mod dispatch;
pub mod legacy;
mod memory_tools;
pub mod tools;

pub use dispatch::{
    RpcOutcome, call_tool, consume_list_budget, dispatch_mcp, handle_body, list_budget_remaining,
    reset_list_budgets,
};
pub use tools::{LIST_BUDGET_WINDOW_MS, LIST_PAGE_MAX, LIST_ROW_BUDGET, tools};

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

    /// The stable code clients match on, the same one the HTTP error carries.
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
            ErrKind::Internal => "internal",
        }
    }

    #[must_use]
    pub fn is_not_found(&self) -> bool {
        self.kind == ErrKind::Service(ServiceCode::NotFound)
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

/// Who calls a tool and the graph it acts on.
#[derive(Clone, Copy)]
pub struct Ctx<'a> {
    pub access: &'a Access,
    pub graph: &'a GraphName,
}

impl<'a> Ctx<'a> {
    /// The permit for scope `N` on the call's graph.
    ///
    /// # Errors
    ///
    /// A forbidden error that names the scope the caller lacks.
    pub fn permit<N: Need>(&self) -> Result<Permit<'a, N>, McpError> {
        Ok(self.access.permit(self.graph)?)
    }

    /// The catalog `admin` permit, when the caller holds that scope.
    #[must_use]
    pub fn admin(&self) -> Option<CatalogPermit<'a, Admin>> {
        self.access.catalog_permit().ok()
    }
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
    /// Runs one public HTTP route in `ROUTES`.
    fn route(&self, ctx: &Ctx<'_>, call: &RouteCall<'_>) -> impl Future<Output = McpResult> + Send;

    /// Stable per-instance identifier for scoping process-local MCP caches
    /// across restarted services in the same process.
    fn instance_id(&self) -> u64 {
        0
    }
}
