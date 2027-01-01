use std::collections::{HashMap, HashSet};

use rust_stemmers::{Algorithm, Stemmer};

use super::port::Credit;

const K1: f64 = 1.2;
const B: f64 = 0.75;
const RARE_ANCHOR_RATIO: f64 = 0.8;
const OTHER_FORM_WEIGHT: f64 = 0.8;

pub(crate) fn words(text: &str) -> Vec<&str> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .collect()
}

#[must_use]
pub fn tokenize(text: &str) -> Vec<String> {
    let lowered = text.to_lowercase();
    words(&lowered)
        .into_iter()
        .filter(|t| t.chars().count() > 1)
        .map(str::to_owned)
        .collect()
}

fn stem(stemmer: &Stemmer, token: &str) -> String {
    if token.chars().all(|c| c.is_ascii_alphabetic()) {
        stemmer.stem(token).into_owned()
    } else {
        token.to_owned()
    }
}

fn stems(tokens: &[String]) -> Vec<String> {
    let stemmer = Stemmer::create(Algorithm::English);
    tokens.iter().map(|token| stem(&stemmer, token)).collect()
}

struct QueryTerm {
    word: String,
    stem: String,
}

fn distinct_terms(words: Vec<String>) -> Vec<QueryTerm> {
    let stemmer = Stemmer::create(Algorithm::English);
    let mut seen: HashSet<String> = HashSet::new();
    words
        .into_iter()
        .map(|word| QueryTerm {
            stem: stem(&stemmer, &word),
            word,
        })
        .filter(|term| seen.insert(term.stem.clone()))
        .collect()
}

fn search_terms(text: &str, raw_terms: bool) -> Vec<QueryTerm> {
    distinct_terms(if raw_terms {
        tokenize(text)
    } else {
        query_terms(text)
    })
}

#[must_use]
pub fn count_query_words(text: &str, raw_terms: bool) -> usize {
    search_terms(text, raw_terms).len()
}

fn is_stopword(token: &str) -> bool {
    matches!(
        token,
        "a" | "an"
            | "the"
            | "and"
            | "or"
            | "but"
            | "if"
            | "then"
            | "else"
            | "when"
            | "at"
            | "by"
            | "for"
            | "with"
            | "about"
            | "against"
            | "between"
            | "into"
            | "through"
            | "during"
            | "before"
            | "after"
            | "above"
            | "below"
            | "to"
            | "from"
            | "up"
            | "down"
            | "in"
            | "out"
            | "on"
            | "off"
            | "over"
            | "under"
            | "again"
            | "further"
            | "once"
            | "here"
            | "there"
            | "where"
            | "why"
            | "how"
            | "what"
            | "which"
            | "who"
            | "whom"
            | "whose"
            | "this"
            | "that"
            | "these"
            | "those"
            | "am"
            | "is"
            | "are"
            | "was"
            | "were"
            | "be"
            | "been"
            | "being"
            | "have"
            | "has"
            | "had"
            | "having"
            | "do"
            | "does"
            | "did"
            | "doing"
            | "would"
            | "should"
            | "could"
            | "ought"
            | "will"
            | "shall"
            | "can"
            | "may"
            | "might"
            | "must"
            | "of"
            | "as"
            | "until"
            | "while"
            | "not"
            | "no"
            | "nor"
            | "only"
            | "own"
            | "same"
            | "so"
            | "than"
            | "too"
            | "very"
            | "just"
            | "also"
            | "both"
            | "each"
            | "few"
            | "more"
            | "most"
            | "other"
            | "some"
            | "such"
            | "any"
            | "all"
            | "my"
            | "our"
            | "your"
            | "their"
            | "its"
            | "his"
            | "her"
            | "we"
            | "you"
            | "they"
            | "he"
            | "she"
            | "it"
            | "me"
            | "us"
            | "him"
            | "them"
            | "ok"
            | "okay"
            | "thanks"
            | "thank"
            | "thx"
            | "ty"
            | "tysm"
            | "yes"
            | "yeah"
            | "yea"
            | "ya"
            | "yep"
            | "yup"
            | "sure"
            | "alright"
            | "good"
            | "great"
            | "nice"
            | "perfect"
            | "looks"
            | "sounds"
            | "cool"
            | "fine"
            | "got"
            | "right"
            | "please"
            | "pls"
            | "ahead"
            | "keep"
            | "going"
            | "continue"
            | "proceed"
            | "now"
            | "done"
            | "lgtm"
            | "use"
            | "using"
            | "used"
            | "need"
            | "want"
            | "like"
            | "explain"
            | "difference"
    )
}

