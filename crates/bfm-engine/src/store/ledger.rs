//! The append store every log and ledger file shares.
//!
//! The shared mechanics of the ingest log and the recall log: the
//! `onePerFile` serialization, the never-throwing append (the caller decides
//! what a dropped append means), the JSONL reader that skips blank and
//! unparseable lines, the tail-window reader with its growth and cap, and the
//! dropped-append counter. The typed entry shapes and the log messages stay in
//! `bfm-service`, where the log modules live.

use std::future::Future;
use std::path::Path;

use serde::de::DeserializeOwned;

use crate::core::json::num;
use serde_json::Map;
use serde_json::Value;

use crate::store::port::{LockFailed, StoreError};
use crate::store::registry::{
    append_state_file, read_state, state_resource, with_state_lock, write_state_file,
};

/// The first window a tail read starts from.
pub const TAIL_BYTES: usize = 256 * 1024;

/// Serializes work for one path: two writers of the same file (the periodic
/// pass and an admin route, say) queue behind whatever is already running.
pub async fn one_per_file<T, F, Fut>(target: &Path, work: F) -> T
where
    F: FnOnce() -> Fut + Send,
    Fut: Future<Output = T> + Send,
    T: Send + LockFailed,
{
    with_state_lock(target, work).await
}

/// Appends one line through the registry; the directory is created on demand
/// by the backend's append.
pub async fn append_line(target: &Path, line: &str) -> Result<(), StoreError> {
    append_state_file(target, line).await
}

/// Reads a whole JSONL file: blank lines skipped, unparseable lines skipped —
/// a line the reader cannot parse must never fail the page.
pub async fn read_jsonl<E: DeserializeOwned>(target: &Path) -> Result<Vec<E>, StoreError> {
    match read_state(target).await {
        Ok(Some(raw)) => Ok(parse_jsonl(&raw)),
        Ok(None) => Ok(Vec::new()),
        Err(error) => Err(error),
    }
}

fn parse_jsonl<E: DeserializeOwned>(raw: &str) -> Vec<E> {
    raw.split('\n')
        .filter_map(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                None
            } else {
                serde_json::from_str(trimmed).ok()
            }
        })
        .collect()
}

pub async fn read_jsonl_tail<E: DeserializeOwned>(
    target: &Path,
    enough: impl Fn(&[E]) -> bool,
) -> Result<Option<Vec<E>>, StoreError> {
    let (store, key) = state_resource(target)?;
    if !store.has_read_tail() {
        return Ok(None);
    }
    let mut bytes = TAIL_BYTES;
    loop {
        let Some(tail) = store.read_tail(&key, bytes).await? else {
            return Ok(Some(Vec::new()));
        };
        let entries = parse_jsonl(&tail.text);
        if tail.from_start || enough(&entries) {
            return Ok(Some(entries));
        }
        let next = bytes.saturating_mul(4);
        if next == bytes {
            return Ok(None);
        }
        bytes = next;
    }
}

/// The first sequence in `first..=hi` whose entry is stamped at or after
/// `bound_ms`, or `hi + 1` when none is. Entries are appended in time order, so
/// halving the range with one-row probes finds it. `first_at` reads the
/// instant of the first line of a row; a row it cannot read counts as older.
pub async fn first_since(
    store: &crate::store::registry::AnyStateStore,
    key: &str,
    first: i64,
    hi: i64,
    bound_ms: f64,
    first_at: &(dyn Fn(&str) -> Option<f64> + Sync),
) -> Result<i64, StoreError> {
    let (mut a, mut b) = (first, hi + 1);
    while a < b {
        let mid = a + (b - a) / 2;
        let older = match store.stream_seek(key, mid, 1).await?.into_iter().next() {
            Some((_, body)) => first_at(&body).is_none_or(|at| at < bound_ms),
            None => false,
        };
        if older {
            a = mid + 1;
        } else {
            b = mid;
        }
    }
    Ok(a)
}

#[cfg(test)]
mod bounded_tests {
    use super::*;

    #[tokio::test]
    async fn a_time_window_avoids_a_large_logs_head() {
        let dir = crate::store::tests_support::temp_store("memory-bounded-log-");
        let target = dir.path().join("log.jsonl");
        let mut body = String::new();
        for n in 0..100_000u64 {
            body.push_str(&format!(
                "{{\"at\":{n},\"padding\":\"{}\"}}\n",
                "x".repeat(80)
            ));
        }
        write_state_file(&target, &body)
            .await
            .unwrap_or_else(|err| panic!("{err}"));
        #[derive(serde::Deserialize)]
        struct Entry {
            at: u64,
        }
        let rows = read_jsonl_tail::<Entry>(&target, |rows| rows.iter().any(|row| row.at < 99_000))
            .await
            .unwrap_or_else(|err| panic!("{err}"))
            .unwrap_or_else(|| panic!("tail unavailable"));
        assert!(rows.len() < 100_000);
        assert_eq!(rows.iter().filter(|row| row.at >= 99_000).count(), 1_000);
    }
}

