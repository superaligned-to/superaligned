use std::path::PathBuf;

use bfm_core::graph::build::graph_facts;
use bfm_core::types::{MemoryFile, MemoryStatus, MemoryWrite};
use serde_json::Value;
use tokio_postgres::row::Row;
use tokio_postgres::types::ToSql;

use super::derive::Scope;
use super::record::{COUNTER_COLUMNS, Counters, NODE_COLUMNS, RECORDS, file_of, node_of, split};
use super::{
    Backend, EPOCH_ISO, encode_uri_component, file_json, namespace_of, parse_cached_file,
    store_error,
};
use crate::port::{MemoryPatch, StoreError};

const SELECT_COUNTERS: &str = "select access_count, last_accessed, recurrence_count, first_seen, last_seen from node_counters where node_id = $1";

const SET_COUNTERS: &str = "insert into node_counters(node_id, access_count, last_accessed, recurrence_count, first_seen, last_seen) \
values ($1, $2, $3, $4, $5, $6) on conflict (node_id) do update set access_count = excluded.access_count, \
last_accessed = excluded.last_accessed, recurrence_count = excluded.recurrence_count, \
first_seen = excluded.first_seen, last_seen = excluded.last_seen";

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
        let sql = format!("select {NODE_COLUMNS}, {COUNTER_COLUMNS} from {RECORDS}{filter}");
        let rows = self
            .work_client()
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

    /// `cachedMemory`: the revision that wrote the open version is the
    /// coherence key, the cache holds the serialized record, and a cache
    /// problem never replaces the read. The counters are read fresh, because
    /// bumping one writes no version.
    pub(super) async fn cached_memory(&self, id: &str) -> Result<Option<MemoryFile>, StoreError> {
        let Some(cache) = &self.cache else {
            return self.read_id(id).await;
        };
        if self.in_transaction() {
            return self.read_id(id).await;
        }
        let sql =
            format!("select revision_from::text, {COUNTER_COLUMNS} from {RECORDS} and id = $1");
        let rows = self
            .work_client()
            .await?
            .client()
            .query(&sql, &[&id])
            .await
            .map_err(store_error)?;
        let Some(row) = rows.first() else {
            return Ok(None);
        };
        let version: String = row.get(0);
        let key = format!(
            "memory:{}:{}:{}:{}",
            self.identity,
            self.graph,
            version,
            encode_uri_component(id)
        );
        if let Some(value) = cache.get(&key).await
            && let Some(mut parsed) = parse_cached_file(&value, &self.locator_for(id), id)
        {
            Counters::of(row, 1).apply(&mut parsed.frontmatter);
            return Ok(Some(parsed));
        }
        let result = self.read_id(id).await?;
        if let Some(file) = &result {
            cache.set(&key, &file_json(file)).await;
        }
        Ok(result)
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

    async fn put_record(
        &self,
        before: Option<&MemoryFile>,
        after: &MemoryFile,
    ) -> Result<(), StoreError> {
        let (node, counters) = split(&after.frontmatter, &after.content);
        let held = match before {
            Some(file) => {
                self.replace_node(&node).await?;
                Counters::read(&file.frontmatter)
            }
            None => {
                self.insert_node(&node).await?;
                Counters::default()
            }
        };
        if held != counters {
            self.active_client()?
                .execute(
                    SET_COUNTERS,
                    &[
                        &node.id,
                        &counters.access_count,
                        &counters.last_accessed,
                        &counters.recurrence_count,
                        &counters.first_seen,
                        &counters.last_seen,
                    ],
                )
                .await
                .map_err(store_error)?;
        }
        self.sync_links(before, after).await?;
        self.graph_put(after).await?;
        self.mark_changed(&node.id);
        self.mark_dirty(true);
        self.derive(Scope::Around {
            id: &node.id,
            before: before.and_then(graph_facts).as_ref(),
            after: graph_facts(after).as_ref(),
        })
        .await?;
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
        self.transaction_result(|| async {
            self.lock(&format!("memory:{id}")).await?;
            let before = self.record_for_update(id).await?;
            if before
                .as_ref()
                .is_some_and(|file| namespace_of(&file.frontmatter) != namespace)
            {
                return Err(StoreError::message(
                    "Memory id already belongs to another namespace",
                ));
            }
            self.put_record(before.as_ref(), &after).await?;
            self.stats_delta(before.as_ref(), Some(&after)).await
        })
        .await?;
        Ok(PathBuf::from(after.locator))
    }

    pub(super) async fn update_memory(
        &self,
        id: &str,
        patch: &MemoryPatch,
        clear: &[&str],
    ) -> Result<Option<MemoryFile>, StoreError> {
        self.transaction_result(|| async {
            let Some(before) = self.record_for_update(id).await? else {
                return Ok(None);
            };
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
            let after = MemoryFile {
                locator: self.locator_for(id),
                frontmatter: merged,
                content: before.content.clone(),
            };
            self.put_record(Some(&before), &after).await?;
            self.stats_delta(Some(&before), Some(&after)).await?;
            Ok(Some(after))
        })
        .await
    }

    pub(super) async fn move_memory(
        &self,
        src: &MemoryFile,
        write: &MemoryWrite,
    ) -> Result<MemoryFile, StoreError> {
        let id = self.id_for(&src.locator)?;
        let namespace = namespace_of(&write.frontmatter);
        if namespace.is_empty() {
            return Err(StoreError::message("Invalid memory move identity"));
        }
        if src.frontmatter.id() != Some(id.as_str()) || write.frontmatter.id() != Some(id.as_str())
        {
            return Err(StoreError::message("Invalid memory move identity"));
        }
        let src_namespace = namespace_of(&src.frontmatter);
        self.transaction_result(|| async {
            let Some(current) = self.record_for_update(&id).await? else {
                return Err(StoreError::message("Memory no longer exists"));
            };
            let current_namespace = namespace_of(&current.frontmatter);
            if current_namespace == namespace {
                return Ok(current);
            }
            if current_namespace != src_namespace
                || current.content != src.content
                || !current.frontmatter.same_ignoring_use(&src.frontmatter)
            {
                return Err(StoreError::message(
                    "Memory changed before promotion; retry the request",
                ));
            }
            let after = MemoryFile {
                locator: self.locator_for(&id),
                frontmatter: write.frontmatter.clone(),
                content: write.content.trim().to_owned(),
            };
            self.put_record(Some(&current), &after).await?;
            self.lock_stats_namespaces(current_namespace, namespace)
                .await?;
            self.stats_delta(Some(&current), None).await?;
            self.stats_delta(None, Some(&after)).await?;
            Ok(after)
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
            self.derive(Scope::Around {
                id,
                before: graph_facts(&before).as_ref(),
                after: None,
            })
            .await?;
            self.stats_delta(Some(&before), None).await
        })
        .await
    }
}
