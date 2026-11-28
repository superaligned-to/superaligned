use std::fs::{File, Metadata, OpenOptions};
use std::io;
use std::path::Path;

#[cfg(unix)]
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _};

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

/// Sets the Unix permission bits of `p`; does nothing on other platforms.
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

pub(crate) fn chown(p: &Path, uid: Option<u32>, gid: Option<u32>) -> io::Result<()> {
    #[cfg(unix)]
    return std::os::unix::fs::chown(p, uid, gid);
    #[cfg(not(unix))]
    {
        let _ = (p, uid, gid);
        Ok(())
    }
}

/// The owner's user id, or `None` where the platform has no Unix uid.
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

#[must_use]
pub(crate) fn is_executable(p: &Path) -> bool {
    let Ok(m) = std::fs::metadata(p) else {
        return false;
    };
    #[cfg(unix)]
    return m.is_file() && m.permissions().mode() & 0o111 != 0;
    #[cfg(not(unix))]
    m.is_file()
}

#[must_use]
pub(crate) fn exe_names(cmd: &str, pathext: Option<&str>) -> Vec<String> {
    #[cfg(unix)]
    {
        let _ = pathext;
        vec![cmd.to_owned()]
    }
    #[cfg(not(unix))]
    with_exts(cmd, pathext.unwrap_or(".COM;.EXE;.BAT;.CMD"))
}

#[cfg(any(not(unix), test))]
fn with_exts(cmd: &str, pathext: &str) -> Vec<String> {
    if Path::new(cmd).extension().is_some() {
        return vec![cmd.to_owned()];
    }
    pathext
        .split(';')
        .filter(|e| !e.is_empty())
        .map(|e| format!("{cmd}{e}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pathext_skips_the_bare_name_unless_it_has_an_extension() {
        assert_eq!(
            with_exts("node", ".COM;.EXE;;.CMD"),
            ["node.COM", "node.EXE", "node.CMD"]
        );
        assert_eq!(with_exts("node.exe", ".COM;.EXE"), ["node.exe"]);
    }

    #[cfg(unix)]
    #[test]
    fn unix_looks_up_only_the_bare_name() {
        assert_eq!(exe_names("node", Some(".EXE")), ["node"]);
    }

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
        assert!(!is_executable(&f));
        assert!(set_mode(&f, 0o755).is_ok());
        assert!(is_executable(&f));
        let h = File::open(&f).unwrap_or_else(|e| panic!("{e}"));
        assert!(set_file_mode(&h, 0o600).is_ok());
        let m = std::fs::metadata(&f).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(m.permissions().mode() & 0o777, 0o600);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[cfg(not(unix))]
    #[test]
    fn non_unix_reports_no_uid() {
        let m = std::fs::metadata(std::env::temp_dir()).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(uid(&m), None);
    }
}
