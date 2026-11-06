//! The verified rate cards.
//!
//! Ported from `apps/server/src/costs/catalog.ts`. Exact model
//! IDs and standard text-token rates only; unsupported pricing stays unknown.
//! The source is the LiteLLM price table at the recorded revision, so a rate
//! can be audited back to its snapshot.

use super::{AttemptKind, LongContextRate, RateCard};

const SOURCE: &str = "https://github.com/BerriAI/litellm/blob/0f7d4dc13b493dd6bfe1d03346e309a6494b1711/model_prices_and_context_window.json";
const REVISION: &str = "0f7d4dc13b493dd6bfe1d03346e309a6494b1711";
const RETRIEVED_AT: &str = "2026-09-20T00:00:00.000Z";

fn card(
    model: &str,
    kind: AttemptKind,
    input: &str,
    output: &str,
    cached: Option<&str>,
    long_context: Option<LongContextRate>,
) -> RateCard {
    RateCard {
        model: model.to_owned(),
        kind,
        above_input_tokens: None,
        input_pico_usd: input.to_owned(),
        cached_input_pico_usd: cached.map(str::to_owned),
        output_pico_usd: output.to_owned(),
        source: SOURCE.to_owned(),
        revision: REVISION.to_owned(),
        retrieved_at: RETRIEVED_AT.to_owned(),
        long_context,
    }
}

fn long(above: i64, input: &str, cached: &str, output: &str) -> LongContextRate {
    LongContextRate {
        above_input_tokens: above,
        input_pico_usd: input.to_owned(),
        cached_input_pico_usd: cached.to_owned(),
        output_pico_usd: output.to_owned(),
    }
}

/// `RATE_CARDS`, in table order.
#[must_use]
pub fn rate_cards() -> Vec<RateCard> {
    use AttemptKind::{Embedding, Inference};
    vec![
        card(
            "gpt-5.5",
            Inference,
            "5000000",
            "30000000",
            Some("500000"),
            Some(long(272000, "10000000", "1000000", "45000000")),
        ),
        card(
            "gpt-5.5-2026-04-23",
            Inference,
            "5000000",
            "30000000",
            Some("500000"),
            Some(long(272000, "10000000", "1000000", "45000000")),
        ),
        card(
            "gpt-5.6-sol",
            Inference,
            "4000000",
            "20000000",
            Some("400000"),
            Some(long(272000, "8000000", "800000", "30000000")),
        ),
        card(
            "gpt-4.1",
            Inference,
            "2000000",
            "8000000",
            Some("500000"),
            None,
        ),
        card(
            "gpt-4.1-2025-04-14",
            Inference,
            "2000000",
            "8000000",
            Some("500000"),
            None,
        ),
        card(
            "gpt-4.1-mini",
            Inference,
            "400000",
            "1600000",
            Some("100000"),
            None,
        ),
        card(
            "gpt-4.1-mini-2025-04-14",
            Inference,
            "400000",
            "1600000",
            Some("100000"),
            None,
        ),
        card(
            "gpt-4o",
            Inference,
            "2500000",
            "10000000",
            Some("1250000"),
            None,
        ),
        card(
            "gpt-4o-2024-05-13",
            Inference,
            "5000000",
            "15000000",
            None,
            None,
        ),
        card(
            "gpt-4o-2024-08-06",
            Inference,
            "2500000",
            "10000000",
            Some("1250000"),
            None,
        ),
        card(
            "gpt-4o-2024-11-20",
            Inference,
            "2500000",
            "10000000",
            Some("1250000"),
            None,
        ),
        card(
            "gpt-4o-mini",
            Inference,
            "150000",
            "600000",
            Some("75000"),
            None,
        ),
        card(
            "gpt-4o-mini-2024-07-18",
            Inference,
            "150000",
            "600000",
            Some("75000"),
            None,
        ),
        card(
            "gpt-5-mini",
            Inference,
            "250000",
            "2000000",
            Some("25000"),
            None,
        ),
        card(
            "gpt-5-mini-2025-08-07",
            Inference,
            "250000",
            "2000000",
            Some("25000"),
            None,
        ),
        card(
            "gpt-5-nano",
            Inference,
            "50000",
            "400000",
            Some("5000"),
            None,
        ),
        card(
            "gpt-5-nano-2025-08-07",
            Inference,
            "50000",
            "400000",
            Some("5000"),
            None,
        ),
        card(
            "text-embedding-3-large",
            Embedding,
            "130000",
            "0",
            None,
            None,
        ),
        card(
            "text-embedding-3-small",
            Embedding,
            "20000",
            "0",
            None,
            None,
        ),
        card(
            "text-embedding-ada-002",
            Embedding,
            "100000",
            "0",
            None,
            None,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_card_carries_its_source_revision() {
        let cards = rate_cards();
        assert_eq!(cards.len(), 20);
        for card in &cards {
            assert_eq!(card.source, SOURCE);
            assert_eq!(card.revision, REVISION);
            assert_eq!(card.retrieved_at, RETRIEVED_AT);
            assert!(!card.input_pico_usd.is_empty());
        }
        assert_eq!(cards[0].model, "gpt-5.5");
        assert_eq!(
            cards.last().map(|card| card.model.as_str()),
            Some("text-embedding-ada-002")
        );
    }
}
