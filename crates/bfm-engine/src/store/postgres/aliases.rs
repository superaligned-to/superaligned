use crate::core::entity_alias::AliasEntry;
use serde_json::Value;

use super::record::object;
use super::{Backend, PostgresStateStore, PostgresStorage, store_error};
use crate::store::port::StoreError;

pub const ALIAS: &str = "alias";

const SELECT_ALIASES: &str = "select properties::text from nodes where type = 'alias' and content is null and revision_to is null \
order by revision_from, (properties->>'seq')::bigint, id collate \"C\"";

impl Backend {
    pub(super) async fn aliases(&self) -> Result<Vec<(String, AliasEntry)>, StoreError> {
        let rows = self
            .work_client()
            .await?
            .client()
            .query(SELECT_ALIASES, &[])
            .await
            .map_err(store_error)?;
        rows.iter()
            .map(|row| {
                let mut props = object(&row.get::<_, String>(0))?;
                let ns = match props.remove("namespace") {
                    Some(Value::String(ns)) => ns,
                    _ => self.graph.clone(),
                };
                let entry = serde_json::from_value(Value::Object(props))
                    .map_err(|err| StoreError::message(err.to_string()))?;
                Ok((ns, entry))
            })
            .collect()
    }
}

impl PostgresStorage {
    pub async fn aliases(&self) -> Result<Vec<(String, AliasEntry)>, StoreError> {
        self.backend.aliases().await
    }
}

impl PostgresStateStore {
    pub async fn aliases(&self, ns: &str) -> Result<Vec<AliasEntry>, StoreError> {
        Ok(self
            .backend()
            .aliases()
            .await?
            .into_iter()
            .filter(|(held, _)| held == ns)
            .map(|(_, entry)| entry)
            .collect())
    }
}
