use crate::core::log;
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;

use crate::store::port::{RecallEventRecord, StorageLike};
use tokio::sync::{mpsc, oneshot};

const QUEUE: usize = 1024;

pub(crate) struct Served {
    pub ids: Vec<String>,
    pub at: String,
    pub event: Option<RecallEventRecord>,
}

enum Job {
    Served(Box<Served>),
    Flush(oneshot::Sender<()>),
}

pub(crate) struct Recorder {
    tx: mpsc::Sender<Job>,
}

impl Recorder {
    pub(crate) fn spawn<S: StorageLike + 'static>(storage: Arc<S>) -> Self {
        let (tx, mut rx) = mpsc::channel::<Job>(QUEUE);
        tokio::spawn(async move {
            while let Some(job) = rx.recv().await {
                match job {
                    Job::Served(s) => {
                        if !s.ids.is_empty()
                            && let Err(err) = storage.record_access_many(&s.ids, &s.at).await
                        {
                            log::warn(
                                "service",
                                "could not record recall access",
                                &[("error", Value::String(err.to_string()))],
                            );
                        }
                        if let Some(event) = s.event
                            && let Err(err) = storage.record_recall_event(&event).await
                        {
                            log::warn(
                                "service",
                                "could not record recall event",
                                &[("error", Value::String(err.to_string()))],
                            );
                        }
                    }
                    Job::Flush(done) => {
                        let _ = done.send(());
                    }
                }
            }
        });
        Self { tx }
    }

    pub(crate) fn record(&self, served: Served) {
        let _ = self.tx.try_send(Job::Served(Box::new(served)));
    }

    pub(crate) async fn drain(&self, deadline: Duration) -> bool {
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
    use crate::core::types::{MemoryFrontmatter, MemoryWrite};
    use serde_json::Value;

    use super::*;
    use crate::store::testing::temp_dir;

    const AT: &str = "2026-06-01T00:00:00.000Z";

    #[tokio::test]
    async fn served_recalls_count_access_after_a_drain() {
        let dir = temp_dir("memory-recorder-");
        let st = Arc::new(dir.storage());
        for id in ["mem-0000000a", "mem-0000000b"] {
            let fm = MemoryFrontmatter::new(id, "fact", AT, AT, "test", "team");
            st.write_memory(MemoryWrite {
                frontmatter: fm,
                content: format!("memory {id}"),
            })
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        }
        let rec = Recorder::spawn(Arc::clone(&st));
        for _ in 0..20 {
            rec.record(Served {
                ids: vec!["mem-0000000a".to_owned(), "mem-0000000b".to_owned()],
                at: AT.to_owned(),
                event: None,
            });
        }
        assert!(rec.drain(Duration::from_secs(10)).await);
        let file = st
            .get_memory_by_id("mem-0000000a", None)
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .unwrap_or_else(|| panic!("missing"));
        assert_eq!(
            file.frontmatter.get("accessCount").and_then(Value::as_f64),
            Some(20.0)
        );
    }
}
