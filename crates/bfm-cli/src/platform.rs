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
