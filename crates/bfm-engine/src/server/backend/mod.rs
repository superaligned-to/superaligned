mod admin;
mod admin_views;
pub mod agent;
pub mod agent_conv;
mod communities;
mod graph_algo;
mod graph_projections;
mod graphs;
mod graphs_search;
mod mcp;
mod ops;
mod worker_routes;

use std::sync::Arc;

use crate::core::access::CatalogScope;
use crate::core::compat::Env;
use crate::core::json::{obj, s};
use crate::server::routes::Route;
use crate::server::seam::{Backend, CURSOR_INVALID, Call, Fail, Fut, Identity, McpCall, Out};
use crate::service::config::Config;
use crate::service::embeddings::Embeddings;
use crate::service::fault::Fault;
use crate::service::service::{Clock, GraphServices, MemoryService};
use crate::store::port::StorageLike;
use serde_json::Value;

pub struct ServiceBackend<S: StorageLike + 'static> {
    pub svc: Arc<MemoryService<S>>,
    pub graphs: Arc<GraphServices>,
    pub cfg: Config,
    pub embeddings: Option<Arc<dyn Embeddings>>,
    pub clock: Clock,
    pub env: Env,
    pub worker: bool,
}

impl<S: StorageLike + 'static> Clone for ServiceBackend<S> {
    fn clone(&self) -> Self {
        Self {
            svc: Arc::clone(&self.svc),
            graphs: Arc::clone(&self.graphs),
            cfg: self.cfg.clone(),
            embeddings: self.embeddings.clone(),
            clock: self.clock.clone(),
            env: self.env.clone(),
            worker: self.worker,
        }
    }
}

impl<S: StorageLike + 'static> ServiceBackend<S> {
    fn require_worker(&self, key: &str) -> Result<(), Fail> {
        let needs_worker = matches!(key, "POST /v1/turns" | "POST /v1/ingest");
        if self.worker || !needs_worker {
            return Ok(());
        }
        Err(Fail::new(
            503,
            "worker not running: this server was started with --no-worker, so ingestion is off",
        ))
    }
}

pub fn fail_of(fault: &Fault) -> Fail {
    use crate::service::fault::ServiceCode;
    match fault {
        Fault::Service(e) => match e.code {
            ServiceCode::Forbidden => Fail::new(403, e.msg.clone()),
            ServiceCode::NotFound => Fail::new(404, e.msg.clone()),
            ServiceCode::Conflict => Fail::new(409, e.msg.clone()),
            ServiceCode::RateLimited => Fail::new(429, e.msg.clone()),
            ServiceCode::TooLarge => Fail::new(413, e.msg.clone()),
            ServiceCode::BadRequest => Fail::new(400, e.msg.clone()),
            ServiceCode::CursorInvalid => Fail::coded(400, CURSOR_INVALID, e.msg.clone()),
            ServiceCode::Unavailable => Fail::new(503, e.msg.clone()),
        },
        Fault::Range(m) => Fail::range(m.clone()),
        Fault::NotAllowed(m) | Fault::Internal(m) => Fail::other(m.clone()),
    }
}

/// Serves every principal: the engine needs only the permits a call's access
/// yields, so each call but `GET /v1/me` is narrowed to the principal-free
/// shape the handlers read.
impl<S: StorageLike + 'static, P: Identity + Send + Sync + 'static> Backend<P>
    for ServiceBackend<S>
{
    fn ready(&self) -> Fut<'_, Vec<&'static str>> {
        Box::pin(self.svc.readiness())
    }

    fn routes(&self) -> &[Route] {
        &crate::server::routes::ROUTES
    }

    fn call<'a>(&'a self, call: &'a Call<'a, P>) -> Fut<'a, Result<Out, Fail>> {
        Box::pin(async move {
            if call.key == "GET /v1/me" {
                let me = call.principal.me();
                return Ok(Out::Json(obj(vec![
                    ("id", s(me.id)),
                    ("name", s(me.name)),
                    ("kind", s(me.kind.as_str())),
                    (
                        "admin",
                        Value::Bool(call.access.catalog.has(CatalogScope::Admin)),
                    ),
                ])));
            }
            self.require_worker(call.key)?;
            let call = &Call {
                key: call.key,
                id: call.id,
                principal: &(),
                access: call.access,
                graph: call.graph,
                agent: call.agent,
                body: call.body,
                url: call.url,
            };
            if let Some(r) = graph_projections::handle(self, call).await {
                return r;
            }
            if let Some(r) = communities::handle(self, call).await {
                return r;
            }
            if let Some(r) = graphs_search::handle(self, call).await {
                return r;
            }
            if let Some(r) = graphs::handle(self, call).await {
                return r;
            }
            if let Some(r) = graph_algo::handle(self, call).await {
                return r;
            }
            if let Some(r) = worker_routes::handle(self, call).await {
                return r;
            }
            if let Some(r) = agent::handle(self, call).await {
                return r;
            }
            if let Some(r) = admin::handle(self, call).await {
                return r;
            }
            if let Some(r) = ops::handle(self, call).await {
                return r;
            }
            Err(Fail::new(404, format!("no such route: {}", call.key)))
        })
    }

    fn mcp<'a>(&'a self, call: &'a McpCall<'a, P>) -> Fut<'a, Result<Value, Fail>> {
        Box::pin(async move { mcp::dispatch(self, call).await })
    }
}
