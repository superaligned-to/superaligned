use bfm_service::embeddings::{EmbedOpts, EmbeddingConfig, create_embeddings};

use super::init_discover::{Found, State};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provisioner {
    Ollama,
    DockerTei,
    None,
}

#[derive(Clone, Copy, Debug)]
pub struct CatalogEntry {
    pub id: &'static str,
    pub label: &'static str,
    pub model: &'static str,
    pub dimensions: u32,
    pub base_url: &'static str,
    pub provisioner: Provisioner,
    pub pull: Option<&'static [&'static str]>,
    pub serve: Option<&'static [&'static str]>,
    pub note: &'static str,
    pub url: Option<&'static str>,
}

pub const LOCAL_EMBEDDING_ID: &str = "nomic-embed-text";

const TEI_IMAGE: &str = "ghcr.io/huggingface/text-embeddings-inference:cpu-1.8";

pub const EMBEDDING_CATALOG: [CatalogEntry; 7] = [
    CatalogEntry {
        id: "embeddinggemma-300m",
        label: "EmbeddingGemma 300M",
        model: "google/embeddinggemma-300m",
        dimensions: 768,
        base_url: "http://127.0.0.1:8080/v1",
        provisioner: Provisioner::DockerTei,
        pull: None,
        serve: Some(&[
            "docker",
            "run",
            "-d",
            "--name",
            "bfm-embeddings",
            "-p",
            "8080:80",
            "-v",
            "hf-cache:/data",
            TEI_IMAGE,
            "--model-id",
            "google/embeddinggemma-300m",
        ]),
        note: "runs locally behind Text Embeddings Inference, 768 dimensions",
        url: Some("https://huggingface.co/google/embeddinggemma-300m"),
    },
    CatalogEntry {
        id: "qwen3-embedding-0.6b",
        label: "Qwen3 Embedding 0.6B",
        model: "Qwen/Qwen3-Embedding-0.6B",
        dimensions: 1024,
        base_url: "http://127.0.0.1:8080/v1",
        provisioner: Provisioner::DockerTei,
        pull: None,
        serve: Some(&[
            "docker",
            "run",
            "-d",
            "--name",
            "bfm-embeddings",
            "-p",
            "8080:80",
            "-v",
            "hf-cache:/data",
            TEI_IMAGE,
            "--model-id",
            "Qwen/Qwen3-Embedding-0.6B",
        ]),
        note: "runs locally behind Text Embeddings Inference, 1024 dimensions",
        url: Some("https://huggingface.co/Qwen/Qwen3-Embedding-0.6B"),
    },
    CatalogEntry {
        id: "nomic-embed-text",
        label: "Nomic Embed Text",
        model: "nomic-embed-text",
        dimensions: 768,
        base_url: "http://127.0.0.1:11434/v1",
        provisioner: Provisioner::Ollama,
        pull: Some(&["ollama", "pull", "nomic-embed-text"]),
        serve: None,
        note: "served by Ollama, ~270 MB download, ~500 MB RAM, 768 dimensions, English, Apache-2.0",
        url: Some("https://ollama.com/library/nomic-embed-text"),
    },
    CatalogEntry {
        id: "all-minilm",
        label: "all-MiniLM L6",
        model: "all-minilm",
        dimensions: 384,
        base_url: "http://127.0.0.1:11434/v1",
        provisioner: Provisioner::Ollama,
        pull: Some(&["ollama", "pull", "all-minilm"]),
        serve: None,
        note: "served by Ollama, ~46 MB download, ~150 MB RAM, 384 dimensions, English, Apache-2.0",
        url: Some("https://ollama.com/library/all-minilm"),
    },
    CatalogEntry {
        id: "mxbai-embed-large",
        label: "mxbai Embed Large",
        model: "mxbai-embed-large",
        dimensions: 1024,
        base_url: "http://127.0.0.1:11434/v1",
        provisioner: Provisioner::Ollama,
        pull: Some(&["ollama", "pull", "mxbai-embed-large"]),
        serve: None,
        note: "served by Ollama, ~670 MB download, ~1200 MB RAM, 1024 dimensions, English, Apache-2.0",
        url: Some("https://ollama.com/library/mxbai-embed-large"),
    },
    CatalogEntry {
        id: "openai-3-small",
        label: "OpenAI text-embedding-3-small",
        model: "text-embedding-3-small",
        dimensions: 1536,
        base_url: "https://api.openai.com/v1",
        provisioner: Provisioner::None,
        pull: None,
        serve: None,
        note: "hosted, needs an API key, 1536 dimensions",
        url: None,
    },
    CatalogEntry {
        id: "openai-3-large",
        label: "OpenAI text-embedding-3-large",
        model: "text-embedding-3-large",
        dimensions: 3072,
        base_url: "https://api.openai.com/v1",
        provisioner: Provisioner::None,
        pull: None,
        serve: None,
        note: "hosted, needs an API key, 3072 dimensions",
        url: None,
    },
];

