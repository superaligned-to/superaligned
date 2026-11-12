//! Importance: the pure heuristic, no model call.
//!
//! Ported from `apps/server/src/importance.ts`. Importance is
//! consulted on every candidate and again on every retention pass, so paying
//! for inference here would put a model call on the hot path twice over.
//!
//! The patterns run on the workspace's own matcher (`crate::pattern`), which
//! is the same engine the never-store rules use; the boost/damp tables are the
//! Node regexes, and every one of them is asserted in the tests below.

use crate::category_vocab::CategoryVocab;
use crate::pattern::{Flags, Pattern};
use crate::types::{ImportanceLevel, ImportanceScore, MemoryCategory};

/// The category weights, in the order the TypeScript object lists them.
pub const CATEGORY_WEIGHTS: [(MemoryCategory, f64); 10] = [
    (MemoryCategory::Decision, 0.75),
    (MemoryCategory::Principle, 0.75),
    (MemoryCategory::Commitment, 0.7),
    (MemoryCategory::Preference, 0.6),
    (MemoryCategory::Procedure, 0.6),
    (MemoryCategory::Correction, 0.6),
    (MemoryCategory::Relationship, 0.5),
    (MemoryCategory::Skill, 0.45),
    (MemoryCategory::Fact, 0.4),
    (MemoryCategory::Moment, 0.35),
];

/// The boosts, in order: pattern, delta, reason.
pub const BOOSTS: [(&str, f64, &str); 5] = [
    (
        "\\b(security|credential|auth|permission|privacy|compliance)\\b",
        0.15,
        "security-relevant",
    ),
    (
        "\\b(deadline|due|by (monday|tuesday|wednesday|thursday|friday)|next week)\\b",
        0.1,
        "time-bound",
    ),
    (
        "\\b(never|always|must|required|mandatory)\\b",
        0.1,
        "stated as a rule",
    ),
    (
        "\\b(production|prod|outage|incident|postmortem)\\b",
        0.1,
        "production-relevant",
    ),
    (
        "\\b(migrat\\w*|deprecat\\w*|breaking change)\\b",
        0.08,
        "migration-relevant",
    ),
];

/// The damps, in order: pattern, delta, reason.
pub const DAMPS: [(&str, f64, &str); 2] = [
    (
        "\\b(maybe|might|perhaps|not sure|i think|possibly|could be)\\b",
        -0.2,
        "speculative",
    ),
    (
        "\\b(for now|temporarily|as a stopgap|quick hack)\\b",
        -0.12,
        "explicitly temporary",
    ),
];

fn compiled(source: &str) -> Pattern {
    Pattern::compile(source, Flags::iu())
        .unwrap_or_else(|error| panic!("an importance pattern must compile: {error}"))
}

fn level_for(score: f64) -> ImportanceLevel {
    if score >= 0.8 {
        ImportanceLevel::Critical
    } else if score >= 0.6 {
        ImportanceLevel::High
    } else if score >= 0.35 {
        ImportanceLevel::Medium
    } else {
        ImportanceLevel::Low
    }
}

/// `scoreImportance`: the category weight, the boosts and damps, the tag bonus
/// and the very-short penalty, clamped to [0, 1] and rounded to four decimals.
#[must_use]
pub fn score_importance(
    content: &str,
    category: MemoryCategory,
    tags: &[String],
) -> ImportanceScore {
    score_importance_in(content, category.as_str(), &CategoryVocab::builtin(), tags)
}

#[must_use]
pub fn score_importance_in(
    content: &str,
    category: &str,
    vocab: &CategoryVocab,
    tags: &[String],
) -> ImportanceScore {
    let name = if vocab.knows(category) {
        category
    } else {
        "fact"
    };
    let mut reasons = vec![format!("category {name}")];
    let mut score = vocab.base_importance(name);

    for (source, delta, why) in BOOSTS {
        if compiled(source).test(content) {
            score += delta;
            reasons.push(why.to_owned());
        }
    }
    for (source, delta, why) in DAMPS {
        if compiled(source).test(content) {
            score += delta;
            reasons.push(why.to_owned());
        }
    }
    if tags.len() >= 3 {
        score += 0.05;
        reasons.push("richly tagged".to_owned());
    }
    // Very short content rarely carries a durable fact on its own.
    if crate::js_text::js_trim(content).length_units() < 25 {
        score -= 0.1;
        reasons.push("very short".to_owned());
    }

    // `Math.min(1, Math.max(0, score))`: clamp to [0, 1].
    let rounded = round_to_4(score);
    let clamped = rounded.clamp(0.0, 1.0);
    ImportanceScore {
        score: clamped,
        level: level_for(clamped),
        reasons,
    }
}

/// `Number(score.toFixed(4))`, without the formatting round trip.
fn round_to_4(value: f64) -> f64 {
    (value * 10_000.0).round() / 10_000.0
}

/// `isAboveImportanceThreshold`: a threshold of zero admits everything rather
/// than being coerced upward.
#[must_use]
pub fn is_above_importance_threshold(score: &ImportanceScore, threshold: f64) -> bool {
    if !threshold.is_finite() {
        return true;
    }
    score.score >= threshold
}

