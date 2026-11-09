use std::collections::HashMap;

use memory_core::graph::build::{GraphFacts, graph_facts};
use memory_core::js_json::JsonValue;
use memory_core::types::{MemoryFile, MemoryLinkKind};
use rusqlite::{Connection, params};

use super::storage::frontmatter_from_json;
use crate::port::StoreError;

pub(super) const DDL: &str = "
create table if not exists graph_nodes (
  id text primary key references memories(id) on delete cascade,
  namespace text not null,
  created_ms real,
  indexable integer not null,
  valid_at text,
  invalid_at text,
  importance real not null,
  confidence real not null,
  entity text,
  thread text,
  superseded_by text);
create index if not exists graph_nodes_namespace on graph_nodes(namespace);
create table if not exists graph_edges (
  memory_id text not null references graph_nodes(id) on delete cascade,
  ord integer not null,
  kind text not null,
  target text not null,
  primary key (memory_id, ord));
create table if not exists entity_relations (
  memory_id text not null references graph_nodes(id) on delete cascade,
  ord integer not null,
  type text not null,
  target text not null,
  primary key (memory_id, ord));
";

const UPSERT_NODE: &str = "insert into graph_nodes(id, namespace, created_ms, indexable, valid_at, invalid_at, importance, confidence, entity, thread, superseded_by) values (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11) on conflict(id) do update set namespace = excluded.namespace, created_ms = excluded.created_ms, indexable = excluded.indexable, valid_at = excluded.valid_at, invalid_at = excluded.invalid_at, importance = excluded.importance, confidence = excluded.confidence, entity = excluded.entity, thread = excluded.thread, superseded_by = excluded.superseded_by";

fn write(conn: &Connection, f: &GraphFacts) -> Result<(), StoreError> {
    conn.prepare(UPSERT_NODE)?.execute(params![
        f.id,
        f.namespace,
        f.created_ms,
        f.indexable,
        f.valid_at,
        f.invalid_at,
        f.importance,
        f.confidence,
        f.entity,
        f.thread,
        f.superseded_by
    ])?;
    conn.prepare("delete from graph_edges where memory_id = ?1")?
        .execute([&f.id])?;
    let mut insert = conn
        .prepare("insert into graph_edges(memory_id, ord, kind, target) values (?1, ?2, ?3, ?4)")?;
    for (i, (kind, target)) in f.links.iter().enumerate() {
        insert.execute(params![
            f.id,
            i64::try_from(i).unwrap_or(i64::MAX),
            kind.as_str(),
            target
        ])?;
    }
    conn.prepare("delete from entity_relations where memory_id = ?1")?
        .execute([&f.id])?;
    let mut insert_relation = conn.prepare(
        "insert into entity_relations(memory_id, ord, type, target) values (?1, ?2, ?3, ?4)",
    )?;
    for (i, (kind, target)) in f.relations.iter().enumerate() {
        insert_relation.execute(params![
            f.id,
            i64::try_from(i).unwrap_or(i64::MAX),
            kind,
            target
        ])?;
    }
    Ok(())
}

/// Rewrites `file`'s graph rows inside the caller's transaction. A delete
/// needs no call: the rows cascade with the record.
pub(super) fn put(conn: &Connection, file: &MemoryFile) -> Result<(), StoreError> {
    graph_facts(file).map_or(Ok(()), |f| write(conn, &f))
}

/// Writes graph rows for every record that has none.
pub(super) fn backfill(conn: &Connection) -> Result<(), StoreError> {
    let pending: Vec<String> = conn
        .prepare(
            "select m.frontmatter from memories m where not exists (select 1 from graph_nodes g where g.id = m.id)",
        )?
        .query_map([], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    for raw in pending {
        let file = MemoryFile {
            locator: String::new(),
            frontmatter: frontmatter_from_json(&raw)?,
            content: String::new(),
        };
        put(conn, &file)?;
    }
    Ok(())
}

/// The stored facts whose `column` is one of `values`, read in one
/// transaction so a concurrent write is seen whole or not at all.
pub(super) fn read(
    conn: &mut Connection,
    column: &str,
    values: &[String],
) -> Result<Vec<GraphFacts>, StoreError> {
    let tx = conn.transaction()?;
    let arg = JsonValue::Array(values.iter().map(|v| JsonValue::from(v.as_str())).collect())
        .to_json_string();
    let mut links: HashMap<String, Vec<(MemoryLinkKind, String)>> = HashMap::new();
    let edges: Vec<(String, String, String)> = tx
        .prepare(&format!(
            "select e.memory_id, e.kind, e.target from graph_edges e join graph_nodes n on n.id = e.memory_id where n.{column} in (select value from json_each(?1)) order by e.memory_id, e.ord"
        ))?
        .query_map([&arg], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<_, _>>()?;
    for (id, kind, target) in edges {
        if let Some(kind) = MemoryLinkKind::parse(&kind) {
            links.entry(id).or_default().push((kind, target));
        }
    }
    let mut relations: HashMap<String, Vec<(String, String)>> = HashMap::new();
    let rows: Vec<(String, String, String)> = tx
        .prepare(&format!(
            "select r.memory_id, r.type, r.target from entity_relations r join graph_nodes n on n.id = r.memory_id where n.{column} in (select value from json_each(?1)) order by r.memory_id, r.ord"
        ))?
        .query_map([&arg], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<_, _>>()?;
    for (id, kind, target) in rows {
        relations.entry(id).or_default().push((kind, target));
    }
    let facts = tx
        .prepare(&format!(
            "select id, namespace, created_ms, indexable, valid_at, invalid_at, importance, confidence, entity, thread, superseded_by from graph_nodes where {column} in (select value from json_each(?1))"
        ))?
        .query_map([&arg], |r| {
            Ok(GraphFacts {
                id: r.get(0)?,
                namespace: r.get(1)?,
                created_ms: r.get(2)?,
                indexable: r.get(3)?,
                valid_at: r.get(4)?,
                invalid_at: r.get(5)?,
                importance: r.get(6)?,
                confidence: r.get(7)?,
                entity: r.get(8)?,
                thread: r.get(9)?,
                superseded_by: r.get(10)?,
                links: Vec::new(),
                relations: Vec::new(),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .map(|mut f| {
            f.links = links.remove(&f.id).unwrap_or_default();
            f.relations = relations.remove(&f.id).unwrap_or_default();
            f
        })
        .collect();
    tx.commit()?;
    Ok(facts)
}
