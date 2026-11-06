//! The in-process lexical search backend (ported from
//! `apps/server/src/search/local.ts`).
//!
//! The lexical index is per namespace set, so a query cannot reach another
//! namespace's documents even before the caller filters. A multi-namespace
//! read set gets one index over the union corpus rather than one per namespace:
//! BM25 scores from two indexes are not comparable, since IDF uses each index's
//! own document count.
//!
//! Two Node responsibilities stay with the service layer, because both are I/O:
//!
//! - the vector half. `search` here always answers `vector: []` with
//!   `degraded: false`, which is exactly what the Node backend does when no
//!   embeddings client is configured; the service arms it with the sidecar read
//!   and the embed call;
//! - the Postgres projection-revision purge, which Node performs when the
//!   revision key changes. `invalidate_all` is that purge, exposed for the
//!   caller that owns the revision key.
//!
//! `isIndexable` filters the corpus at index time — the interval check belongs
//! on the read path where the caller's `asOf` instant is known, so a superseded
//! record stays indexed and history stays reachable.

use std::collections::BTreeMap;

use crate::js_text::js_trim;
use crate::namespaces::{namespace_set, namespace_set_key};
use crate::search::bm25::Bm25Index;
use crate::search::port::{SearchBackend, SearchHit, SearchOk, SearchOutcome, SearchQuery};
use crate::source::MemorySource;
use crate::temporal::is_indexable;

pub struct LocalSearchBackend<'a> {
    source: &'a dyn MemorySource,
    indexes: BTreeMap<String, Bm25Index>,
}

impl<'a> LocalSearchBackend<'a> {
    #[must_use]
    pub fn new(source: &'a dyn MemorySource) -> Self {
        Self {
            source,
            indexes: BTreeMap::new(),
        }
    }

    /// Drops every cached index; the caller does this when a store revision key
    /// changes under it (the Postgres path in Node).
    pub fn invalidate_all(&mut self) {
        self.indexes.clear();
    }

    fn rebuild(&mut self, set: &[String]) -> usize {
        let mut docs: Vec<(String, String)> = Vec::new();
        for namespace in set {
            for memory in self.source.read_all_memories(namespace) {
                if !is_indexable(&memory.frontmatter) {
                    continue;
                }
                let id = memory.frontmatter.id().unwrap_or_default().to_owned();
                docs.push((id, memory.content));
            }
        }
        let mut index = Bm25Index::new();
        index.replace(&docs);
        let size = index.size();
        self.indexes.insert(namespace_set_key(set), index);
        size
    }
}

