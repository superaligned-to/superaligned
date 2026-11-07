use std::time::Duration;

use memory_core::temporal::parse_instant;
use serde_json::Value;
use url::Url;

const HOUR_MS: f64 = 3_600_000.0;

const ADVICE: &str = "a cold load costs seconds on the first recall after it; keep it loaded with OLLAMA_KEEP_ALIVE (on macOS: `launchctl setenv OLLAMA_KEEP_ALIVE 24h`, then restart Ollama)";

/// A warning when `base_url` is an Ollama server that will soon unload, or
/// has not loaded, `model`. Anything that does not answer `/api/ps` as
/// Ollama does gets no check.
pub async fn keep_alive_warning(base_url: &str, model: &str, now_ms: f64) -> Option<String> {
    let origin = Url::parse(base_url).ok()?.origin().ascii_serialization();
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(2))
        .build()
        .ok()?;
    let res = client.get(format!("{origin}/api/ps")).send().await.ok()?;
    if !res.status().is_success() {
        return None;
    }
    let body: Value = res.json().await.ok()?;
    let models = body.get("models")?.as_array()?;
    let tagged = format!("{model}:latest");
    let loaded = models.iter().find(|m| {
        ["name", "model"]
            .iter()
            .filter_map(|k| m.get(*k).and_then(Value::as_str))
            .any(|n| n == model || n == tagged)
    });
    let Some(loaded) = loaded else {
        return Some(format!(
            "Ollama has not loaded the embedding model {model}; {ADVICE}"
        ));
    };
    let expires = loaded
        .get("expires_at")
        .and_then(Value::as_str)
        .and_then(parse_instant)?;
    let left = expires - now_ms;
    if left >= HOUR_MS {
        return None;
    }
    Some(format!(
        "Ollama unloads the embedding model {model} in {} minutes; {ADVICE}",
        (left / 60_000.0).max(0.0).round()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::test_http::serve;

    const NOW: f64 = 1_793_000_000_000.0;

    fn ps(name: &str, expires_in_ms: f64) -> String {
        let at = memory_core::temporal::iso_instant(NOW + expires_in_ms).unwrap_or_default();
        format!(r#"{{"models":[{{"name":"{name}","model":"{name}","expires_at":"{at}"}}]}}"#)
    }

    async fn check(status: u16, body: String, model: &str) -> Option<String> {
        memory_service::tls::install_crypto_provider();
        let stub = serve(move |_| (status, body.clone())).await;
        keep_alive_warning(&format!("{}/v1", stub.url), model, NOW).await
    }

    #[tokio::test]
    async fn the_default_five_minutes_warns_with_the_setting_to_change() {
        let w = check(
            200,
            ps("qwen3-embedding:0.6b", 5.0 * 60_000.0),
            "qwen3-embedding:0.6b",
        )
        .await;
        let w = w.unwrap_or_default();
        assert!(w.contains("in 5 minutes"), "{w}");
        assert!(w.contains("OLLAMA_KEEP_ALIVE"), "{w}");
        assert!(w.contains("launchctl setenv OLLAMA_KEEP_ALIVE 24h"), "{w}");
    }

    #[tokio::test]
    async fn a_model_kept_for_a_day_passes() {
        let w = check(
            200,
            ps("qwen3-embedding:0.6b", 24.0 * HOUR_MS),
            "qwen3-embedding:0.6b",
        )
        .await;
        assert_eq!(w, None);
    }

    #[tokio::test]
    async fn an_untagged_model_matches_its_latest_tag() {
        let w = check(
            200,
            ps("nomic-embed-text:latest", 24.0 * HOUR_MS),
            "nomic-embed-text",
        )
        .await;
        assert_eq!(w, None);
    }

    #[tokio::test]
    async fn a_model_ollama_has_not_loaded_warns() {
        let w = check(
            200,
            ps("other:latest", 24.0 * HOUR_MS),
            "qwen3-embedding:0.6b",
        )
        .await;
        assert!(w.unwrap_or_default().contains("has not loaded"));
    }

    #[tokio::test]
    async fn an_endpoint_that_is_not_ollama_gets_no_check() {
        assert_eq!(check(404, "{}".to_owned(), "m").await, None);
        assert_eq!(check(200, r#"{"data":[]}"#.to_owned(), "m").await, None);
    }
}
