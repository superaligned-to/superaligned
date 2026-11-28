use super::{PostgresStorage, namespace_of};
use crate::core::types::MemoryFile;
use crate::store::port::StoreError;

impl PostgresStorage {
    pub(super) async fn read_locked(
        &self,
        id: &str,
        namespace: Option<&str>,
    ) -> Result<Option<MemoryFile>, StoreError> {
        let file = self.backend.record_for_update(id).await?;
        Ok(file.filter(|f| namespace.is_none_or(|ns| namespace_of(&f.frontmatter) == ns)))
    }
}
