use std::collections::BTreeMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::port::StoreError;
use crate::postgres_jobs::PgJobs;
use crate::registry::AnyStateStore;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NewJob {
    pub namespace: String,
    pub kind: String,
    pub key: String,
    pub payload: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum JobStatus {
    Queued,
    Leased,
    Failed,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Job {
    pub id: String,
    pub namespace: String,
    pub kind: String,
    pub key: String,
    pub payload: String,
    pub status: JobStatus,
    pub lease_until: i64,
    pub lease: String,
    pub attempts: i32,
    pub revision: i64,
    pub created_at: i64,
}

pub enum AnyJobQueue {
    Postgres(PgJobs),
    Local(LocalJobs),
}

pub struct LocalJobs {
    store: Arc<AnyStateStore>,
    key: String,
}

#[derive(Default, Serialize, Deserialize)]
struct LocalState {
    jobs: Vec<Job>,
    watermarks: BTreeMap<String, String>,
}

pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

impl LocalJobs {
    pub fn new(store: Arc<AnyStateStore>, key: String) -> Self {
        Self { store, key }
    }

    async fn update<T: Send>(
        &self,
        change: impl FnOnce(&mut LocalState) -> T + Send,
    ) -> Result<T, StoreError> {
        self.store
            .with_lock(&self.key, || async {
                let mut state = match self.store.read(&self.key).await? {
                    Some(raw) => serde_json::from_str(&raw)
                        .map_err(|e| StoreError::message(format!("invalid janitor queue: {e}")))?,
                    None => LocalState::default(),
                };
                let out = change(&mut state);
                let raw = serde_json::to_string(&state)
                    .map_err(|e| StoreError::message(e.to_string()))?;
                self.store.write(&self.key, &raw).await?;
                Ok(out)
            })
            .await
    }
}

impl AnyJobQueue {
    pub async fn initialize(&self) -> Result<(), StoreError> {
        match self {
            Self::Postgres(pg) => pg.ensure().await,
            Self::Local(_) => Ok(()),
        }
    }

    pub async fn enqueue(&self, jobs: &[NewJob]) -> Result<usize, StoreError> {
        match self {
            Self::Postgres(pg) => pg.enqueue(jobs).await,
            Self::Local(local) => {
                local
                    .update(|s| {
                        let mut inserted = 0;
                        for new in jobs {
                            if let Some(job) = s.jobs.iter_mut().find(|job| {
                                job.namespace == new.namespace
                                    && job.kind == new.kind
                                    && job.key == new.key
                            }) {
                                if job.payload != new.payload {
                                    job.payload.clone_from(&new.payload);
                                    job.revision += 1;
                                    job.attempts = 0;
                                    if job.status != JobStatus::Leased {
                                        job.status = JobStatus::Queued;
                                    }
                                }
                                continue;
                            }
                            s.jobs.push(Job {
                                id: uuid::Uuid::new_v4().to_string(),
                                namespace: new.namespace.clone(),
                                kind: new.kind.clone(),
                                key: new.key.clone(),
                                payload: new.payload.clone(),
                                status: JobStatus::Queued,
                                lease_until: 0,
                                lease: String::new(),
                                attempts: 0,
                                revision: 1,
                                created_at: now_ms(),
                            });
                            inserted += 1;
                        }
                        inserted
                    })
                    .await
            }
        }
    }

    pub async fn claim(
        &self,
        namespace: &str,
        kinds: &[&str],
        limit: usize,
        lease_ms: i64,
        max_attempts: i32,
    ) -> Result<Vec<Job>, StoreError> {
        if limit == 0 || lease_ms <= 0 || max_attempts <= 0 {
            return Ok(Vec::new());
        }
        match self {
            Self::Postgres(pg) => {
                pg.claim(namespace, kinds, limit, lease_ms, max_attempts)
                    .await
            }
            Self::Local(local) => {
                local
                    .update(|s| {
                        let now = now_ms();
                        let mut out = Vec::new();
                        for job in &mut s.jobs {
                            if job.namespace != namespace || !kinds.contains(&job.kind.as_str()) {
                                continue;
                            }
                            let expired = job.status == JobStatus::Leased && job.lease_until <= now;
                            if expired && job.attempts >= max_attempts {
                                job.status = JobStatus::Failed;
                            }
                            if out.len() >= limit
                                || job.status == JobStatus::Failed
                                || (job.status == JobStatus::Leased && !expired)
                            {
                                continue;
                            }
                            job.status = JobStatus::Leased;
                            job.lease = uuid::Uuid::new_v4().to_string();
                            job.lease_until = now.saturating_add(lease_ms);
                            job.attempts += 1;
                            out.push(job.clone());
                        }
                        out
                    })
                    .await
            }
        }
    }

    pub async fn complete(&self, claimed: &Job) -> Result<bool, StoreError> {
        match self {
            Self::Postgres(pg) => pg.complete(claimed).await,
            Self::Local(local) => {
                local
                    .update(|s| {
                        let Some(idx) = s.jobs.iter().position(|j| {
                            j.id == claimed.id
                                && j.status == JobStatus::Leased
                                && j.lease == claimed.lease
                        }) else {
                            return false;
                        };
                        if s.jobs[idx].revision == claimed.revision {
                            s.jobs.remove(idx);
                        } else {
                            let job = &mut s.jobs[idx];
                            job.status = JobStatus::Queued;
                            job.attempts = 0;
                            job.lease.clear();
                            job.lease_until = 0;
                        }
                        true
                    })
                    .await
            }
        }
    }

    pub async fn release(&self, claimed: &Job, max_attempts: i32) -> Result<(), StoreError> {
        match self {
            Self::Postgres(pg) => pg.release(claimed, max_attempts).await,
            Self::Local(local) => {
                local
                    .update(|s| {
                        if let Some(job) = s.jobs.iter_mut().find(|j| {
                            j.id == claimed.id
                                && j.status == JobStatus::Leased
                                && j.lease == claimed.lease
                        }) {
                            let changed = job.revision != claimed.revision;
                            job.status = if !changed && job.attempts >= max_attempts {
                                JobStatus::Failed
                            } else {
                                JobStatus::Queued
                            };
                            if changed {
                                job.attempts = 0;
                            }
                            job.lease.clear();
                            job.lease_until = 0;
                        }
                    })
                    .await
            }
        }
    }

    pub async fn renew(&self, claimed: &Job, lease_ms: i64) -> Result<bool, StoreError> {
        match self {
            Self::Postgres(pg) => pg.renew(claimed, lease_ms).await,
            Self::Local(local) => {
                local
                    .update(|s| {
                        if let Some(job) = s.jobs.iter_mut().find(|j| {
                            j.id == claimed.id
                                && j.status == JobStatus::Leased
                                && j.lease == claimed.lease
                        }) {
                            job.lease_until = now_ms().saturating_add(lease_ms);
                            true
                        } else {
                            false
                        }
                    })
                    .await
            }
        }
    }

    pub async fn defer(&self, claimed: &Job) -> Result<(), StoreError> {
        match self {
            Self::Postgres(pg) => pg.defer(claimed).await,
            Self::Local(local) => {
                local
                    .update(|s| {
                        if let Some(job) = s.jobs.iter_mut().find(|j| {
                            j.id == claimed.id
                                && j.status == JobStatus::Leased
                                && j.lease == claimed.lease
                        }) {
                            job.status = JobStatus::Queued;
                            job.attempts = job.attempts.saturating_sub(1);
                            job.lease.clear();
                            job.lease_until = 0;
                        }
                    })
                    .await
            }
        }
    }

    pub async fn count(&self, namespace: &str) -> Result<usize, StoreError> {
        match self {
            Self::Postgres(pg) => pg.count(namespace).await,
            Self::Local(local) => {
                local
                    .update(|s| {
                        s.jobs
                            .iter()
                            .filter(|j| j.namespace == namespace && j.status != JobStatus::Failed)
                            .count()
                    })
                    .await
            }
        }
    }

    pub async fn watermark(&self, namespace: &str) -> Result<Option<String>, StoreError> {
        match self {
            Self::Postgres(pg) => pg.watermark(namespace).await,
            Self::Local(local) => local.update(|s| s.watermarks.get(namespace).cloned()).await,
        }
    }

    pub async fn set_watermark(&self, namespace: &str, stamp: &str) -> Result<(), StoreError> {
        match self {
            Self::Postgres(pg) => pg.set_watermark(namespace, stamp).await,
            Self::Local(local) => {
                local
                    .update(|s| {
                        let held = s.watermarks.entry(namespace.to_owned()).or_default();
                        if stamp > held.as_str() {
                            *held = stamp.to_owned();
                        }
                    })
                    .await
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn job(ns: &str, key: &str, value: i32) -> NewJob {
        NewJob {
            namespace: ns.to_owned(),
            kind: "memory".to_owned(),
            key: key.to_owned(),
            payload: format!("{{\"value\":{value}}}"),
        }
    }

    pub(crate) async fn conformance(queue: Arc<AnyJobQueue>) {
        let mut tasks = Vec::new();
        for _ in 0..16 {
            let queue = Arc::clone(&queue);
            tasks.push(tokio::spawn(async move {
                queue
                    .enqueue(&[job("team", "one", 1)])
                    .await
                    .unwrap_or_else(|e| panic!("{e}"));
            }));
        }
        for task in tasks {
            task.await.unwrap_or_else(|e| panic!("{e}"));
        }
        assert_eq!(
            queue.count("team").await.unwrap_or_else(|e| panic!("{e}")),
            1
        );
        queue
            .enqueue(&[job("private", "other", 1)])
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let first = queue
            .claim("team", &["memory"], 5, 1, 3)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].attempts, 1);
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        let reclaimed = queue
            .claim("team", &["memory"], 1, 60_000, 3)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(reclaimed.len(), 1);
        assert_eq!(reclaimed[0].id, first[0].id);
        assert_ne!(reclaimed[0].lease, first[0].lease);
        assert_eq!(reclaimed[0].attempts, 2);
        assert!(
            !queue
                .complete(&first[0])
                .await
                .unwrap_or_else(|e| panic!("{e}"))
        );
        queue
            .enqueue(&[job("team", "one", 2)])
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(
            queue
                .complete(&reclaimed[0])
                .await
                .unwrap_or_else(|e| panic!("{e}"))
        );
        assert_eq!(
            queue.count("team").await.unwrap_or_else(|e| panic!("{e}")),
            1,
            "newer revision must survive completion"
        );
        let changed = queue
            .claim("team", &["memory"], 1, 60_000, 3)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let payload: serde_json::Value =
            serde_json::from_str(&changed[0].payload).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(payload["value"], 2);
        assert_eq!(changed[0].attempts, 1);
        queue
            .complete(&changed[0])
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            queue.count("team").await.unwrap_or_else(|e| panic!("{e}")),
            0
        );
        assert_eq!(
            queue
                .count("private")
                .await
                .unwrap_or_else(|e| panic!("{e}")),
            1
        );
        queue
            .enqueue(&[job("failed", "one", 1)])
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let last = queue
            .claim("failed", &["memory"], 1, 1, 1)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(last.len(), 1);
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        assert!(
            queue
                .claim("failed", &["memory"], 1, 60_000, 1)
                .await
                .unwrap_or_else(|e| panic!("{e}"))
                .is_empty()
        );
        assert_eq!(
            queue
                .count("failed")
                .await
                .unwrap_or_else(|e| panic!("{e}")),
            0
        );
        queue
            .enqueue(&[job("deferrals", "one", 1)])
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        for _ in 0..5 {
            let claim = queue
                .claim("deferrals", &["memory"], 1, 60_000, 3)
                .await
                .unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(
                claim.len(),
                1,
                "budget deferrals must not consume retry attempts"
            );
            queue
                .defer(&claim[0])
                .await
                .unwrap_or_else(|e| panic!("{e}"));
        }
        let claim = queue
            .claim("deferrals", &["memory"], 1, 60_000, 3)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        queue
            .complete(&claim[0])
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        queue
            .set_watermark("team", "2026-10-20T00:00:00.000Z")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        queue
            .set_watermark("team", "2026-10-19T00:00:00.000Z")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            queue
                .watermark("team")
                .await
                .unwrap_or_else(|e| panic!("{e}"))
                .as_deref(),
            Some("2026-10-20T00:00:00.000Z")
        );
        assert!(
            queue
                .watermark("absent")
                .await
                .unwrap_or_else(|e| panic!("{e}"))
                .is_none()
        );
        let ten: Vec<_> = (0..10).map(|i| job("claims", &i.to_string(), i)).collect();
        queue.enqueue(&ten).await.unwrap_or_else(|e| panic!("{e}"));
        let (a, b) = tokio::join!(
            queue.claim("claims", &["memory"], 5, 60_000, 3),
            queue.claim("claims", &["memory"], 5, 60_000, 3)
        );
        let (a, b) = (
            a.unwrap_or_else(|e| panic!("{e}")),
            b.unwrap_or_else(|e| panic!("{e}")),
        );
        assert_eq!(a.len() + b.len(), 10);
        assert!(a.iter().all(|j| !b.iter().any(|other| j.id == other.id)));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn filesystem_queue_is_leased_idempotent_and_revision_safe() {
        let dir = crate::tests_support::temp_dir("nevermem-jobs-");
        let state = Arc::new(AnyStateStore::Filesystem(
            crate::filesystem::FilesystemStateStore::new(dir.path()),
        ));
        conformance(Arc::new(AnyJobQueue::Local(LocalJobs::new(
            state,
            "jobs.json".to_owned(),
        ))))
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn sqlite_queue_is_leased_idempotent_and_revision_safe() {
        let dir = crate::tests_support::temp_dir("nevermem-jobs-sqlite-");
        let store = crate::sqlite::open_sqlite(&dir.path().join("test.sqlite"))
            .unwrap_or_else(|e| panic!("{e}"));
        let state = Arc::new(AnyStateStore::Sqlite(store.state()));
        conformance(Arc::new(AnyJobQueue::Local(LocalJobs::new(
            state,
            "jobs.json".to_owned(),
        ))))
        .await;
    }
}
