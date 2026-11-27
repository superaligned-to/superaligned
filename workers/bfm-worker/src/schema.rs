//! Worker-owned PostgreSQL schema (`bfm_worker` by default) and migration
//! from pre-existing engine-schema `ingest_queue` tables.

use tokio_postgres::Client;

use crate::config::schema_name_is_valid;

pub const WORKER_SCHEMA_VERSION: i32 = 1;

#[must_use]
pub fn quote_schema(schema: &str) -> String {
    format!("\"{schema}\"")
}

/// Validates and creates the worker schema (`schema_version`, `ingest_queue`,
/// `ingest_log`, `signal_buffer`) idempotently under an advisory transaction lock.
pub async fn migrate(client: &mut Client, worker_schema: &str) -> Result<(), String> {
    if !schema_name_is_valid(worker_schema) {
        return Err(format!("invalid PostgreSQL worker schema: {worker_schema}"));
    }
    let tx = client
        .transaction()
        .await
        .map_err(|e| format!("begin worker schema migration: {e}"))?;
    let lock_key = format!("bfm:worker:migrate:{worker_schema}");
    tx.execute(
        "select pg_advisory_xact_lock(hashtextextended($1, 0))",
        &[&lock_key],
    )
    .await
    .map_err(|e| format!("acquire worker migration lock: {e}"))?;

    let quoted = quote_schema(worker_schema);
    tx.execute(&format!("create schema if not exists {quoted}"), &[])
        .await
        .map_err(|e| format!("create worker schema {worker_schema}: {e}"))?;
    tx.execute(&format!("set local search_path to {quoted}"), &[])
        .await
        .map_err(|e| format!("set search_path to {worker_schema}: {e}"))?;

    let statements = [
        "create table if not exists schema_version (\
            singleton boolean primary key default true check (singleton), \
            version integer not null, \
            updated_at timestamptz not null default now()\
        )",
        "create table if not exists ingest_queue (\
            id bigint generated always as identity primary key, \
            graph text not null default 'default', \
            source text not null, \
            kind text not null, \
            external_id text, \
            at text not null, \
            session text, \
            actor text, \
            payload text not null, \
            status text not null default 'queued', \
            attempts bigint not null default 0, \
            claimed_by text, \
            lease_until_ms bigint, \
            not_before_ms bigint not null default 0, \
            last_error text, \
            created_ms bigint not null, \
            updated_ms bigint not null, \
            legacy_id bigint\
        )",
        "create unique index if not exists ingest_queue_external \
            on ingest_queue(graph, source, external_id) where external_id is not null",
        "create unique index if not exists ingest_queue_legacy_id \
            on ingest_queue(legacy_id) where legacy_id is not null",
        "create index if not exists ingest_queue_claim \
            on ingest_queue(status, graph, id)",
        "create index if not exists ingest_queue_session \
            on ingest_queue(graph, session, status)",
        "create table if not exists ingest_log (\
            id bigint generated always as identity primary key, \
            at text not null, \
            graph text not null default 'default', \
            session_key text not null default '', \
            observation_id text not null default '', \
            stage text not null, \
            role text, \
            batch_id text, \
            verdict text, \
            reason text, \
            payload jsonb not null default '{}'::jsonb, \
            created_ms bigint not null\
        )",
        "create index if not exists ingest_log_graph_created \
            on ingest_log(graph, created_ms desc)",
        "create index if not exists ingest_log_session \
            on ingest_log(graph, session_key, id desc)",
        "create table if not exists signal_buffer (\
            graph text not null default 'default', \
            origin_token text not null default '', \
            session_key text not null, \
            turns jsonb not null default '[]'::jsonb, \
            last_activity_ms bigint not null, \
            updated_ms bigint not null, \
            primary key (graph, origin_token, session_key)\
        )",
        "create index if not exists signal_buffer_activity \
            on signal_buffer(last_activity_ms asc)",
    ];

    for sql in statements {
        tx.execute(sql, &[])
            .await
            .map_err(|e| format!("worker schema DDL failed: {e}"))?;
    }

    tx.execute(
        "insert into schema_version(singleton, version) values (true, $1) \
         on conflict (singleton) do update set version = greatest(schema_version.version, excluded.version), updated_at = now()",
        &[&WORKER_SCHEMA_VERSION],
    )
    .await
    .map_err(|e| format!("record worker schema_version: {e}"))?;

    tx.commit()
        .await
        .map_err(|e| format!("commit worker schema migration: {e}"))?;
    Ok(())
}

