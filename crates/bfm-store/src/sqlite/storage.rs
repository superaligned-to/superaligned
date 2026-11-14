use std::path::{Path, PathBuf};
use std::sync::Arc;

use rusqlite::{OptionalExtension as _, Row, Transaction};

use bfm_core::graph::build::GraphFacts;
use bfm_core::js_json::JsonValue;
use bfm_core::js_text::js_trim;
use bfm_core::types::{MemoryFile, MemoryFrontmatter, MemoryWrite};

use super::{Bump, Db};
use crate::port::{MemoryPatch, StorageLike, StoreError};
use crate::postgres::{decode_uri_component, encode_uri_component};

const EPOCH_ISO: &str = "1970-01-01T00:00:00.000Z";

const COLUMNS: &str = "select id, namespace, frontmatter, content from memories";

const RECORD_ACCESS: &str = "update memories set frontmatter = json_set(frontmatter,
  '$.accessCount', coalesce(json_extract(frontmatter, '$.accessCount'), 0) + 1,
  '$.lastAccessed', max(coalesce(json_extract(frontmatter, '$.lastAccessed'), ''), ?2))
  where id = ?1";

const RECORD_ACCESS_N: &str = "update memories set frontmatter = json_set(frontmatter,
  '$.accessCount', coalesce(json_extract(frontmatter, '$.accessCount'), 0) + ?3,
  '$.lastAccessed', max(coalesce(json_extract(frontmatter, '$.lastAccessed'), ''), ?2))
  where id = ?1 returning frontmatter";

const RECORD_RECURRENCE: &str = "update memories set frontmatter = json_set(frontmatter,
  '$.recurrence', json_object(
    'count', coalesce(json_extract(frontmatter, '$.recurrence.count'), 0) + 1,
    'firstSeen', coalesce(json_extract(frontmatter, '$.recurrence.firstSeen'), ?2),
    'lastSeen', max(coalesce(json_extract(frontmatter, '$.recurrence.lastSeen'), ''), ?2)))
  where id = ?1";

const MEMORY: Bump = Bump {
    projection: true,
    vectors: false,
    changed: None,
};

const COUNTERS: Bump = Bump {
    projection: false,
    vectors: false,
    changed: None,
};

/// The `StorageLike` half. Locators are `sqlite:<identity>:<url-encoded id>`,
/// the PostgreSQL shape with its own scheme.
#[derive(Clone)]
pub struct SqliteStorage {
    db: Arc<Db>,
}

struct RawRow {
    id: String,
    namespace: String,
    frontmatter: String,
    content: String,
}

fn raw(row: &Row<'_>) -> rusqlite::Result<RawRow> {
    Ok(RawRow {
        id: row.get(0)?,
        namespace: row.get(1)?,
        frontmatter: row.get(2)?,
        content: row.get(3)?,
    })
}

fn frontmatter_json(fm: &MemoryFrontmatter) -> String {
    JsonValue::Object(
        fm.entries()
            .map(|(k, v)| (k.to_owned(), v.clone()))
            .collect(),
    )
    .to_json_string()
}

pub(super) fn frontmatter_from_json(text: &str) -> Result<MemoryFrontmatter, StoreError> {
    match JsonValue::from_json_str(text).map_err(|err| StoreError::message(err.to_string()))? {
        JsonValue::Object(entries) => Ok(MemoryFrontmatter::from_entries(entries)),
        _ => Err(StoreError::message(
            "SQLite storage row frontmatter is not an object",
        )),
    }
}

fn select_for(tx: &Transaction<'_>, id: &str) -> Result<Option<RawRow>, StoreError> {
    Ok(tx
        .query_row(&format!("{COLUMNS} where id = ?1"), [id], raw)
        .optional()?)
}

fn metric_file(row: RawRow) -> Result<MemoryFile, StoreError> {
    Ok(MemoryFile {
        locator: String::new(),
        frontmatter: frontmatter_from_json(&row.frontmatter)?,
        content: row.content,
    })
}

