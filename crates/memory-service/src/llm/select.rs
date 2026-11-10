//! The one place that turns configuration into a transport.
//!
//! Ported from `apps/server/src/llm-select.ts`. Every entrypoint that needs
//! inference calls this, so `serve` and `doctor` cannot end up disagreeing
//! about which provider is in use.

use std::sync::Arc;

use crate::config::{Config, is_private_host};

use super::chatgpt::ChatGptTransport;
use super::chatgpt_auth::{ChatGptTokens, Endpoints, Store};
use super::claude::{ClaudeTransport, ClaudeTransportOptions};
use super::cli::{ContainedRunner, contained_env};
use super::codex::{CodexTransport, CodexTransportOptions, ProcessSpawner};
use super::openai::{OpenAiTransport, OpenAiTransportOptions, http_client};
use super::opencode::{OpenCodeTransport, OpenCodeTransportOptions};
use super::{LlmError, Transport};

/// `selectTransport`: the provider switch. The OpenAI-compatible arm gets a
/// metered client (the costs slice installs the meter via `meter`); the CLI
/// arms spawn the configured binary with its containment vector, and Claude
/// Code and OpenCode see only the allowlisted environment.
pub fn select_transport(
    config: &Config,
    client: Option<reqwest::Client>,
) -> Result<Arc<dyn Transport>, LlmError> {
    match config.llm_provider {
        crate::config::LlmProvider::OpenAi => {
            Ok(Arc::new(OpenAiTransport::new(OpenAiTransportOptions {
                base_url: config.llm_base_url.clone(),
                api_key: config.llm_api_key.clone(),
                client: match client {
                    Some(client) => client,
                    None => http_client()?,
                },
                data_dir: Some(std::path::PathBuf::from(&config.data_dir)),
            })?))
        }
        crate::config::LlmProvider::Codex => {
            Ok(Arc::new(CodexTransport::new(CodexTransportOptions {
                data_dir: Some(std::path::PathBuf::from(&config.data_dir)),
                executable: config.codex_executable.clone(),
                codex_home: config.codex_home.clone(),
                reasoning_effort: None,
                spawner: Arc::new(ProcessSpawner),
            })))
        }
        crate::config::LlmProvider::ChatGpt => {
            let http = match client {
                Some(client) => client,
                None => http_client()?,
            };
            let tokens = ChatGptTokens::new(
                Store::in_dir(std::path::Path::new(&config.data_dir)),
                http.clone(),
                Endpoints::default(),
            );

            Ok(Arc::new(ChatGptTransport::new(
                Arc::new(tokens),
                config.llm_base_url.clone(),
                http,
            )))
        }
        crate::config::LlmProvider::Claude => {
            Ok(Arc::new(ClaudeTransport::new(ClaudeTransportOptions {
                executable: config.claude_executable.clone(),
                home: config.claude_home.clone(),
                env: contained_env(std::env::vars()),
                runner: Arc::new(ContainedRunner),
            })))
        }
        crate::config::LlmProvider::OpenCode => {
            Ok(Arc::new(OpenCodeTransport::new(OpenCodeTransportOptions {
                executable: config.opencode_executable.clone(),
                home: config.opencode_home.clone(),
                env: contained_env(std::env::vars()),
                runner: Arc::new(ContainedRunner),
            })))
        }
    }
}

/// A keyless endpoint is legal anywhere, so this is advice, never a refusal:
/// it explains the 401 the first call is about to hit. Private hosts are left
/// alone because local runtimes and internal gateways usually want no key.
#[must_use]
pub fn keyless_public_endpoint(config: &Config) -> Option<String> {
    if config.llm_provider != crate::config::LlmProvider::OpenAi || config.llm_api_key.is_some() {
        return None;
    }
    let host = url_host(&config.llm_base_url)?;
    if is_private_host(&host) {
        return None;
    }
    let key = crate::config::SECRET_ENV
        .iter()
        .find(|entry| entry.key == "llm_api_key")
        .map(|entry| entry.name)
        .unwrap_or("MEMORY_LLM_API_KEY");
    Some(format!(
        "no llm_api_key and {host} is a public endpoint; set {key} if it needs one"
    ))
}

fn url_host(base_url: &str) -> Option<String> {
    let url = url::Url::parse(base_url).ok()?;
    url.host_str().map(str::to_owned)
}

/// What `doctor` prints, and what a diagnostics reader needs to see.
#[must_use]
pub fn describe_provider(config: &Config) -> String {
    match config.llm_provider {
        crate::config::LlmProvider::OpenAi => {
            format!("openai-compatible at {}", config.llm_base_url)
        }
        crate::config::LlmProvider::Codex => {
            format!("codex CLI ({})", config.codex_executable)
        }
        crate::config::LlmProvider::ChatGpt => "ChatGPT sign-in".to_owned(),
        crate::config::LlmProvider::Claude => {
            format!("claude CLI ({})", config.claude_executable)
        }
        crate::config::LlmProvider::OpenCode => {
            format!("opencode CLI ({})", config.opencode_executable)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_provider_description_names_what_is_configured() {
        // The description is a pure function of the two provider fields; the
        // full config's parse is exercised by the config lane.
        let config = config_with("openai", "https://api.openai.com/v1");
        assert_eq!(
            describe_provider(&config),
            "openai-compatible at https://api.openai.com/v1"
        );
        let config = config_with("codex", "https://api.openai.com/v1");
        assert!(describe_provider(&config).starts_with("codex CLI ("));
        let config = config_with("claude", "https://api.openai.com/v1");
        assert_eq!(describe_provider(&config), "claude CLI (claude)");
        assert!(select_transport(&config, None).is_ok());
        let config = config_with("opencode", "https://api.openai.com/v1");
        assert_eq!(describe_provider(&config), "opencode CLI (opencode)");
        assert!(select_transport(&config, None).is_ok());
    }

    #[test]
    fn keyless_advice_skips_private_hosts_and_keyed_endpoints() {
        let mut config = config_with("openai", "https://api.openai.com/v1");
        let advice = keyless_public_endpoint(&config).unwrap_or_default();
        assert!(advice.contains("public endpoint"), "{advice}");
        config.llm_base_url = "http://127.0.0.1:11434/v1".to_owned();
        assert_eq!(keyless_public_endpoint(&config), None);
        config.llm_base_url = "https://api.openai.com/v1".to_owned();
        config.llm_api_key = Some("sk-test".to_owned());
        assert_eq!(keyless_public_endpoint(&config), None);
    }

    fn config_with(provider: &str, base_url: &str) -> Config {
        // A minimal config object, built the way the parser builds one, so the
        // test keeps working if the parser grows a field.
        let mut raw = memory_core::js_json::JsonValue::Object(vec![]);
        if let memory_core::js_json::JsonValue::Object(entries) = &mut raw {
            entries.push((
                "data_dir".to_owned(),
                memory_core::js_json::JsonValue::String("/tmp/memory-select".to_owned()),
            ));
            entries.push((
                "llm_provider".to_owned(),
                memory_core::js_json::JsonValue::String(provider.to_owned()),
            ));
            entries.push((
                "llm_base_url".to_owned(),
                memory_core::js_json::JsonValue::String(base_url.to_owned()),
            ));
        }
        crate::config::parse_config(&raw, &crate::env_compat::Env::new(), "/tmp/memory-home")
            .unwrap_or_else(|error| panic!("{error}"))
    }
}
