use std::sync::Arc;

use crate::store::port::StoreError;
use crate::store::postgres::client::Client;
use crate::store::postgres::{describe_error, store_error};

pub const DEFAULT_SCHEMA: &str = "memory";

const LEGACY_SCHEMA: &str = "bfm";

pub const CURRENT_VERSION: i32 = 17;

pub const DEFAULT_GRAPH: &str = "default";

pub const METADATA_MISSING: &str = "PostgreSQL storage metadata is missing";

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

pub fn validate_schema_name(schema: &str) -> Result<(), StoreError> {
    if schema_name_is_valid(schema) {
        Ok(())
    } else {
        Err(StoreError::message("Invalid PostgreSQL schema name"))
    }
}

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

#[must_use]
pub fn migrate_lock_key(schema: &str) -> String {
    format!("memory:migrate:{schema}")
}

#[must_use]
pub fn catalog_lock_key(schema: &str) -> String {
    format!("memory:catalog:{schema}")
}

#[must_use]
pub fn unsupported_version_message(version: i32) -> String {
    format!("Unsupported PostgreSQL storage schema version: {version}")
}

#[must_use]
pub fn quote_schema(schema: &str) -> String {
    format!("\"{schema}\"")
}

pub const CREATE_SCHEMA_VERSION_TABLE: &str = "create table if not exists schema_version (singleton boolean primary key default true check (singleton), version integer not null, identity uuid not null, revision bigint not null default 0, projection_revision bigint not null default 0, derived_revision bigint, derived_ontology text)";

pub const SELECT_SCHEMA_VERSION: &str = "select version, identity::text from schema_version";

pub const INSERT_SCHEMA_VERSION: &str =
    "insert into schema_version(singleton, version, identity) values (true, 17, $1::text::uuid)";

pub const CATALOG_STATEMENTS: [&str; 9] = [
    "create table if not exists graphs (name text primary key, ontology_graph text, ontology_revision bigint, schemaless boolean not null default false, is_default boolean not null default false, schema_name text)",
    "alter table graphs add column if not exists is_default boolean not null default false",
    "alter table graphs add column if not exists schema_name text",
    "insert into graphs(name, is_default) select 'default', true where not exists (select 1 from graphs)",
    "update graphs set is_default = true where name = 'default' and not exists (select 1 from graphs where is_default)",
    "create unique index if not exists graphs_single_default on graphs(is_default) where is_default",
    "create table if not exists users (id text primary key, kind text not null check (kind in ('user', 'service')), name text not null, email text, disabled_at timestamptz)",
    "create table if not exists tokens (id text primary key, hash text not null unique, user_id text not null references users(id) on delete cascade, catalog smallint not null default 0, delegate boolean not null default false, created_at timestamptz not null default now(), revoked_at timestamptz)",
    "create table if not exists token_grants (token_id text not null references tokens(id) on delete cascade, graph text not null, scopes smallint not null check (scopes between 1 and 31), primary key (token_id, graph))",
];

pub const ADVISORY_XACT_LOCK: &str = "select pg_advisory_xact_lock(hashtextextended($1, 0))";

pub(crate) const TRY_ADVISORY_LOCK: &str = "select pg_try_advisory_lock(hashtextextended($1, 0))";

const ADVISORY_UNLOCK: &str = "select pg_advisory_unlock(hashtextextended($1, 0))";

pub const MEMORY_EMBEDDINGS_STATEMENTS: [&str; 2] = [
    "create table if not exists memory_embeddings (node_id text primary key references node_ids(id) on delete cascade, content_hash text not null, model_id text not null, dims integer not null, vec bytea not null, updated_at timestamptz not null default now())",
    "create index if not exists memory_embeddings_model on memory_embeddings(model_id)",
];

pub const RECALL_EVENTS_STATEMENTS: [&str; 10] = [
    "create table if not exists recall_events (id bigserial primary key, at timestamptz not null default now(), actor text not null, agent text, session_key text, workspace text, memory_ids text[] not null, playbook_ids text[] not null default '{}')",
    "create index if not exists recall_events_at_id_idx on recall_events(at desc, id desc)",
    "create index if not exists recall_events_ws_at_id_idx on recall_events(lower(btrim(coalesce(workspace, ''))), at desc, id desc)",
    "create index if not exists recall_events_playbook_ids_gin on recall_events using gin (playbook_ids) where cardinality(playbook_ids) > 0",
    "create index if not exists edges_src_type_open on edges(src, type) where revision_to is null",
    "create index if not exists edges_dst_type_open on edges(dst, type) where revision_to is null",
    "create table if not exists graph_events (id bigserial primary key, at timestamptz not null default now(), kind text not null, actor text not null, agent text, session_key text, workspace text, targets text[] not null default '{}', payload jsonb not null default '{}')",
    "create index if not exists graph_events_kind_id_idx on graph_events(kind, id)",
    "create index if not exists graph_events_at_id_idx on graph_events(at desc, id desc)",
    "create index if not exists graph_events_targets_gin on graph_events using gin (targets) where cardinality(targets) > 0",
];

