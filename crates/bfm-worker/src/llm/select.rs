use std::sync::Arc;

use bfm_service::config::{Config, is_private_host};

use super::openai::{OpenAiTransport, OpenAiTransportOptions};
use super::{LlmError, Transport};
use bfm_service::http::http_client;

pub fn select_transport(
    config: &Config,
    client: Option<reqwest::Client>,
) -> Result<Arc<dyn Transport>, LlmError> {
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
    if config.llm_api_key.is_some() {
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
    format!("openai-compatible at {}", config.llm_base_url)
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
