use super::*;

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
}

impl PostgresStorage {
    pub(super) async fn current_stats_memory_ids(
        &self,
        namespace: &str,
        ids: &[String],
        now_ms: f64,
    ) -> Result<Vec<String>, StoreError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let files = self
            .backend
            .records(
                " and properties->>'namespace' = $1 and id = any($2)",
                &[&namespace, &ids],
            )
            .await?;
        Ok(files
            .iter()
            .filter(|file| bfm_core::temporal::is_current(&file.frontmatter, now_ms))
            .filter_map(|file| file.frontmatter.id().map(str::to_owned))
            .collect())
    }
}
