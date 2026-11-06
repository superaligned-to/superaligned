use std::path::{Path, PathBuf};

pub struct TempDir {
    path: PathBuf,
}

impl TempDir {
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

#[must_use]
pub fn temp_dir(prefix: &str) -> TempDir {
    let path = std::env::temp_dir().join(format!("{prefix}{}", uuid::Uuid::new_v4()));
    if let Err(error) = std::fs::create_dir_all(&path) {
        panic!("failed to create {}: {error}", path.display());
    }
    TempDir { path }
}