/// Summary of rows migrated from a pre-existing engine `<engine_schema>.ingest_queue`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LegacyMigrationReport {
    pub copied: u64,
    pub drained: u64,
}

/// Copies any non-done rows (queued, claimed, failed) from `<engine_schema>.ingest_queue`
/// into `<worker_schema>.ingest_queue` and deletes the migrated rows from the legacy
/// table so no queued work is lost across the move and rows are not processed twice.
///
/// Safe to call repeatedly: if `<engine_schema>.ingest_queue` does not exist, returns
/// zeros without error. Deduplicates by `legacy_id` and `(graph, source, external_id)`.
pub async fn migrate_legacy_queue(
    client: &mut Client,
    engine_schema: &str,
    worker_schema: &str,
    default_graph: &str,
) -> Result<LegacyMigrationReport, String> {
    if !schema_name_is_valid(engine_schema) || !schema_name_is_valid(worker_schema) {
        return Err("invalid PostgreSQL schema name for legacy queue migration".to_owned());
    }
    if engine_schema == worker_schema {
        return Ok(LegacyMigrationReport::default());
    }

    let exists: bool = client
        .query_one(
            "select exists (\
                select 1 from information_schema.tables \
                where table_schema = $1 and table_name = 'ingest_queue'\
            )",
            &[&engine_schema],
        )
        .await
        .map_err(|e| format!("check legacy ingest_queue existence: {e}"))?
        .get(0);
    if !exists {
        return Ok(LegacyMigrationReport::default());
    }

    let has_namespace: bool = client
        .query_one(
            "select exists (\
                select 1 from information_schema.columns \
                where table_schema = $1 and table_name = 'ingest_queue' and column_name = 'namespace'\
            )",
            &[&engine_schema],
        )
        .await
        .map_err(|e| format!("check legacy ingest_queue columns: {e}"))?
        .get(0);

    let tx = client
        .transaction()
        .await
        .map_err(|e| format!("begin legacy queue migration: {e}"))?;
    let lock_key = format!("bfm:worker:legacy:{engine_schema}:{worker_schema}");
    tx.execute(
        "select pg_advisory_xact_lock(hashtextextended($1, 0))",
        &[&lock_key],
    )
    .await
    .map_err(|e| format!("acquire legacy migration lock: {e}"))?;

    let eng = quote_schema(engine_schema);
    let wrk = quote_schema(worker_schema);
    let graph_expr = if has_namespace {
        "coalesce(nullif(q.namespace, ''), $1)"
    } else {
        "$1"
    };

    // Release any stale claimed rows back to queued on copy so the new worker can claim them.
    let copy_sql = format!(
        "insert into {wrk}.ingest_queue (\
            graph, source, kind, external_id, at, session, actor, payload, \
            status, attempts, claimed_by, lease_until_ms, not_before_ms, \
            last_error, created_ms, updated_ms, legacy_id\
        ) \
        select \
            {graph_expr}, q.source, q.kind, q.external_id, q.at, q.session, q.actor, q.payload, \
            case when q.status = 'claimed' then 'queued' else q.status end, \
            q.attempts, null, null, q.not_before_ms, \
            q.last_error, q.created_ms, q.updated_ms, q.id \
        from {eng}.ingest_queue q \
        where q.status in ('queued', 'claimed', 'failed') \
        order by q.id asc \
        on conflict do nothing"
    );
    let copied = tx
        .execute(&copy_sql, &[&default_graph])
        .await
        .map_err(|e| format!("copy legacy ingest_queue rows: {e}"))?;

    // Drain migrated rows from the legacy engine table so they are owned solely by bfm_worker.
    let drain_sql = format!(
        "delete from {eng}.ingest_queue q \
         where q.status in ('queued', 'claimed', 'failed') \
           and (exists (select 1 from {wrk}.ingest_queue w where w.legacy_id = q.id) \
                or (q.external_id is not null and exists (\
                    select 1 from {wrk}.ingest_queue w \
                    where w.graph = {graph_expr} and w.source = q.source and w.external_id = q.external_id\
                )))"
    );
    let drained = tx
        .execute(&drain_sql, &[&default_graph])
        .await
        .map_err(|e| format!("drain migrated legacy ingest_queue rows: {e}"))?;

    tx.commit()
        .await
        .map_err(|e| format!("commit legacy queue migration: {e}"))?;

    Ok(LegacyMigrationReport { copied, drained })
}
