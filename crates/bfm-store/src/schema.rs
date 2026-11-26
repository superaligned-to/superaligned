//! The PostgreSQL schema contract: schema v3, the migration ladder, and the
//! persistent migration-lock identifiers.
//!
//! Every migration takes the advisory lock `memory:migrate:<schema>`. The
//! default schema is `bfm`.
//!
//! A deployment holds one schema per graph. Graph `default` lives in the
//! deployment's own schema, which also holds the `graphs` catalog; every other
//! graph lives in `<schema>_g_<name>` with its own ladder, migration lock and
//! `schema_version` row.
//!
//! The ladder recognizes versions 1–3 and is idempotent: version 1 creates the
//! tables, version 2 moves log bodies to `bytea` (log text can carry
//! NUL separators, which PostgreSQL `text` cannot), version 3 adds the
//! `projection_revision` counter and the per-memory `version` uuid. A newer
//! version is refused with the Node message shape; the DDL text is the Node
//! text, because a schema upgraded by either engine must end up identical
//! (a v1/v2/v3 schema structure diff is part of the contract lane).

use tokio_postgres::Client;

use crate::port::StoreError;

/// The default PostgreSQL schema name.
pub const DEFAULT_SCHEMA: &str = "bfm";

/// The versions this engine recognizes, and the one a fresh database gets.
pub const OLDEST_RECOGNIZED_VERSION: i32 = 1;
pub const CURRENT_VERSION: i32 = 7;

/// The graph every deployment holds, stored in the deployment's own schema.
pub const DEFAULT_GRAPH: &str = "default";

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

/// The schema of graph `name` in the deployment whose default graph lives in
/// `base`. A graph name has the schema-name shape and reaches SQL only as
/// this validated identifier.
pub fn graph_schema(base: &str, name: &str) -> Result<String, StoreError> {
    if name == DEFAULT_GRAPH {
        return Ok(base.to_owned());
    }
    let schema = format!("{base}_g_{name}");
    if schema_name_is_valid(name) && schema_name_is_valid(&schema) {
        Ok(schema)
    } else {
        Err(StoreError::message("Invalid graph name"))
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

/// The catalog of a deployment, kept in the default graph's schema: its
/// graphs, and the accounts and bearer tokens of token authentication.
/// `ontology` is what the graph resolved when it was created; `hash` is the
/// SHA-256 of a token's secret and `catalog` its bit set of catalog scopes.
/// A `token_grants` row holds the bit set of graph scopes a token has on one
/// graph, or on every graph when `graph` is `*`.
pub const CATALOG_STATEMENTS: [&str; 5] = [
    "create table if not exists graphs (name text primary key, ontology text[])",
    "insert into graphs(name) values ('default') on conflict do nothing",
    "create table if not exists users (id text primary key, kind text not null check (kind in ('user', 'service')), name text not null, email text, disabled_at timestamptz)",
    "create table if not exists tokens (id text primary key, hash text not null unique, user_id text not null references users(id) on delete cascade, catalog smallint not null default 0, created_at timestamptz not null default now(), revoked_at timestamptz)",
    "create table if not exists token_grants (token_id text not null references tokens(id) on delete cascade, graph text not null, scopes smallint not null check (scopes between 1 and 31), primary key (token_id, graph))",
];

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

/// The version-7 steps: a schema holds one graph, so the `namespace` columns
/// go, and the indexes that led with one are rebuilt without it.
pub const VERSION_7_STATEMENTS: [&str; 7] = [
    "alter table memories drop column namespace",
    "alter table graph_nodes drop column namespace",
    "alter table ingest_queue drop column namespace",
    "create unique index ingest_queue_external on ingest_queue(source, external_id) where external_id is not null",
    "create index ingest_queue_claim on ingest_queue(status, id)",
    "create index ingest_queue_session on ingest_queue(session, status)",
    "update schema_version set version = 7 where singleton",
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
    if existing.is_none() || version < 7 {
        if existing.is_some() {
            let rows = client
                .query(crate::old_namespaces::FOUND, &[])
                .await
                .map_err(|error| StoreError::message(error.to_string()))?;
            let found: Vec<String> = rows.iter().map(|row| row.get(0)).collect();
            crate::old_namespaces::only_default(&found, schema)?;
        }
        for statement in VERSION_7_STATEMENTS {
            client
                .execute(statement, &[])
                .await
                .map_err(|error| StoreError::message(error.to_string()))?;
        }
    }
    Ok(identity)
}

/// Creates the graph catalog in the connection's schema and lists graph
/// `default` in it. Idempotent, and run inside the migration transaction.
pub async fn install_catalog(client: &Client) -> Result<(), StoreError> {
    for statement in CATALOG_STATEMENTS {
        client
            .execute(statement, &[])
            .await
            .map_err(|error| StoreError::message(error.to_string()))?;
    }
    Ok(())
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
    fn the_default_schema_is_bfm_and_the_migration_lock_prefix_stays_compatible() {
        assert_eq!(DEFAULT_SCHEMA, "bfm");
        assert_eq!(migrate_lock_key("bfm"), "memory:migrate:bfm");
    }

    #[test]
    fn a_graph_name_is_a_schema_name_that_fits_under_its_deployment() {
        assert_eq!(graph_schema("bfm", "default").ok().as_deref(), Some("bfm"));
        assert_eq!(
            graph_schema("bfm", "research_2").ok().as_deref(),
            Some("bfm_g_research_2")
        );
        assert!(graph_schema("bfm", &"a".repeat(57)).is_ok());
        for invalid in [
            "",
            "Research",
            "1st",
            "_x",
            "a-b",
            "a.b",
            "a b",
            "x\"; drop schema bfm cascade; --",
            &"a".repeat(58),
        ] {
            let error = graph_schema("bfm", invalid)
                .err()
                .unwrap_or_else(|| panic!("{invalid:?} must be refused"));
            assert_eq!(error.to_string(), "Invalid graph name");
        }
    }

    #[test]
    fn versions_one_through_five_are_recognized_and_newer_ones_are_not() {
        assert!(version_is_recognized(1));
        assert!(version_is_recognized(2));
        assert!(version_is_recognized(3));
        assert!(version_is_recognized(4));
        assert!(version_is_recognized(5));
        assert!(version_is_recognized(6));
        assert!(version_is_recognized(7));
        assert!(!version_is_recognized(0));
        assert!(!version_is_recognized(8));
        assert_eq!(CURRENT_VERSION, 7);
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
        assert_eq!(VERSION_7_STATEMENTS.len(), 7);
        assert!(!CREATE_SCHEMA_VERSION_TABLE.contains("projection_revision"));
    }
}
