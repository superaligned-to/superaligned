//! Idempotency fingerprints: the "have we already processed this" check the
//! write path runs before doing work.
//!
//! Ported from `apps/server/src/persistence/idempotency.ts`.
//! Two shapes exist and the backend decides which one is in play: a bound
//! PostgreSQL store keeps one marker row per fingerprint (bounded memory),
//! while the filesystem store scans the JSONL log — which is why the marker
//! branch is unreachable until the PostgreSQL backend is wired in. The paths
//! themselves are format: `state/idempotency.jsonl` and
//! `state/write-locks/<sha256(namespace)>`.

use std::path::{Path, PathBuf};

use crate::locator::sha256_hex;
use crate::port::{StateStoreKind, StoreError};
use crate::registry::{append_state_file, read_state, state_resource, write_state_file};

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

fn database_marker(data_dir: &Path, fingerprint: &str) -> Option<PathBuf> {
    let (store, _key) = state_resource(&idempotency_path(data_dir));
    if store.kind() != StateStoreKind::Postgres {
        return None;
    }
    Some(
        data_dir
            .join("state")
            .join("idempotency")
            .join(sha256_hex(fingerprint)),
    )
}

pub async fn has_fingerprint(data_dir: &Path, fingerprint: &str) -> Result<bool, StoreError> {
    if let Some(marker) = database_marker(data_dir, fingerprint) {
        return Ok(read_state(&marker).await?.is_some());
    }
    let raw = read_state(&idempotency_path(data_dir)).await?;
    Ok(raw.is_some_and(|body| body.split('\n').any(|line| line.trim() == fingerprint)))
}

pub async fn record_fingerprint(data_dir: &Path, fingerprint: &str) -> Result<(), StoreError> {
    if let Some(marker) = database_marker(data_dir, fingerprint) {
        return write_state_file(&marker, "1").await;
    }
    append_state_file(&idempotency_path(data_dir), &format!("{fingerprint}\n")).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_recorded_fingerprint_is_found_and_an_unknown_one_is_not() {
        let dir = crate::tests_support::temp_dir("nevermem-idempotency-");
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
        // The file is append-only JSONL, one fingerprint per line.
        let body =
            std::fs::read_to_string(idempotency_path(dir.path())).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(body, "fp-1\nfp-2\n");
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
}
