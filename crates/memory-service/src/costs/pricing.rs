//! Pricing: usage normalization, the rate-card lookup, and the API-equivalent
//! estimate.
//!
//! Ported from `apps/server/src/costs/pricing.ts`. Integer
//! picodollars throughout (`i128` here, `BigInt` in Node); cached input and
//! reasoning are subsets of the provider's counts, never additional tokens.

use memory_core::js_json::JsonValue;

use super::catalog::rate_cards;
use super::{AttemptProvider, AttemptStatus, RateCard, TokenCounts, UsageAttempt};

/// The pricing verdict for one attempt.
#[derive(Clone, Debug, PartialEq)]
pub struct Priced {
    pub cost_pico_usd: Option<String>,
    pub unpriced_reason: String,
    pub rate_card: Option<RateCard>,
}

fn unknown(reason: &str) -> Priced {
    Priced {
        cost_pico_usd: None,
        unpriced_reason: reason.to_owned(),
        rate_card: None,
    }
}

/// `count`: only safe, non-negative integers survive; anything else is absent.
fn count(value: Option<&JsonValue>) -> Option<i64> {
    match value {
        Some(JsonValue::Number(number)) => {
            let value = *number;
            if value.is_finite()
                && value.fract() == 0.0
                && (0.0..=9_007_199_254_740_991.0).contains(&value)
            {
                Some(value as i64)
            } else {
                None
            }
        }
        _ => None,
    }
}

fn field<'a>(raw: &'a JsonValue, key: &str) -> Option<&'a JsonValue> {
    match raw.get(key) {
        Some(JsonValue::Null) | None => None,
        other => other,
    }
}

fn coalesce<'a>(
    first: Option<&'a JsonValue>,
    second: Option<&'a JsonValue>,
) -> Option<&'a JsonValue> {
    first.or(second)
}

/// `normalizeUsage`.
#[must_use]
pub fn normalize_usage(raw: Option<&JsonValue>, embedding: bool) -> TokenCounts {
    let Some(raw) = raw else {
        return TokenCounts::default();
    };
    if !matches!(raw, JsonValue::Object(_)) {
        return TokenCounts::default();
    }
    let prompt = field(raw, "prompt_tokens_details");
    let completion = field(raw, "completion_tokens_details");
    let detail = |value: Option<&JsonValue>, key: &str| -> Option<i64> {
        value
            .and_then(|value| field(value, key))
            .and_then(|value| count(Some(value)))
    };
    let input = count(coalesce(
        field(raw, "prompt_tokens"),
        field(raw, "input_tokens"),
    ));
    let output = if embedding {
        Some(0)
    } else {
        count(coalesce(
            field(raw, "completion_tokens"),
            field(raw, "output_tokens"),
        ))
    };
    let cached_input = if embedding {
        Some(0)
    } else {
        count(coalesce(
            prompt.and_then(|value| field(value, "cached_tokens")),
            field(raw, "cached_input_tokens"),
        ))
    };
    let reasoning = detail(completion, "reasoning_tokens");
    let audio_input = detail(prompt, "audio_tokens");
    let audio_output = detail(completion, "audio_tokens");
    TokenCounts {
        input,
        cached_input,
        output,
        reasoning,
        audio_input,
        audio_output,
    }
}

/// `priceAttempt`.
#[must_use]
pub fn price_attempt(attempt: &UsageAttempt) -> Priced {
    if attempt.provider == AttemptProvider::Codex {
        return unknown("Codex billing mode is not known; subscription usage is not API spend");
    }
    if attempt.provider != AttemptProvider::Openai {
        return unknown("Custom endpoint: billing provider and rates are not verified");
    }
    if attempt.status == AttemptStatus::Pending {
        return unknown("Attempt has no recorded result");
    }
    if let Some(tier) = &attempt.service_tier
        && tier != "default"
        && tier != "standard"
    {
        return unknown(&format!("Unsupported service tier: {tier}"));
    }
    let tokens = &attempt.tokens;
    let (Some(input), Some(output)) = (tokens.input, tokens.output) else {
        return unknown("Provider token usage is missing");
    };
    if tokens.audio_input.unwrap_or(0) > 0 || tokens.audio_output.unwrap_or(0) > 0 {
        return unknown("Audio pricing is not supported");
    }
    let model = attempt
        .returned_model
        .clone()
        .unwrap_or_else(|| attempt.requested_model.clone());
    let Some(mut card) = rate_cards()
        .into_iter()
        .find(|card| card.model == model && card.kind == attempt.kind)
    else {
        return unknown(&format!("No verified rate for {model}"));
    };
    if let Some(long) = &card.long_context
        && input > long.above_input_tokens
    {
        card.input_pico_usd = long.input_pico_usd.clone();
        card.cached_input_pico_usd = Some(long.cached_input_pico_usd.clone());
        card.output_pico_usd = long.output_pico_usd.clone();
        card.above_input_tokens = Some(long.above_input_tokens);
    }
    if card.cached_input_pico_usd.is_some() && tokens.cached_input.is_none() {
        return unknown("Cached-input usage is missing");
    }
    let cached = tokens.cached_input.unwrap_or(0);
    if cached > input || tokens.reasoning.unwrap_or(0) > output {
        return unknown("Provider token breakdown is inconsistent");
    }
    if cached > 0 && card.cached_input_pico_usd.is_none() {
        return unknown("Cached-input rate is missing");
    }
    let parse = |value: &str| value.parse::<i128>().unwrap_or(0);
    let cached_rate = card
        .cached_input_pico_usd
        .as_deref()
        .map(parse)
        .unwrap_or(0);
    let cost = i128::from(input - cached) * parse(&card.input_pico_usd)
        + i128::from(cached) * cached_rate
        + i128::from(output) * parse(&card.output_pico_usd);
    Priced {
        cost_pico_usd: Some(cost.to_string()),
        unpriced_reason: String::new(),
        rate_card: Some(card),
    }
}

