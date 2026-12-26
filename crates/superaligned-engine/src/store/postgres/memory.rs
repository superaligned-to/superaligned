use std::path::PathBuf;

use crate::core::graph::build::graph_facts;
use crate::core::types::{MemoryFile, MemoryStatus, MemoryWrite};
use serde_json::Value;
use tokio_postgres::row::Row;
use tokio_postgres::types::ToSql;

use super::derive::{Change, Scope};
use super::record::{COUNTER_COLUMNS, Counters, NODE_COLUMNS, RECORDS, file_of, node_of, split};
use super::{Backend, EPOCH_ISO, namespace_of, store_error};
use crate::store::port::{MemoryPatch, StoreError};

const SELECT_COUNTERS: &str = "select access_count, last_accessed, recurrence_count, first_seen, last_seen, delivered_count, judged_count, used_count, misleading_count from node_counters where node_id = $1";

const SET_COUNTERS: &str = "insert into node_counters(node_id, access_count, last_accessed, recurrence_count, first_seen, last_seen, delivered_count, judged_count, used_count, misleading_count) \
values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) on conflict (node_id) do update set access_count = excluded.access_count, \
last_accessed = excluded.last_accessed, recurrence_count = excluded.recurrence_count, \
first_seen = excluded.first_seen, last_seen = excluded.last_seen, \
delivered_count = excluded.delivered_count, judged_count = excluded.judged_count, \
used_count = excluded.used_count, misleading_count = excluded.misleading_count";

fn same_namespace(before: Option<&MemoryFile>, namespace: &str) -> Result<(), StoreError> {
    if before.is_some_and(|file| namespace_of(&file.frontmatter) != namespace) {
        return Err(StoreError::message(
            "Memory id already belongs to another namespace",
        ));
    }
    Ok(())
}

impl Backend {
    pub(crate) fn file_from_row(&self, row: &Row) -> Result<MemoryFile, StoreError> {
        let node = node_of(row)?;
        let locator = self.locator_for(&node.id);
        Ok(file_of(locator, node, &Counters::of(row, 7)))
    }

