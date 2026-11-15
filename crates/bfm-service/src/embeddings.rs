//! Embeddings: the client port, the space identity, and the OpenAI-compatible
//! HTTP driver.
//!
//!
//! Nothing downstream names a vendor: recall and deduplication take an
//! [`Embeddings`], so pointing at OpenAI, a LiteLLM proxy,
//! a Text Embeddings Inference container or an Ollama server is a config
//! change and touches no other module.
//!
//! The space identity is the load-bearing part. Cosine between vectors from
//! two models is a number, and it means nothing; the failure is silent. An
//! identity carried alongside every stored vector is what makes mixing
//! refusable rather than invisible.

use std::sync::{Arc, Mutex};

use bfm_core::js_json::JsonValue;
use bfm_core::js_text::js_trim;

use crate::llm::{LlmError, TransportFuture};

/// Which vector space a number array belongs to. The id is `model@dimensions`,
/// plus a revision when one is pinned; dimensions are part of it because a
/// provider can serve one model at several widths, and two widths of the same
/// model are two spaces.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EmbeddingSpace {
    pub id: String,
    pub model: String,
    pub dimensions: u32,
    pub revision: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EmbeddingSpaceError {
    pub message: String,
}

impl std::fmt::Display for EmbeddingSpaceError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for EmbeddingSpaceError {}

/// `spaceId`. `dimensions` arrives as a JS number so the refusal message can
/// render exactly what the caller passed.
pub fn space_id(
    model: &str,
    dimensions: f64,
    revision: Option<&str>,
) -> Result<String, EmbeddingSpaceError> {
    let name = js_trim(model);
    if name.is_empty() {
        return Err(EmbeddingSpaceError {
            message: "an embedding space needs a model name".to_owned(),
        });
    }
    if !dimensions.is_finite() || dimensions.fract() != 0.0 || dimensions <= 0.0 {
        return Err(EmbeddingSpaceError {
            message: format!(
                "an embedding space needs a positive integer dimensionality, got {}",
                JsonValue::Number(dimensions).to_json_string()
            ),
        });
    }
    let rev = revision.map(js_trim).unwrap_or("");
    Ok(if rev.is_empty() {
        format!("{name}@{}", dimensions as u32)
    } else {
        format!("{name}@{}", dimensions as u32).to_string() + &format!("+{rev}")
    })
}

/// `makeSpace`.
pub fn make_space(
    model: &str,
    dimensions: f64,
    revision: Option<&str>,
) -> Result<EmbeddingSpace, EmbeddingSpaceError> {
    let id = space_id(model, dimensions, revision)?;
    let rev = revision.map(js_trim).unwrap_or("");
    Ok(EmbeddingSpace {
        id,
        model: js_trim(model).to_owned(),
        dimensions: dimensions as u32,
        revision: if rev.is_empty() {
            None
        } else {
            Some(rev.to_owned())
        },
    })
}

#[must_use]
pub fn same_space(a: &EmbeddingSpace, b: &EmbeddingSpace) -> bool {
    a.id == b.id
}

/// Named so the caller cannot mistake it for a warning. Every read and write
/// path that touches a stored vector goes through this.
pub fn assert_same_space(
    stored: &EmbeddingSpace,
    incoming: &EmbeddingSpace,
    what: &str,
) -> Result<(), EmbeddingSpaceError> {
    if same_space(stored, incoming) {
        return Ok(());
    }
    Err(EmbeddingSpaceError {
        message: format!(
            "{what} refused: stored vectors are {} and this is {}. Vectors from different embedding spaces cannot be compared. Re-embed the corpus or point the config back at the previous model and dimensionality.",
            stored.id, incoming.id
        ),
    })
}

/// `describeSpace`.
#[must_use]
pub fn describe_space(space: &EmbeddingSpace) -> String {
    match &space.revision {
        None => format!("{} at {} dimensions", space.model, space.dimensions),
        Some(revision) => format!(
            "{} at {} dimensions, revision {revision}",
            space.model, space.dimensions
        ),
    }
}

/// Why an embedding call failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EmbeddingFailure {
    Unreachable,
    Rejected,
    Malformed,
    DimensionMismatch,
    Cancelled,
}

