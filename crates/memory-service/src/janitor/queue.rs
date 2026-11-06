use std::path::Path;

use memory_core::entity_alias::normalize_entity;
use memory_core::js_json::JsonValue;
use memory_core::types::MemoryFile;
use memory_store::jobs::{AnyJobQueue, NewJob};
use memory_store::port::{StorageLike, StoreError};
use memory_store::registry::{job_queue_at, read_state, write_state_file};

fn fingerprint(file: &MemoryFile) -> String {
    let fm = JsonValue::Object(
        file.frontmatter
            .entries()
            .filter(|(k, _)| !matches!(*k, "accessCount" | "lastAccessed" | "recurrence"))
            .map(|(k, v)| (k.to_owned(), v.clone()))
            .collect(),
    );
    crate::governance::hash_of(&format!("{}:{}", fm.to_json_string(), file.content))
}

fn stamp(file: &MemoryFile) -> &str {
    file.frontmatter
        .get("updated")
        .and_then(JsonValue::as_str)
        .or_else(|| file.frontmatter.get("created").and_then(JsonValue::as_str))
        .unwrap_or("")
}

pub fn dirty_jobs(ns: &str, files: &[MemoryFile]) -> Vec<NewJob> {
    let mut jobs = Vec::new();
    for file in files {
        if memory_core::temporal::is_derived(&file.frontmatter) {
            continue;
        }
        let Some(id) = file.frontmatter.id() else {
            continue;
        };
        let payload = serde_json::json!({
            "updated": stamp(file), "hash": fingerprint(file),
            "status": file.frontmatter.get("status").and_then(JsonValue::as_str),
        })
        .to_string();
        jobs.push(NewJob {
            namespace: ns.to_owned(),
            kind: "memory".to_owned(),
            key: id.to_owned(),
            payload: payload.clone(),
        });
        if let Some(name) = file
            .frontmatter
            .get("entityRef")
            .and_then(JsonValue::as_str)
        {
            let raw = name;
            let name = normalize_entity(raw);
            if !name.is_empty() {
                jobs.push(NewJob {
                    namespace: ns.to_owned(),
                    kind: "entity".to_owned(),
                    key: name.clone(),
                    payload: serde_json::json!({"name": raw, "updated": stamp(file), "memory": id,
                        "hash": fingerprint(file)})
                    .to_string(),
                });
            }
        }
    }
    jobs
}

pub async fn enqueue_dirty(data_dir: &Path, ns: &str, files: &[MemoryFile]) {
    let jobs = dirty_jobs(ns, files);
    if let Err(err) = job_queue_at(data_dir).enqueue(&jobs).await {
        eprintln!("memory: janitor enqueue failed for {ns}: {err}");
    }
}

