//! Reading the engine config from environment variables.

use crate::core::access::{CatalogScope, EVERY_GRAPH, Scope, token_hash};
use crate::core::compat::{Env, env_value};
use crate::core::json::num;
use serde_json::{Map, Value};

use crate::core::json::{obj, s};

pub(super) struct EnvKey {
    pub name: &'static str,
    pub key: &'static str,
    pub file: bool,
}

const fn ek(name: &'static str, key: &'static str, file: bool) -> EnvKey {
    EnvKey { name, key, file }
}

pub(super) const ENV_KEYS: [EnvKey; 18] = [
    ek("BFM_STORAGE_DRIVER", "storage_driver", true),
    ek("BFM_CACHE_DRIVER", "cache_driver", true),
    ek("BFM_LOG_LEVEL", "log_level", true),
    ek("BFM_LISTEN_ADDRESS", "listen_address", false),
    ek("BFM_LISTEN_PORT", "listen_port", false),
    ek("BFM_AUTH_MODE", "auth_mode", false),
    ek("BFM_PUBLIC_URL", "public_url", false),
    ek("BFM_LLM_BASE_URL", "llm_base_url", false),
    ek("BFM_MODEL_FAST", "model_fast", false),
    ek("BFM_MODEL_DEEP", "model_deep", false),
    ek("BFM_EMBEDDING_DRIVER", "embedding_driver", false),
    ek("BFM_EMBEDDING_MODEL", "embedding_model", false),
    ek("BFM_EMBEDDING_BASE_URL", "embedding_base_url", false),
    ek("BFM_EMBEDDING_DIMENSIONS", "embedding_dimensions", false),
    ek("BFM_PG_POOL_MAX", "pg_pool_max", false),
    ek("BFM_HTTP_MAX_CONNECTIONS", "http_max_connections", false),
    ek("BFM_PROJECTION_MEMORY_MB", "projection_memory_mb", false),
    ek("BFM_DEFAULT_ONTOLOGY", "default_ontology", false),
];

pub const ADMIN_TOKEN_ENV: &str = "BFM_ADMIN_TOKEN";

const ADMIN: &str = "admin";