impl EmbeddingFailure {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unreachable => "unreachable",
            Self::Rejected => "rejected",
            Self::Malformed => "malformed",
            Self::DimensionMismatch => "dimension_mismatch",
            Self::Cancelled => "cancelled",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EmbeddingError {
    pub kind: EmbeddingFailure,
    pub message: String,
    pub detail: String,
    /// The HTTP status of a refused call, when there was one.
    pub status: Option<u16>,
    /// How long the provider asked callers to wait, from `Retry-After`.
    pub retry_after_ms: Option<u64>,
}

impl EmbeddingError {
    #[must_use]
    pub fn new(kind: EmbeddingFailure, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            detail: String::new(),
            status: None,
            retry_after_ms: None,
        }
    }

    #[must_use]
    pub fn rejected(message: impl Into<String>) -> Self {
        Self::new(EmbeddingFailure::Rejected, message)
    }

    #[must_use]
    pub fn malformed(message: impl Into<String>) -> Self {
        Self::new(EmbeddingFailure::Malformed, message)
    }

    #[must_use]
    pub fn dimension_mismatch(message: impl Into<String>) -> Self {
        Self::new(EmbeddingFailure::DimensionMismatch, message)
    }

    #[must_use]
    pub fn unreachable(message: impl Into<String>, detail: impl Into<String>) -> Self {
        let mut error = Self::new(EmbeddingFailure::Unreachable, message);
        error.detail = detail.into();
        error
    }

    #[must_use]
    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = detail.into();
        self
    }

    #[must_use]
    pub fn with_status(mut self, status: u16) -> Self {
        self.status = Some(status);
        self
    }

    #[must_use]
    pub fn with_retry_after(mut self, ms: Option<u64>) -> Self {
        self.retry_after_ms = ms;
        self
    }
}

const RETRY_AFTER_CAP_MS: u64 = 30_000;

/// `Retry-After` as whole seconds; a date form is ignored, and a long wait is capped.
#[must_use]
pub fn retry_after_ms(value: &str) -> Option<u64> {
    let secs: u64 = value.trim().parse().ok()?;
    Some((secs.saturating_mul(1000)).min(RETRY_AFTER_CAP_MS))
}

impl std::fmt::Display for EmbeddingError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for EmbeddingError {}

/// The whole embedding surface the rest of memory sees.
pub trait Embeddings: Send + Sync {
    /// The space every vector this returns belongs to. Throws when it is not
    /// known yet (no configured dimensions and no call made).
    fn space(&self) -> Result<EmbeddingSpace, EmbeddingError>;

    /// Throws on failure rather than returning a sentinel. A caller that wants
    /// to degrade catches; one that does not gets the provider's error instead
    /// of an empty array that reads like an empty corpus.
    fn embed<'a>(
        &'a self,
        texts: &'a [String],
        opts: EmbedOpts,
    ) -> TransportFuture<'a, Result<Vec<Vec<f64>>, EmbeddingError>>;
}

#[derive(Clone, Debug, Default)]
pub struct EmbedOpts {
    pub model: Option<String>,
    pub dimensions: Option<u32>,
    pub signal: Option<tokio::sync::watch::Receiver<bool>>,
    /// Optional per-call timeout cap and retry override; absence keeps config.
    pub timeout_ms: Option<u64>,
    pub max_retries: Option<u32>,
}

/// `cosine`: 0 for mismatched or empty vectors, 0 when either side is all
/// zeros.
#[must_use]
pub fn cosine(a: &[f64], b: &[f64]) -> f64 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let mut dot = 0.0;
    let mut na = 0.0;
    let mut nb = 0.0;
    for (x, y) in a.iter().zip(b.iter()) {
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    if na == 0.0 || nb == 0.0 {
        return 0.0;
    }
    dot / (na.sqrt() * nb.sqrt())
}

/// `embeddingsUrl`.
pub fn embeddings_url(base_url: &str) -> Result<String, EmbeddingError> {
    let trimmed = js_trim(base_url).trim_end_matches('/').to_owned();
    if trimmed.is_empty() {
        return Err(EmbeddingError::rejected("the embedding base URL is empty"));
    }
    Ok(format!("{trimmed}/embeddings"))
}

