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

fn write_temp(tmp: &Path, content: &str, mode: u32) -> Result<(), HookError> {
    #[cfg(unix)]
    {
        use std::io::Write as _;
        use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};

        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(tmp)?;
        file.write_all(content.as_bytes())?;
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

pub fn read_json_object(path: &Path) -> Result<Option<Map<String, Value>>, HookError> {
    let Some(text) = read_text(path)? else {
        return Ok(None);
    };
    if text.trim().is_empty() {
        return Ok(None);
    }
    let parsed: Value = serde_json::from_str(&text)?;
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
