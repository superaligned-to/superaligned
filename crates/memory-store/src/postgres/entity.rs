use super::{PostgresStorage, SELECT_MEMORY_COLUMNS, store_error};
use crate::port::StoreError;
use memory_core::js_json::JsonValue;
use memory_core::types::MemoryFile;

impl PostgresStorage {
    pub(super) async fn read_entity(
        &self,
        namespace: &str,
        names: &[String],
    ) -> Result<Vec<MemoryFile>, StoreError> {
        let names: Vec<String> = names.iter().map(|n| n.trim().to_lowercase()).collect();
        let rows = self.backend.work_client().await?.client().query(
            &format!("{SELECT_MEMORY_COLUMNS}memories where namespace = $1 and lower(trim(frontmatter->>'entityRef')) = any($2) order by id collate \"C\""),
            &[&namespace, &names],
        ).await.map_err(store_error)?;
        rows.iter()
            .map(|row| self.backend.file_from_row(row))
            .collect()
    }
    pub(super) async fn read_supersession_bucket(
        &self,
        namespace: &str,
        names: &[String],
        attributes: &JsonValue,
    ) -> Result<Vec<MemoryFile>, StoreError> {
        let names: Vec<String> = names.iter().map(|n| n.trim().to_lowercase()).collect();
        let attrs = attributes.to_json_string();
        let rows = self.backend.work_client().await?.client().query(
            &format!("{SELECT_MEMORY_COLUMNS}memories where namespace=$1 and lower(btrim(frontmatter->>'entityRef'))=any($2) and frontmatter->'structuredAttributes'=$3::text::jsonb order by id collate \"C\""),
            &[&namespace,&names,&attrs]).await.map_err(store_error)?;
        rows.iter()
            .map(|row| self.backend.file_from_row(row))
            .collect()
    }
}
