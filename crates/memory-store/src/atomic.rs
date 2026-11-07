//! The temp-then-rename write every filesystem mutation shares.
//!
//! Ported from `#atomicWrite` in `apps/server/src/storage.ts` and the write
//! path in `apps/server/src/persistence/filesystem.ts`: write a
//! UUID-suffixed sibling, rename it over the target, and remove the temp file
//! when either step fails — the target is never observed half-written and a
//! failed write leaves any previous version intact. No `fsync`: the Node
//! implementation does not call it, and adding one would change the timing
//! contract for parity's sake, not the format.
//!
//! **`flush` after `write_all`, and it is not a durability change:** tokio's
//! `fs::File` buffers writes and flushes them when the buffer fills or the
//! handle drops, so an `await` on `write_all` alone does not mean the bytes
//! reached the OS. A reader in another task — or the rename below — could then
//! observe an empty file, which is exactly the half-written state this module
//! exists to prevent (found by the settings audit, which appends a line and
//! reads it back on the next request). `flush` pushes the buffer into the OS
//! without syncing, so the timing contract is unchanged.

use std::path::{Path, PathBuf};

use tokio::io::AsyncWriteExt as _;
use uuid::Uuid;

use crate::port::StoreError;

/// The sibling temp path Node builds: `${target}.${randomUUID()}.tmp`.
#[must_use]
pub fn temporary_sibling(target: &Path) -> PathBuf {
    let mut name = target.as_os_str().to_owned();
    name.push(format!(".{}.tmp", Uuid::new_v4()));
    PathBuf::from(name)
}

/// Writes `body` to `target` atomically, creating parent directories.
pub async fn atomic_write_file(target: &Path, body: &str) -> Result<(), StoreError> {
    atomic_write_bytes(target, body.as_bytes()).await
}

/// [`atomic_write_file`] for bytes that need not be UTF-8.
pub async fn atomic_write_bytes(target: &Path, body: &[u8]) -> Result<(), StoreError> {
    let parent = target
        .parent()
        .ok_or_else(|| StoreError::message("a write target needs a parent directory"))?;
    tokio::fs::create_dir_all(parent).await?;
    let temporary = temporary_sibling(target);
    if let Err(error) = write_temporary(&temporary, body).await {
        let _ = tokio::fs::remove_file(&temporary).await;
        return Err(error);
    }
    if let Err(error) = tokio::fs::rename(&temporary, target).await {
        let _ = tokio::fs::remove_file(&temporary).await;
        return Err(error.into());
    }
    Ok(())
}

/// Creates the temp file fresh (Node's `writeFile` truncates; `create_new`
/// additionally makes a colliding UUID impossible by construction, which can
/// only happen on a UUID collision).
async fn write_temporary(temporary: &Path, body: &[u8]) -> Result<(), StoreError> {
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        options.mode(0o600);
    }
    let mut file = options.open(temporary).await?;
    file.write_all(body).await?;
    file.flush().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_temporary_sibling_sits_beside_the_target_with_a_uuid_and_tmp_suffix() {
        let temporary = temporary_sibling(Path::new("/data/state/settings.json"));
        let name = temporary
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        assert!(name.starts_with("settings.json."), "{name}");
        assert!(name.ends_with(".tmp"), "{name}");
        assert_eq!(temporary.parent(), Some(Path::new("/data/state")));
    }

    #[tokio::test]
    async fn a_write_replaces_the_target_and_leaves_no_temp_file() {
        let dir = crate::tests_support::temp_dir("memory-atomic-");
        let target = dir.path().join("state").join("settings.json");
        atomic_write_file(&target, "first")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        atomic_write_file(&target, "second")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let body = tokio::fs::read_to_string(&target)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(body, "second");
        let leftover: Vec<String> = std::fs::read_dir(target.parent().unwrap_or(dir.path()))
            .map(|entries| {
                entries
                    .filter_map(Result::ok)
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .filter(|name| name.ends_with(".tmp"))
                    .collect()
            })
            .unwrap_or_default();
        assert!(leftover.is_empty(), "temp files left behind: {leftover:?}");
    }

    #[tokio::test]
    async fn a_failed_rename_leaves_no_temp_file() {
        let dir = crate::tests_support::temp_dir("memory-atomic-fail-");
        let target = dir.path().join("blocked");
        // A non-empty directory at the target makes the rename fail.
        tokio::fs::create_dir_all(&target)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        tokio::fs::write(target.join("blocker"), "x")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let error = atomic_write_file(&target, "body").await;
        assert!(
            error.is_err(),
            "the rename must fail against a non-empty directory"
        );
        let leftovers: Vec<String> = std::fs::read_dir(dir.path())
            .map(|entries| {
                entries
                    .filter_map(Result::ok)
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .filter(|name| name.ends_with(".tmp"))
                    .collect()
            })
            .unwrap_or_default();
        assert!(
            leftovers.is_empty(),
            "temp files left behind: {leftovers:?}"
        );
    }
}
