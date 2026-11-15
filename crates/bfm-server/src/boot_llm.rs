use std::sync::{Arc, Mutex, RwLock};

use bfm_service::admin::eff::Eff;
use bfm_service::agent::Session;
use bfm_service::config::{Config, LlmProvider};
use bfm_service::llm::select::{route, select_transport};
use bfm_service::llm::{
    CompletionResult, Job, LlmClient, LlmError, LlmOptions, SessionRequest, Transport,
    TransportFuture, TransportRequest, create_llm_client,
};
use bfm_service::settings::{StoreEntries, read_store_async, resolve};

pub type ModelCell = Arc<RwLock<(String, String)>>;

type Key = (String, String, Option<String>);

struct Routed {
    cfg: Config,
    held: Mutex<Vec<(Key, Arc<dyn Transport>)>>,
}

impl Routed {
    async fn current(
        &self,
        job: Option<Job>,
    ) -> Result<(Arc<dyn Transport>, Option<String>), LlmError> {
        let store = read_store_async(&self.cfg.data_dir)
            .await
            .map_err(|e| LlmError::message(e.text().to_owned()))?;
        let entries = resolve(&self.cfg, &store);
        let e = Eff(&entries);
        let (provider, model) = match job {
            Some(j) => {
                let r = route(&entries, j)?;
                (r.provider, Some(r.model))
            }
            None => (
                LlmProvider::parse(e.string("llm_provider").as_str())
                    .unwrap_or(self.cfg.llm_provider),
                None,
            ),
        };
        let key: Key = (
            provider.as_str().to_owned(),
            e.string("llm_base_url"),
            e.str("llm_api_key").map(str::to_owned),
        );
        let mut held = self.held.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((_, t)) = held.iter().find(|(k, _)| *k == key) {
            return Ok((Arc::clone(t), model));
        }
        let mut cfg = self.cfg.clone();
        cfg.llm_provider = provider;
        cfg.llm_base_url.clone_from(&key.1);
        cfg.llm_api_key.clone_from(&key.2);
        let t = select_transport(&cfg, None)?;
        let live: Vec<String> = ["llm_provider", "extraction_provider", "judge_provider"]
            .iter()
            .filter_map(|k| e.str(k).map(str::to_owned))
            .collect();
        held.retain(|(k, _)| k.0 != key.0 && live.contains(&k.0));
        held.push((key, Arc::clone(&t)));
        Ok((t, model))
    }
}

impl Transport for Routed {
    fn complete<'a>(
        &'a self,
        mut request: TransportRequest,
    ) -> TransportFuture<'a, Result<CompletionResult, LlmError>> {
        Box::pin(async move {
            let (t, model) = self.current(request.job).await?;
            if let Some(m) = model {
                request.model = m;
            }
            t.complete(request).await
        })
    }

    fn session<'a>(
        &'a self,
        mut request: SessionRequest,
    ) -> TransportFuture<'a, Result<Box<dyn Session>, LlmError>> {
        Box::pin(async move {
            let (t, model) = self.current(request.job).await?;
            if let Some(m) = model {
                request.model = m;
            }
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
            held: Mutex::new(Vec::new()),
        }),
        max_in_flight: cfg.llm_concurrency.max(1) as usize,
        max_queue: 256,
        models: Box::new(move || read.read().unwrap_or_else(|p| p.into_inner()).clone()),
    }))
}

#[cfg(test)]
mod tests {
    use bfm_core::compat::Env;
    use bfm_service::config::parse_config;
    use serde_json::Value;

    use super::*;

