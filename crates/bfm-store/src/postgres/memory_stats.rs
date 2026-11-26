use super::*;

const LOCK_RECORDS: &str = "select id, type, properties::text, content, valid_at, invalid_at, provenance::text from nodes \
where id = any($1) and revision_to is null and content is not null order by id collate \"C\" for update";

const BUMP_ACCESS: &str = "with bumps as (select * from unnest($1::text[], $2::bigint[]) as b(id, n)), \
old as (select node_id, access_count, last_accessed from node_counters where node_id = any($1)), \
new as (insert into node_counters(node_id, access_count, last_accessed) select id, n, $3::text from bumps \
on conflict (node_id) do update set access_count = coalesce(node_counters.access_count, 0) + excluded.access_count, \
last_accessed = greatest(coalesce(node_counters.last_accessed, ''), excluded.last_accessed) \
returning node_id, access_count, last_accessed, recurrence_count, first_seen, last_seen) \
select new.*, old.access_count, old.last_accessed from new left join old on old.node_id = new.node_id";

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
            let mut nodes = std::collections::BTreeMap::new();
            for row in &locked {
                let node = record::node_of(row)?;
                nodes.insert(node.id.clone(), node);
            }
            let found: Vec<&String> = nodes.keys().collect();
            let increments: Vec<i64> = found.iter().map(|id| multiplicities[*id]).collect();
            let rows = client
                .query(BUMP_ACCESS, &[&found, &increments, &at_iso])
                .await
                .map_err(store_error)?;
            let mut namespaces = std::collections::BTreeMap::<
                String,
                Vec<(MemoryFrontmatter, MemoryFrontmatter)>,
            >::new();
            for row in &rows {
                let Some(node) = nodes.remove(row.get::<_, &str>(0)) else {
                    continue;
                };
                let counters = record::Counters::of(row, 1);
                let held = record::Counters {
                    access_count: row.get(6),
                    last_accessed: row.get(7),
                    ..counters.clone()
                };
                let before = record::frontmatter(node, &held);
                let mut after = before.clone();
                counters.apply(&mut after);
                namespaces
                    .entry(crate::stats::key(namespace_of(&after)))
                    .or_default()
                    .push((before, after));
            }
            let now = crate::stats::now_ms();
            for (key, changes) in namespaces {
                self.lock(&format!("state:{key}")).await?;
                let rows = client
                    .query("select body from documents where key=$1", &[&key])
                    .await
                    .map_err(store_error)?;
                let Some(row) = rows.first() else {
                    continue;
                };
                let bytes: Vec<u8> = row.get(0);
                let raw = std::str::from_utf8(&bytes)
                    .map_err(|err| StoreError::message(err.to_string()))?;
                let mut stats = crate::stats::decode(raw)?;
                for (before, after) in &changes {
                    stats.apply_access(before, after, now);
                }
                let body = crate::stats::encode(&stats)?.into_bytes();
                client
                    .execute(INSERT_DOCUMENT, &[&key, &body])
                    .await
                    .map_err(store_error)?;
            }
            Ok(())
        })
        .await
    }

    pub(super) async fn record_recurrence(&self, id: &str, at_iso: &str) -> Result<(), StoreError> {
        self.work_client()
            .await?
            .client()
            .execute(BUMP_RECURRENCE, &[&id, &at_iso])
            .await
            .map_err(store_error)?;
        Ok(())
    }

    pub(super) async fn lock_stats_namespaces(
        &self,
        first: &str,
        second: &str,
    ) -> Result<(), StoreError> {
        let mut keys = [crate::stats::key(first), crate::stats::key(second)];
        keys.sort();
        for key in keys {
            self.lock(&format!("state:{key}")).await?;
        }
        Ok(())
    }

    pub(super) async fn stats_delta(
        &self,
        before: Option<&MemoryFile>,
        after: Option<&MemoryFile>,
    ) -> Result<(), StoreError> {
        let ns = after
            .or(before)
            .map_or("", |file| namespace_of(&file.frontmatter));
        let key = crate::stats::key(ns);
        self.lock(&format!("state:{key}")).await?;
        let client = self.active_client()?;
        let rows = client
            .query("select body from documents where key = $1", &[&key])
            .await
            .map_err(store_error)?;
        let Some(row) = rows.first() else {
            return Ok(());
        };
        let bytes: Vec<u8> = row.get(0);
        let raw =
            std::str::from_utf8(&bytes).map_err(|err| StoreError::message(err.to_string()))?;
        let mut stats = crate::stats::decode(raw)?;
        stats.apply(before, after, crate::stats::now_ms());
        let body = crate::stats::encode(&stats)?.into_bytes();
        client
            .execute(INSERT_DOCUMENT, &[&key, &body])
            .await
            .map_err(store_error)?;
        Ok(())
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

    pub(super) async fn read_memory_stats(
        &self,
        namespace: &str,
    ) -> Result<Option<bfm_core::stats::MemoryStats>, StoreError> {
        let key = crate::stats::key(namespace);
        let rows = self
            .backend
            .work_client()
            .await?
            .client()
            .query("select body from documents where key = $1", &[&key])
            .await
            .map_err(store_error)?;
        rows.first()
            .map(|row| {
                let bytes: Vec<u8> = row.get(0);
                let raw = std::str::from_utf8(&bytes)
                    .map_err(|err| StoreError::message(err.to_string()))?;
                crate::stats::decode(raw)
            })
            .transpose()
    }

    pub(super) async fn write_memory_stats(
        &self,
        namespace: &str,
        stats: &bfm_core::stats::MemoryStats,
    ) -> Result<(), StoreError> {
        let key = crate::stats::key(namespace);
        let body = crate::stats::encode(stats)?.into_bytes();
        let lock_key = key.clone();
        self.backend
            .mutate_state(&lock_key, |client| async move {
                client
                    .execute(INSERT_DOCUMENT, &[&key, &body])
                    .await
                    .map_err(store_error)?;
                Ok(())
            })
            .await
    }

    pub(super) async fn rebuild_memory_stats(
        &self,
        namespace: &str,
        now: f64,
    ) -> Result<bfm_core::stats::MemoryStats, StoreError> {
        let key = crate::stats::key(namespace);
        self.backend
            .transaction_result(|| async {
                self.backend.lock(&format!("state:{key}")).await?;
                let files = self.read_all_memories(Some(namespace)).await?;
                let row = bfm_core::stats::MemoryStats::rebuild(&files, now);
                let body = crate::stats::encode(&row)?.into_bytes();
                self.backend
                    .active_client()?
                    .execute(INSERT_DOCUMENT, &[&key, &body])
                    .await
                    .map_err(store_error)?;
                Ok(row)
            })
            .await
    }
}
