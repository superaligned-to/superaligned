use std::path::{Component, Path, PathBuf};

const MAX_FILE_BYTES: u64 = 1 << 20;
const MAX_DIRS: usize = 5000;
const SKIP_DIRS: [&str; 2] = ["node_modules", "target"];

#[must_use]
pub fn repo_root(workspace_path: &Path) -> Option<PathBuf> {
    workspace_path
        .ancestors()
        .find(|p| p.join(".git").exists())
        .map(Path::to_path_buf)
}

#[must_use]
pub fn stale_reason(
    cwd: &Path,
    root: &Path,
    paths: &[String],
    symbols: &[String],
) -> Option<String> {
    let bases: Vec<&Path> = cwd
        .ancestors()
        .take_while(|a| a.starts_with(root))
        .collect();
    let mut files: Vec<PathBuf> = Vec::new();
    for p in paths.iter().filter(|p| {
        Path::new(p)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
    }) {
        let found = bases.iter().map(|b| b.join(p)).find(|f| f.exists());
        match found.map_or_else(|| find_below(root, p), |f| Ok(Some(f))) {
            Ok(Some(f)) => files.push(f),
            Ok(None) => return Some(format!("stale: {p} not found")),
            Err(()) => {}
        }
    }
    let texts: Vec<String> = files
        .into_iter()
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

fn find_below(root: &Path, rel: &str) -> Result<Option<PathBuf>, ()> {
    let mut queue = std::collections::VecDeque::from([root.to_path_buf()]);
    let mut seen = 0;
    while let Some(dir) = queue.pop_front() {
        seen += 1;
        if seen > MAX_DIRS {
            return Err(());
        }
        let f = dir.join(rel);
        if f.exists() {
            return Ok(Some(f));
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in entries.flatten() {
            let name = e.file_name();
            let name = name.to_string_lossy();
            if e.file_type().is_ok_and(|t| t.is_dir())
                && !name.starts_with('.')
                && !SKIP_DIRS.contains(&name.as_ref())
            {
                queue.push_back(e.path());
            }
        }
    }
    Ok(None)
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
            stale_reason(&dir, &dir, &v(&["src/retry.rs"]), &v(&["run_update"])),
            None
        );
        assert_eq!(
            stale_reason(&dir, &dir, &v(&["src/retry.rs"]), &v(&["run_retry"])).as_deref(),
            Some("stale: run_retry not found")
        );
        assert_eq!(
            stale_reason(&dir, &dir, &v(&["src/gone.rs"]), &[]).as_deref(),
            Some("stale: src/gone.rs not found")
        );
        assert_eq!(
            stale_reason(&dir, &dir, &v(&["../outside.rs"]), &v(&["x_y"])),
            None
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stale_reason_resolves_paths_relative_to_a_subdirectory() {
        let dir = repo();
        let pkg = dir.join("workers/default");
        std::fs::create_dir_all(pkg.join("src")).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(pkg.join("src/anchors.rs"), "pub fn stale_reason() {}\n")
            .unwrap_or_else(|e| panic!("{e}"));
        let cwd = pkg.join("src");
        let paths = v(&[
            "src/anchors.rs",
            "src/retry.rs",
            "workers/default/src/anchors.rs",
        ]);
        assert_eq!(
            stale_reason(&cwd, &dir, &paths, &v(&["stale_reason"])),
            None
        );
        assert_eq!(
            stale_reason(&cwd, &dir, &v(&["src/missing.rs"]), &[]).as_deref(),
            Some("stale: src/missing.rs not found")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stale_reason_finds_paths_below_the_repo_root() {
        let dir = repo();
        let pkg = dir.join("sub/pkg/src");
        std::fs::create_dir_all(&pkg).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(pkg.join("x.rs"), "pub fn run_x() {}\n").unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            stale_reason(&dir, &dir, &v(&["src/x.rs"]), &v(&["run_x"])),
            None
        );
        assert_eq!(
            stale_reason(&dir, &dir, &v(&["src/x.rs"]), &v(&["run_y"])).as_deref(),
            Some("stale: run_y not found")
        );
        assert_eq!(
            stale_reason(&dir, &dir, &v(&["src/missing.rs"]), &[]).as_deref(),
            Some("stale: src/missing.rs not found")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
