use std::cell::{Cell, OnceCell};
use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const MAX_FILE_BYTES: u64 = 1 << 20;
const MAX_REFS: usize = 8;
const TTL: Duration = Duration::from_secs(60);

const NOT_WORKFLOW_NAMES: &[&str] = &[
    "a",
    "action",
    "actions",
    "all",
    "an",
    "another",
    "any",
    "broken",
    "ci",
    "default",
    "each",
    "entire",
    "every",
    "existing",
    "failed",
    "failing",
    "gh",
    "github",
    "its",
    "main",
    "manual",
    "my",
    "new",
    "nightly",
    "old",
    "one",
    "other",
    "our",
    "release",
    "reusable",
    "same",
    "scheduled",
    "separate",
    "that",
    "the",
    "their",
    "these",
    "this",
    "those",
    "your",
];

const PNPM_BUILTINS: &[&str] = &[
    "add",
    "approve-builds",
    "audit",
    "bin",
    "c",
    "cat-file",
    "config",
    "create",
    "dedupe",
    "deploy",
    "dlx",
    "doctor",
    "env",
    "exec",
    "fetch",
    "i",
    "import",
    "init",
    "install",
    "install-test",
    "it",
    "licenses",
    "link",
    "list",
    "ln",
    "ls",
    "outdated",
    "pack",
    "patch",
    "prune",
    "publish",
    "rb",
    "rebuild",
    "remove",
    "rm",
    "root",
    "run",
    "self-update",
    "setup",
    "store",
    "un",
    "uninstall",
    "up",
    "update",
];

pub struct Anchor {
    pub id: String,
    pub paths: Vec<String>,
    pub symbols: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RepoRefs {
    pub workflows: Vec<String>,
    pub scripts: Vec<String>,
    pub toolchains: Vec<String>,
}

impl RepoRefs {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.workflows.is_empty() && self.scripts.is_empty() && self.toolchains.is_empty()
    }
}

#[derive(Clone)]
struct Workflows {
    files: Vec<String>,
    names: Vec<String>,
}

type Entries = HashMap<(PathBuf, String), (Instant, Option<String>)>;

#[derive(Default)]
struct CacheInner {
    anchors: HashMap<PathBuf, Entries>,
    repo_refs: HashMap<PathBuf, Entries>,
    workflows: HashMap<PathBuf, (Instant, Option<Workflows>)>,
}

#[derive(Default)]
pub struct Cache(Mutex<CacheInner>);

struct RepoContext<'a> {
    root: &'a Path,
    bases: Vec<&'a Path>,
    workflows: OnceCell<Option<Workflows>>,
    workflows_loaded: Cell<bool>,
    scripts: OnceCell<Option<HashSet<String>>>,
    toolchain: OnceCell<Option<String>>,
}

impl<'a> RepoContext<'a> {
    fn new(cwd: &'a Path, root: &'a Path, cached_workflows: Option<Option<Workflows>>) -> Self {
        let workflows = OnceCell::new();
        if let Some(wf) = cached_workflows {
            let _ = workflows.set(wf);
        }
        Self {
            root,
            bases: cwd
                .ancestors()
                .take_while(|a| a.starts_with(root))
                .collect(),
            workflows,
            workflows_loaded: Cell::new(false),
            scripts: OnceCell::new(),
            toolchain: OnceCell::new(),
        }
    }

    fn workflows(&self) -> Option<&Workflows> {
        self.workflows
            .get_or_init(|| {
                self.workflows_loaded.set(true);
                load_workflows(self.root)
            })
            .as_ref()
    }

    fn scripts(&self) -> Option<&HashSet<String>> {
        self.scripts
            .get_or_init(|| load_scripts(&self.bases))
            .as_ref()
    }

    fn toolchain(&self) -> Option<&str> {
        self.toolchain
            .get_or_init(|| toolchain_channel(self.root))
            .as_deref()
    }