/// `buildHeaders` (the same rule as the inference transport).
#[must_use]
pub fn build_headers(api_key: Option<&str>) -> Vec<(String, String)> {
    let mut headers = vec![("content-type".to_owned(), "application/json".to_owned())];
    let key = api_key.map(js_trim).unwrap_or("");
    if !key.is_empty() {
        headers.push(("authorization".to_owned(), format!("Bearer {key}")));
    }
    headers
}

/// 408, 429 and the 5xx range are worth another attempt; nothing else is.
#[must_use]
pub fn is_retryable(status: u16) -> bool {
    status == 408 || status == 429 || (500..=599).contains(&status)
}

/// `backoffMs`: `min(4000, 250 * 2^attempt)`.
#[must_use]
pub fn backoff_ms(attempt: u32) -> u64 {
    let raw = 250.0 * 2f64.powi(attempt as i32);
    raw.min(4000.0) as u64
}

/// The failure detail a refused call carries, matching the inference
/// transport's rendering.
#[must_use]
pub fn describe_failure(status: u16, body: &str) -> String {
    crate::llm::openai::describe_failure(status, body)
}

/// `readVectors`: rows come back with an `index`, and a server is free to
/// answer out of order; sorting by it keeps a vector attached to the text it
/// was made from.
pub fn read_vectors(payload: &JsonValue, expected: usize) -> Result<Vec<Vec<f64>>, EmbeddingError> {
    let Some(data) = payload.get("data") else {
        return Err(EmbeddingError::malformed(
            "the embedding response carried no data array",
        ));
    };
    let JsonValue::Array(rows) = data else {
        return Err(EmbeddingError::malformed(
            "the embedding response carried no data array",
        ));
    };
    if rows.len() != expected {
        return Err(EmbeddingError::malformed(format!(
            "asked for {expected} embeddings and got {}",
            rows.len()
        )));
    }
    let mut indexed: Vec<(usize, Vec<f64>)> = Vec::with_capacity(rows.len());
    for (position, row) in rows.iter().enumerate() {
        let index = match row.get("index") {
            Some(JsonValue::Number(number))
                if number.is_finite() && number.fract() == 0.0 && *number >= 0.0 =>
            {
                *number as usize
            }
            _ => position,
        };
        let Some(JsonValue::Array(vector)) = row.get("embedding") else {
            return Err(EmbeddingError::malformed(format!(
                "embedding {index} is not a non-empty array"
            )));
        };
        if vector.is_empty() {
            return Err(EmbeddingError::malformed(format!(
                "embedding {index} is not a non-empty array"
            )));
        }
        let mut values = Vec::with_capacity(vector.len());
        for value in vector {
            match value {
                JsonValue::Number(number) if number.is_finite() => values.push(*number),
                _ => {
                    return Err(EmbeddingError::malformed(format!(
                        "embedding {index} holds a non-finite value"
                    )));
                }
            }
        }
        indexed.push((index, values));
    }
    indexed.sort_by_key(|(index, _)| *index);
    Ok(indexed.into_iter().map(|(_, vector)| vector).collect())
}

/// `assertUniformWidth`: one width across the batch, and the configured width
/// when there is one.
pub fn assert_uniform_width(
    vectors: &[Vec<f64>],
    expected: Option<u32>,
) -> Result<u32, EmbeddingError> {
    let Some(first) = vectors.first() else {
        return Ok(expected.unwrap_or(0));
    };
    let width = first.len() as u32;
    for (index, vector) in vectors.iter().enumerate() {
        if vector.len() as u32 != width {
            return Err(EmbeddingError::dimension_mismatch(format!(
                "the provider returned mixed widths: embedding 0 has {width} and {index} has {}",
                vector.len()
            )));
        }
    }
    if let Some(expected) = expected
        && width != expected
    {
        return Err(EmbeddingError::dimension_mismatch(format!(
            "the provider returned {width}-dimensional vectors and the configured space is {expected}. Set embedding_dimensions to what this model actually serves, or point at a model that serves the configured width."
        )));
    }
    Ok(width)
}

pub struct OpenAiEmbeddingConfig {
    pub base_url: String,
    pub api_key: Option<String>,
    pub model: String,
    pub dimensions: Option<u32>,
    pub revision: Option<String>,
    pub batch_size: Option<usize>,
    pub timeout_ms: Option<u64>,
    pub max_retries: Option<u32>,
    /// `None` builds the workspace's HTTP client (the production path); the
    /// recorded fixture drives a stub one.
    pub client: Option<reqwest::Client>,
    pub data_dir: Option<std::path::PathBuf>,
}

