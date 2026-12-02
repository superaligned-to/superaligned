use std::ffi::OsString;
use std::fs::{DirBuilder, File, Metadata, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

use bfm_engine::core::compat::{Env, env_value};

#[cfg(unix)]
use std::os::unix::fs::{
    DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _,
};

pub(crate) const UNIX_SOCKETS: bool = cfg!(unix);

pub const EXTRA_BIN_DIRS: &[&str] = if cfg!(target_os = "macos") {
    &["/opt/homebrew/bin", "/usr/local/bin"]
} else {
    &[]
};

#[must_use]
pub(crate) fn opts(mode: u32) -> OpenOptions {
    #[cfg(unix)]
    return {
        let mut o = OpenOptions::new();
        o.mode(mode);
        o
    };
    #[cfg(not(unix))]
    {
        let _ = mode;
        OpenOptions::new()
    }
}

#[must_use]
pub(crate) fn private_opts() -> OpenOptions {
    opts(0o600)
}

pub fn set_mode(p: &Path, mode: u32) -> io::Result<()> {
    #[cfg(unix)]
    return std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode));
    #[cfg(not(unix))]
    {
        let _ = (p, mode);
        Ok(())
    }
}

pub(crate) fn set_file_mode(f: &File, mode: u32) -> io::Result<()> {
    #[cfg(unix)]
    return f.set_permissions(std::fs::Permissions::from_mode(mode));
    #[cfg(not(unix))]
    {
        let _ = (f, mode);
        Ok(())
    }
}

pub(crate) fn create_private_dir(p: &Path) -> io::Result<()> {
    let mut b = DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    b.mode(0o700);
    b.create(p)
}

#[must_use]
pub(crate) fn is_owner_only_dir(m: &Metadata) -> Option<bool> {
    #[cfg(unix)]
    return Some(m.permissions().mode() & 0o777 == 0o700);
    #[cfg(not(unix))]
    {
        let _ = m;
        None
    }
}

#[must_use]
pub fn mode(p: &Path) -> Option<u32> {
    #[cfg(unix)]
    {
        std::fs::metadata(p)
            .ok()
            .map(|m| m.permissions().mode() & 0o777)
    }
    #[cfg(not(unix))]
    {
        let _ = p;
        None
    }
}

#[must_use]
pub fn uid(m: &Metadata) -> Option<u32> {
    #[cfg(unix)]
    return Some(m.uid());
    #[cfg(not(unix))]
    {
        let _ = m;
        None
    }
}

#[cfg(not(unix))]
fn pathext() -> Vec<String> {
    let ext = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_owned());
    ext.split(';')
        .filter(|e| !e.is_empty())
        .map(str::to_lowercase)
        .collect()
}

#[cfg(not(unix))]
fn has_pathext(p: &Path) -> bool {
    let Some(e) = p.extension() else {
        return false;
    };
    let e = format!(".{}", e.to_string_lossy().to_lowercase());
    pathext().contains(&e)
}

fn exe_suffixes(name: &str) -> Vec<String> {
    #[cfg(not(unix))]
    if Path::new(name).extension().is_none() {
        return pathext();
    }
    let _ = name;
    vec![String::new()]
}

#[must_use]
pub fn is_executable(p: &Path) -> bool {
    let Ok(m) = std::fs::metadata(p) else {
        return false;
    };
    if !m.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        m.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        has_pathext(p)
    }
}

#[must_use]
pub fn find_bin(name: &str, path: &str) -> Option<PathBuf> {
    let sfx = exe_suffixes(name);
    std::env::split_paths(path)
        .filter(|d| !d.as_os_str().is_empty())
        .flat_map(|d| sfx.iter().map(move |s| d.join(format!("{name}{s}"))))
        .find(|p| is_executable(p))
}

#[must_use]
pub fn join_path(parts: impl IntoIterator<Item = PathBuf>) -> String {
    std::env::join_paths(parts)
        .unwrap_or_else(|_| OsString::new())
        .to_string_lossy()
        .into_owned()
}

#[cfg(unix)]
#[must_use]
pub fn login_shell_path(env: &Env) -> Option<std::process::Command> {
    let shell = env_value(env, "SHELL")?;
    let mut cmd = std::process::Command::new(shell);
    cmd.args(["-ilc", "printf %s \"$PATH\""]);
    Some(cmd)
}

#[cfg(not(unix))]
#[must_use]
pub fn login_shell_path(_env: &Env) -> Option<std::process::Command> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn owner_only_modes_apply_on_unix() {
        let d = std::env::temp_dir().join(format!("nm-plat-{}", uuid::Uuid::new_v4()));
        assert!(std::fs::create_dir_all(&d).is_ok());
        assert!(set_mode(&d, 0o700).is_ok());
        let m = std::fs::symlink_metadata(&d).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(m.permissions().mode() & 0o777, 0o700);
        assert!(uid(&m).is_some());
        assert!(set_mode(&d, 0o755).is_ok());
        let m = std::fs::symlink_metadata(&d).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(m.permissions().mode() & 0o777, 0o755);
        let f = d.join("x");
        assert!(set_mode(&d, 0o700).is_ok());
        assert!(private_opts().write(true).create_new(true).open(&f).is_ok());
        let h = File::open(&f).unwrap_or_else(|e| panic!("{e}"));
        assert!(set_file_mode(&h, 0o600).is_ok());
        assert_eq!(mode(&f), Some(0o600));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[cfg(not(unix))]
    #[test]
    fn non_unix_reports_no_uid() {
        let m = std::fs::metadata(std::env::temp_dir()).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(uid(&m), None);
    }
}
