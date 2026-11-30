use std::collections::BTreeMap;

use crate::core::graph::types::Edge;
use crate::core::types::MemoryFile;
use serde_json::{Map, Value};
use tokio_postgres::row::Row;

use super::nodes::versions_at;
use super::record::{json, object};
use super::{Backend, PostgresStorage, store_error};
use crate::store::port::StoreError;

pub(super) const EDGE_COLUMNS: &str =
    "id, type, src, dst, properties::text, valid_at, invalid_at, provenance::text";

const LOCK_ENDPOINTS: &str = "select id from nodes where id = any($1) and revision_to is null order by id collate \"C\" for share";

const INSERT_EDGE: &str = "insert into edges(id, revision_from, type, src, dst, properties, valid_at, invalid_at, provenance) \
values ($1, -1, $2, $3, $4, $5::text::jsonb, $6, $7, $8::text::jsonb)";

const REPLACE_EDGE: &str = "with old as (select * from edges where id = $1 and revision_to is null and revision_from >= 0), \
new as (update edges set revision_from = -1, type = $2, src = $3, dst = $4, properties = $5::text::jsonb, valid_at = $6, invalid_at = $7, provenance = $8::text::jsonb \
where id = $1 and revision_to is null returning 1) \
insert into edges(id, revision_from, revision_to, type, src, dst, properties, valid_at, invalid_at, provenance) \
select id, revision_from, -1, type, src, dst, properties, valid_at, invalid_at, provenance from old where exists (select 1 from new)";

const LOCK_EDGE: &str =
    "select revision_from from edges where id = $1 and revision_to is null for update";

const CLOSE_EDGE: &str = "update edges set revision_to = -1 where id = $1 and revision_to is null";

const DROP_UNSEEN_EDGE: &str = "delete from edges where id = $1 and revision_from < 0";

const INSERT_EDGES: &str = "with live as (select i.id from node_ids i join nodes n on n.id = i.id and n.revision_to is null \
where i.id = any($8::text[]) for key share of i) \
insert into edges(id, revision_from, type, src, dst, properties, valid_at, invalid_at, provenance) \
select w.id, -1, w.kind, w.src, w.dst, w.props::jsonb, w.valid_at, w.invalid_at, w.provenance::jsonb \
from unnest($1::text[], $2::text[], $3::text[], $4::text[], $5::text[], $6::text[], $7::text[], $9::text[]) \
as w(id, kind, src, dst, props, valid_at, invalid_at, provenance) \
where w.src in (select id from live) and w.dst in (select id from live)";

const CLOSE_EDGES: &str = "with gone as (delete from edges where id = any($1) and revision_to is null and revision_from < 0) \
update edges set revision_to = -1 where id = any($1) and revision_to is null and revision_from >= 0";

const LINKS: &str = r#"{"field":"links"}"#;

const LIVE_TARGETS: &str = "live as (select i.id from node_ids i join nodes n on n.id = i.id and n.revision_to is null \
where i.id = any($3::text[]) for key share of i)";

const INSERT_LINKS: &str = "insert into edges(id, revision_from, type, src, dst, properties, provenance) \
select gen_random_uuid()::text, -1, w.kind, $1::text, w.dst, w.props::jsonb, $5::text::jsonb \
from unnest($2::text[], $3::text[], $4::text[]) as w(kind, dst, props) where w.dst in (select id from live)";

const CLOSE_LINKS: &str = "gone as (delete from edges where src = $1 and provenance = $5::text::jsonb and revision_to is null and revision_from < 0), \
closed as (update edges set revision_to = -1 where src = $1 and provenance = $5::text::jsonb and revision_to is null and revision_from >= 0)";

const INSERT_INCOMING: &str = "sources as (select n.id, n.properties from graph_edges g join nodes n on n.id = g.memory_id and n.revision_to is null \
join node_ids i on i.id = n.id where g.target = $1 and g.memory_id <> $1 for key share of i), \
incoming as (insert into edges(id, revision_from, type, src, dst, properties, provenance) \
select gen_random_uuid()::text, -1, l.kind, l.src, $1::text, l.props, $5::text::jsonb from (\
select distinct s.id as src, item->>'kind' as kind, item - 'kind' - 'targetId' as props from sources s \
cross join lateral jsonb_array_elements(case when jsonb_typeof(s.properties->'links') = 'array' then s.properties->'links' else '[]'::jsonb end) item \
where jsonb_typeof(item->'kind') = 'string' and jsonb_typeof(item->'targetId') = 'string' and item->>'targetId' = $1) l)";

