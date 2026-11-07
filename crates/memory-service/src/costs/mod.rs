//! The cost ledger: what every paid call was, what it cost, and what it would
//! have cost at API rates.
//!
//! Ported from `apps/server/src/costs/*`. Integer picodollars
//! throughout, because a cent of embedding spend is 10^10 picodollars and
//! floating point rounds the wrong way; cached input and reasoning tokens are
//! subsets of the provider's counts, never additions.
//!
//! `fixtures/ingest/costs-cases.json` records Node's pricing verdicts, summary
//! totals and the ledger's on-disk JSONL lines; the lane replays them.

pub mod catalog;
pub mod expenses;
pub mod ledger;
pub mod meter;
pub mod pricing;
pub mod summary;

use serde::{Deserialize, Serialize};

use memory_core::js_json::JsonValue;

/// `TokenCounts`: absent fields are absent, not zero.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenCounts {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input: Option<i64>,
    #[serde(rename = "cachedInput", skip_serializing_if = "Option::is_none")]
    pub cached_input: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<i64>,
    #[serde(rename = "audioInput", skip_serializing_if = "Option::is_none")]
    pub audio_input: Option<i64>,
    #[serde(rename = "audioOutput", skip_serializing_if = "Option::is_none")]
    pub audio_output: Option<i64>,
}

