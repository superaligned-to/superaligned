//! Where backups go. The engine writes through [`BackupSink`] and never knows
//! the medium: the filesystem sink ships here, and other builds supply their
//! own (an object store, say) as another `Arc<dyn BackupSink>`.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use crate::store::atomic::{atomic_write_bytes, temporary_sibling};
use crate::store::port::StoreError;

pub type BoxFut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A flat key space of `/`-separated keys, prefix-listable like an object
/// store. Writes replace whole values; a reader never sees half a value.
pub trait BackupSink: Send + Sync {
    fn put<'a>(&'a self, key: &'a str, body: &'a [u8]) -> BoxFut<'a, Result<(), StoreError>>;
    fn get<'a>(&'a self, key: &'a str) -> BoxFut<'a, Result<Option<Vec<u8>>, StoreError>>;
    /// Every key under `prefix`, sorted.
    fn list<'a>(&'a self, prefix: &'a str) -> BoxFut<'a, Result<Vec<String>, StoreError>>;
    /// The next `/`-delimited segment of every key under `prefix` (empty or
    /// ending in `/`), deduplicated and sorted: an object store's common
    /// prefixes, without walking what lies below them.
    fn dirs<'a>(&'a self, prefix: &'a str) -> BoxFut<'a, Result<Vec<String>, StoreError>>;
    /// Deleting a missing key succeeds.
    fn delete<'a>(&'a self, key: &'a str) -> BoxFut<'a, Result<(), StoreError>>;
    /// Where the sink writes, for logs and `doctor`.
    fn describe(&self) -> String;

    fn exists<'a>(&'a self, key: &'a str) -> BoxFut<'a, Result<bool, StoreError>> {
        Box::pin(async move { Ok(self.get(key).await?.is_some()) })
    }

    /// [`BackupSink::put`] from a file. The default holds the whole value in
    /// memory; a sink that can stream overrides it.
    fn put_file<'a>(&'a self, key: &'a str, src: &'a Path) -> BoxFut<'a, Result<(), StoreError>> {
        Box::pin(async move {
            let body = tokio::fs::read(src).await?;
            self.put(key, &body).await
        })
    }

    /// [`BackupSink::get`] into an owner-only file; `false` when the key is
    /// missing. The default holds the whole value in memory.
    fn get_file<'a>(&'a self, key: &'a str, dst: &'a Path) -> BoxFut<'a, Result<bool, StoreError>> {
        Box::pin(async move {
            let Some(body) = self.get(key).await? else {
                return Ok(false);
            };
            if let Some(parent) = dst.parent() {
                private_dirs(parent)?;
            }
            atomic_write_bytes(dst, &body).await?;
            Ok(true)
        })
    }
}

pub type SharedSink = Arc<dyn BackupSink>;

/// Creates `dir` and its missing parents owner-only.
pub fn private_dirs(dir: &Path) -> Result<(), StoreError> {
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        b.mode(0o700);
    }
    b.create(dir).map_err(StoreError::from)
}

/// Keys stay portable across media: relative, no empty, `.` or `..` segments.
pub fn check_key(key: &str) -> Result<(), StoreError> {
    let ok = !key.is_empty()
        && !key.contains('\\')
        && key
            .split('/')
            .all(|s| !s.is_empty() && s != "." && s != "..");
    if ok {
        Ok(())
    } else {
        Err(StoreError::message(format!("invalid backup key: {key:?}")))
    }
}

pub struct FsSink {
    root: PathBuf,
}

impl FsSink {
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    fn path(&self, key: &str) -> Result<PathBuf, StoreError> {
        check_key(key)?;
        Ok(key.split('/').fold(self.root.clone(), |p, s| p.join(s)))
    }
}