    #[tokio::test]
    async fn the_routed_transport_opens_tool_sessions_on_the_selected_provider() {
        bfm_service::tls::install_crypto_provider();
        let dir = std::env::temp_dir().join(format!(
            "nm-routed-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
        let _bound = bfm_store::testing::sqlite_at(&dir);
        let raw = format!(
            r#"{{"data_dir":"{}","embedding_driver":"none","llm_provider":"openai","llm_base_url":"http://127.0.0.1:9","llm_api_key":"k"}}"#,
            dir.display()
        );
        let v = serde_json::from_str::<Value>(&raw).unwrap_or_else(|e| panic!("{e}"));
        let cfg =
            parse_config(&v, &Env::new(), "/home/x").unwrap_or_else(|e| panic!("{}", e.text()));
        let routed = Routed {
            cfg,
            held: Mutex::new(Vec::new()),
        };
        let r = routed
            .session(SessionRequest {
                spec: bfm_service::agent::SessionSpec {
                    system: "s".to_owned(),
                    tools: Vec::new(),
                },
                model: "m".to_owned(),
                job: Some(Job::Extraction),
                timeout_ms: 1000,
            })
            .await;
        assert!(r.is_ok(), "{:?}", r.err().map(|e| e.to_string()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn routed_at(dir: &std::path::Path, extra: &str) -> Routed {
        let raw = format!(
            r#"{{"data_dir":"{}","embedding_driver":"none","llm_provider":"openai","llm_base_url":"http://127.0.0.1:9","llm_api_key":"k","model_fast":"fast-m"{extra}}}"#,
            dir.display()
        );
        let v = serde_json::from_str::<Value>(&raw).unwrap_or_else(|e| panic!("{e}"));
        let cfg =
            parse_config(&v, &Env::new(), "/home/x").unwrap_or_else(|e| panic!("{}", e.text()));
        Routed {
            cfg,
            held: Mutex::new(Vec::new()),
        }
    }

    fn tmp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("nm-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
        dir
    }

    #[tokio::test]
    async fn each_job_resolves_its_own_provider_without_spawning() {
        bfm_service::tls::install_crypto_provider();
        let dir = tmp_dir("routed-jobs");
        let _bound = bfm_store::testing::sqlite_at(&dir);
        let routed = routed_at(&dir, r#","judge_provider":"claude""#);
        routed
            .current(Some(Job::Judge))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        routed
            .current(Some(Job::Extraction))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        routed.current(None).await.unwrap_or_else(|e| panic!("{e}"));
        let mut providers: Vec<String> = routed
            .held
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .map(|(k, _)| k.0.clone())
            .collect();
        providers.sort();
        assert_eq!(providers, ["claude", "openai"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_mixed_openai_chatgpt_store_is_a_route_error_not_a_reroute() {
        let dir = tmp_dir("routed-mixed");
        let _bound = bfm_store::testing::sqlite_at(&dir);
        let routed = routed_at(&dir, "");
        let mut store = bfm_service::settings::read_store_async(&dir.to_string_lossy())
            .await
            .unwrap_or_default();
        store.insert(
            "judge_provider".to_owned(),
            Value::String("chatgpt".to_owned()),
        );
        let entries = resolve(&routed.cfg, &store);
        let err = route(&entries, Job::Judge).err().map(|e| e.message);
        assert!(err.unwrap_or_default().contains("judge_provider"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn the_request_body_carries_the_job_model() {
        bfm_service::tls::install_crypto_provider();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let port = listener.local_addr().map_or(0, |a| a.port());
        let bodies: Arc<Mutex<Vec<String>>> = Arc::default();
        let seen = Arc::clone(&bodies);
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            while let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                while let Ok(n) = sock.read(&mut chunk).await {
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&buf).into_owned();
                    let Some((head, body)) = text.split_once("\r\n\r\n") else {
                        continue;
                    };
                    let len = head
                        .to_ascii_lowercase()
                        .lines()
                        .find_map(|l| {
                            l.strip_prefix("content-length:")
                                .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                        })
                        .unwrap_or(0);
                    if body.len() >= len {
                        seen.lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .push(body.to_owned());
                        break;
                    }
                }
                let res = r#"{"choices":[{"message":{"content":"ok"}}]}"#;
                let _ = sock
                    .write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{res}",
                            res.len()
                        )
                        .as_bytes(),
                    )
                    .await;
            }
        });
        let dir = tmp_dir("routed-body");
        let _bound = bfm_store::testing::sqlite_at(&dir);
        let raw = format!(
            r#"{{"data_dir":"{}","embedding_driver":"none","llm_provider":"openai","llm_base_url":"http://127.0.0.1:{port}/v1","llm_api_key":"k","model_fast":"fast-m","judge_model":"jud-m"}}"#,
            dir.display()
        );
        let v = serde_json::from_str::<Value>(&raw).unwrap_or_else(|e| panic!("{e}"));
        let cfg =
            parse_config(&v, &Env::new(), "/home/x").unwrap_or_else(|e| panic!("{}", e.text()));
        let routed = Routed {
            cfg,
            held: Mutex::new(Vec::new()),
        };
        for job in [Job::Judge, Job::Extraction] {
            let req = TransportRequest {
                model: "ignored".to_owned(),
                job: Some(job),
                messages: vec![bfm_service::llm::user_message("hi")],
                timeout_ms: 5000,
                signal: None,
            };
            routed.complete(req).await.unwrap_or_else(|e| panic!("{e}"));
        }
        let bodies = bodies.lock().unwrap_or_else(|p| p.into_inner()).clone();
        assert!(bodies[0].contains(r#""model":"jud-m""#), "{}", bodies[0]);
        assert!(bodies[1].contains(r#""model":"fast-m""#), "{}", bodies[1]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