/// `createOpenAiEmbeddings`.
pub struct OpenAiEmbeddings {
    url: String,
    headers: Vec<(String, String)>,
    model: String,
    dimensions: Option<u32>,
    revision: Option<String>,
    batch_size: usize,
    timeout_ms: u64,
    max_retries: u32,
    client: reqwest::Client,
    data_dir: Option<std::path::PathBuf>,
    declared: Option<EmbeddingSpace>,
    observed: Mutex<Option<EmbeddingSpace>>,
}

impl OpenAiEmbeddings {
    pub fn new(config: OpenAiEmbeddingConfig) -> Result<Self, EmbeddingError> {
        let url = embeddings_url(&config.base_url)?;
        let declared = match config.dimensions {
            None => None,
            Some(dimensions) => Some(
                make_space(
                    &config.model,
                    f64::from(dimensions),
                    config.revision.as_deref(),
                )
                .map_err(|error| EmbeddingError::rejected(error.message))?,
            ),
        };
        let client = match config.client {
            Some(client) => client,
            None => crate::llm::openai::http_client()
                .map_err(|error| EmbeddingError::rejected(error.message))?,
        };
        Ok(Self {
            url,
            headers: build_headers(config.api_key.as_deref()),
            model: config.model,
            dimensions: config.dimensions,
            revision: config.revision,
            batch_size: config.batch_size.unwrap_or(64),
            timeout_ms: config.timeout_ms.unwrap_or(30_000),
            max_retries: config.max_retries.unwrap_or(2),
            client,
            data_dir: config.data_dir,
            observed: Mutex::new(declared.clone()),
            declared,
        })
    }

    fn request_body(&self, model: &str, dimensions: Option<u32>, batch: &[String]) -> JsonValue {
        let mut entries = vec![
            ("model".to_owned(), JsonValue::String(model.to_owned())),
            (
                "input".to_owned(),
                JsonValue::Array(
                    batch
                        .iter()
                        .map(|text| JsonValue::String(text.clone()))
                        .collect(),
                ),
            ),
        ];
        if let Some(dimensions) = dimensions {
            entries.push((
                "dimensions".to_owned(),
                JsonValue::Number(f64::from(dimensions)),
            ));
        }
        JsonValue::Object(entries)
    }

    /// One attempt: POST, read the payload, run `readVectors`.
    async fn call_once(
        &self,
        batch: &[String],
        opts: &EmbedOpts,
    ) -> Result<Vec<Vec<f64>>, EmbeddingError> {
        let model = opts.model.clone().unwrap_or_else(|| self.model.clone());
        let dimensions = opts.dimensions.or(self.dimensions);
        let body = self.request_body(&model, dimensions, batch);
        let body_text = body.to_json_string();
        let timeout_ms = opts
            .timeout_ms
            .map_or(self.timeout_ms, |ms| ms.min(self.timeout_ms));
        let dir = self.data_dir.as_deref();
        let call = crate::costs::meter::begin_opt(
            dir,
            &self.url,
            crate::costs::AttemptKind::Embedding,
            &body_text,
        )
        .await;
        let mut builder = self
            .client
            .post(&self.url)
            .timeout(std::time::Duration::from_millis(timeout_ms))
            .body(body_text);
        for (name, value) in &self.headers {
            builder = builder.header(name, value);
        }
        let response = match &opts.signal {
            Some(signal) => {
                let mut signal = signal.clone();
                tokio::select! {
                    result = builder.send() => result,
                    _ = signal.changed() => {
                        crate::costs::meter::fail_opt(dir, call).await;
                        return Err(EmbeddingError::new(
                            EmbeddingFailure::Cancelled,
                            format!("{}: the caller cancelled the request", self.url),
                        ));
                    }
                }
            }
            None => builder.send().await,
        };
        let response = match response {
            Ok(response) => response,
            Err(error) => {
                crate::costs::meter::fail_opt(dir, call).await;
                if opts.signal.as_ref().is_some_and(|signal| *signal.borrow()) {
                    return Err(EmbeddingError::new(
                        EmbeddingFailure::Cancelled,
                        format!("{}: the caller cancelled the request", self.url),
                    ));
                }
                let why = if error.is_timeout() {
                    format!("timed out after {timeout_ms}ms")
                } else {
                    error.to_string()
                };
                return Err(EmbeddingError::unreachable(
                    format!("{} is unreachable ({why})", self.url),
                    error.to_string(),
                ));
            }
        };
        let status = response.status().as_u16();
        let request_id = response
            .headers()
            .get("x-request-id")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let retry_after = response
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(retry_after_ms);
        let text = response.text().await.unwrap_or_default();
        crate::costs::meter::finish_opt(dir, call, status, request_id.as_deref(), &text).await;
        if !(200..300).contains(&status) {
            let detail = describe_failure(status, &text);
            let detail = detail
                .strip_prefix(&format!("HTTP {status}: "))
                .unwrap_or("")
                .to_owned();
            return Err(EmbeddingError::rejected(format!(
                "{} refused the call: HTTP {status}{}",
                self.url,
                if detail.is_empty() {
                    String::new()
                } else {
                    format!(": {detail}")
                }
            ))
            .with_detail(detail)
            .with_status(status)
            .with_retry_after(retry_after));
        }
        let payload = JsonValue::from_json_str(&text).map_err(|error| {
            EmbeddingError::malformed(format!("{} returned unparseable JSON", self.url))
                .with_detail(error.to_string())
        })?;
        read_vectors(&payload, batch.len())
    }

