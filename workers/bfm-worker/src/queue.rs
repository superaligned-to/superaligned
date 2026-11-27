//! PostgreSQL-backed store for the worker's own schema (`bfm_worker`):
//! `ingest_queue`, `ingest_log`, and `signal_buffer`.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_postgres::{Client, NoTls, Row};

use crate::config::schema_name_is_valid;
use crate::schema::{LegacyMigrationReport, migrate, migrate_legacy_queue, quote_schema};

pub const BACKOFF_CAP_MS: i64 = 3_600_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Queued,
    Claimed,
    Done,
    Failed,
}

impl Status {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Claimed => "claimed",
            Self::Done => "done",
            Self::Failed => "failed",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "queued" => Some(Self::Queued),
            "claimed" => Some(Self::Claimed),
            "done" => Some(Self::Done),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewItem {
    pub graph: String,
    pub source: String,
    pub kind: String,
    pub external_id: Option<String>,
    pub at: String,
    pub session: Option<String>,
    pub actor: Option<String>,
    pub payload: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueueItem {
    pub id: i64,
    pub graph: String,
    pub source: String,
    pub kind: String,
    pub external_id: Option<String>,
    pub at: String,
    pub session: Option<String>,
    pub actor: Option<String>,
    pub payload: String,
    pub status: Status,
    pub attempts: i64,
    pub claimed_by: Option<String>,
    pub lease_until_ms: Option<i64>,
    pub not_before_ms: i64,
    pub last_error: Option<String>,
    pub created_ms: i64,
    pub updated_ms: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Enqueued {
    Accepted(i64),
    Duplicate(i64),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct QueueStats {
    pub queued: u64,
    pub claimed: u64,
    pub done: u64,
    pub failed: u64,
    pub oldest_queued_ms: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct IngestLogEntry {
    pub at: String,
    pub graph: String,
    pub session_key: String,
    pub observation_id: String,
    pub stage: String,
    pub role: Option<String>,
    pub batch_id: Option<String>,
    pub verdict: Option<String>,
    pub reason: Option<String>,
    pub payload: Value,
    pub created_ms: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct BufferedTurn {
    pub observation_id: String,
    pub role: String,
    pub content: String,
    pub at: String,
    pub origin_token: String,
    pub origin_principal: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignalBufferRow {
    pub graph: String,
    pub origin_token: String,
    pub session_key: String,
    pub turns: Vec<BufferedTurn>,
    pub last_activity_ms: i64,
    pub updated_ms: i64,
}

pub struct WorkerStore {
    client: Client,
    worker_schema: String,
}

const QUEUE_COLUMNS_Q: &str = "q.id, q.graph, q.source, q.kind, q.external_id, q.at, q.session, q.actor, q.payload, q.status, q.attempts, q.claimed_by, q.lease_until_ms, q.not_before_ms, q.last_error, q.created_ms, q.updated_ms";

fn item_of(row: &Row) -> QueueItem {
    let status: String = row.get(9);
    QueueItem {
        id: row.get(0),
        graph: row.get(1),
        source: row.get(2),
        kind: row.get(3),
        external_id: row.get(4),
        at: row.get(5),
        session: row.get(6),
        actor: row.get(7),
        payload: row.get(8),
        status: Status::parse(&status).unwrap_or(Status::Failed),
        attempts: row.get(10),
        claimed_by: row.get(11),
        lease_until_ms: row.get(12),
        not_before_ms: row.get(13),
        last_error: row.get(14),
        created_ms: row.get(15),
        updated_ms: row.get(16),
    }
}

fn unsigned(n: i64) -> u64 {
    u64::try_from(n).unwrap_or(0)
}

impl WorkerStore {
    /// Connects to PostgreSQL, migrates `worker_schema`, and sets `search_path`
    /// exclusively to `worker_schema` so all worker queries remain isolated from
    /// engine graph tables.
    pub async fn connect(database_url: &str, worker_schema: &str) -> Result<Self, String> {
        if !schema_name_is_valid(worker_schema) {
            return Err(format!("invalid PostgreSQL worker schema: {worker_schema}"));
        }
        let (mut client, connection) = tokio_postgres::connect(database_url, NoTls)
            .await
            .map_err(|e| format!("connect worker postgres: {e}"))?;
        tokio::spawn(async move {
            let _ = connection.await;
        });
        migrate(&mut client, worker_schema).await?;
        let quoted = quote_schema(worker_schema);
        client
            .execute(&format!("set search_path to {quoted}"), &[])
            .await
            .map_err(|e| format!("set worker search_path: {e}"))?;
        Ok(Self {
            client,
            worker_schema: worker_schema.to_owned(),
        })
    }

    #[must_use]
    pub fn worker_schema(&self) -> &str {
        &self.worker_schema
    }

    /// Migrates pre-existing rows from `<engine_schema>.ingest_queue` into this
    /// worker's schema and drains them from the legacy table.
    pub async fn migrate_legacy(
        &mut self,
        engine_schema: &str,
        default_graph: &str,
    ) -> Result<LegacyMigrationReport, String> {
        migrate_legacy_queue(
            &mut self.client,
            engine_schema,
            &self.worker_schema,
            default_graph,
        )
        .await
    }

    pub async fn enqueue(
        &self,
        items: &[NewItem],
        now_ms: i64,
    ) -> Result<Vec<Enqueued>, String> {
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            let inserted = self
                .client
                .query_opt(
                    "insert into ingest_queue(graph, source, kind, external_id, at, session, actor, payload, status, created_ms, updated_ms) \
                     values ($1, $2, $3, $4, $5, $6, $7, $8, 'queued', $9, $9) \
                     on conflict do nothing returning id",
                    &[
                        &item.graph,
                        &item.source,
                        &item.kind,
                        &item.external_id,
                        &item.at,
                        &item.session,
                        &item.actor,
                        &item.payload,
                        &now_ms,
                    ],
                )
                .await
                .map_err(|e| format!("enqueue item: {e}"))?;
            out.push(match inserted {
                Some(row) => Enqueued::Accepted(row.get(0)),
                None => {
                    let row = self
                        .client
                        .query_one(
                            "select id from ingest_queue where graph = $1 and source = $2 and external_id = $3",
                            &[&item.graph, &item.source, &item.external_id],
                        )
                        .await
                        .map_err(|e| format!("lookup duplicate queue item: {e}"))?;
                    Enqueued::Duplicate(row.get(0))
                }
            });
        }
        Ok(out)
    }

    pub async fn claim(
        &self,
        limit: usize,
        worker: &str,
        lease_ms: i64,
        now_ms: i64,
    ) -> Result<Vec<QueueItem>, String> {
        let lease_until = now_ms.saturating_add(lease_ms);
        let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);
        let sql = format!(
            "with picked as (\
                select id from ingest_queue \
                where status = 'queued' and not_before_ms <= $1 \
                order by id asc \
                limit $4 \
                for update skip locked\
            ) \
            update ingest_queue q \
            set status = 'claimed', claimed_by = $2, lease_until_ms = $3, updated_ms = $1 \
            from picked where q.id = picked.id \
            returning {QUEUE_COLUMNS_Q}"
        );
        let rows = self
            .client
            .query(&sql, &[&now_ms, &worker, &lease_until, &limit_i64])
            .await
            .map_err(|e| format!("claim queue items: {e}"))?;
        let mut items: Vec<QueueItem> = rows.iter().map(item_of).collect();
        items.sort_by_key(|item| item.id);
        Ok(items)
    }

    pub async fn complete(&self, ids: &[i64], now_ms: i64) -> Result<u64, String> {
        if ids.is_empty() {
            return Ok(0);
        }
        self.client
            .execute(
                "update ingest_queue set status = 'done', payload = '{}', claimed_by = null, lease_until_ms = null, last_error = null, updated_ms = $2 where id = any($1)",
                &[&ids, &now_ms],
            )
            .await
            .map_err(|e| format!("complete queue items: {e}"))
    }

    /// Marks items as permanently failed (no retries), used for 403 Forbidden / invalid payloads.
    pub async fn fail_permanent(
        &self,
        ids: &[i64],
        error: &str,
        now_ms: i64,
    ) -> Result<u64, String> {
        if ids.is_empty() {
            return Ok(0);
        }
        self.client
            .execute(
                "update ingest_queue set status = 'failed', attempts = attempts + 1, claimed_by = null, lease_until_ms = null, last_error = $2, updated_ms = $3 where id = any($1)",
                &[&ids, &error, &now_ms],
            )
            .await
            .map_err(|e| format!("fail_permanent queue items: {e}"))
    }

    /// Fails items with exponential backoff, transitioning to `failed` once `max_attempts` is reached.
    pub async fn fail(
        &self,
        ids: &[i64],
        error: &str,
        now_ms: i64,
        max_attempts: u32,
        base_ms: i64,
    ) -> Result<(u64, u64), String> {
        if ids.is_empty() {
            return Ok((0, 0));
        }
        let max_i64 = i64::from(max_attempts);
        let failed = self
            .client
            .execute(
                "update ingest_queue set status = 'failed', attempts = attempts + 1, claimed_by = null, lease_until_ms = null, last_error = $2, updated_ms = $3 \
                 where id = any($1) and attempts + 1 >= $4",
                &[&ids, &error, &now_ms, &max_i64],
            )
            .await
            .map_err(|e| format!("mark failed queue items: {e}"))?;
        let retried = self
            .client
            .execute(
                "update ingest_queue set status = 'queued', \
                 not_before_ms = $3 + least($5::bigint, $6::bigint * power(2, least(attempts, 20))::bigint), \
                 attempts = attempts + 1, claimed_by = null, lease_until_ms = null, last_error = $2, updated_ms = $3 \
                 where id = any($1) and status in ('queued', 'claimed') and attempts + 1 < $4",
                &[&ids, &error, &now_ms, &max_i64, &BACKOFF_CAP_MS, &base_ms],
            )
            .await
            .map_err(|e| format!("schedule retry queue items: {e}"))?;
        Ok((retried, failed))
    }

    pub async fn release_expired(&self, now_ms: i64, max_attempts: u32) -> Result<u64, String> {
        let max_i64 = i64::from(max_attempts);
        self.client
            .execute(
                "update ingest_queue \
                 set status = case when attempts + 1 >= $2 then 'failed' else 'queued' end, \
                     attempts = attempts + 1, claimed_by = null, lease_until_ms = null, \
                     last_error = coalesce(last_error, 'worker lease expired'), updated_ms = $1 \
                 where status = 'claimed' and lease_until_ms is not null and lease_until_ms <= $1",
                &[&now_ms, &max_i64],
            )
            .await
            .map_err(|e| format!("release expired leases: {e}"))
    }

    pub async fn prune_done(&self, before_ms: i64) -> Result<u64, String> {
        self.client
            .execute(
                "delete from ingest_queue where status = 'done' and updated_ms < $1",
                &[&before_ms],
            )
            .await
            .map_err(|e| format!("prune done queue items: {e}"))
    }

    pub async fn stats(&self) -> Result<QueueStats, String> {
        let rows = self
            .client
            .query(
                "select status, count(*), min(case when status = 'queued' then created_ms end) \
                 from ingest_queue group by status",
                &[],
            )
            .await
            .map_err(|e| format!("read queue stats: {e}"))?;
        let mut st = QueueStats::default();
        for row in rows {
            let status: String = row.get(0);
            let count = unsigned(row.get(1));
            let oldest: Option<i64> = row.get(2);
            match Status::parse(&status) {
                Some(Status::Queued) => {
                    st.queued = count;
                    st.oldest_queued_ms = oldest;
                }
                Some(Status::Claimed) => st.claimed = count,
                Some(Status::Done) => st.done = count,
                Some(Status::Failed) => st.failed = count,
                None => {}
            }
        }
        Ok(st)
    }

    pub async fn append_log(&self, entry: &IngestLogEntry) -> Result<i64, String> {
        let row = self
            .client
            .query_one(
                "insert into ingest_log(at, graph, session_key, observation_id, stage, role, batch_id, verdict, reason, payload, created_ms) \
                 values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11) returning id",
                &[
                    &entry.at,
                    &entry.graph,
                    &entry.session_key,
                    &entry.observation_id,
                    &entry.stage,
                    &entry.role,
                    &entry.batch_id,
                    &entry.verdict,
                    &entry.reason,
                    &entry.payload,
                    &entry.created_ms,
                ],
            )
            .await
            .map_err(|e| format!("append worker ingest_log: {e}"))?;
        Ok(row.get(0))
    }

    pub async fn list_logs(&self, graph: Option<&str>, limit: usize) -> Result<Vec<IngestLogEntry>, String> {
        let limit_i64 = i64::try_from(limit).unwrap_or(100);
        let rows = self
            .client
            .query(
                "select at, graph, session_key, observation_id, stage, role, batch_id, verdict, reason, payload, created_ms \
                 from ingest_log where ($1::text is null or graph = $1) order by id desc limit $2",
                &[&graph, &limit_i64],
            )
            .await
            .map_err(|e| format!("list worker ingest_log: {e}"))?;
        Ok(rows
            .into_iter()
            .map(|r| IngestLogEntry {
                at: r.get(0),
                graph: r.get(1),
                session_key: r.get(2),
                observation_id: r.get(3),
                stage: r.get(4),
                role: r.get(5),
                batch_id: r.get(6),
                verdict: r.get(7),
                reason: r.get(8),
                payload: r.get(9),
                created_ms: r.get(10),
            })
            .collect())
    }

    pub async fn buffer_push(
        &self,
        graph: &str,
        origin_token: &str,
        session_key: &str,
        turn: &BufferedTurn,
        now_ms: i64,
    ) -> Result<usize, String> {
        let turn_json = serde_json::to_value(turn)
            .map_err(|e| format!("serialize buffered turn: {e}"))?;
        let arr = Value::Array(vec![turn_json]);
        let row = self
            .client
            .query_one(
                "insert into signal_buffer(graph, origin_token, session_key, turns, last_activity_ms, updated_ms) \
                 values ($1, $2, $3, $4, $5, $5) \
                 on conflict (graph, origin_token, session_key) do update \
                 set turns = signal_buffer.turns || excluded.turns, \
                     last_activity_ms = excluded.last_activity_ms, \
                     updated_ms = excluded.updated_ms \
                 returning jsonb_array_length(turns)",
                &[&graph, &origin_token, &session_key, &arr, &now_ms],
            )
            .await
            .map_err(|e| format!("push signal_buffer turn: {e}"))?;
        let len: i32 = row.get(0);
        Ok(usize::try_from(len).unwrap_or(0))
    }

    /// Removes and returns all buffered sessions whose `last_activity_ms <= idle_before_ms`
    /// or whose turn count is `>= min_turns`.
    pub async fn buffer_take_ready(
        &self,
        idle_before_ms: i64,
        min_turns: usize,
    ) -> Result<Vec<SignalBufferRow>, String> {
        let min_i32 = i32::try_from(min_turns).unwrap_or(i32::MAX);
        let rows = self
            .client
            .query(
                "delete from signal_buffer \
                 where last_activity_ms <= $1 or jsonb_array_length(turns) >= $2 \
                 returning graph, origin_token, session_key, turns, last_activity_ms, updated_ms",
                &[&idle_before_ms, &min_i32],
            )
            .await
            .map_err(|e| format!("take ready signal_buffer rows: {e}"))?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let turns_val: Value = row.get(3);
            let turns: Vec<BufferedTurn> = serde_json::from_value(turns_val)
                .map_err(|e| format!("deserialize signal_buffer turns: {e}"))?;
            out.push(SignalBufferRow {
                graph: row.get(0),
                origin_token: row.get(1),
                session_key: row.get(2),
                turns,
                last_activity_ms: row.get(4),
                updated_ms: row.get(5),
            });
        }
        Ok(out)
    }
}