fn stats_delta(
    tx: &Transaction<'_>,
    before: Option<&MemoryFile>,
    after: Option<&MemoryFile>,
) -> Result<(), StoreError> {
    let ns = after
        .or(before)
        .and_then(|file| file.frontmatter.get("namespace"))
        .and_then(JsonValue::as_str)
        .unwrap_or_default();
    let key = crate::stats::key(ns);
    let raw: Option<String> = tx
        .query_row(
            "select cast(body as text) from documents where key = ?1",
            [&key],
            |row| row.get(0),
        )
        .optional()?;
    let Some(raw) = raw else {
        return Ok(());
    };
    let mut stats = crate::stats::decode(&raw)?;
    stats.apply(before, after, crate::stats::now_ms());
    tx.execute(
        "update documents set body = ?2 where key = ?1",
        (&key, crate::stats::encode(&stats)?),
    )?;
    Ok(())
}

impl SqliteStorage {
    pub(crate) fn new(db: Arc<Db>) -> Self {
        Self { db }
    }

    fn locator_for(&self, id: &str) -> String {
        format!("sqlite:{}:{}", self.db.identity, encode_uri_component(id))
    }

    fn id_for(&self, locator: &Path) -> Result<String, StoreError> {
        let locator = locator.to_string_lossy();
        let prefix = format!("sqlite:{}:", self.db.identity);
        let invalid = || StoreError::message("Invalid SQLite memory locator");
        let rest = locator.strip_prefix(&prefix).ok_or_else(|| {
            StoreError::message("Memory locator does not belong to this SQLite store")
        })?;
        let id = decode_uri_component(rest).map_err(|_| invalid())?;
        if id.is_empty() || self.locator_for(&id) != locator {
            return Err(invalid());
        }
        Ok(id)
    }

    fn file(&self, row: RawRow) -> Result<MemoryFile, StoreError> {
        Ok(MemoryFile {
            locator: self.locator_for(&row.id),
            frontmatter: frontmatter_from_json(&row.frontmatter)?,
            content: row.content,
        })
    }

    async fn read_id(&self, id: &str) -> Result<Option<MemoryFile>, StoreError> {
        let id = id.to_owned();
        let row = self
            .db
            .call(move |conn| {
                Ok(conn
                    .query_row(&format!("{COLUMNS} where id = ?1"), [&id], raw)
                    .optional()?)
            })
            .await?;
        row.map(|r| self.file(r)).transpose()
    }

    async fn bump(&self, sql: &'static str, id: &str, at_iso: &str) -> Result<(), StoreError> {
        let (id, at) = (id.to_owned(), at_iso.to_owned());
        self.db
            .mutate(move |tx| {
                let before = select_for(tx, &id)?.map(metric_file).transpose()?;
                let n = tx.execute(sql, (&id, &at))?;
                let after = select_for(tx, &id)?.map(metric_file).transpose()?;
                stats_delta(tx, before.as_ref(), after.as_ref())?;
                Ok(((), (n > 0).then_some(COUNTERS)))
            })
            .await
    }
}

impl StorageLike for SqliteStorage {
    async fn with_memory_locks<T, F, Fut>(&self, _ids: &[String], work: F) -> T
    where
        T: Send,
        F: FnOnce() -> Fut + Send,
        Fut: std::future::Future<Output = T> + Send,
    {
        self.db.with_memory_lock(work).await
    }

    async fn ensure_directories(&self) -> Result<(), StoreError> {
        self.db
            .call(|conn| Ok(conn.query_row("select 1", [], |_| Ok(()))?))
            .await
    }

    async fn write_memory(&self, write: MemoryWrite) -> Result<PathBuf, StoreError> {
        let required = || StoreError::message("Memory id and namespace are required");
        let id = write
            .frontmatter
            .id()
            .filter(|id| !id.is_empty())
            .ok_or_else(required)?
            .to_owned();
        let ns = write
            .frontmatter
            .get("namespace")
            .and_then(JsonValue::as_str)
            .filter(|ns| !ns.is_empty())
            .ok_or_else(required)?
            .to_owned();
        let fm = frontmatter_json(&write.frontmatter);
        let content = js_trim(&write.content).to_owned();
        let locator = self.locator_for(&id);
        self.db
            .mutate(move |tx| {
                let before = select_for(tx, &id)?.map(metric_file).transpose()?;
                let n = tx.execute(
                    "insert into memories(id, namespace, frontmatter, content) values (?1, ?2, ?3, ?4) \
                     on conflict(id) do update set frontmatter = excluded.frontmatter, \
                     content = excluded.content where memories.namespace = excluded.namespace",
                    (&id, &ns, &fm, &content),
                )?;
                if n == 0 {
                    return Err(StoreError::message(
                        "Memory id already belongs to another namespace",
                    ));
                }
                let after = select_for(tx, &id)?.map(metric_file).transpose()?;
                stats_delta(tx, before.as_ref(), after.as_ref())?;
                if let Some(after) = &after {
                    super::graph::put(tx, after)?;
                }
                Ok(((), Some(MEMORY.of(&id))))
            })
            .await?;
        Ok(PathBuf::from(locator))
    }

