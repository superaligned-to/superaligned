//! Idempotency fingerprints: the "have we already processed this" check the
//! write path runs before doing work.
//!
//!
//! The store keeps one marker row per fingerprint, so a check reads one row
//! and memory stays bounded. `state/idempotency.jsonl` is the older log shape
//! and is still read, so fingerprints recorded before the markers count.
//! `state/write-locks/<sha256(namespace)>` names the per-namespace write lock.

use std::path::{Path, PathBuf};

use crate::store::locator::sha256_hex;
use crate::store::port::StoreError;
use crate::store::registry::{read_state, write_state_file};

#[must_use]
pub fn idempotency_path(data_dir: &Path) -> PathBuf {
    data_dir.join("state").join("idempotency.jsonl")
}

#[must_use]
pub fn write_lock_path(data_dir: &Path, namespace: &str) -> PathBuf {
    data_dir
        .join("state")
        .join("write-locks")
        .join(sha256_hex(namespace))
}

fn marker_path(data_dir: &Path, fingerprint: &str) -> PathBuf {
    data_dir
        .join("state")
        .join("idempotency")
        .join(sha256_hex(fingerprint))
}

pub async fn has_fingerprint(data_dir: &Path, fingerprint: &str) -> Result<bool, StoreError> {
    if read_state(&marker_path(data_dir, fingerprint))
        .await?
        .is_some()
    {
        return Ok(true);
    }
    let raw = read_state(&idempotency_path(data_dir)).await?;
    Ok(raw.is_some_and(|body| body.split('\n').any(|line| line.trim() == fingerprint)))
}

pub async fn record_fingerprint(data_dir: &Path, fingerprint: &str) -> Result<(), StoreError> {
    write_state_file(&marker_path(data_dir, fingerprint), "1").await
}

/// Reads the stored idempotency marker payload for `fingerprint`, if one exists.
pub async fn read_fingerprint_payload(
    data_dir: &Path,
    fingerprint: &str,
) -> Result<Option<String>, StoreError> {
    read_state(&marker_path(data_dir, fingerprint)).await
}

/// Records an idempotency marker with an associated serialized payload.
pub async fn record_fingerprint_payload(
    data_dir: &Path,
    fingerprint: &str,
    payload: &str,
) -> Result<(), StoreError> {
    write_state_file(&marker_path(data_dir, fingerprint), payload).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::registry::append_state_file;

    #[tokio::test]
    async fn a_fingerprint_in_the_older_log_still_counts() {
        let dir = crate::store::tests_support::temp_store("memory-idempotency-log-");
        append_state_file(&idempotency_path(dir.path()), "old-fp\n")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(
            has_fingerprint(dir.path(), "old-fp")
                .await
                .unwrap_or_else(|e| panic!("{e}"))
        );
    }

    #[tokio::test]
    async fn a_recorded_fingerprint_is_found_and_an_unknown_one_is_not() {
        let dir = crate::store::tests_support::temp_store("memory-idempotency-");
        assert!(
            !has_fingerprint(dir.path(), "fp-1")
                .await
                .unwrap_or_else(|e| panic!("{e}"))
        );
        record_fingerprint(dir.path(), "fp-1")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        record_fingerprint(dir.path(), "fp-2")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(
            has_fingerprint(dir.path(), "fp-1")
                .await
                .unwrap_or_else(|e| panic!("{e}"))
        );
        assert!(
            !has_fingerprint(dir.path(), "fp-3")
                .await
                .unwrap_or_else(|e| panic!("{e}"))
        );
        assert!(
            read_state(&idempotency_path(dir.path()))
                .await
                .unwrap_or_else(|e| panic!("{e}"))
                .is_none()
        );
    }

    #[test]
    fn the_write_lock_file_name_is_the_namespace_digest() {
        let path = write_lock_path(Path::new("/data"), "default");
        assert_eq!(
            path,
            Path::new("/data/state/write-locks")
                .join("37a8eec1ce19687d132fe29051dca629d164e2c4958ba141d5f4133a33f0688f")
        );
        // Different namespaces must not collide onto one lock file, or two
        // writers would share a lock they think they own.
        assert_ne!(
            write_lock_path(Path::new("/data"), "alpha"),
            write_lock_path(Path::new("/data"), "beta")
        );
    }

    #[tokio::test]
    async fn payload_fingerprints_round_trip_and_count_as_present() {
        let dir = crate::store::tests_support::temp_store("memory-idempotency-payload-");
        assert!(
            read_fingerprint_payload(dir.path(), "batch-1")
                .await
                .unwrap_or_else(|e| panic!("{e}"))
                .is_none()
        );
        record_fingerprint_payload(dir.path(), "batch-1", r#"{"revision":"1"}"#)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(
            has_fingerprint(dir.path(), "batch-1")
                .await
                .unwrap_or_else(|e| panic!("{e}"))
        );
        assert_eq!(
            read_fingerprint_payload(dir.path(), "batch-1")
                .await
                .unwrap_or_else(|e| panic!("{e}"))
                .as_deref(),
            Some(r#"{"revision":"1"}"#)
        );
    }
}
