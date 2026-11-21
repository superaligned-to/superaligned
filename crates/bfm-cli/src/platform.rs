use std::fs::{DirBuilder, File, Metadata, OpenOptions};
use std::io;
use std::path::Path;
use std::process::{Child, Command};

#[cfg(unix)]
use std::os::unix::fs::{
    DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _,
};

pub(crate) const UNIX_SOCKETS: bool = cfg!(unix);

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

pub(crate) fn create_private_dir(p: &Path) -> io::Result<()> {
    let mut b = DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    b.mode(0o700);
    b.create(p)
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

pub(crate) fn spawn_detached(cmd: &mut Command) -> io::Result<Child> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    cmd.spawn()
}

#[cfg(unix)]
#[must_use]
pub(crate) fn identify(pid: u32) -> Option<String> {
    let out = Command::new("ps")
        .args(["-o", "lstart=,command=", "-p", &pid.to_string()])
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    let line = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (!line.is_empty()).then_some(line)
}

#[cfg(not(unix))]
#[must_use]
pub(crate) fn identify(pid: u32) -> Option<String> {
    let out = Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    parse_tasklist(&String::from_utf8_lossy(&out.stdout), pid)
}

#[cfg(any(not(unix), test))]
#[must_use]
fn parse_tasklist(out: &str, pid: u32) -> Option<String> {
    out.lines().find_map(|l| {
        let mut f = l.trim().strip_prefix('"')?.split("\",\"");
        let name = f.next()?;
        let id = f.next()?;
        (id.trim_matches('"') == pid.to_string()).then(|| format!("{name} {pid}"))
    })
}

#[cfg(any(not(unix), test))]
fn taskkill_args(pid: u32, sig: &str) -> Vec<String> {
    let mut a = vec!["/PID".to_owned(), pid.to_string()];
    if sig == "KILL" {
        a.push("/F".to_owned());
    }
    a
}

pub(crate) fn signal(pid: u32, sig: &str) {
    #[cfg(unix)]
    let mut cmd = {
        let mut c = Command::new("kill");
        c.args([format!("-{sig}"), pid.to_string()]);
        c
    };
    #[cfg(not(unix))]
    let mut cmd = {
        let mut c = Command::new("taskkill");
        c.args(taskkill_args(pid, sig));
        c
    };
    let _ = cmd
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tasklist_csv_names_the_image_and_pid() {
        let out = "\"bfm.exe\",\"4242\",\"Console\",\"1\",\"12,345 K\"\r\n";
        assert_eq!(parse_tasklist(out, 4242), Some("bfm.exe 4242".to_owned()));
        assert_eq!(parse_tasklist(out, 42), None);
        assert_eq!(
            parse_tasklist(
                "INFO: No tasks are running which match the specified criteria.",
                1
            ),
            None
        );
    }

    #[test]
    fn graceful_taskkill_asks_and_kill_forces() {
        assert_eq!(taskkill_args(42, "TERM"), ["/PID", "42"]);
        assert_eq!(taskkill_args(42, "KILL"), ["/PID", "42", "/F"]);
    }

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
        assert!(create_private_dir(&d).is_ok());
        let m = std::fs::symlink_metadata(&d).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(is_owner_only_dir(&m), Some(true));
        assert!(uid(&m).is_some());
        assert!(set_mode(&d, 0o755).is_ok());
        let m = std::fs::symlink_metadata(&d).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(is_owner_only_dir(&m), Some(false));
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
    fn non_unix_reports_no_uid_or_mode() {
        let m = std::fs::metadata(std::env::temp_dir()).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(uid(&m), None);
        assert_eq!(is_owner_only_dir(&m), None);
    }
}
