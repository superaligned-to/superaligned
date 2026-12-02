use crate::core::entity_alias::{AliasTable, build_alias_table};
use crate::store::port::{StorageLike, StoreError};

pub async fn read_alias_table<S: StorageLike>(
    storage: &S,
    namespace: &str,
) -> Result<AliasTable, StoreError> {
    Ok(build_alias_table(&storage.aliases(namespace).await?))
}