    fn stale_reason(&self, refs: &RepoRefs) -> Option<String> {
        if !refs.workflows.is_empty()
            && let Some(wf) = self.workflows()
            && let Some(w) = refs.workflows.iter().find(|w| {
                let lower = w.to_ascii_lowercase();
                let stem = yaml_stem(&lower);
                !self.bases.iter().any(|b| b.join(&lower).exists())
                    && !wf.files.iter().any(|f| yaml_stem(f).contains(stem))
                    && !wf.names.iter().any(|n| n.contains(stem))
            })
        {
            return Some(format!("stale: workflow {w} not found"));
        }
        if !refs.scripts.is_empty()
            && let Some(scripts) = self.scripts()
            && let Some(s) = refs.scripts.iter().find(|s| !scripts.contains(s.as_str()))
        {
            return Some(format!("stale: pnpm script {s} not found"));
        }
        if !refs.toolchains.is_empty()
            && let Some(channel) = self.toolchain()
            && !refs.toolchains.iter().any(|t| t == channel)
        {
            return Some(format!(
                "stale: toolchain {} != {channel}",
                refs.toolchains.join(", ")
            ));
        }
        None
    }

    fn newly_loaded_workflows(self) -> Option<Option<Workflows>> {
        self.workflows_loaded
            .get()
            .then(|| self.workflows.into_inner().flatten())
    }
}