pub async fn backfill<S: StorageLike>(
    storage: &S,
    data_dir: &Path,
    ns: &str,
) -> Result<usize, StoreError> {
    let queue = job_queue_at(data_dir);
    let marker = data_dir
        .join("state")
        .join("janitor")
        .join(format!("revision-{}", crate::governance::hash_of(ns)));
    let revision = storage.memory_revision().await?;
    if matches!(&*queue, AnyJobQueue::Postgres(_))
        && let Some(revision) = &revision
        && read_state(&marker).await?.as_ref() == Some(revision)
    {
        return Ok(0);
    }
    let since = queue.watermark(ns).await?.unwrap_or_default();
    let inserted = match &*queue {
        AnyJobQueue::Postgres(pg) => {
            if since.is_empty() {
                let files = pg.dirty_memories(ns, "").await?;
                let jobs = dirty_jobs(ns, &files);
                let mut n = 0;
                // Bootstrap can contain the whole existing store. Commit small
                // batches so its insert loop cannot hold one long transaction.
                // A failed batch leaves the marker unset; replay is idempotent.
                for batch in jobs.chunks(256) {
                    n += queue.enqueue(batch).await?;
                }
                queue.set_watermark(ns, "bootstrapped").await?;
                n
            } else {
                0
            }
        }
        AnyJobQueue::Local(_) => {
            storage.invalidate_cache();
            let seen_path = data_dir
                .join("state")
                .join("janitor")
                .join(format!("seen-{}.json", crate::governance::hash_of(ns)));
            let prior: std::collections::BTreeMap<String, String> =
                match read_state(&seen_path).await? {
                    Some(raw) => serde_json::from_str(&raw)
                        .map_err(|e| StoreError::message(e.to_string()))?,
                    None => Default::default(),
                };
            let files = storage.read_all_memories(Some(ns)).await?;
            let next: std::collections::BTreeMap<String, String> = files
                .iter()
                .filter_map(|file| {
                    file.frontmatter
                        .id()
                        .map(|id| (id.to_owned(), fingerprint(file)))
                })
                .collect();
            let changed: Vec<_> = files
                .into_iter()
                .filter(|file| {
                    file.frontmatter
                        .id()
                        .is_some_and(|id| prior.get(id) != next.get(id))
                })
                .collect();
            let n = queue.enqueue(&dirty_jobs(ns, &changed)).await?;
            write_state_file(
                &seen_path,
                &serde_json::to_string(&next).map_err(|e| StoreError::message(e.to_string()))?,
            )
            .await?;
            n
        }
    };
    if let Some(revision) = revision {
        write_state_file(&marker, &revision).await?;
    }
    Ok(inserted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use memory_core::types::{MemoryCategory, MemoryFrontmatter, MemoryWrite};
    use memory_store::filesystem::FS_STORAGE_FACTORY;
    use memory_store::port::StorageFactory;

    #[tokio::test]
    async fn local_backfill_catches_equal_timestamp_imports_and_lease_updates() {
        let dir = crate::test_support::temp_dir("memory-dirty-backfill-");
        let storage = FS_STORAGE_FACTORY.create(dir.path());
        let fm = MemoryFrontmatter::new(
            "imported",
            MemoryCategory::Fact,
            "2000-01-01T00:00:00.000Z",
            "2000-01-01T00:00:00.000Z",
            "fixture",
            "team",
        );
        storage
            .write_memory(MemoryWrite {
                frontmatter: fm.clone(),
                content: "before".to_owned(),
            })
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        backfill(&storage, dir.path(), "team")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let queue = job_queue_at(dir.path());
        let first = queue
            .claim("team", &["memory"], 1, 60_000, 3)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(first.len(), 1);
        storage
            .write_memory(MemoryWrite {
                frontmatter: fm,
                content: "after, same timestamp".to_owned(),
            })
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        backfill(&storage, dir.path(), "team")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        queue
            .complete(&first[0])
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            queue.count("team").await.unwrap_or_else(|e| panic!("{e}")),
            1
        );
        let changed = queue
            .claim("team", &["memory"], 1, 60_000, 3)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_ne!(changed[0].payload, first[0].payload);
        queue
            .complete(&changed[0])
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            backfill(&storage, dir.path(), "team")
                .await
                .unwrap_or_else(|e| panic!("{e}")),
            0
        );
    }

    #[test]
    fn entity_payload_keeps_raw_spelling_while_the_key_is_normalized() {
        let mut fm = MemoryFrontmatter::new(
            "one",
            MemoryCategory::Fact,
            "2026-01-01T00:00:00.000Z",
            "2026-01-01T00:00:00.000Z",
            "fixture",
            "team",
        );
        fm.set("entityRef", JsonValue::String("Project:Foo".to_owned()));
        let file = MemoryFile {
            locator: "unused".to_owned(),
            frontmatter: fm,
            content: "fact".to_owned(),
        };
        let jobs = dirty_jobs("team", &[file]);
        let entity = jobs
            .iter()
            .find(|j| j.kind == "entity")
            .unwrap_or_else(|| panic!("entity job missing"));
        assert_eq!(entity.key, "project:foo");
        let payload: serde_json::Value =
            serde_json::from_str(&entity.payload).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(payload["name"], "Project:Foo");
    }
}
