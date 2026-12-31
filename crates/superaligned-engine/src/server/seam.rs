use std::future::Future;
use std::pin::Pin;

use crate::core::access::{
    Access, Admin, CatalogPermit, Denied, GraphName, Need as Scoped, Permit,
};
use serde_json::Value;

use crate::server::pipeline::Head;
use crate::server::reply::Reply;
use crate::server::routes::Route;
use crate::server::transport::ParsedUrl;

pub type Fut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub const CURSOR_INVALID: &str = "cursor_invalid";
pub const WARMING: &str = "warming";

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

impl std::fmt::Display for Fail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

pub enum Out {
    Json(Value),
    Coded(u16, Value),
}

pub struct Call<'a, P = ()> {
    pub key: &'a str,
    pub id: Option<&'a str>,
    pub principal: &'a P,
    pub access: &'a Access,
    pub graph: &'a GraphName,
    pub body: &'a Value,
    pub asked: &'a Value,
    pub url: &'a ParsedUrl,
}

impl<'a, P> Call<'a, P> {
    pub fn permit<N: Scoped>(&self) -> Result<Permit<'a, N>, Fail> {
        Ok(self.access.permit(self.graph)?)
    }

    #[must_use]
    pub fn admin(&self) -> Option<CatalogPermit<'a, Admin>> {
        self.access.catalog_permit().ok()
    }
}

pub struct McpCall<'a, P = ()> {
    pub principal: &'a P,
    pub access: &'a Access,
    pub graph: &'a GraphName,
    pub core: bool,
    pub rpc: &'a Value,
}

pub trait Backend<P = ()>: Send + Sync + 'static {
    fn ready(&self) -> Fut<'_, Vec<&'static str>> {
        Box::pin(std::future::ready(Vec::new()))
    }

    fn startup(&self) -> Option<Value> {
        None
    }

    fn default_graph(&self) -> Fut<'_, GraphName> {
        Box::pin(std::future::ready(GraphName::default()))
    }

    fn routes(&self) -> &[Route];

    fn internal_routes(&self) -> &[Route] {
        &[]
    }

    fn call<'a>(&'a self, call: &'a Call<'a, P>) -> Fut<'a, Result<Out, Fail>>;

    fn mcp<'a>(&'a self, call: &'a McpCall<'a, P>) -> Fut<'a, Result<Value, Fail>>;
}

#[derive(Debug)]
pub struct Admitted<P> {
    pub principal: P,
    pub access: Access,
    pub bearer: bool,
}

pub trait Auth: Send + Sync + 'static {
    type Principal: Send + Sync + 'static;

    fn claims(&self, _method: &str, _pathname: &str) -> bool {
        false
    }

    fn exempt<'a>(&'a self, _head: &'a Head, _body: &'a [u8]) -> Fut<'a, Option<Reply>> {
        Box::pin(async { None })
    }

    fn authenticate<'a>(
        &'a self,
        head: &'a Head,
        url: &'a ParsedUrl,
    ) -> Fut<'a, Result<Admitted<Self::Principal>, Reply>>;

    fn resolve<'a>(&'a self, _token_id: &'a str) -> Fut<'a, Result<Option<Access>, Reply>> {
        Box::pin(async { Ok(None) })
    }
}
