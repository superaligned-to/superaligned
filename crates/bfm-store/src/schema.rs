//! The PostgreSQL schema contract: schema v3, the migration ladder, and the
//! persistent migration-lock identifiers.
//!
//! Every migration takes the advisory lock `memory:migrate:<schema>`. The
//! default schema is `bfm`; a store created before the rename keeps the schema
//! `memory` until `bfm upgrade` renames it, and opens under that name.
//!
//! The ladder recognizes versions 1–3 and is idempotent: version 1 creates the
//! tables, version 2 moves log bodies to `bytea` (log text can carry
//! NUL separators, which PostgreSQL `text` cannot), version 3 adds the
//! `projection_revision` counter and the per-memory `version` uuid. A newer
//! version is refused with the Node message shape; the DDL text is the Node
//! text, because a schema upgraded by either engine must end up identical
//! (a v1/v2/v3 schema structure diff is part of the contract lane).

use bfm_core::js_json::JsonValue;
use bfm_core::log;
use tokio_postgres::Client;

use crate::port::StoreError;

/// The default PostgreSQL schema name.
pub const DEFAULT_SCHEMA: &str = "bfm";

/// The default schema name before the rename.
pub const OLD_SCHEMA: &str = "memory";

pub const FIND_DEFAULT_SCHEMA: &str = "select exists(select 1 from pg_namespace where nspname = $1), to_regclass(quote_ident($2) || '.schema_version') is not null";

/// The schema a store opens under when none is named: `bfm`, unless only a
/// store created under the earlier name exists. Both existing is refused, so
/// an empty `bfm` never hides the data in `memory`.
pub async fn resolve_default(client: &Client) -> Result<String, StoreError> {
    let row = client
        .query_one(FIND_DEFAULT_SCHEMA, &[&DEFAULT_SCHEMA, &OLD_SCHEMA])
        .await
        .map_err(|error| StoreError::message(error.to_string()))?;
    let new_exists: bool = row.get(0);
    let old_store: bool = row.get(1);
    if new_exists && old_store {
        return Err(StoreError::message(format!(
            "schema {DEFAULT_SCHEMA} and schema {OLD_SCHEMA} both exist; run `bfm upgrade` or drop the one that is not in use, refusing to pick one"
        )));
    }
    Ok(if !new_exists && old_store {
        OLD_SCHEMA
    } else {
        DEFAULT_SCHEMA
    }
    .to_owned())
}

/// The versions this engine recognizes, and the one a fresh database gets.
pub const OLDEST_RECOGNIZED_VERSION: i32 = 1;
pub const CURRENT_VERSION: i32 = 6;

/// `PostgreSQL storage metadata is missing` — `revision()` with no row.
pub const METADATA_MISSING: &str = "PostgreSQL storage metadata is missing";

/// `/^[a-z][a-z0-9_]{0,62}$/`.
#[must_use]
pub fn schema_name_is_valid(schema: &str) -> bool {
    let mut chars = schema.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_lowercase()
        && schema.len() <= 63
        && chars.all(|character| {
            character.is_ascii_lowercase() || character.is_ascii_digit() || character == '_'
        })
}

/// Validates the schema name, or refuses with the Node message.
pub fn validate_schema_name(schema: &str) -> Result<(), StoreError> {
    if schema_name_is_valid(schema) {
        Ok(())
    } else {
        Err(StoreError::message("Invalid PostgreSQL schema name"))
    }
}

/// `memory:migrate:<schema>` — the advisory-lock key every migration takes.
#[must_use]
pub fn migrate_lock_key(schema: &str) -> String {
    format!("memory:migrate:{schema}")
}

/// `Unsupported PostgreSQL storage schema version: <version>`.
#[must_use]
pub fn unsupported_version_message(version: i32) -> String {
    format!("Unsupported PostgreSQL storage schema version: {version}")
}

