//! Okapi BM25 over the corpus (ported from `apps/server/src/search/bm25.ts`).
//!
//! Small enough to hold in process at the scale this deployment targets, and
//! deterministic so repeated identical queries return identical order.
//!
//! Fidelity notes, because ranking scores are compared against recorded Node
//! vectors at full f64 precision:
//!
//! - terms keep first-occurrence order after dedupe, as `[...new Set(...)]`
//!   does, so the per-document summation order — and therefore the last bits of
//!   a score — matches Node;
//! - ties break on id ascending, and the comparator that Node writes as
//!   `b.score - a.score` is a total order on our scores (no NaN reaches a sort:
//!   every document's score starts at 0 and only grows);
//! - `t.length > 1` is the UTF-16 length, which is what `js_length` answers.

use std::collections::{HashMap, HashSet};

use crate::js_text::{js_length, js_to_lowercase, split_on_non_word};

const K1: f64 = 1.2;
const B: f64 = 0.75;

/// `text.toLowerCase().split(/[^\p{L}\p{N}]+/u).filter((t) => t.length > 1)`.
#[must_use]
pub fn tokenize(text: &str) -> Vec<String> {
    let lowered = js_to_lowercase(text);
    split_on_non_word(&lowered)
        .into_iter()
        .filter(|token| js_length(token) > 1)
        .map(str::to_owned)
        .collect()
}

#[derive(Clone, Debug)]
struct Doc {
    id: String,
    length: usize,
}

#[derive(Clone, Debug, Default)]
pub struct Bm25Index {
    docs: Vec<Doc>,
    df: HashMap<String, usize>,
    postings: HashMap<String, Vec<(usize, usize)>>,
    avg_length: f64,
}

impl Bm25Index {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn size(&self) -> usize {
        self.docs.len()
    }

    pub fn replace<I: AsRef<str>, C: AsRef<str>>(&mut self, entries: &[(I, C)]) {
        self.docs = Vec::with_capacity(entries.len());
        self.df = HashMap::new();
        self.postings = HashMap::new();
        for (id, content) in entries {
            let tokens = tokenize(content.as_ref());
            let mut counts: HashMap<String, usize> = HashMap::new();
            for token in &tokens {
                *counts.entry(token.clone()).or_insert(0) += 1;
            }
            for (token, tf) in &counts {
                *self.df.entry(token.clone()).or_insert(0) += 1;
                self.postings
                    .entry(token.clone())
                    .or_default()
                    .push((self.docs.len(), *tf));
            }
            self.docs.push(Doc {
                id: id.as_ref().to_owned(),
                length: tokens.len(),
            });
        }
        let total: usize = self.docs.iter().map(|doc| doc.length).sum();
        self.avg_length = if self.docs.is_empty() {
            0.0
        } else {
            total as f64 / self.docs.len() as f64
        };
    }

    #[must_use]
    pub fn search(&self, text: &str, limit: i64) -> Vec<(String, f64)> {
        if limit <= 0 || self.docs.is_empty() {
            return Vec::new();
        }
        let mut seen: HashSet<String> = HashSet::new();
        let mut terms: Vec<String> = Vec::new();
        for token in tokenize(text) {
            if seen.insert(token.clone()) {
                terms.push(token);
            }
        }
        if terms.is_empty() {
            return Vec::new();
        }
        let n = self.docs.len() as f64;
        let mut scores: Vec<f64> = vec![0.0; self.docs.len()];
        for term in &terms {
            let Some(list) = self.postings.get(term) else {
                continue;
            };
            let df = *self.df.get(term).unwrap_or(&0) as f64;
            let idf = (1.0 + (n - df + 0.5) / (df + 0.5)).ln();
            for &(i, tf) in list {
                let norm = if self.avg_length == 0.0 {
                    1.0
                } else {
                    self.docs[i].length as f64 / self.avg_length
                };
                // The expression order matches the Node line so the f64
                // rounding matches too.
                scores[i] +=
                    idf * ((tf as f64 * (K1 + 1.0)) / (tf as f64 + K1 * (1.0 - B + B * norm)));
            }
        }
        let mut scored: Vec<(String, f64)> = scores
            .into_iter()
            .enumerate()
            .filter(|(_, score)| *score > 0.0)
            .map(|(i, score)| (self.docs[i].id.clone(), score))
            .collect();
        scored.sort_by(|(a_id, a_score), (b_id, b_score)| {
            b_score
                .partial_cmp(a_score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a_id.cmp(b_id))
        });
        scored.truncate(limit as usize);
        scored
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index_of(entries: &[(&str, &str)]) -> Bm25Index {
        let mut index = Bm25Index::new();
        index.replace(
            &entries
                .iter()
                .map(|(id, content)| ((*id).to_owned(), (*content).to_owned()))
                .collect::<Vec<_>>(),
        );
        index
    }

    #[test]
    fn bm25_ranks_a_term_overlapping_document_first() {
        let index = index_of(&[
            ("a", "the staging cluster runs on port 3000"),
            ("b", "lunch was good today at the cafe"),
        ]);
        assert_eq!(
            index
                .search("staging port", 5)
                .first()
                .map(|(id, _)| id.as_str()),
            Some("a")
        );
    }

    #[test]
    fn bm25_returns_nothing_for_a_query_with_no_overlap() {
        let index = index_of(&[("a", "alpha beta gamma")]);
        assert!(index.search("zebra quokka", 5).is_empty());
    }

    #[test]
    fn bm25_ordering_is_stable_across_identical_queries_including_ties() {
        let index = index_of(&[
            ("zulu", "identical words here"),
            ("alpha", "identical words here"),
        ]);
        let a = index.search("identical words", 5);
        assert_eq!(a, index.search("identical words", 5));
        assert_eq!(
            a.first().map(|(id, _)| id.as_str()),
            Some("alpha"),
            "ties break on id"
        );
    }

    #[test]
    fn a_zero_limit_returns_nothing_rather_than_everything() {
        let index = index_of(&[("a", "alpha")]);
        assert!(index.search("alpha", 0).is_empty());
    }

    #[test]
    fn tokenize_drops_punctuation_and_single_characters() {
        assert_eq!(
            tokenize("Port 3000, staging-cluster!"),
            ["port", "3000", "staging", "cluster"]
        );
    }

    #[test]
    fn the_index_reports_its_size_and_a_replacement_resets_it() {
        let mut index = index_of(&[("a", "alpha"), ("b", "beta")]);
        assert_eq!(index.size(), 2);
        index.replace(&[("c".to_owned(), "gamma".to_owned())]);
        assert_eq!(index.size(), 1);
        assert!(index.search("alpha", 5).is_empty());
    }

    #[test]
    fn a_repeated_query_term_is_counted_once() {
        let index = index_of(&[("a", "staging cluster port")]);
        assert_eq!(
            index.search("staging staging", 5),
            index.search("staging", 5)
        );
    }
}
