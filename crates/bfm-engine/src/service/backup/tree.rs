//! A directory of plain files: markdown memories at `<ns>/memories/<day>/<id>.md`
//! and every state key as a file named by its key. Backups and
//! `export --format markdown` write this layout.

use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::core::frontmatter::{parse_memory, serialize_memory};
use crate::core::types::{MemoryFile, MemoryWrite};
use crate::store::backup::private_dirs;
use crate::store::locator::{js_path_cmp, memory_locator_for, path_to_locator, resolve_path};
use crate::store::port::resource_key;

static TMP_SEQ: AtomicU32 = AtomicU32::new(0);

fn private_opts() -> OpenOptions {
    let mut opts = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    opts
}

fn set_mode(path: &Path, mode: u32) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
    }
    #[cfg(not(unix))]
    {
        let _ = (path, mode);
        Ok(())
    }
}

fn tmp_name(target: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    format!(
        "{target}.{}.{:08x}.tmp",
        std::process::id(),
        nanos ^ seq.rotate_left(16)
    )
}

fn write_private(target: &str, contents: &str) -> std::io::Result<()> {
    let tmp = tmp_name(target);
    let res = (|| {
        let mut f = private_opts().write(true).create_new(true).open(&tmp)?;
        f.write_all(contents.as_bytes())?;
        drop(f);
        set_mode(Path::new(&tmp), 0o600)?;
        fs::rename(&tmp, target)
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    res
}

fn md_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        let Ok(meta) = fs::symlink_metadata(&p) else {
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
            let raw = fs::read_to_string(f).map_err(|e| format!("{}: {e}", f.display()))?;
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
        private_dirs(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    write_private(&path.to_string_lossy(), body).map_err(|e| format!("{}: {e}", path.display()))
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
    let rd = match fs::read_dir(dir) {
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
        let meta = fs::symlink_metadata(e.path()).map_err(|e| e.to_string())?;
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
    match fs::read_to_string(&path) {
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
        private_dirs(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let mut f = private_opts()
        .append(true)
        .create(true)
        .open(&path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    f.write_all(body.as_bytes())
        .map_err(|e| format!("{}: {e}", path.display()))
}
