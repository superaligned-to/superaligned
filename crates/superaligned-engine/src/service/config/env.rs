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

pub(super) const ENV_KEYS: [EnvKey; 10] = [
    ek("SUPERALIGNED_LOG_LEVEL", "log_level", true),
    ek("SUPERALIGNED_LISTEN_ADDRESS", "listen_address", false),
    ek("SUPERALIGNED_LISTEN_PORT", "listen_port", false),
    ek("SUPERALIGNED_AUTH_MODE", "auth_mode", false),
    ek("SUPERALIGNED_PUBLIC_URL", "public_url", false),
    ek("SUPERALIGNED_ALLOWED_HOSTS", "allowed_hosts", false),
    ek("SUPERALIGNED_PG_POOL_MAX", "pg_pool_max", false),
    ek(
        "SUPERALIGNED_HTTP_MAX_CONNECTIONS",
        "http_max_connections",
        false,
    ),
    ek(
        "SUPERALIGNED_PROJECTION_MEMORY_MB",
        "projection_memory_mb",
        false,
    ),
    ek("SUPERALIGNED_VECTOR_MEMORY_MB", "vector_memory_mb", false),
];

pub(super) const EMBEDDINGS_ENV: [(&str, &str); 3] = [
    ("SUPERALIGNED_EMBEDDINGS_MODE", "mode"),
    ("SUPERALIGNED_EMBEDDINGS_BASE_URL", "base_url"),
    ("SUPERALIGNED_EMBEDDINGS_MODEL", "model"),
];

pub const ADMIN_TOKEN_ENV: &str = "SUPERALIGNED_ADMIN_TOKEN";

const ADMIN: &str = "admin";

