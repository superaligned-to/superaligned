pub mod agent;
pub mod agent_conv;
mod events;
mod graph_algo;
mod graphs;
mod graphs_search;
mod mcp;
mod playbooks;

use std::sync::Arc;

use crate::server::routes::Route;
use crate::server::seam::{Backend, CURSOR_INVALID, Call, Fail, Fut, McpCall, Out};
use crate::service::fault::Fault;
use crate::service::service::{GraphServices, MemoryService};
use crate::store::port::StorageLike;
use serde_json::Value;

pub struct ServiceBackend<S: StorageLike + 'static> {
    pub svc: Arc<MemoryService<S>>,
    pub graphs: Arc<GraphServices>,
}

impl<S: StorageLike + 'static> Clone for ServiceBackend<S> {
    fn clone(&self) -> Self {
        Self {
            svc: Arc::clone(&self.svc),
            graphs: Arc::clone(&self.graphs),
        }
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

fn nul_field(path: &str, val: &Value) -> Option<String> {
    match val {
        Value::String(s) if s.contains('\0') => Some(path.to_owned()),
        Value::Array(items) => items
            .iter()
            .enumerate()
            .find_map(|(i, v)| nul_field(&format!("{path}[{i}]"), v)),
        Value::Object(map) => map.iter().find_map(|(k, v)| {
            let field = if path.is_empty() {
                k.clone()
            } else {
                format!("{path}.{k}")
            };
            if k.contains('\0') {
                return Some(field);
            }
            nul_field(&field, v)
        }),
        _ => None,
    }
}

fn reject_nul<P>(call: &Call<'_, P>) -> Result<(), Fail> {
    let field = call
        .id
        .filter(|id| id.contains('\0'))
        .map(|_| "id".to_owned())
        .or_else(|| {
            call.url
                .params()
                .iter()
                .find(|(k, v)| k.contains('\0') || v.contains('\0'))
                .map(|(k, _)| k.clone())
        })
        .or_else(|| {
            nul_field("", call.body).map(|f| if f.is_empty() { "body".to_owned() } else { f })
        });
    match field {
        Some(f) => Err(Fail::new(
            400,
            format!("{f} must not contain NUL characters"),
        )),
        None => Ok(()),
    }
}

impl<S: StorageLike + 'static, P: Send + Sync + 'static> Backend<P> for ServiceBackend<S> {
    fn ready(&self) -> Fut<'_, Vec<&'static str>> {
        Box::pin(self.svc.readiness())
    }

    fn routes(&self) -> &[Route] {
        &crate::server::routes::ROUTES
    }

    fn internal_routes(&self) -> &[Route] {
        &crate::server::routes::INTERNAL_ROUTES
    }

    fn call<'a>(&'a self, call: &'a Call<'a, P>) -> Fut<'a, Result<Out, Fail>> {
        Box::pin(async move {
            reject_nul(call)?;
            let call = &Call {
                key: call.key,
                id: call.id,
                principal: &(),
                access: call.access,
                graph: call.graph,
                body: call.body,
                url: call.url,
            };
            if let Some(r) = graphs_search::handle(self, call).await {
                return r;
            }
            if let Some(r) = graphs::handle(self, call).await {
                return r;
            }
            if let Some(r) = graph_algo::handle(self, call).await {
                return r;
            }
            if let Some(r) = playbooks::handle(self, call).await {
                return r;
            }
            if let Some(r) = events::handle(self, call).await {
                return r;
            }
            if let Some(r) = agent::handle(self, call).await {
                return r;
            }
            Err(Fail::new(404, format!("no such route: {}", call.key)))
        })
    }

    fn mcp<'a>(&'a self, call: &'a McpCall<'a, P>) -> Fut<'a, Result<Value, Fail>> {
        Box::pin(async move { mcp::dispatch(self, call).await })
    }
}