    async fn get_memory_by_id(
        &self,
        id: &str,
        namespace: Option<&str>,
    ) -> Result<Option<MemoryFile>, StoreError> {
        let memory = self.read_id(id).await?;
        Ok(match namespace {
            None => memory,
            Some(ns) => memory.filter(|file| {
                file.frontmatter
                    .get("namespace")
                    .and_then(JsonValue::as_str)
                    == Some(ns)
            }),
        })
    }

    async fn read_memory_by_locator(
        &self,
        locator: &Path,
    ) -> Result<Option<MemoryFile>, StoreError> {
        let id = self.id_for(locator)?;
        self.read_id(&id).await
    }

    async fn read_all_memories(
        &self,
        namespace: Option<&str>,
    ) -> Result<Vec<MemoryFile>, StoreError> {
        let ns = namespace.map(str::to_owned);
        let rows = self
            .db
            .call(move |conn| {
                let rows = match &ns {
                    None => conn
                        .prepare(&format!("{COLUMNS} order by id"))?
                        .query_map([], raw)?
                        .collect::<Result<Vec<_>, _>>()?,
                    Some(ns) => conn
                        .prepare(&format!("{COLUMNS} where namespace = ?1 order by id"))?
                        .query_map([ns], raw)?
                        .collect::<Result<Vec<_>, _>>()?,
                };
                Ok(rows)
            })
            .await?;
        rows.into_iter().map(|r| self.file(r)).collect()
    }

    async fn graph_facts(
        &self,
        namespaces: &[String],
    ) -> Result<Option<Vec<GraphFacts>>, StoreError> {
        let namespaces = namespaces.to_vec();
        self.db
            .call(move |conn| super::graph::read(conn, "namespace", &namespaces))
            .await
            .map(Some)
    }

    async fn graph_facts_by_ids(
        &self,
        ids: &[String],
    ) -> Result<Option<Vec<GraphFacts>>, StoreError> {
        let ids = ids.to_vec();
        self.db
            .call(move |conn| super::graph::read(conn, "id", &ids))
            .await
            .map(Some)
    }

    async fn update_memory(
        &self,
        id: &str,
        patch: &MemoryPatch,
        clear: &[&str],
    ) -> Result<Option<MemoryFile>, StoreError> {
        let id = id.to_owned();
        let patch = patch.clone();
        let clear: Vec<String> = clear.iter().map(|f| (*f).to_owned()).collect();
        let locator = self.locator_for(&id);
        self.db
            .mutate(move |tx| {
                let Some(row) = select_for(tx, &id)? else {
                    return Ok((None, None));
                };
                if let Some(patched) = patch.get("namespace")
                    && patched.as_str() != Some(row.namespace.as_str())
                {
                    return Err(StoreError::message("Cannot change a memory namespace"));
                }
                let before = MemoryFile {
                    locator: locator.clone(),
                    frontmatter: frontmatter_from_json(&row.frontmatter)?,
                    content: row.content.clone(),
                };
                let mut merged = frontmatter_from_json(&row.frontmatter)?;
                for (k, v) in patch.entries() {
                    merged.set(k, v.clone());
                }
                merged.set("id", id.clone());
                merged.set("namespace", row.namespace.clone());
                let updated = patch
                    .get("updated")
                    .cloned()
                    .unwrap_or_else(|| JsonValue::from(EPOCH_ISO));
                merged.set("updated", updated);
                for field in &clear {
                    if field == "id" || field == "namespace" {
                        return Err(StoreError::message("Cannot clear memory identity"));
                    }
                    merged.remove(field);
                }
                tx.execute(
                    "update memories set frontmatter = ?2 where id = ?1",
                    (&id, frontmatter_json(&merged)),
                )?;
                let file = MemoryFile {
                    locator,
                    frontmatter: merged,
                    content: row.content,
                };
                stats_delta(tx, Some(&before), Some(&file))?;
                super::graph::put(tx, &file)?;
                Ok((Some(file), Some(MEMORY.of(&id))))
            })
            .await
    }

