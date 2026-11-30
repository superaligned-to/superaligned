//! The entity alias log's read path (the pure half is
//! `crate::core::entity_alias`).
//!
//! Alias decisions live as `alias` nodes in the graph store, scoped by
//! namespace.

use std::path::Path;

use crate::core::entity_alias::{AliasEntry, AliasTable, build_alias_table, namespace_order};
use crate::store::port::StoreError;
use crate::store::registry::{AnyStateStore, state_store_at};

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

pub async fn read_alias_log(
    data_dir: &Path,
    namespace: &str,
) -> Result<Vec<AliasEntry>, StoreError> {
    let AnyStateStore::Postgres(store) = &*state_store_at(data_dir)?;
    store.aliases(namespace).await
}
