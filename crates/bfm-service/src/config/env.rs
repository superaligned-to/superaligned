use bfm_core::compat::{Env, env_value};
use bfm_core::js_json::JsonValue;

use super::LlmProvider;

fn trimmed(env: &Env, name: &str) -> Option<String> {
    env_value(env, name)
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

fn s(v: &str) -> JsonValue {
    JsonValue::String(v.to_owned())
}

#[must_use]
pub fn env_config(env: &Env, data_dir: &str, storage_driver: &str) -> JsonValue {
    let ns = trimmed(env, "BFM_NAMESPACE").unwrap_or_else(|| "default".to_owned());
    let provider =
        trimmed(env, "BFM_LLM_PROVIDER").unwrap_or_else(|| LlmProvider::OpenAi.as_str().to_owned());
    let addr = trimmed(env, "BFM_LISTEN_ADDRESS").unwrap_or_else(|| "0.0.0.0".to_owned());
    let port = trimmed(env, "BFM_LISTEN_PORT").map_or(JsonValue::Number(8787.0), |v| s(&v));
    let mut m: Vec<(String, JsonValue)> = vec![
        ("data_dir".to_owned(), s(data_dir)),
        ("storage_driver".to_owned(), s(storage_driver)),
        ("default_namespace".to_owned(), s(&ns)),
        (
            "namespaces".to_owned(),
            JsonValue::Array(vec![JsonValue::Object(vec![("name".to_owned(), s(&ns))])]),
        ),
        ("listen_address".to_owned(), s(&addr)),
        ("listen_port".to_owned(), port),
        ("llm_provider".to_owned(), s(&provider)),
        (
            "codex_home".to_owned(),
            s(&format!("{}/codex", data_dir.trim_end_matches('/'))),
        ),
    ];
    for (key, name) in [
        ("model_fast", "BFM_MODEL_FAST"),
        ("model_deep", "BFM_MODEL_DEEP"),
        ("llm_base_url", "BFM_LLM_BASE_URL"),
        ("embedding_driver", "BFM_EMBEDDING_DRIVER"),
        ("embedding_model", "BFM_EMBEDDING_MODEL"),
        ("embedding_base_url", "BFM_EMBEDDING_BASE_URL"),
        ("embedding_dimensions", "BFM_EMBEDDING_DIMENSIONS"),
        ("pg_pool_max", "BFM_PG_POOL_MAX"),
        ("http_max_connections", "BFM_HTTP_MAX_CONNECTIONS"),
    ] {
        if let Some(v) = trimmed(env, name) {
            m.push((key.to_owned(), s(&v)));
        }
    }
    if let Some(v) = trimmed(env, "BFM_PUBLIC_URL") {
        m.push(("ui_origins".to_owned(), JsonValue::Array(vec![s(&v)])));
    }
    JsonValue::Object(m)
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
            raw.get("storage_driver").and_then(JsonValue::as_str),
            Some("sqlite")
        );
    }

    #[test]
    fn env_config_uses_personal_default_namespace_unless_selected() {
        assert_eq!(
            env_config(&Env::new(), "/data", "sqlite")
                .get("default_namespace")
                .and_then(JsonValue::as_str),
            Some("default")
        );
        assert_eq!(
            env_config(&env_of([("BFM_NAMESPACE", "work")]), "/data", "sqlite")
                .get("default_namespace")
                .and_then(JsonValue::as_str),
            Some("work")
        );
        let cfg = env_config(&Env::new(), "/data", "sqlite");
        let namespaces = cfg
            .get("namespaces")
            .and_then(JsonValue::as_array)
            .unwrap_or_else(|| panic!("container config has no namespaces array"));
        assert_eq!(
            namespaces[0].get("name").and_then(JsonValue::as_str),
            Some("default")
        );
        assert!(namespaces[0].get("readPrincipals").is_none());
        assert!(namespaces[0].get("writePrincipals").is_none());
    }
}
