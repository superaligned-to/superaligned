use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, OnceLock};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoIdentity {
    pub root: PathBuf,
    pub origin: Option<String>,
}

fn cache() -> &'static Mutex<HashMap<PathBuf, Option<RepoIdentity>>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, Option<RepoIdentity>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

#[must_use]
pub fn resolve(path: &Path) -> Option<RepoIdentity> {
    if !path.is_absolute() {
        return None;
    }
    if let Ok(c) = cache().lock()
        && let Some(hit) = c.get(path)
    {
        return hit.clone();
    }
    let found = discover(path);
    if let Ok(mut c) = cache().lock() {
        c.insert(path.to_path_buf(), found.clone());
    }
    found
}

fn discover(path: &Path) -> Option<RepoIdentity> {
    path.ancestors().find_map(|dir| {
        let dot_git = dir.join(".git");
        let common = if dot_git.is_dir() {
            dot_git
        } else if dot_git.is_file() {
            common_dir_of(dir, &dot_git)?
        } else {
            return None;
        };
        let root = if common.file_name().is_some_and(|n| n == ".git") {
            common
                .parent()
                .map_or_else(|| dir.to_path_buf(), Path::to_path_buf)
        } else {
            dir.to_path_buf()
        };
        Some(RepoIdentity {
            root,
            origin: read_origin(&common),
        })
    })
}

fn common_dir_of(dir: &Path, dot_git_file: &Path) -> Option<PathBuf> {
    let raw = std::fs::read_to_string(dot_git_file).ok()?;
    let gitdir = raw
        .lines()
        .find_map(|l| l.trim().strip_prefix("gitdir:"))?
        .trim();
    let gitdir = normalize(&dir.join(gitdir));
    match std::fs::read_to_string(gitdir.join("commondir")) {
        Ok(c) if !c.trim().is_empty() => Some(normalize(&gitdir.join(c.trim()))),
        _ => Some(gitdir),
    }
}

fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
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
        let _ = std::fs::remove_dir_all(&base);
    }
}
