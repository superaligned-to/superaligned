use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};

use sha2::{Digest as _, Sha256};

use super::pins::Pin;
use super::{Layout, cluster, private_dir};

pub type Progress<'a> = &'a dyn Fn(u64, u64);

const BUNDLED_CXX_GLIBC: (u32, u32) = (2, 36);

#[must_use]
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn sha256_file(path: &Path) -> Result<String, String> {
    let err = |e: std::io::Error| format!("{}: {e}", path.display());
    let mut f = std::fs::File::open(path).map_err(err)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = f.read(&mut buf).map_err(err)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex(&h.finalize()))
}

#[must_use]
pub fn installed(dist: &Path) -> bool {
    ["postgres", "initdb", "pg_ctl", "psql"]
        .iter()
        .all(|b| cluster::bin(dist, b).is_file())
}

pub fn prefer_system_cxx(dist: &Path, glibc: Option<(u32, u32)>) -> Result<(), String> {
    if glibc.is_none_or(|v| v >= BUNDLED_CXX_GLIBC) {
        return Ok(());
    }
    for lib in ["libstdc++.so.6", "libgcc_s.so.1"] {
        let p = dist.join("lib").join(lib);
        match std::fs::remove_file(&p) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(format!("{}: {e}", p.display()));
            }
            _ => {}
        }
    }
    Ok(())
}

pub async fn fetch(l: &Layout, pin: &Pin, client: &reqwest::Client) -> Result<PathBuf, String> {
    fetch_with_progress(l, pin, client, None, None).await
}

pub async fn fetch_with_progress(
    l: &Layout,
    pin: &Pin,
    client: &reqwest::Client,
    url_override: Option<&str>,
    progress: Option<Progress<'_>>,
) -> Result<PathBuf, String> {
    let dst = l.dist(pin.version, pin.target);
    if installed(&dst) {
        return Ok(dst);
    }
    let dir = l.root.join("dist");
    private_dir(&l.root)?;
    private_dir(&dir)?;
    let part = dir.join(format!("{}.part", pin.file()));
    let url = url_override.map_or_else(|| pin.url(), str::to_owned);
    let dl = download_with_progress(client, &url, &part, pin.size, progress).await;
    if let Err(e) = dl {
        let _ = std::fs::remove_file(&part);
        return Err(e);
    }
    let got = match sha256_file(&part) {
        Ok(g) => g,
        Err(e) => {
            let _ = std::fs::remove_file(&part);
            return Err(e);
        }
    };
    if got != pin.sha256 {
        let _ = std::fs::remove_file(&part);
        return Err(format!(
            "{}: sha256 checksum {got} does not match the pinned {}",
            pin.file(),
            pin.sha256
        ));
    }
    let staging = dir.join(format!(".staging-{}-{}", pin.version, pin.target));
    let res = unpack(&part, &staging, &dst);
    let _ = std::fs::remove_file(&part);
    res.map(|()| dst)
}

pub async fn download_with_progress(
    client: &reqwest::Client,
    url: &str,
    part: &Path,
    fallback_size: u64,
    progress: Option<Progress<'_>>,
) -> Result<(), String> {
    let err = |e: std::io::Error| format!("{}: {e}", part.display());
    let mut res = client
        .get(url)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|e| format!("download failed ({url}): {e}"))?;
    let total = res
        .content_length()
        .filter(|n| *n > 0)
        .unwrap_or(fallback_size);
    let mut f = crate::platform::private_opts()
        .write(true)
        .create(true)
        .truncate(true)
        .open(part)
        .map_err(err)?;
    crate::platform::set_file_mode(&f, 0o600).map_err(err)?;
    let mut done = 0u64;
    if let Some(cb) = progress {
        cb(0, total);
    }
    while let Some(chunk) = res
        .chunk()
        .await
        .map_err(|e| format!("download failed ({url}): {e}"))?
    {
        f.write_all(&chunk).map_err(err)?;
        done += chunk.len() as u64;
        if let Some(cb) = progress {
            cb(done, total);
        }
    }
    f.sync_all().map_err(err)
}

