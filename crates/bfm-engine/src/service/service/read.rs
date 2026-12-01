//! Node queries and health/readiness reads.

use crate::core::access::{Permit, Read};
use crate::core::graph::types::Node;
use crate::core::json::num;
use crate::core::pagination::PageRequest;
use crate::core::search::nodes::{
    Condition, is_visible, matches as node_matches, order as node_order,
};
use serde_json::Value;

use crate::store::port::StorageLike;

use crate::service::fault::Fault;

use super::MemoryService;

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
}

const READY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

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
        self.check_graph(p)?;
        if query.limit == 0 {
            return Ok(Vec::new());
        }
        let nodes = self.visible_nodes(view, deadline).await?;
        let mut matched = Vec::new();
        for (idx, node) in nodes.into_iter().enumerate() {
            if idx & 255 == 0 {
                check_deadline(deadline)?;
            }
            if query.kind.as_deref().is_none_or(|k| node.kind == k)
                && node_matches(&node.properties, &query.conditions)
            {
                matched.push(node);
            }
        }
        if let Some((by, descending)) = &query.order_by {
            matched.sort_by(|a, b| node_order(a, b, by, *descending));
        }
        matched.truncate(query.limit);
        Ok(matched)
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
