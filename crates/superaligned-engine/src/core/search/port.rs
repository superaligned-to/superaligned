use serde::{Deserialize, Serialize};

use super::bm25::ScoredHit;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchQuery {
    pub text: String,
    pub namespace: String,
    pub limit: i64,
    pub raw_terms: bool,
}

impl SearchQuery {
    #[must_use]
    pub fn new(text: impl Into<String>, namespace: impl Into<String>, limit: i64) -> Self {
        Self {
            text: text.into(),
            namespace: namespace.into(),
            limit,
            raw_terms: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SearchHit {
    pub id: String,
    pub score: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relevance: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_words: Option<usize>,
}

impl SearchHit {
    #[must_use]
    pub fn new(id: impl Into<String>, score: f64) -> Self {
        Self {
            id: id.into(),
            score,
            relevance: None,
            matched_words: None,
        }
    }

    #[must_use]
    pub fn with_relevance(id: impl Into<String>, score: f64, relevance: f64) -> Self {
        Self {
            id: id.into(),
            score,
            relevance: Some(relevance),
            matched_words: None,
        }
    }
}

impl From<ScoredHit> for SearchHit {
    fn from(hit: ScoredHit) -> Self {
        Self {
            matched_words: Some(hit.matched_words),
            ..Self::with_relevance(hit.id, hit.score, hit.relevance)
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SearchOk {
    pub lexical: Vec<SearchHit>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum SearchOutcome {
    Ok(SearchOk),
    Err { error: String },
}

impl SearchOutcome {
    #[must_use]
    pub fn is_ok(&self) -> bool {
        matches!(self, SearchOutcome::Ok(_))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Credit<'a> {
    Itself,
    Successor(&'a str),
    Nothing,
}

pub trait SearchBackend {
    fn search(&mut self, query: &SearchQuery) -> SearchOutcome;
    fn search_where<'a>(
        &mut self,
        query: &SearchQuery,
        _credit: Option<&dyn Fn(&str) -> Credit<'a>>,
    ) -> SearchOutcome {
        self.search(query)
    }
    fn reindex(&mut self, namespace: &str) -> usize;
}
