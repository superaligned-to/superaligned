use memory_core::graph::build::{GraphFacts, graph_facts};
use memory_core::types::{MemoryFile, MemoryLinkKind};
use tokio_postgres::Client;
use tokio_postgres::row::Row;

use super::{
    BEGIN, Backend, COMMIT, PostgresStorage, ROLLBACK, frontmatter_from_json, store_error,
};
use crate::port::StoreError;

const BACKFILL_BATCH: i64 = 500;

const SELECT_FACTS: &str = "select n.id, n.namespace, n.created_ms, n.indexable, n.valid_at, n.invalid_at, n.importance, n.confidence, n.entity, n.thread, n.superseded_by, e.kinds, e.targets, r.types as rtypes, r.targets as rtargets from graph_nodes n left join lateral (select array_agg(kind order by ord) as kinds, array_agg(target order by ord) as targets from graph_edges g where g.memory_id = n.id) e on true left join lateral (select array_agg(type order by ord) as types, array_agg(target order by ord) as targets from entity_relations x where x.memory_id = n.id) r on true where n.";

const UPSERT_NODE: &str = "insert into graph_nodes(id, namespace, created_ms, indexable, valid_at, invalid_at, importance, confidence, entity, thread, superseded_by) values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11) on conflict (id) do update set namespace = excluded.namespace, created_ms = excluded.created_ms, indexable = excluded.indexable, valid_at = excluded.valid_at, invalid_at = excluded.invalid_at, importance = excluded.importance, confidence = excluded.confidence, entity = excluded.entity, thread = excluded.thread, superseded_by = excluded.superseded_by";

const DELETE_EDGES: &str = "delete from graph_edges where memory_id = $1";

const INSERT_EDGES: &str = "insert into graph_edges(memory_id, ord, kind, target) select * from unnest($1::text[], $2::integer[], $3::text[], $4::text[]) on conflict do nothing";

const DELETE_RELATIONS: &str = "delete from entity_relations where memory_id = $1";

const INSERT_RELATIONS: &str = "insert into entity_relations(memory_id, ord, type, target) select * from unnest($1::text[], $2::integer[], $3::text[], $4::text[]) on conflict do nothing";

const INSERT_NODES: &str = "insert into graph_nodes(id, namespace, created_ms, indexable, valid_at, invalid_at, importance, confidence, entity, thread, superseded_by) select * from unnest($1::text[], $2::text[], $3::float8[], $4::boolean[], $5::text[], $6::text[], $7::float8[], $8::float8[], $9::text[], $10::text[], $11::text[]) on conflict do nothing";

const UNGRAPHED: &str = "select m.id, m.namespace, m.frontmatter::text, '' from memories m where not exists (select 1 from graph_nodes g where g.id = m.id) order by m.id limit $1 for update of m";

#[derive(Default)]
struct Edges<'a> {
    from: Vec<&'a str>,
    ord: Vec<i32>,
    kind: Vec<&'static str>,
    target: Vec<&'a str>,
}

impl<'a> Edges<'a> {
    fn push(&mut self, f: &'a GraphFacts) {
        for (i, (kind, target)) in f.links.iter().enumerate() {
            self.from.push(&f.id);
            self.ord.push(i32::try_from(i).unwrap_or(i32::MAX));
            self.kind.push(kind.as_str());
            self.target.push(target);
        }
    }

    async fn insert(&self, client: &Client) -> Result<(), StoreError> {
        if self.from.is_empty() {
            return Ok(());
        }
        client
            .execute(
                INSERT_EDGES,
                &[&self.from, &self.ord, &self.kind, &self.target],
            )
            .await
            .map_err(store_error)?;
        Ok(())
    }
}

#[derive(Default)]
struct Relations<'a> {
    from: Vec<&'a str>,
    ord: Vec<i32>,
    kind: Vec<&'a str>,
    target: Vec<&'a str>,
}

impl<'a> Relations<'a> {
    fn push(&mut self, f: &'a GraphFacts) {
        for (i, (kind, target)) in f.relations.iter().enumerate() {
            self.from.push(&f.id);
            self.ord.push(i32::try_from(i).unwrap_or(i32::MAX));
            self.kind.push(kind);
            self.target.push(target);
        }
    }

    async fn insert(&self, client: &Client) -> Result<(), StoreError> {
        if self.from.is_empty() {
            return Ok(());
        }
        client
            .execute(
                INSERT_RELATIONS,
                &[&self.from, &self.ord, &self.kind, &self.target],
            )
            .await
            .map_err(store_error)?;
        Ok(())
    }
}

