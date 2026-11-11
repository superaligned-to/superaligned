use std::future::Future;

use memory_core::access::AccessContext;
use memory_core::js_json::JsonValue;

pub mod dispatch;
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

pub type McpResult = Result<JsonValue, McpError>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    User,
    Assistant,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DiagnoseRecallReq {
    pub prompt: Option<String>,
    pub mode: Option<String>,
    pub namespace: Option<String>,
    pub combinations: Option<Vec<JsonValue>>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ImportReq {
    pub slug: Option<String>,
    pub text: Option<String>,
    pub title: Option<String>,
    pub max_chunks: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ObserveReq {
    pub session_key: String,
    pub role: Role,
    pub content: String,
    pub flush: Option<bool>,
    pub harness_event: Option<String>,
    pub observed_at: Option<String>,
    pub turn_id: Option<String>,
    pub workspace: Option<String>,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WriteReq {
    pub content: String,
    pub category: String,
    pub subject: Option<String>,
    pub session_key: Option<String>,
    pub entity_ref: Option<String>,
    pub structured_attributes: Option<Vec<(String, String)>>,
    pub idempotency_key: Option<String>,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RecallReq {
    pub prompt: String,
    pub session_key: Option<JsonValue>,
    pub semantic_budget_ms: Option<JsonValue>,
    pub as_of: Option<String>,
    pub limit: Option<f64>,
    pub harness_event: Option<String>,
    pub with_memories: bool,
    pub workspace: Option<String>,
    pub include_source: Option<bool>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RecallFeedbackReq {
    pub memory_ids: Option<JsonValue>,
    pub verdict: Option<JsonValue>,
    pub session_key: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SearchReq {
    pub cursor: Option<String>,
    pub text: String,
    pub limit: Option<f64>,
    pub namespace: Option<String>,
    pub verbose: Option<bool>,
    pub entity_ref: Option<String>,
    pub category: Option<String>,
    pub subject: Option<String>,
    pub thread_id: Option<String>,
    pub since: Option<String>,
    pub until: Option<String>,
    pub sort: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ListReq {
    pub limit: f64,
    pub namespace: Option<String>,
    pub search: Option<String>,
    pub cursor: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CountReq {
    pub group_by: String,
    pub namespace: Option<String>,
    pub category: Option<String>,
    pub entity_ref: Option<String>,
    pub since: Option<String>,
    pub until: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChangesReq {
    pub namespace: Option<String>,
    pub since: Option<String>,
    pub until: Option<String>,
    pub cursor: Option<String>,
    pub limit: Option<f64>,
}

pub struct RouteCall<'a> {
    pub key: &'static str,
    pub id: Option<&'a str>,
    pub query: Vec<(&'static str, String)>,
    pub body: JsonValue,
}

pub trait McpBackend: Send + Sync {
    fn diagnose_recall(
        &self,
        access: &AccessContext<'_>,
        req: &DiagnoseRecallReq,
    ) -> impl Future<Output = McpResult> + Send;
    fn probe_status(
        &self,
        access: &AccessContext<'_>,
        job_id: Option<&str>,
    ) -> impl Future<Output = McpResult> + Send;
    fn start_import(
        &self,
        access: &AccessContext<'_>,
        req: &ImportReq,
    ) -> impl Future<Output = McpResult> + Send;
    fn import_status(
        &self,
        access: &AccessContext<'_>,
        job_id: Option<&str>,
    ) -> impl Future<Output = McpResult> + Send;
    fn observe(
        &self,
        access: &AccessContext<'_>,
        req: &ObserveReq,
    ) -> impl Future<Output = McpResult> + Send;
    fn write(
        &self,
        access: &AccessContext<'_>,
        req: &WriteReq,
    ) -> impl Future<Output = McpResult> + Send;
    fn recall(
        &self,
        access: &AccessContext<'_>,
        req: &RecallReq,
    ) -> impl Future<Output = McpResult> + Send;
    fn recall_feedback(
        &self,
        access: &AccessContext<'_>,
        req: &RecallFeedbackReq,
    ) -> impl Future<Output = McpResult> + Send;
    fn search_page(
        &self,
        access: &AccessContext<'_>,
        req: &SearchReq,
    ) -> impl Future<Output = McpResult> + Send;
    fn list_memories(
        &self,
        access: &AccessContext<'_>,
        req: &ListReq,
    ) -> impl Future<Output = McpResult> + Send;
    fn get(
        &self,
        access: &AccessContext<'_>,
        id: Option<&JsonValue>,
    ) -> impl Future<Output = McpResult> + Send;
    fn get_projected(
        &self,
        access: &AccessContext<'_>,
        id: &str,
    ) -> impl Future<Output = McpResult> + Send;
    fn forget(
        &self,
        access: &AccessContext<'_>,
        id: Option<&JsonValue>,
    ) -> impl Future<Output = Result<(), McpError>> + Send;
    /// Runs one HTTP route for a tool that is a plain view of it.
    fn route(
        &self,
        access: &AccessContext<'_>,
        call: &RouteCall<'_>,
    ) -> impl Future<Output = McpResult> + Send;
    fn list_namespaces(
        &self,
        access: &AccessContext<'_>,
    ) -> impl Future<Output = Result<Vec<String>, McpError>> + Send;
    fn count_memories(
        &self,
        access: &AccessContext<'_>,
        req: &CountReq,
    ) -> impl Future<Output = McpResult> + Send;
    fn changes(
        &self,
        access: &AccessContext<'_>,
        req: &ChangesReq,
    ) -> impl Future<Output = McpResult> + Send;
}
