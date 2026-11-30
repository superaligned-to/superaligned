//! The append store every log and ledger file shares.
//!
//! The never-throwing append (the caller decides what a dropped append
//! means), the JSONL reader that skips blank and unparseable lines, and the
//! tail-window reader with its growth and cap.

use std::path::Path;

use serde::de::DeserializeOwned;

use crate::store::port::StoreError;
use crate::store::registry::{append_state_file, read_state, state_resource};

/// The first window a tail read starts from.
pub const TAIL_BYTES: usize = 256 * 1024;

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

#[cfg(test)]
mod bounded_tests {
    use super::*;
    use crate::store::registry::write_state_file;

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
}
