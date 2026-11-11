//! A directory of plain files: markdown memories at `<ns>/memories/<day>/<id>.md`
//! and every state key as a file named by its key. Backups and
//! `export --format markdown` write this layout, and it is the one shape of the
//! removed filesystem store that can still be read, for `migrate-store --from-tree`.

use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};

use memory_core::frontmatter::{parse_memory, serialize_memory};
use memory_core::types::{MemoryFile, MemoryWrite};
use memory_store::locator::{js_path_cmp, memory_locator_for, path_to_locator, resolve_path};
use memory_store::port::resource_key;

fn md_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        let Ok(meta) = std::fs::symlink_metadata(&p) else {
            continue;
        };
        if meta.is_dir() {
            md_files(&p, out);
        } else if meta.is_file() && p.extension().is_some_and(|x| x == "md") {
            out.push(p);
        }
    }
}

pub fn read_memories(root: &Path) -> Result<Vec<MemoryFile>, String> {
    let root = resolve_path(root);
    let mut files = Vec::new();
    md_files(&root, &mut files);
    files.sort_by(|a, b| js_path_cmp(a, b));
    files
        .iter()
        .map(|f| {
            let raw = std::fs::read_to_string(f).map_err(|e| format!("{}: {e}", f.display()))?;
            let m = parse_memory(&raw).map_err(|e| format!("{}: {e}", f.display()))?;
            Ok(MemoryFile {
                locator: path_to_locator(&root, f),
                frontmatter: m.frontmatter,
                content: m.content,
            })
        })
        .collect()
}

fn put(path: &Path, body: &str) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    crate::private_file::write_private(&path.to_string_lossy(), body)
        .map_err(|e| format!("{}: {e}", path.display()))
}

pub fn write_memory(root: &Path, w: &MemoryWrite) -> Result<(), String> {
    let locator = memory_locator_for(&w.frontmatter).map_err(|e| e.to_string())?;
    let path = locator
        .split('/')
        .fold(resolve_path(root), |acc, part| acc.join(part));
    put(&path, &serialize_memory(&w.frontmatter, &w.content))
}

fn path_of(root: &Path, key: &str) -> Result<PathBuf, String> {
    resource_key(key).map_err(|e| e.to_string())?;
    Ok(key
        .split('/')
        .fold(resolve_path(root), |acc, p| acc.join(p)))
}

fn walk(dir: &Path, key: &str, out: &mut Vec<String>) -> Result<(), String> {
    let rd = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("{}: {e}", dir.display())),
    };
    for e in rd {
        let e = e.map_err(|e| e.to_string())?;
        let name = e.file_name().to_string_lossy().into_owned();
        let child = if key.is_empty() {
            name
        } else {
            format!("{key}/{name}")
        };
        let meta = std::fs::symlink_metadata(e.path()).map_err(|e| e.to_string())?;
        if meta.is_dir() {
            walk(&e.path(), &child, out)?;
        } else if meta.is_file() {
            out.push(child);
        }
    }
    Ok(())
}

pub fn keys(root: &Path) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    walk(&resolve_path(root), "", &mut out)?;
    out.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
    Ok(out)
}

pub fn read(root: &Path, key: &str) -> Result<Option<String>, String> {
    let path = path_of(root, key)?;
    match std::fs::read_to_string(&path) {
        Ok(body) => Ok(Some(body)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

pub fn write(root: &Path, key: &str, body: &str) -> Result<(), String> {
    put(&path_of(root, key)?, body)
}

pub fn append(root: &Path, key: &str, body: &str) -> Result<(), String> {
    let path = path_of(root, key)?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(&path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    f.write_all(body.as_bytes())
        .map_err(|e| format!("{}: {e}", path.display()))
}