pub(super) fn trimmed(env: &Env, name: &str) -> Option<String> {
    env_value(env, name)
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

#[must_use]
pub fn env_config(env: &Env, data_dir: &str, storage_driver: &str) -> Value {
    let mut m: Map<String, Value> = vec![
        ("data_dir".to_owned(), s(data_dir)),
        ("storage_driver".to_owned(), s(storage_driver)),
        ("listen_address".to_owned(), s("0.0.0.0")),
        ("listen_port".to_owned(), num(8787.0)),
    ]
    .into_iter()
    .collect();
    for e in ENV_KEYS.iter().filter(|e| !e.file) {
        let Some(v) = trimmed(env, e.name) else {
            continue;
        };
        m.insert(e.key.to_owned(), s(&v));
    }
    if let Some(token) = trimmed(env, ADMIN_TOKEN_ENV) {
        m.insert(
            "users".to_owned(),
            Value::Array(vec![obj(vec![("id", s(ADMIN)), ("name", s(ADMIN))])]),
        );
        m.insert(
            "tokens".to_owned(),
            Value::Array(vec![obj(vec![
                ("id", s(ADMIN)),
                ("user", s(ADMIN)),
                ("hash", s(&token_hash(&token))),
                (
                    "catalog",
                    Value::Array(CatalogScope::ALL.iter().map(|c| s(c.as_str())).collect()),
                ),
                (
                    "grants",
                    obj(vec![(
                        EVERY_GRAPH,
                        Value::Array(Scope::ALL.iter().map(|c| s(c.as_str())).collect()),
                    )]),
                ),
            ])]),
        );
    }
    Value::Object(m)
}

#[cfg(test)]
mod tests {
    use crate::core::compat::env_of;

    use super::*;
    use crate::service::config::{AuthMode, Config, parse_config};

    fn cfg_of(pairs: &[(&str, &str)]) -> Result<Config, String> {
        let env: Env = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        parse_config(
            &env_config(&env, "/data", "postgres-embedded"),
            &env,
            "/home/x",
        )
        .map_err(|e| e.text().to_owned())
    }

    #[test]
    fn the_namespace_variable_is_refused() {
        let e = cfg_of(&[("BFM_NAMESPACE", "team")])
            .err()
            .unwrap_or_else(|| panic!("BFM_NAMESPACE must be refused"));
        assert!(e.starts_with("namespaces were removed"), "{e}");
        assert!(e.contains("unset BFM_NAMESPACE"), "{e}");
    }

    #[test]
    fn auth_is_off_until_the_mode_is_set_and_other_modes_are_refused() {
        let unset = cfg_of(&[]).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(unset.auth_mode, AuthMode::None);
        assert!(unset.users.is_empty() && unset.tokens.is_empty());
        let set = cfg_of(&[("BFM_AUTH_MODE", "tokens")]).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(set.auth_mode, AuthMode::Tokens);
        assert!(!set.has_admin());
        let e = cfg_of(&[("BFM_AUTH_MODE", "oidc")])
            .err()
            .unwrap_or_default();
        assert!(e.contains("auth_mode"), "{e}");
    }

    #[test]
    fn the_admin_token_declares_one_admin_by_its_hash() {
        let token = "0123456789abcdef0123456789abcdef";
        let cfg = cfg_of(&[("BFM_AUTH_MODE", "tokens"), (ADMIN_TOKEN_ENV, token)])
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(cfg.has_admin());
        assert_eq!(cfg.users.len(), 1);
        assert_eq!(cfg.users[0].id, "admin");
        assert_eq!(cfg.tokens.len(), 1);
        assert_eq!(cfg.tokens[0].user, "admin");
        assert_eq!(cfg.tokens[0].hash, token_hash(token));
        assert_eq!(
            cfg.tokens[0].catalog,
            crate::core::access::CatalogScopes::ALL
        );
        assert_eq!(
            cfg.tokens[0].grants,
            crate::core::access::Grants::new(crate::core::access::Scopes::ALL, Vec::new())
        );
        assert!(!cfg.to_json_value().to_string().contains(token));
        let e = cfg_of(&[(ADMIN_TOKEN_ENV, token)])
            .err()
            .unwrap_or_default();
        assert!(e.starts_with("accounts are declared"), "{e}");
        assert!(!e.contains(token), "{e}");
    }

    #[test]
    fn defaults_listen_on_all_interfaces_at_8787() {
        let cfg = cfg_of(&[]).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(cfg.listen_address, "0.0.0.0");
        assert_eq!(cfg.listen_port, 8787);
        assert_eq!(cfg.pg_pool_max, 10);
        assert_eq!(cfg.http_max_connections, 64);
        assert_eq!(cfg.projection_memory_mb, 4096);
        assert_eq!(cfg.public_url, None);
    }

    #[test]
    fn each_variable_reaches_its_key() {
        let cfg = cfg_of(&[
            ("BFM_LISTEN_ADDRESS", "127.0.0.1"),
            ("BFM_LISTEN_PORT", "18787"),
            ("BFM_AUTH_MODE", "tokens"),
            ("BFM_PUBLIC_URL", "http://bfm.test"),
            ("BFM_EMBEDDING_BASE_URL", "http://emb.test/v1"),
            ("BFM_EMBEDDING_DIMENSIONS", "768"),
            ("BFM_PG_POOL_MAX", "20"),
            ("BFM_HTTP_MAX_CONNECTIONS", "128"),
            ("BFM_PROJECTION_MEMORY_MB", "512"),
            ("BFM_DEFAULT_ONTOLOGY", "none"),
        ])
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(cfg.listen_address, "127.0.0.1");
        assert_eq!(cfg.listen_port, 18787);
        assert_eq!(cfg.public_url.as_deref(), Some("http://bfm.test"));
        assert_eq!(cfg.embedding_base_url, "http://emb.test/v1");
        assert_eq!(cfg.embedding_dimensions, Some(768));
        assert_eq!(cfg.pg_pool_max, 20);
        assert_eq!(cfg.http_max_connections, 128);
        assert_eq!(cfg.projection_memory_mb, 512);
        assert_eq!(cfg.default_ontology, "none");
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
            ("BFM_PROJECTION_MEMORY_MB", "0", "projection_memory_mb"),
            (
                "BFM_PROJECTION_MEMORY_MB",
                "1048577",
                "projection_memory_mb",
            ),
        ] {
            let e = cfg_of(&[(name, val)]).err().unwrap_or_default();
            assert!(e.contains(key), "{name}={val}: {e}");
        }
    }

    #[test]
    fn the_driver_is_the_callers() {
        let raw = env_config(&env_of([]), "/data", "postgres-embedded");
        assert_eq!(
            raw.get("storage_driver").and_then(Value::as_str),
            Some("postgres-embedded")
        );
    }

    #[test]
    fn a_padded_storage_driver_is_accepted() {
        let env = env_of([
            ("BFM_STORAGE_DRIVER", " postgres "),
            ("BFM_DATABASE_URL", "postgres://u:p@db/bfm"),
        ]);
        let cfg = parse_config(&env_config(&env, "/data", "postgres"), &env, "/home/x")
            .unwrap_or_else(|e| panic!("{}", e.text()));
        assert_eq!(
            cfg.storage_driver,
            crate::service::config::StorageDriver::Postgres
        );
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
        assert_eq!(level(" warn "), crate::service::config::LogLevel::Warn);
        assert_eq!(level("  "), crate::service::config::LogLevel::Error);
    }

    #[test]
    fn every_variable_is_documented() {
        let cfg_doc = include_str!("../../../../../docs/configuration.md");
        let host_doc = include_str!("../../../../../docs/self-hosting.md");
        for e in &ENV_KEYS {
            let tok = format!("`{}`", e.name);
            assert!(cfg_doc.contains(&tok), "configuration.md lacks {}", e.name);
            assert!(host_doc.contains(&tok), "self-hosting.md lacks {}", e.name);
        }
    }
}
