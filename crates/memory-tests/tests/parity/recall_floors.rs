//! The recall parity-floor lane.
//!
//! Two sources of truth, in this order:
//!
//! 1. `fixtures/parity/baseline.json` — the *existing* floor, recorded
//!    by the Node lane before this port existed. It is asserted as a floor with
//!    the same tolerance the Node lane uses (±0.05) and is **never
//!    re-baselined** by this port: a number that moved here would be a finding,
//!    not a new baseline.
//! 2. `fixtures/parity/recall-vectors.json` — generated from the running Node
//!    pipeline by `apps/server/scripts/generate-recall-vectors.mjs`. Every
//!    ranked id list the Node engine produced, for both labelled sets and both
//!    configurations, is replayed here and asserted id-for-id, together with
//!    `seedCount`/`expandedCount` for the traversal configuration. The score
//!    floor sets the minimum acceptable recall; the id lists are what makes a near-miss (a
//!    ranking that still clears the floor while answering differently)
//!    impossible to ship silently.
//!
//! Both sets' corpora are ASCII, all their records share one `created` stamp and
//! none carries `importance` or `accessCount`, so the boost factors are common
//! to every candidate and the instant the run is pinned to cannot move the
//! ranking; the lane pins the recorded instant anyway.

use memory_core::graph::store::{build_view, live_corpus};
use memory_core::graph::traverse::TraversalOptions;
use memory_core::js_json::JsonValue;
use memory_core::recall::{RecallDeps, RecallRequest, recall};
use memory_core::search::local::LocalSearchBackend;
use memory_core::source::MapSource;
use memory_core::types::{MemoryCategory, MemoryFile, MemoryFrontmatter};

const QUERIES: &str = include_str!("../../../../fixtures/parity/queries.json");
const BASELINE: &str = include_str!("../../../../fixtures/parity/baseline.json");
const GRAPH_QUERIES: &str = include_str!("../../../../fixtures/parity/graph-queries.json");
const VECTORS: &str = include_str!("../../../../fixtures/parity/recall-vectors.json");

const K: usize = 5;
const BUDGET_CHARS: i64 = 8000;
const BUDGET_TOKENS: i64 = 2000;
const NAMESPACE: &str = "parity";
const AS_OF: &str = "2026-03-01T00:00:00.000Z";
/// `Date.parse("2026-03-01T00:00:00.000Z")`, the instant every recorded run was
/// pinned to. The predicate module's reader is crate-private, so the lane
/// carries the number with the wall-clock value named next to it.
const AS_OF_MS: f64 = 1_772_323_200_000.0;

fn json(text: &str, what: &str) -> JsonValue {
    match JsonValue::from_json_str(text) {
        Ok(value) => value,
        Err(error) => panic!("{what} is not JSON: {error}"),
    }
}

fn array<'a>(value: &'a JsonValue, path: &str) -> &'a [JsonValue] {
    match value.as_array() {
        Some(items) => items,
        None => panic!("{path} is not an array"),
    }
}

fn field<'a>(value: &'a JsonValue, key: &str, path: &str) -> &'a JsonValue {
    match value.get(key) {
        Some(field) => field,
        None => panic!("{path}.{key} is missing"),
    }
}

fn text_of(value: &JsonValue, path: &str) -> String {
    match value.as_str() {
        Some(text) => text.to_owned(),
        None => panic!("{path} is not a string"),
    }
}

fn bool_of(value: &JsonValue, path: &str) -> bool {
    match value.as_bool() {
        Some(flag) => flag,
        None => panic!("{path} is not a boolean"),
    }
}

fn number_of(value: &JsonValue, path: &str) -> f64 {
    match value.as_f64() {
        Some(number) => number,
        None => panic!("{path} is not a number"),
    }
}

/// A labelled set: the corpus a set declares and its queries.
struct LabelledSet {
    corpus: Vec<MemoryFile>,
    queries: Vec<(String, Vec<String>)>,
}

