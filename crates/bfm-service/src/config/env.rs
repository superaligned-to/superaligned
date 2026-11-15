use bfm_core::compat::{Env, env_value};
use bfm_core::json::num;
use serde_json::{Map, Value};

use super::LlmProvider;

pub struct EnvKey {
    pub name: &'static str,
    pub key: &'static str,
    pub file: bool,
}

const fn ek(name: &'static str, key: &'static str, file: bool) -> EnvKey {
    EnvKey { name, key, file }
}

pub const ENV_KEYS: [EnvKey; 17] = [
    ek("BFM_STORAGE_DRIVER", "storage_driver", true),
    ek("BFM_CACHE_DRIVER", "cache_driver", true),
    ek("BFM_LOG_LEVEL", "log_level", true),
    ek("BFM_NAMESPACE", "default_namespace", false),
    ek("BFM_LISTEN_ADDRESS", "listen_address", false),
    ek("BFM_LISTEN_PORT", "listen_port", false),
    ek("BFM_PUBLIC_URL", "ui_origins", false),
    ek("BFM_LLM_PROVIDER", "llm_provider", false),
    ek("BFM_LLM_BASE_URL", "llm_base_url", false),
    ek("BFM_MODEL_FAST", "model_fast", false),
    ek("BFM_MODEL_DEEP", "model_deep", false),
    ek("BFM_EMBEDDING_DRIVER", "embedding_driver", false),
    ek("BFM_EMBEDDING_MODEL", "embedding_model", false),
    ek("BFM_EMBEDDING_BASE_URL", "embedding_base_url", false),
    ek("BFM_EMBEDDING_DIMENSIONS", "embedding_dimensions", false),
    ek("BFM_PG_POOL_MAX", "pg_pool_max", false),
    ek("BFM_HTTP_MAX_CONNECTIONS", "http_max_connections", false),
];

