use std::collections::{BTreeMap, HashMap, HashSet};

use crate::core::content_hash::compute_hash;
use crate::core::entity_type::normalize_entity_name_for_type;
use crate::core::graph::types::{Edge, GraphGcReport, Node};
use crate::core::importance::score_importance_in;
use crate::core::json::num;
use crate::core::types::ImportanceScore;
use crate::core::vocab::{EdgeRole, Vocabulary};
use serde_json::Value;
use tokio_postgres::Client;

use super::derive::{DERIVED, Scope};
use super::edges::{EDGE_COLUMNS, edge_of};
use super::record::{Counters, NODE_COLUMNS, file_of, node_of};
use super::{PostgresStorage, store_error};
use crate::store::port::StoreError;

const EDGE_BATCH: usize = 1000;

const SELECT_ORPHAN_TURNS: &str = "select n.id from nodes n \
where n.revision_to is null and n.type = 'turn' \
and not exists (select 1 from edges e where e.revision_to is null and e.type = 'source' and e.dst = n.id and not (e.src = any($1))) \
order by n.id collate \"C\"";

const CLOSE_EDGES_FOR_NODES: &str = "with gone as (delete from edges where (src = any($1) or dst = any($1)) and revision_to is null and revision_from < 0) \
update edges set revision_to = -1 where (src = any($1) or dst = any($1)) and revision_to is null and revision_from >= 0";

const CLOSE_NODES_BATCH: &str = "with gone as (delete from nodes where id = any($1) and revision_to is null and revision_from < 0) \
update nodes set revision_to = -1 where id = any($1) and revision_to is null and revision_from >= 0";

const DELETE_GRAPH_NODES_BATCH: &str = "delete from graph_nodes where id = any($1)";

const SELECT_CO_OCCURS_EDGES: &str = "select id, src, dst from edges where revision_to is null and type = any($1) order by id collate \"C\"";

struct Candidate {
    node: Node,
    stripped: String,
    has_prefix: bool,
    is_derived: bool,
}

struct PromoteNode {
    node: Node,
    content: String,
    was_record: bool,
}

struct GcPlan {
    report: GraphGcReport,
    nodes_to_promote: Vec<PromoteNode>,
    empty_memory_ids: Vec<String>,
    empty_memory_record_ids: Vec<String>,
    orphan_turn_ids: Vec<String>,
    co_occurs_edge_ids: Vec<String>,
    edges_to_close: Vec<String>,
    rewired_edges: Vec<Edge>,
    dup_node_ids: Vec<String>,
    nodes_to_normalize: Vec<(Node, String)>,
}

type GcEdgeKey = (String, String, String, Option<String>);

fn gc_edge_key(edge: &Edge, from: &str, to: &str) -> GcEdgeKey {
    let label = edge
        .properties
        .get("label")
        .and_then(Value::as_str)
        .map(str::to_owned);
    (edge.kind.clone(), from.to_owned(), to.to_owned(), label)
}

fn importance_json(score: &ImportanceScore) -> Value {
    Value::Object(
        vec![
            ("score".to_owned(), num(score.score)),
            (
                "level".to_owned(),
                Value::String(score.level.as_str().to_owned()),
            ),
            (
                "reasons".to_owned(),
                Value::Array(
                    score
                        .reasons
                        .iter()
                        .map(|reason| Value::String(reason.clone()))
                        .collect(),
                ),
            ),
        ]
        .into_iter()
        .collect(),
    )
}

fn repair_promoted_node(node: &mut Node, content: String, graph: &str, vocab: &Vocabulary) {
    node.properties.remove("content");
    node.properties
        .insert("namespace".to_owned(), Value::String(graph.to_owned()));
    if !node.properties.contains_key("status") {
        node.properties
            .insert("status".to_owned(), Value::String("active".to_owned()));
    }
    node.properties.insert(
        "contentHash".to_owned(),
        Value::String(compute_hash(&content)),
    );
    let has_scored_importance = node
        .properties
        .get("importance")
        .and_then(|v| v.get("score"))
        .and_then(Value::as_f64)
        .is_some();
    if !has_scored_importance {
        let scored = score_importance_in(&content, &node.kind, vocab, &[]);
        node.properties
            .insert("importance".to_owned(), importance_json(&scored));
    }
    if !node.provenance.contains_key("source") {
        node.provenance
            .insert("source".to_owned(), Value::String("gc".to_owned()));
    }
    node.content = Some(content);
}

