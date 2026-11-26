use super::{PostgresStorage, SELECT_ROW_FOR_UPDATE, namespace_of, store_error};
use crate::port::StoreError;
use bfm_core::types::MemoryFile;

impl PostgresStorage {
    pub(super) async fn read_locked(
        &self,
        id: &str,
        namespace: Option<&str>,
    ) -> Result<Option<MemoryFile>, StoreError> {
        let client = self.backend.active_client()?;
        let rows = client
            .query(SELECT_ROW_FOR_UPDATE, &[&id])
            .await
            .map_err(store_error)?;
        let file = rows
            .first()
            .map(|row| self.backend.file_from_row(row))
            .transpose()?;
        Ok(file.filter(|f| namespace.is_none_or(|ns| namespace_of(&f.frontmatter) == ns)))
    }
}
