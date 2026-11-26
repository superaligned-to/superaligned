use bfm_core::compat::Env;
use bfm_core::json::num;
use bfm_service::config::{Config, parse_config};
use serde_json::Value;
use url::Url;

use super::store_write::{obj, str_val};

pub const DATA_DIR: &str = "~/.bfm/data";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum StorageChoice {
    #[default]
    Embedded,
    Postgres(String),
}

impl StorageChoice {
    #[must_use]
    pub fn driver(&self) -> &'static str {
        match self {
            Self::Embedded => "postgres-embedded",
            Self::Postgres(_) => "postgres",
        }
    }
}

#[must_use]
pub fn storage_labels(download_mb: Option<u64>) -> Vec<String> {
    let size = download_mb.map_or_else(String::new, |mb| format!("~{mb} MB, "));
    vec![
        format!(
            "Managed PostgreSQL (recommended)  (BFM downloads PostgreSQL 18, {size}into ~/.bfm/postgres and runs it with `serve`)"
        ),
        "Existing PostgreSQL  (paste a postgres:// URL; pgvector used when available)".to_owned(),
    ]
}

pub fn validate_postgres_url(raw: &str) -> Option<String> {
    let v = raw.trim();
    if v.starts_with("postgres://") || v.starts_with("postgresql://") {
        return None;
    }
    Some("a postgres:// or postgresql:// URL".to_owned())
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Embedding {
    #[default]
    None,
    Endpoint {
        base_url: String,
        api_key: Option<String>,
        model: String,
        dimensions: Option<u32>,
    },
}

#[derive(Clone, Debug, Default)]
pub struct InitAnswers {
    pub storage: StorageChoice,
    pub harness: Option<String>,
    pub llm_base_url: String,
    pub llm_api_key: Option<String>,
    pub model_fast: String,
    pub model_deep: String,
    pub embedding: Embedding,
}

pub fn schema_defaults() -> Config {
    let raw = obj(vec![("embedding_api_key", str_val("x"))]);
    match parse_config(&raw, &Env::new(), "/") {
        Ok(c) => c,
        Err(e) => panic!("config defaults do not parse: {}", e.text()),
    }
}

pub fn validate_url(raw: &str) -> Option<String> {
    let Ok(u) = Url::parse(raw.trim()) else {
        return Some("that is not a URL".to_owned());
    };
    if u.scheme() != "http" && u.scheme() != "https" {
        return Some("the URL must be http or https".to_owned());
    }
    None
}

pub fn validate_dimensions(raw: &str) -> Option<String> {
    let v = raw.trim();
    if v.is_empty() || v.parse::<u32>().is_ok_and(|n| (1..=32768).contains(&n)) {
        return None;
    }
    Some("a whole number between 1 and 32768, or blank".to_owned())
}

pub fn restart_hint(running: bool, service: bool) -> Option<&'static str> {
    if service {
        return Some("bfm service restart");
    }
    running.then_some("bfm restart")
}

pub fn build_config(a: &InitAnswers) -> Value {
    let mut c: Vec<(&str, Value)> = vec![
        ("data_dir", str_val(DATA_DIR)),
        ("storage_driver", str_val(a.storage.driver())),
    ];
    if let StorageChoice::Postgres(url) = &a.storage {
        c.push(("database_url", str_val(url.trim())));
    }
    match &a.harness {
        Some(p) => c.push(("llm_provider", str_val(p))),
        None => {
            c.push(("llm_base_url", str_val(&a.llm_base_url)));
            if let Some(k) = &a.llm_api_key {
                c.push(("llm_api_key", str_val(k)));
            }
        }
    }
    for (key, model) in [("model_fast", &a.model_fast), ("model_deep", &a.model_deep)] {
        if !model.is_empty() {
            c.push((key, str_val(model)));
        }
    }
    match &a.embedding {
        Embedding::None => c.push(("embedding_driver", str_val("none"))),
        Embedding::Endpoint {
            base_url,
            api_key,
            model,
            dimensions,
        } => {
            c.push(("embedding_base_url", str_val(base_url)));
            c.push(("embedding_model", str_val(model)));
            if let Some(n) = dimensions {
                c.push(("embedding_dimensions", num(f64::from(*n))));
            }
            if let Some(k) = api_key {
                c.push(("embedding_api_key", str_val(k)));
            }
        }
    }
    obj(c)
}