fn is_standalone_ack(token: &str) -> bool {
    matches!(
        token,
        "ok" | "okay"
            | "thanks"
            | "thank"
            | "thx"
            | "ty"
            | "tysm"
            | "yes"
            | "yeah"
            | "yea"
            | "ya"
            | "yep"
            | "yup"
            | "sure"
            | "alright"
            | "good"
            | "great"
            | "nice"
            | "perfect"
            | "cool"
            | "fine"
            | "lgtm"
            | "ack"
            | "done"
            | "proceed"
            | "continue"
            | "please"
            | "pls"
    )
}

fn is_ack_companion(token: &str) -> bool {
    matches!(
        token,
        "it" | "that"
            | "this"
            | "you"
            | "all"
            | "so"
            | "very"
            | "much"
            | "looks"
            | "sounds"
            | "got"
            | "right"
            | "go"
            | "ahead"
            | "keep"
            | "going"
            | "next"
            | "now"
            | "roger"
            | "copy"
            | "do"
            | "will"
            | "on"
            | "up"
            | "and"
            | "just"
            | "awesome"
            | "wonderful"
            | "neat"
    )
}

#[must_use]
pub fn is_acknowledgement_prompt(text: &str) -> bool {
    let lowered = text.to_lowercase();
    let toks = words(&lowered);
    if toks.is_empty() || toks.len() > 8 {
        return false;
    }
    if !toks
        .iter()
        .all(|t| is_standalone_ack(t) || is_ack_companion(t))
    {
        return false;
    }
    toks.iter().any(|t| is_standalone_ack(t)) || toks.len() >= 2
}

#[must_use]
pub fn query_terms(text: &str) -> Vec<String> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut terms: Vec<String> = Vec::new();
    for token in tokenize(text) {
        if !is_stopword(&token) && seen.insert(token.clone()) {
            terms.push(token);
        }
    }
    terms
}

#[derive(Clone, Debug, PartialEq)]
pub struct ScoredHit {
    pub id: String,
    pub score: f64,
    pub bm25: f64,
    pub coverage: f64,
    pub relevance: f64,
    pub matched_words: usize,
}

#[derive(Clone, Debug)]
struct Doc {
    id: String,
    length: usize,
    live: bool,
}

#[derive(Clone, Debug)]
struct Word {
    stem: String,
    docs: Vec<usize>,
}

#[derive(Clone, Debug, Default)]
pub struct Bm25Index {
    docs: Vec<Doc>,
    df: HashMap<String, usize>,
    postings: HashMap<String, Vec<(usize, usize)>>,
    words: HashMap<String, Word>,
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

fn best_per_id(hits: Vec<ScoredHit>) -> Vec<ScoredHit> {
    let mut best: HashMap<String, ScoredHit> = HashMap::with_capacity(hits.len());
    for hit in hits {
        match best.get_mut(&hit.id) {
            Some(prior) => {
                prior.score = prior.score.max(hit.score);
                prior.bm25 = prior.bm25.max(hit.bm25);
                prior.coverage = prior.coverage.max(hit.coverage);
                prior.relevance = prior.relevance.max(hit.relevance);
                prior.matched_words = prior.matched_words.max(hit.matched_words);
            }
            None => {
                best.insert(hit.id.clone(), hit);
            }
        }
    }
    best.into_values().collect()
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
        self.recompute_stats();
    }

    pub fn add(&mut self, id: &str, content: &str) {
        self.push(id, content);
        self.recompute_stats();
    }

