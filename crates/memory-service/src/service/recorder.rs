use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use memory_store::port::StorageLike;
use tokio::sync::{mpsc, oneshot};

use crate::recall_journal::{RecallJournalEntry, append_recall_entry, recall_dropped_path_for};

const QUEUE: usize = 1024;

pub struct Served {
    pub ids: Vec<String>,
    pub at: String,
    pub entry: RecallJournalEntry,
}

enum Job {
    Served(Box<Served>),
    Flush(oneshot::Sender<()>),
}

/// Records what a recall served after the caller has its answer: access
/// counts first, then the journal line, one job at a time in arrival order.
/// A failure or a full queue costs the record, never the answer.
pub struct Recorder {
    tx: mpsc::Sender<Job>,
    data_dir: PathBuf,
}

impl Recorder {
    pub fn spawn<S: StorageLike + 'static>(storage: Arc<S>, data_dir: PathBuf) -> Self {
        let (tx, mut rx) = mpsc::channel::<Job>(QUEUE);
        let dir = data_dir.clone();
        tokio::spawn(async move {
            while let Some(job) = rx.recv().await {
                match job {
                    Job::Served(s) => {
                        if let Err(err) = storage.record_access_many(&s.ids, &s.at).await {
                            eprintln!("memory: could not record recall access error={err}");
                        }
                        append_recall_entry(&dir, &s.entry).await;
                    }
                    Job::Flush(done) => {
                        let _ = done.send(());
                    }
                }
            }
        });
        Self { tx, data_dir }
    }

    pub fn record(&self, served: Served) {
        let Err(err) = self.tx.try_send(Job::Served(Box::new(served))) else {
            return;
        };
        let (mpsc::error::TrySendError::Full(job) | mpsc::error::TrySendError::Closed(job)) = err;
        if let Job::Served(s) = job {
            let target = recall_dropped_path_for(&self.data_dir, &s.entry.namespace);
            let namespace = s.entry.namespace.clone();
            tokio::spawn(async move {
                let _ = crate::ingest_queue::record_dropped(&target, "recall journal", &namespace)
                    .await;
            });
        }
    }

    /// Waits until everything queued before the call is recorded, or the
    /// deadline passes. True when the queue drained in time.
    pub async fn drain(&self, deadline: Duration) -> bool {
        let (done, wait) = oneshot::channel();
        tokio::time::timeout(deadline, async {
            if self.tx.send(Job::Flush(done)).await.is_err() {
                return;
            }
            let _ = wait.await;
        })
        .await
        .is_ok()
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use memory_core::js_json::JsonValue;
    use memory_core::types::{MemoryCategory, MemoryFrontmatter, MemoryWrite};
    use memory_store::filesystem::FsStorage;

    use super::*;
    use crate::recall_journal::{RecallParams, read_recall_journal};
    use crate::test_support::temp_dir;

    const AT: &str = "2026-06-01T00:00:00.000Z";

    fn entry(seq: u64, prompt: &str) -> RecallJournalEntry {
        RecallJournalEntry {
            at: AT.to_owned(),
            seq,
            token_id: "local".to_owned(),
            namespace: "team".to_owned(),
            session_key: None,
            context: None,
            context_hash: None,
            prompt: Some(prompt.to_owned()),
            prompt_hash: "h".to_owned(),
            params: RecallParams {
                budget_tokens: 1000.0,
                limit: 10.0,
                max_hops: 2.0,
                beam_width: 8.0,
                min_score: 0.05,
                hop_decay: 0.6,
                mmr_lambda: 0.7,
            },
            seeds: Vec::new(),
            selected_ids: Vec::new(),
            walk: None,
            scores: JsonValue::Object(Vec::new()),
            packed_tokens: 1.0,
            truncated: false,
            latency_ms: 1.0,
            rerank: None,
        }
    }

    async fn seeded(dir: &Path, ids: &[&str]) -> Arc<FsStorage> {
        let st = Arc::new(FsStorage::new(dir));
        for id in ids {
            let fm = MemoryFrontmatter::new(*id, MemoryCategory::Fact, AT, AT, "test", "team");
            st.write_memory(MemoryWrite {
                frontmatter: fm,
                content: format!("memory {id}"),
            })
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        }
        st
    }

    async fn prompts(dir: &Path) -> Vec<String> {
        let mut out: Vec<String> = read_recall_journal(dir, "team")
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .into_iter()
            .filter_map(|e| e.prompt)
            .collect();
        out.reverse();
        out
    }

    #[tokio::test]
    async fn served_recalls_land_in_arrival_order_after_a_drain() {
        let dir = temp_dir("memory-recorder-");
        let st = seeded(dir.path(), &["mem-0000000a", "mem-0000000b"]).await;
        let rec = Recorder::spawn(Arc::clone(&st), dir.path().to_path_buf());
        for i in 0..20 {
            rec.record(Served {
                ids: vec!["mem-0000000a".to_owned(), "mem-0000000b".to_owned()],
                at: AT.to_owned(),
                entry: entry(i, &format!("p{i}")),
            });
        }
        assert!(rec.drain(Duration::from_secs(10)).await);
        let file = st
            .get_memory_by_id("mem-0000000a", None)
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .unwrap_or_else(|| panic!("missing"));
        assert_eq!(
            file.frontmatter
                .get("accessCount")
                .and_then(JsonValue::as_f64),
            Some(20.0)
        );
        let want: Vec<String> = (0..20).map(|i| format!("p{i}")).collect();
        assert_eq!(prompts(dir.path()).await, want);
    }

    #[tokio::test]
    async fn a_failed_access_write_still_journals_and_later_jobs_run() {
        let dir = temp_dir("memory-recorder-");
        let st = seeded(dir.path(), &["mem-0000000a"]).await;
        let file = st
            .get_memory_by_id("mem-0000000a", None)
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .unwrap_or_else(|| panic!("missing"));
        let parent = Path::new(&file.locator)
            .parent()
            .map(|p| dir.path().join(p))
            .unwrap_or_else(|| panic!("no parent"));
        let lock = |mode| {
            std::fs::set_permissions(&parent, std::os::unix::fs::PermissionsExt::from_mode(mode))
                .unwrap_or_else(|e| panic!("{e}"));
        };
        lock(0o555);
        assert!(st.record_access("mem-0000000a", AT).await.is_err());
        let rec = Recorder::spawn(Arc::clone(&st), dir.path().to_path_buf());
        for i in 0..2 {
            rec.record(Served {
                ids: vec!["mem-0000000a".to_owned()],
                at: AT.to_owned(),
                entry: entry(i, &format!("p{i}")),
            });
        }
        assert!(rec.drain(Duration::from_secs(10)).await);
        lock(0o755);
        assert_eq!(prompts(dir.path()).await, ["p0", "p1"]);
    }
}
