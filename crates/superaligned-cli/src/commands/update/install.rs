use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use super::ResolvedRelease;
use crate::http::failure_text;
use crate::pg::dist::sha256_file;

const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(120);

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn create(parent: &Path) -> Result<Self, String> {
        let dir = parent.join(format!(
            ".superaligned-update-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        crate::platform::create_private_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        Ok(Self(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

async fn download_archive(client: &reqwest::Client, url: &str, dst: &Path) -> Result<(), String> {
    let mut res = client
        .get(url)
        .timeout(DOWNLOAD_TIMEOUT)
        .send()
        .await
        .map_err(|e| format!("download failed ({url}): {}", failure_text(&e)))?;
    if !res.status().is_success() {
        return Err(format!(
            "download failed ({url}): HTTP {}",
            res.status().as_u16()
        ));
    }
    let mut file = crate::platform::private_opts()
        .write(true)
        .create_new(true)
        .open(dst)
        .map_err(|e| format!("{}: {e}", dst.display()))?;
    while let Some(chunk) = res
        .chunk()
        .await
        .map_err(|e| format!("download failed ({url}): {}", failure_text(&e)))?
    {
        file.write_all(&chunk)
            .map_err(|e| format!("{}: {e}", dst.display()))?;
    }
    file.sync_all()
        .map_err(|e| format!("{}: {e}", dst.display()))
}

pub(crate) fn old_backup_path(dst: &Path) -> PathBuf {
    let mut name = dst.as_os_str().to_os_string();
    name.push(".old");
    PathBuf::from(name)
}

fn free_backup_path(dst: &Path) -> PathBuf {
    let old = old_backup_path(dst);
    let _ = fs::remove_file(&old);
    if !old.exists() {
        return old;
    }
    let mut name = old.into_os_string();
    name.push(format!(".{}", std::process::id()));
    PathBuf::from(name)
}

pub fn cleanup_stale_backups(dir: &Path, exe_suffix: &str) {
    let backups = [
        "superaligned",
        "superaligned-worker",
        "bfm",
        "bfm-worker",
        "aclp-hook",
    ]
    .map(|bin| format!("{bin}{exe_suffix}.old"));
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let is_backup = name.to_str().is_some_and(|n| {
            backups.iter().any(|b| {
                n.strip_prefix(b.as_str())
                    .is_some_and(|rest| rest.is_empty() || is_pid_suffix(rest))
            })
        });
        if is_backup {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn is_pid_suffix(s: &str) -> bool {
    s.strip_prefix('.')
        .is_some_and(|pid| !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit()))
}

pub fn swap_binary(src: &Path, dst: &Path, windows_rename_dance: bool) -> Result<(), String> {
    crate::platform::set_mode(src, 0o755).map_err(|e| format!("{}: {e}", src.display()))?;
    if !windows_rename_dance {
        return fs::rename(src, dst).map_err(|e| format!("replace {}: {e}", dst.display()));
    }
    let old = free_backup_path(dst);
    let moved_old = if dst.exists() {
        fs::rename(dst, &old).map_err(|e| format!("move {}: {e}", dst.display()))?;
        true
    } else {
        false
    };
    match fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(e) => {
            if moved_old {
                let _ = fs::rename(&old, dst);
            }
            Err(format!("replace {}: {e}", dst.display()))
        }
    }
}

pub(crate) async fn extract_archive(archive: &Path, dir: &Path) -> Result<(), String> {
    let out = crate::platform::tokio_command(crate::platform::tar_program())
        .args(["--no-same-owner", "-xzf"])
        .arg(archive)
        .arg("-C")
        .arg(dir)
        .stdin(Stdio::null())
        .output()
        .await
        .map_err(|e| format!("tar: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "tar failed ({}): {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(())
}

pub(crate) fn stage_path(dst: &Path) -> PathBuf {
    let name = dst
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    dst.with_file_name(format!(".tmp.{}.{name}", std::process::id()))
}

pub(crate) async fn stage_bin(src: &Path, dst: &Path) -> Result<PathBuf, String> {
    let stage = stage_path(dst);
    let _ = fs::remove_file(&stage);
    let done = match fs::copy(src, &stage) {
        Ok(_) => match crate::platform::set_mode(&stage, 0o755) {
            Ok(()) => smoke_test_binary(&stage).await,
            Err(e) => Err(format!("{}: {e}", stage.display())),
        },
        Err(e) => Err(format!("{}: {e}", stage.display())),
    };
    if let Err(e) = done {
        let _ = fs::remove_file(&stage);
        return Err(e);
    }
    Ok(stage)
}

fn remove_stages(staged: &[(PathBuf, PathBuf)]) {
    for (stage, _) in staged {
        let _ = fs::remove_file(stage);
    }
}

fn is_regular_non_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| !m.file_type().is_symlink() && m.is_file())
}

async fn smoke_test_binary(bin: &Path) -> Result<(), String> {
    let mut attempt = 0u8;
    let out = loop {
        match crate::platform::tokio_command(bin)
            .arg("--version")
            .stdin(Stdio::null())
            .output()
            .await
        {
            Ok(out) => break out,
            Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy && attempt < 5 => {
                attempt += 1;
                tokio::time::sleep(Duration::from_millis(20 * u64::from(attempt))).await;
            }
            Err(e) => return Err(format!("smoke test failed for {}: {e}", bin.display())),
        }
    };
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        return Err(format!(
            "downloaded binary failed --version ({}): {err}",
            out.status
        ));
    }
    if String::from_utf8_lossy(&out.stdout).trim().is_empty() {
        return Err("downloaded binary printed empty --version output".to_owned());
    }
    Ok(())
}

pub(crate) async fn extract_verify_and_install(
    client: &reqwest::Client,
    release: &ResolvedRelease,
    expected_sha: &str,
    install_target: &Path,
    exe_suffix: &str,
    windows_rename_dance: bool,
) -> Result<PathBuf, String> {
    let target_dir = install_target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| {
            format!(
                "cannot determine directory for {}",
                install_target.display()
            )
        })?;
    fs::create_dir_all(target_dir).map_err(|e| format!("{}: {e}", target_dir.display()))?;
    let staging = TempDirGuard::create(target_dir)?;
    let archive_path = staging.path().join(&release.asset_file);
    let archive_url = format!("{}/{}", release.download_base, release.asset_file);
    download_archive(client, &archive_url, &archive_path).await?;
    let actual_sha = sha256_file(&archive_path)?;
    if actual_sha != expected_sha {
        return Err(format!(
            "checksum mismatch for {}: expected {expected_sha}, got {actual_sha}; refusing to install",
            release.asset_file
        ));
    }
    let extract_dir = staging.path().join("extract");
    crate::platform::create_private_dir(&extract_dir)
        .map_err(|e| format!("{}: {e}", extract_dir.display()))?;
    extract_archive(&archive_path, &extract_dir).await?;
    let main_name = format!("superaligned{exe_suffix}");
    let legacy_main_name = format!("bfm{exe_suffix}");
    let staged_main = extract_dir.join(&main_name);
    if !is_regular_non_symlink(&staged_main) {
        return Err(format!(
            "archive {} does not contain {main_name}",
            release.asset_file
        ));
    }
    let mut bins: Vec<String> = fs::read_dir(&extract_dir)
        .map_err(|e| format!("{}: {e}", extract_dir.display()))?
        .flatten()
        .filter(|e| is_regular_non_symlink(&e.path()))
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    bins.sort_by_key(|n| *n != main_name);
    let main_dst = match install_target.file_name().and_then(|n| n.to_str()) {
        Some(n) if n == main_name || n == legacy_main_name => target_dir.join(&main_name),
        _ => install_target.to_path_buf(),
    };
    let mut staged: Vec<(PathBuf, PathBuf)> = Vec::new();
    for name in &bins {
        let dst = if *name == main_name {
            main_dst.clone()
        } else {
            target_dir.join(name)
        };
        if *name != main_name && dst == main_dst {
            continue;
        }
        match stage_bin(&extract_dir.join(name), &dst).await {
            Ok(stage) => staged.push((stage, dst)),
            Err(e) => {
                remove_stages(&staged);
                return Err(e);
            }
        }
    }
    if windows_rename_dance {
        cleanup_stale_backups(target_dir, exe_suffix);
    }
    for (i, (stage, dst)) in staged.iter().enumerate() {
        if let Err(e) = swap_binary(stage, dst, windows_rename_dance) {
            remove_stages(&staged[i..]);
            return Err(e);
        }
    }
    Ok(main_dst)
}
