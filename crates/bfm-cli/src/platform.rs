use std::fs::{DirBuilder, Metadata, OpenOptions};
use std::io;
use std::path::Path;
use std::process::{Child, Command};

#[cfg(unix)]
use std::os::unix::fs::{
    DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _,
};

#[must_use]
pub fn opts(mode: u32) -> OpenOptions {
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
pub fn private_opts() -> OpenOptions {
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

pub fn chown(p: &Path, uid: Option<u32>, gid: Option<u32>) -> io::Result<()> {
    #[cfg(unix)]
    return std::os::unix::fs::chown(p, uid, gid);
    #[cfg(not(unix))]
    {
        let _ = (p, uid, gid);
        Ok(())
    }
}

pub fn create_private_dir(p: &Path) -> io::Result<()> {
    let mut b = DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    b.mode(0o700);
    b.create(p)
}

#[must_use]
pub fn uid(m: &Metadata) -> u32 {
    #[cfg(unix)]
    return m.uid();
    #[cfg(not(unix))]
    {
        let _ = m;
        0
    }
}

#[must_use]
pub fn is_owner_only_dir(m: &Metadata) -> bool {
    #[cfg(unix)]
    return m.permissions().mode() & 0o777 == 0o700;
    #[cfg(not(unix))]
    {
        let _ = m;
        true
    }
}

#[must_use]
pub fn is_executable(p: &Path) -> bool {
    let Ok(m) = std::fs::metadata(p) else {
        return false;
    };
    #[cfg(unix)]
    return m.is_file() && m.permissions().mode() & 0o111 != 0;
    #[cfg(not(unix))]
    m.is_file()
}

pub fn spawn_detached(cmd: &mut Command) -> io::Result<Child> {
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
pub fn identify(pid: u32) -> Option<String> {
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
pub fn identify(pid: u32) -> Option<String> {
    let out = Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    parse_tasklist(&String::from_utf8_lossy(&out.stdout), pid)
}

#[cfg_attr(unix, allow(dead_code))]
#[must_use]
pub fn parse_tasklist(out: &str, pid: u32) -> Option<String> {
    out.lines().find_map(|l| {
        let mut f = l.trim().strip_prefix('"')?.split("\",\"");
        let (name, id) = (f.next()?, f.next()?);
        (id.trim_matches('"') == pid.to_string()).then(|| format!("{name} {pid}"))
    })
}

pub fn signal(pid: u32, sig: &str) {
    #[cfg(unix)]
    let mut cmd = {
        let mut c = Command::new("kill");
        c.args([format!("-{sig}"), pid.to_string()]);
        c
    };
    #[cfg(not(unix))]
    let mut cmd = {
        let mut c = Command::new("taskkill");
        c.args(["/PID", &pid.to_string()]);
        if sig == "KILL" {
            c.arg("/F");
        }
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

    #[cfg(unix)]
    #[test]
    fn owner_only_modes_apply_on_unix() {
        let d = std::env::temp_dir().join(format!("nm-plat-{}", uuid::Uuid::new_v4()));
        assert!(create_private_dir(&d).is_ok());
        let m = std::fs::symlink_metadata(&d).unwrap_or_else(|e| panic!("{e}"));
        assert!(is_owner_only_dir(&m));
        assert!(set_mode(&d, 0o755).is_ok());
        let m = std::fs::symlink_metadata(&d).unwrap_or_else(|e| panic!("{e}"));
        assert!(!is_owner_only_dir(&m));
        let f = d.join("x");
        assert!(set_mode(&d, 0o700).is_ok());
        assert!(private_opts().write(true).create_new(true).open(&f).is_ok());
        assert!(!is_executable(&f));
        assert!(set_mode(&f, 0o755).is_ok());
        assert!(is_executable(&f));
        let _ = std::fs::remove_dir_all(&d);
    }
}
