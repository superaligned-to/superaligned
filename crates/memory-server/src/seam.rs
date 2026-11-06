use std::future::Future;
use std::pin::Pin;

use memory_core::access::{AccessContext, Capabilities};
use memory_core::js_json::JsonValue;
use memory_service::agent_identity::AgentIdentity;

use crate::pipeline::Head;
use crate::reply::Reply;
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

pub struct Call<'a, P = ()> {
    pub key: &'a str,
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

    /// The `METHOD /path` keys this backend serves; any other `/v1` key is a 404.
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
