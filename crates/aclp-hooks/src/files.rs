use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde::Serialize;
use serde_json::{Map, Value};

use crate::error::HookError;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

const WINDOWS_ERROR_ACCESS_DENIED: i32 = 5;
const WINDOWS_ERROR_SHARING_VIOLATION: i32 = 32;
const WINDOWS_ERROR_LOCK_VIOLATION: i32 = 33;
const WINDOWS_ERROR_ALREADY_EXISTS: i32 = 183;
const RENAME_MAX_ATTEMPTS: usize = 6;
const RENAME_BASE_DELAY_MS: u64 = 15;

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
    write_atomic_bytes_inner(path, content, mode, true)
}

pub fn write_atomic_fast(path: &Path, content: &str, mode: u32) -> Result<(), HookError> {
    write_atomic_bytes_inner(path, content.as_bytes(), mode, false)
}

fn write_atomic_bytes_inner(
    path: &Path,
    content: &[u8],
    mode: u32,
    sync: bool,
) -> Result<(), HookError> {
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

    if let Err(err) = write_temp(&tmp, content, mode, sync) {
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

fn file_name_str(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_owned())
}

fn sibling_with_suffix(path: &Path, pid: u32, seq: u64, suffix: &str) -> PathBuf {
    let name = file_name_str(path);
    let sibling_name = format!(".{name}.{pid}.{seq}.{suffix}");
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(sibling_name),
        _ => PathBuf::from(sibling_name),
    }
}

fn temp_sibling(path: &Path, pid: u32, seq: u64) -> PathBuf {
    sibling_with_suffix(path, pid, seq, "tmp")
}

fn backup_sibling(path: &Path, pid: u32, seq: u64) -> PathBuf {
    sibling_with_suffix(path, pid, seq, "old")
}

fn is_stale_backup_name(target_name: &str, candidate: &str) -> bool {
    let Some(rest) = candidate.strip_prefix('.') else {
        return false;
    };
    let Some(rest) = rest.strip_prefix(target_name) else {
        return false;
    };
    let Some(rest) = rest.strip_prefix('.') else {
        return false;
    };
    let Some(mid) = rest.strip_suffix(".old") else {
        return false;
    };
    let Some((pid, seq)) = mid.split_once('.') else {
        return false;
    };
    !pid.is_empty()
        && !seq.is_empty()
        && pid.bytes().all(|b| b.is_ascii_digit())
        && seq.bytes().all(|b| b.is_ascii_digit())
}

fn cleanup_stale_backups(target: &Path) {
    let target_name = file_name_str(target);
    let dir = match target.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if is_stale_backup_name(&target_name, &name_str) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn is_retryable_replace_error(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        ErrorKind::PermissionDenied | ErrorKind::AlreadyExists
    ) || matches!(
        err.raw_os_error(),
        Some(
            WINDOWS_ERROR_ACCESS_DENIED
                | WINDOWS_ERROR_SHARING_VIOLATION
                | WINDOWS_ERROR_LOCK_VIOLATION
                | WINDOWS_ERROR_ALREADY_EXISTS
        )
    )
}

fn write_temp(tmp: &Path, content: &[u8], mode: u32, sync: bool) -> Result<(), HookError> {
    use std::io::Write as _;

    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};

        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(tmp)?;
        file.write_all(content)?;
        if sync {
            file.sync_all()?;
        }
        fs::set_permissions(tmp, fs::Permissions::from_mode(mode))?;
        Ok(())
    }

    #[cfg(not(unix))]
    {
        let _ = mode;
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(tmp)?;
        file.write_all(content)?;
        if sync {
            file.sync_all()?;
        }
        Ok(())
    }
}

fn rename_replace(tmp: &Path, target: &Path) -> std::io::Result<()> {
    rename_replace_for(tmp, target, cfg!(windows))
}

fn rename_replace_for(tmp: &Path, target: &Path, windows: bool) -> std::io::Result<()> {
    if !windows {
        return fs::rename(tmp, target);
    }
    cleanup_stale_backups(target);
    rename_replace_aside(tmp, target)
}

fn rename_replace_aside(tmp: &Path, target: &Path) -> std::io::Result<()> {
    rename_replace_aside_with(
        tmp,
        target,
        |from, to| fs::rename(from, to),
        |p| fs::remove_file(p),
        std::thread::sleep,
    )
}

