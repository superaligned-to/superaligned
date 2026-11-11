//! Stored names that changed: the ingest history and the recall history were
//! first called journals, then the ingest history was called the queue, and
//! now the two are the ingest log and the recall log. A store renames the
//! keys it holds the first time it is opened after the change; a reader of a
//! name that is missing falls back to the earlier ones, so a key the rename
//! could not take stays readable.

use crate::port::StoreError;

pub const RENAMED: [(&str, &[&str]); 5] = [
    (
        "/ingest-log.jsonl",
        &["/ingest-queue.jsonl", "/ingest-journal.jsonl"],
    ),
    (
        "/ingest-log-dropped.json",
        &["/ingest-queue-dropped.json", "/ingest-journal-dropped.json"],
    ),
    ("/ingest-log-swept.json", &["/ingest-queue-swept.json"]),
    ("/recall-log.jsonl", &["/recall-journal.jsonl"]),
    (
        "/recall-log-dropped.json",
        &["/recall-journal-dropped.json"],
    ),
];

pub const MARKER: &str = "state/migrated-ingest-log-names";

const LEGACY_MARKER: &str = "state/migrated-queue-names";

#[must_use]
pub fn is_marker(key: &str) -> bool {
    key == MARKER || key == LEGACY_MARKER
}

pub(crate) fn earlier_suffixes() -> impl Iterator<Item = &'static str> {
    RENAMED
        .iter()
        .flat_map(|(_, earlier)| earlier.iter().copied())
}

/// `key` under its current name.
#[must_use]
pub fn current_key(key: &str) -> String {
    for (new, earlier) in RENAMED {
        for old in earlier {
            if let Some(stem) = key.strip_suffix(old) {
                return format!("{stem}{new}");
            }
        }
    }
    key.to_owned()
}

/// The earlier names of `key`, newest first.
#[must_use]
pub fn earlier_keys(key: &str) -> Vec<String> {
    RENAMED
        .iter()
        .find_map(|(new, earlier)| {
            key.strip_suffix(new)
                .map(|stem| earlier.iter().map(|old| format!("{stem}{old}")).collect())
        })
        .unwrap_or_default()
}

/// The keys of a store that still carry an earlier name, with their new name.
pub(crate) fn pairs_of(keys: &[String]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = keys
        .iter()
        .filter_map(|k| {
            let new = current_key(k);
            (new != *k).then(|| (k.clone(), new))
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

pub(crate) fn conflict(old: &str, new: &str) -> StoreError {
    StoreError::message(format!(
        "state key {old} was not renamed to {new}: both exist; keep one and remove the other"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn earlier_names_map_to_current_ones_and_back() {
        assert_eq!(
            current_key("team/ingest-journal.jsonl"),
            "team/ingest-log.jsonl"
        );
        assert_eq!(
            current_key("team/ingest-queue.jsonl"),
            "team/ingest-log.jsonl"
        );
        assert_eq!(
            current_key("a/recall-journal-dropped.json"),
            "a/recall-log-dropped.json"
        );
        assert_eq!(current_key("team/documents.json"), "team/documents.json");
        assert_eq!(
            earlier_keys("team/ingest-log.jsonl"),
            vec!["team/ingest-queue.jsonl", "team/ingest-journal.jsonl"]
        );
        assert_eq!(
            earlier_keys("team/recall-log.jsonl"),
            vec!["team/recall-journal.jsonl"]
        );
        assert!(earlier_keys("team/documents.json").is_empty());
    }
}
