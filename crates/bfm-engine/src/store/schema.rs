//! The PostgreSQL schema: one baseline, created under the advisory lock
//! `memory:migrate:<schema>`. A schema at any other version is refused.
//!
//! A deployment holds one schema per graph. Graph `default` lives in the
//! deployment's own schema (`bfm` by default), which also holds the `graphs`
//! catalog; every other graph lives in `<schema>_g_<name>` with its own
//! `schema_version` row.

use std::sync::Arc;

use tokio_postgres::Client;

use crate::store::port::StoreError;

/// The default PostgreSQL schema name.
pub const DEFAULT_SCHEMA: &str = "bfm";

/// The only schema version this engine opens, and the one a fresh schema gets.
pub const CURRENT_VERSION: i32 = 11;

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

/// A schema identifier, quoted. The name is validated before it gets here, so
/// the quoted form is the plain lowercase name.
#[must_use]
pub fn quote_schema(schema: &str) -> String {
    format!("\"{schema}\"")
}

pub const CREATE_SCHEMA_VERSION_TABLE: &str = "create table if not exists schema_version (singleton boolean primary key default true check (singleton), version integer not null, identity uuid not null, revision bigint not null default 0, projection_revision bigint not null default 0, derived_revision bigint, derived_ontology text, vector_revision bigint not null default 0)";

pub const SELECT_SCHEMA_VERSION: &str = "select version, identity::text from schema_version";

pub const INSERT_SCHEMA_VERSION: &str =
    "insert into schema_version(singleton, version, identity) values (true, 11, $1::text::uuid)";

/// The catalog of a deployment, kept in the default graph's schema: its
/// graphs, and the accounts and bearer tokens of token authentication.
/// `ontology` is what the graph resolved when it was created; `hash` is the
/// SHA-256 of a token's secret and `catalog` its bit set of catalog scopes.
/// A `token_grants` row holds the bit set of graph scopes a token has on one
/// graph, or on every graph when `graph` is `*`.
pub const CATALOG_STATEMENTS: [&str; 5] = [
    "create table if not exists graphs (name text primary key, ontology_graph text, ontology_revision bigint, schemaless boolean not null default false)",
    "insert into graphs(name) values ('default') on conflict do nothing",
    "create table if not exists users (id text primary key, kind text not null check (kind in ('user', 'service')), name text not null, email text, disabled_at timestamptz)",
    "create table if not exists tokens (id text primary key, hash text not null unique, user_id text not null references users(id) on delete cascade, catalog smallint not null default 0, delegate boolean not null default false, created_at timestamptz not null default now(), revoked_at timestamptz)",
    "create table if not exists token_grants (token_id text not null references tokens(id) on delete cascade, graph text not null, scopes smallint not null check (scopes between 1 and 31), primary key (token_id, graph))",
];

pub const ADVISORY_XACT_LOCK: &str = "select pg_advisory_xact_lock(hashtextextended($1, 0))";

/// The tables of one graph. `nodes` and `edges` hold one row per version,
/// open while `revision_to` is null; `node_ids` holds each node's identity
/// for edges and vectors to reference; `node_counters` holds the use counters
/// that are not versioned. `graph_nodes`, `graph_edges` and
/// `entity_relations` are derived rows the engine rewrites with each node.
/// `idempotency` holds one apply outcome per `sha256(fingerprint)`.
pub const BASELINE_STATEMENTS: [&str; 36] = [
    IDEMPOTENCY,
    "create table node_ids (id text primary key)",
    "create table node_tombstones (id text primary key, erased_at_revision bigint not null)",
    "create table nodes (id text not null references node_ids(id) on delete cascade, revision_from bigint not null, revision_to bigint, type text not null, properties jsonb not null default '{}', content text, valid_at text, invalid_at text, provenance jsonb not null default '{}', primary key (id, revision_from))",
    "create unique index nodes_open on nodes(id) where revision_to is null",
    "create index nodes_pending on nodes(id) where revision_from < 0 or revision_to < 0",
    "create index nodes_type on nodes(type) where content is null and revision_to is null",
    "create index nodes_name on nodes((properties->>'name')) where content is null and revision_to is null",
    "create index nodes_session on nodes((properties->>'session')) where content is null and revision_to is null",
    "create index nodes_content_hash on nodes((properties->>'contentHash')) where content is not null and revision_to is null",
    "create index nodes_entity_ref on nodes((properties->>'entityRef')) where content is not null and revision_to is null",
    "create table edges (id text not null, revision_from bigint not null, revision_to bigint, type text not null, src text not null references node_ids(id) on delete cascade, dst text not null references node_ids(id) on delete cascade, properties jsonb not null default '{}', valid_at text, invalid_at text, provenance jsonb not null default '{}', primary key (id, revision_from))",
    "create unique index edges_open on edges(id) where revision_to is null",
    "create index edges_pending on edges(id) where revision_from < 0 or revision_to < 0",
    "create index edges_src on edges(src)",
    "create index edges_dst on edges(dst)",
    "create table node_counters (node_id text primary key references node_ids(id) on delete cascade, access_count bigint, last_accessed text, recurrence_count bigint, first_seen text, last_seen text)",
    "create table graph_nodes (id text primary key references node_ids(id) on delete cascade, created_ms double precision, indexable boolean not null, valid_at text, invalid_at text, importance double precision not null, confidence double precision not null, entity text, thread text, superseded_by text)",
    "create index graph_nodes_entity on graph_nodes(entity) where entity is not null",
    "create index graph_nodes_thread on graph_nodes(thread) where thread is not null",
    "create index graph_nodes_superseded_by on graph_nodes(superseded_by) where superseded_by is not null",
    "create table graph_edges (memory_id text not null references graph_nodes(id) on delete cascade, ord integer not null, kind text not null, target text not null, primary key (memory_id, ord))",
    "create index graph_edges_target on graph_edges(target)",
    "create table entity_relations (memory_id text not null references graph_nodes(id) on delete cascade, ord integer not null, type text not null, target text not null, primary key (memory_id, ord))",
    "create index entity_relations_target on entity_relations(target)",
    "create table graph_projections (name text not null, version bigint not null, definition jsonb not null, deleted boolean not null default false, created_at timestamptz not null default now(), created_by text, primary key (name, version))",
    "create table community_runs (id text primary key, run_key text not null unique, revision bigint not null, projection_name text, projection_version bigint, parameters jsonb not null, seed bigint not null, node_count integer not null, edge_count integer not null, level_count integer not null, capped boolean not null default false, created_at timestamptz not null default now(), created_by text)",
    "create index community_runs_revision on community_runs(revision, created_at desc)",
    "create table community_levels (run_id text not null references community_runs(id) on delete cascade, level integer not null, community_count integer not null, modularity double precision not null, primary key (run_id, level))",
    "create table community_memberships (run_id text not null references community_runs(id) on delete cascade, level integer not null, node_id text not null, community_id integer not null, primary key (run_id, level, node_id))",
    "create index community_memberships_community on community_memberships(run_id, level, community_id)",
    "create index community_memberships_node on community_memberships(node_id)",
    "create table vector_spaces (space_id text primary key, model text not null, dimensions integer not null, revision text, distance text not null)",
    "create table vectors (space_id text not null references vector_spaces, hash text, embedding {vector} not null, node_id text not null references node_ids(id) on delete cascade)",
    "create unique index vectors_node on vectors(space_id, node_id)",
    "create index vectors_node_id on vectors(node_id)",
];