/// One verified rate card. Rates are decimal strings of picodollars per
/// token, kept as strings so the arithmetic is `BigInt`-exact in Node and
/// `i128`-exact here — a rate is not an `f64`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RateCard {
    pub model: String,
    pub kind: AttemptKind,
    /// Set only when a long-context rate was applied: the Node spread
    /// `{...card, ...card.longContext}` copies this key up, so the priced card
    /// carries it at top level too.
    #[serde(rename = "aboveInputTokens", skip_serializing_if = "Option::is_none")]
    pub above_input_tokens: Option<i64>,
    #[serde(rename = "inputPicoUsd")]
    pub input_pico_usd: String,
    #[serde(rename = "cachedInputPicoUsd", skip_serializing_if = "Option::is_none")]
    pub cached_input_pico_usd: Option<String>,
    #[serde(rename = "outputPicoUsd")]
    pub output_pico_usd: String,
    pub source: String,
    pub revision: String,
    #[serde(rename = "retrievedAt")]
    pub retrieved_at: String,
    #[serde(rename = "longContext", skip_serializing_if = "Option::is_none")]
    pub long_context: Option<LongContextRate>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LongContextRate {
    #[serde(rename = "aboveInputTokens")]
    pub above_input_tokens: i64,
    #[serde(rename = "inputPicoUsd")]
    pub input_pico_usd: String,
    #[serde(rename = "cachedInputPicoUsd")]
    pub cached_input_pico_usd: String,
    #[serde(rename = "outputPicoUsd")]
    pub output_pico_usd: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AttemptKind {
    Inference,
    Embedding,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AttemptProvider {
    Openai,
    Compatible,
    Codex,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AttemptStatus {
    Pending,
    Success,
    Failed,
}

/// The pipeline attribution an attempt runs under: `operation` and `namespace`
/// come from the caller, `stage` is the finer grain (`extraction`, `judge`,
/// `embed: write`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CostContext {
    pub operation: Option<String>,
    pub stage: Option<String>,
    pub namespace: Option<String>,
    pub token_id: Option<String>,
}

tokio::task_local! {
    static COST_CONTEXT: CostContext;
}

#[derive(Clone, Debug, Default)]
pub struct Spend {
    pub usd: f64,
    pub unpriced: bool,
    pub calls: u32,
    pub embed_calls: u32,
    seen: std::collections::BTreeSet<String>,
}

tokio::task_local! {
    static CAPTURED_SPEND: std::sync::Arc<std::sync::Mutex<Spend>>;
}

pub async fn capture_spend<T>(work: impl std::future::Future<Output = T>) -> (T, Spend) {
    let spend = std::sync::Arc::new(std::sync::Mutex::new(Spend::default()));
    let out = CAPTURED_SPEND.scope(spend.clone(), work).await;
    let totals = spend.lock().unwrap_or_else(|e| e.into_inner()).clone();
    (out, totals)
}

pub fn current_spend() -> Spend {
    CAPTURED_SPEND
        .try_with(|capture| capture.lock().unwrap_or_else(|e| e.into_inner()).clone())
        .unwrap_or_default()
}

pub(crate) fn capture_attempt(attempt: &UsageAttempt) {
    let _ = CAPTURED_SPEND.try_with(|capture| {
        let mut spend = capture.lock().unwrap_or_else(|e| e.into_inner());
        if !spend.seen.insert(attempt.id.clone()) {
            return;
        }
        match attempt.kind {
            AttemptKind::Inference => spend.calls += 1,
            AttemptKind::Embedding => spend.embed_calls += 1,
        }
        match attempt
            .cost_pico_usd
            .as_deref()
            .and_then(|n| n.parse::<f64>().ok())
        {
            Some(n) if n.is_finite() && n >= 0.0 => spend.usd += n / 1_000_000_000_000.0,
            _ => spend.unpriced = true,
        }
    });
}

/// `work` under the calling task's attribution and spend capture, for work
/// handed to another task: task-locals do not cross `tokio::spawn`.
pub fn carried<F: std::future::Future>(work: F) -> impl std::future::Future<Output = F::Output> {
    let context = current_cost_context();
    let spend = CAPTURED_SPEND.try_with(std::sync::Arc::clone).ok();
    async move {
        let scoped = COST_CONTEXT.scope(context, work);
        match spend {
            Some(spend) => CAPTURED_SPEND.scope(spend, scoped).await,
            None => scoped.await,
        }
    }
}

/// Runs work under a named pipeline stage, keeping whatever operation and
/// namespace the caller already established. Nested stages overwrite only the
/// stage, so an embedding made inside `observe` is attributed to `observe` at
/// the embedding stage rather than to a generic background bucket.
pub async fn with_cost_stage<T>(stage: &str, work: impl std::future::Future<Output = T>) -> T {
    let mut context = current_cost_context();
    context.stage = Some(stage.to_owned());
    COST_CONTEXT.scope(context, work).await
}

/// Runs one request under the attribution `http.ts` gives every route: the
/// operation (the path without `/v1/`), the token, and a string `namespace`
/// from the body.
pub async fn with_request_context<T>(
    operation: &str,
    token_id: &str,
    body: &JsonValue,
    work: impl std::future::Future<Output = T>,
) -> T {
    let namespace = match body.get("namespace") {
        Some(JsonValue::String(s)) => Some(s.clone()),
        _ => None,
    };
    let context = CostContext {
        operation: Some(operation.to_owned()),
        stage: None,
        namespace,
        token_id: Some(token_id.to_owned()),
    };
    COST_CONTEXT.scope(context, work).await
}

/// The context in force for this task, if any.
#[must_use]
pub fn current_cost_context() -> CostContext {
    COST_CONTEXT.try_with(Clone::clone).unwrap_or_default()
}

/// One attempt: the request, the result, and the pricing verdict. Field order
/// is the order Node builds the line in.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UsageAttempt {
    pub provider: AttemptProvider,
    pub endpoint: String,
    pub kind: AttemptKind,
    #[serde(rename = "requestedModel")]
    pub requested_model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operation: Option<String>,
    #[serde(rename = "tokenId", skip_serializing_if = "Option::is_none")]
    pub token_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stage: Option<String>,
    pub id: String,
    pub at: String,
    pub status: AttemptStatus,
    pub tokens: TokenCounts,
    #[serde(rename = "costPicoUsd")]
    pub cost_pico_usd: Option<String>,
    #[serde(rename = "unpricedReason")]
    pub unpriced_reason: String,
    #[serde(rename = "httpStatus", skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
    #[serde(rename = "durationMs", skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
    #[serde(rename = "rawUsage", skip_serializing_if = "Option::is_none")]
    pub raw_usage: Option<JsonValue>,
    #[serde(rename = "returnedModel", skip_serializing_if = "Option::is_none")]
    pub returned_model: Option<String>,
    #[serde(rename = "serviceTier", skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<String>,
    #[serde(rename = "providerRequestId", skip_serializing_if = "Option::is_none")]
    pub provider_request_id: Option<String>,
    #[serde(rename = "rateCard", skip_serializing_if = "Option::is_none")]
    pub rate_card: Option<RateCard>,
    #[serde(
        rename = "apiEquivalentPicoUsd",
        skip_serializing_if = "Option::is_none"
    )]
    pub api_equivalent_pico_usd: Option<Option<String>>,
    #[serde(rename = "equivalentRateCard", skip_serializing_if = "Option::is_none")]
    pub equivalent_rate_card: Option<RateCard>,
    #[serde(rename = "equivalentReason", skip_serializing_if = "Option::is_none")]
    pub equivalent_reason: Option<String>,
}