async fn plan_gc(client: &Client, vocab: &Vocabulary) -> Result<GcPlan, StoreError> {
    let mut report = GraphGcReport::default();

    let category_types: Vec<&str> = vocab
        .categories()
        .iter()
        .map(|def| def.name.as_str())
        .collect();
    let mut nodes_to_promote: Vec<PromoteNode> = Vec::new();
    let mut empty_memory_ids: Vec<String> = Vec::new();
    let mut empty_memory_record_ids: Vec<String> = Vec::new();
    if !category_types.is_empty() {
        let malformed_sql = format!(
            "select {NODE_COLUMNS} from nodes where revision_to is null and type = any($1) and (content is null or content !~ '\\S') order by id collate \"C\""
        );
        let malformed_rows = client
            .query(&malformed_sql, &[&category_types])
            .await
            .map_err(store_error)?;
        for row in &malformed_rows {
            let node = node_of(row)?;
            let was_record = node.content.is_some();
            let promoted = node
                .properties
                .get("content")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            match promoted {
                Some(content) => {
                    nodes_to_promote.push(PromoteNode {
                        node,
                        content,
                        was_record,
                    });
                }
                None => {
                    if was_record {
                        empty_memory_record_ids.push(node.id.clone());
                    }
                    empty_memory_ids.push(node.id);
                }
            }
        }
    }
    report.memories_promoted = nodes_to_promote.len() as u64;
    report.empty_memories_closed = empty_memory_ids.len() as u64;

    let turn_rows = client
        .query(SELECT_ORPHAN_TURNS, &[&empty_memory_ids])
        .await
        .map_err(store_error)?;
    let orphan_turn_ids: Vec<String> = turn_rows.iter().map(|r| r.get::<_, String>(0)).collect();
    report.orphan_turns_pruned = orphan_turn_ids.len() as u64;
    let mut closed_node_ids: HashSet<String> = empty_memory_ids.iter().cloned().collect();
    closed_node_ids.extend(orphan_turn_ids.iter().cloned());
    let promoted_node_ids: HashSet<&str> = nodes_to_promote
        .iter()
        .map(|item| item.node.id.as_str())
        .collect();

    let mut thread_kinds: Vec<&str> = vec!["co_occurs"];
    if let Some(def) = vocab.edge_for(EdgeRole::Thread)
        && def.name != "co_occurs"
    {
        thread_kinds.push(def.name.as_str());
    }
    let co_rows = client
        .query(SELECT_CO_OCCURS_EDGES, &[&thread_kinds])
        .await
        .map_err(store_error)?;
    let mut co_occurs_edge_ids: Vec<String> = Vec::new();
    for row in &co_rows {
        let id: String = row.get(0);
        let src: String = row.get(1);
        let dst: String = row.get(2);
        if closed_node_ids.contains(&src) || closed_node_ids.contains(&dst) {
            continue;
        }
        co_occurs_edge_ids.push(id);
    }
    report.co_occurs_edges_removed = co_occurs_edge_ids.len() as u64;
    let closed_edge_ids: HashSet<String> = co_occurs_edge_ids.iter().cloned().collect();

    let entity_types: Vec<&str> = vocab
        .entities()
        .iter()
        .map(|def| def.prefix.as_str())
        .collect();
    let mut remap: HashMap<String, String> = HashMap::new();
    let mut dup_node_ids: Vec<String> = Vec::new();
    let mut nodes_to_normalize: Vec<(Node, String)> = Vec::new();
    let mut involved_ids: Vec<String> = Vec::new();

    if !entity_types.is_empty() {
        let entity_sql = format!(
            "select {NODE_COLUMNS} from nodes where revision_to is null and content is null and type = any($1) and jsonb_typeof(properties->'name') = 'string' order by id collate \"C\""
        );
        let entity_rows = client
            .query(&entity_sql, &[&entity_types])
            .await
            .map_err(store_error)?;

        let mut groups: BTreeMap<(String, String), Vec<Candidate>> = BTreeMap::new();
        for row in &entity_rows {
            let node = node_of(row)?;
            if closed_node_ids.contains(&node.id) || promoted_node_ids.contains(node.id.as_str()) {
                continue;
            }
            let Some(raw_name) = node.properties.get("name").and_then(Value::as_str) else {
                continue;
            };
            let trimmed = raw_name.trim();
            let stripped_ref = normalize_entity_name_for_type(vocab, &node.kind, trimmed);
            let bare_lower = stripped_ref.to_lowercase();
            if bare_lower.is_empty() {
                continue;
            }
            let has_prefix = stripped_ref.len() != trimmed.len();
            let stripped = stripped_ref.to_owned();
            let is_derived = node.provenance.contains_key(DERIVED);
            groups
                .entry((node.kind.clone(), bare_lower))
                .or_default()
                .push(Candidate {
                    node,
                    stripped,
                    has_prefix,
                    is_derived,
                });
        }

        for mut group in groups.into_values() {
            if !group.iter().any(|c| c.has_prefix) {
                continue;
            }
            group.sort_by(|a, b| {
                a.has_prefix
                    .cmp(&b.has_prefix)
                    .then_with(|| a.is_derived.cmp(&b.is_derived))
                    .then_with(|| a.node.id.cmp(&b.node.id))
            });
            let mut iter = group.into_iter();
            let Some(survivor) = iter.next() else {
                continue;
            };
            let dups: Vec<Candidate> = iter.collect();
            if !dups.is_empty() {
                involved_ids.push(survivor.node.id.clone());
                for dup in dups {
                    involved_ids.push(dup.node.id.clone());
                    remap.insert(dup.node.id.clone(), survivor.node.id.clone());
                    dup_node_ids.push(dup.node.id);
                    report.duplicate_nodes_merged += 1;
                }
            }
            if survivor.has_prefix {
                report.prefixed_nodes_normalized += 1;
                nodes_to_normalize.push((survivor.node, survivor.stripped));
            }
        }
    }

    let mut edges_to_close: Vec<String> = Vec::new();
    let mut rewired_edges: Vec<Edge> = Vec::new();
    if !remap.is_empty() {
        involved_ids.sort();
        involved_ids.dedup();
        let edge_sql = format!(
            "select {EDGE_COLUMNS} from edges where revision_to is null and (src = any($1) or dst = any($1)) order by id collate \"C\""
        );
        let edge_rows = client
            .query(&edge_sql, &[&involved_ids])
            .await
            .map_err(store_error)?;
        let mut live_edges: Vec<Edge> = Vec::with_capacity(edge_rows.len());
        for row in &edge_rows {
            let edge = edge_of(row)?;
            if closed_edge_ids.contains(&edge.id)
                || closed_node_ids.contains(&edge.from)
                || closed_node_ids.contains(&edge.to)
            {
                continue;
            }
            live_edges.push(edge);
        }

        let mut live_keys: HashSet<GcEdgeKey> = HashSet::new();
        for edge in &live_edges {
            if !remap.contains_key(&edge.from) && !remap.contains_key(&edge.to) {
                live_keys.insert(gc_edge_key(edge, &edge.from, &edge.to));
            }
        }
        for edge in live_edges {
            if !remap.contains_key(&edge.from) && !remap.contains_key(&edge.to) {
                continue;
            }
            let new_from = remap
                .get(&edge.from)
                .cloned()
                .unwrap_or_else(|| edge.from.clone());
            let new_to = remap
                .get(&edge.to)
                .cloned()
                .unwrap_or_else(|| edge.to.clone());
            edges_to_close.push(edge.id.clone());
            if new_from == new_to {
                report.edges_deduplicated += 1;
                continue;
            }
            let key = gc_edge_key(&edge, &new_from, &new_to);
            if !live_keys.insert(key) {
                report.edges_deduplicated += 1;
                continue;
            }
            rewired_edges.push(Edge {
                id: uuid::Uuid::new_v4().to_string(),
                kind: edge.kind,
                from: new_from,
                to: new_to,
                properties: edge.properties,
                valid_at: edge.valid_at,
                invalid_at: edge.invalid_at,
                provenance: edge.provenance,
            });
            report.edges_rewired += 1;
        }
    }

    Ok(GcPlan {
        report,
        nodes_to_promote,
        empty_memory_ids,
        empty_memory_record_ids,
        orphan_turn_ids,
        co_occurs_edge_ids,
        edges_to_close,
        rewired_edges,
        dup_node_ids,
        nodes_to_normalize,
    })
}