    async fn call_with_retries(
        &self,
        batch: &[String],
        opts: &EmbedOpts,
    ) -> Result<Vec<Vec<f64>>, EmbeddingError> {
        let mut attempt = 0u32;
        loop {
            match self.call_once(batch, opts).await {
                Ok(vectors) => return Ok(vectors),
                Err(error) => {
                    let worth_retrying = error.kind == EmbeddingFailure::Unreachable
                        || (error.kind == EmbeddingFailure::Rejected
                            && error.status.is_some_and(is_retryable));
                    if !worth_retrying || attempt >= opts.max_retries.unwrap_or(self.max_retries) {
                        return Err(error);
                    }
                    let ms = backoff_ms(attempt).max(error.retry_after_ms.unwrap_or(0));
                    tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
                    attempt += 1;
                }
            }
        }
    }
}

impl Embeddings for OpenAiEmbeddings {
    fn space(&self) -> Result<EmbeddingSpace, EmbeddingError> {
        let observed = self
            .observed
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        observed.ok_or_else(|| {
            EmbeddingError::dimension_mismatch(format!(
                "the embedding space for {} is not known yet. Set embedding_dimensions, or embed once so the width can be observed.",
                self.model
            ))
        })
    }

    fn embed<'a>(
        &'a self,
        texts: &'a [String],
        opts: EmbedOpts,
    ) -> TransportFuture<'a, Result<Vec<Vec<f64>>, EmbeddingError>> {
        Box::pin(async move {
            if texts.is_empty() {
                return Ok(Vec::new());
            }
            for text in texts {
                if js_trim(text).is_empty() {
                    return Err(EmbeddingError::rejected(
                        "refusing to embed an empty string",
                    ));
                }
            }
            let mut out: Vec<Vec<f64>> = Vec::with_capacity(texts.len());
            for batch in texts.chunks(self.batch_size) {
                let vectors = self.call_with_retries(batch, &opts).await?;
                let width = assert_uniform_width(
                    &vectors,
                    opts.dimensions
                        .or(self.declared.as_ref().map(|space| space.dimensions)),
                )?;
                let mut observed = self
                    .observed
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                match observed.as_ref() {
                    None => {
                        *observed = Some(
                            make_space(&self.model, f64::from(width), self.revision.as_deref())
                                .map_err(|error| EmbeddingError::rejected(error.message))?,
                        );
                    }
                    Some(space) if space.dimensions != width => {
                        return Err(EmbeddingError::dimension_mismatch(format!(
                            "the provider returned {width}-dimensional vectors after previously returning {}",
                            space.dimensions
                        )));
                    }
                    Some(_) => {}
                }
                drop(observed);
                out.extend(vectors);
            }
            Ok(out)
        })
    }
}