impl SearchBackend for LocalSearchBackend<'_> {
    fn reindex(&mut self, namespace: &str) -> usize {
        let keys: Vec<String> = self.indexes.keys().cloned().collect();
        for key in keys {
            if key != namespace && key.split('\u{0}').any(|part| part == namespace) {
                self.indexes.remove(&key);
            }
        }
        self.rebuild(&[namespace.to_owned()])
    }

    fn search(&mut self, query: &SearchQuery) -> SearchOutcome {
        if js_trim(&query.namespace).is_empty() {
            return SearchOutcome::Err {
                error: "a namespace is required".to_owned(),
            };
        }
        if query.limit <= 0 {
            return SearchOutcome::Ok(SearchOk {
                lexical: Vec::new(),
                vector: Vec::new(),
                degraded: false,
                degraded_reason: None,
            });
        }
        let set = match &query.namespaces {
            Some(namespaces) => namespace_set(namespaces),
            None => namespace_set(std::slice::from_ref(&query.namespace)),
        };

        let key = namespace_set_key(&set);
        if !self.indexes.contains_key(&key) {
            self.rebuild(&set);
        }
        // The lexical half is the floor. In Node a throw here is a failed
        // search rather than a degraded one, because nothing else can answer;
        // the Rust index holds no fallible step, so the arm has no reachable
        // error and the outcome is always `Ok`.
        let Some(index) = self.indexes.get(&key) else {
            return SearchOutcome::Err {
                error: "lexical search failed: index missing after a rebuild".to_owned(),
            };
        };
        let lexical: Vec<SearchHit> = index
            .search(&query.text, query.limit)
            .into_iter()
            .map(|(id, score)| SearchHit { id, score })
            .collect();
        SearchOutcome::Ok(SearchOk {
            lexical,
            vector: Vec::new(),
            degraded: false,
            degraded_reason: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::MapSource;
    use crate::types::{MemoryCategory, MemoryFile, MemoryFrontmatter};

    fn file(id: &str, content: &str, namespace: &str) -> MemoryFile {
        MemoryFile {
            locator: format!("{namespace}/{id}.md"),
            frontmatter: MemoryFrontmatter::new(
                id,
                MemoryCategory::Fact,
                "2026-03-01T00:00:00.000Z",
                "2026-03-01T00:00:00.000Z",
                "test",
                namespace,
            ),
            content: content.to_owned(),
        }
    }

    fn file_with(id: &str, content: &str, namespace: &str, key: &str, value: &str) -> MemoryFile {
        let mut file = file(id, content, namespace);
        file.frontmatter.set(key, value);
        file
    }

    fn ids(outcome: &SearchOutcome) -> Vec<String> {
        match outcome {
            SearchOutcome::Ok(ok) => ok.lexical.iter().map(|hit| hit.id.clone()).collect(),
            SearchOutcome::Err { error } => panic!("search failed: {error}"),
        }
    }

    #[test]
    fn a_lexical_query_matches_on_term_overlap() {
        let mut source = MapSource::new();
        source.push(file("a", "the staging cluster runs on port 3000", "team"));
        let mut backend = LocalSearchBackend::new(&source);
        let outcome = backend.search(&SearchQuery::new("staging port", "team", 5));
        assert!(outcome.is_ok());
        assert_eq!(ids(&outcome), ["a"]);
        match outcome {
            SearchOutcome::Ok(ok) => {
                assert!(ok.vector.is_empty());
                assert!(!ok.degraded);
            }
            SearchOutcome::Err { .. } => unreachable!("asserted ok above"),
        }
    }

    #[test]
    fn a_query_in_one_namespace_never_reaches_another() {
        let mut source = MapSource::new();
        source.push(file(
            "alpha-doc",
            "the staging cluster runs on port 3000",
            "alpha",
        ));
        source.push(file(
            "beta-doc",
            "the staging cluster runs on port 3000",
            "beta",
        ));
        let mut backend = LocalSearchBackend::new(&source);
        let outcome = backend.search(&SearchQuery::new("staging port", "alpha", 5));
        assert_eq!(ids(&outcome), ["alpha-doc"]);
    }

    #[test]
    fn a_superseded_memory_stays_indexed_so_history_remains_reachable() {
        let mut source = MapSource::new();
        source.push(file_with(
            "old",
            "the staging cluster runs on port 3000",
            "team",
            "status",
            "superseded",
        ));
        let mut backend = LocalSearchBackend::new(&source);
        let outcome = backend.search(&SearchQuery::new("staging port", "team", 5));
        assert_eq!(
            ids(&outcome).len(),
            1,
            "the interval filter belongs on the read path"
        );
    }

    #[test]
    fn archived_and_forgotten_memories_are_not_indexed_at_all() {
        let mut source = MapSource::new();
        source.push(file_with(
            "gone",
            "the staging cluster runs on port 3000",
            "team",
            "status",
            "archived",
        ));
        source.push(file_with(
            "erased",
            "the staging cluster runs on port 4000",
            "team",
            "status",
            "forgotten",
        ));
        let mut backend = LocalSearchBackend::new(&source);
        let outcome = backend.search(&SearchQuery::new("staging port", "team", 5));
        assert!(
            ids(&outcome).is_empty(),
            "no instant restores an administrative removal"
        );
    }

    #[test]
    fn a_blank_namespace_is_a_failed_search_not_an_empty_one() {
        let mut source = MapSource::new();
        source.push(file("a", "anything", "team"));
        let mut backend = LocalSearchBackend::new(&source);
        assert!(!backend.search(&SearchQuery::new("x", "  ", 5)).is_ok());
    }

    #[test]
    fn an_empty_corpus_is_an_empty_success_not_a_failure() {
        let source = MapSource::new();
        let mut backend = LocalSearchBackend::new(&source);
        let outcome = backend.search(&SearchQuery::new("anything", "team", 5));
        assert!(outcome.is_ok());
        assert!(ids(&outcome).is_empty());
        match outcome {
            SearchOutcome::Ok(ok) => assert!(!ok.degraded),
            SearchOutcome::Err { .. } => unreachable!("asserted ok above"),
        }
    }

    #[test]
    fn a_memory_written_after_a_search_is_findable_after_reindex() {
        let source = MapSource::new();
        let mut backend = LocalSearchBackend::new(&source);
        assert!(ids(&backend.search(&SearchQuery::new("x", "team", 1))).is_empty());
        // The source is a snapshot the caller owns; a new record arrives by
        // handing the backend a source that has it.
        let mut updated = MapSource::new();
        updated.push(file(
            "later",
            "a newly written memory about pipelines",
            "team",
        ));
        let mut backend = LocalSearchBackend::new(&updated);
        assert_eq!(backend.reindex("team"), 1);
        let outcome = backend.search(&SearchQuery::new("pipelines", "team", 5));
        assert_eq!(ids(&outcome), ["later"]);
    }

    fn namespace_set_query(text: &str) -> SearchQuery {
        SearchQuery {
            text: text.to_owned(),
            namespace: "alpha".to_owned(),
            namespaces: Some(vec!["alpha".to_owned(), "beta".to_owned()]),
            limit: 5,
        }
    }

    #[test]
    fn a_multi_namespace_query_searches_one_lexical_index_over_the_union_corpus() {
        let mut source = MapSource::new();
        source.push(file(
            "mine",
            "the vault rotates its sealing key nightly",
            "alpha",
        ));
        source.push(file(
            "shared",
            "the vault holds the sealing key for prod",
            "beta",
        ));
        source.push(file(
            "hers",
            "the vault sealing key is on alice's laptop",
            "gamma",
        ));
        let mut backend = LocalSearchBackend::new(&source);
        let mut outcome_ids = ids(&backend.search(&namespace_set_query("sealing key")));
        outcome_ids.sort();
        assert_eq!(outcome_ids, ["mine", "shared"]);
    }

    #[test]
    fn identical_content_scores_identically_in_a_multi_namespace_index() {
        let mut source = MapSource::new();
        source.push(file(
            "mine",
            "quokka sightings logged on the island",
            "alpha",
        ));
        source.push(file(
            "shared",
            "quokka sightings logged on the island",
            "beta",
        ));
        for index in 0..20 {
            source.push(file(
                &format!("filler-{index}"),
                &format!("namespace note number {index} about deployments"),
                "beta",
            ));
        }
        let mut backend = LocalSearchBackend::new(&source);
        let outcome = backend.search(&namespace_set_query("quokka"));
        match outcome {
            SearchOutcome::Ok(ok) => {
                let mine = ok
                    .lexical
                    .iter()
                    .find(|hit| hit.id == "mine")
                    .map(|hit| hit.score);
                let shared = ok
                    .lexical
                    .iter()
                    .find(|hit| hit.id == "shared")
                    .map(|hit| hit.score);
                assert_eq!(
                    mine, shared,
                    "identical content scores identically across the union index"
                );
            }
            SearchOutcome::Err { error } => panic!("search failed: {error}"),
        }
    }

    #[test]
    fn reindexing_one_namespace_refreshes_each_set_that_contains_it() {
        let mut source = MapSource::new();
        source.push(file("mine", "a note about pipelines", "alpha"));
        let mut backend = LocalSearchBackend::new(&source);
        assert_eq!(
            ids(&backend.search(&namespace_set_query("pipelines"))).len(),
            1
        );

        let mut grown = MapSource::new();
        grown.push(file("mine", "a note about pipelines", "alpha"));
        grown.push(file("shared", "a note about pipelines", "beta"));
        let mut backend = LocalSearchBackend::new(&grown);
        backend.reindex("beta");
        assert_eq!(
            ids(&backend.search(&namespace_set_query("pipelines"))).len(),
            2
        );
    }

    #[test]
    fn invalidate_all_drops_every_cached_index() {
        let mut source = MapSource::new();
        source.push(file("a", "the staging cluster", "team"));
        let mut backend = LocalSearchBackend::new(&source);
        assert_eq!(
            ids(&backend.search(&SearchQuery::new("staging", "team", 5))).len(),
            1
        );
        backend.invalidate_all();
        assert!(backend.indexes.is_empty());
    }
}
