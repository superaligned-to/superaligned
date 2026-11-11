//! Pending turns: a successful acknowledgement includes a durable,
//! privacy-screened pending batch, and a failed transaction restores what the
//! buffer held before it started.
//!
//! Ported from `apps/server/src/persistence/pending.ts`. The
//! module is deliberately dependency-inverted: the buffer entry type, the
//! never-store screen and the diagnostic journal all belong to other crates,
//! so `with_pending_turns` is generic over the entry, takes the screen as a
//! closure, and hands queued journal items back to the caller's flush as
//! opaque values (`queue_pending_journal` / downcast at the flush site). That
//! keeps the store crate free of a dependency on the service crate while the
//! observable behavior — durable batch, restore on failure, flush even when
//! the work throws — matches Node exactly.
//!
//! The task-local journal queue is the `AsyncLocalStorage` analog. A spawned
//! task does not inherit it (Node's context would): a queue call from spawned
//! work answers `false`, and the caller writes that item directly.

use std::any::Any;
use std::cell::RefCell;
use std::future::Future;
use std::path::Path;

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::locator::sha256_hex;
use crate::registry::{read_state, remove_state_file, with_state_lock, write_state_file};

/// What `with_pending_turns` can fail with: the caller's own work error, a
/// storage failure, or a malformed pending file.
pub type PendingError = Box<dyn std::error::Error + Send + Sync>;

tokio::task_local! {
    /// Journal items queued by the work running inside one pending
    /// transaction; flushed after it settles.
    static PENDING_JOURNAL: RefCell<Vec<Box<dyn Any + Send>>>;
}

/// Queues one diagnostic journal item into the active pending transaction.
/// Returns `false` outside any pending transaction, in which case the caller
/// writes the item directly (see the Node `queueObservationJournal`).
pub fn queue_pending_journal<J: Any + Send + 'static>(item: J) -> bool {
    PENDING_JOURNAL
        .try_with(|queue| {
            queue.borrow_mut().push(Box::new(item));
            true
        })
        .unwrap_or(false)
}

/// The buffer surface `with_pending_turns` drives; `memory-service`'s turn
/// buffer implements it. `restore` replaces what the key holds, `snapshot`
/// clones what it holds now — the same pair the Node buffer exposes.
pub trait PendingBuffer {
    type Entry: Serialize + DeserializeOwned + Clone + Send + 'static;
    fn restore(&self, key: &str, entry: Option<Self::Entry>);
    fn snapshot(&self, key: &str) -> Option<Self::Entry>;
}

/// Runs `work` inside the pending transaction for `key`: restores the durable
/// batch first, writes back the screened snapshot on success, removes the file
/// when nothing survives, and restores the previous batch when `work` fails.
/// Queued journal items are flushed in every case.
pub async fn with_pending_turns<E, B, T, W, WErr, S, F, Fut>(
    data_dir: &Path,
    key: &str,
    buffer: &B,
    mut screen: S,
    work: W,
    mut flush: F,
) -> Result<T, PendingError>
where
    B: PendingBuffer<Entry = E> + Send + Sync,
    E: Serialize + DeserializeOwned + Clone + Send + 'static,
    S: FnMut(&mut E) -> bool + Send,
    W: Future<Output = Result<T, WErr>> + Send,
    WErr: std::error::Error + Send + Sync + 'static,
    T: Send,
    F: FnMut(Box<dyn Any + Send>) -> Fut + Send,
    Fut: Future<Output = ()> + Send,
{
    let target = data_dir
        .join("state")
        .join("pending")
        .join(format!("{}.json", sha256_hex(key)));
    let (result, items) = PENDING_JOURNAL
        .scope(RefCell::new(Vec::new()), async {
            let outcome = pending_inner(&target, key, buffer, &mut screen, work).await;
            let items = PENDING_JOURNAL.with(|queue| std::mem::take(&mut *queue.borrow_mut()));
            (outcome, items)
        })
        .await;
    // The flush runs outside the queue scope, so an item queued while flushing
    // goes to the caller's sink rather than looping.
    for item in items {
        flush(item).await;
    }
    result
}