#[must_use]
pub fn check(cache: &Cache, cwd: &Path, anchors: &[Anchor]) -> Vec<(String, String)> {
    let Some(root) = repo_root(cwd) else {
        return Vec::new();
    };
    let now = Instant::now();
    let mut out: Vec<(String, Option<String>)> = Vec::new();
    let mut misses: Vec<&Anchor> = Vec::new();
    {
        let inner = cache
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entries = inner.anchors.get(&root);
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
        let mut inner = cache
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entries = inner.anchors.entry(root).or_default();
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
pub fn check_repo_refs(
    cache: &Cache,
    cwd: &Path,
    items: &[(String, String)],
) -> Vec<(String, String)> {
    let Some(root) = repo_root(cwd) else {
        return Vec::new();
    };
    let now = Instant::now();
    let mut out: Vec<(String, Option<String>)> = Vec::new();
    let mut misses: Vec<(&str, &str)> = Vec::new();
    let cached_workflows: Option<Option<Workflows>>;
    {
        let inner = cache
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entries = inner.repo_refs.get(&root);
        for (id, content) in items {
            match entries
                .and_then(|e| e.get(&(cwd.to_path_buf(), id.clone())))
                .filter(|(t, _)| now.duration_since(*t) < TTL)
            {
                Some((_, r)) => out.push((id.clone(), r.clone())),
                None => misses.push((id.as_str(), content.as_str())),
            }
        }
        cached_workflows = inner
            .workflows
            .get(&root)
            .filter(|(t, _)| now.duration_since(*t) < TTL)
            .map(|(_, wf)| wf.clone());
    }
    let ctx = RepoContext::new(cwd, &root, cached_workflows);
    let fresh: Vec<(String, Option<String>)> = misses
        .into_iter()
        .map(|(id, content)| {
            let refs = repo_refs(content);
            let reason = if refs.is_empty() {
                None
            } else {
                ctx.stale_reason(&refs)
            };
            (id.to_owned(), reason)
        })
        .collect();
    let loaded_workflows = ctx.newly_loaded_workflows();
    if !fresh.is_empty() || loaded_workflows.is_some() {
        let mut inner = cache
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !fresh.is_empty() {
            let entries = inner.repo_refs.entry(root.clone()).or_default();
            entries.retain(|_, (t, _)| now.duration_since(*t) < TTL);
            for (id, r) in &fresh {
                entries.insert((cwd.to_path_buf(), id.clone()), (now, r.clone()));
            }
        }
        if let Some(wf) = loaded_workflows {
            inner
                .workflows
                .retain(|_, (t, _)| now.duration_since(*t) < TTL);
            inner.workflows.insert(root, (now, wf));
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
#[must_use]
fn stale_repo_reason(cwd: &Path, root: &Path, refs: &RepoRefs) -> Option<String> {
    let ctx = RepoContext::new(cwd, root, None);
    ctx.stale_reason(refs)
}

#[must_use]
pub fn repo_refs(content: &str) -> RepoRefs {
    let lower = content.to_ascii_lowercase();
    let toks = tokens(content);
    let words = tokens(&lower);
    let ci = words
        .iter()
        .any(|w| w.starts_with("workflow") || *w == "ci" || *w == "github-actions");
    let ticks: Vec<usize> = content.match_indices('`').map(|(i, _)| i).collect();
    let in_code = |t: &str| {
        let o = t.as_ptr() as usize - content.as_ptr() as usize;
        ticks
            .as_chunks::<2>()
            .0
            .iter()
            .any(|[a, b]| *a < o && o < *b)
    };
    let same_code_span = |a_tok: &str, b_tok: &str| {
        let o1 = a_tok.as_ptr() as usize - content.as_ptr() as usize;
        let o2 = b_tok.as_ptr() as usize - content.as_ptr() as usize;
        ticks
            .as_chunks::<2>()
            .0
            .iter()
            .any(|[a, b]| *a < o1 && o2 < *b)
    };
    let near_ci = |i: usize| {
        words[i.saturating_sub(3)..(i + 3).min(words.len())]
            .iter()
            .any(|w| matches!(*w, "ci" | "actions" | "github-actions"))
    };
    let mut out = RepoRefs::default();
    for (i, tok) in toks.iter().enumerate() {
        if ci && is_yaml_name(tok) {
            push_unique(&mut out.workflows, tok);
        }
        if ci
            && i > 0
            && words
                .get(i)
                .is_some_and(|w| *w == "workflow" || *w == "workflows")
            && let Some(name) = workflow_name(toks[i - 1])
            && (name.contains(['-', '_']) || in_code(toks[i - 1]) || near_ci(i))
        {
            push_unique(&mut out.workflows, &name);
        }
        if *tok == "pnpm"
            && let Some(s) = script_name(&toks[i + 1..])
            && (toks.get(i + 1).is_some_and(|n| *n == "run") || same_code_span(tok, s))
        {
            push_unique(&mut out.scripts, s);
        }
    }
    let rust_context = words
        .iter()
        .any(|w| w.starts_with("toolchain") || matches!(*w, "rust" | "rustc" | "rustup"));
    for tok in &toks {
        if is_nightly_pin(tok) || (rust_context && is_toolchain_pin(tok)) {
            push_unique(&mut out.toolchains, tok);
        }
    }
    out
}

#[must_use]
pub fn repo_anchor_applies(
    mem_ws: Option<&str>,
    content: &str,
    scope_ws: Option<&str>,
    cwd: Option<&Path>,
) -> bool {
    if mem_ws.is_some() {
        return mem_ws == scope_ws;
    }
    let derived;
    let ws = match scope_ws.map(str::trim).filter(|w| w.len() >= 3) {
        Some(w) => w,
        None => {
            derived = cwd
                .and_then(repo_root)
                .and_then(|r| r.file_name().and_then(|n| n.to_str()).map(str::to_owned));
            let Some(w) = derived.as_deref().map(str::trim).filter(|w| w.len() >= 3) else {
                return false;
            };
            w
        }
    };
    contains_ascii_ident(content, ws)
}

fn contains_ascii_ident(haystack: &str, needle: &str) -> bool {
    let h = haystack.to_ascii_lowercase();
    let n = needle.to_ascii_lowercase();
    let hb = h.as_bytes();
    let nlen = n.len();
    let is_ident = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_');
    let mut from = 0usize;
    while let Some(rel) = h[from..].find(&n) {
        let start = from + rel;
        let end = start + nlen;
        let left_ok = start == 0 || !is_ident(hb[start - 1]);
        let right_ok = end == hb.len() || !is_ident(hb[end]);
        if left_ok && right_ok {
            return true;
        }
        from = start + 1;
    }
    false
}

fn tokens(content: &str) -> Vec<&str> {
    content
        .split(|c: char| {
            c.is_whitespace()
                || matches!(
                    c,
                    ',' | ';' | '(' | ')' | '[' | ']' | '<' | '>' | '"' | '\''
                )
        })
        .map(|t| {
            t.trim_start_matches(['`', '*', '{', '}'])
                .trim_end_matches(['`', '*', '{', '}', '.', ':', '!', '?'])
        })
        .filter(|t| !t.is_empty())
        .collect()
}

fn push_unique(list: &mut Vec<String>, v: &str) {
    if list.len() < MAX_REFS && !list.iter().any(|x| x == v) {
        list.push(v.to_owned());
    }
}

fn is_yaml_name(tok: &str) -> bool {
    !tok.contains('/')
        && tok
            .strip_suffix(".yml")
            .or_else(|| tok.strip_suffix(".yaml"))
            .is_some_and(|stem| {
                !stem.is_empty()
                    && stem
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
            })
}

fn workflow_name(tok: &str) -> Option<String> {
    let name = tok.to_ascii_lowercase();
    let ok = name.len() >= 2
        && name.bytes().any(|b| b.is_ascii_alphabetic())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        && !NOT_WORKFLOW_NAMES.contains(&name.as_str());
    ok.then_some(name)
}

fn script_name<'a>(rest: &[&'a str]) -> Option<&'a str> {
    let first = *rest.first()?;
    let name = if first == "run" { *rest.get(1)? } else { first };
    let valid = !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'_' | b'-' | b'.'));
    (valid && !PNPM_BUILTINS.contains(&name)).then_some(name)
}