    pub(super) async fn records(
        &self,
        filter: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Vec<MemoryFile>, StoreError> {
        self.settled().await?;
        self.raw_records(filter, params).await
    }

    pub(super) async fn raw_records(
        &self,
        filter: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Vec<MemoryFile>, StoreError> {
        let sql = format!("select {NODE_COLUMNS}, {COUNTER_COLUMNS} from {RECORDS}{filter}");
        let rows = self
            .raw_client()
            .await?
            .client()
            .query(&sql, params)
            .await
            .map_err(store_error)?;
        rows.iter().map(|row| self.file_from_row(row)).collect()
    }

    pub(super) async fn read_id(&self, id: &str) -> Result<Option<MemoryFile>, StoreError> {
        Ok(self.records(" and id = $1", &[&id]).await?.pop())
    }

    pub(super) async fn record_for_update(
        &self,
        id: &str,
    ) -> Result<Option<MemoryFile>, StoreError> {
        let client = self.active_client()?;
        let sql = format!(
            "select {NODE_COLUMNS} from nodes where id = $1 and revision_to is null and content is not null for update"
        );
        let rows = client.query(&sql, &[&id]).await.map_err(store_error)?;
        let Some(row) = rows.first() else {
            return Ok(None);
        };
        let node = node_of(row)?;
        let counters = client
            .query_opt(SELECT_COUNTERS, &[&id])
            .await
            .map_err(store_error)?
            .map(|row| Counters::of(&row, 0))
            .unwrap_or_default();
        Ok(Some(file_of(self.locator_for(id), node, &counters)))
    }

    pub(super) async fn save_counters(
        &self,
        before: Option<&MemoryFile>,
        id: &str,
        counters: &Counters,
    ) -> Result<(), StoreError> {
        let held = before.map_or_else(Counters::default, |file| Counters::read(&file.frontmatter));
        if held == *counters {
            return Ok(());
        }
        self.active_client()?
            .execute(
                SET_COUNTERS,
                &[
                    &id,
                    &counters.access_count,
                    &counters.last_accessed,
                    &counters.recurrence_count,
                    &counters.first_seen,
                    &counters.last_seen,
                    &counters.delivered_count,
                    &counters.judged_count,
                    &counters.used_count,
                    &counters.misleading_count,
                ],
            )
            .await
            .map_err(store_error)?;
        Ok(())
    }

    async fn put_record(
        &self,
        before: Option<&MemoryFile>,
        after: &MemoryFile,
    ) -> Result<(), StoreError> {
        let (node, counters) = split(&after.frontmatter, &after.content);
        if before.is_some() {
            self.replace_node(&node).await?;
        } else {
            self.insert_node(&node).await?;
        }
        self.save_counters(before, &node.id, &counters).await?;
        self.sync_links(before, after).await?;
        self.graph_put(after).await?;
        self.mark_changed(&node.id);
        self.mark_dirty(true);
        let change = Change {
            id: node.id.clone(),
            before: before.and_then(graph_facts),
            after: graph_facts(after),
        };
        self.derive(Scope::Around(&[change])).await?;
        if after.frontmatter.status() == Some(MemoryStatus::Forgotten) {
            self.erase_history(&node.id).await?;
        }
        Ok(())
    }

    pub(super) async fn write_memory(&self, write: &MemoryWrite) -> Result<PathBuf, StoreError> {
        let id = write
            .frontmatter
            .id()
            .filter(|id| !id.is_empty())
            .ok_or_else(|| StoreError::message("Memory id and namespace are required"))?;
        let namespace = namespace_of(&write.frontmatter);
        if namespace.is_empty() {
            return Err(StoreError::message("Memory id and namespace are required"));
        }
        let after = MemoryFile {
            locator: self.locator_for(id),
            frontmatter: write.frontmatter.clone(),
            content: write.content.trim().to_owned(),
        };
        if self.stages_new(id) {
            self.stage_memory(None, &after).await?;
            return Ok(PathBuf::from(after.locator));
        }
        if self.staging() {
            self.lock(&format!("memory:{id}")).await?;
            let before = self.staged_record(id, true).await?;
            same_namespace(before.as_ref(), namespace)?;
            self.stage_memory(before, &after).await?;
            return Ok(PathBuf::from(after.locator));
        }
        self.transaction_result(|| async {
            self.lock(&format!("memory:{id}")).await?;
            let before = self.record_for_update(id).await?;
            same_namespace(before.as_ref(), namespace)?;
            self.put_record(before.as_ref(), &after).await
        })
        .await?;
        Ok(PathBuf::from(after.locator))
    }

    pub(super) fn patched(
        &self,
        before: &MemoryFile,
        id: &str,
        patch: &MemoryPatch,
        clear: &[&str],
    ) -> Result<MemoryFile, StoreError> {
        let namespace = namespace_of(&before.frontmatter).to_owned();
        if let Some(patched) = patch.get("namespace")
            && patched.as_str() != Some(namespace.as_str())
        {
            return Err(StoreError::message("Cannot change a memory namespace"));
        }
        let mut merged = before.frontmatter.clone();
        for (key, value) in patch.entries() {
            merged.set(key, value.clone());
        }
        merged.set("id", id.to_owned());
        merged.set("namespace", namespace);
        let updated = patch
            .get("updated")
            .cloned()
            .unwrap_or_else(|| Value::from(EPOCH_ISO));
        merged.set("updated", updated);
        for field in clear {
            if *field == "id" || *field == "namespace" {
                return Err(StoreError::message("Cannot clear memory identity"));
            }
            merged.remove(field);
        }
        Ok(MemoryFile {
            locator: self.locator_for(id),
            frontmatter: merged,
            content: before.content.clone(),
        })
    }

    pub(super) async fn update_memory(
        &self,
        id: &str,
        patch: &MemoryPatch,
        clear: &[&str],
    ) -> Result<Option<MemoryFile>, StoreError> {
        if self.staging() {
            return self.stage_update(id, patch, clear).await;
        }
        self.transaction_result(|| async {
            let Some(before) = self.record_for_update(id).await? else {
                return Ok(None);
            };
            let after = self.patched(&before, id, patch, clear)?;
            self.put_record(Some(&before), &after).await?;
            Ok(Some(after))
        })
        .await
    }

    pub(super) async fn remove_memory(&self, id: &str) -> Result<(), StoreError> {
        self.transaction_result(|| async {
            let Some(before) = self.record_for_update(id).await? else {
                return Ok(());
            };
            self.derive_lock().await?;
            self.erase_node(id).await?;
            self.mark_changed(id);
            self.mark_dirty(true);
            let change = Change {
                id: id.to_owned(),
                before: graph_facts(&before),
                after: None,
            };
            self.derive(Scope::Around(&[change])).await
        })
        .await
    }
}
