use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use crate::core::graph::types::Node;
use crate::core::search::bm25::Bm25Index;
use crate::core::search::nodes::text_of;
use crate::core::search::port::{SearchBackend, SearchHit, SearchOk, SearchOutcome, SearchQuery};
use crate::core::source::{MapSource, MemorySource};
use crate::core::temporal::is_indexable;
use crate::store::port::{StorageLike, StoreError};

use super::read::check_deadline;
use super::{MemoryService, NodeView};
use crate::service::fault::Fault;

#[derive(Clone, Debug)]
pub struct Ranked {
    pub node: Node,
    pub score: f64,
    pub lexical_rank: Option<usize>,
}

#[derive(Clone, Debug, Default)]
pub struct Ranking {
    pub hits: Vec<Ranked>,
}

impl<S: StorageLike + 'static> MemoryService<S> {
    pub async fn search_lexical(
        &self,
        p: crate::core::access::Permit<'_, crate::core::access::Read>,
        view: NodeView,
        text: &str,
        limit: usize,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<Ranking, Fault> {
        self.check_graph(p)?;
        check_deadline(deadline)?;
        let nodes = self.visible_nodes(view, deadline).await?;
        if limit == 0 {
            return Ok(Ranking::default());
        }
        let hits: Vec<Ranked> = lexical_arm(&nodes, text, limit, deadline)?
            .into_iter()
            .enumerate()
            .map(|(i, (node, score))| Ranked {
                node,
                score,
                lexical_rank: Some(i + 1),
            })
            .collect();
        Ok(Ranking { hits })
    }
}

fn lexical_arm(
    nodes: &[Node],
    text: &str,
    limit: usize,
    deadline: Option<tokio::time::Instant>,
) -> Result<Vec<(Node, f64)>, Fault> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let mut docs: Vec<(&str, Cow<'_, str>)> = Vec::new();
    for (idx, node) in nodes.iter().enumerate() {
        if idx & 255 == 0 {
            check_deadline(deadline)?;
        }
        if let Some(body) = text_of(node) {
            docs.push((node.id.as_str(), body));
        }
    }
    let mut index = Bm25Index::new();
    index.replace(&docs);
    let by_id: HashMap<&str, &Node> = nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    Ok(index
        .search(text, i64::try_from(limit).unwrap_or(i64::MAX))
        .into_iter()
        .filter_map(|(id, score)| by_id.get(id.as_str()).map(|n| ((*n).clone(), score)))
        .collect())
}

pub async fn snapshot<S: StorageLike>(storage: &S, ns: &str) -> Result<MapSource, StoreError> {
    let mut src = MapSource::new();
    for file in storage.read_all_memories(Some(ns)).await? {
        src.push(file);
    }
    Ok(src)
}

#[must_use]
pub(super) fn bm25_of(source: &MapSource, ns: &str) -> Bm25Index {
    let part = source.memories(ns);
    let docs: Vec<(&str, &str)> = part
        .iter()
        .filter(|memory| is_indexable(&memory.frontmatter))
        .map(|memory| {
            (
                memory.frontmatter.id().unwrap_or_default(),
                memory.content.as_str(),
            )
        })
        .collect();
    let mut index = Bm25Index::new();
    index.replace(&docs);
    index
}

pub struct ArmedSearch<'a> {
    source: &'a MapSource,
    indexes: BTreeMap<String, Arc<Bm25Index>>,
    lexical: Option<Lexical>,
}

struct Lexical {
    key: String,
    text: String,
    limit: i64,
    hits: Vec<(String, f64)>,
}

impl<'a> ArmedSearch<'a> {
    #[must_use]
    pub fn new(source: &'a MapSource) -> Self {
        Self {
            source,
            indexes: BTreeMap::new(),
            lexical: None,
        }
    }

    #[must_use]
    pub fn with_lexical(
        mut self,
        key: &str,
        text: &str,
        limit: i64,
        hits: Vec<(String, f64)>,
    ) -> Self {
        self.lexical = Some(Lexical {
            key: key.to_owned(),
            text: text.to_owned(),
            limit,
            hits,
        });
        self
    }

    #[must_use]
    pub fn primed(mut self, key: String, index: Arc<Bm25Index>) -> Self {
        self.indexes.insert(key, index);
        self
    }

    fn rebuild(&mut self, ns: &str) -> usize {
        let index = bm25_of(self.source, ns);
        let size = index.size();
        self.indexes.insert(ns.to_owned(), Arc::new(index));
        size
    }
}

impl SearchBackend for ArmedSearch<'_> {
    fn search(&mut self, query: &SearchQuery) -> SearchOutcome {
        if query.namespace.trim().is_empty() {
            return SearchOutcome::Err {
                error: "a namespace is required".to_owned(),
            };
        }
        if query.limit <= 0 {
            return SearchOutcome::Ok(SearchOk {
                lexical: Vec::new(),
            });
        }
        let key = query.namespace.clone();
        if !self.indexes.contains_key(&key) {
            self.rebuild(&key);
        }
        let Some(index) = self.indexes.get(&key) else {
            return SearchOutcome::Err {
                error: "lexical search failed: index missing after a rebuild".to_owned(),
            };
        };
        let hits = match self.lexical.take() {
            Some(l) if l.key == key && l.text == query.text && l.limit == query.limit => l.hits,
            _ => index.search(&query.text, query.limit),
        };
        let lexical = hits
            .into_iter()
            .map(|(id, score)| SearchHit { id, score })
            .collect();
        SearchOutcome::Ok(SearchOk { lexical })
    }

    fn reindex(&mut self, namespace: &str) -> usize {
        self.rebuild(namespace)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn armed(source: &MapSource) -> (ArmedSearch<'_>, String) {
        let key = "ns".to_owned();
        let mut index = Bm25Index::new();
        index.replace(&[("m1", "amber renderer deploys to fly")]);
        (
            ArmedSearch::new(source).primed(key.clone(), Arc::new(index)),
            key,
        )
    }

    fn lexical_ids(search: &mut ArmedSearch<'_>, text: &str, limit: i64) -> Vec<String> {
        let q = SearchQuery::new(text, "ns", limit);
        match search.search(&q) {
            SearchOutcome::Ok(ok) => ok.lexical.into_iter().map(|h| h.id).collect(),
            SearchOutcome::Err { error } => panic!("{error}"),
        }
    }

    #[test]
    fn precomputed_lexical_hits_answer_the_matching_query() {
        let source = MapSource::new();
        let (search, key) = armed(&source);
        let mut search = search.with_lexical(&key, "amber", 5, vec![("pre".to_owned(), 1.0)]);
        assert_eq!(lexical_ids(&mut search, "amber", 5), ["pre"]);
    }

    #[test]
    fn a_different_query_searches_the_index_instead() {
        let source = MapSource::new();
        let (search, key) = armed(&source);
        let mut search = search.with_lexical(&key, "amber", 5, vec![("pre".to_owned(), 1.0)]);
        assert_eq!(lexical_ids(&mut search, "renderer", 5), ["m1"]);
        let (search, key) = armed(&source);
        let mut search = search.with_lexical(&key, "amber", 3, vec![("pre".to_owned(), 1.0)]);
        assert_eq!(lexical_ids(&mut search, "amber", 5), ["m1"]);
    }
}