fn is_nightly_pin(tok: &str) -> bool {
    let Some(date) = tok.strip_prefix("nightly-") else {
        return false;
    };
    let parts: Vec<&str> = date.split('-').collect();
    parts.len() == 3
        && [4, 2, 2]
            .iter()
            .zip(&parts)
            .all(|(n, p)| p.len() == *n && p.bytes().all(|b| b.is_ascii_digit()))
}

fn is_toolchain_pin(tok: &str) -> bool {
    if is_nightly_pin(tok) {
        return true;
    }
    let parts: Vec<&str> = tok.split('.').collect();
    parts.len() == 3
        && parts[0] == "1"
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

fn yaml_stem(name: &str) -> &str {
    name.strip_suffix(".yml")
        .or_else(|| name.strip_suffix(".yaml"))
        .unwrap_or(name)
}

fn load_workflows(root: &Path) -> Option<Workflows> {
    let entries = std::fs::read_dir(root.join(".github/workflows")).ok()?;
    let (files, names): (Vec<String>, Vec<String>) = entries
        .flatten()
        .map(|e| {
            let path = e.path();
            let name = path
                .metadata()
                .is_ok_and(|m| m.is_file() && m.len() <= MAX_FILE_BYTES)
                .then(|| std::fs::read_to_string(&path).ok())
                .flatten()
                .and_then(|raw| {
                    raw.lines()
                        .find_map(|l| l.strip_prefix("name:"))
                        .map(|n| n.trim().trim_matches(['"', '\'']).to_ascii_lowercase())
                })
                .unwrap_or_default();
            (e.file_name().to_string_lossy().to_ascii_lowercase(), name)
        })
        .unzip();
    Some(Workflows { files, names })
}

fn load_scripts(bases: &[&Path]) -> Option<HashSet<String>> {
    let raw = bases
        .iter()
        .find_map(|b| std::fs::read_to_string(b.join("package.json")).ok())?;
    let val = serde_json::from_str::<serde_json::Value>(&raw).ok()?;
    Some(
        val.get("scripts")
            .and_then(serde_json::Value::as_object)
            .map(|obj| obj.keys().cloned().collect())
            .unwrap_or_default(),
    )
}

fn toolchain_channel(root: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(root.join("rust-toolchain.toml"))
        .or_else(|_| std::fs::read_to_string(root.join("rust-toolchain")))
        .ok()?;
    match toml::from_str::<toml::Table>(&raw) {
        Ok(t) => t
            .get("toolchain")?
            .get("channel")?
            .as_str()
            .map(str::to_owned),
        Err(_) => Some(raw.trim().to_owned()).filter(|c| !c.is_empty() && !c.contains('\n')),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("sa-anchors-{}", uuid::Uuid::new_v4()));
        for d in [".git", ".github/workflows", "src/nested", "web"] {
            std::fs::create_dir_all(dir.join(d)).unwrap_or_else(|e| panic!("{e}"));
        }
        for (f, body) in [
            (".github/workflows/ci.yml", "name: CI\n"),
            (
                ".github/workflows/release-please.yaml",
                "name: \"Publish Packages\"\n",
            ),
            ("src/retry.rs", "pub fn run_update() {}\n"),
            ("compose.yml", "services: {}\n"),
            ("rust-toolchain.toml", "[toolchain]\nchannel = \"1.98.0\"\n"),
            ("package.json", r#"{"scripts":{"fmt":"x","check:all":"y"}}"#),
            ("web/package.json", r#"{"scripts":{"dev":"vite"}}"#),
        ] {
            std::fs::write(dir.join(f), body).unwrap_or_else(|e| panic!("{e}"));
        }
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
            stale_reason(&dir, &dir, &v(&[".github/workflows/ci.yml"]), &[]),
            None
        );
        assert_eq!(
            stale_reason(&dir, &dir, &v(&[".github/workflows/ui.yml"]), &[]).as_deref(),
            Some("stale: .github/workflows/ui.yml not found")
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

    #[test]
    fn repo_refs_extracts_workflow_names_only_in_ci_context() {
        let r = repo_refs(
            "The ui-qa workflow, the `runner` workflow, the CI deploy workflow and the nightly_e2e workflows run ui.yml and telegram.yml.",
        );
        assert_eq!(
            r.workflows,
            v(&[
                "ui-qa",
                "runner",
                "deploy",
                "nightly_e2e",
                "ui.yml",
                "telegram.yml"
            ])
        );
        for prose in [
            "Follow the git workflow: branch first.",
            "The PR workflow needs a review.",
            "Use the squad workflow and the review workflow.",
        ] {
            assert!(repo_refs(prose).workflows.is_empty(), "{prose}");
        }
        assert!(
            repo_refs("Compose lives in compose.yml")
                .workflows
                .is_empty()
        );
        assert!(
            repo_refs("The CI workflow and this workflow")
                .workflows
                .is_empty()
        );
    }

    #[test]
    fn repo_refs_extracts_pnpm_scripts_and_skips_builtins() {
        let r = repo_refs(
            "Run `pnpm run check:ui`, then pnpm fmt; pnpm install and pnpm --filter web dev. Run `pnpm lint`.",
        );
        assert_eq!(r.scripts, v(&["check:ui", "lint"]));
        for prose in [
            "Always use pnpm only, never npm.",
            "Use pnpm and biome.",
            "pnpm is the package manager.",
            "Use `pnpm` only.",
            "Use `pnpm` `biome`.",
        ] {
            assert!(repo_refs(prose).scripts.is_empty(), "{prose}");
        }
    }

    #[test]
    fn repo_refs_extracts_bare_nightly_and_rust_context_toolchain_pins() {
        let r = repo_refs("CI uses the nightly-2026-06-20 toolchain, not 1.98.0.");
        assert_eq!(r.toolchains, v(&["nightly-2026-06-20", "1.98.0"]));
        let bare = repo_refs(
            "The superaligned Rust workspace is Rust 2024 on nightly-2026-06-20 and denies unwrap_used.",
        );
        assert_eq!(bare.toolchains, v(&["nightly-2026-06-20"]));
        let rust_semver = repo_refs("Workspace pins Rust 1.98.0.");
        assert_eq!(rust_semver.toolchains, v(&["1.98.0"]));
        assert!(repo_refs("Released 1.2.3 on Tuesday").toolchains.is_empty());
    }

    #[test]
    fn repo_anchor_applies_matches_workspace_or_untagged_repo_mention() {
        assert!(repo_anchor_applies(
            Some("superaligned"),
            "anything",
            Some("superaligned"),
            None
        ));
        assert!(!repo_anchor_applies(
            Some("endurance"),
            "The superaligned Rust workspace",
            Some("superaligned"),
            None
        ));
        assert!(repo_anchor_applies(
            None,
            "The superaligned Rust workspace is Rust 2024 on nightly-2026-06-20.",
            Some("superaligned"),
            None
        ));
        assert!(!repo_anchor_applies(
            None,
            "The superaligned-platform repo uses pnpm.",
            Some("superaligned"),
            None
        ));
        assert!(!repo_anchor_applies(
            None,
            "Generic note",
            Some("superaligned"),
            None
        ));
        let dir = std::env::temp_dir()
            .join(format!("sa-anchor-cwd-{}", uuid::Uuid::new_v4()))
            .join("superaligned");
        std::fs::create_dir_all(dir.join(".git")).unwrap_or_else(|e| panic!("{e}"));
        assert!(repo_anchor_applies(
            None,
            "The superaligned Rust workspace is Rust 2024 on nightly-2026-06-20.",
            None,
            Some(&dir)
        ));
        let _ = std::fs::remove_dir_all(dir.parent().unwrap_or(&dir));
    }

    #[test]
    fn stale_repo_reason_checks_workflow_files_and_names() {
        let dir = repo();
        let check = |w: &[&str]| {
            stale_repo_reason(
                &dir,
                &dir,
                &RepoRefs {
                    workflows: v(w),
                    ..RepoRefs::default()
                },
            )
        };
        assert_eq!(
            check(&[
                "ci.yml",
                "ci.yaml",
                "ci",
                "release-please.yaml",
                "publish",
                "compose.yml"
            ]),
            None
        );
        assert_eq!(
            check(&["ui-qa"]).as_deref(),
            Some("stale: workflow ui-qa not found")
        );
        assert_eq!(
            check(&["telegram.yml"]).as_deref(),
            Some("stale: workflow telegram.yml not found")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stale_repo_reason_checks_scripts_in_the_nearest_package_json() {
        let dir = repo();
        let r = |s: &[&str]| RepoRefs {
            scripts: v(s),
            ..RepoRefs::default()
        };
        assert_eq!(
            stale_repo_reason(&dir, &dir, &r(&["fmt", "check:all"])),
            None
        );
        assert_eq!(
            stale_repo_reason(&dir, &dir, &r(&["check:ui"])).as_deref(),
            Some("stale: pnpm script check:ui not found")
        );
        assert_eq!(
            stale_repo_reason(&dir.join("web"), &dir, &r(&["dev"])),
            None
        );
        assert!(stale_repo_reason(&dir.join("web"), &dir, &r(&["fmt"])).is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stale_repo_reason_compares_the_toolchain_pin_with_the_channel() {
        let dir = repo();
        let r = |t: &[&str]| RepoRefs {
            toolchains: v(t),
            ..RepoRefs::default()
        };
        assert_eq!(stale_repo_reason(&dir, &dir, &r(&["1.98.0"])), None);
        assert_eq!(
            stale_repo_reason(&dir, &dir, &r(&["nightly-2026-06-20"])).as_deref(),
            Some("stale: toolchain nightly-2026-06-20 != 1.98.0")
        );
        std::fs::remove_file(dir.join("rust-toolchain.toml")).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            stale_repo_reason(&dir, &dir, &r(&["nightly-2026-06-20"])),
            None
        );
        std::fs::write(dir.join("rust-toolchain"), "nightly-2026-06-20\n")
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            stale_repo_reason(&dir, &dir, &r(&["nightly-2026-06-20"])),
            None
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn check_repo_refs_caches_workflows_per_repo_root_and_skips_non_repos() {
        let a = repo();
        let b = repo();
        let cache = Cache::default();
        let first = vec![("m1".to_owned(), "CI runs ci.yml on push.".to_owned())];
        assert!(check_repo_refs(&cache, &a, &first).is_empty());
        std::fs::remove_file(a.join(".github/workflows/ci.yml")).unwrap_or_else(|e| panic!("{e}"));
        std::fs::remove_file(b.join(".github/workflows/ci.yml")).unwrap_or_else(|e| panic!("{e}"));
        let second = vec![("m2".to_owned(), "CI runs ci.yml on PRs.".to_owned())];
        assert!(check_repo_refs(&cache, &a, &second).is_empty());
        assert_eq!(
            check_repo_refs(&cache, &b, &second),
            vec![(
                "m2".to_owned(),
                "stale: workflow ci.yml not found".to_owned()
            )]
        );
        assert_eq!(check_repo_refs(&Cache::default(), &a, &second).len(), 1);

        let norepo =
            std::env::temp_dir().join(format!("sa-anchors-norepo-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&norepo).unwrap_or_else(|e| panic!("{e}"));
        let items = vec![("m".to_owned(), "Run pnpm run gone in CI".to_owned())];
        assert!(check_repo_refs(&cache, &norepo, &items).is_empty());
        let _ = std::fs::remove_dir_all(&a);
        let _ = std::fs::remove_dir_all(&b);
        let _ = std::fs::remove_dir_all(&norepo);
    }
}
