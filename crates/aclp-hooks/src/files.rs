use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::Serialize;
use serde_json::{Map, Value};

use crate::error::HookError;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

pub fn read_text(path: &Path) -> Result<Option<String>, HookError> {
    match fs::read_to_string(path) {
        Ok(content) => Ok(Some(content)),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(HookError::Io(err)),
    }
}

pub fn write_atomic(path: &Path, content: &str, mode: u32) -> Result<(), HookError> {
    write_atomic_bytes(path, content.as_bytes(), mode)
}

pub fn write_atomic_bytes(path: &Path, content: &[u8], mode: u32) -> Result<(), HookError> {
    let resolved = match fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => fs::canonicalize(path)?,
        _ => path.to_path_buf(),
    };
    let path = resolved.as_path();
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }

    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = temp_sibling(path, std::process::id(), seq);

    if let Err(err) = write_temp(&tmp, content, mode) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }

    if let Err(err) = rename_replace(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(HookError::Io(err));
    }

    Ok(())
}

#[must_use]
pub fn config_mode(path: &Path, cap: u32) -> u32 {
    existing_mode(path).unwrap_or(0o600) & cap
}

#[cfg(unix)]
fn existing_mode(path: &Path) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt as _;

    fs::metadata(path)
        .ok()
        .map(|m| m.permissions().mode() & 0o777)
}

#[cfg(not(unix))]
fn existing_mode(_path: &Path) -> Option<u32> {
    None
}

pub fn write_config(path: &Path, content: &str, cap: u32) -> Result<(), HookError> {
    write_atomic(path, content, config_mode(path, cap))
}

fn temp_sibling(path: &Path, pid: u32, seq: u64) -> PathBuf {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_owned());
    let tmp_name = format!(".{name}.{pid}.{seq}.tmp");
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(tmp_name),
        _ => PathBuf::from(tmp_name),
    }
}

fn write_temp(tmp: &Path, content: &[u8], mode: u32) -> Result<(), HookError> {
    #[cfg(unix)]
    {
        use std::io::Write as _;
        use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};

        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(tmp)?;
        file.write_all(content)?;
        file.sync_all()?;
        fs::set_permissions(tmp, fs::Permissions::from_mode(mode))?;
        Ok(())
    }

    #[cfg(not(unix))]
    {
        let _ = mode;
        fs::write(tmp, content)?;
        Ok(())
    }
}

fn rename_replace(tmp: &Path, target: &Path) -> std::io::Result<()> {
    match fs::rename(tmp, target) {
        Ok(()) => Ok(()),
        #[cfg(windows)]
        Err(_) if target.exists() => {
            fs::remove_file(target)?;
            fs::rename(tmp, target)
        }
        Err(err) => Err(err),
    }
}

pub fn remove_if_exists(path: &Path) -> Result<(), HookError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(err) => Err(HookError::Io(err)),
    }
}

#[must_use]
pub fn strip_jsonc(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut no_comments = Vec::with_capacity(bytes.len());
    let mut in_string = false;
    let mut escaped = false;
    let mut i = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        if in_string {
            no_comments.push(b);
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            i += 1;
        } else if b == b'"' {
            in_string = true;
            no_comments.push(b);
            i += 1;
        } else if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            if i + 1 < bytes.len() {
                i += 2;
            } else {
                i = bytes.len();
            }
            no_comments.push(b' ');
        } else {
            no_comments.push(b);
            i += 1;
        }
    }

    let mut out = Vec::with_capacity(no_comments.len());
    in_string = false;
    escaped = false;
    i = 0;

    while i < no_comments.len() {
        let b = no_comments[i];
        if in_string {
            out.push(b);
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            i += 1;
        } else if b == b'"' {
            in_string = true;
            out.push(b);
            i += 1;
        } else if b == b',' {
            let mut j = i + 1;
            while j < no_comments.len() && no_comments[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < no_comments.len() && (no_comments[j] == b'}' || no_comments[j] == b']') {
                i += 1;
            } else {
                out.push(b);
                i += 1;
            }
        } else {
            out.push(b);
            i += 1;
        }
    }

    String::from_utf8(out).unwrap_or_else(|_| input.to_owned())
}

pub fn read_json_object(path: &Path) -> Result<Option<Map<String, Value>>, HookError> {
    let Some(text) = read_text(path)? else {
        return Ok(None);
    };
    let cleaned = strip_jsonc(&text);
    if cleaned.trim().is_empty() {
        return Ok(None);
    }
    let parsed: Value = serde_json::from_str(&cleaned).map_err(|err| {
        HookError::invalid_config(format!(
            "{} is not valid JSON ({err}); fix it before installing",
            path.display()
        ))
    })?;
    match parsed {
        Value::Object(map) => Ok(Some(map)),
        _ => Err(HookError::invalid_config(format!(
            "{} does not contain a JSON object",
            path.display()
        ))),
    }
}

pub fn write_json(path: &Path, value: &impl Serialize, mode: u32) -> Result<(), HookError> {
    let mut rendered = serde_json::to_string_pretty(value)?;
    rendered.push('\n');
    write_atomic(path, &rendered, mode)
}

pub fn write_json_config(
    path: &Path,
    value: &impl Serialize,
    cap: u32,
) -> Result<Option<PathBuf>, HookError> {
    let backup = backup_jsonc(path)?;
    write_json(path, value, config_mode(path, cap))?;
    Ok(backup)
}

fn backup_jsonc(path: &Path) -> Result<Option<PathBuf>, HookError> {
    let Some(text) = read_text(path)? else {
        return Ok(None);
    };
    if text.trim().is_empty() || serde_json::from_str::<Value>(&text).is_ok() {
        return Ok(None);
    }
    let mut name = path.as_os_str().to_owned();
    name.push(".memory-bak");
    let bak = PathBuf::from(name);
    fs::copy(path, &bak)?;
    Ok(Some(bak))
}

#[cfg(unix)]
#[must_use]
pub fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;

    fs::metadata(path)
        .map(|m| m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
#[must_use]
pub fn is_executable(path: &Path) -> bool {
    path.is_file()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_json_object_includes_file_path_on_corrupt_json() {
        let dir = std::env::temp_dir().join(format!("aclp-json-err-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
        let p = dir.join("settings.json");
        std::fs::write(&p, "{ broken json").unwrap_or_else(|e| panic!("{e}"));
        let err = match read_json_object(&p) {
            Ok(v) => panic!("expected error, got {v:?}"),
            Err(e) => e.to_string(),
        };
        assert!(err.contains(&p.display().to_string()), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
