//! The meter: what the transports call to record an attempt.
//!
//! Ported from `apps/server/src/costs/meter.ts`. The Node shape
//! wraps a `fetch`; this port's transports own their HTTP clients, so the same
//! two steps are exposed directly: [`classify_provider`] decides the provider
//! from the endpoint, [`finish_from_response`] turns a response's body into
//! the finished attempt's fields. Only numeric usage data is retained — never
//! prompts, responses, headers or credentials.

use std::path::Path;
use std::time::Instant;

use memory_core::js_json::JsonValue;
use memory_store::port::StoreError;

use super::ledger::{
    AttemptFields, AttemptResult, attempt_result_from_response, begin_attempt, finish_attempt,
};
use super::pricing::normalize_usage;
use super::{AttemptKind, AttemptProvider, AttemptStatus, TokenCounts, UsageAttempt};

/// `meteredFetch`'s provider rule: OpenAI itself only for the two API paths on
/// the OpenAI origin; everything else is a custom endpoint.
#[must_use]
pub fn classify_provider(url: &str) -> AttemptProvider {
    if let Ok(parsed) = url::Url::parse(url)
        && parsed.origin().ascii_serialization() == "https://api.openai.com"
        && matches!(parsed.path(), "/v1/chat/completions" | "/v1/embeddings")
    {
        return AttemptProvider::Openai;
    }
    AttemptProvider::Compatible
}

/// `usageObject`: numeric data only, three levels deep, never strings.
#[must_use]
pub fn usage_object(value: &JsonValue, depth: usize) -> Option<JsonValue> {
    if depth > 3 {
        return None;
    }
    let JsonValue::Object(entries) = value else {
        return None;
    };
    let mut out = Vec::new();
    for (key, item) in entries {
        match item {
            JsonValue::Number(number) if number.is_finite() => {
                out.push((key.clone(), JsonValue::Number(*number)));
            }
            JsonValue::Object(_) => {
                if let Some(nested) = usage_object(item, depth + 1) {
                    out.push((key.clone(), nested));
                }
            }
            _ => {}
        }
    }
    Some(JsonValue::Object(out))
}

/// The start of one metered HTTP call.
pub struct MeteredCall {
    pub attempt: UsageAttempt,
    started: Instant,
}

