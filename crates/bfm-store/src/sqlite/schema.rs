use bfm_core::js_json::JsonValue;
use bfm_core::log;
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension as _, TransactionBehavior};

use crate::port::StoreError;

pub(crate) const VERSION: i64 = 4;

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
    tx.execute_batch(super::queue::DDL)?;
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
    rename_keys(&tx)?;
    super::chunk::chunk_documents(&tx)?;
    tx.commit()?;
    Ok(identity)
}

/// Renames the state keys the journals were stored under, once.
fn rename_keys(tx: &rusqlite::Transaction<'_>) -> Result<(), StoreError> {
    use crate::renames::{MARKER, conflict, earlier_suffixes, pairs_of};
    let done: Option<i64> = tx
        .query_row("select 1 from documents where key = ?1", [MARKER], |r| {
            r.get(0)
        })
        .optional()?;
    if done.is_some() {
        return Ok(());
    }
    let mut keys = Vec::new();
    for old in earlier_suffixes() {
        let like = format!("%{old}");
        for table in ["documents", "stream_entries"] {
            let mut st = tx.prepare(&format!(
                "select distinct key from {table} where key like ?1"
            ))?;
            for k in st.query_map([&like], |r| r.get::<_, String>(0))? {
                keys.push(k?);
            }
        }
    }
    for (old, new) in pairs_of(&keys) {
        let taken: Option<i64> = tx
            .query_row(
                "select 1 from documents where key = ?1 union all select 1 from stream_entries where key = ?1 limit 1",
                [&new],
                |r| r.get(0),
            )
            .optional()?;
        if taken.is_some() {
            log::warn(
                "store",
                "schema conflict",
                &[(
                    "detail",
                    JsonValue::String(conflict(&old, &new).to_string()),
                )],
            );
            continue;
        }
        tx.execute("update documents set key = ?2 where key = ?1", [&old, &new])?;
        tx.execute(
            "update stream_entries set key = ?2 where key = ?1",
            [&old, &new],
        )?;
    }
    tx.execute(
        "insert into documents(key, body) values (?1, cast('1' as blob))",
        [MARKER],
    )?;
    Ok(())
}