/// `usd`: picodollars as a 12-decimal string. A negative value is refused by
/// the ledger before it gets here; the renderer keeps the Node algorithm for
/// the non-negative domain it is used in.
#[must_use]
pub fn usd(pico: &str) -> String {
    let value: i128 = pico.parse().unwrap_or(0);
    let digits = value.to_string();
    let padded = format!("{digits:0>13}");
    let cut = padded.len() - 12;
    format!("{}.{}", &padded[..cut], &padded[cut..])
}

/// `picoOfUsd`: the inverse of [`usd`], for comparing and summing decimal
/// strings. Malformed input is an error (Node's `BigInt` throws).
pub fn pico_of_usd(value: &str) -> Result<i128, String> {
    let mut parts = value.splitn(2, '.');
    let whole = parts.next().unwrap_or("0");
    let fraction = parts.next().unwrap_or("");
    if whole.is_empty() {
        return Err(format!("cannot parse {value} as USD"));
    }
    let whole: i128 = whole
        .parse()
        .map_err(|_| format!("cannot parse {value} as USD"))?;
    let mut padded = fraction.to_owned();
    padded.truncate(12);
    while padded.len() < 12 {
        padded.push('0');
    }
    let fraction: i128 = if padded.is_empty() {
        0
    } else {
        padded
            .parse()
            .map_err(|_| format!("cannot parse {value} as USD"))?
    };
    Ok(whole * 1_000_000_000_000 + fraction)
}

