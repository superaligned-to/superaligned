use bfm_core::graph::types::Node;

use super::record::{NODE_COLUMNS, json, node_of};
use super::{Backend, PostgresStorage, store_error};
use crate::port::StoreError;
use crate::schema::METADATA_MISSING;

const SELECT_REVISION: &str = "select revision from schema_version where singleton";

const INSERT_NODE: &str = "with identity as (insert into node_ids(id) values ($1) on conflict do nothing) \
insert into nodes(id, revision_from, type, properties, content, valid_at, invalid_at, provenance) \
values ($1, -1, $2, $3::text::jsonb, $4, $5, $6, $7::text::jsonb)";

const REPLACE_NODE: &str = "with old as (select * from nodes where id = $1 and revision_to is null and revision_from >= 0), \
new as (update nodes set revision_from = -1, type = $2, properties = $3::text::jsonb, content = $4, valid_at = $5, invalid_at = $6, provenance = $7::text::jsonb \
where id = $1 and revision_to is null returning 1) \
insert into nodes(id, revision_from, revision_to, type, properties, content, valid_at, invalid_at, provenance) \
select id, revision_from, -1, type, properties, content, valid_at, invalid_at, provenance from old where exists (select 1 from new)";

const ERASE_NODE: &str = "delete from node_ids where id = $1";

const ERASE_HISTORY: &str = "with gone as (delete from edges where (src = $1 or dst = $1) and revision_to is not null) \
delete from nodes where id = $1 and revision_to is not null";

pub(super) fn versions_at(columns: &str, table: &str, rev: Option<i64>) -> String {
    let at = match rev {
        Some(_) => {
            "revision_from >= 0 and revision_from <= $1 and (revision_to is null or revision_to < 0 or revision_to > $1)"
        }
        None => "revision_to is null",
    };
    format!("select {columns} from {table} where {at} order by id collate \"C\"")
}

impl Backend {
    pub(super) async fn insert_node(&self, node: &Node) -> Result<(), StoreError> {
        self.write_node(INSERT_NODE, node).await
    }

    pub(super) async fn replace_node(&self, node: &Node) -> Result<(), StoreError> {
        self.write_node(REPLACE_NODE, node).await
    }

    async fn write_node(&self, statement: &str, node: &Node) -> Result<(), StoreError> {
        let properties = json(&node.properties)?;
        let provenance = json(&node.provenance)?;
        self.active_client()?
            .execute(
                statement,
                &[
                    &node.id,
                    &node.kind,
                    &properties,
                    &node.content,
                    &node.valid_at,
                    &node.invalid_at,
                    &provenance,
                ],
            )
            .await
            .map_err(store_error)?;
        self.mark_versions();
        Ok(())
    }

    pub(super) async fn erase_node(&self, id: &str) -> Result<(), StoreError> {
        self.active_client()?
            .execute(ERASE_NODE, &[&id])
            .await
            .map_err(store_error)?;
        Ok(())
    }

    pub(super) async fn erase_history(&self, id: &str) -> Result<(), StoreError> {
        self.active_client()?
            .execute(ERASE_HISTORY, &[&id])
            .await
            .map_err(store_error)?;
        Ok(())
    }
}

impl PostgresStorage {
    /// The graph's revision: the number of committed mutations, and the
    /// `revision_from` of the versions the last one wrote.
    pub async fn revision(&self) -> Result<i64, StoreError> {
        let row = self
            .backend
            .work_client()
            .await?
            .client()
            .query_opt(SELECT_REVISION, &[])
            .await
            .map_err(store_error)?;
        row.map(|row| row.get(0))
            .ok_or_else(|| StoreError::message(METADATA_MISSING))
    }

    /// The nodes as they were once revision `rev` had committed, or the open
    /// versions when `rev` is `None`. Records are among them.
    pub async fn nodes_at(&self, rev: Option<i64>) -> Result<Vec<Node>, StoreError> {
        let sql = versions_at(NODE_COLUMNS, "nodes", rev);
        let client = self.backend.work_client().await?;
        let rows = match rev {
            Some(rev) => client.client().query(&sql, &[&rev]).await,
            None => client.client().query(&sql, &[]).await,
        }
        .map_err(store_error)?;
        rows.iter().map(node_of).collect()
    }
}