pub const RECALL_TELEMETRY_STATEMENT: &str =
    "alter table recall_events add column if not exists telemetry jsonb";

pub const NODE_USAGE_COUNTERS_STATEMENT: &str = "alter table node_counters add column if not exists delivered_count bigint, add column if not exists judged_count bigint, add column if not exists used_count bigint, add column if not exists misleading_count bigint";

const ENTITY_INDEX: &str = "create index nodes_entity_key on nodes(lower(btrim(properties->>'entityRef'))) where content is not null and revision_to is null";

const REVISION_FROM_INDEX: &str = "create index nodes_revision_from on nodes(revision_from)";

const REVISION_TO_INDEX: &str =
    "create index nodes_revision_to on nodes(revision_to) where revision_to is not null";

const NODES_ID_ORDER_INDEX: &str =
    "create index nodes_id_order on nodes(id collate \"C\") include (revision_from, revision_to)";

const EDGES_ID_ORDER_INDEX: &str =
    "create index edges_id_order on edges(id collate \"C\") include (revision_from, revision_to)";

const EDGES_REVISION_FROM_INDEX: &str = "create index edges_revision_from on edges(revision_from)";

const EDGES_REVISION_TO_INDEX: &str =
    "create index edges_revision_to on edges(revision_to) where revision_to is not null";

const LATER_INDEXES: [(&str, &str); 7] = [
    ("nodes_entity_key", ENTITY_INDEX),
    ("nodes_revision_from", REVISION_FROM_INDEX),
    ("nodes_revision_to", REVISION_TO_INDEX),
    ("nodes_id_order", NODES_ID_ORDER_INDEX),
    ("edges_id_order", EDGES_ID_ORDER_INDEX),
    ("edges_revision_from", EDGES_REVISION_FROM_INDEX),
    ("edges_revision_to", EDGES_REVISION_TO_INDEX),
];

const LARGE_TABLES: [&str; 2] = ["nodes", "edges"];

const SELECT_UNTIDY_TABLES: &str = "select name from unnest($1::text[]) name join pg_class c on c.oid = to_regclass(name) \
where pg_relation_size(c.oid) > 1048576 \
and c.relallvisible * current_setting('block_size')::bigint < pg_relation_size(c.oid) * 0.9";

const SELECT_MISSING_INDEXES: &str = "select name from unnest($1::text[]) name left join pg_index i on i.indexrelid = to_regclass(name) where i.indisvalid is not true";

const EMBEDDING_REVISION_STATEMENTS: [&str; 5] = [
    "create table if not exists embedding_revision (singleton boolean primary key default true check (singleton), revision bigint not null default 0)",
    "insert into embedding_revision default values on conflict do nothing",
    "create or replace function raise_embedding_revision() returns trigger language plpgsql as $$ begin \
if tg_op = 'DELETE' then if not exists (select 1 from gone) then return null; end if; end if; \
execute format('update %I.embedding_revision set revision = revision + 1 where xmin <> pg_current_xact_id()::xid', tg_table_schema); \
return null; end $$",
    "create trigger embeddings_written after insert or update of content_hash, model_id, dims, vec, updated_at or truncate on memory_embeddings for each statement execute function raise_embedding_revision()",
    "create trigger embeddings_deleted after delete on memory_embeddings referencing old table as gone for each statement execute function raise_embedding_revision()",
];

const HAS_EMBEDDING_REVISION: &str = "select exists (select 1 from pg_trigger where tgrelid = to_regclass('memory_embeddings') and tgname = 'embeddings_deleted')";

