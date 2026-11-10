use std::sync::{Arc, Mutex, RwLock};

use memory_service::admin::eff::Eff;
use memory_service::agent::Session;
use memory_service::config::{Config, LlmProvider};
use memory_service::decide::select::{DecisionConfig, DecisionProvider, select_decision_model};
use memory_service::decide::{
    DecideError, DecideFuture, DecisionCaps, DecisionModel, DecisionRequest,
};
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

type DecisionKey = (DecisionConfig, String);

struct RoutedDecision {
    cfg: Config,
    client: Arc<LlmClient>,
    cell: ModelCell,
    held: Mutex<(DecisionKey, Option<Arc<dyn DecisionModel>>)>,
}

impl RoutedDecision {
    fn key(&self, entries: &StoreEntries) -> DecisionKey {
        let fast = self
            .cell
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .0
            .clone();
        (DecisionConfig::from_entries(entries), fast)
    }

    fn build(&self, key: &DecisionKey) -> Result<Option<Arc<dyn DecisionModel>>, DecideError> {
        select_decision_model(
            &key.0,
            Some((Arc::clone(&self.client), key.1.clone())),
            None,
        )
    }

    async fn current(&self) -> Result<Arc<dyn DecisionModel>, DecideError> {
        let store = read_store_async(&self.cfg.data_dir)
            .await
            .map_err(|e| DecideError::Transport(e.text().to_owned()))?;
        let key = self.key(&resolve(&self.cfg, &store));
        {
            let g = self.held.lock().unwrap_or_else(|p| p.into_inner());
            if g.0 == key
                && let Some(m) = &g.1
            {
                return Ok(Arc::clone(m));
            }
        }
        let built = self.build(&key);
        let mut g = self.held.lock().unwrap_or_else(|p| p.into_inner());
        g.0 = key;
        g.1 = built.as_ref().ok().cloned().flatten();
        built?.ok_or_else(|| {
            DecideError::InvalidRequest("no decision model is configured".to_owned())
        })
    }
}

impl DecisionModel for RoutedDecision {
    fn caps(&self) -> DecisionCaps {
        let g = self.held.lock().unwrap_or_else(|p| p.into_inner());
        g.1.as_ref()
            .map_or_else(|| DecisionProvider::None.caps(), |m| m.caps())
    }

    fn decide<'a>(&'a self, req: &'a DecisionRequest) -> DecideFuture<'a> {
        Box::pin(async move { self.current().await?.decide(req).await })
    }
}

pub fn build_decision(
    cfg: &Config,
    entries: &StoreEntries,
    client: &Arc<LlmClient>,
    cell: &ModelCell,
) -> (Arc<dyn DecisionModel>, Option<String>) {
    let mut r = RoutedDecision {
        cfg: cfg.clone(),
        client: Arc::clone(client),
        cell: Arc::clone(cell),
        held: Mutex::new(((DecisionConfig::default(), String::new()), None)),
    };
    let key = r.key(entries);
    let (model, warn) = match r.build(&key) {
        Ok(m) => (m, None),
        Err(e) => (None, Some(e.to_string())),
    };
    r.held = Mutex::new((key, model));
    (Arc::new(r), warn)
}

#[cfg(test)]
mod tests {
    use memory_core::js_json::JsonValue;
    use memory_service::config::parse_config;
    use memory_service::decide::{Opt, Question, openai};
    use memory_service::env_compat::Env;
    use memory_service::settings::write_store;

    use super::*;

    fn req() -> DecisionRequest {
        DecisionRequest {
            state: "s".to_owned(),
            questions: vec![Question::Choice {
                name: "q".to_owned(),
                instructions: "pick".to_owned(),
                options: vec![Opt::new("a"), Opt::new("b")],
            }],
            timeout_ms: None,
        }
    }

    async fn set(cfg: &Config, patch: &str) {
        let p = JsonValue::from_json_str(patch).unwrap_or_else(|e| panic!("{e}"));
        write_store(cfg, &p, "test", "2026-01-01T00:00:00.000Z")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
    }

    #[tokio::test]
    async fn a_settings_change_rebuilds_the_decision_model() {
        memory_service::tls::install_crypto_provider();
        let dir = std::env::temp_dir().join(format!(
            "nm-decision-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
        let raw = format!(
            r#"{{"data_dir":"{}","embedding_driver":"none","decision_provider":"jev"}}"#,
            dir.display()
        );
        let v = JsonValue::from_json_str(&raw).unwrap_or_else(|e| panic!("{e}"));
        let cfg =
            parse_config(&v, &Env::new(), "/home/x").unwrap_or_else(|e| panic!("{}", e.text()));
        let cell = models_cell(&cfg);
        let client = build_client(&cfg, &cell);
        let (m, warn) = build_decision(&cfg, &resolve(&cfg, &Vec::new()), &client, &cell);
        assert!(warn.is_some_and(|w| w.contains("decision_api_key")));
        assert_eq!(m.caps(), DecisionProvider::None.caps());

        set(
            &cfg,
            r#"{"decision_provider":"openai","decision_base_url":"http://127.0.0.1:9","decision_api_key":"k"}"#,
        )
        .await;
        let r = m.decide(&req()).await;
        assert!(
            !matches!(&r, Err(DecideError::InvalidRequest(_)) | Ok(_)),
            "{r:?}"
        );
        assert_eq!(m.caps(), openai::CAPS);

        set(&cfg, r#"{"decision_provider":"none"}"#).await;
        let r = m.decide(&req()).await;
        assert!(
            matches!(&r, Err(DecideError::InvalidRequest(e)) if e == "no decision model is configured"),
            "{r:?}"
        );
        assert_eq!(m.caps(), DecisionProvider::None.caps());
        let _ = std::fs::remove_dir_all(&dir);
    }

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
