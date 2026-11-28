//! Test fixtures shared by the recall unit lanes: an in-memory corpus, the
//! request builder and the two entry points (graph-less and full) the Node
//! suite's `fixture()` helper provided.
//!
//! Items are `pub(super)` so both lane files can `use super::fixtures::*;`
//! without the helper duplication a narrower split would force.

use super::*;
use crate::core::graph::store::{build_view, live_corpus};
use crate::core::graph::traverse::GraphView;
use crate::core::namespaces::namespace_set;
use crate::core::search::local::LocalSearchBackend;
use crate::core::source::MapSource;
use crate::core::types::MemoryFrontmatter;

pub(super) const MAR: &str = "2026-03-01T00:00:00.000Z";
pub(super) const JUN: &str = "2026-06-01T00:00:00.000Z";
pub(super) const JUL_MS: f64 = 1_783_814_400_000.0; // 2026-07-09
pub(super) const APR_MS: f64 = 1_775_001_600_000.0; // 2026-04-01

pub(super) fn mem(id: &str, content: &str, namespace: &str, over: &[(&str, Value)]) -> MemoryFile {
    let mut frontmatter = MemoryFrontmatter::new(id, "fact", MAR, MAR, "test", namespace);
    for (key, value) in over {
        frontmatter.set(*key, value.clone());
    }
    MemoryFile {
        locator: format!("{namespace}/memories/2026-03-01/{id}.md"),
        frontmatter,
        content: content.to_owned(),
    }
}

pub(super) fn source_of(files: &[MemoryFile]) -> MapSource {
    let mut source = MapSource::new();
    for file in files {
        source.push(file.clone());
    }
    source
}

pub(super) fn request(namespace: &str) -> RecallRequest {
    RecallRequest::new("staging port", namespace)
        .with_limit(10)
        .with_budget(4000, 1000)
}

pub(super) fn run(source: &MapSource, request: &RecallRequest) -> Result<RecallResult, RankError> {
    run_full(source, request, None, None, None, None)
}

pub(super) fn run_full<'a>(
    source: &'a MapSource,
    request: &RecallRequest,
    graph: Option<&'a GraphView>,
    graph_options: Option<&'a GraphRecallOptions>,
    profile: Option<&'a str>,
    aliases: Option<&'a AliasTable>,
) -> Result<RecallResult, RankError> {
    let mut search = LocalSearchBackend::new(source);
    let deps = RecallDeps {
        source,
        search: &mut search,
        mmr_lambda: 0.7,
        now_ms: JUL_MS,
        graph,
        graph_options: graph_options.copied(),
        profile,
        aliases,
        entities: None,
        vocab: &crate::memory::FIXTURE,
    };
    recall(deps, request, None)
}

pub(super) fn ids(result: &RecallResult) -> Vec<String> {
    result
        .included_memories
        .iter()
        .map(|memory| memory.id.clone())
        .collect()
}

pub(super) fn ok(result: &RecallResult) -> bool {
    !result.context.is_empty()
}

pub(super) fn graph_view_for(source: &MapSource, namespaces: &[String]) -> GraphView {
    build_view(
        &live_corpus(source, &namespace_set(namespaces)),
        None,
        &crate::memory::FIXTURE,
    )
}

pub(super) fn graph_options() -> GraphRecallOptions {
    GraphRecallOptions {
        max_hops: 3,
        beam_width: 16,
        min_score: 0.05,
        max_nodes: 200,
        hop_decay: 0.85,
        as_of_ms: JUL_MS,
    }
}