pub(super) fn trimmed(env: &Env, name: &str) -> Option<String> {
    env_value(env, name)
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

fn s(v: &str) -> Value {
    Value::String(v.to_owned())
}

fn named(ns: &str) -> Value {
    Value::Array(vec![Value::Object(
        vec![("name".to_owned(), s(ns))].into_iter().collect(),
    )])
}

#[must_use]
pub fn env_config(env: &Env, data_dir: &str, storage_driver: &str) -> Value {
    let mut m: Map<String, Value> = vec![
        ("data_dir".to_owned(), s(data_dir)),
        ("storage_driver".to_owned(), s(storage_driver)),
        ("default_namespace".to_owned(), s("default")),
        ("namespaces".to_owned(), named("default")),
        ("listen_address".to_owned(), s("0.0.0.0")),
        ("listen_port".to_owned(), num(8787.0)),
        ("llm_provider".to_owned(), s(LlmProvider::OpenAi.as_str())),
        (
            "codex_home".to_owned(),
            s(&format!("{}/codex", data_dir.trim_end_matches('/'))),
        ),
    ]
    .into_iter()
    .collect();
    for e in ENV_KEYS.iter().filter(|e| !e.file) {
        let Some(v) = trimmed(env, e.name) else {
            continue;
        };
        match e.key {
            "default_namespace" => {
                m.insert("namespaces".to_owned(), named(&v));
                m.insert(e.key.to_owned(), s(&v));
            }
            "ui_origins" => {
                m.insert(e.key.to_owned(), Value::Array(vec![s(&v)]));
            }
            _ => {
                m.insert(e.key.to_owned(), s(&v));
            }
        }
    }
    Value::Object(m)
}

#[cfg(test)]
mod tests {
    use bfm_core::compat::env_of;

    use super::*;
    use crate::config::{Config, parse_config};

    fn cfg_of(pairs: &[(&str, &str)]) -> Result<Config, String> {
        let env: Env = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        parse_config(&env_config(&env, "/data", "sqlite"), &env, "/home/x")
            .map_err(|e| e.text().to_owned())
    }

    #[test]
    fn defaults_listen_on_all_interfaces_at_8787() {
        let cfg = cfg_of(&[]).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(cfg.listen_address, "0.0.0.0");
        assert_eq!(cfg.listen_port, 8787);
        assert_eq!(cfg.pg_pool_max, 10);
        assert_eq!(cfg.http_max_connections, 64);
        assert!(cfg.ui_origins.is_empty());
    }

    #[test]
    fn each_variable_reaches_its_key() {
        let cfg = cfg_of(&[
            ("BFM_LISTEN_ADDRESS", "127.0.0.1"),
            ("BFM_LISTEN_PORT", "18787"),
            ("BFM_PUBLIC_URL", "http://bfm.test"),
            ("BFM_EMBEDDING_BASE_URL", "http://emb.test/v1"),
            ("BFM_EMBEDDING_DIMENSIONS", "768"),
            ("BFM_PG_POOL_MAX", "20"),
            ("BFM_HTTP_MAX_CONNECTIONS", "128"),
        ])
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(cfg.listen_address, "127.0.0.1");
        assert_eq!(cfg.listen_port, 18787);
        assert_eq!(cfg.ui_origins, ["http://bfm.test"]);
        assert_eq!(cfg.embedding_base_url, "http://emb.test/v1");
        assert_eq!(cfg.embedding_dimensions, Some(768));
        assert_eq!(cfg.pg_pool_max, 20);
        assert_eq!(cfg.http_max_connections, 128);
    }

    #[test]
    fn the_embedding_driver_reaches_its_key() {
        let cfg = cfg_of(&[("BFM_EMBEDDING_DRIVER", "none")]).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(cfg.embedding_driver.as_str(), "none");
        let e = cfg_of(&[("BFM_EMBEDDING_DRIVER", "bogus")])
            .err()
            .unwrap_or_default();
        assert!(e.contains("embedding_driver"), "{e}");
    }

    #[test]
    fn invalid_values_are_refused() {
        for (name, val, key) in [
            ("BFM_LISTEN_PORT", "0", "listen_port"),
            ("BFM_LISTEN_PORT", "http", "listen_port"),
            ("BFM_EMBEDDING_BASE_URL", "not a url", "embedding_base_url"),
            ("BFM_EMBEDDING_DIMENSIONS", "many", "embedding_dimensions"),
            ("BFM_PG_POOL_MAX", "3", "pg_pool_max"),
            ("BFM_PG_POOL_MAX", "1001", "pg_pool_max"),
            ("BFM_HTTP_MAX_CONNECTIONS", "0", "http_max_connections"),
            ("BFM_HTTP_MAX_CONNECTIONS", "65536", "http_max_connections"),
        ] {
            let e = cfg_of(&[(name, val)]).err().unwrap_or_default();
            assert!(e.contains(key), "{name}={val}: {e}");
        }
    }

    #[test]
    fn the_driver_is_the_callers() {
        let raw = env_config(&env_of([]), "/data", "sqlite");
        assert_eq!(
            raw.get("storage_driver").and_then(Value::as_str),
            Some("sqlite")
        );
    }

    #[test]
    fn env_config_uses_personal_default_namespace_unless_selected() {
        assert_eq!(
            env_config(&Env::new(), "/data", "sqlite")
                .get("default_namespace")
                .and_then(Value::as_str),
            Some("default")
        );
        assert_eq!(
            env_config(&env_of([("BFM_NAMESPACE", "work")]), "/data", "sqlite")
                .get("default_namespace")
                .and_then(Value::as_str),
            Some("work")
        );
        let cfg = env_config(&Env::new(), "/data", "sqlite");
        let namespaces = cfg
            .get("namespaces")
            .and_then(Value::as_array)
            .unwrap_or_else(|| panic!("container config has no namespaces array"));
        assert_eq!(
            namespaces[0].get("name").and_then(Value::as_str),
            Some("default")
        );
        assert!(namespaces[0].get("readPrincipals").is_none());
        assert!(namespaces[0].get("writePrincipals").is_none());
    }

    #[test]
    fn a_padded_storage_driver_is_accepted() {
        let env = env_of([
            ("BFM_STORAGE_DRIVER", " postgres "),
            ("BFM_DATABASE_URL", "postgres://u:p@db/bfm"),
        ]);
        let cfg = parse_config(&env_config(&env, "/data", "postgres"), &env, "/home/x")
            .unwrap_or_else(|e| panic!("{}", e.text()));
        assert_eq!(cfg.storage_driver, crate::config::StorageDriver::Postgres);
    }

    #[test]
    fn env_overrides_the_file_and_blank_env_does_not() {
        let file = Value::Object(
            vec![("log_level".to_owned(), s("error"))]
                .into_iter()
                .collect(),
        );
        let level = |v: &str| {
            let env = env_of([("BFM_LOG_LEVEL", v)]);
            parse_config(&file, &env, "/home/x")
                .unwrap_or_else(|e| panic!("{}", e.text()))
                .log_level
        };
        assert_eq!(level(" warn "), crate::config::LogLevel::Warn);
        assert_eq!(level("  "), crate::config::LogLevel::Error);
    }

    #[test]
    fn every_variable_is_documented() {
        let cfg_doc = include_str!("../../../../docs/configuration.md");
        let host_doc = include_str!("../../../../docs/self-hosting.md");
        for e in &ENV_KEYS {
            let tok = format!("`{}`", e.name);
            assert!(cfg_doc.contains(&tok), "configuration.md lacks {}", e.name);
            assert!(host_doc.contains(&tok), "self-hosting.md lacks {}", e.name);
        }
    }
}
