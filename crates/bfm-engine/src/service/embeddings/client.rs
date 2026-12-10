use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::core::search::vector::l2_normalize;
use crate::service::config::EmbeddingsConfig;

const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
const DEFAULT_BATCH_TIMEOUT_MS: u64 = 30_000;
const MAX_EMBED_INPUT_CHARS: usize = 6000;
const QWEN3_QUERY_PREFIX: &str = "Instruct: Given a user prompt, retrieve directly relevant memories about the user's projects, decisions, and rules\nQuery: ";

fn format_query_input(model: &str, text: &str) -> String {
    if model.to_ascii_lowercase().starts_with("qwen3-embedding") {
        format!("{QWEN3_QUERY_PREFIX}{text}")
    } else {
        text.to_owned()
    }
}

fn truncate_embed_input(text: &str) -> String {
    if text.len() <= MAX_EMBED_INPUT_CHARS {
        return text.to_owned();
    }
    let mut end = MAX_EMBED_INPUT_CHARS;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

#[derive(Serialize)]
struct EmbedRequest<'a> {
    model: &'a str,
    input: &'a [String],
    #[serde(skip_serializing_if = "Option::is_none")]
    dimensions: Option<usize>,
}

#[derive(Deserialize)]
struct EmbedResponse {
    data: Vec<EmbedItem>,
}

#[derive(Deserialize)]
struct EmbedItem {
    index: usize,
    embedding: Vec<f32>,
}

#[derive(Clone)]
pub struct EmbeddingClient {
    http: reqwest::Client,
    endpoint: String,
    model: String,
    model_identity: String,
    dimensions: Option<usize>,
    api_key: Option<String>,
    query_timeout: Duration,
    batch_timeout: Duration,
}

impl std::fmt::Debug for EmbeddingClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EmbeddingClient")
            .field("endpoint", &self.endpoint)
            .field("model", &self.model)
            .field("model_identity", &self.model_identity)
            .field("dimensions", &self.dimensions)
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .field("query_timeout", &self.query_timeout)
            .field("batch_timeout", &self.batch_timeout)
            .finish()
    }
}

fn tls_config() -> Result<rustls::ClientConfig, String> {
    crate::service::tls::install_crypto_provider();
    let mut roots = rustls::RootCertStore::empty();
    for cert in rustls_native_certs::load_native_certs().certs {
        let _ = roots.add(cert);
    }
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut cfg = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("tls config error: {e}"))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(cfg)
}