fn rename_replace_aside_with<R, D, S>(
    tmp: &Path,
    target: &Path,
    mut rename: R,
    mut remove: D,
    mut sleep: S,
) -> std::io::Result<()>
where
    R: FnMut(&Path, &Path) -> std::io::Result<()>,
    D: FnMut(&Path) -> std::io::Result<()>,
    S: FnMut(Duration),
{
    let pid = std::process::id();
    let mut last_err = None;

    for attempt in 0..RENAME_MAX_ATTEMPTS {
        if attempt > 0 {
            sleep(Duration::from_millis(RENAME_BASE_DELAY_MS * attempt as u64));
        }

        match rename(tmp, target) {
            Ok(()) => return Ok(()),
            Err(err) if is_retryable_replace_error(&err) => {
                let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
                let backup = backup_sibling(target, pid, seq);
                match rename(target, &backup) {
                    Ok(()) => match rename(tmp, target) {
                        Ok(()) => {
                            let _ = remove(&backup);
                            return Ok(());
                        }
                        Err(promote_err) => {
                            let _ = rename(&backup, target);
                            if is_retryable_replace_error(&promote_err) {
                                last_err = Some(promote_err);
                                continue;
                            }
                            return Err(promote_err);
                        }
                    },
                    Err(aside_err) if aside_err.kind() == ErrorKind::NotFound => {
                        match rename(tmp, target) {
                            Ok(()) => return Ok(()),
                            Err(retry_err) if is_retryable_replace_error(&retry_err) => {
                                last_err = Some(retry_err);
                                continue;
                            }
                            Err(retry_err) => return Err(retry_err),
                        }
                    }
                    Err(aside_err) if is_retryable_replace_error(&aside_err) => {
                        last_err = Some(aside_err);
                        continue;
                    }
                    Err(aside_err) => return Err(aside_err),
                }
            }
            Err(err) => return Err(err),
        }
    }

    Err(last_err.unwrap_or_else(|| {
        std::io::Error::new(
            ErrorKind::PermissionDenied,
            format!("failed to replace {}", target.display()),
        )
    }))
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

pub fn write_json_fast(path: &Path, value: &impl Serialize, mode: u32) -> Result<(), HookError> {
    let mut rendered = serde_json::to_string_pretty(value)?;
    rendered.push('\n');
    write_atomic_fast(path, &rendered, mode)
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
    write_backup(path, &text).map(Some)
}

pub fn write_backup(path: &Path, text: &str) -> Result<PathBuf, HookError> {
    let mut name = path.as_os_str().to_owned();
    name.push(".memory-bak");
    let bak = PathBuf::from(name);
    write_atomic(&bak, &redact_own_tokens(text), 0o600)?;
    Ok(bak)
}

fn redact_own_tokens(text: &str) -> String {
    let doc: Value = serde_json::from_str(&strip_jsonc(text)).unwrap_or_default();
    let mut tokens = Vec::new();
    own_tokens(&doc, false, &mut tokens);
    tokens.sort_by_key(|t| std::cmp::Reverse(t.len()));
    tokens
        .iter()
        .fold(text.to_owned(), |out, t| out.replace(t, "REDACTED"))
}

fn own_tokens<'a>(val: &'a Value, own: bool, out: &mut Vec<&'a str>) {
    match val {
        Value::Object(map) => {
            for (k, v) in map {
                let secret = k.eq_ignore_ascii_case("authorization")
                    || k.to_ascii_lowercase().ends_with("token");
                if own
                    && secret
                    && let Some(raw) = v.as_str()
                {
                    out.extend(raw.split_whitespace().last());
                }
                let named = matches!(k.as_str(), "aclp" | "memory")
                    || k.starts_with("superaligned")
                    || k.starts_with("bfm");
                own_tokens(v, own || named, out);
            }
        }
        Value::Array(items) => items.iter().for_each(|v| own_tokens(v, own, out)),
        _ => {}
    }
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

    fn temp_dir(tag: &str) -> PathBuf {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("aclp-files-{tag}-{}-{seq}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
        dir
    }

    #[test]
    fn read_json_object_includes_file_path_on_corrupt_json() {
        let dir = temp_dir("json-err");
        let p = dir.join("settings.json");
        std::fs::write(&p, "{ broken json").unwrap_or_else(|e| panic!("{e}"));
        let err = match read_json_object(&p) {
            Ok(v) => panic!("expected error, got {v:?}"),
            Err(e) => e.to_string(),
        };
        assert!(err.contains(&p.display().to_string()), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rename_replace_aside_replaces_unlocked_target_and_leaves_zero_leftovers() {
        let dir = temp_dir("unlocked");
        let target = dir.join("aclp-hook.exe");
        let tmp = dir.join(".aclp-hook.exe.tmp");
        fs::write(&target, b"old-bin").unwrap_or_else(|e| panic!("{e}"));
        fs::write(&tmp, b"new-bin").unwrap_or_else(|e| panic!("{e}"));

        let mut direct_blocked = false;
        let res = rename_replace_aside_with(
            &tmp,
            &target,
            |from, to| {
                if !direct_blocked && from == tmp && to == target {
                    direct_blocked = true;
                    return Err(std::io::Error::new(
                        ErrorKind::AlreadyExists,
                        "target exists",
                    ));
                }
                fs::rename(from, to)
            },
            |p| fs::remove_file(p),
            |_| {},
        );
        assert!(res.is_ok(), "{res:?}");
        assert_eq!(fs::read(&target).unwrap_or_default(), b"new-bin");
        let entries: Vec<_> = fs::read_dir(&dir)
            .unwrap_or_else(|e| panic!("{e}"))
            .filter_map(Result::ok)
            .collect();
        assert_eq!(entries.len(), 1, "{entries:?}");
        assert_eq!(entries[0].path(), target);

        let tmp2 = dir.join(".aclp-hook.exe.tmp2");
        fs::write(&tmp2, b"v3-bin").unwrap_or_else(|e| panic!("{e}"));
        rename_replace_for(&tmp2, &target, true).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(fs::read(&target).unwrap_or_default(), b"v3-bin");
        let entries_after: Vec<_> = fs::read_dir(&dir)
            .unwrap_or_else(|e| panic!("{e}"))
            .filter_map(Result::ok)
            .collect();
        assert_eq!(entries_after.len(), 1, "{entries_after:?}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rename_replace_aside_tolerates_locked_backup_removal_for_running_exe() {
        let dir = temp_dir("locked-backup");
        let target = dir.join("aclp-hook.exe");
        let tmp = dir.join(".aclp-hook.exe.tmp");
        fs::write(&target, b"running-v1").unwrap_or_else(|e| panic!("{e}"));
        fs::write(&tmp, b"updated-v2").unwrap_or_else(|e| panic!("{e}"));

        let mut blocked_direct = false;
        let mut locked_backup: Option<PathBuf> = None;
        let res = rename_replace_aside_with(
            &tmp,
            &target,
            |from, to| {
                if !blocked_direct && from == tmp && to == target {
                    blocked_direct = true;
                    return Err(std::io::Error::from_raw_os_error(
                        WINDOWS_ERROR_ACCESS_DENIED,
                    ));
                }
                fs::rename(from, to)
            },
            |path| {
                locked_backup = Some(path.to_path_buf());
                Err(std::io::Error::new(
                    ErrorKind::PermissionDenied,
                    "running binary holds image lock",
                ))
            },
            |_| {},
        );
        assert!(res.is_ok(), "{res:?}");
        assert_eq!(fs::read(&target).unwrap_or_default(), b"updated-v2");
        let backup = locked_backup.unwrap_or_else(|| panic!("expected backup removal attempt"));
        assert!(backup.exists(), "locked backup should remain on disk");
        assert_eq!(fs::read(&backup).unwrap_or_default(), b"running-v1");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rename_replace_aside_retries_transient_sharing_and_lock_violations() {
        let dir = temp_dir("retry");
        let target = dir.join("aclp-hook.exe");
        let tmp = dir.join(".aclp-hook.exe.tmp");
        fs::write(&target, b"v1").unwrap_or_else(|e| panic!("{e}"));
        fs::write(&tmp, b"v2").unwrap_or_else(|e| panic!("{e}"));

        let mut sharing_hits = 0usize;
        let mut sleeps = Vec::new();
        let res = rename_replace_aside_with(
            &tmp,
            &target,
            |from, to| {
                if sharing_hits < 2 {
                    sharing_hits += 1;
                    let code = if sharing_hits == 1 {
                        WINDOWS_ERROR_SHARING_VIOLATION
                    } else {
                        WINDOWS_ERROR_LOCK_VIOLATION
                    };
                    return Err(std::io::Error::from_raw_os_error(code));
                }
                fs::rename(from, to)
            },
            |p| fs::remove_file(p),
            |d| sleeps.push(d),
        );
        assert!(res.is_ok(), "{res:?}");
        assert_eq!(fs::read(&target).unwrap_or_default(), b"v2");
        assert_eq!(sleeps, vec![Duration::from_millis(RENAME_BASE_DELAY_MS)]);

        let tmp_exhaust = dir.join(".aclp-hook.exe.exhaust");
        fs::write(&tmp_exhaust, b"v3").unwrap_or_else(|e| panic!("{e}"));
        let mut exhaust_sleeps = Vec::new();
        let err = rename_replace_aside_with(
            &tmp_exhaust,
            &target,
            |_, _| {
                Err(std::io::Error::from_raw_os_error(
                    WINDOWS_ERROR_SHARING_VIOLATION,
                ))
            },
            |p| fs::remove_file(p),
            |d| exhaust_sleeps.push(d),
        );
        assert!(err.is_err());
        assert_eq!(
            err.err().and_then(|e| e.raw_os_error()),
            Some(WINDOWS_ERROR_SHARING_VIOLATION)
        );
        assert_eq!(exhaust_sleeps.len(), RENAME_MAX_ATTEMPTS - 1);
        assert_eq!(fs::read(&target).unwrap_or_default(), b"v2");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rename_replace_aside_rolls_back_target_when_promotion_fails() {
        let dir = temp_dir("rollback");
        let target = dir.join("aclp-hook.exe");
        let tmp = dir.join(".aclp-hook.exe.tmp");
        fs::write(&target, b"original-good").unwrap_or_else(|e| panic!("{e}"));
        fs::write(&tmp, b"replacement").unwrap_or_else(|e| panic!("{e}"));

        let mut moved_aside = false;
        let res = rename_replace_aside_with(
            &tmp,
            &target,
            |from, to| {
                if from == tmp && to == target {
                    if !moved_aside {
                        return Err(std::io::Error::from_raw_os_error(
                            WINDOWS_ERROR_ALREADY_EXISTS,
                        ));
                    }
                    return Err(std::io::Error::new(
                        ErrorKind::InvalidInput,
                        "promotion failed",
                    ));
                }
                if from == target {
                    moved_aside = true;
                }
                fs::rename(from, to)
            },
            |p| fs::remove_file(p),
            |_| {},
        );
        assert!(res.is_err());
        assert!(moved_aside);
        assert_eq!(fs::read(&target).unwrap_or_default(), b"original-good");
        assert_eq!(fs::read(&tmp).unwrap_or_default(), b"replacement");
        let old_backups: Vec<_> = fs::read_dir(&dir)
            .unwrap_or_else(|e| panic!("{e}"))
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().ends_with(".old"))
            .collect();
        assert!(old_backups.is_empty(), "{old_backups:?}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rename_replace_windows_mode_sweeps_only_matching_stale_old_backups() {
        let dir = temp_dir("stale");
        let target = dir.join("aclp-hook.exe");
        let tmp = dir.join(".aclp-hook.exe.tmp");
        let stale_a = dir.join(".aclp-hook.exe.100.0.old");
        let stale_b = dir.join(".aclp-hook.exe.200.42.old");
        let keep_tmp = dir.join(".aclp-hook.exe.100.1.tmp");
        let keep_other = dir.join(".other-bin.exe.100.0.old");
        let keep_user = dir.join("aclp-hook.exe.old");

        for (p, body) in [
            (&target, &b"v1"[..]),
            (&tmp, &b"v2"[..]),
            (&stale_a, &b"stale-a"[..]),
            (&stale_b, &b"stale-b"[..]),
            (&keep_tmp, &b"active-tmp"[..]),
            (&keep_other, &b"other-old"[..]),
            (&keep_user, &b"user-old"[..]),
        ] {
            fs::write(p, body).unwrap_or_else(|e| panic!("{e}"));
        }

        rename_replace_for(&tmp, &target, true).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(fs::read(&target).unwrap_or_default(), b"v2");
        assert!(!stale_a.exists());
        assert!(!stale_b.exists());
        assert!(keep_tmp.exists());
        assert!(keep_other.exists());
        assert!(keep_user.exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