impl PostgresStorage {
    pub async fn graph_gc(
        &self,
        vocab: &Vocabulary,
        dry_run: bool,
    ) -> Result<GraphGcReport, StoreError> {
        if dry_run {
            let conn = self.backend.work_client().await?;
            let plan = plan_gc(conn.client(), vocab).await?;
            return Ok(plan.report);
        }
        let backend = &self.backend;
        backend
            .transaction_result(|| async {
                backend.lock(DERIVED).await?;
                let client = backend.active_client()?;
                let plan = plan_gc(&client, vocab).await?;
                if !plan.report.has_changes() {
                    return Ok(plan.report);
                }
                if !plan.empty_memory_ids.is_empty() {
                    for batch in plan.empty_memory_ids.chunks(EDGE_BATCH) {
                        let ids: Vec<String> = batch.to_vec();
                        client
                            .execute(CLOSE_EDGES_FOR_NODES, &[&ids])
                            .await
                            .map_err(store_error)?;
                        client
                            .execute(CLOSE_NODES_BATCH, &[&ids])
                            .await
                            .map_err(store_error)?;
                    }
                    if plan.empty_memory_record_ids.is_empty() {
                        backend.mark_dirty(false);
                    } else {
                        for batch in plan.empty_memory_record_ids.chunks(EDGE_BATCH) {
                            let ids: Vec<String> = batch.to_vec();
                            client
                                .execute(DELETE_GRAPH_NODES_BATCH, &[&ids])
                                .await
                                .map_err(store_error)?;
                        }
                        for id in &plan.empty_memory_record_ids {
                            backend.mark_changed(id);
                        }
                        backend.mark_dirty(true);
                    }
                    backend.mark_versions();
                }
                if !plan.orphan_turn_ids.is_empty() {
                    for batch in plan.orphan_turn_ids.chunks(EDGE_BATCH) {
                        let ids: Vec<String> = batch.to_vec();
                        client
                            .execute(CLOSE_EDGES_FOR_NODES, &[&ids])
                            .await
                            .map_err(store_error)?;
                        client
                            .execute(CLOSE_NODES_BATCH, &[&ids])
                            .await
                            .map_err(store_error)?;
                    }
                    backend.mark_versions();
                    backend.mark_dirty(true);
                }
                if !plan.co_occurs_edge_ids.is_empty() {
                    backend.close_edges(&plan.co_occurs_edge_ids).await?;
                    backend.mark_dirty(true);
                }
                if !plan.edges_to_close.is_empty() {
                    backend.close_edges(&plan.edges_to_close).await?;
                    backend.mark_dirty(true);
                }
                for batch in plan.rewired_edges.chunks(EDGE_BATCH) {
                    backend.add_edges(batch).await?;
                    backend.mark_dirty(true);
                }
                for dup_id in &plan.dup_node_ids {
                    backend.close_entity(dup_id).await?;
                    backend.mark_dirty(true);
                }
                for (mut node, bare_name) in plan.nodes_to_normalize {
                    node.properties
                        .insert("name".to_owned(), Value::String(bare_name));
                    backend.replace_node(&node).await?;
                    backend.mark_dirty(true);
                }
                let needs_derive =
                    !plan.empty_memory_record_ids.is_empty() || !plan.nodes_to_promote.is_empty();
                for PromoteNode {
                    mut node,
                    content,
                    was_record,
                } in plan.nodes_to_promote
                {
                    repair_promoted_node(&mut node, content, &backend.graph, vocab);
                    backend.replace_node(&node).await?;
                    let after = file_of(
                        backend.locator_for(&node.id),
                        node.clone(),
                        &Counters::default(),
                    );
                    if !was_record {
                        backend.sync_links(None, &after).await?;
                    }
                    backend.graph_put(&after).await?;
                    backend.mark_changed(&node.id);
                    backend.mark_dirty(true);
                }
                if needs_derive {
                    backend.derive(Scope::All).await?;
                }
                Ok(plan.report)
            })
            .await
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Map, Value, json};