pub fn find_entry(id: &str) -> Option<&'static CatalogEntry> {
    EMBEDDING_CATALOG.iter().find(|e| e.id == id)
}

pub fn required_tool(entry: &CatalogEntry) -> Option<&'static str> {
    match entry.provisioner {
        Provisioner::Ollama => Some("ollama"),
        Provisioner::DockerTei => Some("docker"),
        Provisioner::None => None,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProvisionPlan {
    NothingToDo {
        reason: String,
    },
    Run {
        command: Vec<String>,
        what: String,
    },
    Manual {
        command: Vec<String>,
        missing: String,
    },
}

fn owned(cmd: &[&str]) -> Vec<String> {
    cmd.iter().map(|s| (*s).to_owned()).collect()
}

pub fn plan_provision(entry: &CatalogEntry, has_tool: &dyn Fn(&str) -> bool) -> ProvisionPlan {
    let Some(tool) = required_tool(entry) else {
        return ProvisionPlan::NothingToDo {
            reason: format!("{} is hosted, so there is nothing to fetch", entry.label),
        };
    };
    let Some(command) = entry.pull.or(entry.serve) else {
        return ProvisionPlan::NothingToDo {
            reason: format!("{} needs no fetch step", entry.label),
        };
    };
    if !has_tool(tool) {
        return ProvisionPlan::Manual {
            command: owned(command),
            missing: tool.to_owned(),
        };
    }
    let what = if entry.pull.is_some() {
        format!("download {}", entry.model)
    } else {
        format!("start a server for {}", entry.model)
    };
    ProvisionPlan::Run {
        command: owned(command),
        what,
    }
}

pub fn same_model(name: &str, model: &str) -> bool {
    name == model || name.strip_suffix(":latest") == Some(model)
}

pub fn plan_ollama(entry: &CatalogEntry, found: &Found, has_ollama: bool) -> ProvisionPlan {
    let pull = owned(entry.pull.unwrap_or(&[]));
    if found.state == State::Reachable {
        let has = found
            .models
            .iter()
            .flatten()
            .any(|m| same_model(&m.name, entry.model));
        if has {
            return ProvisionPlan::NothingToDo {
                reason: format!("{} is already downloaded", entry.model),
            };
        }
        return ProvisionPlan::Manual {
            command: pull,
            missing: format!("{} is not downloaded yet", entry.model),
        };
    }
    if !has_ollama {
        return ProvisionPlan::Manual {
            command: pull,
            missing: "Ollama is not installed; get it from https://ollama.com/download".to_owned(),
        };
    }
    ProvisionPlan::Manual {
        command: owned(&["ollama", "serve"]),
        missing: "Ollama is not running; start Ollama, then Check again".to_owned(),
    }
}

const CHECK_TEXT: &str = "BFM setup check";

pub async fn check_embedding(mut cfg: EmbeddingConfig) -> Result<usize, String> {
    bfm_service::tls::install_crypto_provider();
    cfg.max_retries = 0;
    let Some(emb) = create_embeddings(cfg).map_err(|e| e.to_string())? else {
        return Err("no embedding provider is configured".to_owned());
    };
    let out = emb
        .embed(&[CHECK_TEXT.to_owned()], EmbedOpts::default())
        .await
        .map_err(|e| e.to_string())?;
    match out.first() {
        Some(v) if !v.is_empty() => Ok(v.len()),
        _ => Err("the endpoint returned no vector".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::init_discover::{Kind, Model};
    use crate::commands::test_http::serve;

    #[test]
    fn ids_are_unique_and_found() {
        for e in &EMBEDDING_CATALOG {
            assert_eq!(find_entry(e.id).map(|f| f.id), Some(e.id));
        }
        let mut ids: Vec<&str> = EMBEDDING_CATALOG.iter().map(|e| e.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), EMBEDDING_CATALOG.len());
        assert!(find_entry(LOCAL_EMBEDDING_ID).is_some());
        for e in EMBEDDING_CATALOG
            .iter()
            .filter(|e| e.provisioner == Provisioner::Ollama)
        {
            assert!(e.note.contains(" MB"), "{}", e.id);
        }
        assert!(find_entry("nope").is_none());
    }

    #[test]
    fn plans_follow_the_installed_tools() {
        let Some(hosted) = find_entry("openai-3-small") else {
            panic!("missing openai-3-small");
        };
        assert!(matches!(
            plan_provision(hosted, &|_| true),
            ProvisionPlan::NothingToDo { .. }
        ));
        let Some(ollama) = find_entry("nomic-embed-text") else {
            panic!("missing nomic-embed-text");
        };
        match plan_provision(ollama, &|t| t == "ollama") {
            ProvisionPlan::Run { command, what } => {
                assert_eq!(command, vec!["ollama", "pull", "nomic-embed-text"]);
                assert_eq!(what, "download nomic-embed-text");
            }
            other => panic!("{other:?}"),
        }
        let Some(tei) = find_entry("embeddinggemma-300m") else {
            panic!("missing embeddinggemma-300m");
        };
        match plan_provision(tei, &|_| false) {
            ProvisionPlan::Manual { missing, .. } => assert_eq!(missing, "docker"),
            other => panic!("{other:?}"),
        }
        match plan_provision(tei, &|_| true) {
            ProvisionPlan::Run { what, .. } => {
                assert_eq!(what, "start a server for google/embeddinggemma-300m");
            }
            other => panic!("{other:?}"),
        }
    }

    fn ollama_found(state: State, models: &[&str]) -> Found {
        Found {
            id: "ollama".to_owned(),
            label: "Ollama".to_owned(),
            state,
            reason: String::new(),
            models: Some(
                models
                    .iter()
                    .map(|n| Model {
                        name: (*n).to_owned(),
                        kind: Kind::Embedding,
                    })
                    .collect(),
            ),
        }
    }

    #[test]
    fn ollama_plans_never_run_anything() {
        let Some(e) = find_entry(LOCAL_EMBEDDING_ID) else {
            panic!("missing local entry");
        };
        let ready = |m: &[&str]| plan_ollama(e, &ollama_found(State::Reachable, m), true);
        assert!(matches!(
            ready(&["nomic-embed-text"]),
            ProvisionPlan::NothingToDo { .. }
        ));
        assert!(matches!(
            ready(&["nomic-embed-text:latest"]),
            ProvisionPlan::NothingToDo { .. }
        ));
        match ready(&["other"]) {
            ProvisionPlan::Manual { command, .. } => {
                assert_eq!(command, vec!["ollama", "pull", "nomic-embed-text"]);
            }
            other => panic!("{other:?}"),
        }
        match plan_ollama(e, &ollama_found(State::Unreachable, &[]), true) {
            ProvisionPlan::Manual { missing, .. } => assert!(missing.contains("Check again")),
            other => panic!("{other:?}"),
        }
        match plan_ollama(e, &ollama_found(State::Unreachable, &[]), false) {
            ProvisionPlan::Manual { missing, .. } => {
                assert!(missing.contains("https://ollama.com/download"));
            }
            other => panic!("{other:?}"),
        }
    }

    fn cfg(url: &str, dims: Option<u32>) -> EmbeddingConfig {
        EmbeddingConfig {
            driver: "openai-compatible".to_owned(),
            base_url: url.to_owned(),
            api_key: None,
            model: "m".to_owned(),
            dimensions: dims,
            timeout_ms: 5000,
            max_retries: 0,
            client: None,
            data_dir: None,
        }
    }

    #[tokio::test]
    async fn the_check_returns_the_width_or_the_reason() {
        let ok = serve(|_| {
            (
                200,
                r#"{"data":[{"index":0,"embedding":[0.1,0.2,0.3]}]}"#.to_owned(),
            )
        })
        .await;
        assert_eq!(check_embedding(cfg(&ok.url, None)).await, Ok(3));
        assert!(check_embedding(cfg(&ok.url, Some(4))).await.is_err());
        let bad = serve(|_| {
            (
                200,
                r#"{"data":[{"index":0,"embedding":["x",0.2]}]}"#.to_owned(),
            )
        })
        .await;
        assert!(check_embedding(cfg(&bad.url, None)).await.is_err());
    }

    #[tokio::test]
    #[ignore = "needs BFM_SMOKE_EMBEDDING_URL and a running local endpoint"]
    async fn smoke_local_embedding_latency() {
        let (Ok(url), Ok(model)) = (
            std::env::var("BFM_SMOKE_EMBEDDING_URL"),
            std::env::var("BFM_SMOKE_EMBEDDING_MODEL"),
        ) else {
            return;
        };
        let mk = || {
            let mut c = cfg(&url, None);
            c.model.clone_from(&model);
            c
        };
        let mut ms = Vec::new();
        let mut dims = 0;
        for _ in 0..9 {
            let t = std::time::Instant::now();
            match check_embedding(mk()).await {
                Ok(n) => dims = n,
                Err(e) => panic!("{e}"),
            }
            ms.push(t.elapsed().as_millis());
        }
        ms.sort_unstable();
        println!(
            "dims {dims}, median {} ms over {} calls",
            ms[ms.len() / 2],
            ms.len()
        );
    }
}
