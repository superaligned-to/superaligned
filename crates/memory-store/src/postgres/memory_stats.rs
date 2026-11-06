use super::*;

pub(super) const RECORD_RECURRENCE_SQL: &str =
    "update memories set frontmatter = frontmatter || jsonb_build_object(
  'recurrence', jsonb_build_object(
    'count', coalesce((frontmatter->'recurrence'->>'count')::bigint, 0) + 1,
    'firstSeen', coalesce(frontmatter->'recurrence'->>'firstSeen', $2::text),
    'lastSeen', greatest(coalesce(frontmatter->'recurrence'->>'lastSeen', ''), $2::text))),
  version = gen_random_uuid() where id = $1";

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
        let ids: Vec<_> = multiplicities.keys().cloned().collect();
        self.transaction_result(|| async {
            let client = self.active_client()?;
            let rows = client.query(
                "select id,namespace,frontmatter::text,content from memories where id=any($1) order by id collate \"C\" for update",
                &[&ids],
            ).await.map_err(store_error)?;
            if rows.is_empty() { return Ok(()); }
            let before = rows.iter().map(|row| self.file_from_row(row)).collect::<Result<Vec<_>, _>>()?;
            let locked_ids: Vec<_> = before.iter().filter_map(|file| file.frontmatter.id().map(str::to_owned)).collect();
            let increments: Vec<_> = locked_ids.iter().map(|id| multiplicities[id]).collect();
            let rows = client.query(
                "with bumps as (select * from unnest($1::text[], $2::bigint[]) as changes(id,n))
                 update memories as m set frontmatter=m.frontmatter || jsonb_build_object(
                   'accessCount', coalesce((m.frontmatter->>'accessCount')::bigint,0)+bumps.n,
                   'lastAccessed', greatest(coalesce(m.frontmatter->>'lastAccessed',''),$3::text)),
                   version=gen_random_uuid()
                 from bumps where m.id=bumps.id returning m.id,m.namespace,m.frontmatter::text,m.content",
                &[&locked_ids,&increments,&at_iso],
            ).await.map_err(store_error)?;
            let after = rows.iter().map(|row| self.file_from_row(row)).collect::<Result<Vec<_>, _>>()?;
            let before_by_id: std::collections::BTreeMap<_, _> = before.iter().filter_map(|file| file.frontmatter.id().map(|id| (id,file))).collect();
            let mut namespaces = std::collections::BTreeMap::<String, Vec<(&MemoryFile,&MemoryFile)>>::new();
            for file in &after {
                if let Some(old) = file.frontmatter.id().and_then(|id| before_by_id.get(id)) {
                    let namespace = file.frontmatter.get("namespace").and_then(JsonValue::as_str).unwrap_or_default();
                    namespaces.entry(crate::stats::key(namespace)).or_default().push((old,file));
                }
            }
            let now = crate::stats::now_ms();
            for (key, changes) in namespaces {
                self.lock(&format!("state:{key}")).await?;
                let rows = client.query("select body from documents where key=$1", &[&key]).await.map_err(store_error)?;
                let Some(row) = rows.first() else { continue; };
                let bytes: Vec<u8> = row.get(0);
                let raw = std::str::from_utf8(&bytes).map_err(|err| StoreError::message(err.to_string()))?;
                let mut stats = crate::stats::decode(raw)?;
                for (old, new) in changes { stats.apply(Some(old),Some(new),now); }
                let body = crate::stats::encode(&stats)?.into_bytes();
                client.execute(INSERT_DOCUMENT, &[&key,&body]).await.map_err(store_error)?;
            }
            self.mark_dirty(false);
            Ok(())
        }).await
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

    pub(super) async fn bump_counter(
        &self,
        statement: &str,
        id: &str,
        at_iso: &str,
        projection: bool,
    ) -> Result<(), StoreError> {
        self.transaction_result(|| async {
            let client = self.active_client()?;
            let locked = client
                .query(SELECT_ROW_FOR_UPDATE, &[&id])
                .await
                .map_err(store_error)?;
            let before = locked
                .first()
                .map(|row| self.file_from_row(row))
                .transpose()?;
            let updated = client
                .execute(statement, &[&id, &at_iso])
                .await
                .map_err(store_error)?;
            if updated > 0 {
                let after = self.read_id(id).await?;
                self.stats_delta(before.as_ref(), after.as_ref()).await?;
                self.mark_dirty(projection);
            }
            Ok(())
        })
        .await
    }

    pub(super) async fn stats_delta(
        &self,
        before: Option<&MemoryFile>,
        after: Option<&MemoryFile>,
    ) -> Result<(), StoreError> {
        let ns = after
            .or(before)
            .and_then(|file| file.frontmatter.get("namespace"))
            .and_then(JsonValue::as_str)
            .unwrap_or_default();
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
        let rows = self
            .backend
            .work_client()
            .await?
            .client()
            .query(
                "select id,frontmatter::text from memories where namespace=$1 and id=any($2)",
                &[&namespace, &ids],
            )
            .await
            .map_err(store_error)?;
        let mut current = Vec::new();
        for row in rows {
            let fm = frontmatter_from_json(&row.get::<_, String>(1))?;
            if memory_core::temporal::is_current(&fm, now_ms) {
                current.push(row.get(0));
            }
        }
        Ok(current)
    }

    pub(super) async fn read_memory_stats(
        &self,
        namespace: &str,
    ) -> Result<Option<memory_core::stats::MemoryStats>, StoreError> {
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
        stats: &memory_core::stats::MemoryStats,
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
    ) -> Result<memory_core::stats::MemoryStats, StoreError> {
        let key = crate::stats::key(namespace);
        self.backend
            .transaction_result(|| async {
                self.backend.lock(&format!("state:{key}")).await?;
                let files = self.read_all_memories(Some(namespace)).await?;
                let row = memory_core::stats::MemoryStats::rebuild(&files, now);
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