async fn walk(root: &Path, dir: PathBuf, out: &mut Vec<String>) -> Result<(), StoreError> {
    let mut stack = vec![dir];
    while let Some(dir) = stack.pop() {
        let mut rd = match tokio::fs::read_dir(&dir).await {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        while let Some(entry) = rd.next_entry().await? {
            let p = entry.path();
            let ty = entry.file_type().await?;
            if ty.is_dir() {
                stack.push(p);
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if !ty.is_file() || name.ends_with(".tmp") {
                continue;
            }
            let Ok(rel) = p.strip_prefix(root) else {
                continue;
            };
            let key: Vec<String> = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect();
            out.push(key.join("/"));
        }
    }
    Ok(())
}

impl BackupSink for FsSink {
    fn put<'a>(&'a self, key: &'a str, body: &'a [u8]) -> BoxFut<'a, Result<(), StoreError>> {
        Box::pin(async move {
            let p = self.path(key)?;
            if let Some(parent) = p.parent() {
                private_dirs(parent)?;
            }
            atomic_write_bytes(&p, body).await
        })
    }

    fn get<'a>(&'a self, key: &'a str) -> BoxFut<'a, Result<Option<Vec<u8>>, StoreError>> {
        Box::pin(async move {
            match tokio::fs::read(self.path(key)?).await {
                Ok(b) => Ok(Some(b)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(e.into()),
            }
        })
    }

    fn list<'a>(&'a self, prefix: &'a str) -> BoxFut<'a, Result<Vec<String>, StoreError>> {
        Box::pin(async move {
            let dir = match prefix.rsplit_once('/') {
                Some((head, _)) => self.path(head)?,
                None => self.root.clone(),
            };
            let mut out = Vec::new();
            walk(&self.root, dir, &mut out).await?;
            out.retain(|k| k.starts_with(prefix));
            out.sort();
            Ok(out)
        })
    }

    fn dirs<'a>(&'a self, prefix: &'a str) -> BoxFut<'a, Result<Vec<String>, StoreError>> {
        Box::pin(async move {
            let dir = match prefix.strip_suffix('/') {
                Some(head) => self.path(head)?,
                None if prefix.is_empty() => self.root.clone(),
                None => return Err(StoreError::message("a dirs prefix is empty or ends in /")),
            };
            let mut rd = match tokio::fs::read_dir(&dir).await {
                Ok(rd) => rd,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
                Err(e) => return Err(e.into()),
            };
            let mut out = Vec::new();
            while let Some(entry) = rd.next_entry().await? {
                if entry.file_type().await?.is_dir() {
                    out.push(entry.file_name().to_string_lossy().into_owned());
                }
            }
            out.sort();
            Ok(out)
        })
    }

    fn exists<'a>(&'a self, key: &'a str) -> BoxFut<'a, Result<bool, StoreError>> {
        Box::pin(async move { Ok(tokio::fs::try_exists(self.path(key)?).await?) })
    }

    fn delete<'a>(&'a self, key: &'a str) -> BoxFut<'a, Result<(), StoreError>> {
        Box::pin(async move {
            let p = self.path(key)?;
            match tokio::fs::remove_file(&p).await {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                Err(e) => return Err(e.into()),
            }
            let mut dir = p.parent().map(Path::to_path_buf);
            while let Some(d) = dir {
                if d == self.root || tokio::fs::remove_dir(&d).await.is_err() {
                    break;
                }
                dir = d.parent().map(Path::to_path_buf);
            }
            Ok(())
        })
    }

    fn describe(&self) -> String {
        format!("filesystem:{}", self.root.display())
    }

    fn put_file<'a>(&'a self, key: &'a str, src: &'a Path) -> BoxFut<'a, Result<(), StoreError>> {
        Box::pin(async move { copy_atomic(src, &self.path(key)?).await })
    }

    fn get_file<'a>(&'a self, key: &'a str, dst: &'a Path) -> BoxFut<'a, Result<bool, StoreError>> {
        Box::pin(async move {
            let p = self.path(key)?;
            if !tokio::fs::try_exists(&p).await? {
                return Ok(false);
            }
            copy_atomic(&p, dst).await?;
            Ok(true)
        })
    }
}