fn labelled_set(raw: &str, what: &str) -> LabelledSet {
    let value = json(raw, what);
    let corpus = array(field(&value, "corpus", what), "corpus")
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let at = format!("corpus[{index}]");
            let mut frontmatter = MemoryFrontmatter::new(
                text_of(field(entry, "id", &at), &format!("{at}.id")),
                MemoryCategory::parse(&text_of(
                    field(entry, "category", &at),
                    &format!("{at}.category"),
                ))
                .unwrap_or(MemoryCategory::Fact),
                AS_OF,
                AS_OF,
                "parity",
                NAMESPACE,
            );
            if let Some(entity_ref) = entry.get("entityRef") {
                frontmatter.set("entityRef", text_of(entity_ref, &format!("{at}.entityRef")));
            }
            if let Some(attributes) = entry.get("structuredAttributes") {
                frontmatter.set("structuredAttributes", attributes.clone());
            }
            if let Some(links) = entry.get("links") {
                frontmatter.set("links", links.clone());
            }
            if let Some(thread) = entry.get("threadId") {
                frontmatter.set("threadId", text_of(thread, &format!("{at}.threadId")));
            }
            let id = frontmatter.id().unwrap_or_default().to_owned();
            MemoryFile {
                locator: format!("{NAMESPACE}/memories/2026-03-01/{id}.md"),
                frontmatter,
                content: text_of(field(entry, "content", &at), &format!("{at}.content")),
            }
        })
        .collect();
    let queries = array(field(&value, "queries", what), "queries")
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let at = format!("queries[{index}]");
            (
                text_of(field(entry, "query", &at), &format!("{at}.query")),
                array(
                    field(entry, "expectedIds", &at),
                    &format!("{at}.expectedIds"),
                )
                .iter()
                .enumerate()
                .map(|(id_index, id)| text_of(id, &format!("{at}.expectedIds[{id_index}]")))
                .collect(),
            )
        })
        .collect();
    LabelledSet { corpus, queries }
}

fn source_of(corpus: &[MemoryFile]) -> MapSource {
    let mut source = MapSource::new();
    for file in corpus {
        source.push(file.clone());
    }
    source
}

/// One query's outcome: the ranked ids the pipeline answered with, plus the
/// stage counts the traversal configuration moves.
struct QueryOutcome {
    ranked: Vec<String>,
    seed_count: usize,
    expanded_count: usize,
}

fn run_query(
    source: &MapSource,
    query: &str,
    graph: Option<&memory_core::graph::traverse::GraphView>,
    graph_options: Option<&TraversalOptions>,
) -> QueryOutcome {
    let mut search = LocalSearchBackend::new(source);
    let deps = RecallDeps {
        source,
        search: &mut search,
        mmr_lambda: 0.7,
        now_ms: AS_OF_MS,
        graph,
        graph_options: graph_options.copied(),
        profile: None,
        aliases: None,
    };
    let request = RecallRequest {
        as_of_ms: Some(deps.now_ms),
        limit: Some(K as i64),
        budget_chars: BUDGET_CHARS,
        budget_tokens: BUDGET_TOKENS,
        ..RecallRequest::new(query, NAMESPACE)
    };
    match recall(deps, &request) {
        Ok(result) => QueryOutcome {
            ranked: result
                .included_memories
                .iter()
                .map(|memory| memory.id.clone())
                .collect(),
            seed_count: result.seed_count,
            expanded_count: result.expanded_count,
        },
        Err(error) => panic!("recall failed for {query:?}: {error}"),
    }
}

fn graph_options() -> TraversalOptions {
    TraversalOptions {
        max_hops: 3,
        beam_width: 16,
        min_score: 0.05,
        max_nodes: 400,
        hop_decay: 0.85,
        as_of_ms: AS_OF_MS,
    }
}

