use crate::core::entity_alias::AliasEntry;
use serde_json::Value;

use super::record::object;
use super::{Backend, store_error};
use crate::store::port::StoreError;

pub const ALIAS: &str = "alias";

const SELECT_ALIASES: &str = "select properties::text from nodes where type = 'alias' and content is null and revision_to is null \
order by revision_from, (properties->>'seq')::bigint, id collate \"C\"";

const SELECT_PRINCIPAL: &str = "select id, type, properties->>'name' from nodes where content is null and revision_to is null \
and type not in ('alias', 'turn') and properties->>'principal' = 'true' \
order by case when type = 'person' then 0 else 1 end, revision_from desc, id collate \"C\" limit 1";

impl Backend {
    pub(super) async fn principal_entity(&self) -> Result<Option<String>, StoreError> {
        let rows = self
            .work_client()
            .await?
            .client()
            .query(SELECT_PRINCIPAL, &[])
            .await
            .map_err(store_error)?;
        let Some(row) = rows.first() else {
            return Ok(None);
        };
        let id: String = row.get(0);
        let kind: Option<String> = row.get(1);
        let name: Option<String> = row.get(2);
        if id.contains(':') {
            return Ok(Some(id));
        }
        let kind = kind.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let name = name.as_deref().map(str::trim).filter(|s| !s.is_empty());
        match (kind, name) {
            (Some(k), Some(n)) => return Ok(Some(format!("{k}:{n}"))),
            (None, Some(n)) => return Ok(Some(n.to_owned())),
            _ => {}
        }
        Ok(Some(id))
    }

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
