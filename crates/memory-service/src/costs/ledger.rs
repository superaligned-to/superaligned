//! The cost ledger's durable half: the tracking stamp, the two-line attempt
//! journal (`begin` then `finish`), and the reader.
//!
//! Ported from `apps/server/src/costs/ledger.ts`. One JSONL file
//! per UTC day under `<data_dir>/state/costs/`; `beginAttempt` refuses to make
//! an untracked paid call if durable storage is unavailable, which is why it
//! appends the pending line before the request goes out.

use std::path::{Path, PathBuf};

use memory_core::js_json::JsonValue;
use memory_store::atomic::atomic_write_file;
use memory_store::ledger::append_line;
use memory_store::port::StoreError;
use memory_store::registry::{
    detached, list_state_files, read_state, with_state_lock, write_state_file,
};

use super::pricing::{price_attempt, with_api_equivalent};
use super::{
    AttemptKind, AttemptProvider, AttemptStatus, CostContext, TokenCounts, UsageAttempt,
    current_cost_context, now_iso,
};

pub fn costs_root(data_dir: &Path) -> PathBuf {
    data_dir.join("state").join("costs")
}

fn started_path(data_dir: &Path) -> PathBuf {
    costs_root(data_dir).join("started-at")
}

/// `trackingStarted`: the first moment this installation tracked costs.
pub async fn tracking_started(data_dir: &Path) -> Result<String, StoreError> {
    let file = started_path(data_dir);
    detached(with_state_lock(&file, || async {
        if let Some(existing) = read_state(&file).await? {
            return Ok(existing);
        }
        let at = now_iso();
        write_state_file(&file, &at).await?;
        Ok(at)
    }))
    .await
}

fn day_path(data_dir: &Path, at: &str) -> PathBuf {
    let day = at.get(0..10).unwrap_or("0000-00-00");
    costs_root(data_dir).join(format!("{day}.jsonl"))
}

async fn append(data_dir: &Path, attempt: &UsageAttempt) -> Result<(), StoreError> {
    let file = day_path(data_dir, &attempt.at);
    let line =
        serde_json::to_string(attempt).map_err(|error| StoreError::message(error.to_string()))?;
    detached(with_state_lock(&file, || async {
        append_line(&file, &format!("{line}\n")).await
    }))
    .await
}

/// The fields `beginAttempt` takes from the call site.
#[derive(Clone, Debug)]
pub struct AttemptFields {
    pub provider: AttemptProvider,
    pub endpoint: String,
    pub kind: AttemptKind,
    pub requested_model: String,
}

/// `beginAttempt`: the pending line, written before the call.
pub async fn begin_attempt(
    data_dir: &Path,
    fields: AttemptFields,
) -> Result<UsageAttempt, StoreError> {
    let context = current_cost_context();
    begin_attempt_with_context(data_dir, fields, context, &now_iso()).await
}

/// The deterministic core: the caller supplies the context and timestamp.
pub async fn begin_attempt_with_context(
    data_dir: &Path,
    fields: AttemptFields,
    context: CostContext,
    at: &str,
) -> Result<UsageAttempt, StoreError> {
    tracking_started(data_dir).await?;
    let attempt = UsageAttempt {
        operation: context.operation,
        stage: context.stage,
        namespace: context.namespace,
        token_id: context.token_id,
        id: uuid::Uuid::new_v4().to_string(),
        at: at.to_owned(),
        provider: fields.provider,
        endpoint: fields.endpoint,
        kind: fields.kind,
        requested_model: fields.requested_model,
        returned_model: None,
        service_tier: None,
        provider_request_id: None,
        status: AttemptStatus::Pending,
        http_status: None,
        duration_ms: None,
        tokens: TokenCounts::default(),
        raw_usage: None,
        cost_pico_usd: None,
        unpriced_reason: "Attempt has no recorded result".to_owned(),
        rate_card: None,
        api_equivalent_pico_usd: None,
        equivalent_rate_card: None,
        equivalent_reason: None,
    };
    append(data_dir, &attempt).await?;
    Ok(attempt)
}

/// What the call site learned: the fields `finishAttempt`'s `result` carries.
#[derive(Clone, Debug, Default)]
pub struct AttemptResult {
    pub status: Option<AttemptStatus>,
    pub http_status: Option<u16>,
    pub duration_ms: Option<i64>,
    pub tokens: Option<TokenCounts>,
    pub raw_usage: Option<JsonValue>,
    pub returned_model: Option<String>,
    pub service_tier: Option<String>,
    pub provider_request_id: Option<String>,
}