pub fn unpack(archive: &Path, staging: &Path, dst: &Path) -> Result<(), String> {
    if staging.exists() {
        std::fs::remove_dir_all(staging).map_err(|e| format!("{}: {e}", staging.display()))?;
    }
    private_dir(staging)?;
    let out = crate::platform::command(crate::platform::tar_program())
        .arg("-xzf")
        .arg(archive)
        .arg("-C")
        .arg(staging)
        .arg("--strip-components=1")
        .output()
        .map_err(|e| format!("tar: {e}"))?;
    if !out.status.success() {
        let _ = std::fs::remove_dir_all(staging);
        return Err(format!(
            "tar failed ({}): {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    if !installed(staging) {
        let _ = std::fs::remove_dir_all(staging);
        return Err(format!(
            "{} holds no PostgreSQL bin/ directory",
            archive.display()
        ));
    }
    if dst.exists() {
        std::fs::remove_dir_all(dst).map_err(|e| format!("{}: {e}", dst.display()))?;
    }
    std::fs::rename(staging, dst).map_err(|e| format!("{}: {e}", dst.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("nm-dist-{tag}-{}", uuid::Uuid::new_v4()));
        let _ = std::fs::create_dir_all(&p);
        p
    }

    #[test]
    fn the_digest_is_lowercase_hex_sha256() {
        let d = tmp("sha");
        let f = d.join("x");
        let _ = std::fs::write(&f, "abc");
        assert_eq!(
            sha256_file(&f).ok().as_deref(),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    fn tarball(d: &Path, bins: &[&str]) -> PathBuf {
        let top = d.join("src").join("postgresql-18.6.1-test");
        let _ = std::fs::create_dir_all(top.join("bin"));
        for b in bins {
            let name = format!("{b}{}", std::env::consts::EXE_SUFFIX);
            let _ = std::fs::write(top.join("bin").join(name), "#!/bin/sh\n");
        }
        let out = d.join("pg.tar.gz");
        let ok = crate::platform::command(crate::platform::tar_program())
            .arg("-czf")
            .arg(&out)
            .arg("-C")
            .arg(d.join("src"))
            .arg("postgresql-18.6.1-test")
            .status()
            .is_ok_and(|s| s.success());
        assert!(ok);
        out
    }

    #[test]
    fn a_glibc_older_than_the_bundled_cxx_library_uses_the_one_of_the_system() {
        let d = tmp("cxx");
        let lib = d.join("lib");
        let _ = std::fs::create_dir_all(&lib);
        let files = ["libstdc++.so.6", "libgcc_s.so.1", "libssl.so.3"];
        for f in files {
            let _ = std::fs::write(lib.join(f), "");
        }
        let left = || files.map(|f| lib.join(f).exists());
        for v in [None, Some((2, 36)), Some((2, 41))] {
            assert_eq!(prefer_system_cxx(&d, v), Ok(()));
            assert_eq!(left(), [true, true, true], "{v:?}");
        }
        assert_eq!(prefer_system_cxx(&d, Some((2, 35))), Ok(()));
        assert_eq!(left(), [false, false, true]);
        assert_eq!(prefer_system_cxx(&d, Some((2, 34))), Ok(()));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn unpack_strips_the_top_dir_and_renames_the_staging_dir_into_place() {
        let d = tmp("unpack");
        let archive = tarball(&d, &["postgres", "initdb", "pg_ctl", "psql"]);
        let staging = d.join("dist/.staging-18.6.1-test");
        let dst = d.join("dist/18.6.1-test");
        assert_eq!(unpack(&archive, &staging, &dst), Ok(()));
        assert!(installed(&dst));
        assert!(!staging.exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn an_archive_without_binaries_leaves_nothing_behind() {
        let d = tmp("bad");
        let archive = tarball(&d, &["postgres"]);
        let staging = d.join("dist/.staging-x");
        let dst = d.join("dist/x");
        assert!(unpack(&archive, &staging, &dst).is_err());
        assert!(!staging.exists() && !dst.exists());
        let _ = std::fs::write(d.join("junk.tar.gz"), "not gzip");
        assert!(
            unpack(&d.join("junk.tar.gz"), &staging, &dst)
                .err()
                .unwrap_or_default()
                .contains("tar failed")
        );
        assert!(!staging.exists());
        let _ = std::fs::remove_dir_all(&d);
    }
}
