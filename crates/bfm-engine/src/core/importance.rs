use crate::core::types::{ImportanceLevel, ImportanceScore};
use crate::core::vocab::Vocabulary;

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
        "\\b(migrat\\w*|deprecate[ds]?|deprecating|deprecation|breaking change)\\b",
        0.08,
        "migration-relevant",
    ),
];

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

struct Rule {
    terms: &'static [&'static str],
    prefixes: &'static [&'static str],
    delta: f64,
    why: &'static str,
}

const BOOST_RULES: [Rule; 5] = [
    Rule {
        terms: &[
            "security",
            "credential",
            "auth",
            "permission",
            "privacy",
            "compliance",
        ],
        prefixes: &[],
        delta: 0.15,
        why: "security-relevant",
    },
    Rule {
        terms: &[
            "deadline",
            "due",
            "by monday",
            "by tuesday",
            "by wednesday",
            "by thursday",
            "by friday",
            "next week",
        ],
        prefixes: &[],
        delta: 0.1,
        why: "time-bound",
    },
    Rule {
        terms: &["never", "always", "must", "required", "mandatory"],
        prefixes: &[],
        delta: 0.1,
        why: "stated as a rule",
    },
    Rule {
        terms: &["production", "prod", "outage", "incident", "postmortem"],
        prefixes: &[],
        delta: 0.1,
        why: "production-relevant",
    },
    Rule {
        terms: &[
            "deprecate",
            "deprecated",
            "deprecates",
            "deprecating",
            "deprecation",
            "breaking change",
        ],
        prefixes: &["migrat"],
        delta: 0.08,
        why: "migration-relevant",
    },
];

const DAMP_RULES: [Rule; 2] = [
    Rule {
        terms: &[
            "maybe", "might", "perhaps", "not sure", "i think", "possibly", "could be",
        ],
        prefixes: &[],
        delta: -0.2,
        why: "speculative",
    },
    Rule {
        terms: &["for now", "temporarily", "as a stopgap", "quick hack"],
        prefixes: &[],
        delta: -0.12,
        why: "explicitly temporary",
    },
];

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn has_bounded(lower: &str, needle: &str, prefix_word: bool) -> bool {
    let mut offset = 0;
    while let Some(rel) = lower[offset..].find(needle) {
        let start = offset + rel;
        let end = start + needle.len();
        let before_ok = lower[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !is_word_char(c));
        let after_ok = prefix_word || lower[end..].chars().next().is_none_or(|c| !is_word_char(c));
        if before_ok && after_ok {
            return true;
        }
        offset = start + 1;
        while offset < lower.len() && !lower.is_char_boundary(offset) {
            offset += 1;
        }
    }
    false
}

fn rule_matches(rule: &Rule, lower: &str) -> bool {
    rule.terms.iter().any(|t| has_bounded(lower, t, false))
        || rule.prefixes.iter().any(|p| has_bounded(lower, p, true))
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

#[must_use]
pub fn score_importance_in(
    content: &str,
    category: &str,
    vocab: &Vocabulary,
    tags: &[String],
) -> ImportanceScore {
    let name = if vocab.accepts_category(category) {
        category
    } else {
        vocab.fallback()
    };
    let mut reasons = Vec::new();
    if !name.is_empty() {
        reasons.push(format!("category {name}"));
    }
    let mut score = vocab.base_importance(name);

    let lower = content.to_ascii_lowercase();
    for rule in &BOOST_RULES {
        if rule_matches(rule, &lower) {
            score += rule.delta;
            reasons.push(rule.why.to_owned());
        }
    }
    for rule in &DAMP_RULES {
        if rule_matches(rule, &lower) {
            score += rule.delta;
            reasons.push(rule.why.to_owned());
        }
    }
    if tags.len() >= 3 {
        score += 0.05;
        reasons.push("richly tagged".to_owned());
    }
    if content.trim().chars().count() < 25 {
        score -= 0.1;
        reasons.push("very short".to_owned());
    }

    let rounded = round_to_4(score);
    let clamped = rounded.clamp(0.0, 1.0);
    ImportanceScore {
        score: clamped,
        level: level_for(clamped),
        reasons,
    }
}

fn round_to_4(value: f64) -> f64 {
    (value * 10_000.0).round() / 10_000.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::vocab::{defaults, extended};

    fn score_importance(content: &str, category: &str, tags: &[String]) -> ImportanceScore {
        score_importance_in(content, category, &defaults(), tags)
    }

    fn vocab_with(name: &str, base_importance: f64) -> Vocabulary {
        extended(&[(name, base_importance)], &[], &[])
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
        let unknown = score_importance_in(LONG, "widget", &defaults(), &[]);
        let fact = score_importance(LONG, "fact", &[]);
        assert_eq!(unknown, fact);
        assert!(unknown.reasons.contains(&"category fact".to_owned()));
    }

    #[test]
    fn a_custom_category_is_unknown_to_the_builtin_vocabulary() {
        let score = score_importance_in(LONG, "fix_pattern", &defaults(), &[]);
        assert_eq!(score.score, 0.4);
    }

    #[test]
    fn the_category_weights_grade_like_the_table() {
        let decision = score_importance("we decided to ship", "decision", &[]);
        assert_eq!(decision.score, 0.65, "0.75 - 0.1 (very short)");
        assert_eq!(decision.level, ImportanceLevel::High);
        assert!(decision.reasons.contains(&"category decision".to_owned()));
        assert!(decision.reasons.contains(&"very short".to_owned()));
        let fact = score_importance(
            "a plain fact about the system that is long enough",
            "fact",
            &[],
        );
        assert_eq!(fact.score, 0.4);
        assert_eq!(fact.level, ImportanceLevel::Medium);
    }

    #[test]
    fn boosts_and_damps_accumulate_with_their_reasons() {
        let scored = score_importance(
            "never deploy to production without a security review, by friday",
            "decision",
            &[],
        );
        assert!(scored.reasons.contains(&"security-relevant".to_owned()));
        assert!(scored.reasons.contains(&"time-bound".to_owned()));
        assert!(scored.reasons.contains(&"stated as a rule".to_owned()));
        assert!(scored.reasons.contains(&"production-relevant".to_owned()));
        assert_eq!(scored.score, 1.0, "clamped");

        let damped = score_importance(
            "maybe we might migrate for now, possibly",
            "preference",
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
            "fact",
            &["a".to_owned(), "b".to_owned(), "c".to_owned()],
        );
        assert_eq!(tagged.score, 0.45);
        assert!(tagged.reasons.contains(&"richly tagged".to_owned()));
    }
}
