mod admin;
pub use admin::capabilities;
mod admin_views;
pub mod agent;
pub mod agent_conv;
pub mod agent_search;
mod mcp;
mod ops;

use std::sync::Arc;

use crate::seam::{Backend, CURSOR_INVALID, Call, Fail, Fut, McpCall, Out};
use bfm_core::compat::Env;
use bfm_core::js_json::JsonValue;
use bfm_service::config::Config;
use bfm_service::embeddings::Embeddings;
use bfm_service::fault::Fault;
use bfm_service::llm::LlmClient;
use bfm_service::service::{Clock, MemoryService};
use bfm_service::token_usage::TokenUsage;
use bfm_store::port::StorageLike;

pub struct ServiceBackend<S: StorageLike + 'static> {
    pub svc: Arc<MemoryService<S>>,
    pub cfg: Config,
    pub client: Arc<LlmClient>,
    pub embeddings: Option<Arc<dyn Embeddings>>,
    pub clock: Clock,
    pub env: Env,
    pub usage: Arc<std::sync::Mutex<TokenUsage>>,
    pub models: crate::boot_llm::ModelCell,
}

impl<S: StorageLike + 'static> Clone for ServiceBackend<S> {
    fn clone(&self) -> Self {
        Self {
            svc: Arc::clone(&self.svc),
            cfg: self.cfg.clone(),
            client: Arc::clone(&self.client),
            embeddings: self.embeddings.clone(),
            clock: self.clock.clone(),
            env: self.env.clone(),
            usage: Arc::clone(&self.usage),
            models: self.models.clone(),
        }
    }
}

pub fn fail_of(fault: &Fault) -> Fail {
    use bfm_service::fault::ServiceCode;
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

/// Serves every edition's principal: the engine needs only the granted access,
/// so each call is narrowed to the principal-free shape the handlers read.
impl<S: StorageLike + 'static, P: Send + Sync + 'static> Backend<P> for ServiceBackend<S> {
    fn refresh(&self) -> Fut<'_, Result<(), Fail>> {
        Box::pin(async move {
            self.svc.refresh().await.map_err(|f| fail_of(&f))?;
            let eff = self.svc.settings().read().await;
            crate::boot_llm::sync_models(&self.models, &eff.0);
            Ok(())
        })
    }

    fn ready(&self) -> Fut<'_, Vec<&'static str>> {
        Box::pin(self.svc.readiness())
    }

    fn routes(&self) -> &[&str] {
        &crate::routes::ROUTES
    }

    fn call<'a>(&'a self, call: &'a Call<'a, P>) -> Fut<'a, Result<Out, Fail>> {
        Box::pin(async move {
            let call = &Call {
                key: call.key,
                id: call.id,
                principal: &(),
                access: call.access,
                agent: call.agent,
                body: call.body,
                url: call.url,
            };
            let op = call
                .key
                .rsplit_once(' ')
                .map_or(call.key, |(_, p)| p)
                .trim_start_matches("/v1/");
            let tok = call.access.token_id.to_owned();
            bfm_service::costs::with_request_context(op, &tok, call.body, async {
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
            .await
        })
    }

    fn mcp<'a>(&'a self, call: &'a McpCall<'a, P>) -> Fut<'a, Result<JsonValue, Fail>> {
        Box::pin(async move {
            let call = McpCall {
                principal: &(),
                access: call.access,
                agent: call.agent,
                rpc: call.rpc,
            };
            mcp::dispatch(self, &call).await
        })
    }
}
