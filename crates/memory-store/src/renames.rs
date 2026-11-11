//! Stored names that changed once: the journals became the ingest queue and
//! the recall log. A store renames the keys it holds the first time it is
//! opened after the change; a reader of a name that is missing falls back to
//! the earlier one, so a key the rename could not take stays readable.

use crate::port::StoreError;

pub const RENAMED: [(&str, &str); 4] = [
    ("/ingest-journal.jsonl", "/ingest-queue.jsonl"),
    ("/ingest-journal-dropped.json", "/ingest-queue-dropped.json"),
    ("/recall-journal.jsonl", "/recall-log.jsonl"),
    ("/recall-journal-dropped.json", "/recall-log-dropped.json"),
];

pub const MARKER: &str = "state/migrated-queue-names";

/// `key` under its current name.
#[must_use]
pub fn current_key(key: &str) -> String {
    for (old, new) in RENAMED {
        if let Some(stem) = key.strip_suffix(old) {
            return format!("{stem}{new}");
        }
    }
    key.to_owned()
}

/// The earlier name of `key`, when it has one.
#[must_use]
pub fn earlier_key(key: &str) -> Option<String> {
    RENAMED
        .iter()
        .find_map(|(old, new)| key.strip_suffix(new).map(|stem| format!("{stem}{old}")))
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
            "team/ingest-queue.jsonl"
        );
        assert_eq!(
            current_key("a/recall-journal-dropped.json"),
            "a/recall-log-dropped.json"
        );
        assert_eq!(current_key("team/documents.json"), "team/documents.json");
        assert_eq!(
            earlier_key("team/recall-log.jsonl").as_deref(),
            Some("team/recall-journal.jsonl")
        );
        assert_eq!(earlier_key("team/documents.json"), None);
    }
}
