//! Cost totals: the shapes the costs view leads with.
//!
//! Ported from `apps/server/src/costs/summary.ts`. Failed calls
//! whose cost is known are subtotalled separately; the rest of `failed_calls`
//! is unknown, not free.

use serde::Serialize;

use super::pricing::usd;
use super::{TokenCounts, UsageAttempt};

/// The token keys every total carries, in the view's order.
pub const TOKEN_KEYS: [&str; 4] = ["input", "cachedInput", "output", "reasoning"];

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct CostTotals {
    pub calls: usize,
    #[serde(rename = "pricedCalls")]
    pub priced_calls: usize,
    #[serde(rename = "unpricedCalls")]
    pub unpriced_calls: usize,
    #[serde(rename = "pendingCalls")]
    pub pending_calls: usize,
    #[serde(rename = "failedCalls")]
    pub failed_calls: usize,
    /// Failed calls whose cost is known; the rest of `failed_calls` is
    /// unknown, not free.
    #[serde(rename = "failedPricedCalls")]
    pub failed_priced_calls: usize,
    /// Failed calls with an API-equivalent estimate; the rest have none.
    #[serde(rename = "failedEquivalentCalls")]
    pub failed_equivalent_calls: usize,
    #[serde(rename = "costUsd")]
    pub cost_usd: String,
    #[serde(rename = "apiEquivalentUsd")]
    pub api_equivalent_usd: String,
    #[serde(rename = "failedCostUsd")]
    pub failed_cost_usd: String,
    #[serde(rename = "failedEquivalentUsd")]
    pub failed_equivalent_usd: String,
    #[serde(rename = "equivalentCalls")]
    pub equivalent_calls: usize,
    pub tokens: TokenTotals,
    #[serde(rename = "missingTokens")]
    pub missing_tokens: TokenMissing,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct TokenTotals {
    pub input: String,
    #[serde(rename = "cachedInput")]
    pub cached_input: String,
    pub output: String,
    pub reasoning: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct TokenMissing {
    pub input: usize,
    #[serde(rename = "cachedInput")]
    pub cached_input: usize,
    pub output: usize,
    pub reasoning: usize,
}

fn token_of(tokens: &TokenCounts, key: &str) -> Option<i64> {
    match key {
        "input" => tokens.input,
        "cachedInput" => tokens.cached_input,
        "output" => tokens.output,
        "reasoning" => tokens.reasoning,
        _ => None,
    }
}

/// `totals`.
#[must_use]
pub fn totals(attempts: &[UsageAttempt]) -> CostTotals {
    let mut result = CostTotals {
        calls: attempts.len(),
        cost_usd: String::new(),
        api_equivalent_usd: String::new(),
        failed_cost_usd: String::new(),
        failed_equivalent_usd: String::new(),
        ..CostTotals::default()
    };
    let mut cost = 0i128;
    let mut equivalent = 0i128;
    let mut failed_cost = 0i128;
    let mut failed_equivalent = 0i128;
    let mut tokens = [0i128; 4];
    for attempt in attempts {
        match &attempt.cost_pico_usd {
            None => result.unpriced_calls += 1,
            Some(pico) => {
                result.priced_calls += 1;
                cost += pico.parse::<i128>().unwrap_or(0);
            }
        }
        if let Some(Some(pico)) = &attempt.api_equivalent_pico_usd {
            result.equivalent_calls += 1;
            equivalent += pico.parse::<i128>().unwrap_or(0);
        }
        if attempt.status == super::AttemptStatus::Pending {
            result.pending_calls += 1;
        }
        if attempt.status == super::AttemptStatus::Failed {
            result.failed_calls += 1;
            // Unpriced failed calls are unknown, not zero:
            // `failed_priced_calls` stays below `failed_calls` so the partial
            // subtotal is never labeled a total.
            if let Some(pico) = &attempt.cost_pico_usd {
                result.failed_priced_calls += 1;
                failed_cost += pico.parse::<i128>().unwrap_or(0);
            }
            if let Some(Some(pico)) = &attempt.api_equivalent_pico_usd {
                result.failed_equivalent_calls += 1;
                failed_equivalent += pico.parse::<i128>().unwrap_or(0);
            }
        }
        for (index, key) in TOKEN_KEYS.iter().enumerate() {
            match token_of(&attempt.tokens, key) {
                Some(value) => tokens[index] += i128::from(value),
                None => match *key {
                    "input" => result.missing_tokens.input += 1,
                    "cachedInput" => result.missing_tokens.cached_input += 1,
                    "output" => result.missing_tokens.output += 1,
                    _ => result.missing_tokens.reasoning += 1,
                },
            }
        }
    }
    result.cost_usd = usd(&cost.to_string());
    result.api_equivalent_usd = usd(&equivalent.to_string());
    result.failed_cost_usd = usd(&failed_cost.to_string());
    result.failed_equivalent_usd = usd(&failed_equivalent.to_string());
    result.tokens = TokenTotals {
        input: tokens[0].to_string(),
        cached_input: tokens[1].to_string(),
        output: tokens[2].to_string(),
        reasoning: tokens[3].to_string(),
    };
    result
}

/// The split the costs view leads with: LLM spend beside embedding spend.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct KindTotals {
    pub inference: CostTotals,
    pub embedding: CostTotals,
}

#[must_use]
pub fn kind_totals(attempts: &[UsageAttempt]) -> KindTotals {
    KindTotals {
        inference: totals(
            &attempts
                .iter()
                .filter(|attempt| attempt.kind == super::AttemptKind::Inference)
                .cloned()
                .collect::<Vec<_>>(),
        ),
        embedding: totals(
            &attempts
                .iter()
                .filter(|attempt| attempt.kind == super::AttemptKind::Embedding)
                .cloned()
                .collect::<Vec<_>>(),
        ),
    }
}

/// One group's totals: the key, the whole set's totals, and the kind split.
#[derive(Clone, Debug, PartialEq)]
pub struct GroupTotals {
    pub key: String,
    pub totals: CostTotals,
    pub kinds: KindTotals,
}

/// `groupTotals`: groups in first-seen order (a JS `Map`).
#[must_use]
pub fn group_totals(
    attempts: &[UsageAttempt],
    key: impl Fn(&UsageAttempt) -> String,
) -> Vec<GroupTotals> {
    let mut order: Vec<String> = Vec::new();
    let mut groups: std::collections::BTreeMap<String, Vec<UsageAttempt>> =
        std::collections::BTreeMap::new();
    for attempt in attempts {
        let name = key(attempt);
        if !groups.contains_key(&name) {
            order.push(name.clone());
        }
        groups.entry(name).or_default().push(attempt.clone());
    }
    order
        .into_iter()
        .map(|name| {
            let group = groups.remove(&name).unwrap_or_default();
            GroupTotals {
                key: name,
                totals: totals(&group),
                kinds: kind_totals(&group),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::costs::{AttemptKind, AttemptProvider, AttemptStatus, UsageAttempt};

    fn attempt(id: &str, at: &str, overrides: impl FnOnce(&mut UsageAttempt)) -> UsageAttempt {
        let mut attempt = UsageAttempt {
            operation: None,
            stage: None,
            namespace: None,
            token_id: None,
            id: id.to_owned(),
            at: at.to_owned(),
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
                cached_input: Some(0),
                output: Some(500),
                ..TokenCounts::default()
            },
            raw_usage: None,
            cost_pico_usd: Some("1000".to_owned()),
            unpriced_reason: String::new(),
            rate_card: None,
            api_equivalent_pico_usd: Some(Some("1000".to_owned())),
            equivalent_rate_card: None,
            equivalent_reason: None,
        };
        overrides(&mut attempt);
        attempt
    }

    #[test]
    fn totals_separate_unknown_from_zero() {
        let attempts = vec![
            attempt("a", "2026-03-01T10:00:00.000Z", |_| {}),
            attempt("b", "2026-03-01T11:00:00.000Z", |attempt| {
                attempt.status = AttemptStatus::Failed;
                attempt.cost_pico_usd = None;
                attempt.api_equivalent_pico_usd = None;
                attempt.tokens = TokenCounts {
                    input: Some(10),
                    ..TokenCounts::default()
                };
            }),
            attempt("c", "2026-03-02T09:00:00.000Z", |attempt| {
                attempt.kind = AttemptKind::Embedding;
                attempt.cost_pico_usd = Some("25".to_owned());
            }),
            attempt("d", "2026-03-02T10:00:00.000Z", |attempt| {
                attempt.status = AttemptStatus::Pending;
                attempt.cost_pico_usd = None;
                attempt.api_equivalent_pico_usd = None;
            }),
        ];
        let totals = totals(&attempts);
        assert_eq!(totals.calls, 4);
        assert_eq!(totals.priced_calls, 2);
        assert_eq!(
            totals.unpriced_calls, 2,
            "a pending attempt is unpriced too"
        );
        assert_eq!(totals.pending_calls, 1);
        assert_eq!(totals.failed_calls, 1);
        assert_eq!(totals.failed_priced_calls, 0, "unknown is not zero");
        assert_eq!(totals.tokens.input, "3010");
        assert_eq!(totals.missing_tokens.output, 1);
        let kinds = kind_totals(&attempts);
        assert_eq!(kinds.inference.calls, 3);
        assert_eq!(kinds.embedding.calls, 1);
        let groups = group_totals(&attempts, |attempt| attempt.kind_str().to_owned());
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].key, "inference");
    }

    impl UsageAttempt {
        fn kind_str(&self) -> &'static str {
            match self.kind {
                AttemptKind::Inference => "inference",
                AttemptKind::Embedding => "embedding",
            }
        }
    }
}