impl Backend {
    /// Rewrites `file`'s graph rows inside the caller's transaction. A delete
    /// needs no call: the rows cascade with the record.
    pub(super) async fn graph_put(&self, file: &MemoryFile) -> Result<(), StoreError> {
        let Some(f) = graph_facts(file) else {
            return Ok(());
        };
        let client = self.active_client()?;
        client
            .execute(
                UPSERT_NODE,
                &[
                    &f.id,
                    &f.namespace,
                    &f.created_ms,
                    &f.indexable,
                    &f.valid_at,
                    &f.invalid_at,
                    &f.importance,
                    &f.confidence,
                    &f.entity,
                    &f.thread,
                    &f.superseded_by,
                ],
            )
            .await
            .map_err(store_error)?;
        client
            .execute(DELETE_EDGES, &[&f.id])
            .await
            .map_err(store_error)?;
        let mut edges = Edges::default();
        edges.push(&f);
        edges.insert(&client).await?;
        client
            .execute(DELETE_RELATIONS, &[&f.id])
            .await
            .map_err(store_error)?;
        let mut relations = Relations::default();
        relations.push(&f);
        relations.insert(&client).await
    }
}

fn facts_of(row: &Row) -> GraphFacts {
    let kinds: Option<Vec<String>> = row.get(11);
    let targets: Option<Vec<String>> = row.get(12);
    let rtypes: Option<Vec<String>> = row.get(13);
    let rtargets: Option<Vec<String>> = row.get(14);
    GraphFacts {
        id: row.get(0),
        namespace: row.get(1),
        created_ms: row.get(2),
        indexable: row.get(3),
        valid_at: row.get(4),
        invalid_at: row.get(5),
        importance: row.get(6),
        confidence: row.get(7),
        entity: row.get(8),
        thread: row.get(9),
        superseded_by: row.get(10),
        links: kinds
            .unwrap_or_default()
            .iter()
            .zip(targets.unwrap_or_default())
            .filter_map(|(k, t)| Some((MemoryLinkKind::parse(k)?, t)))
            .collect(),
        relations: rtypes
            .unwrap_or_default()
            .into_iter()
            .zip(rtargets.unwrap_or_default())
            .collect(),
    }
}

impl PostgresStorage {
    /// The stored facts whose `column` is one of `values`, edges folded in by
    /// the same statement so a concurrent write is seen whole or not at all.
    pub(super) async fn stored_graph(
        &self,
        column: &str,
        values: &[String],
    ) -> Result<Vec<GraphFacts>, StoreError> {
        if values.is_empty() {
            return Ok(Vec::new());
        }
        let sql = format!("{SELECT_FACTS}{column} = any($1)");
        let rows = self
            .backend
            .work_client()
            .await?
            .client()
            .query(&sql, &[&values])
            .await
            .map_err(store_error)?;
        Ok(rows.iter().map(facts_of).collect())
    }
}

async fn backfill_batch(client: &Client) -> Result<usize, StoreError> {
    let rows = client
        .query(UNGRAPHED, &[&BACKFILL_BATCH])
        .await
        .map_err(store_error)?;
    let mut facts = Vec::with_capacity(rows.len());
    for row in &rows {
        let file = MemoryFile {
            locator: String::new(),
            frontmatter: frontmatter_from_json(&row.get::<_, String>(2))?,
            content: String::new(),
        };
        facts.extend(graph_facts(&file));
    }
    let col = |f: fn(&GraphFacts) -> Option<&str>| facts.iter().map(f).collect::<Vec<_>>();
    client
        .execute(
            INSERT_NODES,
            &[
                &col(|f| Some(&f.id)),
                &col(|f| Some(&f.namespace)),
                &facts.iter().map(|f| f.created_ms).collect::<Vec<_>>(),
                &facts.iter().map(|f| f.indexable).collect::<Vec<_>>(),
                &col(|f| f.valid_at.as_deref()),
                &col(|f| f.invalid_at.as_deref()),
                &facts.iter().map(|f| f.importance).collect::<Vec<_>>(),
                &facts.iter().map(|f| f.confidence).collect::<Vec<_>>(),
                &col(|f| f.entity.as_deref()),
                &col(|f| f.thread.as_deref()),
                &col(|f| f.superseded_by.as_deref()),
            ],
        )
        .await
        .map_err(store_error)?;
    let mut edges = Edges::default();
    let mut relations = Relations::default();
    for f in &facts {
        edges.push(f);
        relations.push(f);
    }
    edges.insert(client).await?;
    relations.insert(client).await?;
    Ok(rows.len())
}

/// Writes graph rows for every record that has none, one committed batch at a
/// time, so an interrupted backfill resumes where it stopped. The batch locks
/// its records, so a concurrent write waits rather than racing it.
pub(super) async fn backfill(client: &Client) -> Result<(), StoreError> {
    loop {
        client.execute(BEGIN, &[]).await.map_err(store_error)?;
        let done = match backfill_batch(client).await {
            Ok(n) => n < BACKFILL_BATCH as usize,
            Err(err) => {
                let _ = client.execute(ROLLBACK, &[]).await;
                return Err(err);
            }
        };
        client.execute(COMMIT, &[]).await.map_err(store_error)?;
        if done {
            return Ok(());
        }
    }
}
