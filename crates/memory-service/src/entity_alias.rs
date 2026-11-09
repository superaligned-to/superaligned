//! The entity alias file's read and append paths (the pure half is
//! `memory_core::entity_alias`).
//!
//! Ported from `apps/server/src/entity-alias.ts`. One
//! `aliases.jsonl` per namespace: a merge decided for one tenant cannot reach
//! another because it is not physically in their file. A hand-edited file is
//! the point, so one bad line loses one decision rather than every decision.

use std::path::{Path, PathBuf};

use memory_core::entity_alias::{
    AliasBook, AliasEntry, AliasTable, alias_line, alias_path_for, build_alias_table,
    namespace_order, parse_alias_entries,
};
use memory_store::port::StoreError;
use memory_store::registry::{append_state_file, read_state};

/// The sidecar path for a namespace.
#[must_use]
pub fn alias_file_for(data_dir: &Path, namespace: &str) -> PathBuf {
    PathBuf::from(alias_path_for(&data_dir.to_string_lossy(), namespace))
}

/// `readAliasTable`: a missing or unreadable file is the empty table.
pub async fn read_alias_table(data_dir: &Path, namespace: &str) -> Result<AliasTable, StoreError> {
    let raw = read_state(&alias_file_for(data_dir, namespace)).await?;
    let Some(raw) = raw else {
        return Ok(build_alias_table(&[]));
    };
    Ok(build_alias_table(&parse_alias_entries(&raw)))
}

/// `readAliasTableForNamespaces`: merge tables for the authorized namespace set.
pub async fn read_alias_table_for_namespaces(
    data_dir: &Path,
    namespaces: &[String],
) -> Result<AliasTable, StoreError> {
    if let [single] = namespaces {
        return read_alias_table(data_dir, single).await;
    }
    let mut entries: Vec<AliasEntry> = Vec::new();
    for namespace in namespace_order(namespaces) {
        entries.extend(
            read_alias_table(data_dir, &namespace)
                .await?
                .entries()
                .to_vec(),
        );
    }
    Ok(build_alias_table(&entries))
}

/// `appendAliasEntries`: one compact line per decision, appended.
pub async fn append_alias_entries(
    data_dir: &Path,
    namespace: &str,
    entries: &[AliasEntry],
) -> Result<(), StoreError> {
    if entries.is_empty() {
        return Ok(());
    }
    let body: String = entries.iter().map(alias_line).collect();
    append_state_file(&alias_file_for(data_dir, namespace), &body).await
}

pub async fn read_alias_log(
    data_dir: &Path,
    namespace: &str,
) -> Result<Vec<AliasEntry>, StoreError> {
    let raw = read_state(&alias_file_for(data_dir, namespace)).await?;

    Ok(raw.map(|raw| parse_alias_entries(&raw)).unwrap_or_default())
}

