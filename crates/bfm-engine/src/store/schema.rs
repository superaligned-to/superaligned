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

use std::sync::Arc;

use tokio_postgres::Client;

use crate::store::port::StoreError;
use crate::store::upgrade::Backup;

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
pub const CATALOG_STATEMENTS: [&str; 9] = [
    "create table if not exists graphs (name text primary key, ontology text[], ontology_graph text, ontology_revision bigint, schemaless boolean not null default false)",
    "alter table graphs add column if not exists ontology_graph text",
    "alter table graphs add column if not exists ontology_revision bigint",
    "alter table graphs add column if not exists schemaless boolean not null default false",
    "insert into graphs(name) values ('default') on conflict do nothing",
    "create table if not exists users (id text primary key, kind text not null check (kind in ('user', 'service')), name text not null, email text, disabled_at timestamptz)",
    "create table if not exists tokens (id text primary key, hash text not null unique, user_id text not null references users(id) on delete cascade, catalog smallint not null default 0, delegate boolean not null default false, created_at timestamptz not null default now(), revoked_at timestamptz)",
    "alter table tokens add column if not exists delegate boolean not null default false",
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

const MEMORIES_TO_NODES: &str = "insert into nodes(id, revision_from, type, properties, content, valid_at, invalid_at, provenance) \
select m.id, v.revision, coalesce(k.category, ''), \
m.frontmatter - array_remove(array['id', 'source', 'sources', case when k.category <> '' then 'category' end, case when k.valid_at is not null then 'valid_at' end, case when k.invalid_at is not null then 'invalid_at' end], null), \
m.content, k.valid_at, k.invalid_at, \
coalesce((select jsonb_object_agg(p.key, p.value) from jsonb_each(m.frontmatter) p where p.key in ('source', 'sources')), '{}'::jsonb) \
from memories m cross join schema_version v cross join lateral (select \
case when jsonb_typeof(m.frontmatter->'category') = 'string' then m.frontmatter->>'category' end as category, \
case when jsonb_typeof(m.frontmatter->'valid_at') = 'string' then m.frontmatter->>'valid_at' end as valid_at, \
case when jsonb_typeof(m.frontmatter->'invalid_at') = 'string' then m.frontmatter->>'invalid_at' end as invalid_at) k";

const COUNTERS_TO_SIDE_TABLE: &str = "with lifted as (insert into node_counters(node_id, access_count, last_accessed, recurrence_count, first_seen, last_seen) \
select id, a, l, rc, rf, rl from (select n.id, \
case when x.a = trunc(x.a) and abs(x.a) < 9007199254740992 then x.a::bigint end as a, \
case when jsonb_typeof(n.properties->'lastAccessed') = 'string' then n.properties->>'lastAccessed' end as l, \
case when y.ok then y.c::bigint end as rc, \
case when y.ok then y.r->>'firstSeen' end as rf, \
case when y.ok then y.r->>'lastSeen' end as rl \
from nodes n \
cross join lateral (select case when jsonb_typeof(n.properties->'accessCount') = 'number' then (n.properties->>'accessCount')::numeric end as a) x \
cross join lateral (select q.r, q.c, (q.r <> '{}'::jsonb and q.r - 'count' - 'firstSeen' - 'lastSeen' = '{}'::jsonb \
and (not q.r ? 'count' or coalesce(q.c = trunc(q.c) and abs(q.c) < 9007199254740992, false)) \
and (not q.r ? 'firstSeen' or jsonb_typeof(q.r->'firstSeen') = 'string') \
and (not q.r ? 'lastSeen' or jsonb_typeof(q.r->'lastSeen') = 'string')) as ok \
from (select p.r, case when jsonb_typeof(p.r->'count') = 'number' then (p.r->>'count')::numeric end as c \
from (select case when jsonb_typeof(n.properties->'recurrence') = 'object' then n.properties->'recurrence' end as r) p) q) y \
where n.properties ?| array['accessCount', 'lastAccessed', 'recurrence']) c \
where coalesce(a::text, l, rc::text, rf, rl) is not null returning *) \
update nodes n set properties = n.properties - array_remove(array[\
case when c.access_count is not null then 'accessCount' end, \
case when c.last_accessed is not null then 'lastAccessed' end, \
case when coalesce(c.recurrence_count::text, c.first_seen, c.last_seen) is not null then 'recurrence' end], null) \
from lifted c where c.node_id = n.id";

const LINKS_TO_EDGES: &str = "insert into edges(id, revision_from, type, src, dst, properties, provenance) \
select gen_random_uuid()::text, n.revision_from, l.kind, n.id, l.dst, l.props, '{\"field\":\"links\"}'::jsonb \
from nodes n cross join lateral (select distinct item->>'kind' as kind, item->>'targetId' as dst, item - 'kind' - 'targetId' as props \
from jsonb_array_elements(case when jsonb_typeof(n.properties->'links') = 'array' then n.properties->'links' else '[]'::jsonb end) item \
where jsonb_typeof(item->'kind') = 'string' and jsonb_typeof(item->'targetId') = 'string') l \
where l.dst <> n.id and exists (select 1 from node_ids t where t.id = l.dst)";

/// The version-7 steps. A schema holds one graph, so the `namespace` columns
/// go, and the indexes that led with one are rebuilt without it. The graph
/// itself arrives: `nodes` and `edges` hold one row per version, open while
/// `revision_to` is null, `node_ids` holds each node's identity for edges to
/// reference, and `node_counters` the use counters that are not versioned.
/// Every memory becomes a node whose history starts at the revision the
/// store had when it migrated, and `memories` goes. The rows derived from the
/// records are not written here: `derived_revision` stays null until the
/// assembly has written them, and from then on names the projection revision
/// they are true at, under the ontology `derived_ontology` names. The vector
/// tables join the ladder in the same step, after these statements: their
/// column type depends on whether pgvector is installed, so
/// `postgres_vectors::install` writes them.
pub const VERSION_7_STATEMENTS: [&str; 33] = [
    "alter table memories drop column namespace",
    "alter table graph_nodes drop column namespace",
    "alter table ingest_queue drop column namespace",
    "create unique index ingest_queue_external on ingest_queue(source, external_id) where external_id is not null",
    "create index ingest_queue_claim on ingest_queue(status, id)",
    "create index ingest_queue_session on ingest_queue(session, status)",
    "create table node_ids (id text primary key)",
    "create table if not exists node_tombstones (id text primary key, erased_at_revision bigint not null)",
    "create table nodes (id text not null references node_ids(id) on delete cascade, revision_from bigint not null, revision_to bigint, type text not null, properties jsonb not null default '{}', content text, valid_at text, invalid_at text, provenance jsonb not null default '{}', primary key (id, revision_from))",
    "create unique index nodes_open on nodes(id) where revision_to is null",
    "create index nodes_pending on nodes(id) where revision_from < 0 or revision_to < 0",
    "create table edges (id text not null, revision_from bigint not null, revision_to bigint, type text not null, src text not null references node_ids(id) on delete cascade, dst text not null references node_ids(id) on delete cascade, properties jsonb not null default '{}', valid_at text, invalid_at text, provenance jsonb not null default '{}', primary key (id, revision_from))",
    "create unique index edges_open on edges(id) where revision_to is null",
    "create index edges_pending on edges(id) where revision_from < 0 or revision_to < 0",
    "create index edges_src on edges(src)",
    "create index edges_dst on edges(dst)",
    "create table node_counters (node_id text primary key references node_ids(id) on delete cascade, access_count bigint, last_accessed text, recurrence_count bigint, first_seen text, last_seen text)",
    "insert into node_ids(id) select id from memories",
    MEMORIES_TO_NODES,
    COUNTERS_TO_SIDE_TABLE,
    LINKS_TO_EDGES,
    "alter table graph_nodes drop constraint graph_nodes_id_fkey",
    "alter table graph_nodes add constraint graph_nodes_id_fkey foreign key (id) references node_ids(id) on delete cascade",
    "create index graph_edges_target on graph_edges(target)",
    "create index graph_nodes_entity on graph_nodes(entity) where entity is not null",
    "create index graph_nodes_thread on graph_nodes(thread) where thread is not null",
    "create index graph_nodes_superseded_by on graph_nodes(superseded_by) where superseded_by is not null",
    "create index entity_relations_target on entity_relations(target)",
    "create index nodes_type on nodes(type) where content is null and revision_to is null",
    "create index nodes_name on nodes((properties->>'name')) where content is null and revision_to is null",
    "alter table schema_version add column if not exists derived_revision bigint, add column if not exists derived_ontology text",
    "drop table memories",
    "update schema_version set version = 7 where singleton",
];

/// The migration ladder, run inside the caller's transaction: the advisory
/// lock, `create schema if not exists`, the idempotent steps, and the
/// installation identity (an existing one is kept, a fresh database gets a new
/// uuid). Answers the identity.
///
/// # Errors
///
/// Refuses a store that holds data and is below version 7 unless `backup`
/// takes its backup first.
pub async fn migrate(
    client: &Arc<Client>,
    schema: &str,
    backup: Option<&dyn Backup>,
) -> Result<String, StoreError> {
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
                .query(crate::store::old_namespaces::FOUND, &[])
                .await
                .map_err(|error| StoreError::message(error.to_string()))?;
            let found: Vec<String> = rows.iter().map(|row| row.get(0)).collect();
            crate::store::old_namespaces::only_default(&found, schema)?;
            crate::store::upgrade::guard(client, schema, version, backup).await?;
        }
        for statement in VERSION_7_STATEMENTS {
            client
                .execute(statement, &[])
                .await
                .map_err(|error| StoreError::message(error.to_string()))?;
        }
        crate::store::postgres_vectors::install(client).await?;
    }
    install_projections(client).await?;
    install_communities(client).await?;
    Ok(identity)
}

