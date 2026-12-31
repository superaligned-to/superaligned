pub mod agent;
pub mod agent_conv;
mod events;
mod graph_algo;
mod graphs;
mod graphs_search;
mod mcp;
mod playbooks;

use std::sync::Arc;
use std::time::Duration;

use crate::core::access::GraphName;
use crate::server::routes::Route;
use crate::server::seam::{Backend, CURSOR_INVALID, Call, Fail, Fut, McpCall, Out, WARMING};
use crate::server::startup::{DefaultState, Startup, WaitOntologyError};
use crate::service::fault::Fault;
use crate::service::ontology::DEFAULT_ONTOLOGY_GRAPH;
use crate::service::service::{GraphServices, MemoryService};
use crate::store::postgres::PostgresStorage;
use crate::store::schema::DEFAULT_GRAPH;
use serde_json::Value;

pub const DEFAULT_WARM_WAIT: Duration = Duration::from_secs(5);

#[derive(Clone)]
pub struct ServiceBackend {
    pub graphs: Arc<GraphServices>,
    pub startup: Arc<Startup>,
    pub warm_wait: Duration,
}

impl ServiceBackend {
    #[must_use]
    pub fn new(graphs: Arc<GraphServices>, startup: Arc<Startup>, warm_wait: Duration) -> Self {
        Self {
            graphs,
            startup,
            warm_wait,
        }
    }

    pub(crate) async fn is_default_graph(&self, name: &str) -> bool {
        self.graphs
            .default_graph_name()
            .await
            .map(|current| current == name)
            .unwrap_or_else(|_| name == DEFAULT_GRAPH)
    }

    pub(crate) async fn ensure_ontology_ready(&self) -> Result<(), Fail> {
        let deadline = tokio::time::Instant::now() + self.warm_wait;
        match self.startup.wait_ontology_until(deadline).await {
            Ok(()) => Ok(()),
            Err(WaitOntologyError::Warming) => {
                let graph = self
                    .graphs
                    .default_graph_name()
                    .await
                    .unwrap_or_else(|_| DEFAULT_GRAPH.to_owned());
                Err(Fail::coded(
                    503,
                    WARMING,
                    format!("graph {graph} is warming up; retry shortly"),
                ))
            }
            Err(WaitOntologyError::Failed(msg)) => {
                Err(Fail::new(503, format!("server startup failed: {msg}")))
            }
        }
    }

    pub(crate) async fn ensure_graph_ontology_ready(&self, name: &str) -> Result<(), Fail> {
        if self.startup.default_state() == DefaultState::Ready {
            return Ok(());
        }
        if name == DEFAULT_ONTOLOGY_GRAPH || self.is_default_graph(name).await {
            self.ensure_ontology_ready().await?;
        }
        Ok(())
    }

    async fn wait_ontology_until(
        &self,
        deadline: tokio::time::Instant,
        graph: &str,
    ) -> Result<(), Fail> {
        match self.startup.wait_ontology_until(deadline).await {
            Ok(()) => Ok(()),
            Err(WaitOntologyError::Warming) => Err(Fail::coded(
                503,
                WARMING,
                format!("graph {graph} is warming up; retry shortly"),
            )),
            Err(WaitOntologyError::Failed(msg)) => {
                Err(Fail::new(503, format!("server startup failed: {msg}")))
            }
        }
    }

    pub(crate) async fn graph_service(
        &self,
        name: &str,
    ) -> Result<Arc<MemoryService<PostgresStorage>>, Fail> {
        let deadline = tokio::time::Instant::now() + self.warm_wait;
        if self.startup.default_state() != DefaultState::Ready {
            let is_default = self.is_default_graph(name).await;
            if is_default || name == DEFAULT_ONTOLOGY_GRAPH {
                self.wait_ontology_until(deadline, name).await?;
                if is_default && self.startup.default_state() == DefaultState::Failed {
                    let msg = self
                        .startup
                        .error()
                        .unwrap_or_else(|| "default graph startup failed".to_owned());
                    return Err(Fail::new(503, format!("server startup failed: {msg}")));
                }
            }
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        self.graphs
            .get_bounded(name, remaining)
            .await
            .map_err(|f| fail_of(&f))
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
            ServiceCode::Warming => Fail::coded(503, WARMING, e.msg.clone()),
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

impl<P: Send + Sync + 'static> Backend<P> for ServiceBackend {
    fn ready(&self) -> Fut<'_, Vec<&'static str>> {
        Box::pin(async move {
            match self.startup.default_state() {
                DefaultState::Starting => vec![WARMING],
                DefaultState::Failed => vec!["startup_failed"],
                DefaultState::Ready => {
                    let default_name = self
                        .graphs
                        .default_graph_name()
                        .await
                        .unwrap_or_else(|_| DEFAULT_GRAPH.to_owned());
                    match self.graphs.held_service(&default_name) {
                        Some(svc) => svc.readiness().await,
                        None => match self.graphs.get(&default_name).await {
                            Ok(svc) => svc.readiness().await,
                            Err(_) => vec![WARMING],
                        },
                    }
                }
            }
        })
    }

    fn startup(&self) -> Option<Value> {
        Some(self.startup.to_json(&self.graphs.warming_names()))
    }

    fn default_graph(&self) -> Fut<'_, GraphName> {
        Box::pin(async move {
            self.graphs
                .default_graph_name()
                .await
                .ok()
                .and_then(|name| GraphName::parse(&name))
                .unwrap_or_default()
        })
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
                asked: call.asked,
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
