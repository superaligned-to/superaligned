use std::collections::BTreeMap;

use super::*;
use crate::store::port::{RecallEventRecord, StoredRecallEvent};

const LOCK_RECORDS: &str = "select id from nodes \
where id = any($1) and revision_to is null and content is not null order by id collate \"C\" for update";

const BUMP_ACCESS: &str = "with bumps as (select * from unnest($1::text[], $2::bigint[]) as b(id, n)) \
insert into node_counters(node_id, access_count, last_accessed) select id, n, $3::text from bumps \
on conflict (node_id) do update set access_count = coalesce(node_counters.access_count, 0) + excluded.access_count, \
last_accessed = greatest(coalesce(node_counters.last_accessed, ''), excluded.last_accessed)";

const BUMP_RECURRENCE: &str = "insert into node_counters(node_id, recurrence_count, first_seen, last_seen) \
select id, 1, $2::text, $2::text from nodes where id = $1 and revision_to is null and content is not null for update \
on conflict (node_id) do update set recurrence_count = coalesce(node_counters.recurrence_count, 0) + 1, \
first_seen = coalesce(node_counters.first_seen, excluded.first_seen), \
last_seen = greatest(coalesce(node_counters.last_seen, ''), excluded.last_seen)";

const INSERT_RECALL_EVENT: &str = "insert into recall_events(at, actor, agent, session_key, workspace, memory_ids, playbook_ids) \
values (coalesce(nullif($1, '')::timestamptz, now()), $2, $3, $4, $5, $6, $7)";

const PRUNE_RECALL_EVENTS: &str = "delete from recall_events where at < $1::text::timestamptz";

const PLAYBOOK_RECALL_AGENTS: &str = "select pb_id, array_agg(distinct btrim(re.agent) order by btrim(re.agent)) \
from recall_events re \
cross join lateral unnest(re.playbook_ids) as pb_id \
where cardinality(re.playbook_ids) > 0 and re.playbook_ids && $1 and pb_id = any($1) \
and re.agent is not null and btrim(re.agent) <> '' \
group by pb_id";

const RECALL_EVENTS_SINCE: &str = "select id, to_char(at at time zone 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"'), \
actor, agent, session_key, workspace, memory_ids, playbook_ids \
from recall_events where at >= $1::text::timestamptz order by at desc, id desc";

const RECALL_EVENTS_SINCE_WS: &str = "select id, to_char(at at time zone 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"'), \
actor, agent, session_key, workspace, memory_ids, playbook_ids \
from recall_events where at >= $1::text::timestamptz and lower(btrim(coalesce(workspace, ''))) = lower(btrim($2)) \
order by at desc, id desc";

impl Backend {
    pub(super) async fn record_access_batch(
        &self,
        ids: &[String],
        at_iso: &str,
    ) -> Result<(), StoreError> {
        if ids.is_empty() {
            return Ok(());
        }
        let mut multiplicities = std::collections::BTreeMap::<String, i64>::new();
        for id in ids {
            *multiplicities.entry(id.clone()).or_default() += 1;
        }
        let ids: Vec<&String> = multiplicities.keys().collect();
        self.transaction_result(|| async {
            let client = self.active_client()?;
            let locked = client
                .query(LOCK_RECORDS, &[&ids])
                .await
                .map_err(store_error)?;
            let found: Vec<String> = locked.iter().map(|r| r.get::<_, String>(0)).collect();
            let increments: Vec<i64> = found.iter().map(|id| multiplicities[id]).collect();
            client
                .execute(BUMP_ACCESS, &[&found, &increments, &at_iso])
                .await
                .map_err(store_error)?;
            Ok(())
        })
        .await
    }

    pub(super) async fn record_recurrence(&self, id: &str, at_iso: &str) -> Result<(), StoreError> {
        self.transaction_result(|| async {
            self.active_client()?
                .execute(BUMP_RECURRENCE, &[&id, &at_iso])
                .await
                .map_err(store_error)?;
            Ok(())
        })
        .await
    }

    pub(super) async fn record_recall_event(
        &self,
        event: &RecallEventRecord,
    ) -> Result<(), StoreError> {
        self.transaction_result(|| async {
            self.active_client()?
                .execute(
                    INSERT_RECALL_EVENT,
                    &[
                        &event.at_iso,
                        &event.actor,
                        &event.agent,
                        &event.session_key,
                        &event.workspace,
                        &event.memory_ids,
                        &event.playbook_ids,
                    ],
                )
                .await
                .map_err(store_error)?;
            Ok(())
        })
        .await
    }

    pub(super) async fn prune_recall_events(
        &self,
        older_than_iso: &str,
    ) -> Result<u64, StoreError> {
        self.transaction_result(|| async {
            self.active_client()?
                .execute(PRUNE_RECALL_EVENTS, &[&older_than_iso])
                .await
                .map_err(store_error)
        })
        .await
    }

    pub(super) async fn playbook_recall_agents(
        &self,
        playbook_ids: &[String],
    ) -> Result<BTreeMap<String, Vec<String>>, StoreError> {
        if playbook_ids.is_empty() {
            return Ok(BTreeMap::new());
        }
        let rows = self
            .work_client()
            .await?
            .client()
            .query(PLAYBOOK_RECALL_AGENTS, &[&playbook_ids])
            .await
            .map_err(store_error)?;
        Ok(rows
            .iter()
            .map(|row| (row.get::<_, String>(0), row.get::<_, Vec<String>>(1)))
            .collect())
    }

    pub(super) async fn recall_events_since(
        &self,
        since_iso: &str,
        workspace: Option<&str>,
    ) -> Result<Vec<StoredRecallEvent>, StoreError> {
        let client = self.work_client().await?;
        let trimmed_ws = workspace.map(str::trim).filter(|s| !s.is_empty());
        let rows = match trimmed_ws {
            Some(ws) => {
                client
                    .client()
                    .query(RECALL_EVENTS_SINCE_WS, &[&since_iso, &ws])
                    .await
            }
            None => {
                client
                    .client()
                    .query(RECALL_EVENTS_SINCE, &[&since_iso])
                    .await
            }
        }
        .map_err(store_error)?;
        Ok(rows
            .iter()
            .map(|row| StoredRecallEvent {
                id: row.get(0),
                at: row.get(1),
                actor: row.get(2),
                agent: row.get(3),
                session_key: row.get(4),
                workspace: row.get(5),
                memory_ids: row.get(6),
                playbook_ids: row.get(7),
            })
            .collect())
    }
}
