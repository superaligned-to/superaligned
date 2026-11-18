use bfm_core::access::AccessContext;
use bfm_core::json::ser;
use bfm_store::port::StorageLike;
use serde_json::Value;

use crate::entity_alias::read_alias_table_for_namespaces;
use crate::fault::{Fault, ServiceCode};
use crate::overview::build_overview;

use super::MemoryService;

impl<S: StorageLike + 'static> MemoryService<S> {
    pub async fn refresh_overview_stats(&self, access: &AccessContext<'_>) -> Result<(), Fault> {
        let now = || self.now();
        let now_ms = crate::parse_instant(&now()).unwrap_or(0.0);
        for ns in access.read_namespaces {
            let mut row = self.storage.read_stats(ns).await?;
            if let Some(row) = row.as_mut() {
                row.advance(now_ms);
            }
            if row.is_none_or(|row| {
                row.needs_rebuild || (row.dated > 0 && row.created_instants.is_empty())
            }) {
                crate::overview_stats::rebuild(&*self.storage, &self.data_dir, ns, now_ms).await?;
            }
            let read = std::slice::from_ref(ns);
            let facts = match self.storage.graph_facts(read).await? {
                Some(facts) => facts,
                None => self
                    .storage
                    .read_all_memories(Some(ns))
                    .await?
                    .iter()
                    .filter_map(bfm_core::graph::build::graph_facts)
                    .collect(),
            };
            let aliases = read_alias_table_for_namespaces(&self.data_dir, read).await?;
            let view = bfm_core::graph::store::facts_view(
                &bfm_core::graph::store::live_facts(&facts, read),
                Some(&aliases),
            );
            let count = view
                .adjacency
                .values()
                .flat_map(|bucket| bucket.iter().map(bfm_core::graph::types::edge_id))
                .collect::<std::collections::BTreeSet<_>>()
                .len();
            crate::overview::cache_connections(&self.data_dir, ns, count);
        }
        crate::usage::refresh_usage(&self.data_dir, &now).await;
        Ok(())
    }

    pub async fn overview(&self, access: &AccessContext<'_>) -> Result<Value, Fault> {
        if !access.capabilities.admin {
            return Err(Fault::service(
                ServiceCode::Forbidden,
                "overview is not authorized",
            ));
        }
        let eff = self.settings.read().await;
        let ns = access.write_namespace;
        let now = || self.now();
        let out = build_overview(
            &crate::overview::OverviewDeps {
                data_dir: &self.data_dir,
                storage: &*self.storage,
                agents: Vec::new(),
                usage: Default::default(),
                silence_hours: eff.num("agent_silence_hours"),
                now: &now,
                graph: None,
            },
            ns,
        )
        .await?;
        Ok(ser(&out))
    }
}