fn links(file: &MemoryFile) -> Vec<(String, String, String)> {
    let id = file.frontmatter.id().unwrap_or_default();
    let mut out: Vec<(String, String, String)> = file
        .frontmatter
        .get("links")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let kind = item.get("kind")?.as_str()?;
            let dst = item.get("targetId")?.as_str()?;
            let props: BTreeMap<&String, &Value> = item
                .as_object()?
                .iter()
                .filter(|(key, _)| *key != "kind" && *key != "targetId")
                .collect();
            let props = serde_json::to_string(&props).ok()?;
            (dst != id).then(|| (kind.to_owned(), dst.to_owned(), props))
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

pub(super) fn edge_of(row: &Row) -> Result<Edge, StoreError> {
    Ok(Edge {
        id: row.get(0),
        kind: row.get(1),
        from: row.get(2),
        to: row.get(3),
        properties: object(&row.get::<_, String>(4))?,
        valid_at: row.get(5),
        invalid_at: row.get(6),
        provenance: object(&row.get::<_, String>(7))?,
    })
}

impl Backend {
    pub(super) async fn sync_links(
        &self,
        before: Option<&MemoryFile>,
        after: &MemoryFile,
    ) -> Result<(), StoreError> {
        let want = links(after);
        let statement = match before {
            Some(before) if links(before) == want => return Ok(()),
            Some(_) => format!("with {LIVE_TARGETS}, {CLOSE_LINKS} {INSERT_LINKS}"),
            None => format!("with {LIVE_TARGETS}, {INSERT_INCOMING} {INSERT_LINKS}"),
        };
        let id = after.frontmatter.id().unwrap_or_default();
        let kinds: Vec<&str> = want.iter().map(|(kind, _, _)| kind.as_str()).collect();
        let dsts: Vec<&str> = want.iter().map(|(_, dst, _)| dst.as_str()).collect();
        let props: Vec<&str> = want.iter().map(|(_, _, props)| props.as_str()).collect();
        self.active_client()?
            .execute(&statement, &[&id, &kinds, &dsts, &props, &LINKS])
            .await
            .map_err(store_error)?;
        self.mark_versions();
        Ok(())
    }

    /// Adds `edges` under the ids they carry, in one statement. An edge whose
    /// endpoint is not an open node is left out. The endpoints are held by
    /// their identity rows, which no write of a record locks, so this never
    /// waits on a writer.
    pub(super) async fn add_edges(&self, edges: &[Edge]) -> Result<(), StoreError> {
        if edges.is_empty() {
            return Ok(());
        }
        let col = |f: fn(&Edge) -> Option<&str>| edges.iter().map(f).collect::<Vec<_>>();
        let text = |f: fn(&Edge) -> &Map<String, Value>| {
            edges
                .iter()
                .map(|edge| json(f(edge)))
                .collect::<Result<Vec<String>, StoreError>>()
        };
        let mut ends = col(|edge| Some(&edge.from));
        ends.extend(col(|edge| Some(&edge.to)));
        ends.sort_unstable();
        ends.dedup();
        self.active_client()?
            .execute(
                INSERT_EDGES,
                &[
                    &col(|edge| Some(&edge.id)),
                    &col(|edge| Some(&edge.kind)),
                    &col(|edge| Some(&edge.from)),
                    &col(|edge| Some(&edge.to)),
                    &text(|edge| &edge.properties)?,
                    &col(|edge| edge.valid_at.as_deref()),
                    &col(|edge| edge.invalid_at.as_deref()),
                    &ends,
                    &text(|edge| &edge.provenance)?,
                ],
            )
            .await
            .map_err(store_error)?;
        self.mark_versions();
        self.mark_dirty(false);
        Ok(())
    }

    pub(super) async fn replace_edge(&self, edge: &Edge) -> Result<(), StoreError> {
        self.write_edge(REPLACE_EDGE, edge).await
    }

    pub(super) async fn close_edges(&self, ids: &[String]) -> Result<(), StoreError> {
        if ids.is_empty() {
            return Ok(());
        }
        self.active_client()?
            .execute(CLOSE_EDGES, &[&ids])
            .await
            .map_err(store_error)?;
        self.mark_versions();
        self.mark_dirty(false);
        Ok(())
    }

    async fn lock_endpoints(&self, edge: &Edge) -> Result<(), StoreError> {
        let mut ends = vec![edge.from.as_str(), edge.to.as_str()];
        ends.dedup();
        let live = self
            .active_client()?
            .query(LOCK_ENDPOINTS, &[&ends])
            .await
            .map_err(store_error)?;
        match ends
            .iter()
            .find(|id| !live.iter().any(|row| row.get::<_, &str>(0) == **id))
        {
            Some(missing) => Err(StoreError::message(format!(
                "edge endpoint {missing} is not a node of this graph"
            ))),
            None => Ok(()),
        }
    }

    async fn write_edge(&self, statement: &str, edge: &Edge) -> Result<(), StoreError> {
        let properties = json(&edge.properties)?;
        let provenance = json(&edge.provenance)?;
        self.active_client()?
            .execute(
                statement,
                &[
                    &edge.id,
                    &edge.kind,
                    &edge.from,
                    &edge.to,
                    &properties,
                    &edge.valid_at,
                    &edge.invalid_at,
                    &provenance,
                ],
            )
            .await
            .map_err(store_error)?;
        self.mark_versions();
        self.mark_dirty(false);
        Ok(())
    }
}

impl PostgresStorage {
    /// The edges as they were once revision `rev` had committed, or the open
    /// versions when `rev` is `None`.
    pub async fn edges_at(&self, rev: Option<i64>) -> Result<Vec<Edge>, StoreError> {
        let sql = versions_at(EDGE_COLUMNS, "edges", rev);
        let client = self.backend.work_client().await?;
        let rows = match rev {
            Some(rev) => client.client().query(&sql, &[&rev]).await,
            None => client.client().query(&sql, &[]).await,
        }
        .map_err(store_error)?;
        rows.iter().map(edge_of).collect()
    }

    pub async fn edges_touching(&self, ids: &[String]) -> Result<Vec<Edge>, StoreError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let sql = format!(
            "select {EDGE_COLUMNS} from edges where (src = any($1) or dst = any($1)) and revision_to is null order by id collate \"C\""
        );
        let client = self.backend.work_client().await?;
        let rows = client
            .client()
            .query(&sql, &[&ids])
            .await
            .map_err(store_error)?;
        rows.iter().map(edge_of).collect()
    }

    /// Adds `edge` under an id minted here and answers it with that id.
    ///
    /// # Errors
    ///
    /// Refuses an edge whose endpoint is not an open node of this graph.
    pub async fn add_edge(&self, mut edge: Edge) -> Result<Edge, StoreError> {
        edge.id = uuid::Uuid::new_v4().to_string();
        let backend = &self.backend;
        backend
            .transaction_result(|| async {
                backend.lock_endpoints(&edge).await?;
                backend.write_edge(INSERT_EDGE, &edge).await
            })
            .await?;
        Ok(edge)
    }

    /// Replaces the open version of `edge.id` with `edge`, keeping the one it
    /// replaces as history. Answers `false` when no such edge is open.
    ///
    /// # Errors
    ///
    /// Refuses an edge whose endpoint is not an open node of this graph.
    pub async fn set_edge(&self, edge: &Edge) -> Result<bool, StoreError> {
        let backend = &self.backend;
        backend
            .transaction_result(|| async {
                backend.lock_endpoints(edge).await?;
                let open = backend
                    .active_client()?
                    .query_opt(LOCK_EDGE, &[&edge.id])
                    .await
                    .map_err(store_error)?;
                if open.is_none() {
                    return Ok(false);
                }
                backend.write_edge(REPLACE_EDGE, edge).await?;
                Ok(true)
            })
            .await
    }

    /// Closes edge `id`: later reads no longer see it and reads at an earlier
    /// revision still do. Answers `false` when no such edge is open.
    pub async fn close_edge(&self, id: &str) -> Result<bool, StoreError> {
        let backend = &self.backend;
        backend
            .transaction_result(|| async {
                let client = backend.active_client()?;
                let Some(open) = client
                    .query_opt(LOCK_EDGE, &[&id])
                    .await
                    .map_err(store_error)?
                else {
                    return Ok(false);
                };
                let statement = if open.get::<_, i64>(0) < 0 {
                    DROP_UNSEEN_EDGE
                } else {
                    CLOSE_EDGE
                };
                client
                    .execute(statement, &[&id])
                    .await
                    .map_err(store_error)?;
                backend.mark_versions();
                backend.mark_dirty(false);
                Ok(true)
            })
            .await
    }
}
