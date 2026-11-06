//! Fixtures in, scores out (ported from `apps/server/src/quality-eval.ts`).
//!
//! `tests/parity/recall_floors.rs` is the regression gate: it re-runs a fixed
//! corpus and fails when recall gets worse. This module measures labelled
//! quality instead — did extraction find the facts a fixture says are there, did
//! the judge agree with the keep/reject labels, did recall rank the labelled
//! answers. It is pure on purpose: no clock, no storage, no model, so the same
//! numbers can be computed in tests, in the scripts under `scripts/`, and in a
//! review.
//!
//! This module owns the scoring math. The fixture loader (`parseFixtures`, which
//! validates a whole `fixtures.json` and names the wrong path) belongs to the
//! eval scripts that read such files, not to this module.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::js_text::{js_to_lowercase, split_on_non_word};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QualityEvalError {
    pub message: String,
}

impl QualityEvalError {
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl std::fmt::Display for QualityEvalError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for QualityEvalError {}

/// The subset of a fact the scorers read. `subject` is absent until the
/// extraction populates it everywhere; absent means unknown, never a synonym
/// for `world`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScorableFact {
    pub content: String,
    pub category: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
}

impl ScorableFact {
    #[must_use]
    pub fn new(content: impl Into<String>, category: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            category: category.into(),
            subject: None,
        }
    }

    #[must_use]
    pub fn with_subject(mut self, subject: impl Into<String>) -> Self {
        self.subject = Some(subject.into());
        self
    }
}

/// Two facts whose smaller token set shares at least this much are a rewording.
pub const MATCH_THRESHOLD: f64 = 0.5;

/// `text.toLowerCase().replace(/[^\p{L}\p{N}]+/gu, " ").split(" ")` with the
/// empty runs dropped: the unique tokens, case-folded.
fn token_set(text: &str) -> BTreeSet<String> {
    let lowered = js_to_lowercase(text);
    split_on_non_word(&lowered)
        .into_iter()
        .map(str::to_owned)
        .collect()
}

