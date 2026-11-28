use crate::core::entity_alias::{AliasEntry, parse_alias_entries};
use crate::core::graph::types::Node;
use crate::core::namespaces::{NAMESPACE, encode_namespace};
use serde_json::{Map, Value};

use super::derive::Scope;
use super::record::object;
use super::{Backend, PostgresStateStore, PostgresStorage, store_error};
use crate::store::port::StoreError;

/// The type of an alias node: one decision that two entity names are the
/// same thing, or are not.
pub const ALIAS: &str = "alias";

/// What the alias log of a namespace is renamed to once its decisions are
/// nodes.
pub const IMPORTED: &str = "aliases.jsonl.imported";

const FIELD: &str = r#"{"field":"aliases"}"#;

const SELECT_ALIASES: &str = "select properties::text from nodes where type = 'alias' and content is null and revision_to is null \
and provenance = $1::text::jsonb order by (properties->>'seq')::bigint";

const LAST_SEQ: &str = "select coalesce(max((properties->>'seq')::bigint), 0) from nodes where type = 'alias' and content is null \
and revision_to is null and provenance = $1::text::jsonb";

const RENAME: &str = "with gone_d as (delete from documents where key = $2), gone_s as (delete from stream_entries where key = $2), moved as (update documents set key = $2 where key = $1) update stream_entries set key = $2 where key = $1";

fn entry_of(mut props: Map<String, Value>) -> Result<(String, AliasEntry), StoreError> {
    let ns = match props.remove("namespace") {
        Some(Value::String(ns)) => ns,
        _ => return Err(StoreError::message("an alias node names no namespace")),
    };
    let entry = serde_json::from_value(Value::Object(props))
        .map_err(|err| StoreError::message(err.to_string()))?;
    Ok((ns, entry))
}

fn storable(entry: &AliasEntry) -> bool {
    let reason = entry.reason.as_deref().unwrap_or_default();
    ![&entry.from, &entry.to, &entry.at, reason]
        .iter()
        .any(|text| text.contains('\0'))
}

impl Backend {
    /// Every alias decision of the graph with its namespace, in the order
    /// they were made.
    pub(super) async fn aliases(&self) -> Result<Vec<(String, AliasEntry)>, StoreError> {
        let rows = self
            .work_client()
            .await?
            .client()
            .query(SELECT_ALIASES, &[&FIELD])
            .await
            .map_err(store_error)?;
        rows.iter()
            .map(|row| entry_of(object(&row.get::<_, String>(0))?))
            .collect()
    }

    async fn aliases_in(&self, ns: &str) -> Result<Vec<AliasEntry>, StoreError> {
        let all = self.aliases().await?;
        Ok(all
            .into_iter()
            .filter(|(held, _)| held == ns)
            .map(|(_, entry)| entry)
            .collect())
    }

    async fn put_aliases(&self, ns: &str, entries: &[AliasEntry]) -> Result<(), StoreError> {
        self.lock("aliases").await?;
        let last: i64 = self
            .active_client()?
            .query_one(LAST_SEQ, &[&FIELD])
            .await
            .map_err(store_error)?
            .get(0);
        for (seq, entry) in (last + 1..).zip(entries) {
            let Value::Object(mut properties) =
                serde_json::to_value(entry).map_err(|err| StoreError::message(err.to_string()))?
            else {
                return Err(StoreError::message("an alias decision is not an object"));
            };
            properties.insert("namespace".to_owned(), Value::from(ns));
            properties.insert("seq".to_owned(), Value::from(seq));
            self.insert_node(&Node {
                id: uuid::Uuid::new_v4().to_string(),
                kind: ALIAS.to_owned(),
                properties,
                provenance: object(FIELD)?,
                ..Node::default()
            })
            .await?;
        }
        self.mark_dirty(true);
        self.derive(Scope::All).await
    }

    async fn add_aliases(&self, ns: &str, entries: &[AliasEntry]) -> Result<(), StoreError> {
        if entries.is_empty() {
            return Ok(());
        }
        self.transaction_result(|| self.put_aliases(ns, entries))
            .await
    }

    /// Turns the alias log an earlier version kept as a state resource into
    /// alias nodes, and renames the resource aside. One transaction: a log is
    /// imported whole or stays where it was.
    pub(super) async fn import_aliases(&self) -> Result<(), StoreError> {
        let dir = encode_namespace(NAMESPACE);
        let key = format!("{dir}/aliases.jsonl");
        let aside = format!("{dir}/{IMPORTED}");
        self.transaction_result(|| async {
            self.lock(&format!("state:{key}")).await?;
            let Some(body) = self.read_bodies(&key).await? else {
                return Ok(());
            };
            let entries: Vec<AliasEntry> = parse_alias_entries(&String::from_utf8_lossy(&body))
                .into_iter()
                .filter(storable)
                .collect();
            if !entries.is_empty() {
                self.put_aliases(NAMESPACE, &entries).await?;
            }
            self.active_client()?
                .execute(RENAME, &[&key, &aside])
                .await
                .map_err(store_error)?;
            self.mark_dirty(true);
            crate::core::log::info(
                "store",
                "imported the alias log into the graph",
                &[
                    ("decisions", Value::from(entries.len())),
                    ("kept", Value::String(aside.clone())),
                ],
            );
            Ok(())
        })
        .await
    }
}

impl PostgresStorage {
    /// Every alias decision of the graph with its namespace, in the order
    /// they were made.
    pub async fn aliases(&self) -> Result<Vec<(String, AliasEntry)>, StoreError> {
        self.backend.aliases().await
    }
}

impl PostgresStateStore {
    /// The alias decisions of `ns`, in the order they were made.
    pub async fn aliases(&self, ns: &str) -> Result<Vec<AliasEntry>, StoreError> {
        self.backend().aliases_in(ns).await
    }

    /// Adds alias decisions to `ns` as nodes of one revision.
    pub async fn add_aliases(&self, ns: &str, entries: &[AliasEntry]) -> Result<(), StoreError> {
        self.backend().add_aliases(ns, entries).await
    }
}