/// `finishAttempt`: the priced line.
pub async fn finish_attempt(
    data_dir: &Path,
    attempt: &UsageAttempt,
    result: AttemptResult,
) -> Result<UsageAttempt, StoreError> {
    let mut finished = attempt.clone();
    if let Some(status) = result.status {
        finished.status = status;
    }
    if result.http_status.is_some() {
        finished.http_status = result.http_status;
    }
    if result.duration_ms.is_some() {
        finished.duration_ms = result.duration_ms;
    }
    if let Some(tokens) = result.tokens {
        finished.tokens = tokens;
    }
    if result.raw_usage.is_some() {
        finished.raw_usage = result.raw_usage;
    }
    if result.returned_model.is_some() {
        finished.returned_model = result.returned_model;
    }
    if result.service_tier.is_some() {
        finished.service_tier = result.service_tier;
    }
    if result.provider_request_id.is_some() {
        finished.provider_request_id = result.provider_request_id;
    }
    // `withApiEquivalent({ ...finished, ...priceAttempt(finished) })`: the
    // pricing verdict wins over the pre-call nulls.
    let priced = price_attempt(&finished);
    finished.cost_pico_usd = priced.cost_pico_usd;
    finished.unpriced_reason = priced.unpriced_reason;
    finished.rate_card = priced.rate_card;
    let finished = with_api_equivalent(&finished);
    super::capture_attempt(&finished);
    append(data_dir, &finished).await?;
    Ok(finished)
}

/// A ledger read failure: the recorded message shape.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CostError {
    pub message: String,
}

impl std::fmt::Display for CostError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for CostError {}

/// `readAttempts`: files for the day range, newest finished line per id wins.
pub async fn read_attempts(
    data_dir: &Path,
    since: &str,
    until: &str,
) -> Result<Vec<UsageAttempt>, CostError> {
    let root = costs_root(data_dir);
    let names = list_state_files(&root).await.map_err(|error| CostError {
        message: error.to_string(),
    })?;
    let since_day = since.get(0..10).unwrap_or("");
    let until_day = until.get(0..10).unwrap_or("");
    let mut files: Vec<String> = names
        .into_iter()
        .filter(|name| {
            is_day_file(name)
                && name.as_str().get(0..10).unwrap_or("") >= since_day
                && name.as_str().get(0..10).unwrap_or("") <= until_day
        })
        .collect();
    files.sort();
    let mut attempts: Vec<(String, UsageAttempt)> = Vec::new();
    for name in files {
        let body = read_state(&root.join(&name))
            .await
            .map_err(|error| CostError {
                message: error.to_string(),
            })?
            .unwrap_or_default();
        for line in body.split('\n') {
            if line.trim().is_empty() {
                continue;
            }
            let attempt = parse_attempt(line)?;
            if attempt.at.as_str() >= since && attempt.at.as_str() <= until {
                match attempts.iter_mut().find(|(id, _)| *id == attempt.id) {
                    Some(slot) => slot.1 = with_api_equivalent(&attempt),
                    None => attempts.push((attempt.id.clone(), with_api_equivalent(&attempt))),
                }
            }
        }
    }
    let mut out: Vec<UsageAttempt> = attempts.into_iter().map(|(_, attempt)| attempt).collect();
    out.sort_by(|left, right| right.at.cmp(&left.at).then_with(|| left.id.cmp(&right.id)));
    Ok(out)
}

fn is_day_file(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.len() != 16 {
        return false;
    }
    let digits = [&bytes[0..4], &bytes[5..7], &bytes[8..10]];
    for slice in digits {
        if !slice.iter().all(u8::is_ascii_digit) {
            return false;
        }
    }
    bytes[4] == b'-' && bytes[7] == b'-' && name.ends_with(".jsonl")
}

fn parse_attempt(line: &str) -> Result<UsageAttempt, CostError> {
    let invalid = || CostError {
        message: "Invalid cost ledger record".to_owned(),
    };
    let value = JsonValue::from_json_str(line).map_err(|_| invalid())?;
    if value.get("id").and_then(JsonValue::as_str).is_none()
        || value.get("at").and_then(JsonValue::as_str).is_none()
        || value.get("tokens").is_none()
    {
        return Err(invalid());
    }
    serde_json::from_str(line).map_err(|_| invalid())
}

/// The in-process writer used to seed a deterministic line in tests.
pub async fn write_attempt_line(data_dir: &Path, attempt: &UsageAttempt) -> Result<(), CostError> {
    let file = day_path(data_dir, &attempt.at);
    let line = serde_json::to_string(attempt).map_err(|error| CostError {
        message: error.to_string(),
    })?;
    atomic_write_file(&file, &format!("{line}\n"))
        .await
        .map_err(|error| CostError {
            message: error.to_string(),
        })
}