struct Score {
    recall_at_k: f64,
    mrr: f64,
    misses: Vec<String>,
}

fn score(source: &MapSource, queries: &[(String, Vec<String>)]) -> Score {
    let mut hits = 0usize;
    let mut reciprocal = 0.0f64;
    let mut misses: Vec<String> = Vec::new();
    for (query, expected) in queries {
        let outcome = run_query(source, query, None, None);
        let rank = outcome
            .ranked
            .iter()
            .position(|id| expected.iter().any(|expected_id| expected_id == id));
        match rank {
            Some(position) => {
                hits += 1;
                reciprocal += 1.0 / (position as f64 + 1.0);
            }
            None => misses.push(query.clone()),
        }
    }
    Score {
        recall_at_k: hits as f64 / queries.len() as f64,
        mrr: reciprocal / queries.len() as f64,
        misses,
    }
}

#[test]
fn the_labelled_set_is_well_formed_and_every_expected_id_exists_in_the_corpus() {
    let set = labelled_set(QUERIES, "queries.json");
    assert!(set.queries.len() >= 20, "a set this small proves little");
    let ids: Vec<&str> = set
        .corpus
        .iter()
        .filter_map(|file| file.frontmatter.id())
        .collect();
    for (query, expected) in &set.queries {
        assert!(!expected.is_empty(), "{query} has no expected answer");
        for id in expected {
            assert!(
                ids.iter().any(|known| known == id),
                "{query} expects {id}, which is not in the corpus"
            );
        }
    }
    let graph_set = labelled_set(GRAPH_QUERIES, "graph-queries.json");
    assert!(!graph_set.queries.is_empty());
    let graph_ids: Vec<&str> = graph_set
        .corpus
        .iter()
        .filter_map(|file| file.frontmatter.id())
        .collect();
    for (query, expected) in &graph_set.queries {
        for id in expected {
            assert!(
                graph_ids.iter().any(|known| known == id),
                "{query} expects {id}"
            );
        }
    }
}

#[test]
fn recall_quality_meets_the_existing_baseline_and_is_never_re_baselined() {
    let baseline = json(BASELINE, "baseline.json");
    let floor_recall = number_of(
        field(&baseline, "recallAtK", "baseline"),
        "baseline.recallAtK",
    );
    let floor_mrr = number_of(field(&baseline, "mrr", "baseline"), "baseline.mrr");
    // This baseline remains the historical Node run; its engine branding is
    // provenance, not a property of the implementation under test.
    let set = labelled_set(QUERIES, "queries.json");
    let source = source_of(&set.corpus);
    let result = score(&source, &set.queries);

    assert!(
        result.recall_at_k >= floor_recall - 0.05,
        "recall@{K} fell to {:.3} from a baseline of {:.3}. Missed: {}",
        result.recall_at_k,
        floor_recall,
        result.misses.join("; ")
    );
    assert!(
        result.mrr >= floor_mrr - 0.05,
        "MRR fell to {:.3} from a baseline of {:.3}",
        result.mrr,
        floor_mrr
    );
    assert_eq!(
        result.recall_at_k, floor_recall,
        "the port reproduces the recorded score exactly; a lower-but-passing value means the floor was not re-recorded but the ranking moved"
    );
    assert_eq!(
        result.mrr, floor_mrr,
        "the port reproduces the recorded MRR exactly"
    );
}

#[test]
fn scoring_is_deterministic_across_runs() {
    let set = labelled_set(QUERIES, "queries.json");
    let source = source_of(&set.corpus);
    let a = score(&source, &set.queries);
    let b = score(&source, &set.queries);
    assert_eq!(a.recall_at_k, b.recall_at_k);
    assert_eq!(a.mrr, b.mrr);
}

