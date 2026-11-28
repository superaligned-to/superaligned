use std::future::Future;
use std::pin::Pin;

use crate::core::access::{
    Access, Admin, CatalogPermit, Denied, GraphName, Need as Scoped, Permit, UserKind,
};
use crate::service::agent_identity::AgentIdentity;
use serde_json::Value;

use crate::server::pipeline::Head;
use crate::server::reply::Reply;
use crate::server::routes::Route;
use crate::server::transport::ParsedUrl;

pub type Fut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub const CURSOR_INVALID: &str = "cursor_invalid";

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
        503 | 504 => "unavailable",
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

impl From<Denied> for Fail {
    fn from(denied: Denied) -> Self {
        Self::new(403, denied.to_string())
    }
}

pub enum Out {
    Json(Value),
    Accepted(Value),
    Coded(u16, Value),
    Text(u16, &'static str, String),
}

pub struct Call<'a, P = ()> {
    /// The matched route pattern, such as `GET /v1/graphs/{graph}/nodes/{id}`.
    pub key: &'a str,
    pub id: Option<&'a str>,
    pub principal: &'a P,
    pub access: &'a Access,
    /// The graph the call acts on.
    pub graph: &'a GraphName,
    pub agent: Option<&'a AgentIdentity>,
    pub body: &'a Value,
    pub url: &'a ParsedUrl,
}

impl<'a, P> Call<'a, P> {
    /// The permit for scope `N` on the call's graph.
    ///
    /// # Errors
    ///
    /// A 403 that names the scope the caller lacks.
    pub fn permit<N: Scoped>(&self) -> Result<Permit<'a, N>, Fail> {
        Ok(self.access.permit(self.graph)?)
    }

    /// The catalog `admin` permit, when the caller holds that scope.
    #[must_use]
    pub fn admin(&self) -> Option<CatalogPermit<'a, Admin>> {
        self.access.catalog_permit().ok()
    }
}

pub struct McpCall<'a, P = ()> {
    pub principal: &'a P,
    pub access: &'a Access,
    /// The graph the call acts on.
    pub graph: &'a GraphName,
    pub agent: Option<&'a AgentIdentity>,
    pub rpc: &'a Value,
}

/// Who an admitted principal is, as `GET /v1/me` reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Me<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub kind: UserKind,
}

/// A principal that names the account it was admitted as.
pub trait Identity {
    fn me(&self) -> Me<'_>;
}

/// Executes admitted `/v1` and `/mcp` requests for one principal type.
pub trait Backend<P = ()>: Send + Sync + 'static {
    /// Why this backend cannot serve yet; empty means ready.
    fn ready(&self) -> Fut<'_, Vec<&'static str>> {
        Box::pin(std::future::ready(Vec::new()))
    }

    /// The routes this backend serves, each with the scope it needs; any
    /// other `/v1` key is a 404.
    fn routes(&self) -> &[Route];

    fn call<'a>(&'a self, call: &'a Call<'a, P>) -> Fut<'a, Result<Out, Fail>>;

    fn mcp<'a>(&'a self, call: &'a McpCall<'a, P>) -> Fut<'a, Result<Value, Fail>>;
}

/// A caller that passed authentication: who it is, what it may do, and
/// whether it presented a bearer credential.
///
/// A bearer-carrying request is not a browser form post, so the pipeline skips
/// the browser-origin guard and the JSON content-type requirement for it.
#[derive(Debug)]
pub struct Admitted<P> {
    pub principal: P,
    pub access: Access,
    pub agent: Option<AgentIdentity>,
    pub bearer: bool,
}

/// Decides who a request is and what it may do; the replaceable part of the
/// pipeline.
pub trait Auth: Send + Sync + 'static {
    type Principal: Send + Sync + 'static;

    /// Whether this implementation serves `pathname` itself, before authentication.
    fn claims(&self, _method: &str, _pathname: &str) -> bool {
        false
    }

    /// Serves a claimed path; `None` becomes a 404.
    fn exempt<'a>(&'a self, _head: &'a Head, _body: &'a [u8]) -> Fut<'a, Option<Reply>> {
        Box::pin(async { None })
    }

    /// Identifies the caller of a protected request and the access its
    /// credential resolves to, or refuses it with a reply.
    ///
    /// # Errors
    ///
    /// The reply is sent unchanged, for example a 401 challenge.
    fn authenticate<'a>(
        &'a self,
        head: &'a Head,
        url: &'a ParsedUrl,
    ) -> Fut<'a, Result<Admitted<Self::Principal>, Reply>>;

    /// Resolves a stored token id (e.g. from `BFM-On-Behalf-Of`) to its live
    /// access, or `None` when the token does not exist, is revoked, or belongs
    /// to a disabled user.
    fn resolve<'a>(&'a self, _token_id: &'a str) -> Fut<'a, Result<Option<Access>, Reply>> {
        Box::pin(async { Ok(None) })
    }
}