pub async fn commit_alias_book(
    data_dir: &Path,
    namespace: &str,
    book: &AliasBook,
) -> Result<(), StoreError> {
    append_alias_entries(data_dir, namespace, book.staged()).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::temp_dir;
    use memory_core::entity_alias::{AliasError, Stamp, Verdict};

    fn entry(from: &str, to: &str) -> AliasEntry {
        AliasEntry {
            from: from.to_owned(),
            to: to.to_owned(),
            verdict: Verdict::Same,
            at: "2026-06-15T03:00:00.000Z".to_owned(),
            reason: None,
        }
    }

    #[tokio::test]
    async fn an_appended_merge_resolves_on_the_next_read() {
        let dir = temp_dir("memory-alias-");
        append_alias_entries(dir.path(), "team", &[entry("project:Memory", "memory")])
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        let table = read_alias_table(dir.path(), "team")
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(table.resolve("PROJECT:memory"), "memory");
        // One tenant's file does not reach another's.
        let other = read_alias_table(dir.path(), "main")
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(other.resolve("project:memory"), "project:memory");
    }

    #[tokio::test]
    async fn namespace_aliases_merge_in_canonical_order() {
        let dir = temp_dir("memory-alias-namespaces-");
        append_alias_entries(dir.path(), "alpha", &[entry("x", "alpha-x")])
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        append_alias_entries(dir.path(), "team", &[entry("x", "team-x")])
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        let namespaces = vec!["team".to_owned(), "alpha".to_owned()];
        let table = read_alias_table_for_namespaces(dir.path(), &namespaces)
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(table.resolve("x"), "team-x");
    }

    fn stamp(batch: &str) -> Stamp {
        Stamp {
            at: "2026-11-09T12:00:00.000Z".to_owned(),
            batch: batch.to_owned(),
            note: "n1".to_owned(),
        }
    }

    #[tokio::test]
    async fn a_book_that_is_never_committed_writes_nothing() {
        let dir = temp_dir("memory-alias-uncommitted-");
        let mut book = AliasBook::new(Vec::new());

        assert_eq!(book.stage("auth", "module:auth", &stamp("b1")), Ok(()));
        assert_eq!(book.stage("", "x", &stamp("b1")), Err(AliasError::Empty));
        drop(book);

        let log = read_alias_log(dir.path(), "team")
            .await
            .unwrap_or_else(|error| panic!("{error}"));

        assert!(log.is_empty());
    }

    #[tokio::test]
    async fn a_committed_book_writes_every_staged_entry_and_resolves_on_the_next_read() {
        let dir = temp_dir("memory-alias-committed-");
        let mut book = AliasBook::new(Vec::new());

        assert_eq!(book.stage("auth", "module:auth", &stamp("b1")), Ok(()));
        assert_eq!(book.stage("auth", "library:auth0", &stamp("b2")), Ok(()));
        commit_alias_book(dir.path(), "team", &book)
            .await
            .unwrap_or_else(|error| panic!("{error}"));

        let log = read_alias_log(dir.path(), "team")
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        let table = read_alias_table(dir.path(), "team")
            .await
            .unwrap_or_else(|error| panic!("{error}"));

        assert_eq!(log.len(), 3);
        assert_eq!(table.resolve("AUTH"), "library:auth0");
        assert_eq!(
            AliasBook::new(log).history("auth"),
            ["module:auth", "library:auth0"]
        );
    }

    #[tokio::test]
    async fn committing_one_namespace_does_not_reach_another() {
        let dir = temp_dir("memory-alias-isolated-");
        let mut book = AliasBook::new(Vec::new());

        assert_eq!(book.stage("auth", "module:auth", &stamp("b1")), Ok(()));
        commit_alias_book(dir.path(), "team", &book)
            .await
            .unwrap_or_else(|error| panic!("{error}"));

        let other = read_alias_log(dir.path(), "main")
            .await
            .unwrap_or_else(|error| panic!("{error}"));

        assert!(other.is_empty());
    }

    #[tokio::test]
    async fn a_second_batch_extends_the_log_and_undo_survives_the_round_trip() {
        let dir = temp_dir("memory-alias-undo-");
        let mut first = AliasBook::new(Vec::new());

        assert_eq!(first.stage("auth", "module:auth", &stamp("b1")), Ok(()));
        commit_alias_book(dir.path(), "team", &first)
            .await
            .unwrap_or_else(|error| panic!("{error}"));

        let log = read_alias_log(dir.path(), "team")
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        let mut second = AliasBook::new(log);

        assert_eq!(second.stage("auth", "library:auth0", &stamp("b2")), Ok(()));
        commit_alias_book(dir.path(), "team", &second)
            .await
            .unwrap_or_else(|error| panic!("{error}"));

        let log = read_alias_log(dir.path(), "team")
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        let mut third = AliasBook::new(log);

        assert_eq!(
            third.remove("auth", &stamp("b3")),
            Ok(Some("module:auth".to_owned()))
        );
        commit_alias_book(dir.path(), "team", &third)
            .await
            .unwrap_or_else(|error| panic!("{error}"));

        let table = read_alias_table(dir.path(), "team")
            .await
            .unwrap_or_else(|error| panic!("{error}"));

        assert_eq!(table.resolve("auth"), "module:auth");
    }
}