async fn pending_inner<E, B, T, W, WErr, S>(
    target: &Path,
    key: &str,
    buffer: &B,
    screen: &mut S,
    work: W,
) -> Result<T, PendingError>
where
    B: PendingBuffer<Entry = E> + Send + Sync,
    E: Serialize + DeserializeOwned + Clone + Send + 'static,
    S: FnMut(&mut E) -> bool + Send,
    W: Future<Output = Result<T, WErr>> + Send,
    WErr: std::error::Error + Send + Sync + 'static,
    T: Send,
{
    let target = target.to_path_buf();
    let key = key.to_owned();
    with_state_lock(&target, || async {
        let raw = read_state(&target)
            .await
            .map_err(|error| Box::new(error) as PendingError)?;
        let previous: Option<E> = match &raw {
            Some(text) => {
                Some(serde_json::from_str(text).map_err(|error| Box::new(error) as PendingError)?)
            }
            None => None,
        };
        buffer.restore(&key, previous.clone());
        match work.await {
            Ok(result) => {
                let entry = buffer.snapshot(&key);
                if let Some(mut entry) = entry {
                    let remains = screen(&mut entry);
                    if remains {
                        let body = serde_json::to_string(&entry)
                            .map_err(|error| Box::new(error) as PendingError)?;
                        write_state_file(&target, &body)
                            .await
                            .map_err(|error| Box::new(error) as PendingError)?;
                    } else if raw.is_some() {
                        remove_state_file(&target)
                            .await
                            .map_err(|error| Box::new(error) as PendingError)?;
                    }
                } else if raw.is_some() {
                    remove_state_file(&target)
                        .await
                        .map_err(|error| Box::new(error) as PendingError)?;
                }
                Ok(result)
            }
            Err(error) => {
                buffer.restore(&key, previous);
                Err(Box::new(error) as PendingError)
            }
        }
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::fmt;
    use std::sync::{Arc, Mutex};

    /// The tests' work error: the harness requires `std::error::Error`, which
    /// `&str` is not.
    #[derive(Debug)]
    struct WorkError(String);

    impl fmt::Display for WorkError {
        fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str(&self.0)
        }
    }

    impl std::error::Error for WorkError {}

    #[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
    struct TestEntry {
        turns: Vec<String>,
        opened: u64,
    }

    #[derive(Default)]
    struct TestBuffer {
        entries: Mutex<HashMap<String, TestEntry>>,
    }

    impl TestBuffer {
        fn new() -> Arc<Self> {
            Arc::new(Self::default())
        }
    }

    impl PendingBuffer for TestBuffer {
        type Entry = TestEntry;

        fn restore(&self, key: &str, entry: Option<Self::Entry>) {
            let mut entries = self.entries.lock().unwrap_or_else(|p| p.into_inner());
            match entry {
                Some(entry) => {
                    entries.insert(key.to_owned(), entry);
                }
                None => {
                    entries.remove(key);
                }
            }
        }

        fn snapshot(&self, key: &str) -> Option<Self::Entry> {
            self.entries
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(key)
                .cloned()
        }
    }

    fn screen(entry: &mut TestEntry) -> bool {
        entry.turns.retain(|turn| turn != "secret");
        !entry.turns.is_empty()
    }

    async fn flush_nothing(_item: Box<dyn Any + Send>) {}

    fn pending_file(data_dir: &Path, key: &str) -> std::path::PathBuf {
        data_dir
            .join("state")
            .join("pending")
            .join(format!("{}.json", sha256_hex(key)))
    }

    #[tokio::test]
    async fn a_successful_run_writes_the_screened_batch_to_disk() {
        let dir = crate::tests_support::temp_store("memory-pending-write-");
        let buffer = TestBuffer::new();
        let key = "default\u{0}session-1";
        let outcome: Result<u32, PendingError> = with_pending_turns(
            dir.path(),
            key,
            buffer.as_ref(),
            screen,
            async {
                buffer.restore(
                    key,
                    Some(TestEntry {
                        turns: vec!["keep".to_owned(), "secret".to_owned()],
                        opened: 7,
                    }),
                );
                Ok::<u32, WorkError>(5)
            },
            flush_nothing,
        )
        .await;
        assert_eq!(outcome.ok(), Some(5));
        let body = read_state(&pending_file(dir.path(), key))
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .unwrap_or_default();
        assert_eq!(body, r#"{"turns":["keep"],"opened":7}"#);
    }

    #[tokio::test]
    async fn a_run_restores_the_previous_batch_and_writes_the_merged_one() {
        let dir = crate::tests_support::temp_store("memory-pending-restore-");
        let key = "default\u{0}session-2";
        // Seed a previous batch through a real run.
        let first = TestBuffer::new();
        let outcome: Result<(), PendingError> = with_pending_turns(
            dir.path(),
            key,
            first.as_ref(),
            screen,
            async {
                first.restore(
                    key,
                    Some(TestEntry {
                        turns: vec!["old".to_owned()],
                        opened: 1,
                    }),
                );
                Ok::<(), WorkError>(())
            },
            flush_nothing,
        )
        .await;
        assert!(outcome.is_ok());

        // The next run must see the previous batch through `restore`.
        let second = TestBuffer::new();
        let seen: Arc<Mutex<Option<TestEntry>>> = Arc::new(Mutex::new(None));
        let seen_probe = Arc::clone(&seen);
        let outcome: Result<(), PendingError> = with_pending_turns(
            dir.path(),
            key,
            second.as_ref(),
            screen,
            async {
                *seen_probe.lock().unwrap_or_else(|p| p.into_inner()) = second.snapshot(key);
                second.restore(
                    key,
                    Some(TestEntry {
                        turns: vec!["old".to_owned(), "new".to_owned()],
                        opened: 1,
                    }),
                );
                Ok::<(), WorkError>(())
            },
            flush_nothing,
        )
        .await;
        assert!(outcome.is_ok());
        assert_eq!(
            seen.lock().unwrap_or_else(|p| p.into_inner()).clone(),
            Some(TestEntry {
                turns: vec!["old".to_owned()],
                opened: 1,
            }),
            "the run must start from the durable batch"
        );
        let body = read_state(&pending_file(dir.path(), key))
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .unwrap_or_default();
        assert_eq!(body, r#"{"turns":["old","new"],"opened":1}"#);
    }

    #[tokio::test]
    async fn a_batch_that_screens_empty_removes_the_file() {
        let dir = crate::tests_support::temp_store("memory-pending-empty-");
        let key = "default\u{0}session-3";
        let buffer = TestBuffer::new();
        let seed: Result<(), PendingError> = with_pending_turns(
            dir.path(),
            key,
            buffer.as_ref(),
            screen,
            async {
                buffer.restore(
                    key,
                    Some(TestEntry {
                        turns: vec!["old".to_owned()],
                        opened: 1,
                    }),
                );
                Ok::<(), WorkError>(())
            },
            flush_nothing,
        )
        .await;
        assert!(seed.is_ok());
        let path = pending_file(dir.path(), key);
        assert!(read_state(&path).await.ok().flatten().is_some());

        let outcome: Result<(), PendingError> = with_pending_turns(
            dir.path(),
            key,
            buffer.as_ref(),
            screen,
            async {
                buffer.restore(
                    key,
                    Some(TestEntry {
                        turns: vec!["secret".to_owned()],
                        opened: 1,
                    }),
                );
                Ok::<(), WorkError>(())
            },
            flush_nothing,
        )
        .await;
        assert!(outcome.is_ok());
        assert!(
            read_state(&path).await.ok().flatten().is_none(),
            "an empty screened batch removes the file"
        );
    }

    #[tokio::test]
    async fn a_failed_run_restores_the_previous_batch_and_leaves_the_file() {
        let dir = crate::tests_support::temp_store("memory-pending-fail-");
        let key = "default\u{0}session-4";
        let buffer = TestBuffer::new();
        let seed: Result<(), PendingError> = with_pending_turns(
            dir.path(),
            key,
            buffer.as_ref(),
            screen,
            async {
                buffer.restore(
                    key,
                    Some(TestEntry {
                        turns: vec!["old".to_owned()],
                        opened: 1,
                    }),
                );
                Ok::<(), WorkError>(())
            },
            flush_nothing,
        )
        .await;
        assert!(seed.is_ok());
        let body_before = read_state(&pending_file(dir.path(), key))
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .unwrap_or_default();

        let outcome: Result<(), PendingError> = with_pending_turns(
            dir.path(),
            key,
            buffer.as_ref(),
            screen,
            async {
                buffer.restore(
                    key,
                    Some(TestEntry {
                        turns: vec!["doomed".to_owned()],
                        opened: 1,
                    }),
                );
                Err(WorkError("work failed".to_owned()))
            },
            flush_nothing,
        )
        .await;
        assert_eq!(
            outcome.err().map(|e| e.to_string()),
            Some("work failed".to_owned())
        );
        assert_eq!(
            buffer.snapshot(key),
            Some(TestEntry {
                turns: vec!["old".to_owned()],
                opened: 1,
            }),
            "the buffer must be restored to the durable batch"
        );
        assert_eq!(
            read_state(&pending_file(dir.path(), key))
                .await
                .unwrap_or_else(|e| panic!("{e}"))
                .unwrap_or_default(),
            body_before
        );
    }

    #[tokio::test]
    async fn queued_journal_items_flush_even_when_the_work_fails() {
        let dir = crate::tests_support::temp_store("memory-pending-journal-");
        let key = "default\u{0}session-5";
        let buffer = TestBuffer::new();
        let received: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&received);
        let outcome: Result<(), PendingError> = with_pending_turns(
            dir.path(),
            key,
            buffer.as_ref(),
            screen,
            async {
                assert!(queue_pending_journal("observed".to_owned()));
                Err(WorkError("work failed".to_owned()))
            },
            move |item| {
                let sink = Arc::clone(&sink);
                async move {
                    if let Ok(text) = item.downcast::<String>() {
                        sink.lock().unwrap_or_else(|p| p.into_inner()).push(*text);
                    }
                }
            },
        )
        .await;
        assert!(outcome.is_err());
        assert_eq!(
            received
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .as_slice(),
            ["observed"],
            "a diagnostic event survives a failed transaction"
        );
        assert!(
            !queue_pending_journal("outside".to_owned()),
            "outside a pending transaction the caller writes directly"
        );
    }
}