    pub fn remove(&mut self, id: &str, content: &str) {
        let Some(i) = self.at.get(id).copied() else {
            return;
        };
        for (token, _) in distinct(&stems(&tokenize(content))) {
            if let Some(df) = self.df.get_mut(&token) {
                *df -= 1;
                if *df == 0 {
                    self.df.remove(&token);
                }
            }
        }
        self.kill(i);
        self.recompute_stats();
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
        let stemmer = Stemmer::create(Algorithm::English);
        let lowered = content.to_lowercase();
        let i = self.docs.len();
        let mut length = 0;
        for text in words(&lowered)
            .into_iter()
            .filter(|t| t.chars().nth(1).is_some())
        {
            length += 1;
            let word = match self.words.get_mut(text) {
                Some(word) => word,
                None => self.words.entry(text.to_owned()).or_insert(Word {
                    stem: stem(&stemmer, text),
                    docs: Vec::new(),
                }),
            };
            if word.docs.last() != Some(&i) {
                word.docs.push(i);
            }
            let postings = match self.postings.get_mut(&word.stem) {
                Some(postings) => postings,
                None => self.postings.entry(word.stem.clone()).or_default(),
            };
            match postings.last_mut() {
                Some((doc, tf)) if *doc == i => *tf += 1,
                _ => {
                    postings.push((i, 1));
                    match self.df.get_mut(&word.stem) {
                        Some(df) => *df += 1,
                        None => {
                            self.df.insert(word.stem.clone(), 1);
                        }
                    }
                }
            }
        }
        self.at.insert(id.to_owned(), i);
        self.total += length;
        self.alive += 1;
        self.docs.push(Doc {
            id: id.to_owned(),
            length,
            live: true,
        });
    }

    fn form_weight(&self, term: &QueryTerm, doc: usize) -> f64 {
        let exact = self
            .words
            .get(&term.word)
            .is_some_and(|word| word.docs.binary_search(&doc).is_ok());
        if exact { 1.0 } else { OTHER_FORM_WEIGHT }
    }

