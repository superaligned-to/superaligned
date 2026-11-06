//! The search port, mirroring `apps/server/src/search/port.ts`.
//!
//! Lexical and vector hits return separately. Merging them here would hide a
//! vector-side outage inside a plausible-looking lexical result set, and the
//! caller could not tell a degraded read from a complete one.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchQuery {
    pub text: String,
    /// Required, not an optional post-filter: an un-namespaced scan leaks.
    pub namespace: String,
    /// The namespaces to search. Absent means `[namespace]`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub namespaces: Option<Vec<String>>,
    pub limit: i64,
}

impl SearchQuery {
    #[must_use]
    pub fn new(text: impl Into<String>, namespace: impl Into<String>, limit: i64) -> Self {
        Self {
            text: text.into(),
            namespace: namespace.into(),
            namespaces: None,
            limit,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SearchHit {
    pub id: String,
    pub score: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchOk {
    pub lexical: Vec<SearchHit>,
    pub vector: Vec<SearchHit>,
    pub degraded: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub degraded_reason: Option<String>,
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

/// The backend seam the recall pipeline searches through.
///
/// The Node interface is async because its single implementation reads the
/// filesystem; the port here is synchronous and the service layer supplies the
/// corpus. A `SearchBackend` is still allowed to fail: `Err` is the total
/// failure a caller must be able to tell from an empty corpus.
pub trait SearchBackend {
    fn search(&mut self, query: &SearchQuery) -> SearchOutcome;
    /// Rebuilds the lexical index for a namespace from the corpus.
    fn reindex(&mut self, namespace: &str) -> usize;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wire_shape_carries_the_camel_case_reason_only_when_present() {
        let ok = SearchOk {
            lexical: vec![SearchHit {
                id: "a".to_owned(),
                score: 1.5,
            }],
            vector: Vec::new(),
            degraded: false,
            degraded_reason: None,
        };
        assert_eq!(
            serde_json::to_string(&ok).unwrap_or_else(|error| panic!("{error}")),
            "{\"lexical\":[{\"id\":\"a\",\"score\":1.5}],\"vector\":[],\"degraded\":false}"
        );
        let degraded = SearchOk {
            degraded: true,
            degraded_reason: Some("unreachable: down".to_owned()),
            ..ok
        };
        assert_eq!(
            serde_json::to_string(&degraded).unwrap_or_else(|error| panic!("{error}")),
            "{\"lexical\":[{\"id\":\"a\",\"score\":1.5}],\"vector\":[],\"degraded\":true,\"degradedReason\":\"unreachable: down\"}"
        );
    }

    #[test]
    fn a_query_serialises_with_the_optional_read_set() {
        let bare = SearchQuery::new("x", "team", 5);
        assert_eq!(
            serde_json::to_string(&bare).unwrap_or_else(|error| panic!("{error}")),
            "{\"text\":\"x\",\"namespace\":\"team\",\"limit\":5}"
        );
        let multiple = SearchQuery {
            namespaces: Some(vec!["alpha".to_owned(), "beta".to_owned()]),
            ..bare
        };
        assert_eq!(
            serde_json::to_string(&multiple).unwrap_or_else(|error| panic!("{error}")),
            "{\"text\":\"x\",\"namespace\":\"team\",\"namespaces\":[\"alpha\",\"beta\"],\"limit\":5}"
        );
    }
}