/// Whether a stored `schema_version` row can be upgraded by this engine.
#[must_use]
pub fn version_is_recognized(version: i32) -> bool {
    (OLDEST_RECOGNIZED_VERSION..=CURRENT_VERSION).contains(&version)
}

/// A schema identifier, quoted. The name is validated before it gets here, so
/// the quoted form is the plain lowercase name.
#[must_use]
pub fn quote_schema(schema: &str) -> String {
    format!("\"{schema}\"")
}

pub const CREATE_SCHEMA_VERSION_TABLE: &str = "create table if not exists schema_version (singleton boolean primary key default true check (singleton), version integer not null, identity uuid not null, revision bigint not null default 0)";

pub const SELECT_SCHEMA_VERSION: &str = "select version, identity::text from schema_version";

pub const INSERT_SCHEMA_VERSION: &str =
    "insert into schema_version(singleton, version, identity) values (true, 1, $1::text::uuid)";

pub const ADVISORY_XACT_LOCK: &str = "select pg_advisory_xact_lock(hashtextextended($1, 0))";

/// The version-1 tables and indexes, in the Node order.
pub const VERSION_1_STATEMENTS: [&str; 6] = [
    "create table memories (id text primary key, namespace text not null, frontmatter jsonb not null, content text not null, check (frontmatter->>'id' = id), check (frontmatter->>'namespace' = namespace))",
    "create index memories_namespace_id on memories(namespace, id)",
    "create index memories_frontmatter on memories using gin(frontmatter)",
    "create table documents (key text primary key, body text not null)",
    "create table stream_entries (sequence bigint generated always as identity primary key, key text not null, body text not null)",
    "create index stream_entries_key_sequence on stream_entries(key, sequence)",
];

/// The version-2 steps: log bodies become `bytea`.
pub const VERSION_2_STATEMENTS: [&str; 3] = [
    "alter table documents alter column body type bytea using convert_to(body, 'UTF8')",
    "alter table stream_entries alter column body type bytea using convert_to(body, 'UTF8')",
    "update schema_version set version = 2 where singleton",
];

/// The version-3 steps: the projection revision and the per-memory uuid.
pub const VERSION_3_STATEMENTS: [&str; 3] = [
    "alter table schema_version add column projection_revision bigint not null default 0",
    "alter table memories add column version uuid not null default gen_random_uuid()",
    "update schema_version set version = 3 where singleton",
];

/// The version-4 steps: the stored graph, one node row per record and one edge
/// row per declared link, both deleted with the record. The rows are written
/// by the engine, which owns the derivation; `backfill` fills them for records
/// written before this version.
pub const VERSION_4_STATEMENTS: [&str; 4] = [
    "create table graph_nodes (id text primary key references memories(id) on delete cascade, namespace text not null, created_ms double precision, indexable boolean not null, valid_at text, invalid_at text, importance double precision not null, confidence double precision not null, entity text, thread text, superseded_by text)",
    "create index graph_nodes_namespace on graph_nodes(namespace)",
    "create table graph_edges (memory_id text not null references graph_nodes(id) on delete cascade, ord integer not null, kind text not null, target text not null, primary key (memory_id, ord))",
    "update schema_version set version = 4 where singleton",
];

/// The version-5 steps: one relation row per declared entity relation, deleted
/// with the record's graph node and rewritten by the engine like the edge rows.
pub const VERSION_5_STATEMENTS: [&str; 2] = [
    "create table entity_relations (memory_id text not null references graph_nodes(id) on delete cascade, ord integer not null, type text not null, target text not null, primary key (memory_id, ord))",
    "update schema_version set version = 5 where singleton",
];

/// The version-6 steps: the ingest queue, one row per item waiting for a
/// worker, claimed under a lease, done or failed.
pub const VERSION_6_STATEMENTS: [&str; 5] = [
    "create table ingest_queue (id bigint generated always as identity primary key, namespace text not null, source text not null, kind text not null, external_id text, at text not null, session text, actor text, payload text not null, status text not null default 'queued', attempts bigint not null default 0, claimed_by text, lease_until_ms bigint, not_before_ms bigint not null default 0, last_error text, created_ms bigint not null, updated_ms bigint not null)",
    "create unique index ingest_queue_external on ingest_queue(namespace, source, external_id) where external_id is not null",
    "create index ingest_queue_claim on ingest_queue(status, namespace, id)",
    "create index ingest_queue_session on ingest_queue(namespace, session, status)",
    "update schema_version set version = 6 where singleton",
];

