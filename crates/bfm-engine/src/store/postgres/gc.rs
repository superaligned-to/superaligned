use std::collections::{BTreeMap, HashMap, HashSet};

use crate::core::entity_type::normalize_entity_name_for_type;
use crate::core::graph::types::{Edge, GraphGcReport, Node};
use crate::core::vocab::{EdgeRole, Vocabulary};
use serde_json::Value;
use tokio_postgres::Client;

use super::derive::DERIVED;
use super::edges::{EDGE_COLUMNS, edge_of};
use super::record::{NODE_COLUMNS, node_of};
use super::{PostgresStorage, store_error};
use crate::store::port::StoreError;

const EDGE_BATCH: usize = 1000;

const SELECT_ORPHAN_TURNS: &str = "select n.id from nodes n \
where n.revision_to is null and n.type = 'turn' \
and not exists (select 1 from edges e where e.revision_to is null and e.type = 'source' and e.dst = n.id) \
order by n.id collate \"C\"";

const CLOSE_EDGES_FOR_NODES: &str = "with gone as (delete from edges where (src = any($1) or dst = any($1)) and revision_to is null and revision_from < 0) \
update edges set revision_to = -1 where (src = any($1) or dst = any($1)) and revision_to is null and revision_from >= 0";

const CLOSE_NODES_BATCH: &str = "with gone as (delete from nodes where id = any($1) and revision_to is null and revision_from < 0) \
update nodes set revision_to = -1 where id = any($1) and revision_to is null and revision_from >= 0";

const SELECT_CO_OCCURS_EDGES: &str = "select id, src, dst from edges where revision_to is null and type = any($1) order by id collate \"C\"";

struct Candidate {
    node: Node,
    stripped: String,
    has_prefix: bool,
    is_derived: bool,
}

struct GcPlan {
    report: GraphGcReport,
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

async fn plan_gc(client: &Client, vocab: &Vocabulary) -> Result<GcPlan, StoreError> {
    let mut report = GraphGcReport::default();

    let turn_rows = client
        .query(SELECT_ORPHAN_TURNS, &[])
        .await
        .map_err(store_error)?;
    let orphan_turn_ids: Vec<String> = turn_rows.iter().map(|r| r.get::<_, String>(0)).collect();
    report.orphan_turns_pruned = orphan_turn_ids.len() as u64;
    let closed_node_ids: HashSet<String> = orphan_turn_ids.iter().cloned().collect();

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
            if closed_node_ids.contains(&node.id) {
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
                if !plan.orphan_turn_ids.is_empty() {
                    client
                        .execute(CLOSE_EDGES_FOR_NODES, &[&plan.orphan_turn_ids])
                        .await
                        .map_err(store_error)?;
                    client
                        .execute(CLOSE_NODES_BATCH, &[&plan.orphan_turn_ids])
                        .await
                        .map_err(store_error)?;
                    backend.mark_versions();
                    backend.mark_dirty(false);
                }
                if !plan.co_occurs_edge_ids.is_empty() {
                    backend.close_edges(&plan.co_occurs_edge_ids).await?;
                }
                if !plan.edges_to_close.is_empty() {
                    backend.close_edges(&plan.edges_to_close).await?;
                }
                for batch in plan.rewired_edges.chunks(EDGE_BATCH) {
                    backend.add_edges(batch).await?;
                }
                for dup_id in &plan.dup_node_ids {
                    backend.close_entity(dup_id).await?;
                }
                for (mut node, bare_name) in plan.nodes_to_normalize {
                    node.properties
                        .insert("name".to_owned(), Value::String(bare_name));
                    backend.replace_node(&node).await?;
                    backend.mark_dirty(false);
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

        let bare_proj = ok(storage.add_node(named_node("project", "bfm", false)).await);
        let pref_proj = ok(storage
            .add_node(named_node("project", "project:bfm", true))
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
}
