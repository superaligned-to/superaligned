//! List and count requests.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use crate::core::access::{Lifecycle, Permit, Read};
use crate::core::graph::types::Node;
use crate::core::json::num;
use crate::core::pagination::PageRequest;
use crate::core::search::collapse::{
    COLLAPSE_LEXICAL, CollapseOptions, CollapsibleRow, collapse_near_duplicates,
};
use crate::core::search::community::CommunityMode;
use crate::core::search::nodes::{
    Cmp, Condition, is_visible, matches as node_matches, order as node_order,
};
use crate::core::source_turn::linked_turn_ids;
use crate::core::temporal::{is_current, is_indexable};
use serde_json::Value;

use crate::core::types::MemoryFile;
use crate::store::port::{MemoryPatch, StorageLike};
use crate::store::vectors::Owner;

use crate::service::audit::{AuditEntry, append_audit_strict};
use crate::service::embeddings::vector_store::vector_store_for;
use crate::service::fault::Fault;
use crate::service::sanitize::{screen_content, screen_value};

use super::vectors::CommunityRetrieval;
use super::write::ensure_screened;
use super::{MemoryService, assert_safe_id};

#[derive(Clone, Debug)]
pub struct ListRequest {
    pub page: PageRequest,
    pub search: Option<Value>,
    pub entity_ref: Option<Value>,
}

#[derive(Clone, Debug)]
pub struct CountRequest {
    pub group_by: Value,
    pub category: Option<Value>,
    pub entity_ref: Option<Value>,
    pub since: Option<Value>,
    pub until: Option<Value>,
}

/// The moment a node read looks at: a graph revision, an instant, or both.
/// With neither it is the open versions as of now.
#[derive(Clone, Copy, Debug, Default)]
pub struct NodeView {
    pub revision: Option<i64>,
    pub as_of_ms: Option<f64>,
}

/// A structured query over the nodes of a graph.
#[derive(Clone, Debug)]
pub struct NodeQuery {
    pub kind: Option<String>,
    pub conditions: Vec<Condition>,
    /// A property path and whether it sorts descending; ids order the rest.
    pub order_by: Option<(String, bool)>,
    pub limit: usize,
    /// Optional derived community filter or expansion at one `(run_id, level)`.
    pub community: Option<CommunityRetrieval>,
}

/// Per-node community membership metadata returned alongside `/query`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommunityQueryMember {
    pub node_id: String,
    pub community_id: i32,
    pub expanded: bool,
}

/// Summary of community filtering/expansion applied to a structured node query.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommunityQuerySummary {
    pub run_id: String,
    pub level: i32,
    pub mode: &'static str,
    pub community_ids: Vec<i32>,
    pub expanded_count: usize,
    pub memberships: Vec<CommunityQueryMember>,
}

/// Result of a structured node query with optional community metadata.
#[derive(Clone, Debug)]
pub struct NodeQueryOutcome {
    pub nodes: Vec<Node>,
    pub community: Option<CommunityQuerySummary>,
}

const READY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

fn locator_contained(locator: &str) -> bool {
    let absolute = locator.starts_with('/');
    let bad = locator.split('/').any(|s| s == ".." || s.is_empty());
    !(absolute || bad)
}

pub(crate) fn check_deadline(deadline: Option<tokio::time::Instant>) -> Result<(), Fault> {
    if deadline.is_some_and(|d| tokio::time::Instant::now() >= d) {
        return Err(Fault::unavailable("query exceeded timeout_ms"));
    }
    Ok(())
}