/// The migration ladder, run inside the caller's transaction: the advisory
/// lock, `create schema if not exists`, the idempotent steps, and the
/// installation identity (an existing one is kept, a fresh database gets a new
/// uuid). Answers the identity.
pub async fn migrate(client: &Client, schema: &str) -> Result<String, StoreError> {
    validate_schema_name(schema)?;
    client
        .execute(ADVISORY_XACT_LOCK, &[&migrate_lock_key(schema)])
        .await
        .map_err(|error| StoreError::message(error.to_string()))?;
    client
        .execute(
            &format!("create schema if not exists {}", quote_schema(schema)),
            &[],
        )
        .await
        .map_err(|error| StoreError::message(error.to_string()))?;
    client
        .execute(CREATE_SCHEMA_VERSION_TABLE, &[])
        .await
        .map_err(|error| StoreError::message(error.to_string()))?;
    let rows = client
        .query(SELECT_SCHEMA_VERSION, &[])
        .await
        .map_err(|error| StoreError::message(error.to_string()))?;
    let existing = rows
        .first()
        .map(|row| (row.get::<_, i32>(0), row.get::<_, String>(1)));
    if let Some((version, _)) = &existing
        && !version_is_recognized(*version)
    {
        return Err(StoreError::message(unsupported_version_message(*version)));
    }
    let identity = existing
        .as_ref()
        .map_or_else(|| uuid::Uuid::new_v4().to_string(), |(_, id)| id.clone());
    if existing.is_none() {
        for statement in VERSION_1_STATEMENTS {
            client
                .execute(statement, &[])
                .await
                .map_err(|error| StoreError::message(error.to_string()))?;
        }
        client
            .execute(INSERT_SCHEMA_VERSION, &[&identity])
            .await
            .map_err(|error| StoreError::message(error.to_string()))?;
    }
    let version = existing.as_ref().map_or(0, |(version, _)| *version);
    if existing.is_none() || version < 2 {
        for statement in VERSION_2_STATEMENTS {
            client
                .execute(statement, &[])
                .await
                .map_err(|error| StoreError::message(error.to_string()))?;
        }
    }
    if existing.is_none() || version < 3 {
        for statement in VERSION_3_STATEMENTS {
            client
                .execute(statement, &[])
                .await
                .map_err(|error| StoreError::message(error.to_string()))?;
        }
    }
    if existing.is_none() || version < 4 {
        for statement in VERSION_4_STATEMENTS {
            client
                .execute(statement, &[])
                .await
                .map_err(|error| StoreError::message(error.to_string()))?;
        }
    }
    if existing.is_none() || version < 5 {
        for statement in VERSION_5_STATEMENTS {
            client
                .execute(statement, &[])
                .await
                .map_err(|error| StoreError::message(error.to_string()))?;
        }
    }
    if existing.is_none() || version < 6 {
        for statement in VERSION_6_STATEMENTS {
            client
                .execute(statement, &[])
                .await
                .map_err(|error| StoreError::message(error.to_string()))?;
        }
    }
    Ok(identity)
}