#[test]
fn every_recorded_node_ranking_replays_id_for_id() {
    let vectors = json(VECTORS, "recall-vectors.json");
    let sets = array(field(&vectors, "sets", "recall-vectors"), "sets");
    assert_eq!(sets.len(), 2, "both labelled sets are recorded");
    let mut replayed = 0usize;

    for (set_index, set_node) in sets.iter().enumerate() {
        let set_at = format!("sets[{set_index}]");
        let name = text_of(field(set_node, "name", &set_at), &format!("{set_at}.name"));
        let raw = match name.as_str() {
            "parity" => QUERIES,
            "graph" => GRAPH_QUERIES,
            other => panic!("unexpected set {other}"),
        };
        let set = labelled_set(raw, &name);
        let source = source_of(&set.corpus);
        let options = graph_options();

        for (config_index, config) in array(
            field(set_node, "configs", &set_at),
            &format!("{set_at}.configs"),
        )
        .iter()
        .enumerate()
        {
            let config_at = format!("{set_at}.configs[{config_index}]");
            let config_name = text_of(
                field(config, "config", &config_at),
                &format!("{config_at}.config"),
            );
            let view = if config_name == "no-graph" {
                None
            } else {
                Some(build_view(
                    &live_corpus(&source, &[NAMESPACE.to_owned()]),
                    None,
                ))
            };
            let recorded_queries = array(
                field(config, "queries", &config_at),
                &format!("{config_at}.queries"),
            );
            assert_eq!(
                recorded_queries.len(),
                set.queries.len(),
                "{name}/{config_name}: the recording covers every query"
            );

            let mut hits = 0usize;
            let mut reciprocal = 0.0f64;
            for (query_index, recorded) in recorded_queries.iter().enumerate() {
                let query_at = format!("{config_at}.queries[{query_index}]");
                let query = text_of(
                    field(recorded, "query", &query_at),
                    &format!("{query_at}.query"),
                );
                let expected_ranked: Vec<String> = array(
                    field(recorded, "ranked", &query_at),
                    &format!("{query_at}.ranked"),
                )
                .iter()
                .enumerate()
                .map(|(index, id)| text_of(id, &format!("{query_at}.ranked[{index}]")))
                .collect();
                let outcome = run_query(&source, &query, view.as_ref(), Some(&options));
                assert_eq!(
                    outcome.ranked, expected_ranked,
                    "{name}/{config_name}: {query:?} ranked differently"
                );
                if config_name != "no-graph" {
                    assert_eq!(
                        outcome.seed_count as f64,
                        number_of(
                            field(recorded, "seedCount", &query_at),
                            &format!("{query_at}.seedCount")
                        ),
                        "{name}/{config_name}: {query:?} seed count"
                    );
                    assert_eq!(
                        outcome.expanded_count as f64,
                        number_of(
                            field(recorded, "expandedCount", &query_at),
                            &format!("{query_at}.expandedCount")
                        ),
                        "{name}/{config_name}: {query:?} expanded count"
                    );
                }
                if bool_of(
                    field(recorded, "hit", &query_at),
                    &format!("{query_at}.hit"),
                ) {
                    hits += 1;
                    reciprocal += 1.0
                        / number_of(
                            field(recorded, "rank", &query_at),
                            &format!("{query_at}.rank"),
                        );
                }
                replayed += 1;
            }
            assert_eq!(
                hits as f64,
                number_of(
                    field(config, "recallAtK", &config_at),
                    &format!("{config_at}.recallAtK")
                ) * set.queries.len() as f64,
                "{name}/{config_name}: hit count agrees"
            );
            let recorded_mrr = number_of(
                field(config, "mrr", &config_at),
                &format!("{config_at}.mrr"),
            );
            assert!(
                (reciprocal / set.queries.len() as f64 - recorded_mrr).abs() < 1e-9,
                "{name}/{config_name}: the recorded MRR is consistent with its per-query ranks"
            );
        }
    }
    assert!(
        replayed >= 70,
        "the recording covers both sets and configs: {replayed}"
    );
}