/// The config view the selector needs.
pub struct EmbeddingConfig {
    pub driver: String,
    pub base_url: String,
    pub api_key: Option<String>,
    pub model: String,
    pub dimensions: Option<u32>,
    pub timeout_ms: u64,
    pub max_retries: u32,
    pub client: Option<reqwest::Client>,
    pub data_dir: Option<std::path::PathBuf>,
}

const QUERY_CACHE_CAPACITY: usize = 256;

type QueryKey = (Option<String>, Option<u32>, String);

#[derive(Default)]
struct QueryCache {
    order: std::collections::VecDeque<QueryKey>,
    held: std::collections::HashMap<QueryKey, Vec<f64>>,
}

impl QueryCache {
    fn get(&mut self, key: &QueryKey) -> Option<Vec<f64>> {
        let hit = self.held.get(key)?.clone();
        self.order.retain(|k| k != key);
        self.order.push_back(key.clone());
        Some(hit)
    }

    fn put(&mut self, key: QueryKey, vector: Vec<f64>) {
        if self.held.insert(key.clone(), vector).is_none()
            && self.held.len() > QUERY_CACHE_CAPACITY
            && let Some(oldest) = self.order.pop_front()
        {
            self.held.remove(&oldest);
        }
        self.order.retain(|k| k != &key);
        self.order.push_back(key);
    }
}

/// Remembers the vector of recent single-text calls, so a prompt asked twice
/// costs one provider round trip. Batches and failures pass through.
pub struct CachedEmbeddings {
    inner: Arc<dyn Embeddings>,
    cache: std::sync::Mutex<QueryCache>,
}

impl CachedEmbeddings {
    #[must_use]
    pub fn new(inner: Arc<dyn Embeddings>) -> Self {
        Self {
            inner,
            cache: std::sync::Mutex::new(QueryCache::default()),
        }
    }
}

async fn timed_embed(
    inner: &dyn Embeddings,
    texts: &[String],
    opts: EmbedOpts,
) -> Result<Vec<Vec<f64>>, EmbeddingError> {
    let started = std::time::Instant::now();
    let out = inner.embed(texts, opts).await;
    bfm_core::metrics::observe(
        "bfm_embedding_duration_seconds",
        &[],
        started.elapsed().as_secs_f64(),
    );
    if out.is_err() {
        bfm_core::metrics::add("bfm_embedding_errors_total", &[], 1.0);
    }
    out
}

impl Embeddings for CachedEmbeddings {
    fn space(&self) -> Result<EmbeddingSpace, EmbeddingError> {
        self.inner.space()
    }

    fn embed<'a>(
        &'a self,
        texts: &'a [String],
        opts: EmbedOpts,
    ) -> TransportFuture<'a, Result<Vec<Vec<f64>>, EmbeddingError>> {
        Box::pin(async move {
            let [text] = texts else {
                return timed_embed(self.inner.as_ref(), texts, opts).await;
            };
            let key = (opts.model.clone(), opts.dimensions, text.clone());
            if let Some(hit) = self
                .cache
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(&key)
            {
                bfm_core::metrics::add("bfm_embedding_cache_hits_total", &[], 1.0);
                return Ok(vec![hit]);
            }
            bfm_core::metrics::add("bfm_embedding_cache_misses_total", &[], 1.0);
            let out = timed_embed(self.inner.as_ref(), texts, opts).await?;
            if let [vector] = out.as_slice() {
                self.cache
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .put(key, vector.clone());
            }
            Ok(out)
        })
    }
}

/// `createEmbeddings`: `None` for the disabled driver (lexical recall alone).
pub fn create_embeddings(
    config: EmbeddingConfig,
) -> Result<Option<Arc<dyn Embeddings>>, EmbeddingError> {
    match config.driver.as_str() {
        "none" => Ok(None),
        "openai-compatible" => {
            let client = match config.client {
                Some(client) => client,
                None => crate::llm::openai::http_client()
                    .map_err(|error: LlmError| EmbeddingError::rejected(error.message))?,
            };
            let inner: Arc<dyn Embeddings> =
                Arc::new(OpenAiEmbeddings::new(OpenAiEmbeddingConfig {
                    base_url: config.base_url,
                    api_key: config.api_key,
                    model: config.model,
                    dimensions: config.dimensions,
                    revision: None,
                    batch_size: None,
                    timeout_ms: Some(config.timeout_ms),
                    max_retries: Some(config.max_retries),
                    client: Some(client),
                    data_dir: config.data_dir,
                })?);
            Ok(Some(Arc::new(CachedEmbeddings::new(inner))))
        }
        other => Err(EmbeddingError::rejected(format!(
            "unknown embedding driver: {other}"
        ))),
    }
}

