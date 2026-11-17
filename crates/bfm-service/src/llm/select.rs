use std::sync::Arc;

use crate::config::{Config, is_private_host};

use super::openai::{OpenAiTransport, OpenAiTransportOptions, http_client};
use super::{Job, LlmError, Transport};
use crate::settings::{StoreEntries, effective_get};

pub fn select_transport(
    config: &Config,
    client: Option<reqwest::Client>,
) -> Result<Arc<dyn Transport>, LlmError> {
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
    let key = crate::config::SECRET_ENV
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

fn entry<'a>(entries: &'a StoreEntries, key: &str) -> Option<&'a str> {
    effective_get(entries, key)
        .and_then(serde_json::Value::as_str)
        .filter(|v| !v.is_empty())
}

const JOBS: [Job; 2] = [Job::Extraction, Job::Judge];

#[must_use]
pub fn model_for(entries: &StoreEntries, job: Job) -> String {
    entry(entries, &format!("{}_model", job.as_str()))
        .or_else(|| entry(entries, "model_fast"))
        .unwrap_or_default()
        .to_owned()
}

#[must_use]
pub fn describe_routes(entries: &StoreEntries) -> Vec<String> {
    JOBS.iter()
        .map(|&job| format!("{}: {}", job.as_str(), model_for(entries, job)))
        .collect()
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

    fn entries(pairs: &[(&str, &str)]) -> StoreEntries {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), serde_json::Value::String((*v).to_owned())))
            .collect()
    }

    #[test]
    fn a_job_model_overrides_the_fast_model_for_that_job_only() {
        let e = entries(&[("model_fast", "f"), ("judge_model", "j")]);
        assert_eq!(model_for(&e, Job::Extraction), "f");
        assert_eq!(model_for(&e, Job::Judge), "j");
        assert_eq!(describe_routes(&e), ["extraction: f", "judge: j"]);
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
        crate::config::parse_config(&raw, &bfm_core::compat::Env::new(), "/tmp/memory-home")
            .unwrap_or_else(|error| panic!("{error}"))
    }
}
