use std::collections::BTreeMap;

use bfm_core::graph::types::Edge;
use bfm_core::types::MemoryFile;
use serde_json::Value;
use tokio_postgres::row::Row;

use super::nodes::versions_at;
use super::record::object;
use super::{Backend, PostgresStorage, store_error};
use crate::port::StoreError;

const EDGE_COLUMNS: &str =
    "id, type, src, dst, properties::text, valid_at, invalid_at, provenance::text";

const LINKS: &str = r#"{"field":"links"}"#;

const LIVE_TARGETS: &str = "live as (select id from nodes where id = any($3::text[]) and revision_to is null for key share)";

const INSERT_LINKS: &str = "insert into edges(id, revision_from, type, src, dst, properties, provenance) \
select gen_random_uuid()::text, -1, w.kind, $1::text, w.dst, w.props::jsonb, $5::text::jsonb \
from unnest($2::text[], $3::text[], $4::text[]) as w(kind, dst, props) where w.dst in (select id from live)";

const CLOSE_LINKS: &str = "gone as (delete from edges where src = $1 and provenance = $5::text::jsonb and revision_to is null and revision_from < 0), \
closed as (update edges set revision_to = -1 where src = $1 and provenance = $5::text::jsonb and revision_to is null and revision_from >= 0)";

const INSERT_INCOMING: &str = "sources as (select n.id, n.properties from graph_edges g join nodes n on n.id = g.memory_id and n.revision_to is null \
where g.target = $1 and g.memory_id <> $1 for key share of n), \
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

fn edge_of(row: &Row) -> Result<Edge, StoreError> {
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
}