/// The `finishAttempt` payload `meteredFetch` builds from a response: usage,
/// model, tier, request id, and the truncations the Node code applies (200
/// characters for the model and the request id, 80 for the tier).
#[must_use]
pub fn attempt_result_from_response(
    kind: AttemptKind,
    status: u16,
    request_id: Option<&str>,
    payload: Option<&JsonValue>,
    duration_ms: i64,
) -> AttemptResult {
    let empty = JsonValue::Object(Vec::new());
    let payload = payload.unwrap_or(&empty);
    let raw_usage = super::meter::usage_object(payload.get("usage").unwrap_or(&JsonValue::Null), 0);
    let truncate = |value: &str, limit: usize| -> String {
        let units: usize = value.chars().map(char::len_utf16).sum();
        if units <= limit {
            return value.to_owned();
        }
        let mut out = String::new();
        let mut seen = 0usize;
        for character in value.chars() {
            let width = character.len_utf16();
            if seen + width > limit {
                break;
            }
            seen += width;
            out.push(character);
        }
        out
    };
    AttemptResult {
        status: Some(if (200..300).contains(&status) {
            AttemptStatus::Success
        } else {
            AttemptStatus::Failed
        }),
        http_status: Some(status),
        duration_ms: Some(duration_ms),
        tokens: Some(super::pricing::normalize_usage(
            raw_usage.as_ref(),
            kind == AttemptKind::Embedding,
        )),
        raw_usage,
        returned_model: payload
            .get("model")
            .and_then(JsonValue::as_str)
            .map(|model| truncate(model, 200)),
        service_tier: payload
            .get("service_tier")
            .and_then(JsonValue::as_str)
            .map(|tier| truncate(tier, 80)),
        provider_request_id: request_id.map(|request| truncate(request, 200)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::costs::pricing::usd;

    fn temp_dir(prefix: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("{prefix}{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap_or_else(|error| panic!("{error}"));
        path
    }

    #[tokio::test]
    async fn the_ledger_writes_two_lines_and_reads_one_attempt() {
        let dir = temp_dir("memory-costs-");
        let started = tracking_started(&dir)
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert!(started.ends_with('Z'));
        let attempt = begin_attempt_with_context(
            &dir,
            AttemptFields {
                provider: AttemptProvider::Openai,
                endpoint: "https://api.openai.com".to_owned(),
                kind: AttemptKind::Inference,
                requested_model: "gpt-5.5".to_owned(),
            },
            CostContext {
                operation: Some("observe".to_owned()),
                stage: Some("extraction".to_owned()),
                namespace: None,
                token_id: None,
            },
            "2026-03-01T10:00:00.000Z",
        )
        .await
        .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(attempt.status, AttemptStatus::Pending);
        let finished = finish_attempt(
            &dir,
            &attempt,
            AttemptResult {
                status: Some(AttemptStatus::Success),
                http_status: Some(200),
                duration_ms: Some(42),
                tokens: Some(TokenCounts {
                    input: Some(1000),
                    cached_input: Some(100),
                    output: Some(500),
                    ..TokenCounts::default()
                }),
                ..AttemptResult::default()
            },
        )
        .await
        .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(finished.cost_pico_usd.as_deref(), Some("19550000000"));
        assert_eq!(
            usd(finished.cost_pico_usd.as_deref().unwrap_or("0")),
            "0.019550000000"
        );
        assert_eq!(finished.operation.as_deref(), Some("observe"));
        assert_eq!(finished.stage.as_deref(), Some("extraction"));

        let read = read_attempts(&dir, "2026-01-01T00:00:00.000Z", "2027-01-01T00:00:00.000Z")
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(read.len(), 1, "one id, the finished line wins");
        assert_eq!(read[0].status, AttemptStatus::Success);
        // The written line's shape: keys in the ledger's order, the pending
        // line first.
        let body = std::fs::read_to_string(costs_root(&dir).join("2026-03-01.jsonl"))
            .unwrap_or_else(|error| panic!("{error}"));
        let lines: Vec<&str> = body.split('\n').filter(|line| !line.is_empty()).collect();
        assert_eq!(lines.len(), 2);
        assert!(
            lines[0].starts_with("{\"provider\":\"openai\",\"endpoint\":")
                && lines[0].contains("\"operation\":\"observe\",\"stage\":\"extraction\",\"id\""),
            "{}",
            lines[0]
        );
        assert!(lines[1].contains("\"costPicoUsd\":\"19550000000\""));
    }

    #[tokio::test]
    async fn an_invalid_record_is_named() {
        let dir = temp_dir("memory-costs-bad-");
        std::fs::create_dir_all(costs_root(&dir)).unwrap_or_else(|error| panic!("{error}"));
        std::fs::write(
            costs_root(&dir).join("2026-03-01.jsonl"),
            "{\"id\":\"a\"}\n",
        )
        .unwrap_or_else(|error| panic!("{error}"));
        let error = read_attempts(&dir, "2026-01-01T00:00:00.000Z", "2027-01-01T00:00:00.000Z")
            .await
            .err()
            .unwrap_or_else(|| panic!("refused"));
        assert_eq!(error.message, "Invalid cost ledger record");
    }
}
