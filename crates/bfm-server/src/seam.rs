use std::future::Future;
use std::pin::Pin;

use bfm_core::access::{AccessContext, Capabilities};
use bfm_core::js_json::JsonValue;
use bfm_service::agent_identity::AgentIdentity;

use crate::pipeline::Head;
use crate::reply::Reply;
use crate::transport::ParsedUrl;

pub type Fut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub const CURSOR_INVALID: &str = "cursor_invalid";

pub const NOT_AVAILABLE_ON_EDITION: &str = "not_available_on_edition";

/// The stable error code clients match on; the message is for people.
#[must_use]
pub const fn code_of(status: u16) -> &'static str {
    match status {
        401 => "unauthenticated",
        403 => "forbidden",
        404 => "not_found",
        409 => "conflict",
        413 => "too_large",
        429 => "rate_limited",
        503 => "unavailable",
        500.. => "internal",
        _ => "invalid_request",
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fail {
    pub status: u16,
    pub code: &'static str,
    pub message: String,
}

impl Fail {
    #[must_use]
    pub fn new(status: u16, message: impl Into<String>) -> Self {
        Self::coded(status, code_of(status), message)
    }

    #[must_use]
    pub fn coded(status: u16, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
        }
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
    Accepted(JsonValue),
    Coded(u16, JsonValue),
}

pub struct Call<'a, P = ()> {
    /// The matched route pattern, such as `GET /v1/memories/{id}`.
    pub key: &'a str,
    pub id: Option<&'a str>,
    pub principal: &'a P,
    pub access: &'a AccessContext<'a>,
    pub agent: Option<&'a AgentIdentity>,
    pub body: &'a JsonValue,
    pub url: &'a ParsedUrl,
}

pub struct McpCall<'a, P = ()> {
    pub principal: &'a P,
    pub access: &'a AccessContext<'a>,
    pub agent: Option<&'a AgentIdentity>,
    pub rpc: &'a JsonValue,
}

/// Executes admitted `/v1` and `/mcp` requests for one edition's principal type.
pub trait Backend<P = ()>: Send + Sync + 'static {
    fn refresh(&self) -> Fut<'_, Result<(), Fail>>;

    /// Why this backend cannot serve yet; empty means ready.
    fn ready(&self) -> Fut<'_, Vec<&'static str>> {
        Box::pin(std::future::ready(Vec::new()))
    }

    /// The `METHOD /path` patterns this backend serves; any other `/v1` key is a 404.
    fn routes(&self) -> &[&str];

    fn call<'a>(&'a self, call: &'a Call<'a, P>) -> Fut<'a, Result<Out, Fail>>;

    fn mcp<'a>(&'a self, call: &'a McpCall<'a, P>) -> Fut<'a, Result<JsonValue, Fail>>;
}

/// A caller the gate let through, and whether it presented a bearer credential.
///
/// A bearer-carrying request is not a browser form post, so the pipeline skips
/// the browser-origin guard and the JSON content-type requirement for it.
#[derive(Debug)]
pub struct Admitted<P> {
    pub principal: P,
    pub bearer: bool,
}

pub struct AccessRequest<'a> {
    pub key: &'a str,
    pub head: &'a Head,
    pub url: &'a ParsedUrl,
    pub body: &'a JsonValue,
    pub rpc: bool,
}

/// The engine authority one request was granted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Grant {
    pub token_id: String,
    pub read_namespaces: Vec<String>,
    pub write_namespace: String,
    pub capabilities: Capabilities,
    pub agent: Option<AgentIdentity>,
}

impl Grant {
    #[must_use]
    pub fn context(&self) -> AccessContext<'_> {
        AccessContext {
            token_id: &self.token_id,
            read_namespaces: &self.read_namespaces,
            write_namespace: &self.write_namespace,
            capabilities: self.capabilities,
        }
    }
}

/// Decides who a request is and what it may touch; the edition-specific part of
/// the pipeline.
pub trait Gate: Send + Sync + 'static {
    type Principal: Send + Sync + 'static;

    /// Whether this gate serves `pathname` itself, before authentication.
    fn claims(&self, _method: &str, _pathname: &str) -> bool {
        false
    }

    /// Serves a claimed path; `None` becomes a 404.
    fn exempt<'a>(&'a self, _head: &'a Head, _body: &'a [u8]) -> Fut<'a, Option<Reply>> {
        Box::pin(async { None })
    }

    /// Identifies the caller of a protected request, or refuses it with a reply.
    ///
    /// # Errors
    ///
    /// The reply is sent unchanged, for example a 401 challenge.
    fn authenticate<'a>(
        &'a self,
        head: &'a Head,
        url: &'a ParsedUrl,
    ) -> Fut<'a, Result<Admitted<Self::Principal>, Reply>>;

    /// Resolves the namespaces and capabilities the admitted caller gets for one request.
    ///
    /// # Errors
    ///
    /// A refusal is rendered as an HTTP error, or as a JSON-RPC error for `/mcp`.
    fn access<'a>(
        &'a self,
        principal: &'a Self::Principal,
        req: &'a AccessRequest<'a>,
    ) -> Fut<'a, Result<Grant, Fail>>;

    /// The `access-control-allow-headers` value sent to allowed browser origins.
    fn cors_allow_headers(&self) -> &'static str {
        "content-type"
    }
}
