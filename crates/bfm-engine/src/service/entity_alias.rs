//! The entity alias log's read path (the pure half is
//! `crate::core::entity_alias`).
//!
//! Alias decisions live as `alias` nodes in the graph store, scoped by
//! namespace.

use crate::core::entity_alias::{AliasTable, build_alias_table};
use crate::store::port::{StorageLike, StoreError};

/// `readAliasTable`: an empty alias log is the empty table.
pub async fn read_alias_table<S: StorageLike>(
    storage: &S,
    namespace: &str,
) -> Result<AliasTable, StoreError> {
    Ok(build_alias_table(&storage.aliases(namespace).await?))
}
