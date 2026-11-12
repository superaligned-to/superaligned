//! Okapi BM25 over the corpus.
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
    live: bool,
}

/// Removal leaves a tombstone: statistics count live documents only, so
/// scores equal a fresh build's until [`Bm25Index::dead`] says to rebuild.
#[derive(Clone, Debug, Default)]
pub struct Bm25Index {
    docs: Vec<Doc>,
    df: HashMap<String, usize>,
    postings: HashMap<String, Vec<(usize, usize)>>,
    at: HashMap<String, usize>,
    total: usize,
    alive: usize,
    avg_length: f64,
}

fn distinct(tokens: &[String]) -> Vec<(String, usize)> {
    let mut counts: Vec<(String, usize)> = Vec::new();
    let mut seen: HashMap<&str, usize> = HashMap::new();
    for token in tokens {
        match seen.get(token.as_str()) {
            Some(&i) => counts[i].1 += 1,
            None => {
                seen.insert(token, counts.len());
                counts.push((token.clone(), 1));
            }
        }
    }
    counts
}

impl Bm25Index {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn size(&self) -> usize {
        self.alive
    }

    /// Tombstones awaiting a rebuild.
    #[must_use]
    pub fn dead(&self) -> usize {
        self.docs.len() - self.alive
    }

    #[must_use]
    pub fn contains(&self, id: &str) -> bool {
        self.at.contains_key(id)
    }

    pub fn replace<I: AsRef<str>, C: AsRef<str>>(&mut self, entries: &[(I, C)]) {
        *self = Self::default();
        self.docs.reserve(entries.len());
        for (id, content) in entries {
            self.push(id.as_ref(), content.as_ref());
        }
        self.restat();
    }

    /// Indexes one document whose id the index does not hold; [`Self::remove`]
    /// the old one first.
    pub fn add(&mut self, id: &str, content: &str) {
        self.push(id, content);
        self.restat();
    }

    /// Drops a document; `content` must be what it was indexed with.
    pub fn remove(&mut self, id: &str, content: &str) {
        let Some(i) = self.at.get(id).copied() else {
            return;
        };
        for (token, _) in distinct(&tokenize(content)) {
            if let Some(df) = self.df.get_mut(&token) {
                *df -= 1;
                if *df == 0 {
                    self.df.remove(&token);
                }
            }
        }
        self.kill(i);
        self.restat();
    }

    fn kill(&mut self, i: usize) {
        let doc = &mut self.docs[i];
        if doc.live {
            doc.live = false;
            self.total -= doc.length;
            self.alive -= 1;
            self.at.remove(&doc.id);
        }
    }

    fn push(&mut self, id: &str, content: &str) {
        let tokens = tokenize(content);
        let i = self.docs.len();
        for (token, tf) in distinct(&tokens) {
            *self.df.entry(token.clone()).or_insert(0) += 1;
            self.postings.entry(token).or_default().push((i, tf));
        }
        self.at.insert(id.to_owned(), i);
        self.total += tokens.len();
        self.alive += 1;
        self.docs.push(Doc {
            id: id.to_owned(),
            length: tokens.len(),
            live: true,
        });
    }

    fn restat(&mut self) {
        self.avg_length = if self.alive == 0 {
            0.0
        } else {
            self.total as f64 / self.alive as f64
        };
    }

    #[must_use]
    pub fn search(&self, text: &str, limit: i64) -> Vec<(String, f64)> {
        if limit <= 0 || self.alive == 0 {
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
        let n = self.alive as f64;
        let mut scores: Vec<f64> = vec![0.0; self.docs.len()];
        let mut touched: Vec<usize> = Vec::new();
        for term in &terms {
            let Some(list) = self.postings.get(term) else {
                continue;
            };
            let df = *self.df.get(term).unwrap_or(&0) as f64;
            let idf = (1.0 + (n - df + 0.5) / (df + 0.5)).ln();
            for &(i, tf) in list.iter().filter(|(i, _)| self.docs[*i].live) {
                let norm = if self.avg_length == 0.0 {
                    1.0
                } else {
                    self.docs[i].length as f64 / self.avg_length
                };
                // The expression order matches the Node line so the f64
                // rounding matches too.
                if scores[i] == 0.0 {
                    touched.push(i);
                }
                scores[i] +=
                    idf * ((tf as f64 * (K1 + 1.0)) / (tf as f64 + K1 * (1.0 - B + B * norm)));
            }
        }
        touched.sort_unstable();
        touched.dedup();
        let mut scored: Vec<(usize, f64)> = touched
            .into_iter()
            .map(|i| (i, scores[i]))
            .filter(|(_, score)| *score > 0.0)
            .collect();
        let by_rank = |a: &(usize, f64), b: &(usize, f64)| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| self.docs[a.0].id.cmp(&self.docs[b.0].id))
        };
        let keep = limit as usize;
        if scored.len() > keep {
            scored.select_nth_unstable_by(keep - 1, by_rank);
            scored.truncate(keep);
        }
        scored.sort_by(by_rank);
        scored
            .into_iter()
            .map(|(i, score)| (self.docs[i].id.clone(), score))
            .collect()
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

    #[test]
    fn adds_and_removes_score_exactly_like_a_fresh_build() {
        let words = [
            "alpha", "beta", "gamma", "delta", "ann", "trip", "japan", "sister", "zz",
        ];
        let mut seed = 99u64;
        let mut next = |n: usize| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            ((seed >> 33) as usize) % n
        };
        let mut live: std::collections::BTreeMap<String, String> =
            std::collections::BTreeMap::new();
        let mut index = Bm25Index::new();
        for step in 0..300 {
            let id = format!("m{}", next(25));
            if next(3) == 0 {
                if let Some(old) = live.remove(&id) {
                    index.remove(&id, &old);
                }
            } else {
                let content: Vec<&str> =
                    (0..1 + next(8)).map(|_| words[next(words.len())]).collect();
                let content = content.join(" ");
                if let Some(old) = live.get(&id) {
                    index.remove(&id, old);
                }
                index.add(&id, &content);
                live.insert(id, content);
            }
            let entries: Vec<(&String, &String)> = live.iter().collect();
            let mut fresh = Bm25Index::new();
            fresh.replace(&entries);
            assert_eq!(index.size(), fresh.size());
            for q in ["alpha beta", "ann sister japan", "zz", "delta trip gamma"] {
                assert_eq!(index.search(q, 50), fresh.search(q, 50), "step {step} {q}");
            }
        }
    }
}
