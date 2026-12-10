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

pub fn cleanup_stale_backups(dir: &Path, exe_suffix: &str) {
    for bin in [
        "superaligned",
        "superaligned-worker",
        "bfm",
        "bfm-worker",
        "aclp-hook",
    ] {
        let _ = fs::remove_file(old_backup_path(&dir.join(format!("{bin}{exe_suffix}"))));
    }
}

pub fn swap_binary(src: &Path, dst: &Path, windows_rename_dance: bool) -> Result<(), String> {
    crate::platform::set_mode(src, 0o755).map_err(|e| format!("{}: {e}", src.display()))?;
    if !windows_rename_dance {
        return fs::rename(src, dst).map_err(|e| format!("replace {}: {e}", dst.display()));
    }
    let old = old_backup_path(dst);
    let _ = fs::remove_file(&old);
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

fn is_regular_non_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| !m.file_type().is_symlink() && m.is_file())
}

async fn smoke_test_binary(bin: &Path) -> Result<(), String> {
    let out = tokio::process::Command::new(bin)
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .await
        .map_err(|e| format!("smoke test failed for {}: {e}", bin.display()))?;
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
    let tar_out = tokio::process::Command::new(crate::platform::tar_program())
        .args(["-xzf"])
        .arg(&archive_path)
        .arg("-C")
        .arg(&extract_dir)
        .stdin(Stdio::null())
        .output()
        .await
        .map_err(|e| format!("tar: {e}"))?;
    if !tar_out.status.success() {
        return Err(format!(
            "tar failed ({}): {}",
            tar_out.status,
            String::from_utf8_lossy(&tar_out.stderr).trim()
        ));
    }
    let main_name = format!("superaligned{exe_suffix}");
    let legacy_main_name = format!("bfm{exe_suffix}");
    let worker_name = format!("superaligned-worker{exe_suffix}");
    let hook_name = format!("aclp-hook{exe_suffix}");
    let staged_main = extract_dir.join(&main_name);
    if !is_regular_non_symlink(&staged_main) {
        return Err(format!(
            "archive {} does not contain {main_name}",
            release.asset_file
        ));
    }
    crate::platform::set_mode(&staged_main, 0o755)
        .map_err(|e| format!("{}: {e}", staged_main.display()))?;
    smoke_test_binary(&staged_main).await?;
    let staged_worker = extract_dir.join(&worker_name);
    if is_regular_non_symlink(&staged_worker) {
        crate::platform::set_mode(&staged_worker, 0o755)
            .map_err(|e| format!("{}: {e}", staged_worker.display()))?;
        smoke_test_binary(&staged_worker).await?;
    }
    let staged_hook = extract_dir.join(&hook_name);
    if is_regular_non_symlink(&staged_hook) {
        crate::platform::set_mode(&staged_hook, 0o755)
            .map_err(|e| format!("{}: {e}", staged_hook.display()))?;
        smoke_test_binary(&staged_hook).await?;
    }
    if windows_rename_dance {
        cleanup_stale_backups(target_dir, exe_suffix);
    }
    let main_dst = match install_target.file_name().and_then(|n| n.to_str()) {
        Some(n) if n == main_name || n == legacy_main_name => target_dir.join(&main_name),
        _ => install_target.to_path_buf(),
    };
    swap_binary(&staged_main, &main_dst, windows_rename_dance)?;
    for sibling in [&worker_name, &hook_name] {
        let src = extract_dir.join(sibling);
        let dst = target_dir.join(sibling);
        if dst != main_dst && is_regular_non_symlink(&src) {
            swap_binary(&src, &dst, windows_rename_dance)?;
        }
    }
    Ok(main_dst)
}
