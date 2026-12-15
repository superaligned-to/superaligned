use crate::core::compat::{Env, env_value, home_dir, process_env};

pub struct SecretEnv {
    pub key: &'static str,
    pub name: &'static str,
}

pub const SECRET_ENV: [SecretEnv; 1] = [SecretEnv {
    key: "database_url",
    name: "SUPERALIGNED_DATABASE_URL",
}];

#[must_use]
pub fn secret_env_value(env: &Env, key: &str) -> Option<String> {
    let entry = SECRET_ENV.iter().find(|entry| entry.key == key)?;
    env_value(env, entry.name).filter(|v| !v.trim().is_empty())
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
mod features;
mod parse;
pub(crate) mod schema;
pub(crate) mod validate;

pub use env::{ADMIN_TOKEN_ENV, env_config};
pub use features::{
    DEFAULT_CORROBORATION_THRESHOLD, DEFAULT_LOCAL_TIMEOUT_MS, DEFAULT_OLLAMA_BASE_URL,
    DEFAULT_OLLAMA_MODEL, DEFAULT_OPENAI_BASE_URL, DEFAULT_REMOTE_TIMEOUT_MS,
    EMBEDDINGS_API_KEY_ENV, EmbeddingMode, EmbeddingsConfig, LearningConfig, METRICS_ADDRESS_ENV,
    OTEL_EXPORTER_OTLP_ENDPOINT_ENV, OTEL_EXPORTER_OTLP_HEADERS_ENV,
    OTEL_EXPORTER_OTLP_TRACES_ENDPOINT_ENV, OTEL_RESOURCE_ATTRIBUTES_ENV, OTEL_SDK_DISABLED_ENV,
    OTEL_SERVICE_NAME_ENV, OTEL_TRACES_SAMPLER_ARG_ENV, TelemetryConfig, default_min_cosine_for,
    parse_metrics_address,
};
pub use parse::{
    AuthMode, Config, LogLevel, NO_DATABASE_URL, home_config_path, is_loopback_host,
    load_config_file, parse_config, read_config_path, require_database_url,
};
