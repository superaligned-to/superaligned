use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::MigrateError;

pub const DEFAULT_PAGE_LIMIT: usize = 1000;
pub const DEFAULT_TIMEOUT_SECS: u64 = 60;
pub const SCRUB_PII_HEADER: &str = "x-superaligned-scrub-pii";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndpointConfig {
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

impl EndpointConfig {
    #[must_use]
    pub fn new(url: impl Into<String>, token: Option<String>) -> Self {
        Self {
            url: url.into().trim().trim_end_matches('/').to_owned(),
            token: token.and_then(|t| {
                let trimmed = t.trim().to_owned();
                (!trimmed.is_empty()).then_some(trimmed)
            }),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetryPolicy {
    pub max_retries: usize,
    pub base_backoff_ms: u64,
    pub max_backoff_ms: u64,
    pub timeout_secs: u64,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_retries: 6,
            base_backoff_ms: 250,
            max_backoff_ms: 60_000,
            timeout_secs: DEFAULT_TIMEOUT_SECS,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServerQuotas {
    pub max_graphs: Option<usize>,
    pub max_memories: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CreateGraphOutcome {
    Created,
    AlreadyExists,
}

#[derive(Clone)]
pub struct MigrateHttpClient {
    http: reqwest::Client,
    retry: RetryPolicy,
}

impl MigrateHttpClient {
    pub fn new(retry: RetryPolicy) -> Result<Self, MigrateError> {
        let tls = build_tls_config()?;
        let http = reqwest::Client::builder()
            .tls_backend_preconfigured(tls)
            .timeout(Duration::from_secs(retry.timeout_secs.max(1)))
            .build()
            .map_err(|e| MigrateError::Http {
                status: None,
                message: format!("failed to build HTTP client: {e}"),
            })?;
        Ok(Self { http, retry })
    }

    pub fn with_defaults() -> Result<Self, MigrateError> {
        Self::new(RetryPolicy::default())
    }

    pub async fn list_graphs(
        &self,
        ep: &EndpointConfig,
    ) -> Result<(Vec<Value>, ServerQuotas), MigrateError> {
        let url = format!("{}/v1/graphs", ep.url.trim_end_matches('/'));
        let body = self.get_json(ep, &url).await?;
        let graphs = body
            .as_array()
            .or_else(|| body.get("graphs").and_then(Value::as_array))
            .cloned()
            .unwrap_or_default();
        let quotas = extract_server_quotas(&body);
        Ok((graphs, quotas))
    }

    pub async fn create_graph(
        &self,
        ep: &EndpointConfig,
        name: &str,
        ontology: Option<&str>,
    ) -> Result<CreateGraphOutcome, MigrateError> {
        let url = format!("{}/v1/graphs", ep.url.trim_end_matches('/'));
        let payload = match ontology {
            Some(ont) => json!({ "name": name, "ontology": ont }),
            None => json!({ "name": name }),
        };
        let mut attempt = 0usize;
        loop {
            let mut req = self
                .http
                .post(&url)
                .header("content-type", "application/json")
                .body(payload.to_string());
            if let Some(tok) = ep.token.as_deref() {
                req = req.bearer_auth(tok);
            }
            match req.send().await {
                Ok(resp) => {
                    let status = resp.status().as_u16();
                    let retry_after = extract_retry_after(&resp);
                    let text = resp.text().await.unwrap_or_default();
                    if (200..300).contains(&status) {
                        return Ok(CreateGraphOutcome::Created);
                    }
                    if status == 409 {
                        return Ok(CreateGraphOutcome::AlreadyExists);
                    }
                    if let Some(wait) = self.retry_delay(status, retry_after, attempt, &text)? {
                        attempt += 1;
                        tokio::time::sleep(wait).await;
                        continue;
                    }
                    return Err(map_http_error(status, &text, retry_after));
                }
                Err(err) => {
                    if attempt < self.retry.max_retries {
                        let wait = self.exponential_backoff(attempt);
                        attempt += 1;
                        tokio::time::sleep(wait).await;
                        continue;
                    }
                    return Err(MigrateError::Http {
                        status: None,
                        message: format!("{}: {}", ep.url, failure_text(&err)),
                    });
                }
            }
        }
    }

    pub async fn get_ontology(
        &self,
        ep: &EndpointConfig,
        graph: &str,
    ) -> Result<Value, MigrateError> {
        let url = format!(
            "{}/v1/graphs/{}/ontology",
            ep.url.trim_end_matches('/'),
            encode_segment(graph)
        );
        self.get_json(ep, &url).await
    }

    pub async fn import_ontology(
        &self,
        ep: &EndpointConfig,
        graph: &str,
        doc: &Value,
    ) -> Result<Value, MigrateError> {
        let url = format!(
            "{}/v1/graphs/{}/ontology/import",
            ep.url.trim_end_matches('/'),
            encode_segment(graph)
        );
        self.post_json(ep, &url, doc, false).await
    }

    pub async fn graph_stats(
        &self,
        ep: &EndpointConfig,
        graph: &str,
    ) -> Result<Value, MigrateError> {
        let url = format!(
            "{}/v1/graphs/{}/stats",
            ep.url.trim_end_matches('/'),
            encode_segment(graph)
        );
        self.get_json(ep, &url).await
    }

    pub async fn list_all_nodes(
        &self,
        ep: &EndpointConfig,
        graph: &str,
    ) -> Result<Vec<Value>, MigrateError> {
        self.fetch_paged_collection(ep, graph, "nodes").await
    }

    pub async fn list_all_edges(
        &self,
        ep: &EndpointConfig,
        graph: &str,
    ) -> Result<Vec<Value>, MigrateError> {
        self.fetch_paged_collection(ep, graph, "edges").await
    }

    pub async fn apply_batch(
        &self,
        ep: &EndpointConfig,
        graph: &str,
        body: &Value,
        scrub_pii: bool,
    ) -> Result<Value, MigrateError> {
        let url = format!(
            "{}/v1/graphs/{}/apply",
            ep.url.trim_end_matches('/'),
            encode_segment(graph)
        );
        self.post_json(ep, &url, body, scrub_pii).await
    }

    async fn fetch_paged_collection(
        &self,
        ep: &EndpointConfig,
        graph: &str,
        collection: &str,
    ) -> Result<Vec<Value>, MigrateError> {
        let base = ep.url.trim_end_matches('/');
        let encoded_graph = encode_segment(graph);
        let mut items: Vec<Value> = Vec::new();
        let mut offset = 0usize;

        loop {
            let url = format!(
                "{base}/v1/graphs/{encoded_graph}/{collection}?limit={DEFAULT_PAGE_LIMIT}&offset={offset}"
            );
            let parsed = self.get_json(ep, &url).await?;
            let page = parsed
                .as_array()
                .or_else(|| parsed.get(collection).and_then(Value::as_array))
                .cloned()
                .unwrap_or_default();
            let page_len = page.len();
            items.extend(page);

            let has_more = parsed
                .get("has_more")
                .and_then(Value::as_bool)
                .unwrap_or(page_len >= DEFAULT_PAGE_LIMIT);
            if !has_more {
                break;
            }
            let next_offset = parsed
                .get("next_offset")
                .and_then(Value::as_u64)
                .and_then(|v| usize::try_from(v).ok());
            match next_offset {
                Some(next) if next > offset => offset = next,
                Some(_) => break,
                None if page_len == 0 => break,
                None => offset = offset.saturating_add(page_len),
            }
        }
        Ok(items)
    }

    async fn get_json(&self, ep: &EndpointConfig, url: &str) -> Result<Value, MigrateError> {
        let mut attempt = 0usize;
        loop {
            let mut req = self.http.get(url);
            if let Some(tok) = ep.token.as_deref() {
                req = req.bearer_auth(tok);
            }
            match req.send().await {
                Ok(resp) => {
                    let status = resp.status().as_u16();
                    let retry_after = extract_retry_after(&resp);
                    let text = resp.text().await.unwrap_or_default();
                    if (200..300).contains(&status) {
                        return serde_json::from_str(&text).map_err(|e| MigrateError::Json {
                            message: format!("invalid JSON from {url}: {e}"),
                        });
                    }
                    if let Some(wait) = self.retry_delay(status, retry_after, attempt, &text)? {
                        attempt += 1;
                        tokio::time::sleep(wait).await;
                        continue;
                    }
                    return Err(map_http_error(status, &text, retry_after));
                }
                Err(err) => {
                    if attempt < self.retry.max_retries {
                        let wait = self.exponential_backoff(attempt);
                        attempt += 1;
                        tokio::time::sleep(wait).await;
                        continue;
                    }
                    return Err(MigrateError::Http {
                        status: None,
                        message: format!("{}: {}", ep.url, failure_text(&err)),
                    });
                }
            }
        }
    }

    async fn post_json(
        &self,
        ep: &EndpointConfig,
        url: &str,
        body: &Value,
        scrub_pii: bool,
    ) -> Result<Value, MigrateError> {
        let serialized = body.to_string();
        let mut attempt = 0usize;
        loop {
            let mut req = self
                .http
                .post(url)
                .header("content-type", "application/json")
                .body(serialized.clone());
            if scrub_pii {
                req = req.header(SCRUB_PII_HEADER, "1");
            }
            if let Some(tok) = ep.token.as_deref() {
                req = req.bearer_auth(tok);
            }
            match req.send().await {
                Ok(resp) => {
                    let status = resp.status().as_u16();
                    let retry_after = extract_retry_after(&resp);
                    let text = resp.text().await.unwrap_or_default();
                    if (200..300).contains(&status) {
                        return serde_json::from_str(&text).map_err(|e| MigrateError::Json {
                            message: format!("invalid JSON from {url}: {e}"),
                        });
                    }
                    if let Some(wait) = self.retry_delay(status, retry_after, attempt, &text)? {
                        attempt += 1;
                        tokio::time::sleep(wait).await;
                        continue;
                    }
                    return Err(map_http_error(status, &text, retry_after));
                }
                Err(err) => {
                    if attempt < self.retry.max_retries {
                        let wait = self.exponential_backoff(attempt);
                        attempt += 1;
                        tokio::time::sleep(wait).await;
                        continue;
                    }
                    return Err(MigrateError::Http {
                        status: None,
                        message: format!("{}: {}", ep.url, failure_text(&err)),
                    });
                }
            }
        }
    }

    fn retry_delay(
        &self,
        status: u16,
        retry_after_secs: Option<u64>,
        attempt: usize,
        body: &str,
    ) -> Result<Option<Duration>, MigrateError> {
        let retryable = matches!(status, 429 | 502 | 503 | 504);
        if !retryable {
            return Ok(None);
        }
        if attempt >= self.retry.max_retries {
            return Err(map_http_error(status, body, retry_after_secs));
        }
        let exp = self.exponential_backoff(attempt);
        let delay = match retry_after_secs {
            Some(secs) => {
                let header_ms = secs.saturating_mul(1000).min(self.retry.max_backoff_ms);
                Duration::from_millis(header_ms).max(exp)
            }
            None => exp,
        };
        Ok(Some(delay))
    }

    fn exponential_backoff(&self, attempt: usize) -> Duration {
        let shift = attempt.min(10) as u32;
        let factor = 1u64.checked_shl(shift).unwrap_or(u64::MAX);
        let ms = self
            .retry
            .base_backoff_ms
            .saturating_mul(factor)
            .min(self.retry.max_backoff_ms);
        Duration::from_millis(ms)
    }
}

fn build_tls_config() -> Result<rustls::ClientConfig, MigrateError> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut roots = rustls::RootCertStore::empty();
    for cert in rustls_native_certs::load_native_certs().certs {
        let _ = roots.add(cert);
    }
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut cfg = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| MigrateError::Http {
            status: None,
            message: format!("TLS configuration failed: {e}"),
        })?
        .with_root_certificates(roots)
        .with_no_client_auth();
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(cfg)
}

fn encode_segment(segment: &str) -> String {
    url::form_urlencoded::byte_serialize(segment.as_bytes()).collect()
}

fn extract_retry_after(resp: &reqwest::Response) -> Option<u64> {
    let raw = resp.headers().get("retry-after")?.to_str().ok()?;
    parse_retry_after_value(raw)
}

#[must_use]
pub fn parse_retry_after_value(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(secs) = trimmed.parse::<u64>() {
        return Some(secs);
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc2822(trimmed) {
        let now = chrono::Utc::now();
        let diff = dt.with_timezone(&chrono::Utc).signed_duration_since(now);
        return Some(u64::try_from(diff.num_seconds().max(0)).unwrap_or(0));
    }
    None
}

fn extract_error_message(body: &str) -> String {
    let trimmed = body.trim();
    if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
        for ptr in ["/error/message", "/message", "/error", "/detail"] {
            if let Some(s) = val
                .pointer(ptr)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return s.to_owned();
            }
        }
    }
    trimmed.to_owned()
}

fn map_http_error(status: u16, body: &str, retry_after_secs: Option<u64>) -> MigrateError {
    let message = extract_error_message(body);
    match status {
        401 | 403 => MigrateError::Unauthorized { status, message },
        402 => MigrateError::SubscriptionRequired { message },
        413 => MigrateError::PayloadTooLarge { message },
        429 => MigrateError::RateLimited {
            message,
            retry_after_secs,
        },
        _ => MigrateError::Http {
            status: Some(status),
            message,
        },
    }
}

fn extract_server_quotas(body: &Value) -> ServerQuotas {
    let read_usize = |ptrs: &[&str]| -> Option<usize> {
        for ptr in ptrs {
            if let Some(v) = body
                .pointer(ptr)
                .and_then(Value::as_u64)
                .and_then(|n| usize::try_from(n).ok())
            {
                return Some(v);
            }
        }
        None
    };
    ServerQuotas {
        max_graphs: read_usize(&["/quota/max_graphs", "/max_graphs", "/graph_limit"]),
        max_memories: read_usize(&[
            "/quota/max_memories",
            "/max_memories",
            "/memory_limit",
            "/quota/memory_limit",
        ]),
    }
}

fn failure_text(err: &reqwest::Error) -> String {
    if err.is_timeout() {
        return "request timed out".to_owned();
    }
    let mut msg = err.to_string();
    let mut src = std::error::Error::source(err);
    while let Some(s) = src {
        msg = s.to_string();
        src = s.source();
    }
    msg
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_retry_after_seconds_and_maps_typed_http_errors() {
        assert_eq!(parse_retry_after_value("0"), Some(0));
        assert_eq!(parse_retry_after_value("12"), Some(12));
        assert_eq!(parse_retry_after_value("   "), None);
        assert_eq!(parse_retry_after_value("bogus"), None);

        let e402 = map_http_error(
            402,
            r#"{"error":{"code":"subscription_required","message":"Upgrade to Pro"}}"#,
            None,
        );
        assert_eq!(
            e402,
            MigrateError::SubscriptionRequired {
                message: "Upgrade to Pro".to_owned()
            }
        );

        let e413 = map_http_error(413, r#"{"error":"batch exceeds 1MB"}"#, None);
        assert_eq!(
            e413,
            MigrateError::PayloadTooLarge {
                message: "batch exceeds 1MB".to_owned()
            }
        );

        let e429 = map_http_error(429, r#"{"message":"slow down"}"#, Some(5));
        assert_eq!(
            e429,
            MigrateError::RateLimited {
                message: "slow down".to_owned(),
                retry_after_secs: Some(5)
            }
        );
    }
}