pub(super) fn trimmed(env: &Env, name: &str) -> Option<String> {
    env_value(env, name)
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

#[must_use]
pub fn env_config(env: &Env) -> Value {
    let mut m: Map<String, Value> = vec![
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
    let mut embeddings: Map<String, Value> = EMBEDDINGS_ENV
        .iter()
        .filter_map(|(name, key)| trimmed(env, name).map(|v| ((*key).to_owned(), s(&v))))
        .collect();
    if !embeddings.is_empty() {
        let on = embeddings.get("mode").and_then(Value::as_str) != Some("off");
        embeddings.insert("enabled".to_owned(), Value::Bool(on));
        m.insert("embeddings".to_owned(), Value::Object(embeddings));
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
        parse_config(&env_config(&env), &env).map_err(|e| e.text().to_owned())
    }

    #[test]
    fn auth_is_off_until_the_mode_is_set_and_other_modes_are_refused() {
        let unset = cfg_of(&[]).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(unset.auth_mode, AuthMode::None);
        assert!(unset.users.is_empty() && unset.tokens.is_empty());
        let set = cfg_of(&[("SUPERALIGNED_AUTH_MODE", "tokens")]).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(set.auth_mode, AuthMode::Tokens);
        assert!(!set.has_admin());
        let e = cfg_of(&[("SUPERALIGNED_AUTH_MODE", "oidc")])
            .err()
            .unwrap_or_default();
        assert!(e.contains("auth_mode"), "{e}");
    }

    #[test]
    fn embeddings_turn_on_from_the_environment() {
        let off = cfg_of(&[]).unwrap_or_else(|e| panic!("{e}"));
        assert!(!off.embeddings.enabled);
        let on = cfg_of(&[
            ("SUPERALIGNED_EMBEDDINGS_MODE", "openai"),
            (
                "SUPERALIGNED_EMBEDDINGS_BASE_URL",
                "https://api.openai.com/v1",
            ),
            ("SUPERALIGNED_EMBEDDINGS_MODEL", "text-embedding-3-small"),
            ("SUPERALIGNED_EMBEDDINGS_API_KEY", "sk-test"),
        ])
        .unwrap_or_else(|e| panic!("{e}"));
        assert!(on.embeddings.is_active());
        assert_eq!(on.embeddings.effective_model(), "text-embedding-3-small");
        assert_eq!(on.embeddings.api_key.as_deref(), Some("sk-test"));
        let derived = cfg_of(&[
            ("SUPERALIGNED_EMBEDDINGS_MODE", "openai"),
            ("SUPERALIGNED_EMBEDDINGS_MODEL", "text-embedding-3-small"),
        ])
        .unwrap_or_else(|e| panic!("{e}"));
        assert!(derived.embeddings.is_active());
        assert_eq!(
            derived.embeddings.effective_base_url().as_deref(),
            Some("https://api.openai.com/v1")
        );
        let e = cfg_of(&[("SUPERALIGNED_EMBEDDINGS_MODE", "openai")])
            .err()
            .unwrap_or_default();
        assert!(e.contains("model"), "{e}");
        let stopped =
            cfg_of(&[("SUPERALIGNED_EMBEDDINGS_MODE", "off")]).unwrap_or_else(|e| panic!("{e}"));
        assert!(!stopped.embeddings.enabled);
    }

    #[test]
    fn the_admin_token_declares_one_admin_by_its_hash() {
        let token = "0123456789abcdef0123456789abcdef";
        let cfg = cfg_of(&[
            ("SUPERALIGNED_AUTH_MODE", "tokens"),
            (ADMIN_TOKEN_ENV, token),
        ])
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
        assert_eq!(cfg.vector_memory_mb, 512);
        assert_eq!(cfg.public_url, None);
    }

    #[test]
    fn each_variable_reaches_its_key() {
        let cfg = cfg_of(&[
            ("SUPERALIGNED_LISTEN_ADDRESS", "127.0.0.1"),
            ("SUPERALIGNED_LISTEN_PORT", "18787"),
            ("SUPERALIGNED_AUTH_MODE", "tokens"),
            ("SUPERALIGNED_PUBLIC_URL", "http://superaligned.test"),
            ("SUPERALIGNED_ALLOWED_HOSTS", "superaligned,internal"),
            ("SUPERALIGNED_PG_POOL_MAX", "20"),
            ("SUPERALIGNED_HTTP_MAX_CONNECTIONS", "128"),
            ("SUPERALIGNED_PROJECTION_MEMORY_MB", "512"),
            ("SUPERALIGNED_VECTOR_MEMORY_MB", "768"),
        ])
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(cfg.listen_address, "127.0.0.1");
        assert_eq!(cfg.listen_port, 18787);
        assert_eq!(cfg.public_url.as_deref(), Some("http://superaligned.test"));
        assert_eq!(cfg.allowed_hosts.as_deref(), Some("superaligned,internal"));
        assert_eq!(cfg.pg_pool_max, 20);
        assert_eq!(cfg.http_max_connections, 128);
        assert_eq!(cfg.projection_memory_mb, 512);
        assert_eq!(cfg.vector_memory_mb, 768);
    }

    #[test]
    fn invalid_values_are_refused() {
        for (name, val, key) in [
            ("SUPERALIGNED_LISTEN_PORT", "0", "listen_port"),
            ("SUPERALIGNED_LISTEN_PORT", "http", "listen_port"),
            ("SUPERALIGNED_PG_POOL_MAX", "3", "pg_pool_max"),
            ("SUPERALIGNED_PG_POOL_MAX", "1001", "pg_pool_max"),
            (
                "SUPERALIGNED_HTTP_MAX_CONNECTIONS",
                "0",
                "http_max_connections",
            ),
            (
                "SUPERALIGNED_HTTP_MAX_CONNECTIONS",
                "65536",
                "http_max_connections",
            ),
            (
                "SUPERALIGNED_PROJECTION_MEMORY_MB",
                "0",
                "projection_memory_mb",
            ),
            (
                "SUPERALIGNED_PROJECTION_MEMORY_MB",
                "1048577",
                "projection_memory_mb",
            ),
            ("SUPERALIGNED_VECTOR_MEMORY_MB", "0", "vector_memory_mb"),
        ] {
            let e = cfg_of(&[(name, val)]).err().unwrap_or_default();
            assert!(e.contains(key), "{name}={val}: {e}");
        }
    }

    #[test]
    fn env_overrides_the_file_and_blank_env_does_not() {
        let file = Value::Object(
            vec![("log_level".to_owned(), s("error"))]
                .into_iter()
                .collect(),
        );
        let level = |v: &str| {
            let env = env_of([("SUPERALIGNED_LOG_LEVEL", v)]);
            parse_config(&file, &env)
                .unwrap_or_else(|e| panic!("{}", e.text()))
                .log_level
        };
        assert_eq!(level(" warn "), crate::service::config::LogLevel::Warn);
        assert_eq!(level("  "), crate::service::config::LogLevel::Error);
    }

    #[test]
    fn telemetry_config_parses_env_and_redacts_headers() {
        let cfg = cfg_of(&[
            ("SUPERALIGNED_METRICS_ADDRESS", "127.0.0.1"),
            ("OTEL_EXPORTER_OTLP_ENDPOINT", "http://127.0.0.1:4318"),
            (
                "OTEL_EXPORTER_OTLP_HEADERS",
                "authorization=Bearer%20secret_otlp_tok",
            ),
            ("OTEL_SERVICE_NAME", "memory-prod"),
            ("OTEL_RESOURCE_ATTRIBUTES", "deployment.environment=prod"),
            ("OTEL_TRACES_SAMPLER_ARG", "0.25"),
        ])
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            cfg.telemetry.metrics_address.as_deref(),
            Some("127.0.0.1:9464")
        );
        assert_eq!(cfg.telemetry.service_name, "memory-prod");
        assert!((cfg.telemetry.sample_ratio - 0.25).abs() < f64::EPSILON);
        assert_eq!(cfg.telemetry.otlp_headers.len(), 1);
        assert!(!format!("{:?}", cfg.telemetry).contains("secret_otlp_tok"));
        assert!(!cfg.to_json_value().to_string().contains("secret_otlp_tok"));
        let settings = cfg
            .telemetry
            .to_settings()
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            settings.otlp_endpoint.as_deref(),
            Some("http://127.0.0.1:4318/v1/traces")
        );

        for (name, val) in [
            ("SUPERALIGNED_METRICS_ADDRESS", "localhost"),
            ("OTEL_EXPORTER_OTLP_ENDPOINT", "ftp://collector:4318"),
            (
                "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT",
                "https://u:p@collector/v1/traces",
            ),
            ("OTEL_TRACES_SAMPLER_ARG", "1.5"),
            ("OTEL_TRACES_SAMPLER_ARG", "-0.1"),
            ("OTEL_SDK_DISABLED", "maybe"),
        ] {
            assert!(cfg_of(&[(name, val)]).is_err(), "{name}={val}");
        }
    }

    #[test]
    fn every_variable_is_documented() {
        let cfg_doc = include_str!("../../../../../docs/configuration.md");
        let host_doc = include_str!("../../../../../docs/self-hosting.md");
        let telemetry_names = [
            "SUPERALIGNED_METRICS_ADDRESS",
            "OTEL_EXPORTER_OTLP_ENDPOINT",
            "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT",
            "OTEL_EXPORTER_OTLP_HEADERS",
            "OTEL_SERVICE_NAME",
            "OTEL_RESOURCE_ATTRIBUTES",
            "OTEL_TRACES_SAMPLER_ARG",
            "OTEL_SDK_DISABLED",
        ];
        let names = ENV_KEYS
            .iter()
            .map(|e| e.name)
            .chain(EMBEDDINGS_ENV.iter().map(|(name, _)| *name))
            .chain(telemetry_names);
        for name in names {
            let tok = format!("`{name}`");
            assert!(cfg_doc.contains(&tok), "configuration.md lacks {name}");
            assert!(host_doc.contains(&tok), "self-hosting.md lacks {name}");
        }
    }
}