const IDEMPOTENCY: &str = "create table idempotency (key text primary key, body text not null, created_at timestamptz not null default now())";

const UPGRADE_10: [&str; 3] = [
    IDEMPOTENCY,
    "drop table documents, stream_entries",
    "update schema_version set version = 11",
];

async fn run(client: &Client, sql: &str) -> Result<(), StoreError> {
    client
        .batch_execute(sql)
        .await
        .map_err(|error| StoreError::message(error.to_string()))
}

/// pgvector, created once per database under its own lock so two schemas
/// opening at once do not race. A server without it is refused. Answers the
/// schema pgvector lives in.
async fn ensure_vector(client: &Client) -> Result<String, StoreError> {
    client
        .execute(ADVISORY_XACT_LOCK, &[&"memory:vectors:extension"])
        .await
        .map_err(|error| StoreError::message(error.to_string()))?;
    run(client, "savepoint memory_vector").await?;
    if client
        .batch_execute("create extension if not exists vector schema public")
        .await
        .is_err()
    {
        run(client, "rollback to savepoint memory_vector").await?;
    } else {
        run(client, "release savepoint memory_vector").await?;
    }
    let rows = client
        .query(
            "select n.nspname from pg_extension e join pg_namespace n on n.oid = e.extnamespace where e.extname = 'vector'",
            &[],
        )
        .await
        .map_err(|error| StoreError::message(error.to_string()))?;
    let ext: String = rows
        .first()
        .map(|r| r.get(0))
        .ok_or_else(|| StoreError::message(crate::store::postgres_vectors::NO_PGVECTOR))?;
    Ok(ext)
}

/// Opens `schema` inside the caller's transaction: the advisory lock, then
/// either the baseline for a schema that has none, or a check that the one
/// it has is the current version, one step behind it upgraded. Answers the
/// installation identity and pgvector's schema.
pub async fn migrate(client: &Arc<Client>, schema: &str) -> Result<(String, String), StoreError> {
    validate_schema_name(schema)?;
    client
        .execute(ADVISORY_XACT_LOCK, &[&migrate_lock_key(schema)])
        .await
        .map_err(|error| StoreError::message(error.to_string()))?;
    let ext = ensure_vector(client).await?;
    run(
        client,
        &format!("create schema if not exists {}", quote_schema(schema)),
    )
    .await?;
    run(client, CREATE_SCHEMA_VERSION_TABLE).await?;
    let rows = client
        .query(SELECT_SCHEMA_VERSION, &[])
        .await
        .map_err(|error| StoreError::message(error.to_string()))?;
    if let Some(row) = rows.first() {
        let version: i32 = row.get(0);
        if version == 10 {
            for statement in UPGRADE_10 {
                run(client, statement).await?;
            }
        } else if version != CURRENT_VERSION {
            return Err(StoreError::message(unsupported_version_message(version)));
        }
        return Ok((row.get(1), ext));
    }
    let identity = uuid::Uuid::new_v4().to_string();
    let vector = format!("{}.vector", quote_schema(&ext));
    for statement in BASELINE_STATEMENTS {
        run(client, &statement.replace("{vector}", &vector)).await?;
    }
    client
        .execute(INSERT_SCHEMA_VERSION, &[&identity])
        .await
        .map_err(|error| StoreError::message(error.to_string()))?;
    Ok((identity, ext))
}

/// Creates the graph catalog in the connection's schema and lists graph
/// `default` in it. Idempotent, and run inside the migration transaction.
pub async fn install_catalog(client: &Client) -> Result<(), StoreError> {
    for statement in CATALOG_STATEMENTS {
        run(client, statement).await?;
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
    fn the_migration_lock_prefix_stays_compatible() {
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
    fn another_version_is_refused_by_number() {
        assert_eq!(
            unsupported_version_message(999),
            "Unsupported PostgreSQL storage schema version: 999"
        );
    }
}