    use super::*;
    use crate::core::vocab::{CategoryDef, EdgeDef, EntityDef};
    use crate::store::port::StorageLike;
    use crate::store::postgres::memory_tests::{AT, finish, memory, ok, open, target};

    fn test_vocab() -> Vocabulary {
        Vocabulary::new(
            vec![CategoryDef {
                name: "fact".to_owned(),
                base_importance: 0.4,
            }],
            "fact",
            vec![
                EntityDef {
                    prefix: "project".to_owned(),
                    actor: false,
                    dashed: true,
                },
                EntityDef {
                    prefix: "person".to_owned(),
                    actor: true,
                    dashed: true,
                },
            ],
            vec![
                EdgeDef {
                    name: "about".to_owned(),
                    weight: 0.7,
                    timeless: true,
                    role: EdgeRole::Mention,
                },
                EdgeDef {
                    name: "co_occurs".to_owned(),
                    weight: 0.35,
                    timeless: true,
                    role: EdgeRole::Thread,
                },
                EdgeDef {
                    name: "relation".to_owned(),
                    weight: 0.5,
                    timeless: false,
                    role: EdgeRole::Link,
                },
            ],
        )
        .unwrap_or_else(|e| panic!("{e}"))
    }

    fn named_node(kind: &str, name: &str, derived: bool) -> Node {
        let mut provenance = Map::new();
        if derived {
            provenance.insert(DERIVED.to_owned(), Value::from("migration"));
        }
        Node {
            kind: kind.to_owned(),
            properties: std::iter::once(("name".to_owned(), Value::from(name))).collect(),
            provenance,
            ..Node::default()
        }
    }

    #[tokio::test]
    async fn graph_gc_dry_run_and_apply_clean_orphans_co_occurs_and_prefixed_duplicates() {
        let Some((url, schema)) = target() else {
            return;
        };
        let store = open(&url, &schema).await;
        let storage = store.storage();
        let vocab = test_vocab();

        ok(storage
            .write_memory(memory("m1", json!({ "created": AT }), "first memory"))
            .await);
        ok(storage
            .write_memory(memory("m2", json!({ "created": AT }), "second memory"))
            .await);

        let cited_turn = ok(storage
            .add_node(Node {
                kind: "turn".to_owned(),
                properties: json!({"session": "s1", "content": "cited"})
                    .as_object()
                    .cloned()
                    .unwrap_or_default(),
                ..Node::default()
            })
            .await);
        let orphan_turn = ok(storage
            .add_node(Node {
                kind: "turn".to_owned(),
                properties: json!({"session": "s1", "content": "orphan"})
                    .as_object()
                    .cloned()
                    .unwrap_or_default(),
                ..Node::default()
            })
            .await);
        ok(storage
            .add_edge(Edge {
                kind: "source".to_owned(),
                from: "m1".to_owned(),
                to: cited_turn.id.clone(),
                ..Edge::default()
            })
            .await);

        ok(storage
            .add_edge(Edge {
                kind: "co_occurs".to_owned(),
                from: "m1".to_owned(),
                to: "m2".to_owned(),
                ..Edge::default()
            })
            .await);

        let bare_proj = ok(storage
            .add_node(named_node("project", "superaligned", false))
            .await);
        let pref_proj = ok(storage
            .add_node(named_node("project", "project:superaligned", true))
            .await);
        ok(storage
            .add_edge(Edge {
                kind: "about".to_owned(),
                from: "m1".to_owned(),
                to: bare_proj.id.clone(),
                ..Edge::default()
            })
            .await);
        ok(storage
            .add_edge(Edge {
                kind: "about".to_owned(),
                from: "m1".to_owned(),
                to: pref_proj.id.clone(),
                ..Edge::default()
            })
            .await);
        ok(storage
            .add_edge(Edge {
                kind: "about".to_owned(),
                from: "m2".to_owned(),
                to: pref_proj.id.clone(),
                ..Edge::default()
            })
            .await);
        ok(storage
            .add_edge(Edge {
                kind: "relation".to_owned(),
                from: pref_proj.id.clone(),
                to: bare_proj.id.clone(),
                properties: std::iter::once(("label".to_owned(), Value::from("alias"))).collect(),
                ..Edge::default()
            })
            .await);

        let lone_pref = ok(storage
            .add_node(named_node("person", "person:alice", false))
            .await);

        let rev_before = ok(storage.revision().await);
        let preview = ok(storage.graph_gc(&vocab, true).await);
        assert_eq!(
            preview,
            GraphGcReport {
                orphan_turns_pruned: 1,
                co_occurs_edges_removed: 1,
                duplicate_nodes_merged: 1,
                prefixed_nodes_normalized: 1,
                edges_rewired: 1,
                edges_deduplicated: 2,
                memories_promoted: 0,
                empty_memories_closed: 0,
            }
        );
        assert_eq!(
            ok(storage.revision().await),
            rev_before,
            "dry-run must not bump revision"
        );

        let applied = ok(storage.graph_gc(&vocab, false).await);
        assert_eq!(applied, preview);
        let rev_after = ok(storage.revision().await);
        assert_eq!(rev_after, rev_before + 1);

        let live_nodes = ok(storage.nodes_at(None).await);
        assert!(live_nodes.iter().any(|n| n.id == cited_turn.id));
        assert!(live_nodes.iter().all(|n| n.id != orphan_turn.id));
        assert!(live_nodes.iter().any(|n| n.id == bare_proj.id));
        assert!(live_nodes.iter().all(|n| n.id != pref_proj.id));
        let norm_alice = live_nodes
            .iter()
            .find(|n| n.id == lone_pref.id)
            .unwrap_or_else(|| panic!("normalized alice node missing"));
        assert_eq!(
            norm_alice.properties.get("name").and_then(Value::as_str),
            Some("alice")
        );

        let live_edges = ok(storage.edges_at(None).await);
        assert!(live_edges.iter().all(|e| e.kind != "co_occurs"));
        let m1_about: Vec<&Edge> = live_edges
            .iter()
            .filter(|e| e.kind == "about" && e.from == "m1" && e.to == bare_proj.id)
            .collect();
        assert_eq!(m1_about.len(), 1, "duplicate edge must be deduplicated");
        assert!(
            live_edges
                .iter()
                .any(|e| e.kind == "about" && e.from == "m2" && e.to == bare_proj.id),
            "unique edge on dup must be rewired to survivor"
        );
        assert!(
            live_edges.iter().all(|e| e.from != e.to),
            "self-loop edge must be dropped"
        );

        let second = ok(storage.graph_gc(&vocab, false).await);
        assert_eq!(second, GraphGcReport::default());
        assert_eq!(
            ok(storage.revision().await),
            rev_after,
            "no-op gc must not bump revision"
        );
        finish(&url, &schema, store).await;
    }