impl EmbeddingClient {
    pub fn from_config(cfg: &EmbeddingsConfig) -> Result<Self, String> {
        let base_url = cfg
            .effective_base_url()
            .ok_or_else(|| "embeddings base_url is not configured".to_owned())?;
        let parsed = url::Url::parse(&base_url).map_err(|e| format!("invalid base_url: {e}"))?;
        if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
            return Err("embeddings base_url must use http or https with a host".to_owned());
        }
        let model = cfg.effective_model();
        if model.is_empty() {
            return Err("embeddings model is not configured".to_owned());
        }
        let endpoint = if base_url.ends_with("/embeddings") {
            base_url
        } else {
            format!("{base_url}/embeddings")
        };
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .tls_backend_preconfigured(tls_config()?)
            .build()
            .map_err(|e| format!("failed to build embeddings http client: {e}"))?;
        Ok(Self {
            http,
            endpoint,
            model,
            model_identity: cfg.model_identity(),
            dimensions: cfg.dimensions,
            api_key: cfg.api_key.clone(),
            query_timeout: Duration::from_millis(cfg.effective_timeout_ms()),
            batch_timeout: Duration::from_millis(DEFAULT_BATCH_TIMEOUT_MS),
        })
    }

    #[must_use]
    pub fn model_identity(&self) -> &str {
        &self.model_identity
    }

    #[must_use]
    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    pub async fn embed_query(&self, text: &str) -> Result<Vec<f32>, String> {
        let formatted = format_query_input(&self.model, text);
        let mut results = self
            .embed_with_timeout(&[formatted], self.query_timeout)
            .await?;
        results
            .pop()
            .ok_or_else(|| "embedding response returned zero vectors".to_owned())
    }

    pub async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, String> {
        self.embed_with_timeout(texts, self.batch_timeout).await
    }

    pub async fn embed_with_timeout(
        &self,
        texts: &[String],
        timeout: Duration,
    ) -> Result<Vec<Vec<f32>>, String> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let clipped: Vec<String> = texts.iter().map(|t| truncate_embed_input(t)).collect();
        let payload = EmbedRequest {
            model: &self.model,
            input: &clipped,
            dimensions: self.dimensions,
        };
        let mut req = self
            .http
            .post(&self.endpoint)
            .timeout(timeout)
            .header(reqwest::header::ACCEPT, "application/json")
            .json(&payload);
        if let Some(key) = &self.api_key {
            req = req.bearer_auth(key);
        }
        let mut resp = req.send().await.map_err(|err| {
            if err.is_timeout() {
                format!(
                    "embeddings request timed out after {}ms",
                    timeout.as_millis()
                )
            } else {
                format!("embeddings request failed: {err}")
            }
        })?;
        let status = resp.status();
        let mut body = Vec::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| format!("failed reading embeddings response: {e}"))?
        {
            if body.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
                return Err("embeddings response exceeded size limit".to_owned());
            }
            body.extend_from_slice(&chunk);
        }
        if !status.is_success() {
            let preview = String::from_utf8_lossy(&body[..body.len().min(200)]);
            return Err(format!(
                "embeddings endpoint returned HTTP {status}: {preview}"
            ));
        }
        let parsed: EmbedResponse = serde_json::from_slice(&body)
            .map_err(|e| format!("invalid embeddings JSON response: {e}"))?;
        if parsed.data.len() != texts.len() {
            return Err(format!(
                "embeddings count mismatch: requested {}, received {}",
                texts.len(),
                parsed.data.len()
            ));
        }
        let mut items = parsed.data;
        items.sort_by_key(|item| item.index);
        let mut expected_dims: Option<usize> = None;
        let mut out = Vec::with_capacity(items.len());
        for (idx, item) in items.into_iter().enumerate() {
            if item.index != idx {
                return Err(format!(
                    "embeddings index mismatch at slot {idx}: got {}",
                    item.index
                ));
            }
            let slice = match self.dimensions {
                Some(cap) if item.embedding.len() > cap => &item.embedding[..cap],
                Some(cap) if item.embedding.len() < cap => {
                    return Err(format!(
                        "embeddings dims {} smaller than configured dimensions {cap}",
                        item.embedding.len()
                    ));
                }
                _ => item.embedding.as_slice(),
            };
            if slice.is_empty() {
                return Err("embeddings endpoint returned empty vector".to_owned());
            }
            match expected_dims {
                None => expected_dims = Some(slice.len()),
                Some(d) if d != slice.len() => {
                    return Err(format!(
                        "inconsistent embedding dimensions: expected {d}, got {}",
                        slice.len()
                    ));
                }
                Some(_) => {}
            }
            let unit = l2_normalize(slice).ok_or_else(|| {
                "embeddings endpoint returned non-finite or zero vector".to_owned()
            })?;
            out.push(unit);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        MAX_EMBED_INPUT_CHARS, QWEN3_QUERY_PREFIX, format_query_input, truncate_embed_input,
    };

    #[test]
    fn truncate_embed_input_preserves_short_text_and_clips_multibyte_safely() {
        assert_eq!(truncate_embed_input("hello"), "hello");
        let long = "a".repeat(MAX_EMBED_INPUT_CHARS + 500);
        assert_eq!(truncate_embed_input(&long).len(), MAX_EMBED_INPUT_CHARS);
        let unicode = format!("{}ééé", "x".repeat(MAX_EMBED_INPUT_CHARS - 1));
        let clipped = truncate_embed_input(&unicode);
        assert!(clipped.len() <= MAX_EMBED_INPUT_CHARS);
        assert!(clipped.is_char_boundary(clipped.len()));
    }

    #[test]
    fn format_query_input_prefixes_qwen3_only() {
        assert_eq!(
            format_query_input("qwen3-embedding:0.6b", "hello"),
            format!("{QWEN3_QUERY_PREFIX}hello")
        );
        assert_eq!(
            format_query_input("text-embedding-3-small", "hello"),
            "hello"
        );
    }
}