impl UsageAttempt {
    /// The context fields, as the ledger writes them.
    pub fn with_context(mut self, context: &CostContext) -> Self {
        self.operation = context.operation.clone();
        self.stage = context.stage.clone();
        self.namespace = context.namespace.clone();
        self.token_id = context.token_id.clone();
        self
    }
}

/// An ISO-8601 timestamp with milliseconds and `Z`, like `toISOString`.
#[must_use]
pub fn now_iso() -> String {
    let held = CLOCK
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    match held.as_ref() {
        Some(now) => now(),
        None => chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
    }
}

type NowFn = std::sync::Arc<dyn Fn() -> String + Send + Sync>;

static CLOCK: std::sync::RwLock<Option<NowFn>> = std::sync::RwLock::new(None);

pub fn set_clock(now: Option<NowFn>) {
    *CLOCK
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = now;
}

/// The wire view of a ledger type: `serde_json` once, through the core value,
/// so callers (and lanes) need no serde of their own.
#[must_use]
pub fn to_json_value<T: serde::Serialize>(value: &T) -> JsonValue {
    match serde_json::to_string(value) {
        Ok(raw) => JsonValue::from_json_str(&raw).unwrap_or(JsonValue::Null),
        Err(_) => JsonValue::Null,
    }
}

/// `value.to_json()`: the wire view for every serialize-able ledger type.
pub trait Wire: serde::Serialize {
    #[must_use]
    fn to_json(&self) -> JsonValue
    where
        Self: Sized,
    {
        to_json_value(self)
    }
}

impl<T: serde::Serialize + Sized> Wire for T {}

/// The inverse of [`to_json_value`], for fixtures and lanes.
pub fn from_json_value<T: serde::de::DeserializeOwned>(value: &JsonValue) -> Result<T, String> {
    serde_json::from_str(&value.to_json_string()).map_err(|error| error.to_string())
}

impl UsageAttempt {
    /// Deserialize one attempt from a fixture/ledger value.
    pub fn from_value(value: &JsonValue) -> Result<Self, String> {
        from_json_value(value)
    }

    /// The wire view.
    #[must_use]
    pub fn to_value(&self) -> JsonValue {
        to_json_value(self)
    }
}

#[cfg(test)]
mod carried_tests {
    use super::*;

    #[tokio::test]
    async fn spawned_work_keeps_the_request_attribution_and_spend() {
        let body = JsonValue::Object(vec![(
            "namespace".to_owned(),
            JsonValue::String("ns".to_owned()),
        )]);
        let (seen, spend) = capture_spend(with_request_context("recalls", "tok", &body, async {
            tokio::spawn(carried(async {
                CAPTURED_SPEND
                    .with(|s| s.lock().unwrap_or_else(|e| e.into_inner()).embed_calls += 1);
                current_cost_context()
            }))
            .await
            .unwrap_or_default()
        }))
        .await;
        assert_eq!(seen.operation.as_deref(), Some("recalls"));
        assert_eq!(seen.token_id.as_deref(), Some("tok"));
        assert_eq!(spend.embed_calls, 1);
    }
}