    #[tokio::test]
    async fn graph_gc_that_changes_something_advances_the_memory_revision() {
        let Some((url, schema)) = target() else {
            return;
        };
        let store = open(&url, &schema).await;
        let storage = store.storage();
        let vocab = test_vocab();
        ok(storage
            .write_memory(memory("m1", json!({ "created": AT }), "first memory"))
            .await);
        ok(storage
            .add_node(Node {
                kind: "turn".to_owned(),
                properties: json!({"session": "s1", "content": "orphan"})
                    .as_object()
                    .cloned()
                    .unwrap_or_default(),
                ..Node::default()
            })
            .await);

        let before = ok(storage.memory_revision().await);
        assert_eq!(
            ok(storage.graph_gc(&vocab, true).await).orphan_turns_pruned,
            1
        );
        assert_eq!(ok(storage.memory_revision().await), before);
        assert_eq!(
            ok(storage.graph_gc(&vocab, false).await).orphan_turns_pruned,
            1
        );
        let after = ok(storage.memory_revision().await);
        assert_ne!(after, before);
        assert_eq!(
            ok(storage.graph_gc(&vocab, false).await),
            GraphGcReport::default()
        );
        assert_eq!(ok(storage.memory_revision().await), after);
        finish(&url, &schema, store).await;
    }