pub const BASELINE_STATEMENTS: [&str; 51] = [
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
    MEMORY_EMBEDDINGS_STATEMENTS[0],
    MEMORY_EMBEDDINGS_STATEMENTS[1],
    RECALL_EVENTS_STATEMENTS[0],
    RECALL_EVENTS_STATEMENTS[1],
    RECALL_EVENTS_STATEMENTS[2],
    RECALL_EVENTS_STATEMENTS[3],
    RECALL_EVENTS_STATEMENTS[4],
    RECALL_EVENTS_STATEMENTS[5],
    RECALL_EVENTS_STATEMENTS[6],
    RECALL_EVENTS_STATEMENTS[7],
    RECALL_EVENTS_STATEMENTS[8],
    RECALL_EVENTS_STATEMENTS[9],
    RECALL_TELEMETRY_STATEMENT,
    NODE_USAGE_COUNTERS_STATEMENT,
    ENTITY_INDEX,
    REVISION_FROM_INDEX,
    REVISION_TO_INDEX,
    NODES_ID_ORDER_INDEX,
    EDGES_ID_ORDER_INDEX,
    EDGES_REVISION_FROM_INDEX,
    EDGES_REVISION_TO_INDEX,
    EMBEDDING_REVISION_STATEMENTS[0],
    EMBEDDING_REVISION_STATEMENTS[1],
    EMBEDDING_REVISION_STATEMENTS[2],
    EMBEDDING_REVISION_STATEMENTS[3],
    EMBEDDING_REVISION_STATEMENTS[4],
];

const IDEMPOTENCY: &str = "create table idempotency (key text primary key, body text not null, created_at timestamptz not null default now())";

async fn run(client: &Client, sql: &str) -> Result<(), StoreError> {
    client.batch_execute(sql).await.map_err(store_error)
}

pub(crate) async fn migrate(client: &Arc<Client>, schema: &str) -> Result<String, StoreError> {
    validate_schema_name(schema)?;
    client
        .execute(ADVISORY_XACT_LOCK, &[&migrate_lock_key(schema)])
        .await
        .map_err(store_error)?;
    run(
        client,
        &format!("create schema if not exists {}", quote_schema(schema)),
    )
    .await?;
    run(client, CREATE_SCHEMA_VERSION_TABLE).await?;
    let rows = client
        .query(SELECT_SCHEMA_VERSION, &[])
        .await
        .map_err(store_error)?;
    if let Some(row) = rows.first() {
        let original: i32 = row.get(0);
        let mut version = original;
        if version == 13 {
            for statement in MEMORY_EMBEDDINGS_STATEMENTS {
                run(client, statement).await?;
            }
            version = 14;
        }
        if version == 14 {
            for statement in RECALL_EVENTS_STATEMENTS {
                run(client, statement).await?;
            }
            version = 15;
        }
        if version == 15 {
            run(client, RECALL_TELEMETRY_STATEMENT).await?;
            version = 16;
        }
        if version == 16 {
            run(client, NODE_USAGE_COUNTERS_STATEMENT).await?;
            version = 17;
        }
        if version != CURRENT_VERSION {
            return Err(StoreError::message(unsupported_version_message(version)));
        }
        if original != CURRENT_VERSION {
            client
                .execute(
                    "update schema_version set version = $1 where singleton",
                    &[&CURRENT_VERSION],
                )
                .await
                .map_err(store_error)?;
        }
        let counted: bool = client
            .query_one(HAS_EMBEDDING_REVISION, &[])
            .await
            .map_err(store_error)?
            .get(0);
        if !counted {
            for statement in EMBEDDING_REVISION_STATEMENTS {
                run(client, statement).await?;
            }
        }
        return Ok(row.get(1));
    }
    let identity = uuid::Uuid::new_v4().to_string();
    for statement in BASELINE_STATEMENTS {
        run(client, statement).await?;
    }
    client
        .execute(INSERT_SCHEMA_VERSION, &[&identity])
        .await
        .map_err(store_error)?;
    Ok(identity)
}

pub(crate) async fn missing_indexes(client: &Client) -> Result<Vec<String>, StoreError> {
    let names: Vec<&str> = LATER_INDEXES.iter().map(|(name, _)| *name).collect();
    Ok(client
        .query(SELECT_MISSING_INDEXES, &[&names])
        .await
        .map_err(store_error)?
        .iter()
        .map(|row| row.get(0))
        .collect())
}

pub(crate) async fn untidy_tables(client: &Client) -> Result<Vec<String>, StoreError> {
    Ok(client
        .query(SELECT_UNTIDY_TABLES, &[&LARGE_TABLES.as_slice()])
        .await
        .map_err(store_error)?
        .iter()
        .map(|row| row.get(0))
        .collect())
}

pub(crate) async fn upkeep_is_due(client: &Client) -> Result<bool, StoreError> {
    Ok(!missing_indexes(client).await?.is_empty() || !untidy_tables(client).await?.is_empty())
}

