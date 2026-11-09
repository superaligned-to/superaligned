use std::time::Duration;

use rusqlite::{Connection, OptionalExtension as _, TransactionBehavior};

use crate::port::StoreError;

pub(crate) const VERSION: i64 = 3;

const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

const DDL: &str = "
create table if not exists schema_version (
  singleton integer primary key check (singleton = 1),
  version integer not null,
  identity text not null,
  revision integer not null default 0,
  projection_revision integer not null default 0,
  vector_revision integer not null default 0);
create table if not exists memories (
  id text primary key,
  namespace text not null,
  frontmatter text not null,
  content text not null);
create index if not exists memories_namespace_id on memories(namespace, id);
create table if not exists documents (key text primary key, body blob not null);
create table if not exists stream_entries (
  sequence integer primary key autoincrement,
  key text not null,
  body blob not null);
create index if not exists stream_entries_key_sequence on stream_entries(key, sequence);
create table if not exists vector_spaces (
  space_id text primary key,
  model text not null,
  dimensions integer not null,
  revision text);
create table if not exists vectors (
  namespace text not null,
  space_id text not null references vector_spaces(space_id),
  hash text not null,
  memory_id text not null,
  embedding blob not null,
  primary key (namespace, space_id, hash));
create index if not exists vectors_ns_space_id on vectors(namespace, space_id, memory_id);
";

#[must_use]
pub(crate) fn unsupported_version_message(version: i64) -> String {
    format!("Unsupported SQLite storage schema version: {version}")
}

/// Sets the connection pragmas and creates or checks the schema; answers the
/// installation identity.
pub(crate) fn prepare(conn: &mut Connection) -> Result<String, StoreError> {
    conn.busy_timeout(BUSY_TIMEOUT)?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute_batch(DDL)?;
    tx.execute_batch(super::graph::DDL)?;
    let existing: Option<(i64, String)> = tx
        .query_row(
            "select version, identity from schema_version where singleton = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let identity = match existing {
        Some((version, _)) if version > VERSION => {
            return Err(StoreError::message(unsupported_version_message(version)));
        }
        Some((version, identity)) => {
            if version < VERSION {
                super::graph::backfill(&tx)?;
                tx.execute(
                    "update schema_version set version = ?1 where singleton = 1",
                    [VERSION],
                )?;
            }
            identity
        }
        None => {
            let identity = uuid::Uuid::new_v4().to_string();
            tx.execute(
                "insert into schema_version(singleton, version, identity) values (1, ?1, ?2)",
                (VERSION, &identity),
            )?;
            identity
        }
    };
    tx.commit()?;
    Ok(identity)
}
