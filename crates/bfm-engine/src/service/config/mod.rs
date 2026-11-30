//! The configuration surface: schema, env chains, discovery and the loader.
//!
//! The config file is TOML (`bfm.toml`). `schema` is the one field table,
//! `validate` is the validator the file and the settings patch path share, and
//! `parse` is the reader, the loader and the discovery chains.

use crate::core::compat::{Env, env_value, home_dir, process_env};
use serde_json::{Map, Value};

pub struct SecretEnv {
    pub key: &'static str,
    pub name: &'static str,
}

pub const SECRET_ENV: [SecretEnv; 2] = [
    SecretEnv {
        key: "embedding_api_key",
        name: "BFM_EMBEDDING_API_KEY",
    },
    SecretEnv {
        key: "database_url",
        name: "BFM_DATABASE_URL",
    },
];

#[must_use]
pub fn secret_env_value(env: &Env, key: &str) -> Option<String> {
    let entry = SECRET_ENV.iter().find(|entry| entry.key == key)?;
    env_value(env, entry.name)
}

#[must_use]
pub fn default_home() -> String {
    home_dir(&process_env()).unwrap_or_else(|| "/".to_owned())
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

mod auth;
mod env;
mod parse;
pub(crate) mod schema;
pub(crate) mod validate;

pub use env::{ADMIN_TOKEN_ENV, env_config};
pub use parse::{
    AuthMode, CacheDriver, Config, EmbeddingDriver, LogLevel, NO_DATABASE_URL, config_invariant,
    home_config_path, is_loopback_host, is_private_host, load_config_file, parse_config,
    read_config_path, require_database_url,
};
pub use schema::{config_key_count, config_keys};

pub type Entries = Map<String, Value>;

#[must_use]
pub fn effective(cfg: &Config) -> Entries {
    match cfg.to_json_value() {
        Value::Object(entries) => entries,
        _ => Map::new(),
    }
}