pub(crate) async fn upkeep(client: &Client, schema: &str) -> Result<bool, StoreError> {
    if !upkeep_is_due(client).await? {
        return Ok(true);
    }
    let key = format!("memory:indexes:{schema}");
    let locked: bool = client
        .query_one(TRY_ADVISORY_LOCK, &[&key])
        .await
        .map_err(store_error)?
        .get(0);
    if !locked {
        return Ok(false);
    }
    let missing = missing_indexes(client).await?;
    for (name, create) in LATER_INDEXES {
        if missing.iter().any(|m| m == name) {
            run(client, &format!("drop index concurrently if exists {name}")).await?;
            run(
                client,
                &create.replacen("create index", "create index concurrently", 1),
            )
            .await?;
        }
    }
    for table in untidy_tables(client).await? {
        run(
            client,
            &format!("alter table {table} set (autovacuum_vacuum_scale_factor = 0.02, autovacuum_vacuum_insert_scale_factor = 0.02)"),
        )
        .await?;
        run(client, &format!("vacuum (analyze) {table}")).await?;
    }
    client
        .execute(ADVISORY_UNLOCK, &[&key])
        .await
        .map_err(store_error)?;
    Ok(true)
}

const SELECT_VECTOR_SCHEMA: &str = "select n.nspname::text from pg_extension e join pg_namespace n on n.oid = e.extnamespace where e.extname = 'vector'";

const PGVECTOR_LOCK_KEY: &str = "memory:pgvector";

const SELECT_VECTOR_AVAILABLE: &str =
    "select exists (select 1 from pg_available_extensions where name = 'vector')";

async fn vector_schema(client: &Client) -> Result<Option<String>, StoreError> {
    Ok(client
        .query_opt(SELECT_VECTOR_SCHEMA, &[])
        .await
        .map_err(store_error)?
        .map(|row| row.get(0)))
}

pub(crate) async fn detect_pgvector(client: &Client) -> Result<Option<String>, StoreError> {
    if let Some(vs) = vector_schema(client).await? {
        return Ok(Some(vs));
    }
    let available: bool = client
        .query_one(SELECT_VECTOR_AVAILABLE, &[])
        .await
        .map_err(store_error)?
        .get(0);
    if !available {
        return Ok(None);
    }
    client
        .execute(ADVISORY_XACT_LOCK, &[&PGVECTOR_LOCK_KEY])
        .await
        .map_err(store_error)?;
    run(client, "savepoint pgvector").await?;
    match client
        .batch_execute("create extension if not exists vector with schema public")
        .await
    {
        Ok(()) => run(client, "release savepoint pgvector").await?,
        Err(e) => {
            run(client, "rollback to savepoint pgvector").await?;
            crate::core::log::warn(
                "store",
                "vector extension is available but cannot be installed; using exact vector scan",
                &[("error", serde_json::Value::String(describe_error(&e)))],
            );
            return Ok(None);
        }
    }
    vector_schema(client).await
}

const HAS_VECTOR_COLUMNS: &str = "select count(*) = 2 from pg_attribute where attrelid = to_regclass('memory_embeddings') and attname in ('emb', 'emb_at') and not attisdropped";

pub(crate) async fn add_vector_columns(client: &Client, vs: &str) -> Result<(), StoreError> {
    let added: bool = client
        .query_one(HAS_VECTOR_COLUMNS, &[])
        .await
        .map_err(store_error)?
        .get(0);
    if added {
        return Ok(());
    }
    let vs = quote_schema(vs);
    run(
        client,
        &format!(
            "alter table memory_embeddings add column if not exists emb {vs}.halfvec, add column if not exists emb_at timestamptz; \
update memory_embeddings set emb = null where {vs}.vector_dims(emb) <> dims"
        ),
    )
    .await
}

const SELECT_RENAMED_SCHEMAS: &str = "select nspname::text from pg_namespace where nspname in ($1, $2) or starts_with(nspname, $3) or starts_with(nspname, $4)";