impl<S: StorageLike + 'static> MemoryService<S> {
    /// The nodes a result may name at `view`: not retracted, and valid at the
    /// instant asked about (now, when none was).
    ///
    /// # Errors
    ///
    /// The store's failure, when it cannot read the revision, or unavailable
    /// when `deadline` expires.
    pub(crate) async fn visible_nodes(
        &self,
        view: NodeView,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<Vec<Node>, Fault> {
        check_deadline(deadline)?;
        let at = view.as_of_ms.unwrap_or_else(|| (self.clock.wall_ms)());
        let nodes = self.storage.nodes_at(view.revision).await?;
        let mut visible = Vec::with_capacity(nodes.len());
        for (idx, node) in nodes.into_iter().enumerate() {
            if idx & 255 == 0 {
                check_deadline(deadline)?;
            }
            if is_visible(&node, at) {
                visible.push(node);
            }
        }
        Ok(visible)
    }

    /// Nodes of one type whose properties satisfy a filter, in the order asked
    /// for, at most `limit` of them.
    ///
    /// # Errors
    ///
    /// The store's failure, when it cannot read the revision, or unavailable
    /// when `deadline` expires.
    pub async fn query_nodes(
        &self,
        p: Permit<'_, Read>,
        view: NodeView,
        query: &NodeQuery,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<Vec<Node>, Fault> {
        Ok(self
            .query_nodes_detailed(p, view, query, deadline)
            .await?
            .nodes)
    }

    /// Nodes matching `query` along with optional community expansion/filter
    /// metadata when `query.community` is set.
    ///
    /// # Errors
    ///
    /// The store's failure, not found when the named community run or level
    /// does not exist, or unavailable when `deadline` expires.
    pub async fn query_nodes_detailed(
        &self,
        p: Permit<'_, Read>,
        view: NodeView,
        query: &NodeQuery,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<NodeQueryOutcome, Fault> {
        self.check_graph(p)?;
        let policy = self.ingest_policy()?;
        if let Some(kind) = &query.kind {
            ensure_screened(screen_content(kind, &policy.never_store))?;
        }
        if let Some((by, _)) = &query.order_by {
            ensure_screened(screen_content(by, &policy.never_store))?;
        }
        for cond in &query.conditions {
            ensure_screened(screen_content(&cond.path, &policy.never_store))?;
            for cmp in &cond.cmps {
                match cmp {
                    Cmp::Eq(v)
                    | Cmp::Ne(v)
                    | Cmp::Gt(v)
                    | Cmp::Gte(v)
                    | Cmp::Lt(v)
                    | Cmp::Lte(v) => ensure_screened(screen_value(v, &policy.never_store))?,
                    Cmp::In(items) => {
                        for item in items {
                            ensure_screened(screen_value(item, &policy.never_store))?;
                        }
                    }
                    Cmp::Prefix(prefix) => {
                        ensure_screened(screen_content(prefix, &policy.never_store))?;
                    }
                    Cmp::Exists(_) => {}
                }
            }
        }
        let nodes = self.visible_nodes(view, deadline).await?;
        let (nodes, map) = self
            .prepare_community(query.community.as_ref(), nodes)
            .await?;
        if query.limit == 0 {
            return Ok(NodeQueryOutcome {
                nodes: Vec::new(),
                community: None,
            });
        }
        let mut matched = Vec::new();
        for (idx, node) in nodes.iter().enumerate() {
            if idx & 255 == 0 {
                check_deadline(deadline)?;
            }
            if query.kind.as_deref().is_none_or(|k| node.kind == k)
                && node_matches(&node.properties, &query.conditions)
            {
                matched.push(node.clone());
            }
        }
        if let Some((by, descending)) = &query.order_by {
            matched.sort_by(|a, b| node_order(a, b, by, *descending));
        }

        let Some((cr, map)) = query.community.as_ref().zip(map.as_ref()) else {
            matched.truncate(query.limit);
            return Ok(NodeQueryOutcome {
                nodes: matched,
                community: None,
            });
        };

        let mut expanded_ids: HashSet<String> = HashSet::new();
        let mode_str = match &cr.mode {
            CommunityMode::Annotate => "annotate",
            CommunityMode::Filter(_) => "filter",
            CommunityMode::Expand => {
                let mut seen: HashSet<String> = matched.iter().map(|n| n.id.clone()).collect();
                let seed_cids: BTreeSet<i32> = matched
                    .iter()
                    .filter_map(|n| map.community_of(&n.id))
                    .collect();
                let visible_by_id: HashMap<&str, &Node> =
                    nodes.iter().map(|n| (n.id.as_str(), n)).collect();
                for cid in &seed_cids {
                    for member_id in map.members_of(*cid) {
                        if let Some(node) = visible_by_id.get(member_id.as_str())
                            && seen.insert(member_id.clone())
                        {
                            expanded_ids.insert(member_id.clone());
                            matched.push((*node).clone());
                        }
                    }
                }
                if let Some((by, descending)) = &query.order_by {
                    matched.sort_by(|a, b| node_order(a, b, by, *descending));
                }
                "expand"
            }
        };
        matched.truncate(query.limit);

        let mut memberships = Vec::new();
        let mut community_ids_set: BTreeSet<i32> = BTreeSet::new();
        let mut expanded_count = 0usize;
        for node in &matched {
            if let Some(cid) = map.community_of(&node.id) {
                let expanded = expanded_ids.contains(&node.id);
                if expanded {
                    expanded_count += 1;
                }
                community_ids_set.insert(cid);
                memberships.push(CommunityQueryMember {
                    node_id: node.id.clone(),
                    community_id: cid,
                    expanded,
                });
            }
        }
        let community_ids: Vec<i32> = match &cr.mode {
            CommunityMode::Filter(allowed) => allowed.iter().copied().collect(),
            CommunityMode::Annotate | CommunityMode::Expand => {
                community_ids_set.into_iter().collect()
            }
        };

        Ok(NodeQueryOutcome {
            nodes: matched,
            community: Some(CommunityQuerySummary {
                run_id: cr.run_id.clone(),
                level: cr.level,
                mode: mode_str,
                community_ids,
                expanded_count,
                memberships,
            }),
        })
    }

    /// Groups `items`, each an id and its content, by near-duplicate.
    pub async fn duplicate_groups(
        &self,
        _p: Permit<'_, Read>,
        items: &[(String, String)],
    ) -> Result<BTreeMap<String, Vec<String>>, Fault> {
        if items.is_empty() {
            return Ok(BTreeMap::new());
        }
        let mut vectors: std::collections::HashMap<String, Vec<f64>> =
            std::collections::HashMap::new();
        if let Some(emb) = self.embeddings.as_deref() {
            let space = emb.space().map_err(|e| Fault::unavailable(e.to_string()))?;
            let store = vector_store_for(&self.data_dir, Owner::Node, &space);
            vectors.extend(store.vectors_for(items).await);
        }
        let rows: Vec<CollapsibleRow> = items
            .iter()
            .map(|(id, content)| CollapsibleRow {
                id: id.clone(),
                content: content.clone(),
                vector: vectors.get(id).cloned(),
            })
            .collect();
        let cosine = self.ingest_policy()?.semantic_dedup_threshold;
        Ok(collapse_near_duplicates(
            &rows,
            CollapseOptions {
                cosine,
                lexical: COLLAPSE_LEXICAL,
            },
        )
        .duplicates)
    }

    pub async fn get(&self, p: Permit<'_, Read>, raw_id: &Value) -> Result<MemoryFile, Fault> {
        self.current(p.graph().as_str(), raw_id).await
    }

    pub(crate) async fn current(&self, ns: &str, raw_id: &Value) -> Result<MemoryFile, Fault> {
        let file = self.stored(ns, raw_id).await?;
        if !is_current(&file.frontmatter, (self.clock.wall_ms)()) {
            let id = file.frontmatter.id().unwrap_or_default();
            return Err(Fault::not_found(format!("no such memory: {id}")));
        }
        Ok(file)
    }

    /// A stored memory by id, current or replaced. Only a forgotten or
    /// archived record reads as missing.
    pub async fn read(&self, p: Permit<'_, Read>, raw_id: &Value) -> Result<MemoryFile, Fault> {
        self.stored(p.graph().as_str(), raw_id).await
    }

    pub(crate) async fn stored(&self, ns: &str, raw_id: &Value) -> Result<MemoryFile, Fault> {
        let id = assert_safe_id(raw_id)?;
        let missing = || Fault::not_found(format!("no such memory: {id}"));
        let Some(file) = self.storage.get_memory_by_id(&id, None).await? else {
            return Err(missing());
        };
        if file.frontmatter.get("namespace").and_then(Value::as_str) != Some(ns) {
            return Err(missing());
        }
        if !locator_contained(&file.locator) {
            return Err(Fault::not_found(
                "memory resolves outside the data directory",
            ));
        }
        if !is_indexable(&file.frontmatter) {
            return Err(missing());
        }
        Ok(file)
    }

    pub async fn forget(&self, p: Permit<'_, Lifecycle>, raw_id: &Value) -> Result<(), Fault> {
        let ns = p.graph().as_str();
        let file = self.current(ns, raw_id).await?;
        let id = file.frontmatter.id().unwrap_or_default().to_owned();
        let at = self.now();
        let mut patch = MemoryPatch::new();
        patch.set("status", "forgotten");
        patch.set("forgottenAt", at.clone());
        self.storage.update_memory(&id, &patch, &[]).await?;
        append_audit_strict(
            &self.cfg.data_dir,
            &AuditEntry {
                at,
                actor: p.actor().clone(),
                graph: ns.to_owned(),
                key: "memory.forget".to_owned(),
                from: serde_json::json!({ "id": id }),
                to: serde_json::json!({ "status": "forgotten" }),
            },
        )
        .await?;
        let turns: HashSet<String> = linked_turn_ids(&file.frontmatter).into_iter().collect();
        let _ = self.drop_orphan_turns(ns, &turns).await;
        self.projections.evict_namespace(ns).await;
        self.reindex(ns);
        Ok(())
    }

    async fn db_state(&self) -> (bool, Value) {
        let kv = |k: &str, v: Value| (k.to_owned(), v);
        match tokio::time::timeout(READY_TIMEOUT, self.storage.schema_version()).await {
            Ok(Ok(ver)) => {
                let cur = ver.is_none_or(|(have, want)| have == want);
                let mut db = vec![kv("ok", Value::Bool(cur))];
                if let Some((have, want)) = ver {
                    db.push(kv("schemaVersion", num(have as f64)));
                    db.push(kv("currentSchemaVersion", num(want as f64)));
                }
                (cur, Value::Object(db.into_iter().collect()))
            }
            _ => (
                false,
                Value::Object(
                    vec![
                        kv("ok", Value::Bool(false)),
                        kv("error", Value::String("database unreachable".to_owned())),
                    ]
                    .into_iter()
                    .collect(),
                ),
            ),
        }
    }

    pub async fn readiness(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        match tokio::time::timeout(READY_TIMEOUT, self.storage.schema_version()).await {
            Ok(Ok(Some((have, want)))) if have != want => out.push("schema_stale"),
            Ok(Ok(_)) => {}
            _ => out.push("database_unreachable"),
        }
        if self.embeddings.is_some() && self.is_warming() {
            out.push("embeddings_warming");
        }
        out
    }

    pub async fn health(&self) -> Value {
        let (ok, db) = self.db_state().await;
        Value::Object(
            vec![
                ("ok".to_owned(), Value::Bool(ok)),
                ("database".to_owned(), db),
            ]
            .into_iter()
            .collect(),
        )
    }
}
