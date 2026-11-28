use std::fs::{DirBuilder, Metadata, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(unix)]
use std::os::unix::fs::{
    DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _,
};

pub(crate) const UNIX_SOCKETS: bool = cfg!(unix);

#[must_use]
pub(crate) fn private_opts() -> OpenOptions {
    #[cfg(unix)]
    return {
        let mut o = OpenOptions::new();
        o.mode(0o600);
        o
    };
    #[cfg(not(unix))]
    OpenOptions::new()
}

pub(crate) fn set_mode(p: &Path, mode: u32) -> io::Result<()> {
    #[cfg(unix)]
    return std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode));
    #[cfg(not(unix))]
    {
        let _ = (p, mode);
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
pub(crate) fn uid(m: &Metadata) -> Option<u32> {
    #[cfg(unix)]
    return Some(m.uid());
    #[cfg(not(unix))]
    {
        let _ = m;
        None
    }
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

static TMP_SEQ: AtomicU32 = AtomicU32::new(0);

pub(crate) fn write_private(target: &str, contents: &str) -> io::Result<()> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = format!(
        "{target}.{}.{:08x}.tmp",
        std::process::id(),
        nanos ^ seq.rotate_left(16)
    );
    let res = (|| {
        let mut f = private_opts().write(true).create_new(true).open(&tmp)?;
        f.write_all(contents.as_bytes())?;
        drop(f);
        set_mode(Path::new(&tmp), 0o600)?;
        std::fs::rename(&tmp, target)
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}
