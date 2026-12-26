use crate::core::entity_alias::AliasEntry;
use serde_json::{Map, Value};

use super::record::object;
use super::{Backend, store_error};
use crate::store::port::StoreError;

pub const ALIAS: &str = "alias";

const SELECT_ALIASES: &str = "select properties::text, revision_from, (properties->>'seq')::bigint, id from nodes where type = 'alias' and content is null and revision_to is null \
order by revision_from, (properties->>'seq')::bigint, id collate \"C\"";

const SELECT_PRINCIPAL: &str = "select id, type, properties->>'name' from nodes where content is null and revision_to is null \
and type not in ('alias', 'turn') and properties->>'principal' = 'true' \
order by case when type = 'person' then 0 else 1 end, revision_from desc, id collate \"C\" limit 1";

#[derive(Clone)]
pub(super) struct AliasRow {
    pub(super) order: (i64, bool, i64, String),
    pub(super) ns: String,
    pub(super) entry: AliasEntry,
}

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
        self.settled().await?;
        let rows = self.raw_aliases().await?;
        Ok(rows.into_iter().map(|row| (row.ns, row.entry)).collect())
    }

    pub(super) async fn raw_aliases(&self) -> Result<Vec<AliasRow>, StoreError> {
        let rows = self
            .raw_client()
            .await?
            .client()
            .query(SELECT_ALIASES, &[])
            .await
            .map_err(store_error)?;
        rows.iter()
            .map(|row| {
                let props = object(&row.get::<_, String>(0))?;
                self.alias_row(props, row.get(1), row.get(2), row.get(3))
            })
            .collect()
    }

    pub(super) fn alias_row(
        &self,
        mut props: Map<String, Value>,
        revision: i64,
        seq: Option<i64>,
        id: String,
    ) -> Result<AliasRow, StoreError> {
        let ns = match props.remove("namespace") {
            Some(Value::String(ns)) => ns,
            _ => self.graph.clone(),
        };
        let entry = serde_json::from_value(Value::Object(props))
            .map_err(|err| StoreError::message(err.to_string()))?;
        Ok(AliasRow {
            order: (revision, seq.is_none(), seq.unwrap_or_default(), id),
            ns,
            entry,
        })
    }
}