/// Overlap coefficient rather than Jaccard: a model that answers with a shorter
/// paraphrase of the expected claim should still match. The cost is that two
/// facts sharing a boilerplate opening can collide, which the greedy one-to-one
/// assignment below limits.
#[must_use]
pub fn content_similarity(expected: &str, actual: &str) -> f64 {
    let a = token_set(expected);
    let b = token_set(actual);
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let shared = a.iter().filter(|token| b.contains(*token)).count();
    shared as f64 / a.len().min(b.len()) as f64
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Match {
    pub expected: usize,
    pub actual: usize,
}

/// The greedy one-to-one assignment: candidates sorted by score descending,
/// then by the expected index, then the actual index.
#[must_use]
pub fn match_facts(
    expected: &[ScorableFact],
    actual: &[ScorableFact],
    threshold: f64,
) -> Vec<Match> {
    let mut candidates: Vec<(usize, usize, f64)> = Vec::new();
    for (e, expected_fact) in expected.iter().enumerate() {
        for (a, actual_fact) in actual.iter().enumerate() {
            let score = content_similarity(&expected_fact.content, &actual_fact.content);
            if score >= threshold {
                candidates.push((e, a, score));
            }
        }
    }
    candidates.sort_by(|x, y| {
        y.2.partial_cmp(&x.2)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| x.0.cmp(&y.0))
            .then_with(|| x.1.cmp(&y.1))
    });

    let mut used_expected: BTreeSet<usize> = BTreeSet::new();
    let mut used_actual: BTreeSet<usize> = BTreeSet::new();
    let mut matches: Vec<Match> = Vec::new();
    for (e, a, _) in candidates {
        if used_expected.contains(&e) || used_actual.contains(&a) {
            continue;
        }
        used_expected.insert(e);
        used_actual.insert(a);
        matches.push(Match {
            expected: e,
            actual: a,
        });
    }
    matches
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtractionScore {
    pub expected: usize,
    pub extracted: usize,
    pub matched: usize,
    /// Matched facts over extracted facts. An empty extraction scores zero.
    pub precision: f64,
    /// Matched facts over expected facts.
    pub recall: f64,
    pub f1: f64,
    /// Of the content matches, how many also agree on category.
    pub category_accuracy: f64,
    /// Of the matches whose expected fact declares a subject, how many agree.
    pub subject_accuracy: f64,
    /// Matches over which subject accuracy is computed.
    pub subject_labelled: usize,
    /// Labelled matches where the extraction carried no subject at all.
    pub subject_missing: usize,
    /// Labelled matches where the subject was present but wrong.
    pub subject_mismatches: usize,
    /// Expected contents with no match, for reading a score that dropped.
    pub missed: Vec<String>,
    /// Extracted contents with no expected fact behind them.
    pub extra: Vec<String>,
}

/// Scores one extraction run. Content decides precision and recall; category and
/// subject are reported separately so a wording win cannot hide an attribution
/// loss. Empty extraction is defined as zero everywhere rather than the NaN that
/// division by zero would produce.
#[must_use]
pub fn score_extraction(
    expected: &[ScorableFact],
    actual: &[ScorableFact],
    threshold: f64,
) -> ExtractionScore {
    let matches = match_facts(expected, actual, threshold);
    let matched = matches.len();

    let precision = if actual.is_empty() {
        0.0
    } else {
        matched as f64 / actual.len() as f64
    };
    let recall = if actual.is_empty() {
        0.0
    } else if expected.is_empty() {
        1.0
    } else {
        matched as f64 / expected.len() as f64
    };
    let f1 = if precision + recall == 0.0 {
        0.0
    } else {
        (2.0 * precision * recall) / (precision + recall)
    };

    let mut category_correct = 0usize;
    let mut subject_labelled = 0usize;
    let mut subject_correct = 0usize;
    let mut subject_missing = 0usize;
    let mut matched_expected: BTreeSet<usize> = BTreeSet::new();
    let mut matched_actual: BTreeSet<usize> = BTreeSet::new();
    for pair in &matches {
        matched_expected.insert(pair.expected);
        matched_actual.insert(pair.actual);
        let (Some(expected_fact), Some(actual_fact)) =
            (expected.get(pair.expected), actual.get(pair.actual))
        else {
            continue;
        };
        if expected_fact.category == actual_fact.category {
            category_correct += 1;
        }
        let Some(expected_subject) = &expected_fact.subject else {
            continue;
        };
        subject_labelled += 1;
        match &actual_fact.subject {
            None => subject_missing += 1,
            Some(actual_subject) if actual_subject == expected_subject => subject_correct += 1,
            Some(_) => {}
        }
    }

    ExtractionScore {
        expected: expected.len(),
        extracted: actual.len(),
        matched,
        precision,
        recall,
        f1,
        category_accuracy: if matched == 0 {
            0.0
        } else {
            category_correct as f64 / matched as f64
        },
        subject_accuracy: if subject_labelled == 0 {
            0.0
        } else {
            subject_correct as f64 / subject_labelled as f64
        },
        subject_labelled,
        subject_missing,
        subject_mismatches: subject_labelled - subject_correct,
        missed: expected
            .iter()
            .enumerate()
            .filter(|(index, _)| !matched_expected.contains(index))
            .map(|(_, fact)| fact.content.clone())
            .collect(),
        extra: actual
            .iter()
            .enumerate()
            .filter(|(index, _)| !matched_actual.contains(index))
            .map(|(_, fact)| fact.content.clone())
            .collect(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JudgeLabel {
    pub id: String,
    /// The label a human gave: keep means worth storing long-term.
    pub keep: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JudgePrediction {
    pub id: String,
    pub keep: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JudgeScore {
    pub total: usize,
    pub predicted: usize,
    pub agreed: usize,
    /// Agreed over labelled total; zero when there are no labels.
    pub agreement: f64,
    /// Expected reject, predicted keep.
    pub false_keeps: usize,
    /// Expected keep, predicted reject.
    pub false_rejects: usize,
    /// Labels the judge never answered for; counted against agreement.
    pub missing: usize,
    /// Predictions with no label; ignored by agreement.
    pub unexpected: usize,
}

#[must_use]
pub fn score_judge(labels: &[JudgeLabel], predictions: &[JudgePrediction]) -> JudgeScore {
    let by_id: BTreeMap<&str, &JudgePrediction> = predictions
        .iter()
        .map(|prediction| (prediction.id.as_str(), prediction))
        .collect();
    let mut agreed = 0usize;
    let mut false_keeps = 0usize;
    let mut false_rejects = 0usize;
    let mut missing = 0usize;
    for label in labels {
        let Some(prediction) = by_id.get(label.id.as_str()) else {
            missing += 1;
            continue;
        };
        if prediction.keep == label.keep {
            agreed += 1;
        } else if prediction.keep {
            false_keeps += 1;
        } else {
            false_rejects += 1;
        }
    }
    let label_ids: BTreeSet<&str> = labels.iter().map(|label| label.id.as_str()).collect();
    JudgeScore {
        total: labels.len(),
        predicted: predictions.len(),
        agreed,
        agreement: if labels.is_empty() {
            0.0
        } else {
            agreed as f64 / labels.len() as f64
        },
        false_keeps,
        false_rejects,
        missing,
        unexpected: predictions
            .iter()
            .filter(|prediction| !label_ids.contains(prediction.id.as_str()))
            .count(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecallQuery {
    pub query: String,
    pub expected_ids: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecallQueryScore {
    pub query: String,
    pub hit: bool,
    /// 1-based rank of the first expected id inside the top k; 0 when absent.
    pub rank: usize,
    pub reciprocal_rank: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecallScore {
    pub queries: usize,
    pub k: usize,
    pub hits: usize,
    /// Queries with at least one expected id in the top k, over all queries.
    pub recall_at_k: f64,
    /// Mean reciprocal rank of the first expected id inside the top k.
    pub mrr: f64,
    pub misses: Vec<String>,
    pub per_query: Vec<RecallQueryScore>,
}

/// Scores ranked id lists already aligned by index with `queries`. Ranks are
/// capped at k so recall@k and MRR describe the same window; the ranked lists
/// themselves are the recall engine's own output, however long.
pub fn score_recall(
    queries: &[RecallQuery],
    ranked_per_query: &[Vec<String>],
    k: i64,
) -> Result<RecallScore, QualityEvalError> {
    if k < 1 {
        return Err(QualityEvalError::new(format!(
            "k must be a positive integer, got {k}"
        )));
    }
    if ranked_per_query.len() != queries.len() {
        return Err(QualityEvalError::new(format!(
            "expected {} ranked lists, got {}",
            queries.len(),
            ranked_per_query.len()
        )));
    }

    let mut per_query: Vec<RecallQueryScore> = Vec::new();
    for (query, ranked) in queries.iter().zip(ranked_per_query.iter()) {
        let top = ranked.iter().take(k as usize);
        let expected: BTreeSet<&str> = query.expected_ids.iter().map(String::as_str).collect();
        let rank = top
            .enumerate()
            .find(|(_, id)| expected.contains(id.as_str()))
            .map_or(0, |(index, _)| index + 1);
        per_query.push(RecallQueryScore {
            query: query.query.clone(),
            hit: rank > 0,
            rank,
            reciprocal_rank: if rank == 0 { 0.0 } else { 1.0 / rank as f64 },
        });
    }
    let hits = per_query.iter().filter(|scored| scored.hit).count();
    let queries_count = queries.len();
    Ok(RecallScore {
        queries: queries_count,
        k: k as usize,
        hits,
        recall_at_k: if queries_count == 0 {
            0.0
        } else {
            hits as f64 / queries_count as f64
        },
        mrr: if queries_count == 0 {
            0.0
        } else {
            per_query
                .iter()
                .map(|scored| scored.reciprocal_rank)
                .sum::<f64>()
                / queries_count as f64
        },
        misses: per_query
            .iter()
            .filter(|scored| !scored.hit)
            .map(|scored| scored.query.clone())
            .collect(),
        per_query,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fact(content: &str, category: &str) -> ScorableFact {
        ScorableFact::new(content, category)
    }

    #[test]
    fn a_perfect_extraction_scores_one_on_content_category_and_subject() {
        let expected =
            vec![fact("the staging cluster serves on port 3000", "fact").with_subject("world")];
        let actual =
            vec![fact("the staging cluster serves on port 3000", "fact").with_subject("world")];
        let score = score_extraction(&expected, &actual, MATCH_THRESHOLD);
        assert_eq!(score.matched, 1);
        assert_eq!(score.precision, 1.0);
        assert_eq!(score.recall, 1.0);
        assert_eq!(score.f1, 1.0);
        assert_eq!(score.category_accuracy, 1.0);
        assert_eq!(score.subject_accuracy, 1.0);
        assert!(score.missed.is_empty() && score.extra.is_empty());
    }

    #[test]
    fn an_empty_extraction_scores_zero_rather_than_nan() {
        let expected = vec![fact("something", "fact")];
        let score = score_extraction(&expected, &[], MATCH_THRESHOLD);
        assert_eq!(score.precision, 0.0);
        assert_eq!(score.recall, 0.0);
        assert_eq!(score.f1, 0.0);
        assert_eq!(score.category_accuracy, 0.0);
        assert_eq!(score.missed, ["something"]);
    }

    #[test]
    fn empty_expected_and_empty_actual_are_both_zero_never_a_vacuous_one() {
        let score = score_extraction(&[], &[], MATCH_THRESHOLD);
        assert_eq!(score.precision, 0.0);
        assert_eq!(score.recall, 0.0);
        assert_eq!(score.f1, 0.0);
    }

    #[test]
    fn a_subject_mismatch_is_counted_separately_from_a_content_match() {
        let expected = vec![fact("the office is in Lisbon", "fact").with_subject("user")];
        let actual = vec![fact("the office is in Lisbon", "fact").with_subject("world")];
        let score = score_extraction(&expected, &actual, MATCH_THRESHOLD);
        assert_eq!(score.matched, 1);
        assert_eq!(score.category_accuracy, 1.0);
        assert_eq!(score.subject_labelled, 1);
        assert_eq!(score.subject_accuracy, 0.0);
        assert_eq!(score.subject_mismatches, 1);
        assert_eq!(score.subject_missing, 0);
    }

    #[test]
    fn a_missing_subject_counts_against_labelled_facts_and_is_tracked_on_its_own() {
        let expected = vec![fact("the office is in Lisbon", "fact").with_subject("user")];
        let actual = vec![fact("the office is in Lisbon", "fact")];
        let score = score_extraction(&expected, &actual, MATCH_THRESHOLD);
        assert_eq!(score.subject_labelled, 1);
        assert_eq!(score.subject_missing, 1);
        assert_eq!(score.subject_accuracy, 0.0);
        assert_eq!(score.subject_mismatches, 1);
    }

    #[test]
    fn an_unlabelled_fact_contributes_nothing_to_subject_accuracy() {
        let expected = vec![fact("no label here", "fact")];
        let actual = vec![fact("no label here", "fact").with_subject("world")];
        let score = score_extraction(&expected, &actual, MATCH_THRESHOLD);
        assert_eq!(score.subject_labelled, 0);
        assert_eq!(score.subject_accuracy, 0.0);
        assert_eq!(score.subject_mismatches, 0);
    }

    #[test]
    fn an_extra_extraction_lowers_precision_and_is_listed() {
        let expected = vec![fact("the deploy cadence is weekly", "fact")];
        let actual = vec![
            fact("the deploy cadence is weekly", "fact"),
            fact("lunch is at noon", "moment"),
        ];
        let score = score_extraction(&expected, &actual, MATCH_THRESHOLD);
        assert_eq!(score.matched, 1);
        assert!((score.precision - 0.5).abs() < 1e-12);
        assert_eq!(score.recall, 1.0);
        assert_eq!(score.extra, ["lunch is at noon"]);
    }

    #[test]
    fn a_shorter_paraphrase_still_matches_on_token_overlap() {
        assert!(
            content_similarity(
                "the staging cluster serves HTTP on port 3000",
                "staging serves HTTP on port 3000"
            ) >= MATCH_THRESHOLD
        );
        assert_eq!(content_similarity("alpha beta", "gamma delta"), 0.0);
        assert_eq!(content_similarity("", "anything"), 0.0);
        assert_eq!(content_similarity("anything", ""), 0.0);
    }

    #[test]
    fn the_match_assignment_is_greedy_one_to_one_by_descending_score() {
        let expected = vec![fact("the api gateway terminates tls", "fact")];
        let actual = vec![
            // Overlap coefficient: a partial rewording scores below one, so
            // the greedy pass has a preference to exercise.
            fact("the api gateway terminates ssl", "fact"),
            fact("the api gateway terminates tls", "fact"),
        ];
        assert!(content_similarity(&expected[0].content, &actual[0].content) < 1.0);
        let matches = match_facts(&expected, &actual, MATCH_THRESHOLD);
        assert_eq!(matches.len(), 1, "one expected fact claims one actual fact");
        assert_eq!(
            matches[0].actual, 1,
            "the better match wins, not the earlier one"
        );
    }

    fn label(id: &str, keep: bool) -> JudgeLabel {
        JudgeLabel {
            id: id.to_owned(),
            keep,
        }
    }

    fn prediction(id: &str, keep: bool) -> JudgePrediction {
        JudgePrediction {
            id: id.to_owned(),
            keep,
        }
    }

    #[test]
    fn judge_agreement_separates_false_keeps_false_rejects_and_missing_answers() {
        let labels = vec![
            label("a", true),
            label("b", false),
            label("c", true),
            label("d", false),
            label("e", true),
        ];
        let predictions = vec![
            prediction("a", true),
            prediction("b", true),
            prediction("c", false),
            prediction("unlabelled", true),
        ];
        let score = score_judge(&labels, &predictions);
        assert_eq!(score.total, 5);
        assert_eq!(score.predicted, 4);
        assert_eq!(score.agreed, 1);
        assert_eq!(score.false_keeps, 1);
        assert_eq!(score.false_rejects, 1);
        assert_eq!(score.missing, 2);
        assert_eq!(score.unexpected, 1);
        assert!((score.agreement - 0.2).abs() < 1e-12);
    }

    #[test]
    fn judge_agreement_with_no_labels_is_zero_not_nan() {
        let score = score_judge(&[], &[prediction("a", true)]);
        assert_eq!(score.total, 0);
        assert_eq!(score.agreed, 0);
        assert_eq!(score.agreement, 0.0);
        assert_eq!(score.unexpected, 1);
    }

    fn query(text: &str, expected: &[&str]) -> RecallQuery {
        RecallQuery {
            query: text.to_owned(),
            expected_ids: expected.iter().map(|id| (*id).to_owned()).collect(),
        }
    }

    #[test]
    fn recall_at_k_and_mrr_read_from_the_ranked_lists_capped_at_k() {
        let queries = vec![
            query("q1", &["hit"]),
            query("q2", &["late"]),
            query("q3", &["absent"]),
        ];
        let ranked = vec![
            vec!["hit".to_owned(), "x".to_owned()],
            vec!["a".to_owned(), "b".to_owned(), "late".to_owned()],
            vec!["a".to_owned(), "b".to_owned(), "c".to_owned()],
        ];
        let score = match score_recall(&queries, &ranked, 2) {
            Ok(score) => score,
            Err(error) => panic!("{error}"),
        };
        assert_eq!(score.queries, 3);
        assert_eq!(score.k, 2);
        assert_eq!(score.hits, 1, "the third-ranked answer is outside k=2");
        assert!((score.recall_at_k - 1.0 / 3.0).abs() < 1e-12);
        assert!((score.mrr - (1.0 / 3.0)).abs() < 1e-12);
        assert_eq!(score.misses, ["q2", "q3"]);
        assert_eq!(score.per_query[1].rank, 0);
        assert_eq!(score.per_query[0].rank, 1);
        assert_eq!(score.per_query[0].reciprocal_rank, 1.0);
    }

    #[test]
    fn an_empty_recall_set_scores_zero_and_bad_arguments_refuse_clearly() {
        let score = match score_recall(&[], &[], 5) {
            Ok(score) => score,
            Err(error) => panic!("{error}"),
        };
        assert_eq!(score.recall_at_k, 0.0);
        assert_eq!(score.mrr, 0.0);

        assert_eq!(
            score_recall(&[], &[], 0).map_err(|error| error.message),
            Err("k must be a positive integer, got 0".to_owned())
        );
        assert_eq!(
            score_recall(&[query("q", &["a"])], &[], 5).map_err(|error| error.message),
            Err("expected 1 ranked lists, got 0".to_owned())
        );
    }

    #[test]
    fn the_scored_wire_shapes_use_the_camel_case_keys() {
        let score = score_recall(&[query("q", &["a"])], &[vec!["a".to_owned()]], 5)
            .unwrap_or_else(|error| panic!("{error}"));
        let json = serde_json::to_string(&score).unwrap_or_else(|error| panic!("{error}"));
        assert!(json.contains("\"recallAtK\":1.0"), "{json}");
        assert!(json.contains("\"reciprocalRank\":1.0"), "{json}");
        let extraction =
            score_extraction(&[fact("x", "fact")], &[fact("x", "fact")], MATCH_THRESHOLD);
        let json = serde_json::to_string(&extraction).unwrap_or_else(|error| panic!("{error}"));
        assert!(json.contains("\"categoryAccuracy\":1.0"), "{json}");
        assert!(json.contains("\"subjectMissing\":0"), "{json}");
    }
}
