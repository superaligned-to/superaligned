use std::path::{Component, Path, PathBuf};

const MAX_FILE_BYTES: u64 = 1 << 20;

#[must_use]
pub fn repo_root(workspace_path: &Path) -> Option<PathBuf> {
    workspace_path
        .ancestors()
        .find(|p| p.join(".git").exists())
        .map(Path::to_path_buf)
}

#[must_use]
pub fn stale_reason(root: &Path, paths: &[String], symbols: &[String]) -> Option<String> {
    let rel: Vec<&String> = paths
        .iter()
        .filter(|p| {
            Path::new(p)
                .components()
                .all(|c| matches!(c, Component::Normal(_)))
        })
        .collect();
    if let Some(p) = rel.iter().find(|p| !root.join(p).exists()) {
        return Some(format!("stale: {p} not found"));
    }
    let texts: Vec<String> = rel
        .iter()
        .map(|p| root.join(p))
        .filter(|f| {
            f.metadata()
                .is_ok_and(|m| m.is_file() && m.len() <= MAX_FILE_BYTES)
        })
        .filter_map(|f| std::fs::read_to_string(f).ok())
        .collect();
    if texts.is_empty() {
        return None;
    }
    symbols
        .iter()
        .find(|s| !texts.iter().any(|t| t.contains(s.as_str())))
        .map(|s| format!("stale: {s} not found"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("sa-anchors-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join(".git")).unwrap_or_else(|e| panic!("{e}"));
        std::fs::create_dir_all(dir.join("src/nested")).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(dir.join("src/retry.rs"), "pub fn run_update() {}\n")
            .unwrap_or_else(|e| panic!("{e}"));
        dir
    }

    fn v(xs: &[&str]) -> Vec<String> {
        xs.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn repo_root_walks_up_to_the_git_dir() {
        let dir = repo();
        assert_eq!(repo_root(&dir.join("src/nested")), Some(dir.clone()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stale_reason_names_the_missing_path_or_symbol() {
        let dir = repo();
        assert_eq!(
            stale_reason(&dir, &v(&["src/retry.rs"]), &v(&["run_update"])),
            None
        );
        assert_eq!(
            stale_reason(&dir, &v(&["src/retry.rs"]), &v(&["run_retry"])).as_deref(),
            Some("stale: run_retry not found")
        );
        assert_eq!(
            stale_reason(&dir, &v(&["src/gone.rs"]), &[]).as_deref(),
            Some("stale: src/gone.rs not found")
        );
        assert_eq!(
            stale_reason(&dir, &v(&["../outside.rs"]), &v(&["x_y"])),
            None
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