/// `meteredFetch`'s begin: classify the endpoint, parse the body's model, and
/// write the pending line before the call goes out.
pub async fn begin_metered_call(
    data_dir: &Path,
    url: &str,
    kind: AttemptKind,
    request_body: &str,
) -> Result<MeteredCall, StoreError> {
    let endpoint = url::Url::parse(url)
        .map(|parsed| parsed.origin().ascii_serialization())
        .unwrap_or_else(|_| url.to_owned());
    let requested_model = JsonValue::from_json_str(request_body)
        .ok()
        .and_then(|body| {
            body.get("model")
                .and_then(JsonValue::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "unknown".to_owned());
    let attempt = begin_attempt(
        data_dir,
        AttemptFields {
            provider: classify_provider(url),
            endpoint,
            kind,
            requested_model,
        },
    )
    .await?;
    Ok(MeteredCall {
        attempt,
        started: Instant::now(),
    })
}

impl MeteredCall {
    #[must_use]
    pub fn elapsed_ms(&self) -> i64 {
        i64::try_from(self.started.elapsed().as_millis()).unwrap_or(i64::MAX)
    }
}

pub async fn begin_opt(
    data_dir: Option<&Path>,
    url: &str,
    kind: AttemptKind,
    request_body: &str,
) -> Option<MeteredCall> {
    begin_metered_call(data_dir?, url, kind, request_body)
        .await
        .ok()
}

pub async fn fail_opt(data_dir: Option<&Path>, call: Option<MeteredCall>) {
    let (Some(dir), Some(call)) = (data_dir, call) else {
        return;
    };
    let result = super::ledger::AttemptResult {
        status: Some(super::AttemptStatus::Failed),
        duration_ms: Some(call.elapsed_ms()),
        ..super::ledger::AttemptResult::default()
    };
    let _ = super::ledger::finish_attempt(dir, &call.attempt, result).await;
}

pub async fn finish_opt(
    data_dir: Option<&Path>,
    call: Option<MeteredCall>,
    status: u16,
    request_id: Option<&str>,
    text: &str,
) {
    let (Some(dir), Some(call)) = (data_dir, call) else {
        return;
    };
    let payload = JsonValue::from_json_str(text)
        .ok()
        .filter(|v| matches!(v, JsonValue::Object(_)));
    let _ = finish_from_response(dir, call, status, request_id, payload.as_ref()).await;
}

/// `meteredFetch`'s finish: usage, model, tier, request id and the pricing
/// verdict, then the line.
pub async fn finish_from_response(
    data_dir: &Path,
    call: MeteredCall,
    status: u16,
    request_id: Option<&str>,
    payload: Option<&JsonValue>,
) -> Result<UsageAttempt, StoreError> {
    finish_attempt(
        data_dir,
        &call.attempt,
        attempt_result_from_response(
            call.attempt.kind,
            status,
            request_id,
            payload,
            i64::try_from(call.started.elapsed().as_millis()).unwrap_or(i64::MAX),
        ),
    )
    .await
}

/// `meterCodex`'s report: one finished codex attempt per call.
pub async fn finish_codex_attempt(
    data_dir: &Path,
    attempt: &UsageAttempt,
    usage: &JsonValue,
    duration_ms: i64,
    failed: bool,
) -> Result<UsageAttempt, StoreError> {
    let raw = usage_object(usage, 0);
    finish_attempt(
        data_dir,
        attempt,
        AttemptResult {
            status: Some(if failed {
                AttemptStatus::Failed
            } else {
                AttemptStatus::Success
            }),
            duration_ms: Some(duration_ms),
            tokens: Some(normalize_usage(raw.as_ref(), false)),
            raw_usage: raw,
            ..AttemptResult::default()
        },
    )
    .await
}

/// The ledger-backed [`crate::llm::codex::CodexMeter`]: reports are written as
/// attempts, and a failed write is dropped with the warning the Node meter's
/// callers ignore.
pub struct LedgerCodexMeter {
    pub data_dir: std::path::PathBuf,
}

impl crate::llm::codex::CodexMeter for LedgerCodexMeter {
    fn report(&self, model: &str, usage: &crate::llm::codex::CodexUsage) {
        let data_dir = self.data_dir.clone();
        let model = model.to_owned();
        let usage = JsonValue::Object(
            [
                ("input_tokens", usage.input_tokens),
                ("output_tokens", usage.output_tokens),
                ("cached_input_tokens", usage.cached_input_tokens),
            ]
            .into_iter()
            .filter_map(|(key, value)| {
                value.map(|value| (key.to_owned(), JsonValue::Number(value)))
            })
            .collect(),
        );
        tokio::spawn(async move {
            let fields = AttemptFields {
                provider: AttemptProvider::Codex,
                endpoint: "codex-cli".to_owned(),
                kind: AttemptKind::Inference,
                requested_model: model,
            };
            if let Ok(attempt) = begin_attempt(&data_dir, fields).await {
                let _ = finish_codex_attempt(&data_dir, &attempt, &usage, 0, false).await;
            }
        });
    }
}

/// The token counts a response body carries, for callers that only need those.
#[must_use]
pub fn response_tokens(payload: &JsonValue, embedding: bool) -> TokenCounts {
    let raw = usage_object(payload.get("usage").unwrap_or(&JsonValue::Null), 0);
    normalize_usage(raw.as_ref(), embedding)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn providers_classify_by_origin_and_path() {
        assert_eq!(
            classify_provider("https://api.openai.com/v1/chat/completions"),
            AttemptProvider::Openai
        );
        assert_eq!(
            classify_provider("https://api.openai.com/v1/embeddings"),
            AttemptProvider::Openai
        );
        assert_eq!(
            classify_provider("https://api.openai.com/v1/completions"),
            AttemptProvider::Compatible
        );
        assert_eq!(
            classify_provider("https://api.openai.com.evil.example/v1/chat/completions"),
            AttemptProvider::Compatible
        );
        assert_eq!(
            classify_provider("http://127.0.0.1:11434/v1/chat/completions"),
            AttemptProvider::Compatible
        );
    }

    #[test]
    fn usage_objects_retain_numbers_only() {
        let raw = JsonValue::from_json_str(
            r#"{"prompt_tokens":10,"note":"drop me","nested":{"cached":3},"flag":true}"#,
        )
        .unwrap_or_else(|error| panic!("{error}"));
        let kept = usage_object(&raw, 0).unwrap_or_else(|| panic!("kept"));
        assert_eq!(
            kept.to_json_string(),
            r#"{"prompt_tokens":10,"nested":{"cached":3}}"#
        );
    }
}
