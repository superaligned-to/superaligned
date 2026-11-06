use super::{PostgresStorage, SELECT_ROW_FOR_UPDATE, store_error};
use crate::port::StoreError;
use memory_core::types::MemoryFile;

impl PostgresStorage {
    pub(super) async fn read_locked(
        &self,
        id: &str,
        namespace: Option<&str>,
    ) -> Result<Option<MemoryFile>, StoreError> {
        let client = self.backend.active_client()?;
        let rows=match namespace {
            Some(ns)=>client.query("select id,namespace,frontmatter::text,content from memories where id=$1 and namespace=$2 for update",&[&id,&ns]).await,
            None=>client.query(SELECT_ROW_FOR_UPDATE,&[&id]).await,
        }.map_err(store_error)?;
        rows.first()
            .map(|row| self.backend.file_from_row(row))
            .transpose()
    }
}
