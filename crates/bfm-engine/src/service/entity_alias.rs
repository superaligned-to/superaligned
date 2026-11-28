//! The entity alias log's read and append paths (the pure half is
//! `crate::core::entity_alias`).
//!
//! Alias decisions live as versioned `alias` nodes in the graph store, scoped
//! by namespace.

use std::path::Path;

use crate::core::access::{Permit, Read, Write};
use crate::core::entity_alias::{AliasEntry, AliasTable, build_alias_table, namespace_order};
use crate::core::temporal::parse_instant;
use crate::store::port::{StorageLike, StoreError};
use crate::store::registry::{AnyStateStore, state_store_at};

use crate::service::fault::Fault;
use crate::service::sanitize::screen_content;
use crate::service::service::{MemoryService, ensure_screened};

const MAX_ALIAS_COMMIT: usize = 1000;

/// `readAliasTable`: an empty alias log is the empty table.
pub async fn read_alias_table(data_dir: &Path, namespace: &str) -> Result<AliasTable, StoreError> {
    let entries = read_alias_log(data_dir, namespace).await?;
    Ok(build_alias_table(&entries))
}

/// `readAliasTableForNamespaces`: merge tables for the authorized namespace set.
pub async fn read_alias_table_for_namespaces(
    data_dir: &Path,
    namespaces: &[String],
) -> Result<AliasTable, StoreError> {
    if let [single] = namespaces {
        return read_alias_table(data_dir, single).await;
    }
    let mut entries: Vec<AliasEntry> = Vec::new();
    for namespace in namespace_order(namespaces) {
        entries.extend(
            read_alias_table(data_dir, &namespace)
                .await?
                .entries()
                .to_vec(),
        );
    }
    Ok(build_alias_table(&entries))
}

/// `appendAliasEntries`: records alias decisions in the graph store.
pub async fn append_alias_entries(
    data_dir: &Path,
    namespace: &str,
    entries: &[AliasEntry],
) -> Result<(), StoreError> {
    if entries.is_empty() {
        return Ok(());
    }
    let AnyStateStore::Postgres(store) = &*state_store_at(data_dir)?;
    store.add_aliases(namespace, entries).await
}

pub async fn read_alias_log(
    data_dir: &Path,
    namespace: &str,
) -> Result<Vec<AliasEntry>, StoreError> {
    let AnyStateStore::Postgres(store) = &*state_store_at(data_dir)?;
    store.aliases(namespace).await
}

fn has_forbidden_control(text: &str) -> bool {
    text.bytes().any(|b| b == 0 || b == b'\n' || b == b'\r')
}

impl<S: StorageLike + 'static> MemoryService<S> {
    /// Reads the alias log entries for the permitted graph.
    pub async fn alias_log(&self, p: Permit<'_, Read>) -> Result<Vec<AliasEntry>, Fault> {
        self.check_graph(p)?;
        read_alias_log(&self.data_dir, p.graph().as_str())
            .await
            .map_err(Fault::from)
    }

    /// Validates and appends alias log entries for the permitted graph, then
    /// schedules a projection refresh.
    pub async fn commit_aliases(
        &self,
        p: Permit<'_, Write>,
        entries: &[AliasEntry],
    ) -> Result<Vec<AliasEntry>, Fault> {
        self.check_graph(p)?;
        let policy = self.ingest_policy()?;
        if entries.len() > MAX_ALIAS_COMMIT {
            return Err(Fault::bad_request(format!(
                "cannot commit more than {MAX_ALIAS_COMMIT} alias entries at once"
            )));
        }
        let default_at = self.now();
        let mut validated = Vec::with_capacity(entries.len());
        for (i, entry) in entries.iter().enumerate() {
            ensure_screened(screen_content(&entry.from, &policy.never_store))?;
            ensure_screened(screen_content(&entry.to, &policy.never_store))?;
            if let Some(reason) = &entry.reason {
                ensure_screened(screen_content(reason, &policy.never_store))?;
            }
            let from = entry.from.trim();
            let to = entry.to.trim();
            if from.is_empty() || to.is_empty() {
                return Err(Fault::bad_request(format!(
                    "entries[{i}]: from and to must be non-empty strings"
                )));
            }
            if has_forbidden_control(&entry.from)
                || has_forbidden_control(&entry.to)
                || has_forbidden_control(&entry.at)
                || entry.reason.as_deref().is_some_and(has_forbidden_control)
            {
                return Err(Fault::bad_request(format!(
                    "entries[{i}]: alias entry contains a forbidden control character"
                )));
            }
            let at = if entry.at.trim().is_empty() {
                default_at.clone()
            } else {
                if parse_instant(entry.at.trim()).is_none() {
                    return Err(Fault::bad_request(format!(
                        "entries[{i}]: invalid ISO-8601 timestamp: {}",
                        entry.at
                    )));
                }
                entry.at.trim().to_owned()
            };
            validated.push(AliasEntry {
                from: from.to_owned(),
                to: to.to_owned(),
                verdict: entry.verdict,
                at,
                reason: entry.reason.clone(),
            });
        }
        if validated.is_empty() {
            return Ok(validated);
        }
        let ns = p.graph().as_str();
        append_alias_entries(&self.data_dir, ns, &validated).await?;
        self.reindex(ns);
        Ok(validated)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::entity_alias::Verdict;
    use crate::service::test_support::temp_dir;

    fn entry(from: &str, to: &str) -> AliasEntry {
        AliasEntry {
            from: from.to_owned(),
            to: to.to_owned(),
            verdict: Verdict::Same,
            at: "2026-06-15T03:00:00.000Z".to_owned(),
            reason: None,
        }
    }

    #[tokio::test]
    async fn an_appended_merge_resolves_on_the_next_read() {
        let dir = temp_dir("memory-alias-");
        append_alias_entries(dir.path(), "team", &[entry("project:Memory", "memory")])
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        let table = read_alias_table(dir.path(), "team")
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(table.resolve("PROJECT:memory"), "memory");
        // One tenant's file does not reach another's.
        let other = read_alias_table(dir.path(), "main")
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(other.resolve("project:memory"), "project:memory");
    }

    #[tokio::test]
    async fn namespace_aliases_merge_in_canonical_order() {
        let dir = temp_dir("memory-alias-namespaces-");
        append_alias_entries(dir.path(), "alpha", &[entry("x", "alpha-x")])
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        append_alias_entries(dir.path(), "team", &[entry("x", "team-x")])
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        let namespaces = vec!["team".to_owned(), "alpha".to_owned()];
        let table = read_alias_table_for_namespaces(dir.path(), &namespaces)
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(table.resolve("x"), "team-x");
    }
}
