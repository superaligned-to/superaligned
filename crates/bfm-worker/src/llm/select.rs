use std::sync::Arc;

use bfm_service::config::{Config, is_private_host};

use super::harness::{HarnessTransport, spec};
use super::openai::{OpenAiTransport, OpenAiTransportOptions};
use super::{LlmError, Transport};
use bfm_service::http::http_client;

fn harness(config: &Config) -> Option<HarnessTransport> {
    Some(HarnessTransport::new(
        spec(config.llm_provider.as_str())?,
        config.llm_command.clone(),
        config.llm_concurrency as usize,
    ))
}

pub fn select_transport(
    config: &Config,
    client: Option<reqwest::Client>,
) -> Result<Arc<dyn Transport>, LlmError> {
    if let Some(h) = harness(config) {
        return Ok(Arc::new(h));
    }

    Ok(Arc::new(OpenAiTransport::new(OpenAiTransportOptions {
        base_url: config.llm_base_url.clone(),
        api_key: config.llm_api_key.clone(),
        client: match client {
            Some(client) => client,
            None => http_client().map_err(LlmError::message)?,
        },
    })?))
}

/// A keyless endpoint is legal anywhere, so this is advice, never a refusal:
/// it explains the 401 the first call is about to hit. Private hosts are left
/// alone because local runtimes and internal gateways usually want no key.
#[must_use]
pub fn keyless_public_endpoint(config: &Config) -> Option<String> {
    if config.llm_api_key.is_some() || harness(config).is_some() {
        return None;
    }
    let host = url_host(&config.llm_base_url)?;
    if is_private_host(&host) {
        return None;
    }
    let key = bfm_service::config::SECRET_ENV
        .iter()
        .find(|entry| entry.key == "llm_api_key")
        .map(|entry| entry.name)
        .unwrap_or("BFM_LLM_API_KEY");
    Some(format!(
        "no llm_api_key and {host} is a public endpoint; set {key} if it needs one"
    ))
}

fn url_host(base_url: &str) -> Option<String> {
    let url = url::Url::parse(base_url).ok()?;
    url.host_str().map(str::to_owned)
}

#[must_use]
pub fn describe_provider(config: &Config) -> String {
    match harness(config) {
        Some(h) => h.describe(),
        None => format!("openai-compatible at {}", config.llm_base_url),
    }
}

/// The harness CLI's `--version` line; `None` for an HTTP endpoint.
pub async fn provider_version(config: &Config) -> Option<Result<String, LlmError>> {
    Some(harness(config)?.version().await)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_provider_description_names_the_endpoint() {
        let config = config_with("https://api.openai.com/v1");
        assert_eq!(
            describe_provider(&config),
            "openai-compatible at https://api.openai.com/v1"
        );
        assert!(select_transport(&config, None).is_ok());
    }

    #[test]
    fn keyless_advice_skips_private_hosts_and_keyed_endpoints() {
        let mut config = config_with("https://api.openai.com/v1");
        let advice = keyless_public_endpoint(&config).unwrap_or_default();
        assert!(advice.contains("public endpoint"), "{advice}");
        config.llm_base_url = "http://127.0.0.1:11434/v1".to_owned();
        assert_eq!(keyless_public_endpoint(&config), None);
        config.llm_base_url = "https://api.openai.com/v1".to_owned();
        config.llm_api_key = Some("sk-test".to_owned());
        assert_eq!(keyless_public_endpoint(&config), None);
    }

    #[tokio::test]
    async fn a_harness_provider_selects_the_cli_and_names_its_binary() {
        let mut config = config_with("https://api.openai.com/v1");
        assert!(provider_version(&config).await.is_none());
        config.llm_provider = bfm_service::config::LlmProvider::ClaudeCode;
        config.llm_command = Some("/nonexistent/claude".to_owned());
        assert_eq!(
            describe_provider(&config),
            "claude-code CLI at /nonexistent/claude"
        );
        assert_eq!(keyless_public_endpoint(&config), None);
        let transport = select_transport(&config, None).unwrap_or_else(|e| panic!("{e}"));
        let err = transport
            .complete(crate::llm::TransportRequest {
                model: String::new(),
                job: None,
                messages: vec![crate::llm::user_message("hi")],
                timeout_ms: 5000,
                signal: None,
            })
            .await
            .err()
            .map(|e| e.message)
            .unwrap_or_default();
        assert!(
            err.starts_with("could not start /nonexistent/claude"),
            "{err}"
        );
        let version = provider_version(&config).await;
        assert!(matches!(version, Some(Err(_))));
        config.llm_command = None;
        config.llm_provider = bfm_service::config::LlmProvider::Pi;
        assert!(describe_provider(&config).starts_with("pi CLI"));
    }

    fn config_with(base_url: &str) -> Config {
        // A minimal config object, built the way the parser builds one, so the
        // test keeps working if the parser grows a field.
        let mut raw = serde_json::Value::Object(vec![].into_iter().collect());
        if let serde_json::Value::Object(entries) = &mut raw {
            entries.insert(
                "data_dir".to_owned(),
                serde_json::Value::String("/tmp/memory-select".to_owned()),
            );
            entries.insert(
                "llm_base_url".to_owned(),
                serde_json::Value::String(base_url.to_owned()),
            );
        }
        bfm_service::config::parse_config(&raw, &bfm_core::compat::Env::new(), "/tmp/memory-home")
            .unwrap_or_else(|error| panic!("{error}"))
    }
}