/// Renames the state keys the journals were stored under, once, in its own
/// transaction on the migration connection.
pub async fn rename_log_keys(client: &Client, schema: &str) -> Result<(), StoreError> {
    use crate::renames::{MARKER, conflict, earlier_suffixes, pairs_of};
    let fail = |error: tokio_postgres::Error| StoreError::message(error.to_string());
    client.execute("begin", &[]).await.map_err(fail)?;
    let run = async {
        client
            .execute(ADVISORY_XACT_LOCK, &[&migrate_lock_key(schema)])
            .await
            .map_err(fail)?;
        let done = client
            .query_opt("select 1 from documents where key = $1", &[&MARKER])
            .await
            .map_err(fail)?;
        if done.is_some() {
            return Ok(());
        }
        let mut keys = Vec::new();
        for old in earlier_suffixes() {
            let like = format!("%{old}");
            let rows = client
                .query(
                    "select key from documents where key like $1 union select key from stream_entries where key like $1",
                    &[&like],
                )
                .await
                .map_err(fail)?;
            keys.extend(rows.iter().map(|r| r.get::<_, String>(0)));
        }
        for (old, new) in pairs_of(&keys) {
            let taken = client
                .query_opt(
                    "select 1 from documents where key = $1 union all select 1 from stream_entries where key = $1 limit 1",
                    &[&new],
                )
                .await
                .map_err(fail)?;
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
            client
                .execute(
                    "update documents set key = $2 where key = $1",
                    &[&old, &new],
                )
                .await
                .map_err(fail)?;
            client
                .execute(
                    "update stream_entries set key = $2 where key = $1",
                    &[&old, &new],
                )
                .await
                .map_err(fail)?;
        }
        client
            .execute(
                "insert into documents(key, body) values ($1, convert_to('1', 'UTF8')) on conflict do nothing",
                &[&MARKER],
            )
            .await
            .map_err(fail)?;
        Ok(())
    };
    match run.await {
        Ok(()) => client
            .execute("commit", &[])
            .await
            .map(|_| ())
            .map_err(fail),
        Err(error) => {
            let _ = client.execute("rollback", &[]).await;
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_schema_name_is_lowercase_alphanumeric_and_bounded() {
        for valid in ["memory", "a", "test_0123", &"a".repeat(63)] {
            assert!(schema_name_is_valid(valid), "{valid} should be accepted");
        }
        for invalid in [
            "",
            "Memory",
            "1memory",
            "_memory",
            "memory-mem",
            "never.mem",
            &"a".repeat(64),
        ] {
            assert!(
                !schema_name_is_valid(invalid),
                "{invalid:?} should be refused"
            );
            let error = validate_schema_name(invalid).err().unwrap_or_else(|| {
                panic!("{invalid:?} must produce the Node refusal");
            });
            assert_eq!(error.to_string(), "Invalid PostgreSQL schema name");
        }
    }

    #[test]
    fn the_default_schema_changes_but_migration_lock_prefix_stays_compatible() {
        assert_eq!(DEFAULT_SCHEMA, "bfm");
        assert_eq!(OLD_SCHEMA, "memory");
        assert_eq!(migrate_lock_key("bfm"), "memory:migrate:bfm");
    }

    #[test]
    fn versions_one_through_five_are_recognized_and_newer_ones_are_not() {
        assert!(version_is_recognized(1));
        assert!(version_is_recognized(2));
        assert!(version_is_recognized(3));
        assert!(version_is_recognized(4));
        assert!(version_is_recognized(5));
        assert!(version_is_recognized(6));
        assert!(!version_is_recognized(0));
        assert!(!version_is_recognized(7));
        assert_eq!(CURRENT_VERSION, 6);
        assert_eq!(
            unsupported_version_message(999),
            "Unsupported PostgreSQL storage schema version: 999"
        );
    }

    #[test]
    fn the_ladder_matches_the_node_statement_counts() {
        assert_eq!(VERSION_1_STATEMENTS.len(), 6);
        assert_eq!(VERSION_2_STATEMENTS.len(), 3);
        assert_eq!(VERSION_3_STATEMENTS.len(), 3);
        assert_eq!(VERSION_4_STATEMENTS.len(), 4);
        assert_eq!(VERSION_5_STATEMENTS.len(), 2);
        assert_eq!(VERSION_6_STATEMENTS.len(), 5);
        assert!(!CREATE_SCHEMA_VERSION_TABLE.contains("projection_revision"));
    }
}