    fn recompute_stats(&mut self) {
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
        let terms = distinct_terms(tokenize(text));
        if terms.is_empty() {
            return Vec::new();
        }
        let n = self.alive as f64;
        let mut scores: Vec<f64> = vec![0.0; self.docs.len()];
        let mut touched: Vec<usize> = Vec::new();
        for term in &terms {
            let Some(list) = self.postings.get(&term.stem) else {
                continue;
            };
            let df = *self.df.get(&term.stem).unwrap_or(&0) as f64;
            let idf = (1.0 + (n - df + 0.5) / (df + 0.5)).ln();
            for &(i, tf) in list.iter().filter(|(i, _)| self.docs[*i].live) {
                let norm = if self.avg_length == 0.0 {
                    1.0
                } else {
                    self.docs[i].length as f64 / self.avg_length
                };
                if scores[i] == 0.0 {
                    touched.push(i);
                }
                scores[i] += self.form_weight(term, i)
                    * idf
                    * ((tf as f64 * (K1 + 1.0)) / (tf as f64 + K1 * (1.0 - B + B * norm)));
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

    #[cfg(test)]
    #[must_use]
    fn search_scored_where(
        &self,
        text: &str,
        limit: i64,
        allow: Option<&dyn Fn(&str) -> bool>,
    ) -> Vec<ScoredHit> {
        let credit = |id: &str| {
            if allow.is_none_or(|pred| pred(id)) {
                Credit::Itself
            } else {
                Credit::Nothing
            }
        };
        self.search_scored_with_options(text, limit, Some(&credit), false)
    }

    #[must_use]
    pub fn search_scored_with_options<'a>(
        &self,
        text: &str,
        limit: i64,
        credit: Option<&dyn Fn(&str) -> Credit<'a>>,
        raw_terms: bool,
    ) -> Vec<ScoredHit> {
        if limit <= 0 || self.alive == 0 {
            return Vec::new();
        }
        if !raw_terms && is_acknowledgement_prompt(text) {
            return Vec::new();
        }
        let terms = search_terms(text, raw_terms);
        if terms.is_empty() {
            return Vec::new();
        }
        let mut admitted: Vec<usize> = terms
            .iter()
            .filter_map(|term| self.postings.get(&term.stem))
            .flatten()
            .map(|&(i, _)| i)
            .filter(|&i| self.docs[i].live)
            .collect();
        admitted.sort_unstable();
        admitted.dedup();
        let matching = admitted.len();
        let mut replaced: Vec<(usize, &str)> = Vec::new();
        if let Some(credit) = credit {
            admitted.retain(|&i| match credit(self.docs[i].id.as_str()) {
                Credit::Itself => true,
                Credit::Successor(id) => {
                    replaced.push((i, id));
                    false
                }
                Credit::Nothing => false,
            });
        }
        if admitted.is_empty() && replaced.is_empty() {
            return Vec::new();
        }
        let n = (self.alive - (matching - admitted.len())) as f64;
        let admitted_count = admitted.len();
        let candidate_count = admitted_count + replaced.len();
        let mut slot_of: HashMap<usize, usize> = HashMap::with_capacity(candidate_count);
        for (slot, &i) in admitted.iter().enumerate() {
            slot_of.insert(i, slot);
        }
        for (offset, &(i, _)) in replaced.iter().enumerate() {
            slot_of.insert(i, admitted_count + offset);
        }
        let idf_rare = (1.0 + (n - 0.5) / 1.5).ln();
        let idf_pair = (1.0 + (n - 1.5) / 2.5).ln();
        let anchor_idf = (RARE_ANCHOR_RATIO * idf_rare).min(idf_pair);
        let mut total_query_idf = 0.0_f64;
        let mut known_terms = 0;
        let mut bm25: Vec<f64> = vec![0.0; candidate_count];
        let mut matched_idf: Vec<f64> = vec![0.0; candidate_count];
        let mut matched: Vec<usize> = vec![0; candidate_count];
        let mut top_idf: Vec<f64> = vec![0.0; candidate_count];
        let mut term_hits: Vec<(usize, usize, usize)> = Vec::new();
        for term in &terms {
            term_hits.clear();
            let mut df = 0usize;
            if let Some(postings) = self.postings.get(&term.stem) {
                for &(i, tf) in postings {
                    if let Some(&slot) = slot_of.get(&i) {
                        if slot < admitted_count {
                            df += 1;
                        }
                        term_hits.push((i, slot, tf));
                    }
                }
            }
            known_terms += usize::from(df > 0);
            let eff_df = (df as f64).max(1.0);
            let idf = (1.0 + (n - eff_df + 0.5) / (eff_df + 0.5)).ln();
            total_query_idf += idf;
            for &(i, slot, tf) in &term_hits {
                let norm = if self.avg_length == 0.0 {
                    1.0
                } else {
                    self.docs[i].length as f64 / self.avg_length
                };
                let weight = self.form_weight(term, i);
                bm25[slot] += weight
                    * idf
                    * ((tf as f64 * (K1 + 1.0)) / (tf as f64 + K1 * (1.0 - B + B * norm)));
                matched_idf[slot] += weight * idf;
                matched[slot] += 1;
                top_idf[slot] = top_idf[slot].max(weight * idf);
            }
        }
        let scale = (idf_rare / 3.0).clamp(0.0, 1.0);
        let anchor_terms = terms.len().div_ceil(2).max(2);
        let has_replaced = !replaced.is_empty();
        let mut scored: Vec<ScoredHit> = admitted
            .into_iter()
            .map(|i| self.docs[i].id.as_str())
            .chain(replaced.into_iter().map(|(_, id)| id))
            .enumerate()
            .filter_map(|(slot, id)| {
                let raw_bm25 = bm25[slot];
                if raw_bm25 <= 0.0 {
                    return None;
                }
                let coverage = if total_query_idf > 0.0 {
                    (matched_idf[slot] / total_query_idf).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let score = raw_bm25 * (0.5 + 0.5 * coverage);
                let score_units = if idf_rare > 0.0 {
                    score / idf_rare
                } else {
                    0.0
                };
                let relevance = if terms.len() == 1 {
                    let rarity = if idf_rare > 0.0 {
                        (matched_idf[slot] / idf_rare).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    let gated = coverage * rarity;
                    ((1.0 - scale) * coverage + scale * gated).clamp(0.0, 1.0)
                } else if terms.len() == 2 || coverage >= 0.95 {
                    coverage
                } else {
                    let sat = score_units / (score_units + 1.8);
                    let blended = ((1.0 - scale) * coverage + scale * sat).clamp(0.0, 1.0);
                    if matched[slot] * 2 > terms.len() && matched[slot] >= known_terms {
                        blended.max(coverage)
                    } else {
                        blended
                    }
                };
                let anchored = terms.len() == 1
                    || matched[slot] >= anchor_terms
                    || top_idf[slot] >= anchor_idf;
                let relevance = if anchored {
                    relevance
                } else {
                    relevance * matched[slot] as f64 / terms.len() as f64
                };
                Some(ScoredHit {
                    id: id.to_owned(),
                    score,
                    bm25: raw_bm25,
                    coverage,
                    relevance,
                    matched_words: matched[slot],
                })
            })
            .collect();
        if has_replaced {
            scored = best_per_id(scored);
        }
        let by_rank = |a: &ScoredHit, b: &ScoredHit| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.id.cmp(&b.id))
        };
        let keep = limit as usize;
        if scored.len() > keep {
            scored.select_nth_unstable_by(keep - 1, by_rank);
            scored.truncate(keep);
        }
        scored.sort_by(by_rank);
        scored
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_question_finds_a_memory_that_uses_other_word_forms() {
        let mut index = Bm25Index::new();
        index.replace(&[
            ("rule", "Never run migrations before 6pm: checkout breaks."),
            ("deploy", "We deployed billing to the fra region."),
            ("invoice", "Invoices are sent on the first Monday."),
        ]);
        for (question, expected) in [
            ("can I run the migration now", "rule"),
            ("where do we deploy", "deploy"),
            ("when is the invoice sent", "invoice"),
        ] {
            let hits = index.search_scored_where(question, 5, None);
            assert_eq!(hits[0].id, expected, "{question}");
            assert!(hits[0].relevance >= 0.42, "{question}: {hits:?}");
        }
        index.remove("rule", "Never run migrations before 6pm: checkout breaks.");
        assert!(index.search("migration", 5).is_empty());
    }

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
    fn a_question_with_one_unknown_word_finds_its_memory_as_the_graph_grows() {
        let mut entries = vec![
            (
                "rule".to_owned(),
                "we never run migrations before 6pm, checkout breaks".to_owned(),
            ),
            ("deploy".to_owned(), "we never deploy on Fridays".to_owned()),
            ("port".to_owned(), "Staging runs on port 4000.".to_owned()),
            ("pnpm".to_owned(), "We use pnpm here, not npm.".to_owned()),
            ("go".to_owned(), "The API is written in Go.".to_owned()),
            (
                "lint".to_owned(),
                "Run the linter before each commit.".to_owned(),
            ),
        ];
        for size in [6, 60, 600] {
            entries.extend((entries.len()..size).map(|i| {
                (
                    format!("note-{i}"),
                    format!("note {i} covers topic{i} for team{}", i % 9),
                )
            }));
            let mut index = Bm25Index::new();
            index.replace(&entries);
            let found = |question: &str| -> Vec<String> {
                index
                    .search_scored_where(question, 10, None)
                    .into_iter()
                    .filter(|hit| hit.relevance >= 0.42)
                    .map(|hit| hit.id)
                    .collect()
            };
            assert_eq!(
                found("it's 2pm, can I run the migration now?"),
                ["rule"],
                "{size}"
            );
            for unrelated in [
                "it's 2pm, can I take a break now?",
                "run this python script and show me the output",
            ] {
                assert!(found(unrelated).is_empty(), "{size} {unrelated}");
            }
            if size > 60 {
                assert!(found("which note covers topic70 and topic80?").is_empty());
            }
        }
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

    #[test]
    fn query_terms_strips_stopwords_and_acknowledgements_while_deduplicating() {
        assert!(query_terms("ok thanks").is_empty());
        assert!(query_terms("yep, sounds great! keep going").is_empty());
        assert!(query_terms("lgtm please proceed").is_empty());
        assert_eq!(
            query_terms("Explain the difference between Rust ownership and borrowing ownership"),
            ["rust", "ownership", "borrowing"]
        );
        assert_eq!(query_terms("Who is Roger?"), ["roger"]);
        assert_eq!(query_terms("Explain Go"), ["go"]);
        assert_eq!(query_terms("What is Next?"), ["next"]);
        assert_eq!(query_terms("How to use Make?"), ["make"]);
        assert!(!is_acknowledgement_prompt("Who is Roger?"));
        assert!(!is_acknowledgement_prompt("Explain Go"));
        assert!(!is_acknowledgement_prompt("What is Next?"));
        assert!(!is_acknowledgement_prompt("How to use Make?"));
        assert!(!is_acknowledgement_prompt("Roger"));
        assert!(!is_acknowledgement_prompt("Go"));
        assert!(!is_acknowledgement_prompt("Next"));
        for ack in [
            "ok thanks",
            "yep",
            "looks good",
            "keep going",
            "sounds good, proceed",
            "alright next",
            "nice, continue",
            "sure, go ahead",
            "got it, thanks!",
            "perfect",
            "roger that",
            "copy that",
            "lgtm",
        ] {
            assert!(is_acknowledgement_prompt(ack), "expected ack for {ack:?}");
        }
    }

    #[test]
    fn search_scored_where_filters_before_truncation_and_scores_multi_term_coverage() {
        let mut entries: Vec<(String, String)> = (0..30)
            .map(|i| {
                (
                    format!("other-{i:02}"),
                    "deploy staging cluster port 3000 deploy staging".to_owned(),
                )
            })
            .collect();
        entries.push((
            "mine-full".to_owned(),
            "deploy staging cluster on port 4000".to_owned(),
        ));
        entries.push((
            "mine-partial".to_owned(),
            "deploy deploy deploy deploy pipeline".to_owned(),
        ));
        let mut index = Bm25Index::new();
        index.replace(&entries);

        let hits = index.search_scored_where(
            "deploy staging port",
            5,
            Some(&|id| id.starts_with("mine-")),
        );
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].id, "mine-full");
        assert!((hits[0].coverage - 1.0).abs() < 1e-12);
        assert!(hits[0].coverage > hits[1].coverage);
        assert!(hits[0].relevance > 0.5, "{:?}", hits[0]);
        assert!(hits[1].relevance < 0.42, "{:?}", hits[1]);
    }

    #[test]
    fn search_scored_where_scores_off_topic_oov_queries_below_threshold() {
        let index = index_of(&[
            ("a", "postgres database connection pool runs on port 5432"),
            ("b", "superaligned engine compiles with cargo clippy"),
            ("c", "staging deployment uses systemd unit files"),
            ("d", "nginx reverse proxy routes api traffic"),
            ("e", "redis caches session tokens with short ttl"),
            ("f", "metrics collector exports prometheus histograms"),
        ]);
        let off = index.search_scored_where(
            "kubernetes helm chart ingress controller database autoscaling",
            5,
            None,
        );
        assert!(!off.is_empty());
        assert!(
            off.iter().all(|hit| hit.relevance < 0.42),
            "off-topic query scored too high: {off:?}"
        );
        let on = index.search_scored_where("postgres database connection pool", 5, None);
        assert_eq!(on[0].id, "a");
        assert!(on[0].relevance > 0.7, "{:?}", on[0]);
        assert!(index.search_scored_where("ok thanks", 5, None).is_empty());
    }

    #[test]
    fn documents_the_caller_rejects_do_not_change_the_scores_of_the_rest() {
        let kept = ("new", "checkout sessions travel in signed cookies");
        let query = "where does checkout keep user sessions";
        let both = index_of(&[("old", "checkout keeps user sessions in redis"), kept]);
        let hits = both.search_scored_where(query, 5, Some(&|id| id != "old"));
        let alone = index_of(&[kept]).search_scored_where(query, 5, None);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, "new");
        assert_eq!(hits[0].relevance, alone[0].relevance);
        assert!(
            both.search_scored_where(query, 5, Some(&|_| false))
                .is_empty()
        );
    }

    #[test]
    fn small_corpus_oov_terms_do_not_over_penalize_strong_partial_matches() {
        let index = index_of(&[
            ("match", "beta_only_marker shared_cross_canary_token"),
            ("other", "beta isolated canary_delta_77"),
        ]);
        let hits = index.search_scored_where("shared_cross_canary_token quartz falcon", 5, None);
        assert_eq!(hits[0].id, "match");
        assert!(hits[0].relevance >= 0.42, "{:?}", hits[0]);
        assert!(
            hits.iter()
                .find(|h| h.id == "other")
                .is_none_or(|h| h.relevance < 0.42),
            "{hits:?}"
        );

        let shared_index = index_of(&[
            ("a", "Cobalt telemetry exports structured metrics"),
            ("b", "Cobalt alert routing uses pager escalation"),
        ]);
        let shared_hits = shared_index.search_scored_where("Cobalt telemetry alert", 5, None);
        assert_eq!(shared_hits.len(), 2);
        assert!(
            shared_hits.iter().all(|h| h.relevance >= 0.42),
            "{shared_hits:?}"
        );
    }

    #[test]
    fn short_generic_single_term_query_is_gated_by_term_rarity_on_large_corpus() {
        let mut entries: Vec<(String, String)> = (0..60)
            .map(|i| {
                if i < 25 {
                    (
                        format!("generic-{i:02}"),
                        format!("pipeline run {i} wrote results to output file"),
                    )
                } else {
                    (
                        format!("other-{i:02}"),
                        format!("background worker job {i} processed queue batch"),
                    )
                }
            })
            .collect();
        entries.push((
            "rare-entity".to_owned(),
            "Roger owns the staging cluster ingress certificates".to_owned(),
        ));
        let mut index = Bm25Index::new();
        index.replace(&entries);

        let generic = index.search_scored_where("So are the results good?", 5, None);
        assert!(
            generic.iter().all(|h| h.relevance < 0.42),
            "generic single-word query must stay below threshold: {generic:?}"
        );
        let specific = index.search_scored_where("Who is Roger?", 5, None);
        assert_eq!(specific[0].id, "rare-entity");
        assert!(specific[0].relevance >= 0.42, "{:?}", specific[0]);

        let two_term = index.search_scored_where("pipeline results", 5, None);
        assert!(!two_term.is_empty());
        assert!(two_term[0].relevance >= 0.42, "{:?}", two_term[0]);
    }

    #[test]
    fn common_word_partial_matches_stay_below_threshold_unless_full_or_rare_anchored() {
        let words = ["package", "manager", "free", "disk", "space", "mac"];
        let mut entries: Vec<(String, String)> = (0..48)
            .map(|i| {
                (
                    format!("weak-{i:02}"),
                    format!(
                        "the {} note {i} covers team process",
                        words[i % words.len()]
                    ),
                )
            })
            .collect();
        entries.extend((0..20).map(|i| {
            (
                format!("filler-{i:02}"),
                format!("rollout {i} widened after an hour without errors"),
            )
        }));
        entries.push((
            "full-pkg".to_owned(),
            "pnpm is the package manager for every project".to_owned(),
        ));
        entries.push((
            "full-disk".to_owned(),
            "free disk space on the mac by pruning docker images".to_owned(),
        ));
        entries.push((
            "rare".to_owned(),
            "zephyrctl builds the release binaries".to_owned(),
        ));
        let mut index = Bm25Index::new();
        index.replace(&entries);

        for q in [
            "what package manager should I use",
            "how do I free disk space on this mac",
        ] {
            let hits = index.search_scored_where(q, 100, None);
            let weak: Vec<&ScoredHit> = hits.iter().filter(|h| h.id.starts_with("weak-")).collect();
            assert!(weak.len() >= 8, "{q}: {hits:?}");
            assert!(weak.iter().all(|h| h.relevance < 0.42), "{q}: {weak:?}");
            let full = hits.iter().find(|h| h.id.starts_with("full-"));
            assert!(full.is_some_and(|h| h.relevance >= 0.42), "{q}: {hits:?}");
        }

        let rare = index.search_scored_where("zephyrctl package", 100, None);
        assert_eq!(rare[0].id, "rare");
        assert!(rare[0].relevance >= 0.42, "{:?}", rare[0]);
        assert!(
            rare.iter()
                .filter(|h| h.id.starts_with("weak-"))
                .all(|h| h.relevance < 0.42),
            "{rare:?}"
        );
    }

    #[test]
    fn a_second_memory_on_the_same_topic_hides_neither_in_a_small_graph() {
        let mut entries: Vec<(String, String)> = [
            "The launch city is Pune.",
            "The dashboard moved from Grafana to a custom page.",
            "Weekly sync is on Mondays at 10.",
            "The budget for the first event is 4 lakh rupees.",
            "The landing page copy was approved by the marketing team.",
            "Beta users asked for a dark mode.",
            "The payment provider is Razorpay.",
            "Support tickets go to the shared inbox.",
            "The API rate limit is 100 requests a minute.",
        ]
        .iter()
        .enumerate()
        .map(|(i, text)| (format!("note-{i}"), (*text).to_owned()))
        .collect();
        let found = |entries: &[(String, String)], question: &str| {
            let mut index = Bm25Index::new();
            index.replace(entries);
            let mut ids: Vec<String> = index
                .search_scored_where(question, 10, None)
                .into_iter()
                .filter(|hit| hit.relevance >= 0.42)
                .map(|hit| hit.id)
                .collect();
            ids.sort();
            ids
        };
        let question = "where is the launch happening?";
        assert_eq!(found(&entries, question), ["note-0"]);
        entries.push((
            "update".to_owned(),
            "The launch city changed to Jaipur.".to_owned(),
        ));
        assert_eq!(found(&entries, question), ["note-0", "update"]);
    }
}
