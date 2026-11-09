//! The configuration surface: schema, env chains, discovery and the loader.
//!
//! The config file is TOML (`memory.toml`). `schema` is the one field table,
//! `validate` is the validator the file and the settings patch path share, and
//! `parse` is the reader, the loader and the discovery chains.

use crate::env_compat::{Env, env_value};

pub struct SecretEnv {
    pub key: &'static str,
    pub name: &'static str,
}

pub const SECRET_ENV: [SecretEnv; 6] = [
    SecretEnv {
        key: "embedding_api_key",
        name: "MEMORY_EMBEDDING_API_KEY",
    },
    SecretEnv {
        key: "llm_api_key",
        name: "MEMORY_LLM_API_KEY",
    },
    SecretEnv {
        key: "decision_api_key",
        name: "MEMORY_DECISION_API_KEY",
    },
    SecretEnv {
        key: "telegram_bot_token",
        name: "MEMORY_TELEGRAM_BOT_TOKEN",
    },
    SecretEnv {
        key: "database_url",
        name: "MEMORY_DATABASE_URL",
    },
    SecretEnv {
        key: "redis_url",
        name: "MEMORY_REDIS_URL",
    },
];

#[must_use]
pub fn secret_env_value(env: &Env, key: &str) -> Option<String> {
    let entry = SECRET_ENV.iter().find(|entry| entry.key == key)?;
    env_value(env, entry.name)
}

#[must_use]
pub fn default_home() -> String {
    std::env::var("HOME").unwrap_or_else(|_| "/".to_owned())
}

pub(crate) fn join_path(base: &str, rest: &str) -> String {
    let mut parts: Vec<&str> = base.split('/').filter(|part| !part.is_empty()).collect();
    for part in rest.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    if base.starts_with('/') {
        format!("/{}", parts.join("/"))
    } else {
        parts.join("/")
    }
}

#[must_use]
pub fn expand_tilde_in(input: &str, home: &str) -> String {
    if input == "~" {
        return home.to_owned();
    }
    if let Some(rest) = input.strip_prefix("~/") {
        return join_path(home, rest);
    }
    input.to_owned()
}

#[must_use]
pub fn expand_tilde(input: &str) -> String {
    expand_tilde_in(input, &default_home())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError {
    message: String,
}

impl ConfigError {
    #[must_use]
    pub fn message(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }

    #[must_use]
    pub fn text(&self) -> &str {
        &self.message
    }
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for ConfigError {}

mod parse;
pub(crate) mod schema;
pub(crate) mod validate;

pub use parse::{
    BackupDriver, CacheDriver, Config, DecisionProvider, EmbeddingDriver, LlmProvider, LogLevel,
    NamespacePolicy, StorageDriver, config_invariant, home_config_path, is_loopback_host,
    is_private_host, load_config_file, parse_config, read_config_path,
};
pub use schema::{SchemaField, config_key_count, config_keys, schema_shape};
