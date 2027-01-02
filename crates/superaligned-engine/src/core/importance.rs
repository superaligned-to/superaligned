use crate::core::types::{ImportanceLevel, ImportanceScore};
use crate::core::vocab::Vocabulary;

struct Rule {
    terms: &'static [&'static str],
    prefixes: &'static [&'static str],
    delta: f64,
    why: &'static str,
}

const MAX_POSITIVE_BOOST: f64 = 0.20;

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
        delta: 0.08,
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
        delta: 0.05,
        why: "time-bound",
    },
    Rule {
        terms: &["never", "always", "must", "required", "mandatory"],
        prefixes: &[],
        delta: 0.08,
        why: "stated as a rule",
    },
    Rule {
        terms: &["production", "prod", "outage", "incident", "postmortem"],
        prefixes: &[],
        delta: 0.06,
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
        delta: 0.04,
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
    _tags: &[String],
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
    let mut positive_boost = 0.0_f64;
    for rule in &BOOST_RULES {
        if rule_matches(rule, &lower) {
            positive_boost += rule.delta;
            reasons.push(rule.why.to_owned());
        }
    }
    score += positive_boost.min(MAX_POSITIVE_BOOST);
    for rule in &DAMP_RULES {
        if rule_matches(rule, &lower) {
            score += rule.delta;
            reasons.push(rule.why.to_owned());
        }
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
        assert_eq!(score.score, 0.66, "0.5 + 0.08 security + 0.08 rule");
    }

    #[test]
    fn boosts_never_push_a_score_past_one() {
        let vocab = vocab_with("caveat", 1.0);
        let score = score_importance_in(
            "never expose the credential during the production migration, it is required",
            "caveat",
            &vocab,
            &["a".to_owned(), "b".to_owned(), "c".to_owned()],
        );
        assert_eq!(score.score, 1.0);
        assert_eq!(score.level, ImportanceLevel::Critical);
    }

    #[test]
    fn a_damp_cannot_push_a_score_below_zero() {
        let vocab = vocab_with("caveat", 0.0);
        let score = score_importance_in("maybe", "caveat", &vocab, &[]);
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
    fn the_category_weights_grade_like_the_table() {
        let decision = score_importance("we decided to ship", "decision", &[]);
        assert_eq!(decision.score, 0.45, "0.55 - 0.1 (very short)");
        assert_eq!(decision.level, ImportanceLevel::Medium);
        assert!(decision.reasons.contains(&"category decision".to_owned()));
        assert!(decision.reasons.contains(&"very short".to_owned()));
        for (category, expected, level) in [
            ("correction", 0.75, ImportanceLevel::High),
            ("gotcha", 0.7, ImportanceLevel::High),
            ("principle", 0.65, ImportanceLevel::High),
            ("decision", 0.55, ImportanceLevel::Medium),
            ("commitment", 0.5, ImportanceLevel::Medium),
            ("preference", 0.5, ImportanceLevel::Medium),
            ("procedure", 0.45, ImportanceLevel::Medium),
            ("relationship", 0.4, ImportanceLevel::Medium),
            ("skill", 0.38, ImportanceLevel::Medium),
            ("fact", 0.35, ImportanceLevel::Medium),
            ("moment", 0.3, ImportanceLevel::Low),
        ] {
            let scored = score_importance(LONG, category, &[]);
            assert_eq!(scored.score, expected, "{category}");
            assert_eq!(scored.level, level, "{category}");
        }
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
        assert_eq!(scored.score, 0.75, "0.55 + 0.20 capped boost");
        assert_eq!(scored.level, ImportanceLevel::High);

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
        assert_eq!(damped.score, 0.22);
        assert_eq!(damped.level, ImportanceLevel::Low);
    }

    #[test]
    fn routine_fact_with_incidental_keywords_stays_medium() {
        let tags = vec!["backend".to_owned(), "service".to_owned(), "api".to_owned()];

        let auth = score_importance(
            "The gateway service checks auth headers before forwarding requests.",
            "fact",
            &tags,
        );
        assert_eq!(auth.score, 0.43);
        assert_eq!(auth.level, ImportanceLevel::Medium);

        let prod = score_importance(
            "The production cluster runs in us-east-1 behind a load balancer.",
            "fact",
            &tags,
        );
        assert_eq!(prod.score, 0.41);
        assert_eq!(prod.level, ImportanceLevel::Medium);

        let always = score_importance(
            "The formatter always writes trailing commas in multiline lists.",
            "fact",
            &tags,
        );
        assert_eq!(always.score, 0.43);
        assert_eq!(always.level, ImportanceLevel::Medium);

        let combined = score_importance(
            "The production gateway always validates auth tokens before routing.",
            "fact",
            &tags,
        );
        assert_eq!(combined.score, 0.55);
        assert_eq!(combined.level, ImportanceLevel::Medium);
    }

    #[test]
    fn correction_and_principle_with_constraints_reach_high_and_critical() {
        let plain_correction = score_importance(
            "The primary database uses port 5433 rather than 5432 in local dev.",
            "correction",
            &[],
        );
        assert_eq!(plain_correction.score, 0.75);
        assert_eq!(plain_correction.level, ImportanceLevel::High);

        let ruled_correction = score_importance(
            "Never point integration tests at the production database instance.",
            "correction",
            &[],
        );
        assert_eq!(ruled_correction.score, 0.89);
        assert_eq!(ruled_correction.level, ImportanceLevel::Critical);

        let plain_principle = score_importance(
            "Prefer small focused commits that isolate one behavioral change.",
            "principle",
            &[],
        );
        assert_eq!(plain_principle.score, 0.65);
        assert_eq!(plain_principle.level, ImportanceLevel::High);

        let security_principle = score_importance(
            "Never log raw credential payloads or auth tokens in service traces.",
            "principle",
            &[],
        );
        assert_eq!(security_principle.score, 0.81);
        assert_eq!(security_principle.level, ImportanceLevel::Critical);

        let plain_decision = score_importance(
            "We chose PostgreSQL for graph storage over an embedded key-value store.",
            "decision",
            &[],
        );
        assert_eq!(plain_decision.score, 0.55);
        assert_eq!(plain_decision.level, ImportanceLevel::Medium);

        let security_decision = score_importance(
            "We chose short-lived OAuth tokens for service auth between workers.",
            "decision",
            &[],
        );
        assert_eq!(security_decision.score, 0.63);
        assert_eq!(security_decision.level, ImportanceLevel::High);
    }

    #[test]
    fn cumulative_positive_boosts_cap_at_point_two() {
        let content = "Never skip the security review during the production migration before the friday deadline.";
        let fact = score_importance(content, "fact", &[]);
        assert_eq!(fact.score, 0.55);
        assert_eq!(fact.level, ImportanceLevel::Medium);
        for reason in [
            "security-relevant",
            "time-bound",
            "stated as a rule",
            "production-relevant",
            "migration-relevant",
        ] {
            assert!(
                fact.reasons.contains(&reason.to_owned()),
                "missing reason {reason}: {:?}",
                fact.reasons
            );
        }

        let decision = score_importance(content, "decision", &[]);
        assert_eq!(decision.score, 0.75);
        assert_eq!(decision.level, ImportanceLevel::High);
    }

    #[test]
    fn tags_do_not_inflate_importance() {
        let content = "a fact with three tags and enough length to clear the short rule";
        let untagged = score_importance(content, "fact", &[]);
        let tagged = score_importance(
            content,
            "fact",
            &[
                "a".to_owned(),
                "b".to_owned(),
                "c".to_owned(),
                "d".to_owned(),
            ],
        );
        assert_eq!(tagged, untagged);
        assert_eq!(tagged.score, 0.35);
        assert!(!tagged.reasons.iter().any(|r| r == "richly tagged"));

        let short = score_importance(
            "short note",
            "fact",
            &["a".to_owned(), "b".to_owned(), "c".to_owned()],
        );
        assert_eq!(short.score, 0.25);
        assert_eq!(short.level, ImportanceLevel::Low);
        assert!(short.reasons.contains(&"very short".to_owned()));
    }

    #[test]
    fn representative_corpus_stays_below_fifteen_percent_high_and_critical() {
        let tags = vec!["work".to_owned(), "eng".to_owned(), "core".to_owned()];
        let mut entries: Vec<(&str, &str)> = Vec::new();

        for i in 0..30 {
            let text = match i % 5 {
                0 => "The workspace builds Rust crates using edition 2024 and Cargo resolver v3.",
                1 => "Recall queries combine vector similarity with graph traversal expansion.",
                2 => "The local CLI stores user profiles under the home configuration directory.",
                3 => "Each ontology revision is stored as bitemporal nodes and edges in Postgres.",
                _ => "Integration tests isolate schemas per test case to avoid cross-test state.",
            };
            entries.push(("fact", text));
        }
        for i in 0..15 {
            let text = match i % 5 {
                0 => "The gateway checks auth headers before proxying requests to backend workers.",
                1 => "Production telemetry exports latency histograms every thirty seconds.",
                2 => "The linter always enforces zero comments across Rust and TypeScript files.",
                3 => "Schema migration files are applied sequentially during service bootstrap.",
                _ => "The release train has a weekly cut deadline on Thursday afternoons.",
            };
            entries.push(("fact", text));
        }
        for i in 0..11 {
            let text = match i % 4 {
                0 => "Run cargo clippy with all targets enabled before preparing a commit.",
                1 => "Rebuild the local Docker image after modifying Postgres extension packages.",
                2 => "Verify production dashboards after rolling out a new engine container.",
                _ => "Test schema migration scripts against a scratch database before merging.",
            };
            entries.push(("procedure", text));
        }
        entries.push((
            "procedure",
            "Always rotate leaked auth credentials immediately during a production incident.",
        ));
        for i in 0..8 {
            let text = match i % 4 {
                0 => "We adopted Biome for TypeScript formatting and linting across the monorepo.",
                1 => "We kept ontology compilation deterministic without external network calls.",
                2 => "We migrated the configuration loader to reject unknown fields explicitly.",
                _ => "We split recall ranking weights into a dedicated configuration struct.",
            };
            entries.push(("decision", text));
        }
        entries.push((
            "decision",
            "We enforce permission checks on every graph read and write handler.",
        ));
        entries.push((
            "decision",
            "We run production backups hourly with point-in-time recovery enabled.",
        ));
        entries.push((
            "decision",
            "We require a postmortem document after any customer-facing outage.",
        ));
        entries.push((
            "decision",
            "We always validate ontology schemas before committing a revision bump.",
        ));
        for i in 0..10 {
            let text = match i % 5 {
                0 => "Completed the benchmark comparison across thirty-six thousand memories.",
                1 => "Paired with the infra team to review query plans on the recall endpoint.",
                2 => "Investigated a brief staging outage caused by a stalled worker container.",
                3 => "Shipped the ontology validator release and verified CLI round-trip output.",
                _ => "Reviewed pull requests for graph traversal stability and memory budgeting.",
            };
            entries.push(("moment", text));
        }
        for i in 0..8 {
            let text = match i % 4 {
                0 => "Prefer concise commit subjects that follow conventional commit prefixes.",
                1 => "Prefer explicit error returns over panicking unwrap calls in library code.",
                2 => "Always prefer small targeted diffs over broad opportunistic rewrites.",
                _ => "Prefer running targeted unit tests before kicking off the full CI suite.",
            };
            entries.push(("preference", text));
        }
        entries.push((
            "commitment",
            "Share the recall evaluation metrics with the core team after benchmarking.",
        ));
        entries.push((
            "commitment",
            "Publish the updated developer guide for custom ontology profiles this sprint.",
        ));
        entries.push((
            "commitment",
            "Follow up with design on the memory timeline layout during the next sync.",
        ));
        entries.push((
            "commitment",
            "Deliver the benchmark report for importance scoring by friday afternoon.",
        ));
        entries.push((
            "commitment",
            "Must finish the security permission audit before the release deadline.",
        ));
        entries.push((
            "relationship",
            "Elena leads the retrieval engineering team and owns the ranking roadmap.",
        ));
        entries.push((
            "relationship",
            "The CLI crate depends directly on superaligned-engine for local and remote commands.",
        ));
        entries.push((
            "relationship",
            "Marco collaborates with security engineering on production access reviews.",
        ));
        entries.push((
            "skill",
            "Deep familiarity with PostgreSQL query planning and GIN index tuning.",
        ));
        entries.push((
            "skill",
            "Experienced with Rust async runtime diagnostics and Tokio task profiling.",
        ));
        entries.push((
            "principle",
            "Keep core domain logic pure and free from storage or transport side effects.",
        ));
        entries.push((
            "principle",
            "Never commit raw secrets or auth credentials into git history or logs.",
        ));
        entries.push((
            "correction",
            "Never run destructive migrations directly against the production Postgres port.",
        ));

        assert_eq!(entries.len(), 100);

        let mut high_or_critical = 0usize;
        let mut critical = 0usize;
        for (category, content) in &entries {
            let scored = score_importance(content, category, &tags);
            if matches!(
                scored.level,
                ImportanceLevel::High | ImportanceLevel::Critical
            ) {
                high_or_critical += 1;
            }
            if scored.level == ImportanceLevel::Critical {
                critical += 1;
            }
        }

        assert!(
            high_or_critical > 0 && critical > 0,
            "expected non-zero high/critical differentiation, got high_or_critical={high_or_critical}, critical={critical}"
        );
        assert!(
            high_or_critical * 100 < entries.len() * 15,
            "expected < 15% high+critical share, got {high_or_critical}/{} ({}%)",
            entries.len(),
            high_or_critical * 100 / entries.len()
        );
        assert_eq!((high_or_critical, critical), (9, 2));
    }

    #[test]
    fn positive_boost_cap_applies_before_damp_rules() {
        let speculative = score_importance(
            "Maybe we will always require a security review during the production migration before the deadline.",
            "decision",
            &[],
        );
        assert_eq!(
            speculative.score, 0.55,
            "0.55 + min(0.31, 0.20) - 0.20 (not 0.55 + (0.31 - 0.20) = 0.66)"
        );
        assert_eq!(speculative.level, ImportanceLevel::Medium);
        assert!(speculative.reasons.contains(&"speculative".to_owned()));
        assert!(
            speculative
                .reasons
                .contains(&"security-relevant".to_owned())
        );

        let temporary = score_importance(
            "Maybe for now we always require a security review during the production migration before the deadline.",
            "decision",
            &[],
        );
        assert_eq!(
            temporary.score, 0.43,
            "0.55 + min(0.31, 0.20) - 0.20 - 0.12"
        );
        assert_eq!(temporary.level, ImportanceLevel::Medium);
        assert!(
            temporary
                .reasons
                .contains(&"explicitly temporary".to_owned())
        );
    }

    #[test]
    fn level_boundaries_match_exact_thresholds() {
        for (base, expected) in [
            (0.3499, ImportanceLevel::Low),
            (0.35, ImportanceLevel::Medium),
            (0.5999, ImportanceLevel::Medium),
            (0.60, ImportanceLevel::High),
            (0.7999, ImportanceLevel::High),
            (0.80, ImportanceLevel::Critical),
        ] {
            let vocab = vocab_with("probe", base);
            let scored = score_importance_in(LONG, "probe", &vocab, &[]);
            assert_eq!(scored.score, base);
            assert_eq!(scored.level, expected, "threshold at {base}");
        }

        let decision_below_high = score_importance(
            "We planned the storage schema migration for the upcoming sprint.",
            "decision",
            &[],
        );
        assert_eq!(decision_below_high.score, 0.59);
        assert_eq!(decision_below_high.level, ImportanceLevel::Medium);

        let decision_at_high = score_importance(
            "We chose to cut the release branch by friday afternoon.",
            "decision",
            &[],
        );
        assert_eq!(decision_at_high.score, 0.6);
        assert_eq!(decision_at_high.level, ImportanceLevel::High);

        let correction_below_critical = score_importance(
            "The schema migration tool runs from the workspace root directory.",
            "correction",
            &[],
        );
        assert_eq!(correction_below_critical.score, 0.79);
        assert_eq!(correction_below_critical.level, ImportanceLevel::High);

        let correction_at_critical = score_importance(
            "The release verification checklist is due by friday morning.",
            "correction",
            &[],
        );
        assert_eq!(correction_at_critical.score, 0.8);
        assert_eq!(correction_at_critical.level, ImportanceLevel::Critical);
    }
}