    async fn record_access(&self, id: &str, at_iso: &str) -> Result<(), StoreError> {
        self.bump(RECORD_ACCESS, id, at_iso).await
    }

    async fn record_access_many(&self, ids: &[String], at_iso: &str) -> Result<(), StoreError> {
        if ids.is_empty() {
            return Ok(());
        }
        let mut bumps = std::collections::BTreeMap::<String, i64>::new();
        for id in ids {
            *bumps.entry(id.clone()).or_default() += 1;
        }
        let at = at_iso.to_owned();
        self.db
            .mutate(move |tx| {
                let mut namespaces = std::collections::BTreeMap::<
                    String,
                    Vec<(MemoryFrontmatter, MemoryFrontmatter)>,
                >::new();
                for (id, n) in &bumps {
                    let row: Option<(String, String)> = tx
                        .query_row(
                            "select namespace, frontmatter from memories where id = ?1",
                            [id],
                            |r| Ok((r.get(0)?, r.get(1)?)),
                        )
                        .optional()?;
                    let Some((ns, before)) = row else { continue };
                    let after: String =
                        tx.query_row(RECORD_ACCESS_N, (id, &at, n), |r| r.get(0))?;
                    namespaces.entry(ns).or_default().push((
                        frontmatter_from_json(&before)?,
                        frontmatter_from_json(&after)?,
                    ));
                }
                let bumped = !namespaces.is_empty();
                for (ns, changes) in namespaces {
                    let key = crate::stats::key(&ns);
                    let raw: Option<String> = tx
                        .query_row(
                            "select cast(body as text) from documents where key = ?1",
                            [&key],
                            |row| row.get(0),
                        )
                        .optional()?;
                    let Some(raw) = raw else { continue };
                    let mut stats = crate::stats::decode(&raw)?;
                    let now = crate::stats::now_ms();
                    for (before, after) in &changes {
                        stats.apply_access(before, after, now);
                    }
                    tx.execute(
                        "update documents set body = ?2 where key = ?1",
                        (&key, crate::stats::encode(&stats)?),
                    )?;
                }
                Ok(((), bumped.then_some(COUNTERS)))
            })
            .await
    }

    async fn record_recurrence(&self, id: &str, at_iso: &str) -> Result<(), StoreError> {
        self.bump(RECORD_RECURRENCE, id, at_iso).await
    }

    async fn remove_memory_file(&self, locator: &Path) -> Result<(), StoreError> {
        let id = self.id_for(locator)?;
        self.db
            .mutate(move |tx| {
                let before = select_for(tx, &id)?.map(metric_file).transpose()?;
                let n = tx.execute("delete from memories where id = ?1", [&id])?;
                stats_delta(tx, before.as_ref(), None)?;
                Ok(((), (n > 0).then(|| MEMORY.of(&id))))
            })
            .await
    }

    async fn invalidate_memory(&self, _id: &str) -> Result<(), StoreError> {
        Ok(())
    }

    fn invalidate_cache(&self) {}

    async fn move_memory(
        &self,
        src: &MemoryFile,
        write: MemoryWrite,
    ) -> Result<Option<MemoryFile>, StoreError> {
        let identity = || StoreError::message("Invalid memory move identity");
        let id = self.id_for(Path::new(&src.locator))?;
        let ns = write
            .frontmatter
            .get("namespace")
            .and_then(JsonValue::as_str)
            .filter(|ns| !ns.is_empty())
            .ok_or_else(identity)?
            .to_owned();
        if src.frontmatter.id() != Some(id.as_str()) || write.frontmatter.id() != Some(id.as_str())
        {
            return Err(identity());
        }
        let src = src.clone();
        let this = self.clone();
        self.db
            .mutate(move |tx| {
                let Some(row) = select_for(tx, &id)? else {
                    return Err(StoreError::message("Memory no longer exists"));
                };
                if row.namespace == ns {
                    return Ok((Some(this.file(row)?), None));
                }
                let src_ns = src.frontmatter.get("namespace").and_then(JsonValue::as_str);
                let cur_ns = row.namespace.clone();
                let cur = this.file(row)?;
                if Some(cur_ns.as_str()) != src_ns
                    || cur.content != src.content
                    || !cur.frontmatter.same_ignoring_use(&src.frontmatter)
                {
                    return Err(StoreError::message(
                        "Memory changed before promotion; retry the request",
                    ));
                }
                let content = js_trim(&write.content).to_owned();
                tx.execute(
                    "update memories set namespace = ?2, frontmatter = ?3, content = ?4 where id = ?1",
                    (&id, &ns, frontmatter_json(&write.frontmatter), &content),
                )?;
                let file = MemoryFile {
                    locator: this.locator_for(&id),
                    frontmatter: write.frontmatter,
                    content,
                };
                stats_delta(tx, Some(&cur), None)?;
                stats_delta(tx, None, Some(&file))?;
                super::graph::put(tx, &file)?;
                Ok((Some(file), Some(MEMORY.of(&id))))
            })
            .await
    }

