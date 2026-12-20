use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const MAX_FILE_BYTES: u64 = 1 << 20;
const TTL: Duration = Duration::from_secs(60);

pub struct Anchor {
    pub id: String,
    pub paths: Vec<String>,
    pub symbols: Vec<String>,
}

type Entries = HashMap<(PathBuf, String), (Instant, Option<String>)>;

#[derive(Default)]
pub struct Cache(Mutex<HashMap<PathBuf, Entries>>);

#[must_use]
pub fn check(cache: &Cache, cwd: &Path, anchors: &[Anchor]) -> Vec<(String, String)> {
    let Some(root) = repo_root(cwd) else {
        return Vec::new();
    };
    let now = Instant::now();
    let mut out: Vec<(String, Option<String>)> = Vec::new();
    let mut misses: Vec<&Anchor> = Vec::new();
    {
        let map = cache
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entries = map.get(&root);
        for a in anchors {
            match entries
                .and_then(|e| e.get(&(cwd.to_path_buf(), a.id.clone())))
                .filter(|(t, _)| now.duration_since(*t) < TTL)
            {
                Some((_, r)) => out.push((a.id.clone(), r.clone())),
                None => misses.push(a),
            }
        }
    }
    let fresh: Vec<(String, Option<String>)> = misses
        .into_iter()
        .map(|a| (a.id.clone(), stale_reason(cwd, &root, &a.paths, &a.symbols)))
        .collect();
    if !fresh.is_empty() {
        let mut map = cache
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entries = map.entry(root).or_default();
        entries.retain(|_, (t, _)| now.duration_since(*t) < TTL);
        for (id, r) in &fresh {
            entries.insert((cwd.to_path_buf(), id.clone()), (now, r.clone()));
        }
    }
    out.into_iter()
        .chain(fresh)
        .filter_map(|(id, r)| r.map(|r| (id, r)))
        .collect()
}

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
        let Some(f) = bases.iter().map(|b| b.join(p)).find(|f| f.exists()) else {
            return Some(format!("stale: {p} not found"));
        };
        files.push(f);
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
    fn stale_reason_reports_paths_only_in_a_sibling_package() {
        let dir = repo();
        let pkg = dir.join("sub/pkg/src");
        std::fs::create_dir_all(&pkg).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(pkg.join("x.rs"), "pub fn run_x() {}\n").unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            stale_reason(&dir, &dir, &v(&["src/x.rs"]), &v(&["run_x"])).as_deref(),
            Some("stale: src/x.rs not found")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn check_reuses_cached_results_per_repo_root() {
        let a = repo();
        let b = repo();
        let anchors = [Anchor {
            id: "m1".to_owned(),
            paths: v(&["src/retry.rs"]),
            symbols: v(&["run_update"]),
        }];
        let cache = Cache::default();
        assert!(check(&cache, &a, &anchors).is_empty());
        std::fs::remove_file(a.join("src/retry.rs")).unwrap_or_else(|e| panic!("{e}"));
        std::fs::remove_file(b.join("src/retry.rs")).unwrap_or_else(|e| panic!("{e}"));
        assert!(check(&cache, &a, &anchors).is_empty());
        assert_eq!(
            check(&cache, &b, &anchors),
            vec![("m1".to_owned(), "stale: src/retry.rs not found".to_owned())]
        );
        assert_eq!(check(&Cache::default(), &a, &anchors).len(), 1);
        let _ = std::fs::remove_dir_all(&a);
        let _ = std::fs::remove_dir_all(&b);
    }
}
