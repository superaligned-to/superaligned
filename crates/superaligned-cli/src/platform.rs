use std::ffi::OsString;
use std::fs::{DirBuilder, File, Metadata, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

use superaligned_engine::core::compat::{Env, env_value};

pub use aclp_hooks::process::{CREATE_NO_WINDOW, command, tokio_command};

#[cfg(unix)]
use std::os::unix::fs::{
    DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _,
};

pub(crate) const UNIX_SOCKETS: bool = cfg!(unix);

pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;
pub const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

pub fn configure_no_window(cmd: &mut std::process::Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    {
        let _ = cmd;
    }
}

pub fn configure_background_process(cmd: &mut std::process::Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        cmd.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
    }
    #[cfg(not(windows))]
    {
        let _ = cmd;
    }
}

pub fn configure_tokio_no_window(cmd: &mut tokio::process::Command) {
    configure_no_window(cmd.as_std_mut());
}

pub const EXTRA_BIN_DIRS: &[&str] = if cfg!(target_os = "macos") {
    &["/opt/homebrew/bin", "/usr/local/bin"]
} else {
    &[]
};

#[must_use]
pub fn app_dirs(home: &str) -> Vec<PathBuf> {
    if cfg!(target_os = "macos") {
        vec![
            PathBuf::from("/Applications"),
            Path::new(home).join("Applications"),
        ]
    } else {
        Vec::new()
    }
}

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

#[must_use]
pub fn user_bin_dirs(home: &str) -> Vec<PathBuf> {
    if home.trim().is_empty() {
        return Vec::new();
    }
    let h = Path::new(home);
    vec![
        h.join(".local").join("bin"),
        h.join(".opencode").join("bin"),
        h.join(".bun").join("bin"),
        h.join(".cargo").join("bin"),
    ]
}

#[must_use]
pub fn merge_paths(parts: impl IntoIterator<Item = PathBuf>) -> String {
    let mut seen: Vec<PathBuf> = Vec::new();
    for dir in parts {
        if dir.as_os_str().is_empty() {
            continue;
        }
        if !seen.contains(&dir) {
            seen.push(dir);
        }
    }
    join_path(seen)
}

#[must_use]
pub fn cli_search_path(home: &str, env: &Env) -> String {
    let mut parts: Vec<PathBuf> = env_value(env, "PATH")
        .map(|raw| std::env::split_paths(&raw).collect())
        .unwrap_or_default();
    parts.extend(user_bin_dirs(home));
    parts.extend(EXTRA_BIN_DIRS.iter().map(PathBuf::from));
    if cfg!(unix) {
        parts.push(PathBuf::from("/usr/local/bin"));
    }
    merge_paths(parts)
}

#[must_use]
pub fn service_path(home: &str, exe: &str, env: &Env) -> String {
    let mut parts: Vec<PathBuf> = env_value(env, "PATH")
        .map(|raw| std::env::split_paths(&raw).collect())
        .unwrap_or_default();
    if let Some(parent) = Path::new(exe).parent()
        && !parent.as_os_str().is_empty()
    {
        parts.push(parent.to_path_buf());
    }
    parts.extend(user_bin_dirs(home));
    parts.extend(EXTRA_BIN_DIRS.iter().map(PathBuf::from));
    if cfg!(unix) {
        for dir in ["/usr/local/bin", "/usr/bin", "/bin", "/usr/sbin", "/sbin"] {
            parts.push(PathBuf::from(dir));
        }
    }
    merge_paths(parts)
}

#[must_use]
pub fn tar_program() -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(root) = std::env::var_os("SystemRoot").filter(|v| !v.is_empty()) {
            let sys_tar = PathBuf::from(root).join("System32").join("tar.exe");
            if sys_tar.is_file() {
                return sys_tar;
            }
        }
    }
    PathBuf::from("tar")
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

    #[test]
    fn service_path_deduplicates_and_includes_exe_and_user_bins() {
        let mut env = Env::new();
        let existing = join_path([PathBuf::from("/custom/bin"), PathBuf::from("/usr/bin")]);
        env.insert("PATH".to_owned(), existing);
        let merged = service_path("/home/dev", "/opt/sa/bin/superaligned", &env);
        let dirs: Vec<PathBuf> = std::env::split_paths(&merged).collect();
        assert_eq!(dirs[0], PathBuf::from("/custom/bin"));
        assert_eq!(dirs[1], PathBuf::from("/usr/bin"));
        assert!(dirs.contains(&PathBuf::from("/opt/sa/bin")));
        assert!(dirs.contains(&Path::new("/home/dev").join(".local").join("bin")));
        assert!(dirs.contains(&Path::new("/home/dev").join(".opencode").join("bin")));
        assert!(dirs.contains(&Path::new("/home/dev").join(".bun").join("bin")));
        assert!(dirs.contains(&Path::new("/home/dev").join(".cargo").join("bin")));
        assert_eq!(
            dirs.iter()
                .filter(|d| d.as_path() == Path::new("/usr/bin"))
                .count(),
            1
        );
    }

    #[test]
    fn windows_creation_flag_constants_and_command_helpers_are_callable() {
        assert_eq!(CREATE_NO_WINDOW, 0x0800_0000);
        assert_eq!(CREATE_NEW_PROCESS_GROUP, 0x0000_0200);
        let mut std_cmd = std::process::Command::new("superaligned");
        configure_no_window(&mut std_cmd);
        configure_background_process(&mut std_cmd);
        let mut tokio_cmd = tokio::process::Command::new("superaligned");
        configure_tokio_no_window(&mut tokio_cmd);
    }
}
