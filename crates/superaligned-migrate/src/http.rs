use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use url::Url;

use crate::error::MigrateError;

pub const DEFAULT_PAGE_LIMIT: usize = 1000;
pub const DEFAULT_TIMEOUT_SECS: u64 = 60;
pub const SCRUB_PII_HEADER: &str = "x-superaligned-scrub-pii";
const MAX_ERROR_EXCERPT_CHARS: usize = 1024;
const CANCEL_POLL_SLICE_MS: u64 = 50;
const RETRIES_BEFORE_SPLIT: usize = 1;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndpointConfig {
    pub url: String,
    #[serde(default, skip_serializing)]
    pub token: Option<String>,
}

impl fmt::Debug for EndpointConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EndpointConfig")
            .field("url", &self.url)
            .field("token", &self.token.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

pub fn validate_endpoint_url(raw: &str) -> Result<String, MigrateError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(MigrateError::InvalidArgument {
            message: "endpoint URL must not be empty".to_owned(),
        });
    }
    let parsed = Url::parse(trimmed).map_err(|e| MigrateError::InvalidArgument {
        message: format!("invalid endpoint URL {trimmed:?}: {e}"),
    })?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(MigrateError::InvalidArgument {
            message: format!(
                "endpoint URL must use http or https scheme, got {:?}",
                parsed.scheme()
            ),
        });
    }
    if parsed.host_str().is_none_or(str::is_empty) {
        return Err(MigrateError::InvalidArgument {
            message: format!("endpoint URL must include a host: {trimmed:?}"),
        });
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(MigrateError::InvalidArgument {
            message: "endpoint URL must not contain embedded credentials".to_owned(),
        });
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(MigrateError::InvalidArgument {
            message: "endpoint URL must not contain query parameters or fragments".to_owned(),
        });
    }
    Ok(parsed.as_str().trim_end_matches('/').to_owned())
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

    pub fn validate(&self) -> Result<String, MigrateError> {
        validate_endpoint_url(&self.url)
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
            .redirect(reqwest::redirect::Policy::none())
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
        self.list_graphs_with_cancel(ep, None).await
    }

    pub async fn list_graphs_with_cancel(
        &self,
        ep: &EndpointConfig,
        cancel: Option<&AtomicBool>,
    ) -> Result<(Vec<Value>, ServerQuotas), MigrateError> {
        let base = ep.validate()?;
        let url = format!("{base}/v1/graphs");
        let body = self.get_json(ep, &url, cancel).await?;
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
        self.create_graph_with_cancel(ep, name, ontology, None)
            .await
    }

    pub async fn create_graph_with_cancel(
        &self,
        ep: &EndpointConfig,
        name: &str,
        ontology: Option<&str>,
        cancel: Option<&AtomicBool>,
    ) -> Result<CreateGraphOutcome, MigrateError> {
        let base = ep.validate()?;
        let _ = encode_segment(name)?;
        let url = format!("{base}/v1/graphs");
        let payload = match ontology {
            Some(ont) => json!({ "name": name, "ontology": ont }),
            None => json!({ "name": name }),
        };
        let mut attempt = 0usize;
        loop {
            if is_cancelled(cancel) {
                return Err(MigrateError::Cancelled {
                    run_id: String::new(),
                    checkpoint_path: None,
                });
            }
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
                        if sleep_with_cancel(wait, cancel).await {
                            return Err(MigrateError::Cancelled {
                                run_id: String::new(),
                                checkpoint_path: None,
                            });
                        }
                        continue;
                    }
                    return Err(map_http_error(status, &text, retry_after));
                }
                Err(err) => {
                    if attempt < self.retry.max_retries {
                        let wait = self.exponential_backoff(attempt);
                        attempt += 1;
                        if sleep_with_cancel(wait, cancel).await {
                            return Err(MigrateError::Cancelled {
                                run_id: String::new(),
                                checkpoint_path: None,
                            });
                        }
                        continue;
                    }
                    return Err(MigrateError::Http {
                        status: None,
                        message: format!("{base}: {}", failure_text(&err)),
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
        let base = ep.validate()?;
        let seg = encode_segment(graph)?;
        let url = format!("{base}/v1/graphs/{seg}/ontology");
        self.get_json(ep, &url, None).await
    }

    pub async fn import_ontology(
        &self,
        ep: &EndpointConfig,
        graph: &str,
        doc: &Value,
    ) -> Result<Value, MigrateError> {
        self.import_ontology_with_cancel(ep, graph, doc, None).await
    }

    pub async fn import_ontology_with_cancel(
        &self,
        ep: &EndpointConfig,
        graph: &str,
        doc: &Value,
        cancel: Option<&AtomicBool>,
    ) -> Result<Value, MigrateError> {
        let base = ep.validate()?;
        let seg = encode_segment(graph)?;
        let url = format!("{base}/v1/graphs/{seg}/ontology/import");
        self.post_json(ep, &url, doc, self.retry.max_retries, false, cancel)
            .await
    }

    pub async fn graph_stats(
        &self,
        ep: &EndpointConfig,
        graph: &str,
    ) -> Result<Value, MigrateError> {
        self.graph_stats_with_cancel(ep, graph, None).await
    }

    pub async fn graph_stats_with_cancel(
        &self,
        ep: &EndpointConfig,
        graph: &str,
        cancel: Option<&AtomicBool>,
    ) -> Result<Value, MigrateError> {
        let base = ep.validate()?;
        let seg = encode_segment(graph)?;
        let url = format!("{base}/v1/graphs/{seg}/stats");
        self.get_json(ep, &url, cancel).await
    }

    pub async fn list_all_nodes(
        &self,
        ep: &EndpointConfig,
        graph: &str,
    ) -> Result<Vec<Value>, MigrateError> {
        self.fetch_paged_collection(ep, graph, "nodes", None).await
    }

    pub async fn list_all_edges(
        &self,
        ep: &EndpointConfig,
        graph: &str,
    ) -> Result<Vec<Value>, MigrateError> {
        self.fetch_paged_collection(ep, graph, "edges", None).await
    }

    pub async fn apply_batch(
        &self,
        ep: &EndpointConfig,
        graph: &str,
        body: &Value,
        scrub_pii: bool,
    ) -> Result<Value, MigrateError> {
        self.apply_batch_with_cancel(ep, graph, body, scrub_pii, None)
            .await
    }

    pub async fn apply_batch_with_cancel(
        &self,
        ep: &EndpointConfig,
        graph: &str,
        body: &Value,
        scrub_pii: bool,
        cancel: Option<&AtomicBool>,
    ) -> Result<Value, MigrateError> {
        let base = ep.validate()?;
        let seg = encode_segment(graph)?;
        let url = format!("{base}/v1/graphs/{seg}/apply");
        let can_split = body
            .get("operations")
            .and_then(Value::as_array)
            .is_some_and(|ops| ops.len() > 1);
        let slow_retries = if can_split {
            RETRIES_BEFORE_SPLIT.min(self.retry.max_retries)
        } else {
            self.retry.max_retries
        };
        self.post_json(ep, &url, body, slow_retries, scrub_pii, cancel)
            .await
    }

    async fn fetch_paged_collection(
        &self,
        ep: &EndpointConfig,
        graph: &str,
        collection: &str,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<Value>, MigrateError> {
        let base = ep.validate()?;
        let encoded_graph = encode_segment(graph)?;
        let mut items: Vec<Value> = Vec::new();
        let mut offset = 0usize;

        loop {
            let url = format!(
                "{base}/v1/graphs/{encoded_graph}/{collection}?limit={DEFAULT_PAGE_LIMIT}&offset={offset}"
            );
            let parsed = self.get_json(ep, &url, cancel).await?;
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

    async fn get_json(
        &self,
        ep: &EndpointConfig,
        url: &str,
        cancel: Option<&AtomicBool>,
    ) -> Result<Value, MigrateError> {
        let mut attempt = 0usize;
        loop {
            if is_cancelled(cancel) {
                return Err(MigrateError::Cancelled {
                    run_id: String::new(),
                    checkpoint_path: None,
                });
            }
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
                        if sleep_with_cancel(wait, cancel).await {
                            return Err(MigrateError::Cancelled {
                                run_id: String::new(),
                                checkpoint_path: None,
                            });
                        }
                        continue;
                    }
                    return Err(map_http_error(status, &text, retry_after));
                }
                Err(err) => {
                    if attempt < self.retry.max_retries {
                        let wait = self.exponential_backoff(attempt);
                        attempt += 1;
                        if sleep_with_cancel(wait, cancel).await {
                            return Err(MigrateError::Cancelled {
                                run_id: String::new(),
                                checkpoint_path: None,
                            });
                        }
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
        slow_retries: usize,
        scrub_pii: bool,
        cancel: Option<&AtomicBool>,
    ) -> Result<Value, MigrateError> {
        let serialized = body.to_string();
        let mut attempt = 0usize;
        let mut slow = 0usize;
        loop {
            if is_cancelled(cancel) {
                return Err(MigrateError::Cancelled {
                    run_id: String::new(),
                    checkpoint_path: None,
                });
            }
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
                    if matches!(status, 502 | 504) {
                        if slow >= slow_retries {
                            return Err(map_http_error(status, &text, retry_after));
                        }
                        slow += 1;
                    }
                    if let Some(wait) = self.retry_delay(status, retry_after, attempt, &text)? {
                        attempt += 1;
                        if sleep_with_cancel(wait, cancel).await {
                            return Err(MigrateError::Cancelled {
                                run_id: String::new(),
                                checkpoint_path: None,
                            });
                        }
                        continue;
                    }
                    return Err(map_http_error(status, &text, retry_after));
                }
                Err(err) => {
                    let timed_out = err.is_timeout() && !err.is_connect();
                    let may_retry = !timed_out || slow < slow_retries;
                    slow += usize::from(timed_out);
                    if may_retry && attempt < self.retry.max_retries {
                        let wait = self.exponential_backoff(attempt);
                        attempt += 1;
                        if sleep_with_cancel(wait, cancel).await {
                            return Err(MigrateError::Cancelled {
                                run_id: String::new(),
                                checkpoint_path: None,
                            });
                        }
                        continue;
                    }
                    let message = format!("{}: {}", ep.url, failure_text(&err));
                    return Err(if timed_out {
                        MigrateError::TimedOut { message }
                    } else {
                        MigrateError::Http {
                            status: None,
                            message,
                        }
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

fn is_cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel.is_some_and(|flag| flag.load(Ordering::Relaxed))
}

async fn sleep_with_cancel(delay: Duration, cancel: Option<&AtomicBool>) -> bool {
    if delay.is_zero() {
        return is_cancelled(cancel);
    }
    let Some(flag) = cancel else {
        tokio::time::sleep(delay).await;
        return false;
    };
    let slice = Duration::from_millis(CANCEL_POLL_SLICE_MS);
    let mut remaining = delay;
    while !remaining.is_zero() {
        if flag.load(Ordering::Relaxed) {
            return true;
        }
        let step = remaining.min(slice);
        tokio::time::sleep(step).await;
        remaining = remaining.saturating_sub(step);
    }
    flag.load(Ordering::Relaxed)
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

pub fn encode_segment(segment: &str) -> Result<String, MigrateError> {
    if segment.is_empty() || segment == "." || segment == ".." {
        return Err(MigrateError::InvalidArgument {
            message: format!("invalid graph path segment: {segment:?}"),
        });
    }
    const HEX: [u8; 16] = *b"0123456789ABCDEF";
    let mut out = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push('%');
            out.push(char::from(HEX[usize::from(byte >> 4)]));
            out.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
    }
    Ok(out)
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

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut iter = text.chars();
    let collected: String = iter.by_ref().take(max_chars).collect();
    if iter.next().is_some() {
        format!("{collected}...")
    } else {
        collected
    }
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
                return truncate_chars(s, MAX_ERROR_EXCERPT_CHARS);
            }
        }
    }
    truncate_chars(trimmed, MAX_ERROR_EXCERPT_CHARS)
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
    use std::sync::atomic::AtomicUsize;

    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;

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

        let long_body = "x".repeat(2048);
        let excerpt = extract_error_message(&long_body);
        assert!(excerpt.len() <= MAX_ERROR_EXCERPT_CHARS + 3);
        assert!(excerpt.ends_with("..."));
    }

    #[test]
    fn validates_endpoint_urls_and_redacts_tokens_in_debug_and_serde() {
        assert_eq!(
            validate_endpoint_url("https://app.superaligned.to/").ok(),
            Some("https://app.superaligned.to".to_owned())
        );
        assert_eq!(
            validate_endpoint_url("http://127.0.0.1:8787").ok(),
            Some("http://127.0.0.1:8787".to_owned())
        );

        for bad in [
            "",
            "file:///etc/passwd",
            "ftp://example.com",
            "https://user:pass@example.com",
            "https://user@example.com",
            "https://example.com?foo=bar",
            "https://example.com#frag",
            "http://",
        ] {
            assert!(
                validate_endpoint_url(bad).is_err(),
                "expected invalid URL: {bad:?}"
            );
        }

        let ep = EndpointConfig::new(
            "https://app.superaligned.to",
            Some("sa_pat_secret".to_owned()),
        );
        let dbg = format!("{ep:?}");
        assert!(!dbg.contains("sa_pat_secret"), "{dbg}");
        assert!(dbg.contains("<redacted>"), "{dbg}");

        let serialized = serde_json::to_string(&ep).unwrap_or_else(|e| panic!("{e}"));
        assert!(!serialized.contains("sa_pat_secret"), "{serialized}");
        assert!(!serialized.contains("token"), "{serialized}");

        assert!(encode_segment("").is_err());
        assert!(encode_segment(".").is_err());
        assert!(encode_segment("..").is_err());
        assert_eq!(encode_segment("a b/c").ok().as_deref(), Some("a%20b%2Fc"));
    }

    #[tokio::test]
    async fn client_refuses_http_redirects_instead_of_following() {
        let target_hits = Arc::new(AtomicUsize::new(0));
        let target_hits_srv = Arc::clone(&target_hits);

        let target_listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let target_port = target_listener
            .local_addr()
            .unwrap_or_else(|e| panic!("{e}"))
            .port();
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = target_listener.accept().await {
                target_hits_srv.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 512];
                let _ = sock.read(&mut buf).await;
                let resp = "HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}";
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let redirect_listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let redirect_port = redirect_listener
            .local_addr()
            .unwrap_or_else(|e| panic!("{e}"))
            .port();
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = redirect_listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = sock.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 307 Temporary Redirect\r\nLocation: http://127.0.0.1:{target_port}/steal\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let client = MigrateHttpClient::new(RetryPolicy {
            max_retries: 0,
            base_backoff_ms: 5,
            max_backoff_ms: 10,
            timeout_secs: 5,
        })
        .unwrap_or_else(|e| panic!("{e}"));
        let ep = EndpointConfig::new(
            format!("http://127.0.0.1:{redirect_port}"),
            Some("sa_pat_secret".to_owned()),
        );
        let err = client
            .apply_batch(&ep, "default", &json!({"operations": []}), false)
            .await
            .err()
            .unwrap_or_else(|| panic!("expected redirect to fail"));
        assert!(matches!(
            err,
            MigrateError::Http {
                status: Some(307),
                ..
            }
        ));
        assert_eq!(target_hits.load(Ordering::SeqCst), 0);
    }
}