pub(crate) async fn rename_legacy(client: &Client) -> Result<(), StoreError> {
    for key in [DEFAULT_SCHEMA, LEGACY_SCHEMA] {
        client
            .execute(ADVISORY_XACT_LOCK, &[&migrate_lock_key(key)])
            .await
            .map_err(store_error)?;
    }
    let legacy_prefix = format!("{LEGACY_SCHEMA}_g_");
    let prefix = format!("{DEFAULT_SCHEMA}_g_");
    let names: Vec<String> = client
        .query(
            SELECT_RENAMED_SCHEMAS,
            &[&LEGACY_SCHEMA, &DEFAULT_SCHEMA, &legacy_prefix, &prefix],
        )
        .await
        .map_err(store_error)?
        .iter()
        .map(|row| row.get(0))
        .collect();
    if !names.iter().any(|name| name == LEGACY_SCHEMA) {
        return Ok(());
    }
    if let Some(taken) = names
        .iter()
        .find(|name| *name == DEFAULT_SCHEMA || name.starts_with(&prefix))
    {
        return Err(StoreError::message(format!(
            "PostgreSQL schemas \"{LEGACY_SCHEMA}\" and \"{taken}\" both exist: refusing to rename \"{LEGACY_SCHEMA}\" to \"{DEFAULT_SCHEMA}\"; keep one deployment and drop or rename the other schemas by hand"
        )));
    }
    let mut renames = vec![(LEGACY_SCHEMA.to_owned(), DEFAULT_SCHEMA.to_owned())];
    for name in &names {
        let Some(graph) = name.strip_prefix(&legacy_prefix) else {
            continue;
        };
        let to = graph_schema(DEFAULT_SCHEMA, graph).map_err(|_| {
            StoreError::message(format!(
                "graph \"{graph}\" cannot move from schema \"{name}\" to \"{prefix}{graph}\": a schema name is at most 63 bytes of lowercase letters, digits and underscores; with the previous release, export the graph, delete it, recreate it under a name of at most {} bytes and import the export, then start again",
                63 - prefix.len()
            ))
        })?;
        renames.push((name.clone(), to));
    }
    for (from, to) in &renames {
        client
            .batch_execute(&format!(
                "alter schema {} rename to {}",
                quote_schema(from),
                quote_schema(to)
            ))
            .await
            .map_err(|error| {
                StoreError::message(format!(
                    "cannot rename PostgreSQL schema \"{from}\" to \"{to}\": {}; the database role must own \"{LEGACY_SCHEMA}\" and every \"{legacy_prefix}*\" schema and hold CREATE on the database (as the owner, run `alter schema {from} owner to <role>`), or keep the old layout by adding `?schema={LEGACY_SCHEMA}` to the database URL",
                    describe_error(&error)
                ))
            })?;
    }
    let has_schema_col: bool = client
        .query_one(
            "select exists (select 1 from information_schema.columns where table_schema = $1 and table_name = 'graphs' and column_name = 'schema_name')",
            &[&DEFAULT_SCHEMA],
        )
        .await
        .map_err(store_error)?
        .get(0);
    if has_schema_col {
        let update_sql = format!(
            "update {}.graphs set schema_name = $2 where schema_name = $1",
            quote_schema(DEFAULT_SCHEMA)
        );
        for (from, to) in &renames {
            client
                .execute(&update_sql, &[from, to])
                .await
                .map_err(store_error)?;
        }
    }
    Ok(())
}

const CATALOG_READY_QUERY: &str = "select
  exists(select 1 from information_schema.columns where table_schema = current_schema() and table_name = 'graphs' and column_name = 'is_default')
  and exists(select 1 from information_schema.columns where table_schema = current_schema() and table_name = 'graphs' and column_name = 'schema_name')
  and to_regclass('token_grants') is not null
  and exists(select 1 from pg_indexes where schemaname = current_schema() and indexname = 'graphs_single_default')
  and exists(select 1 from graphs where is_default)";

pub(crate) async fn install_catalog(client: &Client) -> Result<(), StoreError> {
    let ready: bool = client
        .query_one(
            "select to_regclass('graphs') is not null and to_regclass('token_grants') is not null",
            &[],
        )
        .await
        .map_err(store_error)?
        .get(0);
    if ready {
        let complete: bool = client
            .query_one(CATALOG_READY_QUERY, &[])
            .await
            .map_err(store_error)?
            .get(0);
        if complete {
            return Ok(());
        }
    }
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
        assert_eq!(migrate_lock_key(DEFAULT_SCHEMA), "memory:migrate:memory");
    }

    #[test]
    fn a_graph_name_is_a_schema_name_that_fits_under_its_deployment() {
        assert_eq!(
            graph_schema(DEFAULT_SCHEMA, "default").ok().as_deref(),
            Some("memory")
        );
        assert_eq!(
            graph_schema(DEFAULT_SCHEMA, "research_2").ok().as_deref(),
            Some("memory_g_research_2")
        );
        assert!(graph_schema(DEFAULT_SCHEMA, &"a".repeat(54)).is_ok());
        for invalid in [
            "",
            "Research",
            "1st",
            "_x",
            "a-b",
            "a.b",
            "a b",
            "x\"; drop schema memory cascade; --",
            &"a".repeat(55),
        ] {
            let error = graph_schema(DEFAULT_SCHEMA, invalid)
                .err()
                .unwrap_or_else(|| panic!("{invalid:?} must be refused"));
            assert_eq!(error.to_string(), "Invalid graph name");
        }
    }
}
