use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const CACHE_MAX_ENTRIES: usize = 512;
const CACHE_TTL: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoIdentity {
    pub root: PathBuf,
    pub origin: Option<String>,
}

struct CachedIdentity {
    identity: RepoIdentity,
    cached_at: Instant,
}

fn cache() -> &'static Mutex<HashMap<PathBuf, CachedIdentity>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, CachedIdentity>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

#[must_use]
pub fn resolve(path: &Path) -> Option<RepoIdentity> {
    if !path.is_absolute() {
        return None;
    }
    let key = aclp_hooks::adapters::command::normalize_fs_path(path);
    if let Ok(c) = cache().lock()
        && let Some(hit) = c.get(&key)
        && hit.cached_at.elapsed() < CACHE_TTL
    {
        return Some(hit.identity.clone());
    }
    let found = discover(&key)?;
    if let Ok(mut c) = cache().lock() {
        if c.len() >= CACHE_MAX_ENTRIES && !c.contains_key(&key) {
            c.clear();
        }
        c.insert(
            key,
            CachedIdentity {
                identity: found.clone(),
                cached_at: Instant::now(),
            },
        );
    }
    Some(found)
}

#[must_use]
pub fn is_static_generic_dir(path: &Path) -> bool {
    let home = aclp_hooks::adapters::command::resolve_home(None);
    aclp_hooks::adapters::command::is_static_generic_dir(path, home.as_deref())
}

#[must_use]
pub fn is_generic_dir(path: &Path) -> bool {
    let home = aclp_hooks::adapters::command::resolve_home(None);
    aclp_hooks::adapters::command::is_generic_dir(path, home.as_deref())
}

#[must_use]
pub fn canonical_name(path: &Path) -> Option<String> {
    if is_static_generic_dir(path) {
        return None;
    }
    let repo = resolve(path)?;
    if is_static_generic_dir(&repo.root) {
        return None;
    }
    aclp_hooks::adapters::command::path_basename(&repo.root.to_string_lossy())
}

fn discover(path: &Path) -> Option<RepoIdentity> {
    let (root, common) = aclp_hooks::adapters::command::git_common_dir(path)?;
    Some(RepoIdentity {
        root,
        origin: read_origin(&common),
    })
}

fn read_origin(common: &Path) -> Option<String> {
    let cfg = std::fs::read_to_string(common.join("config")).ok()?;
    let mut in_origin = false;
    for line in cfg.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            in_origin =
                t.trim_start_matches('[').trim_end_matches(']').trim() == "remote \"origin\"";
            continue;
        }
        if !in_origin {
            continue;
        }
        if let Some((k, v)) = t.split_once('=')
            && k.trim() == "url"
        {
            let url = normalize_remote(v);
            return (!url.is_empty()).then_some(url);
        }
    }
    None
}

#[must_use]
pub fn normalize_remote(raw: &str) -> String {
    let t = raw.trim().trim_end_matches('/');
    let t = t.strip_suffix(".git").unwrap_or(t);
    let (host, path) = if let Some((_, rest)) = t.split_once("://") {
        rest.split_once('/').unwrap_or((rest, ""))
    } else if let Some((h, p)) = t.split_once(':')
        && !h.contains('/')
    {
        (h, p)
    } else {
        return t.to_owned();
    };
    let host = host.rsplit_once('@').map_or(host, |(_, h)| h);
    format!(
        "{}/{}",
        host.to_ascii_lowercase(),
        path.trim_start_matches('/')
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remotes_normalize_across_ssh_and_https_forms() {
        let want = "github.com/acme/repo";
        assert_eq!(normalize_remote("git@github.com:acme/repo.git"), want);
        assert_eq!(normalize_remote("https://github.com/acme/repo"), want);
        assert_eq!(
            normalize_remote("https://tok@GitHub.com/acme/repo.git/"),
            want
        );
        assert_eq!(normalize_remote("ssh://git@github.com/acme/repo.git"), want);
        assert_eq!(normalize_remote("/srv/git/repo.git"), "/srv/git/repo");
    }

    #[test]
    fn resolves_a_linked_worktree_to_its_repo_root_and_origin() {
        let base = std::env::temp_dir().join(format!("sa-gitrepo-{}", uuid::Uuid::new_v4()));
        let repo = base.join("repo");
        let wt = base.join("wt");
        let wt_git = repo.join(".git/worktrees/wt");
        std::fs::create_dir_all(&wt_git).unwrap_or_else(|e| panic!("{e}"));
        std::fs::create_dir_all(wt.join("src")).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(
            repo.join(".git/config"),
            "[core]\n\tbare = false\n[remote \"origin\"]\n\turl = git@github.com:acme/repo.git\n",
        )
        .unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(wt_git.join("commondir"), "../..\n").unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(wt.join(".git"), format!("gitdir: {}\n", wt_git.display()))
            .unwrap_or_else(|e| panic!("{e}"));

        let want = Some(RepoIdentity {
            root: repo.clone(),
            origin: Some("github.com/acme/repo".to_owned()),
        });
        assert_eq!(resolve(&wt.join("src")), want);
        assert_eq!(resolve(&repo), want);
        assert_eq!(resolve(&base), None);
        assert_eq!(resolve(Path::new("relative/dir")), None);
        assert_eq!(canonical_name(&wt.join("src")).as_deref(), Some("repo"));
        assert_eq!(canonical_name(&repo).as_deref(), Some("repo"));
        assert_eq!(canonical_name(&base), None);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn canonical_name_and_generic_dir_handle_nested_worktrees_and_multi_repo_parents() {
        let base = std::env::temp_dir().join(format!("sa-gitrepo-gen-{}", uuid::Uuid::new_v4()));
        let repos = base.join("repos");
        let repo_a = repos.join("superaligned");
        let repo_b = repos.join("second");
        let wt = repos.join(".dk-squads-wt").join("END-5988");
        let wt_git = repo_a.join(".git/worktrees/END-5988");
        std::fs::create_dir_all(&wt_git).unwrap_or_else(|e| panic!("{e}"));
        std::fs::create_dir_all(repo_a.join("apps/web")).unwrap_or_else(|e| panic!("{e}"));
        std::fs::create_dir_all(repo_b.join(".git")).unwrap_or_else(|e| panic!("{e}"));
        std::fs::create_dir_all(&wt).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(wt_git.join("commondir"), "../..\n").unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(wt.join(".git"), format!("gitdir: {}\n", wt_git.display()))
            .unwrap_or_else(|e| panic!("{e}"));

        assert!(is_generic_dir(Path::new("/tmp")));
        assert!(is_generic_dir(Path::new("/var/tmp")));
        assert!(is_generic_dir(&repos));
        assert!(!is_generic_dir(&repo_a));
        assert_eq!(
            canonical_name(&repo_a.join("apps/web")).as_deref(),
            Some("superaligned")
        );
        assert_eq!(canonical_name(&wt).as_deref(), Some("superaligned"));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn resolve_does_not_cache_none_when_repo_is_initialized_later() {
        let base = std::env::temp_dir().join(format!("sa-gitrepo-fresh-{}", uuid::Uuid::new_v4()));
        let repo = base.join("new-repo");
        std::fs::create_dir_all(&repo).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(resolve(&repo), None);
        std::fs::create_dir_all(repo.join(".git")).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            resolve(&repo),
            Some(RepoIdentity {
                root: repo.clone(),
                origin: None,
            })
        );
        let _ = std::fs::remove_dir_all(&base);
    }
}