    #[tokio::test]
    async fn graph_gc_promotes_property_content_closes_empty_memories_and_indexes_repaired_records()
    {
        use std::sync::Arc;

        use crate::core::access::{Access, Erase, GraphName, Read};
        use crate::core::compat::Env;
        use crate::core::types::{MemoryFrontmatter, MemoryWrite};
        use crate::memory::service::{RecallIn, recall};
        use crate::service::config::parse_config;
        use crate::service::service::{MemoryService, NodeView, ServiceDeps};

        let Some((url, schema)) = target() else {
            return;
        };
        let store = open(&url, &schema).await;
        let storage = store.storage();
        let vocab = Vocabulary::new(
            vec![
                CategoryDef {
                    name: "fact".to_owned(),
                    base_importance: 0.4,
                },
                CategoryDef {
                    name: "decision".to_owned(),
                    base_importance: 0.75,
                },
            ],
            "fact",
            vec![EntityDef {
                prefix: "project".to_owned(),
                actor: false,
                dashed: true,
            }],
            vec![EdgeDef {
                name: "about".to_owned(),
                weight: 0.7,
                timeless: true,
                role: EdgeRole::Mention,
            }],
        )
        .unwrap_or_else(|e| panic!("{e}"));
        ok(storage.materialize_with_schema(&vocab, false).await);

        let promotable = ok(storage
            .add_node(Node {
                kind: "decision".to_owned(),
                properties: json!({
                    "content": "  Quartz cache invalidates deterministically on every revision bump.  ",
                    "tags": ["cache"],
                    "entityRef": "project:quartz"
                })
                .as_object()
                .cloned()
                .unwrap_or_default(),
                ..Node::default()
            })
            .await);

        let empty_blank_props = ok(storage
            .add_node(Node {
                kind: "fact".to_owned(),
                ..Node::default()
            })
            .await);
        let empty_whitespace_prop = ok(storage
            .add_node(Node {
                kind: "fact".to_owned(),
                properties: json!({"content": "   \t\n  "})
                    .as_object()
                    .cloned()
                    .unwrap_or_default(),
                ..Node::default()
            })
            .await);
        let empty_non_string_prop = ok(storage
            .add_node(Node {
                kind: "decision".to_owned(),
                properties: json!({"content": 42})
                    .as_object()
                    .cloned()
                    .unwrap_or_default(),
                ..Node::default()
            })
            .await);
        let mut blank_record_fm =
            MemoryFrontmatter::new("mem-blank-record", "fact", AT, AT, "test", "default");
        blank_record_fm.set("status", "active");
        ok(storage
            .write_memory(MemoryWrite {
                frontmatter: blank_record_fm,
                content: String::new(),
            })
            .await);

        let kept_turn = ok(storage
            .add_node(Node {
                kind: "turn".to_owned(),
                properties: json!({"session": "s1", "content": "turn citing promoted memory"})
                    .as_object()
                    .cloned()
                    .unwrap_or_default(),
                ..Node::default()
            })
            .await);
        let orphaned_by_empty_turn = ok(storage
            .add_node(Node {
                kind: "turn".to_owned(),
                properties: json!({"session": "s2", "content": "turn citing empty memory only"})
                    .as_object()
                    .cloned()
                    .unwrap_or_default(),
                ..Node::default()
            })
            .await);
        let lone_orphan_turn = ok(storage
            .add_node(Node {
                kind: "turn".to_owned(),
                properties: json!({"session": "s3", "content": "standalone orphan turn"})
                    .as_object()
                    .cloned()
                    .unwrap_or_default(),
                ..Node::default()
            })
            .await);

        ok(storage
            .add_edge(Edge {
                kind: "source".to_owned(),
                from: promotable.id.clone(),
                to: kept_turn.id.clone(),
                ..Edge::default()
            })
            .await);
        ok(storage
            .add_edge(Edge {
                kind: "source".to_owned(),
                from: empty_blank_props.id.clone(),
                to: orphaned_by_empty_turn.id.clone(),
                ..Edge::default()
            })
            .await);

        let entity_with_content_prop = ok(storage
            .add_node(Node {
                kind: "project".to_owned(),
                properties: json!({"name": "quartz", "content": "entity description stays"})
                    .as_object()
                    .cloned()
                    .unwrap_or_default(),
                ..Node::default()
            })
            .await);

        let facts_before = ok(storage.graph_facts("default").await).unwrap_or_default();
        assert!(
            facts_before.iter().all(|f| f.id != promotable.id),
            "malformed memory must not be in graph_nodes before gc"
        );
        assert!(
            facts_before.iter().any(|f| f.id == "mem-blank-record"),
            "blank record starts in graph_nodes"
        );

        let rev_before = ok(storage.revision().await);
        let preview = ok(storage.graph_gc(&vocab, true).await);
        assert_eq!(
            preview,
            GraphGcReport {
                orphan_turns_pruned: 2,
                co_occurs_edges_removed: 0,
                duplicate_nodes_merged: 0,
                prefixed_nodes_normalized: 0,
                edges_rewired: 0,
                edges_deduplicated: 0,
                memories_promoted: 1,
                empty_memories_closed: 4,
            }
        );
        assert_eq!(ok(storage.revision().await), rev_before);

        let cfg = parse_config(&json!({}), &Env::new()).unwrap_or_else(|e| panic!("{e}"));
        let svc = MemoryService::open(ServiceDeps::new(cfg, Arc::new(storage.clone())))
            .unwrap_or_else(|e| panic!("{e}"));
        let access = Access::full("tester");
        let graph = GraphName::default();
        let read_permit = || -> crate::core::access::Permit<'_, Read> {
            access.permit(&graph).unwrap_or_else(|e| panic!("{e}"))
        };
        let erase_permit = || -> crate::core::access::Permit<'_, Erase> {
            access.permit(&graph).unwrap_or_else(|e| panic!("{e}"))
        };

        let (_, applied) = svc
            .gc(erase_permit(), false)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(applied, preview);
        let rev_after = ok(storage.revision().await);
        assert_eq!(rev_after, rev_before + 1);

        let repaired = ok(storage.node_by_id(&promotable.id, None).await)
            .unwrap_or_else(|| panic!("promoted node must stay live"));
        assert_eq!(
            repaired.content.as_deref(),
            Some("Quartz cache invalidates deterministically on every revision bump.")
        );
        assert!(repaired.properties.get("content").is_none());
        assert_eq!(
            repaired.properties.get("namespace").and_then(Value::as_str),
            Some("default")
        );
        assert_eq!(
            repaired.properties.get("status").and_then(Value::as_str),
            Some("active")
        );
        assert_eq!(
            repaired
                .properties
                .get("contentHash")
                .and_then(Value::as_str),
            Some(
                compute_hash("Quartz cache invalidates deterministically on every revision bump.")
                    .as_str()
            )
        );
        assert!(
            repaired
                .properties
                .get("importance")
                .and_then(|v| v.get("score"))
                .and_then(Value::as_f64)
                .is_some()
        );

        let prior = ok(storage.node_by_id(&promotable.id, Some(rev_before)).await)
            .unwrap_or_else(|| panic!("bitemporal history must remain intact"));
        assert_eq!(prior.content, None);
        assert!(prior.properties.get("content").is_some());

        for closed_id in [
            empty_blank_props.id.as_str(),
            empty_whitespace_prop.id.as_str(),
            empty_non_string_prop.id.as_str(),
            "mem-blank-record",
            orphaned_by_empty_turn.id.as_str(),
            lone_orphan_turn.id.as_str(),
        ] {
            assert!(
                ok(storage.node_by_id(closed_id, None).await).is_none(),
                "{closed_id} must be closed"
            );
            assert!(
                ok(storage.node_by_id(closed_id, Some(rev_before)).await).is_some(),
                "{closed_id} history must stay queryable at prior revision"
            );
        }
        assert!(ok(storage.node_by_id(&kept_turn.id, None).await).is_some());

        let untouched_entity = ok(storage.node_by_id(&entity_with_content_prop.id, None).await)
            .unwrap_or_else(|| panic!("entity node must remain untouched"));
        assert_eq!(untouched_entity.content, None);
        assert_eq!(
            untouched_entity
                .properties
                .get("content")
                .and_then(Value::as_str),
            Some("entity description stays")
        );

        let memories = ok(storage.read_all_memories(Some("default")).await);
        assert_eq!(memories.len(), 1);
        assert_eq!(memories[0].frontmatter.id(), Some(promotable.id.as_str()));

        let facts_after = ok(storage.graph_facts("default").await).unwrap_or_default();
        assert_eq!(facts_after.len(), 1);
        assert_eq!(facts_after[0].id, promotable.id);
        assert!(facts_after[0].indexable);

        let lexical = svc
            .search_lexical(
                read_permit(),
                NodeView::default(),
                "Quartz cache invalidates",
                10,
                None,
            )
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(
            lexical.hits.iter().any(|h| h.node.id == promotable.id),
            "promoted memory must be searchable via lexical search"
        );

        let recalled = recall(
            &svc,
            read_permit(),
            &RecallIn::new("Quartz cache invalidates deterministically"),
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
        assert!(
            recalled
                .result
                .included_memories
                .iter()
                .any(|m| m.id == promotable.id),
            "promoted memory must be recallable via memory recall"
        );

        let second = ok(storage.graph_gc(&vocab, false).await);
        assert_eq!(second, GraphGcReport::default());
        assert_eq!(ok(storage.revision().await), rev_after);

        finish(&url, &schema, store).await;
    }

    #[tokio::test]
    async fn graph_gc_reconciles_empty_records_promoted_memories_and_duplicate_entities_without_duplicate_edges()
     {
        let Some((url, schema)) = target() else {
            return;
        };
        let store = open(&url, &schema).await;
        let storage = store.storage();
        let vocab = test_vocab();
        ok(storage.materialize_with_schema(&vocab, false).await);

        ok(storage
            .write_memory(memory(
                "mem-keep-apollo",
                json!({ "created": AT, "entityRef": "project:apollo", "status": "active" }),
                "Apollo runs on Postgres",
            ))
            .await);
        ok(storage
            .write_memory(memory(
                "mem-blank-apollo",
                json!({ "created": AT, "entityRef": "project:apollo", "status": "active" }),
                "",
            ))
            .await);
        let pref_apollo = ok(storage
            .add_node(named_node("project", "project:apollo", false))
            .await);
        ok(storage
            .add_edge(Edge {
                kind: "about".to_owned(),
                from: "mem-keep-apollo".to_owned(),
                to: pref_apollo.id.clone(),
                ..Edge::default()
            })
            .await);
        let promoted_apollo = ok(storage
            .add_node(Node {
                kind: "fact".to_owned(),
                properties: json!({
                    "content": "Apollo uses staged rollouts",
                    "entityRef": "project:apollo"
                })
                .as_object()
                .cloned()
                .unwrap_or_default(),
                ..Node::default()
            })
            .await);

        let rev_before = ok(storage.revision().await);
        let preview = ok(storage.graph_gc(&vocab, true).await);
        assert_eq!(preview.memories_promoted, 1);
        assert_eq!(preview.empty_memories_closed, 1);
        assert_eq!(preview.duplicate_nodes_merged, 1);
        assert_eq!(ok(storage.revision().await), rev_before);

        let applied = ok(storage.graph_gc(&vocab, false).await);
        assert_eq!(applied, preview);
        let rev_after = ok(storage.revision().await);
        assert_eq!(rev_after, rev_before + 1);

        let live_nodes = ok(storage.nodes_at(None).await);
        assert!(live_nodes.iter().all(|n| n.id != "mem-blank-apollo"));
        assert!(live_nodes.iter().any(|n| n.id == promoted_apollo.id));
        let apollo_entities: Vec<&Node> = live_nodes
            .iter()
            .filter(|n| {
                n.kind == "project"
                    && n.properties
                        .get("name")
                        .and_then(Value::as_str)
                        .is_some_and(|s| s.eq_ignore_ascii_case("apollo"))
            })
            .collect();
        assert_eq!(
            apollo_entities.len(),
            1,
            "must leave exactly one canonical bare apollo entity: {apollo_entities:?}"
        );
        let apollo_id = &apollo_entities[0].id;

        let live_edges = ok(storage.edges_at(None).await);
        let mut seen_edges: HashSet<(String, String, String)> = HashSet::new();
        for edge in &live_edges {
            assert!(
                seen_edges.insert((edge.kind.clone(), edge.from.clone(), edge.to.clone())),
                "duplicate live edge found after gc: {edge:?}"
            );
        }
        assert!(
            live_edges
                .iter()
                .any(|e| e.kind == "about" && e.from == "mem-keep-apollo" && e.to == *apollo_id)
        );
        assert!(
            live_edges
                .iter()
                .any(|e| e.kind == "about" && e.from == promoted_apollo.id && e.to == *apollo_id)
        );

        let row = ok(store.backend().work_client().await)
            .client()
            .query_one(
                "select projection_revision::bigint, derived_revision from schema_version where singleton",
                &[],
            )
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let proj_rev: i64 = row.get(0);
        let derived_rev: Option<i64> = row.get(1);
        assert_eq!(derived_rev, Some(proj_rev));

        let second = ok(storage.graph_gc(&vocab, false).await);
        assert_eq!(second, GraphGcReport::default());
        assert_eq!(ok(storage.revision().await), rev_after);

        finish(&url, &schema, store).await;
    }

    #[tokio::test]
    async fn graph_gc_preserves_derived_revision_normalizes_namespace_and_closes_whitespace_only_content()
     {
        use std::sync::Arc;

        use crate::core::access::{Access, Erase, GraphName, Read};
        use crate::core::compat::Env;
        use crate::memory::service::{RecallIn, recall};
        use crate::service::config::parse_config;
        use crate::service::service::{MemoryService, ServiceDeps};

        let Some((url, schema)) = target() else {
            return;
        };
        let store = open(&url, &schema).await;
        let storage = store.storage();
        let vocab = test_vocab();
        ok(storage.materialize_with_schema(&vocab, false).await);

        let pure_null_empty = ok(storage
            .add_node(Node {
                kind: "fact".to_owned(),
                ..Node::default()
            })
            .await);

        let marks_before = ok(store.backend().work_client().await)
            .client()
            .query_one(
                "select revision, projection_revision::bigint, derived_revision from schema_version where singleton",
                &[],
            )
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let rev_before: i64 = marks_before.get(0);
        let proj_before: i64 = marks_before.get(1);
        let derived_before: Option<i64> = marks_before.get(2);
        assert_eq!(derived_before, Some(proj_before));

        let null_gc = ok(storage.graph_gc(&vocab, false).await);
        assert_eq!(null_gc.empty_memories_closed, 1);
        assert!(ok(storage.node_by_id(&pure_null_empty.id, None).await).is_none());

        let marks_after_null = ok(store.backend().work_client().await)
            .client()
            .query_one(
                "select revision, projection_revision::bigint, derived_revision from schema_version where singleton",
                &[],
            )
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let rev_after_null: i64 = marks_after_null.get(0);
        let proj_after_null: i64 = marks_after_null.get(1);
        let derived_after_null: Option<i64> = marks_after_null.get(2);
        assert_eq!(rev_after_null, rev_before + 1);
        assert_eq!(proj_after_null, proj_before);
        assert_eq!(
            derived_after_null,
            Some(proj_after_null),
            "closing content IS NULL empty memories must preserve derived_revision == projection_revision"
        );

        let padded_ns = ok(storage
            .add_node(Node {
                kind: "fact".to_owned(),
                properties: json!({
                    "content": "Cobalt telemetry exports structured metrics",
                    "namespace": "  default  "
                })
                .as_object()
                .cloned()
                .unwrap_or_default(),
                ..Node::default()
            })
            .await);
        let mismatched_ns = ok(storage
            .add_node(Node {
                kind: "fact".to_owned(),
                properties: json!({
                    "content": "Cobalt alert routing uses pager escalation",
                    "namespace": "other-graph"
                })
                .as_object()
                .cloned()
                .unwrap_or_default(),
                ..Node::default()
            })
            .await);
        ok(storage
            .write_memory(memory(
                "mem-ws-tabs",
                json!({ "created": AT, "status": "active" }),
                "placeholder",
            ))
            .await);
        ok(store.backend().work_client().await)
            .client()
            .execute(
                "update nodes set content = E'\\t\\n\\r' where id = $1 and revision_to is null",
                &[&"mem-ws-tabs"],
            )
            .await
            .unwrap_or_else(|e| panic!("{e}"));

        let cfg = parse_config(&json!({}), &Env::new()).unwrap_or_else(|e| panic!("{e}"));
        let svc = MemoryService::open(ServiceDeps::new(cfg, Arc::new(storage.clone())))
            .unwrap_or_else(|e| panic!("{e}"));
        let access = Access::full("tester");
        let graph = GraphName::default();
        let read_permit = || -> crate::core::access::Permit<'_, Read> {
            access.permit(&graph).unwrap_or_else(|e| panic!("{e}"))
        };
        let erase_permit = || -> crate::core::access::Permit<'_, Erase> {
            access.permit(&graph).unwrap_or_else(|e| panic!("{e}"))
        };

        let (_, preview) = svc
            .gc(erase_permit(), true)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(preview.memories_promoted, 2);
        assert_eq!(preview.empty_memories_closed, 1);

        let (_, applied) = svc
            .gc(erase_permit(), false)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(applied, preview);

        assert!(ok(storage.node_by_id("mem-ws-tabs", None).await).is_none());
        let facts = ok(storage.graph_facts("default").await).unwrap_or_default();
        assert!(facts.iter().all(|f| f.id != "mem-ws-tabs"));
        assert!(facts.iter().any(|f| f.id == padded_ns.id));
        assert!(facts.iter().any(|f| f.id == mismatched_ns.id));

        for id in [&padded_ns.id, &mismatched_ns.id] {
            let repaired = ok(storage.node_by_id(id, None).await)
                .unwrap_or_else(|| panic!("promoted node {id} missing"));
            assert_eq!(
                repaired.properties.get("namespace").and_then(Value::as_str),
                Some("default")
            );
        }

        let recalled = recall(
            &svc,
            read_permit(),
            &RecallIn::new("Cobalt telemetry alert"),
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
        let recalled_ids: Vec<&str> = recalled
            .result
            .included_memories
            .iter()
            .map(|m| m.id.as_str())
            .collect();
        assert!(
            recalled_ids.contains(&padded_ns.id.as_str()),
            "padded-namespace promoted node must be recallable: {recalled_ids:?}"
        );
        assert!(
            recalled_ids.contains(&mismatched_ns.id.as_str()),
            "mismatched-namespace promoted node must be recallable: {recalled_ids:?}"
        );

        let marks_final = ok(store.backend().work_client().await)
            .client()
            .query_one(
                "select projection_revision::bigint, derived_revision from schema_version where singleton",
                &[],
            )
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let proj_final: i64 = marks_final.get(0);
        let derived_final: Option<i64> = marks_final.get(1);
        assert_eq!(derived_final, Some(proj_final));

        finish(&url, &schema, store).await;
    }
}
