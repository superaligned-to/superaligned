use crate::core::graph::build::{GraphFacts, graph_facts};
use crate::core::types::MemoryFile;
use tokio_postgres::Client;
use tokio_postgres::row::Row;
use tokio_postgres::types::ToSql;

use super::{Backend, PostgresStorage, store_error};
use crate::store::port::StoreError;

const SELECT_FACTS: &str = "select n.id, m.properties->>'namespace', n.created_ms, n.indexable, n.valid_at, n.invalid_at, n.importance, n.confidence, n.entity, n.thread, n.superseded_by, e.kinds, e.targets, r.types as rtypes, r.targets as rtargets from graph_nodes n join nodes m on m.id = n.id and m.revision_to is null left join lateral (select array_agg(kind order by ord) as kinds, array_agg(target order by ord) as targets from graph_edges g where g.memory_id = n.id) e on true left join lateral (select array_agg(type order by ord) as types, array_agg(target order by ord) as targets from entity_relations x where x.memory_id = n.id) r on true where ";

const UPSERT_NODE: &str = "insert into graph_nodes(id, created_ms, indexable, valid_at, invalid_at, importance, confidence, entity, thread, superseded_by) values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) on conflict (id) do update set created_ms = excluded.created_ms, indexable = excluded.indexable, valid_at = excluded.valid_at, invalid_at = excluded.invalid_at, importance = excluded.importance, confidence = excluded.confidence, entity = excluded.entity, thread = excluded.thread, superseded_by = excluded.superseded_by";

const DELETE_EDGES: &str = "delete from graph_edges where memory_id = $1";

const INSERT_EDGES: &str = "insert into graph_edges(memory_id, ord, kind, target) select * from unnest($1::text[], $2::integer[], $3::text[], $4::text[]) on conflict do nothing";

const DELETE_RELATIONS: &str = "delete from entity_relations where memory_id = $1";

const INSERT_RELATIONS: &str = "insert into entity_relations(memory_id, ord, type, target) select * from unnest($1::text[], $2::integer[], $3::text[], $4::text[]) on conflict do nothing";

#[derive(Default)]
struct Edges<'a> {
    from: Vec<&'a str>,
    ord: Vec<i32>,
    kind: Vec<&'a str>,
    target: Vec<&'a str>,
}

impl<'a> Edges<'a> {
    fn push(&mut self, f: &'a GraphFacts) {
        for (i, (kind, target)) in f.links.iter().enumerate() {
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
            .into_iter()
            .zip(targets.unwrap_or_default())
            .collect(),
        relations: rtypes
            .unwrap_or_default()
            .into_iter()
            .zip(rtargets.unwrap_or_default())
            .collect(),
    }
}

impl Backend {
    /// The stored facts `filter` selects, edges folded in by the same
    /// statement so a concurrent write is seen whole or not at all.
    pub(super) async fn facts_where(
        &self,
        filter: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Vec<GraphFacts>, StoreError> {
        let rows = self
            .work_client()
            .await?
            .client()
            .query(&format!("{SELECT_FACTS}{filter}"), params)
            .await
            .map_err(store_error)?;
        Ok(rows.iter().map(facts_of).collect())
    }
}

impl PostgresStorage {
    /// The stored facts whose `field` is one of `values`.
    pub(super) async fn stored_graph(
        &self,
        field: &str,
        values: &[String],
    ) -> Result<Vec<GraphFacts>, StoreError> {
        if values.is_empty() {
            return Ok(Vec::new());
        }
        self.backend
            .facts_where(&format!("{field} = any($1)"), &[&values])
            .await
    }
}