/// The dropped-append count and whether the counter file could be parsed. The
/// Node plain number cannot carry "unknown"; returning it as a flag keeps the
/// service's warning honest without inventing a log call in the store crate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DroppedRead {
    pub count: u64,
    pub unknown: bool,
}

#[must_use]
fn parse_dropped(raw: &str) -> Option<u64> {
    let value = serde_json::from_str::<Value>(raw).ok()?;
    let dropped = value.get("dropped")?.as_f64()?;
    if dropped.is_finite() && dropped >= 0.0 {
        // Dropped counts are written as integers; a corrupt fractional value
        // truncates rather than poisoning the increment.
        Some(dropped as u64)
    } else {
        None
    }
}

/// A counter file that was never written is genuinely no drops; one that will
/// not parse is not, so the unknown flag says so (the service names it in the
/// log). A database-class read failure stays an error to propagate.
pub async fn read_dropped_count(target: &Path) -> Result<DroppedRead, StoreError> {
    match read_state(target).await {
        Ok(Some(raw)) => match parse_dropped(&raw) {
            Some(count) => Ok(DroppedRead {
                count,
                unknown: false,
            }),
            None => Ok(DroppedRead {
                count: 0,
                unknown: true,
            }),
        },
        Ok(None) => Ok(DroppedRead {
            count: 0,
            unknown: false,
        }),
        Err(error) if error.is_persistence() => Err(error),
        Err(_) => Ok(DroppedRead {
            count: 0,
            unknown: false,
        }),
    }
}

/// Increments the dropped-append counter under the file's lock. The Node
/// implementation swallows a failed counter write (it warns); a
/// database-class failure propagates.
pub async fn record_dropped(target: &Path) -> Result<(), StoreError> {
    one_per_file(target, || async {
        let read = read_dropped_count(target).await?;
        let next = read.count + 1;
        let mut counter = Value::Object(Map::new());
        counter["dropped"] = num(next as f64);
        let body = format!("{}\n", counter);
        match write_state_file(target, &body).await {
            Ok(()) => Ok(()),
            Err(error) if error.is_persistence() => Err(error),
            Err(_) => Ok(()),
        }
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    #[derive(Clone, Debug, PartialEq, Deserialize)]
    struct Line {
        n: u32,
    }

    #[tokio::test]
    async fn append_and_read_round_trip_skips_blank_and_unparseable_lines() {
        let dir = crate::store::tests_support::temp_store("memory-ledger-");
        let target = dir.path().join("state").join("events.jsonl");
        append_line(&target, "{\"n\":1}\n")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        append_line(&target, "\n")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        append_line(&target, "not json\n")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        append_line(&target, "{\"n\":2}\n")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let lines: Vec<Line> = read_jsonl(&target).await.unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(lines, [Line { n: 1 }, Line { n: 2 }]);
        assert_eq!(
            read_state(&target)
                .await
                .unwrap_or_else(|e| panic!("{e}"))
                .unwrap_or_default(),
            "{\"n\":1}\n\nnot json\n{\"n\":2}\n"
        );
    }

    #[tokio::test]
    async fn reading_an_absent_log_answers_an_empty_page() {
        let dir = crate::store::tests_support::temp_store("memory-ledger-absent-");
        let lines: Vec<Line> = read_jsonl(&dir.path().join("missing.jsonl"))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(lines.is_empty());
    }

    #[tokio::test]
    async fn the_dropped_counter_increments_under_the_lock() {
        let dir = crate::store::tests_support::temp_store("memory-ledger-dropped-");
        let target = dir.path().join("ingest-log-dropped.json");
        assert_eq!(
            read_dropped_count(&target)
                .await
                .unwrap_or_else(|e| panic!("{e}")),
            DroppedRead {
                count: 0,
                unknown: false
            }
        );
        let mut tasks = Vec::new();
        for _ in 0..10 {
            let target = target.clone();
            tasks.push(tokio::spawn(async move { record_dropped(&target).await }));
        }
        for task in tasks {
            task.await
                .unwrap_or_else(|e| panic!("{e}"))
                .unwrap_or_else(|e| panic!("{e}"));
        }
        assert_eq!(
            read_dropped_count(&target)
                .await
                .unwrap_or_else(|e| panic!("{e}")),
            DroppedRead {
                count: 10,
                unknown: false
            }
        );
        assert_eq!(
            read_state(&target)
                .await
                .unwrap_or_else(|e| panic!("{e}"))
                .unwrap_or_default(),
            "{\"dropped\":10}\n"
        );
    }

    #[tokio::test]
    async fn an_unparseable_counter_is_unknown_not_zero() {
        let dir = crate::store::tests_support::temp_store("memory-ledger-unknown-");
        let target = dir.path().join("dropped.json");
        write_state_file(&target, "{oops")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            read_dropped_count(&target)
                .await
                .unwrap_or_else(|e| panic!("{e}")),
            DroppedRead {
                count: 0,
                unknown: true
            }
        );
        // The increment still lands: the counter survives its own corruption
        // as a fresh count of one.
        record_dropped(&target)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            read_state(&target)
                .await
                .unwrap_or_else(|e| panic!("{e}"))
                .unwrap_or_default(),
            "{\"dropped\":1}\n"
        );
    }
}