pub fn validate_built_config(cfg: &Value, home: &str) -> Option<String> {
    parse_config(cfg, &Env::new(), home)
        .err()
        .map(|e| e.text().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use bfm_service::config::{EmbeddingDriver, StorageDriver};

    fn answers() -> InitAnswers {
        InitAnswers {
            llm_base_url: "http://127.0.0.1:11434/v1".to_owned(),
            llm_api_key: Some("k".to_owned()),
            model_fast: "m1".to_owned(),
            model_deep: "m2".to_owned(),
            embedding: Embedding::Endpoint {
                base_url: "http://127.0.0.1:11434/v1".to_owned(),
                api_key: None,
                model: "nomic-embed-text".to_owned(),
                dimensions: Some(768),
            },
            ..InitAnswers::default()
        }
    }

    fn parsed(a: &InitAnswers) -> Config {
        parse_config(&build_config(a), &Env::new(), "/home/u").unwrap_or_else(|e| panic!("{e}"))
    }

    #[test]
    fn the_answers_build_a_config_that_loads() {
        let c = parsed(&answers());
        assert_eq!(c.storage_driver, StorageDriver::PostgresEmbedded);
        assert_eq!(c.llm_base_url, "http://127.0.0.1:11434/v1");
        assert_eq!(c.llm_api_key.as_deref(), Some("k"));
        assert_eq!((c.model_fast.as_str(), c.model_deep.as_str()), ("m1", "m2"));
        assert_eq!(c.embedding_model, "nomic-embed-text");
        assert_eq!(c.embedding_dimensions, Some(768));
        assert!(c.embedding_api_key.is_none());
    }

    #[test]
    fn a_harness_provider_writes_no_endpoint_no_key_and_only_a_chosen_model() {
        let mut a = InitAnswers {
            harness: Some("claude-code".to_owned()),
            ..answers()
        };
        a.model_fast = String::new();
        a.model_deep = String::new();
        let cfg = build_config(&a);
        for key in ["llm_api_key", "llm_base_url", "model_fast", "model_deep"] {
            assert!(cfg.get(key).is_none(), "{key}");
        }
        let c = parsed(&a);
        assert_eq!(c.llm_provider.as_str(), "claude-code");
        assert_eq!((c.llm_api_key, c.model_fast.as_str()), (None, ""));
        a.model_fast = "haiku".to_owned();
        assert_eq!(parsed(&a).model_fast, "haiku");
    }

    #[test]
    fn each_storage_choice_and_keyword_only_load() {
        let mut a = answers();
        a.storage = StorageChoice::Postgres(" postgres://u:pw@db:5432/x ".to_owned());
        a.embedding = Embedding::None;
        let c = parsed(&a);
        assert_eq!(c.storage_driver, StorageDriver::Postgres);
        assert_eq!(c.database_url.as_deref(), Some("postgres://u:pw@db:5432/x"));
        assert_eq!(c.embedding_driver, EmbeddingDriver::None);
    }

    #[test]
    fn inputs_are_validated() {
        assert!(validate_url("https://api.openai.com/v1").is_none());
        assert!(validate_url("ftp://x").is_some() && validate_url("nope").is_some());
        assert!(validate_postgres_url("postgresql://h/db").is_none());
        assert!(validate_postgres_url("mysql://h/db").is_some());
        assert!(validate_dimensions("").is_none() && validate_dimensions("768").is_none());
        assert!(validate_dimensions("0").is_some() && validate_dimensions("wide").is_some());
        assert_eq!(restart_hint(true, false), Some("bfm restart"));
        assert_eq!(restart_hint(false, true), Some("bfm service restart"));
        assert_eq!(restart_hint(false, false), None);
    }
}
