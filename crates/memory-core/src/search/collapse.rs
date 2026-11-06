//! Near-duplicate collapse over ranked rows (ported from
//! `apps/server/src/search-collapse.ts`).
//!
//! Greedy over rank order: the highest-ranked row of a near-duplicate group is
//! kept and the rest are listed under it, so a page still points at every id.

use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq)]
pub struct CollapsibleRow {
    pub id: String,
    pub content: String,
    pub vector: Option<Vec<f64>>,
}

impl CollapsibleRow {
    #[must_use]
    pub fn lexical(id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            content: content.into(),
            vector: None,
        }
    }

    #[must_use]
    pub fn with_vector(
        id: impl Into<String>,
        content: impl Into<String>,
        vector: Vec<f64>,
    ) -> Self {
        Self {
            id: id.into(),
            content: content.into(),
            vector: Some(vector),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CollapseOptions {
    pub cosine: f64,
    pub lexical: f64,
}

pub const COLLAPSE_LEXICAL: f64 = 0.75;

#[derive(Clone, Debug, PartialEq)]
pub struct CollapseResult {
    pub kept: Vec<CollapsibleRow>,
    /// Duplicate ids by the representative that absorbed them, in rank order.
    pub duplicates: BTreeMap<String, Vec<String>>,
}

#[must_use]
pub fn collapse_near_duplicates(
    rows: &[CollapsibleRow],
    options: CollapseOptions,
) -> CollapseResult {
    let mut kept: Vec<CollapsibleRow> = Vec::new();
    let mut duplicates: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for row in rows {
        let representative = kept.iter().find(|rep| similar(rep, row, options));
        match representative {
            None => kept.push(row.clone()),
            Some(rep) => {
                duplicates
                    .entry(rep.id.clone())
                    .or_default()
                    .push(row.id.clone());
            }
        }
    }
    CollapseResult { kept, duplicates }
}

fn similar(a: &CollapsibleRow, b: &CollapsibleRow, options: CollapseOptions) -> bool {
    match (&a.vector, &b.vector) {
        (Some(a_vector), Some(b_vector)) => cosine(a_vector, b_vector) >= options.cosine,
        _ => token_similarity(&a.content, &b.content) >= options.lexical,
    }
}

/// Cosine over equal-length vectors; a length mismatch, an empty vector or a
/// zero norm answers 0 rather than dividing by zero.
#[must_use]
pub fn cosine(a: &[f64], b: &[f64]) -> f64 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let mut dot = 0.0;
    let mut norm_a = 0.0;
    let mut norm_b = 0.0;
    for (x, y) in a.iter().zip(b.iter()) {
        dot += x * y;
        norm_a += x * x;
        norm_b += y * y;
    }
    if norm_a == 0.0 || norm_b == 0.0 {
        return 0.0;
    }
    dot / (norm_a.sqrt() * norm_b.sqrt())
}

const STOPWORDS: [&str; 25] = [
    "a", "an", "and", "are", "as", "at", "be", "by", "for", "from", "has", "in", "is", "it", "its",
    "of", "on", "or", "that", "the", "this", "to", "was", "were", "with",
];

/// Dice over unique content tokens; the fallback when either side has no vector.
///
/// The token pass is `/[^a-z0-9]+/u` after `toLowerCase()`, so a non-ASCII
/// letter is a separator here (that is what the recorded Node behaviour does,
/// not what a Unicode word splitter would do).
#[must_use]
pub fn token_similarity(a: &str, b: &str) -> f64 {
    let left = tokens(a);
    let right = tokens(b);
    if left.is_empty() || right.is_empty() {
        return if left.is_empty() && right.is_empty() {
            1.0
        } else {
            0.0
        };
    }
    let shared = left.iter().filter(|token| right.contains(*token)).count();
    (2.0 * shared as f64) / (left.len() + right.len()) as f64
}

fn tokens(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for word in text
        .to_lowercase()
        .split(|character: char| !character.is_ascii_alphanumeric())
    {
        if word.len() > 1 && !STOPWORDS.contains(&word) && !out.iter().any(|seen| seen == word) {
            out.push(word.to_owned());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const OPTIONS: CollapseOptions = CollapseOptions {
        cosine: 0.9,
        lexical: 0.7,
    };

    #[test]
    fn near_vectors_collapse_into_the_first_row_of_their_group() {
        let rows = [
            CollapsibleRow::with_vector("a", "x", vec![1.0, 0.0]),
            CollapsibleRow::with_vector("b", "y", vec![0.98, 0.02]),
            CollapsibleRow::with_vector("c", "z", vec![0.0, 1.0]),
        ];
        let result = collapse_near_duplicates(&rows, OPTIONS);
        assert_eq!(
            result
                .kept
                .iter()
                .map(|row| row.id.as_str())
                .collect::<Vec<_>>(),
            ["a", "c"]
        );
        assert_eq!(result.duplicates.get("a"), Some(&vec!["b".to_owned()]));
        assert_eq!(result.duplicates.get("c"), None);
    }

    #[test]
    fn rows_without_vectors_fall_back_to_token_overlap() {
        let rows = [
            CollapsibleRow::lexical(
                "a",
                "Superaligned drops its custom slides app in favour of Papermark",
            ),
            CollapsibleRow::lexical(
                "b",
                "the superaligned project decided to drop its custom slides app, in favour of papermark",
            ),
            CollapsibleRow::lexical("c", "marquee pairs screens with short codes"),
        ];
        let result = collapse_near_duplicates(&rows, OPTIONS);
        assert_eq!(
            result
                .kept
                .iter()
                .map(|row| row.id.as_str())
                .collect::<Vec<_>>(),
            ["a", "c"]
        );
        assert_eq!(result.duplicates.get("a"), Some(&vec!["b".to_owned()]));
    }

    #[test]
    fn a_pair_with_one_vector_uses_the_lexical_fallback() {
        let rows = [
            CollapsibleRow::with_vector("a", "alpha beta gamma", vec![1.0, 0.0]),
            CollapsibleRow::lexical("b", "alpha beta gamma delta"),
        ];
        let result = collapse_near_duplicates(&rows, OPTIONS);
        assert_eq!(
            result
                .kept
                .iter()
                .map(|row| row.id.as_str())
                .collect::<Vec<_>>(),
            ["a"]
        );
    }

    #[test]
    fn token_similarity_ignores_stopwords_and_case() {
        assert_eq!(
            token_similarity("The Cat is on the Mat", "cat, the mat!"),
            1.0
        );
        assert_eq!(token_similarity("alpha beta", "gamma delta"), 0.0);
    }

    #[test]
    fn cosine_refuses_a_length_mismatch_and_a_zero_norm() {
        assert_eq!(cosine(&[1.0, 0.0], &[1.0]), 0.0);
        assert_eq!(cosine(&[], &[]), 0.0);
        assert_eq!(cosine(&[0.0, 0.0], &[1.0, 0.0]), 0.0);
        assert_eq!(cosine(&[1.0, 0.0], &[1.0, 0.0]), 1.0);
        assert_eq!(cosine(&[1.0, 0.0], &[0.0, 1.0]), 0.0);
    }

    #[test]
    fn an_empty_side_scores_one_only_against_another_empty_side() {
        assert_eq!(token_similarity("the and of", "is"), 1.0);
        assert_eq!(token_similarity("the and of", "cat"), 0.0);
    }

    #[test]
    fn the_lexical_default_is_the_recorded_constant() {
        assert_eq!(COLLAPSE_LEXICAL, 0.75);
    }
}