/// `withApiEquivalent`: a comparison at standard API rates, never a claim
/// about Codex subscription charges.
#[must_use]
pub fn with_api_equivalent(attempt: &UsageAttempt) -> UsageAttempt {
    if attempt.api_equivalent_pico_usd.is_some() {
        return attempt.clone();
    }
    let mut out = attempt.clone();
    if attempt.provider != AttemptProvider::Codex {
        out.api_equivalent_pico_usd = Some(attempt.cost_pico_usd.clone());
        out.equivalent_rate_card = attempt.rate_card.clone();
        out.equivalent_reason = Some(attempt.unpriced_reason.clone());
        return out;
    }
    let model = attempt
        .returned_model
        .clone()
        .unwrap_or_else(|| attempt.requested_model.clone());
    let card = rate_cards()
        .into_iter()
        .find(|card| card.model == model && card.kind == attempt.kind);
    if let Some(card) = &card
        && let Some(long) = &card.long_context
        && attempt.tokens.input.unwrap_or(0) > long.above_input_tokens
    {
        out.api_equivalent_pico_usd = Some(None);
        out.equivalent_reason = Some(
            "Codex reports a turn total; per-request context lengths are needed for long-context pricing"
                .to_owned(),
        );
        return out;
    }
    let mut openai_attempt = attempt.clone();
    openai_attempt.provider = AttemptProvider::Openai;
    let equivalent = price_attempt(&openai_attempt);
    out.api_equivalent_pico_usd = Some(equivalent.cost_pico_usd);
    out.equivalent_rate_card = equivalent.rate_card;
    out.equivalent_reason = Some(equivalent.unpriced_reason);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::costs::{AttemptKind, UsageAttempt};

    fn attempt() -> UsageAttempt {
        UsageAttempt {
            operation: None,
            stage: None,
            namespace: None,
            token_id: None,
            id: "a".to_owned(),
            at: "2026-03-01T10:00:00.000Z".to_owned(),
            provider: AttemptProvider::Openai,
            endpoint: "https://api.openai.com".to_owned(),
            kind: AttemptKind::Inference,
            requested_model: "gpt-5.5".to_owned(),
            returned_model: None,
            service_tier: None,
            provider_request_id: None,
            status: AttemptStatus::Success,
            http_status: None,
            duration_ms: None,
            tokens: TokenCounts {
                input: Some(1000),
                cached_input: Some(100),
                output: Some(500),
                ..TokenCounts::default()
            },
            raw_usage: None,
            cost_pico_usd: None,
            unpriced_reason: String::new(),
            rate_card: None,
            api_equivalent_pico_usd: None,
            equivalent_rate_card: None,
            equivalent_reason: None,
        }
    }

    #[test]
    fn normalization_keeps_only_whole_non_negative_counts() {
        let raw = JsonValue::from_json_str(
            r#"{"prompt_tokens":10,"completion_tokens":4,"prompt_tokens_details":{"cached_tokens":3},"completion_tokens_details":{"reasoning_tokens":2}}"#,
        )
        .unwrap_or_else(|error| panic!("{error}"));
        let tokens = normalize_usage(Some(&raw), false);
        assert_eq!(tokens.input, Some(10));
        assert_eq!(tokens.output, Some(4));
        assert_eq!(tokens.cached_input, Some(3));
        assert_eq!(tokens.reasoning, Some(2));
        let embedding = normalize_usage(Some(&raw), true);
        assert_eq!(embedding.output, Some(0));
        assert_eq!(embedding.cached_input, Some(0));
        let junk = JsonValue::from_json_str(r#"{"prompt_tokens":-1,"completion_tokens":1.5}"#)
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(normalize_usage(Some(&junk), false), TokenCounts::default());
        assert_eq!(normalize_usage(None, false), TokenCounts::default());
    }

    #[test]
    fn pricing_multiplies_exactly_in_picodollars() {
        let priced = price_attempt(&attempt());
        // 900 uncached * 5_000_000 + 100 cached * 500_000 + 500 * 30_000_000
        assert_eq!(priced.cost_pico_usd.as_deref(), Some("19550000000"));
        assert!(priced.unpriced_reason.is_empty());
        assert_eq!(usd("19550000000"), "0.019550000000");
    }

    #[test]
    fn pricing_refusals_name_the_reason() {
        let mut codex = attempt();
        codex.provider = AttemptProvider::Codex;
        assert!(
            price_attempt(&codex)
                .unpriced_reason
                .contains("Codex billing mode")
        );
        let mut pending = attempt();
        pending.status = AttemptStatus::Pending;
        assert_eq!(
            price_attempt(&pending).unpriced_reason,
            "Attempt has no recorded result"
        );
        let mut audio = attempt();
        audio.tokens.audio_input = Some(1);
        assert_eq!(
            price_attempt(&audio).unpriced_reason,
            "Audio pricing is not supported"
        );
        let mut unknown = attempt();
        unknown.requested_model = "nope".to_owned();
        assert_eq!(
            price_attempt(&unknown).unpriced_reason,
            "No verified rate for nope"
        );
        let mut cached_missing = attempt();
        cached_missing.requested_model = "gpt-4.1".to_owned();
        cached_missing.tokens.cached_input = None;
        assert_eq!(
            price_attempt(&cached_missing).unpriced_reason,
            "Cached-input usage is missing"
        );
    }

    #[test]
    fn usd_and_pico_round_trip() {
        assert_eq!(usd("0"), "0.000000000000");
        assert_eq!(usd("1000000"), "0.000001000000");
        assert_eq!(pico_of_usd("0.019550000000").ok(), Some(19_550_000_000));
        assert_eq!(pico_of_usd("0.019550000000").ok(), Some(19_550_000_000));
        assert_eq!(pico_of_usd("0.1").ok(), Some(100_000_000_000));
        assert!(pico_of_usd(".5").is_err());
    }

    #[test]
    fn the_api_equivalent_never_claims_a_subscription_total() {
        let mut codex = attempt();
        codex.provider = AttemptProvider::Codex;
        let equivalent = with_api_equivalent(&codex);
        assert_eq!(
            equivalent.api_equivalent_pico_usd,
            Some(Some("19550000000".to_owned())),
            "priced at API rates"
        );
        let mut long = attempt();
        long.provider = AttemptProvider::Codex;
        long.tokens.input = Some(300_000);
        let equivalent = with_api_equivalent(&long);
        assert_eq!(equivalent.api_equivalent_pico_usd, Some(None));
        assert!(
            equivalent
                .equivalent_reason
                .unwrap_or_default()
                .contains("turn total")
        );
        let openai = with_api_equivalent(&attempt());
        assert_eq!(openai.api_equivalent_pico_usd, Some(None));
        assert_eq!(openai.equivalent_reason.as_deref(), Some(""));
    }
}