/// The projection definitions of a graph: one row per version of a named
/// projection, kept as history. `deleted` marks the version that retired the
/// name. Every statement is idempotent, so a store of any recognized version
/// gains the table in place on its next open.
pub const PROJECTION_STATEMENTS: [&str; 1] = [
    "create table if not exists graph_projections (name text not null, version bigint not null, definition jsonb not null, deleted boolean not null default false, created_at timestamptz not null default now(), created_by text, primary key (name, version))",
];

/// Creates the projection table in the connection's schema. Idempotent, and
/// run inside the migration transaction.
pub async fn install_projections(client: &Client) -> Result<(), StoreError> {
    for statement in PROJECTION_STATEMENTS {
        client
            .execute(statement, &[])
            .await
            .map_err(|error| StoreError::message(error.to_string()))?;
    }
    Ok(())
}

/// Derived community detection tables of a graph: runs pinned to a revision
/// and parameter key, their hierarchy levels, and node-to-community
/// memberships. Nothing here writes to `nodes` or `edges`. Every statement is
/// idempotent, so a store of any recognized version gains the tables in place
/// on its next open.
pub const COMMUNITY_STATEMENTS: [&str; 6] = [
    "create table if not exists community_runs (id text primary key, run_key text not null unique, revision bigint not null, projection_name text, projection_version bigint, parameters jsonb not null, seed bigint not null, node_count integer not null, edge_count integer not null, level_count integer not null, capped boolean not null default false, created_at timestamptz not null default now(), created_by text)",
    "create index if not exists community_runs_revision on community_runs(revision, created_at desc)",
    "create table if not exists community_levels (run_id text not null references community_runs(id) on delete cascade, level integer not null, community_count integer not null, modularity double precision not null, primary key (run_id, level))",
    "create table if not exists community_memberships (run_id text not null references community_runs(id) on delete cascade, level integer not null, node_id text not null, community_id integer not null, primary key (run_id, level, node_id))",
    "create index if not exists community_memberships_community on community_memberships(run_id, level, community_id)",
    "create index if not exists community_memberships_node on community_memberships(node_id)",
];

/// Creates the derived community tables in the connection's schema.
/// Idempotent, and run inside the migration transaction.
pub async fn install_communities(client: &Client) -> Result<(), StoreError> {
    for statement in COMMUNITY_STATEMENTS {
        client
            .execute(statement, &[])
            .await
            .map_err(|error| StoreError::message(error.to_string()))?;
    }
    Ok(())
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
        assert_eq!(VERSION_7_STATEMENTS.len(), 33);
        assert!(!CREATE_SCHEMA_VERSION_TABLE.contains("projection_revision"));
    }
}