/// `describeEmbeddings`.
#[must_use]
pub fn describe_embeddings(config: &EmbeddingConfig) -> String {
    if config.driver == "none" {
        return "disabled (lexical recall alone)".to_owned();
    }
    let width = match config.dimensions {
        None => "provider default".to_owned(),
        Some(dimensions) => format!("{dimensions}d"),
    };
    format!(
        "{} ({width}) via {} at {}",
        config.model, config.driver, config.base_url
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn space(model: &str, dimensions: f64) -> EmbeddingSpace {
        make_space(model, dimensions, None).unwrap_or_else(|error| panic!("{error}"))
    }

    #[test]
    fn space_ids_carry_the_width_and_the_revision() {
        assert_eq!(
            space_id("text-embedding-3-small", 1536.0, None).ok(),
            Some("text-embedding-3-small@1536".to_owned())
        );
        assert_eq!(
            space_id(" text-embedding-3-small ", 1536.0, Some("  ")).ok(),
            Some("text-embedding-3-small@1536".to_owned())
        );
        assert_eq!(
            space_id("m", 8.0, Some("r1")).ok(),
            Some("m@8+r1".to_owned())
        );
        assert_eq!(
            space_id("", 8.0, None).err().map(|error| error.message),
            Some("an embedding space needs a model name".to_owned())
        );
        assert_eq!(
            space_id("m", 0.0, None).err().map(|error| error.message),
            Some("an embedding space needs a positive integer dimensionality, got 0".to_owned())
        );
        assert_eq!(
            space_id("m", 1.5, None).err().map(|error| error.message),
            Some("an embedding space needs a positive integer dimensionality, got 1.5".to_owned())
        );
    }

    #[test]
    fn space_descriptions_and_mismatch_refusals_match() {
        assert_eq!(describe_space(&space("m", 8.0)), "m at 8 dimensions");
        let revised = make_space("m", 8.0, Some("r1")).unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(describe_space(&revised), "m at 8 dimensions, revision r1");
        let error = assert_same_space(&space("a", 8.0), &space("b", 8.0), "dedup")
            .err()
            .unwrap_or_else(|| panic!("refused"));
        assert!(
            error
                .message
                .starts_with("dedup refused: stored vectors are a@8 and this is b@8.")
        );
        assert!(same_space(&space("a", 8.0), &space("a", 8.0)));
    }

    #[test]
    fn vectors_sort_by_index_and_refuse_bad_rows() {
        let payload = JsonValue::from_json_str(
            r#"{"data":[{"index":1,"embedding":[0,1]},{"index":0,"embedding":[1,0]}]}"#,
        )
        .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            read_vectors(&payload, 2).ok(),
            Some(vec![vec![1.0, 0.0], vec![0.0, 1.0]])
        );
        let wrong = JsonValue::from_json_str(r#"{"data":[{"embedding":[1]}]}"#)
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            read_vectors(&wrong, 3).err().map(|error| error.message),
            Some("asked for 3 embeddings and got 1".to_owned())
        );
        let empty = JsonValue::from_json_str(r#"{"data":[{"embedding":[]}]}"#)
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            read_vectors(&empty, 1).err().map(|error| error.message),
            Some("embedding 0 is not a non-empty array".to_owned())
        );
        let bad = JsonValue::from_json_str(r#"{"data":[{"embedding":[1,"x"]}]}"#)
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            read_vectors(&bad, 1).err().map(|error| error.message),
            Some("embedding 0 holds a non-finite value".to_owned())
        );
    }

    #[test]
    fn widths_are_uniform_and_the_configured_width_wins() {
        assert_eq!(
            assert_uniform_width(&[vec![1.0, 2.0], vec![3.0, 4.0]], None).ok(),
            Some(2)
        );
        assert!(assert_uniform_width(&[vec![1.0, 2.0], vec![3.0]], None).is_err());
        assert!(assert_uniform_width(&[vec![1.0, 2.0]], Some(3)).is_err());
        assert_eq!(assert_uniform_width(&[], Some(7)).ok(), Some(7));
    }

    #[test]
    fn retry_tables_match_the_recorded_ones() {
        for status in [200u16, 400, 401, 404, 599 + 1] {
            assert!(!is_retryable(status), "{status}");
        }
        for status in [408u16, 429, 500, 502, 599] {
            assert!(is_retryable(status), "{status}");
        }
        assert_eq!(retry_after_ms("3"), Some(3000));
        assert_eq!(retry_after_ms(" 0 "), Some(0));
        assert_eq!(retry_after_ms("86400"), Some(30_000));
        assert_eq!(retry_after_ms("Wed, 21 Oct 2026 07:28:00 GMT"), None);
        assert_eq!(backoff_ms(0), 250);
        assert_eq!(backoff_ms(4), 4000);
        assert_eq!(backoff_ms(10), 4000);
    }

    #[test]
    fn cosine_is_zero_for_mismatched_or_empty_vectors() {
        assert_eq!(cosine(&[], &[]), 0.0);
        assert_eq!(cosine(&[1.0], &[1.0, 2.0]), 0.0);
        assert_eq!(cosine(&[0.0, 0.0], &[1.0, 1.0]), 0.0);
        let same = cosine(&[1.0, 0.0], &[1.0, 0.0]);
        assert!((same - 1.0).abs() < 1e-12);
    }

    #[test]
    fn the_descriptor_names_the_driver_and_width() {
        let none = EmbeddingConfig {
            driver: "none".to_owned(),
            base_url: String::new(),
            api_key: None,
            model: String::new(),
            dimensions: None,
            timeout_ms: 30_000,
            max_retries: 2,
            client: None,
            data_dir: None,
        };
        assert_eq!(
            describe_embeddings(&none),
            "disabled (lexical recall alone)"
        );
        let openai = EmbeddingConfig {
            driver: "openai-compatible".to_owned(),
            base_url: "http://127.0.0.1:11434/v1".to_owned(),
            model: "text-embedding-3-small".to_owned(),
            dimensions: Some(1536),
            ..none
        };
        assert_eq!(
            describe_embeddings(&openai),
            "text-embedding-3-small (1536d) via openai-compatible at http://127.0.0.1:11434/v1"
        );
    }

    struct Counting(std::sync::atomic::AtomicUsize);

    impl Embeddings for Counting {
        fn space(&self) -> Result<EmbeddingSpace, EmbeddingError> {
            Err(EmbeddingError::rejected("unused".to_owned()))
        }

        fn embed<'a>(
            &'a self,
            texts: &'a [String],
            _opts: EmbedOpts,
        ) -> TransportFuture<'a, Result<Vec<Vec<f64>>, EmbeddingError>> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async move { Ok(texts.iter().map(|t| vec![t.len() as f64, 1.0]).collect()) })
        }
    }

    #[tokio::test]
    async fn a_repeated_single_text_is_embedded_once_and_batches_pass_through() {
        let inner = Arc::new(Counting(std::sync::atomic::AtomicUsize::new(0)));
        let cached = CachedEmbeddings::new(inner.clone());
        let one = vec!["hello".to_owned()];
        let first = cached.embed(&one, EmbedOpts::default()).await;
        let second = cached.embed(&one, EmbedOpts::default()).await;
        assert_eq!(first.ok(), second.ok());
        assert_eq!(inner.0.load(std::sync::atomic::Ordering::SeqCst), 1);
        let two = vec!["a".to_owned(), "b".to_owned()];
        let _ = cached.embed(&two, EmbedOpts::default()).await;
        let _ = cached.embed(&two, EmbedOpts::default()).await;
        assert_eq!(inner.0.load(std::sync::atomic::Ordering::SeqCst), 3);
    }

    #[test]
    fn the_query_cache_keeps_the_newest_entries_within_its_capacity() {
        let mut cache = QueryCache::default();
        for i in 0..QUERY_CACHE_CAPACITY + 10 {
            cache.put((None, None, format!("q{i}")), vec![i as f64]);
        }
        assert_eq!(cache.held.len(), QUERY_CACHE_CAPACITY);
        assert!(cache.get(&(None, None, "q0".to_owned())).is_none());
        assert!(
            cache
                .get(&(None, None, format!("q{}", QUERY_CACHE_CAPACITY + 9)))
                .is_some()
        );
    }
}
