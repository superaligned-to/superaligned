use std::sync::{Arc, Mutex, RwLock};

use memory_service::admin::eff::Eff;
use memory_service::agent::Session;
use memory_service::config::{Config, LlmProvider};
use memory_service::llm::select::select_transport;
use memory_service::llm::{
    CompletionResult, LlmClient, LlmError, LlmOptions, SessionRequest, Transport, TransportFuture,
    TransportRequest, create_llm_client,
};
use memory_service::settings::{StoreEntries, read_store_async, resolve};

pub type ModelCell = Arc<RwLock<(String, String)>>;

type Key = (String, String, Option<String>);

struct Routed {
    cfg: Config,
    held: Mutex<Option<(Key, Arc<dyn Transport>)>>,
}

impl Routed {
    async fn current(&self) -> Result<Arc<dyn Transport>, LlmError> {
        let store = read_store_async(&self.cfg.data_dir)
            .await
            .map_err(|e| LlmError::message(e.text().to_owned()))?;
        let entries = resolve(&self.cfg, &store);
        let e = Eff(&entries);
        let key: Key = (
            e.string("llm_provider"),
            e.string("llm_base_url"),
            e.str("llm_api_key").map(str::to_owned),
        );
        {
            let g = self.held.lock().unwrap_or_else(|p| p.into_inner());
            if let Some((k, t)) = g.as_ref()
                && *k == key
            {
                return Ok(Arc::clone(t));
            }
        }
        let mut cfg = self.cfg.clone();
        if let Some(p) = LlmProvider::parse(key.0.as_str()) {
            cfg.llm_provider = p;
        }
        cfg.llm_base_url.clone_from(&key.1);
        cfg.llm_api_key.clone_from(&key.2);
        let t = select_transport(&cfg, None)?;
        *self.held.lock().unwrap_or_else(|p| p.into_inner()) = Some((key, Arc::clone(&t)));
        Ok(t)
    }
}

impl Transport for Routed {
    fn complete<'a>(
        &'a self,
        request: TransportRequest,
    ) -> TransportFuture<'a, Result<CompletionResult, LlmError>> {
        Box::pin(async move {
            let t = self.current().await?;
            t.complete(request).await
        })
    }

    fn session<'a>(
        &'a self,
        request: SessionRequest,
    ) -> TransportFuture<'a, Result<Box<dyn Session>, LlmError>> {
        Box::pin(async move {
            let t = self.current().await?;
            t.session(request).await
        })
    }
}

#[must_use]
pub fn models_cell(cfg: &Config) -> ModelCell {
    Arc::new(RwLock::new((
        cfg.model_fast.clone(),
        cfg.model_deep.clone(),
    )))
}

pub fn sync_models(cell: &ModelCell, entries: &StoreEntries) {
    let e = Eff(entries);
    let mut g = cell.write().unwrap_or_else(|p| p.into_inner());
    *g = (e.string("model_fast"), e.string("model_deep"));
}

#[must_use]
pub fn build_client(cfg: &Config, cell: &ModelCell) -> Arc<LlmClient> {
    let read = Arc::clone(cell);
    Arc::new(create_llm_client(LlmOptions {
        transport: Arc::new(Routed {
            cfg: cfg.clone(),
            held: Mutex::new(None),
        }),
        max_in_flight: cfg.llm_concurrency.max(1) as usize,
        max_queue: 256,
        models: Box::new(move || read.read().unwrap_or_else(|p| p.into_inner()).clone()),
    }))
}

#[cfg(test)]
mod tests {
    use memory_core::js_json::JsonValue;
    use memory_service::config::parse_config;
    use memory_service::env_compat::Env;

    use super::*;

    #[tokio::test]
    async fn the_routed_transport_opens_tool_sessions_on_the_selected_provider() {
        memory_service::tls::install_crypto_provider();
        let dir = std::env::temp_dir().join(format!(
            "nm-routed-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
        let _bound = memory_store::testing::sqlite_at(&dir);
        let raw = format!(
            r#"{{"data_dir":"{}","embedding_driver":"none","llm_provider":"openai","llm_base_url":"http://127.0.0.1:9","llm_api_key":"k"}}"#,
            dir.display()
        );
        let v = JsonValue::from_json_str(&raw).unwrap_or_else(|e| panic!("{e}"));
        let cfg =
            parse_config(&v, &Env::new(), "/home/x").unwrap_or_else(|e| panic!("{}", e.text()));
        let routed = Routed {
            cfg,
            held: Mutex::new(None),
        };
        let r = routed
            .session(SessionRequest {
                spec: memory_service::agent::SessionSpec {
                    system: "s".to_owned(),
                    tools: Vec::new(),
                },
                model: "m".to_owned(),
                timeout_ms: 1000,
            })
            .await;
        assert!(r.is_ok(), "{:?}", r.err().map(|e| e.to_string()));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