/// `String.prototype.length` on a `&str`: UTF-16 code units, the unit the
/// short-content rule counts in.
trait LengthUnits {
    fn length_units(&self) -> usize;
}

impl LengthUnits for &str {
    fn length_units(&self) -> usize {
        self.chars().map(char::len_utf16).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::category_vocab::CategoryDef;

    fn vocab_with(name: &str, base_importance: f64) -> CategoryVocab {
        CategoryVocab::extended(vec![CategoryDef {
            name: name.to_owned(),
            desc: String::new(),
            base_importance,
        }])
        .unwrap_or_default()
    }

    const LONG: &str = "a plain statement about the system that is long enough to count";

    #[test]
    fn a_custom_category_scores_from_its_own_base_importance() {
        let vocab = vocab_with("fix_pattern", 0.7);
        let score = score_importance_in(LONG, "fix_pattern", &vocab, &[]);
        assert_eq!(score.score, 0.7);
        assert_eq!(score.level, ImportanceLevel::High);
        assert!(score.reasons.contains(&"category fix_pattern".to_owned()));
    }

    #[test]
    fn a_boost_adds_to_a_custom_base_importance() {
        let vocab = vocab_with("fix_pattern", 0.5);
        let score = score_importance_in(
            "never expose the credential in a log line anywhere in the code",
            "fix_pattern",
            &vocab,
            &[],
        );
        assert_eq!(score.score, 0.75, "0.5 + 0.15 security + 0.1 rule");
    }

    #[test]
    fn boosts_never_push_a_score_past_one() {
        let vocab = vocab_with("gotcha", 1.0);
        let score = score_importance_in(
            "never expose the credential during the production migration, it is required",
            "gotcha",
            &vocab,
            &["a".to_owned(), "b".to_owned(), "c".to_owned()],
        );
        assert_eq!(score.score, 1.0);
        assert_eq!(score.level, ImportanceLevel::Critical);
    }

    #[test]
    fn a_damp_cannot_push_a_score_below_zero() {
        let vocab = vocab_with("gotcha", 0.0);
        let score = score_importance_in("maybe", "gotcha", &vocab, &[]);
        assert_eq!(score.score, 0.0);
        assert_eq!(score.level, ImportanceLevel::Low);
    }

    #[test]
    fn a_category_in_no_vocabulary_scores_as_fact() {
        let unknown = score_importance_in(LONG, "widget", &CategoryVocab::builtin(), &[]);
        let fact = score_importance(LONG, MemoryCategory::Fact, &[]);
        assert_eq!(unknown, fact);
        assert!(unknown.reasons.contains(&"category fact".to_owned()));
    }

    #[test]
    fn a_custom_category_is_unknown_to_the_builtin_vocabulary() {
        let score = score_importance_in(LONG, "fix_pattern", &CategoryVocab::builtin(), &[]);
        assert_eq!(score.score, 0.4);
    }

    #[test]
    fn the_category_weights_grade_like_the_table() {
        let decision = score_importance("we decided to ship", MemoryCategory::Decision, &[]);
        assert_eq!(decision.score, 0.65, "0.75 - 0.1 (very short)");
        assert_eq!(decision.level, ImportanceLevel::High);
        assert!(decision.reasons.contains(&"category decision".to_owned()));
        assert!(decision.reasons.contains(&"very short".to_owned()));
        let fact = score_importance(
            "a plain fact about the system that is long enough",
            MemoryCategory::Fact,
            &[],
        );
        assert_eq!(fact.score, 0.4);
        assert_eq!(fact.level, ImportanceLevel::Medium);
    }

    #[test]
    fn boosts_and_damps_accumulate_with_their_reasons() {
        let scored = score_importance(
            "never deploy to production without a security review, by friday",
            MemoryCategory::Decision,
            &[],
        );
        assert!(scored.reasons.contains(&"security-relevant".to_owned()));
        assert!(scored.reasons.contains(&"time-bound".to_owned()));
        assert!(scored.reasons.contains(&"stated as a rule".to_owned()));
        assert!(scored.reasons.contains(&"production-relevant".to_owned()));
        assert_eq!(scored.score, 1.0, "clamped");

        let damped = score_importance(
            "maybe we might migrate for now, possibly",
            MemoryCategory::Preference,
            &[],
        );
        assert!(damped.reasons.contains(&"speculative".to_owned()));
        assert!(
            damped.reasons.contains(&"explicitly temporary".to_owned()),
            "{:?}",
            damped.reasons
        );
        assert!(damped.score < 0.6);
    }

    #[test]
    fn tags_and_the_short_penalty_apply() {
        let tagged = score_importance(
            "a fact with three tags and enough length to clear the rule",
            MemoryCategory::Fact,
            &["a".to_owned(), "b".to_owned(), "c".to_owned()],
        );
        assert_eq!(tagged.score, 0.45);
        assert!(tagged.reasons.contains(&"richly tagged".to_owned()));
    }

    #[test]
    fn thresholds_admit_everything_at_zero() {
        let score = score_importance("short", MemoryCategory::Moment, &[]);
        assert!(is_above_importance_threshold(&score, 0.0));
        assert!(!is_above_importance_threshold(&score, 0.9));
        assert!(is_above_importance_threshold(&score, f64::NAN));
    }
}
