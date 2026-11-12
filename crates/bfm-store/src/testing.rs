//! Temp directories with a SQLite store bound at them, for tests that touch state paths.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::registry::StateBinding;
use crate::sqlite::{DEFAULT_FILE, SqliteStorage, SqliteStore, open_sqlite};

pub struct TempDir {
    path: PathBuf,
    bound: Option<(SqliteStore, StateBinding)>,
}

impl TempDir {
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// # Panics
    ///
    /// When the directory was not made by `temp_store`.
    #[must_use]
    pub fn storage(&self) -> SqliteStorage {
        match &self.bound {
            Some((store, _)) => store.storage(),
            None => panic!("{} has no store", self.path.display()),
        }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        self.bound = None;
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// A temp directory with a SQLite store bound at it, so state paths under it resolve.
#[must_use]
pub fn temp_dir(prefix: &str) -> TempDir {
    let path = fresh_dir(prefix);
    let store = open_sqlite(&path.join(DEFAULT_FILE)).unwrap_or_else(|e| panic!("{e}"));
    let binding = store.bind(&path);
    TempDir {
        path,
        bound: Some((store, binding)),
    }
}

/// Like `temp_dir`, for tests that only hold the path: the binding lives until the process exits.
#[must_use]
pub fn bound_dir(prefix: &str) -> PathBuf {
    let path = fresh_dir(prefix);
    drop(sqlite_at(&path));
    path
}

/// Opens a SQLite store in `dir` and binds it there until the process exits.
#[must_use]
pub fn sqlite_at(dir: &Path) -> SqliteStorage {
    static HELD: Mutex<Vec<(SqliteStore, StateBinding)>> = Mutex::new(Vec::new());
    let store = open_sqlite(&dir.join(DEFAULT_FILE)).unwrap_or_else(|e| panic!("{e}"));
    let binding = store.bind(dir);
    let storage = store.storage();
    HELD.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push((store, binding));
    storage
}

fn fresh_dir(prefix: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("{prefix}{}", uuid::Uuid::new_v4()));
    if let Err(error) = std::fs::create_dir_all(&path) {
        panic!("failed to create {}: {error}", path.display());
    }
    std::fs::canonicalize(&path).unwrap_or(path)
}