    async fn current_memory_ids(
        &self,
        namespace: &str,
        ids: &[String],
        now_ms: f64,
    ) -> Result<Vec<String>, StoreError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let ns = namespace.to_owned();
        let ids = serde_json::to_string(ids).map_err(|err| StoreError::message(err.to_string()))?;
        self.db
            .call(move |conn| {
                let rows = conn
                    .prepare(&format!(
                        "{COLUMNS} where namespace=?1 and id in(select value from json_each(?2))"
                    ))?
                    .query_map((&ns, &ids), raw)?
                    .collect::<Result<Vec<_>, _>>()?;
                let mut current = Vec::new();
                for row in rows {
                    let file = metric_file(row)?;
                    if bfm_core::temporal::is_current(&file.frontmatter, now_ms)
                        && let Some(id) = file.frontmatter.id()
                    {
                        current.push(id.to_owned());
                    }
                }
                Ok(current)
            })
            .await
    }

    async fn read_stats(
        &self,
        namespace: &str,
    ) -> Result<Option<bfm_core::stats::MemoryStats>, StoreError> {
        let key = crate::stats::key(namespace);
        let raw: Option<String> = self
            .db
            .call(move |conn| {
                Ok(conn
                    .query_row(
                        "select cast(body as text) from documents where key = ?1",
                        [&key],
                        |row| row.get(0),
                    )
                    .optional()?)
            })
            .await?;
        raw.map(|raw| crate::stats::decode(&raw)).transpose()
    }

    async fn write_stats(
        &self,
        namespace: &str,
        row: &bfm_core::stats::MemoryStats,
    ) -> Result<(), StoreError> {
        let key = crate::stats::key(namespace);
        let body = crate::stats::encode(row)?;
        self.db.mutate(move |tx| {
            tx.execute("insert into documents(key, body) values (?1, ?2) on conflict(key) do update set body = excluded.body", (&key, &body))?;
            Ok(((), Some(COUNTERS)))
        }).await
    }

    async fn rebuild_stats(
        &self,
        namespace: &str,
        now: f64,
    ) -> Result<bfm_core::stats::MemoryStats, StoreError> {
        let namespace = namespace.to_owned();
        self.db.mutate(move |tx| {
            let files = tx.prepare(&format!("{COLUMNS} where namespace = ?1 order by id"))?.query_map([&namespace], raw)?.collect::<Result<Vec<_>, _>>()?.into_iter().map(metric_file).collect::<Result<Vec<_>, _>>()?;
            let row = bfm_core::stats::MemoryStats::rebuild(&files, now);
            let key = crate::stats::key(&namespace);
            tx.execute("insert into documents(key,body) values (?1,?2) on conflict(key) do update set body = excluded.body", (&key, crate::stats::encode(&row)?))?;
            Ok((row, Some(COUNTERS)))
        }).await
    }

    async fn memory_revision(&self) -> Result<Option<String>, StoreError> {
        self.db.counter("projection_revision").await.map(Some)
    }

    fn memory_changes(&self, from: &str, to: &str) -> Option<Vec<String>> {
        self.db.changes.since(from, to)
    }

    async fn schema_version(&self) -> Result<Option<(i64, i64)>, StoreError> {
        let v = self
            .db
            .call(|conn| {
                Ok(conn.query_row(
                    "select version from schema_version where singleton = 1",
                    [],
                    |row| row.get::<_, i64>(0),
                )?)
            })
            .await?;
        Ok(Some((v, super::schema::VERSION)))
    }
}
