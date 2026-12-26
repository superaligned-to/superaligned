use crate::core::access::{Permit, Read};
use crate::core::graph::types::Node;
use crate::core::json::num;
use crate::core::search::nodes::{
    Condition, is_replaced, is_visible, matches as node_matches, order as node_order,
};
use serde_json::Value;

use crate::store::port::{Candidates, StorageLike};

use crate::service::fault::Fault;

use super::MemoryService;

#[derive(Clone, Copy, Debug, Default)]
pub struct NodeView {
    pub revision: Option<i64>,
    pub as_of_ms: Option<f64>,
}

#[derive(Clone, Debug)]
pub struct NodeQuery {
    pub kind: Option<String>,
    pub conditions: Vec<Condition>,
    pub order_by: Option<(String, bool)>,
    pub replaced: bool,
    pub limit: usize,
}

const FIRST_CANDIDATES: usize = 256;
const CANDIDATE_GROWTH: usize = 8;
const READY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

pub(crate) fn check_deadline(deadline: Option<tokio::time::Instant>) -> Result<(), Fault> {
    if deadline.is_some_and(|d| tokio::time::Instant::now() >= d) {
        return Err(Fault::unavailable("query exceeded timeout_ms"));
    }
    Ok(())
}

impl<S: StorageLike + 'static> MemoryService<S> {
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
        let at = view.as_of_ms.unwrap_or_else(|| (self.clock.wall_ms)());
        let is_wanted = if query.replaced {
            is_replaced
        } else {
            is_visible
        };
        let ask = Candidates {
            revision: view.revision,
            kind: query.kind.as_deref(),
            conditions: &query.conditions,
            order_by: query
                .order_by
                .as_ref()
                .map(|(by, down)| (by.as_str(), *down)),
        };
        let mut cap = query.limit.saturating_mul(2).max(FIRST_CANDIDATES);
        let mut matched = loop {
            check_deadline(deadline)?;
            let (nodes, all) = self.storage.candidate_nodes(ask, cap).await?;
            let mut matched = Vec::new();
            for (idx, node) in nodes.into_iter().enumerate() {
                if idx & 255 == 0 {
                    check_deadline(deadline)?;
                }
                if query.kind.as_deref().is_none_or(|k| node.kind == k)
                    && node_matches(&node.properties, &query.conditions)
                    && is_wanted(&node, at)
                {
                    matched.push(node);
                }
            }
            if all || matched.len() >= query.limit {
                break matched;
            }
            cap = cap.saturating_mul(CANDIDATE_GROWTH);
        };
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
        out
    }

    pub async fn health(&self) -> Value {
        let (ok, db) = self.db_state().await;
        let embeddings_status = self.embeddings.status_for(&*self.storage).await;
        let embeddings_val = serde_json::to_value(&embeddings_status).unwrap_or(Value::Null);
        let learning_val = serde_json::json!({
            "enabled": self.learning.enabled,
            "typeDecay": self.learning.effective_type_decay(),
            "candidateFiltering": self.learning.effective_candidate_filtering(),
            "contradictionSuppression": self.learning.effective_contradiction_suppression(),
            "corroborationThreshold": self.learning.corroboration_threshold,
            "dormancyDaysEphemeral": self.learning.dormancy_days_ephemeral,
            "dormancyDaysCode": self.learning.dormancy_days_code,
        });
        Value::Object(
            vec![
                ("ok".to_owned(), Value::Bool(ok)),
                ("database".to_owned(), db),
                ("embeddings".to_owned(), embeddings_val),
                ("learning".to_owned(), learning_val),
            ]
            .into_iter()
            .collect(),
        )
    }
}