/// Streams `src` into an owner-only temp beside `dst`, then renames it: the
/// copy never exists with the source's mode.
async fn copy_atomic(src: &Path, dst: &Path) -> Result<(), StoreError> {
    let parent = dst
        .parent()
        .ok_or_else(|| StoreError::message("a copy target needs a parent directory"))?;
    private_dirs(parent)?;
    let tmp = temporary_sibling(dst);
    let res = async {
        let mut from = tokio::fs::File::open(src).await?;
        let mut opts = tokio::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            opts.mode(0o600);
        }
        let mut to = opts.open(&tmp).await?;
        tokio::io::copy(&mut from, &mut to).await?;
        tokio::io::AsyncWriteExt::flush(&mut to).await?;
        drop(to);
        tokio::fs::rename(&tmp, dst).await
    }
    .await;
    if let Err(e) = res {
        let _ = tokio::fs::remove_file(&tmp).await;
        return Err(e.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::tests_support::temp_dir;

    /// The behaviour every sink owes its callers.
    async fn check_contract(sink: &dyn BackupSink, scope: &str) -> Result<(), String> {
        let e = |e: StoreError| e.to_string();
        let k = |s: &str| format!("{scope}/{s}");
        let fail = |what: &str| Err(format!("sink contract: {what}"));
        if sink.get(&k("missing")).await.map_err(e)?.is_some() {
            return fail("a missing key reads as a value");
        }
        let bin: Vec<u8> = (0..=255u8).collect();
        sink.put(&k("a/one.bin"), &bin).await.map_err(e)?;
        sink.put(&k("a/two.txt"), b"two").await.map_err(e)?;
        sink.put(&k("b/three.txt"), b"three").await.map_err(e)?;
        if sink.get(&k("a/one.bin")).await.map_err(e)? != Some(bin) {
            return fail("bytes do not round-trip");
        }
        sink.put(&k("a/two.txt"), b"2").await.map_err(e)?;
        if sink.get(&k("a/two.txt")).await.map_err(e)?.as_deref() != Some(b"2".as_slice()) {
            return fail("a put does not replace the value");
        }
        if sink.list(&k("a/")).await.map_err(e)? != vec![k("a/one.bin"), k("a/two.txt")] {
            return fail("list is not the sorted keys under the prefix");
        }
        if sink.list(&k("")).await.map_err(e)?.len() != 3 {
            return fail("list misses keys under the scope");
        }
        if sink.dirs(&k("")).await.map_err(e)? != vec!["a".to_owned(), "b".to_owned()] {
            return fail("dirs is not the sorted next segments under the prefix");
        }
        if !sink.exists(&k("b/three.txt")).await.map_err(e)?
            || sink.exists(&k("b/none")).await.map_err(e)?
        {
            return fail("exists disagrees with get");
        }
        let dir =
            std::env::temp_dir().join(format!("memory-sink-contract-{}", uuid::Uuid::new_v4()));
        let src = dir.join("src.bin");
        let back = dir.join("back.bin");
        let files = async {
            atomic_write_bytes(&src, b"from a file").await.map_err(e)?;
            sink.put_file(&k("f/file.bin"), &src).await.map_err(e)?;
            if !sink.get_file(&k("f/file.bin"), &back).await.map_err(e)? {
                return Err("sink contract: a put file does not read back".to_owned());
            }
            if std::fs::read(&back).map_err(|x| x.to_string())? != b"from a file" {
                return Err("sink contract: a file does not round-trip".to_owned());
            }
            if sink.get_file(&k("f/none.bin"), &back).await.map_err(e)? {
                return Err("sink contract: a missing key reads into a file".to_owned());
            }
            sink.delete(&k("f/file.bin")).await.map_err(e)
        }
        .await;
        let _ = std::fs::remove_dir_all(&dir);
        files?;
        sink.delete(&k("a/one.bin")).await.map_err(e)?;
        sink.delete(&k("a/one.bin")).await.map_err(e)?;
        if sink.get(&k("a/one.bin")).await.map_err(e)?.is_some() {
            return fail("a deleted key still reads");
        }
        for bad in ["", "../x", "a//b", "/abs", "a/./b"] {
            if sink.put(bad, b"x").await.is_ok() {
                return fail(&format!("accepted the key {bad:?}"));
            }
        }
        for key in sink.list(&k("")).await.map_err(e)? {
            sink.delete(&key).await.map_err(e)?;
        }
        if !sink.list(&k("")).await.map_err(e)?.is_empty() {
            return fail("keys survive their delete");
        }
        Ok(())
    }

    #[tokio::test]
    async fn the_filesystem_sink_keeps_the_contract() {
        let dir = temp_dir("memory-backup-sink-");
        let sink = FsSink::new(dir.path());
        check_contract(&sink, "scope")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn directories_and_copies_are_owner_only() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = temp_dir("memory-backup-dirs-");
        let root = dir.path().join("root");
        let sink = FsSink::new(&root);
        let src = dir.path().join("src.bin");
        std::fs::write(&src, b"z").unwrap_or_else(|e| panic!("{e}"));
        std::fs::set_permissions(&src, std::fs::Permissions::from_mode(0o644))
            .unwrap_or_else(|e| panic!("{e}"));
        sink.put_file("a/b/c", &src)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let mode = |p: &Path| {
            std::fs::metadata(p)
                .unwrap_or_else(|e| panic!("{e}"))
                .permissions()
                .mode()
                & 0o777
        };
        assert_eq!(mode(&root.join("a")), 0o700);
        assert_eq!(mode(&root.join("a").join("b")), 0o700);
        assert_eq!(mode(&root.join("a").join("b").join("c")), 0o600);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn files_are_owner_only() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = temp_dir("memory-backup-mode-");
        let sink = FsSink::new(dir.path());
        sink.put("x/y", b"z")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let mode = std::fs::metadata(dir.path().join("x").join("y"))
            .unwrap_or_else(|e| panic!("{e}"))
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}
