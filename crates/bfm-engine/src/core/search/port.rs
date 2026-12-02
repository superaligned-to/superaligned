use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchQuery {
    pub text: String,
    pub namespace: String,
    pub limit: i64,
}

impl SearchQuery {
    #[must_use]
    pub fn new(text: impl Into<String>, namespace: impl Into<String>, limit: i64) -> Self {
        Self {
            text: text.into(),
            namespace: namespace.into(),
            limit,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SearchHit {
    pub id: String,
    pub score: f64,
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

pub trait SearchBackend {
    fn search(&mut self, query: &SearchQuery) -> SearchOutcome;
    fn reindex(&mut self, namespace: &str) -> usize;
}
