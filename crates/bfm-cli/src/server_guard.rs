use std::fs::{File, TryLockError};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::commands::service::{current_uid, launchctl, locate, parse_print};
use crate::daemon::{Ops, daemon_running};

pub const SERVE_LOCK: &str = "serve.lock";
const CONNECT_TIMEOUT_MS: u64 = 300;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Launchd {
    pub domain: String,
    pub label: String,
    pub state: Option<String>,
    pub pid: Option<u64>,
}

pub struct Guard<'a> {
    pub locks: Vec<PathBuf>,
    pub data_dirs: Vec<String>,
    pub endpoints: Vec<(String, u16)>,
    pub launchd: &'a dyn Fn() -> Option<Launchd>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Busy {
    Locked(PathBuf),
    Daemon(String),
    Listening(String, u16),
    Launchd(Launchd),
}

impl Busy {
    #[must_use]
    pub fn message(&self) -> String {
        match self {
            Self::Locked(p) => format!(
                "a BFM server holds {}. Stop it first (`bfm service stop`, or Ctrl-C the foreground `bfm serve`).",
                p.display()
            ),
            Self::Daemon(dir) => {
                format!(
                    "a `bfm serve` daemon is running against {dir}. Run `bfm service stop` first."
                )
            }
            Self::Listening(addr, port) => format!(
                "something is answering on {addr}:{port}, the configured server address. Stop that server first (`bfm service stop`, or `bfm service uninstall`)."
            ),
            Self::Launchd(l) => format!(
                "the launchd job {} is loaded in {} (state {}). Run `{}launchctl bootout {}/{}` first; `bfm service install` loads it again afterwards.",
                l.label,
                l.domain,
                l.state.as_deref().unwrap_or("unknown"),
                if l.domain == "system" { "sudo " } else { "" },
                l.domain,
                l.label
            ),
        }
    }
}

pub fn serve_lock_path(home: &str) -> PathBuf {
    Path::new(&bfm_engine::core::compat::state_dir(home)).join(SERVE_LOCK)
}

pub fn hold_serve_lock(path: &Path) -> std::io::Result<Option<File>> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let f = open_lock(path)?;
    match f.try_lock_shared() {
        Ok(()) => Ok(Some(f)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

pub fn try_exclusive(path: &Path) -> std::io::Result<Option<File>> {
    let f = open_lock(path)?;
    match f.try_lock() {
        Ok(()) => Ok(Some(f)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

fn open_lock(path: &Path) -> std::io::Result<File> {
    crate::platform::private_opts()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
}

pub fn locked(path: &Path) -> bool {
    if !path.exists() {
        return false;
    }
    !matches!(try_exclusive(path), Ok(Some(_)))
}

fn host_for(addr: &str) -> &str {
    match addr {
        "0.0.0.0" => "127.0.0.1",
        "::" | "::0" => "::1",
        a => a,
    }
}

pub fn listening(addr: &str, port: u16) -> bool {
    let Ok(addrs) = (host_for(addr), port).to_socket_addrs() else {
        return false;
    };
    let timeout = Duration::from_millis(CONNECT_TIMEOUT_MS);
    addrs
        .collect::<Vec<SocketAddr>>()
        .iter()
        .any(|a| TcpStream::connect_timeout(a, timeout).is_ok())
}

pub fn busy(g: &Guard<'_>, ops: &impl Ops) -> Option<Busy> {
    if let Some(p) = g.locks.iter().find(|p| locked(p)) {
        return Some(Busy::Locked(p.clone()));
    }
    if let Some(d) = g.data_dirs.iter().find(|d| daemon_running(d, ops)) {
        return Some(Busy::Daemon(d.clone()));
    }
    if let Some(l) = (g.launchd)()
        && l.pid != Some(u64::from(std::process::id()))
    {
        return Some(Busy::Launchd(l));
    }
    g.endpoints
        .iter()
        .find(|(a, p)| listening(a, *p))
        .map(|(a, p)| Busy::Listening(a.clone(), *p))
}

pub fn real_launchd() -> Option<Launchd> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let (domain, label) = locate(&current_uid(), &launchctl)?;
    let shown = launchctl(&["print".to_owned(), format!("{domain}/{label}")]);
    let (state, pid) = parse_print(&shown.stdout);
    Some(Launchd {
        domain,
        label: label.to_owned(),
        state,
        pid,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::RealOps;

    fn dir() -> PathBuf {
        let p = std::env::temp_dir().join(format!("nm-guard-{}", uuid::Uuid::new_v4()));
        let _ = std::fs::create_dir_all(&p);
        p
    }

    fn settles(f: impl Fn() -> bool) -> bool {
        (0..40).any(|_| {
            let ok = f();
            if !ok {
                std::thread::sleep(Duration::from_millis(50));
            }
            ok
        })
    }

    fn none() -> Option<Launchd> {
        None
    }

    fn guard<'a>(
        locks: Vec<PathBuf>,
        endpoints: Vec<(String, u16)>,
        launchd: &'a dyn Fn() -> Option<Launchd>,
    ) -> Guard<'a> {
        Guard {
            locks,
            data_dirs: Vec::new(),
            endpoints,
            launchd,
        }
    }

    #[test]
    fn a_held_serve_lock_is_busy_and_a_released_one_is_not() {
        let d = dir();
        let p = d.join(SERVE_LOCK);
        let held = hold_serve_lock(&p).ok().flatten();
        assert!(held.is_some());
        assert_eq!(
            busy(&guard(vec![p.clone()], Vec::new(), &none), &RealOps),
            Some(Busy::Locked(p.clone()))
        );
        drop(held);
        assert!(settles(|| busy(
            &guard(vec![p.clone()], Vec::new(), &none),
            &RealOps
        )
        .is_none()));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn servers_share_the_serve_lock_and_a_migration_excludes_them() {
        let d = dir();
        let p = d.join(SERVE_LOCK);
        let a = hold_serve_lock(&p).ok().flatten();
        let b = hold_serve_lock(&p).ok().flatten();
        assert!(a.is_some() && b.is_some());
        let x = try_exclusive(&p).ok().flatten();
        assert!(x.is_none());
        drop((a, b));
        let x = (0..40).find_map(|_| {
            let x = try_exclusive(&p).ok().flatten();
            if x.is_none() {
                std::thread::sleep(Duration::from_millis(50));
            }
            x
        });
        assert!(x.is_some());
        assert!(hold_serve_lock(&p).ok().flatten().is_none());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_listener_on_the_configured_port_is_busy() {
        let Ok(l) = std::net::TcpListener::bind("127.0.0.1:0") else {
            panic!("bind");
        };
        let port = l.local_addr().map(|a| a.port()).unwrap_or(0);
        assert_eq!(
            busy(
                &guard(Vec::new(), vec![("0.0.0.0".to_owned(), port)], &none),
                &RealOps
            ),
            Some(Busy::Listening("0.0.0.0".to_owned(), port))
        );
        drop(l);
        assert!(settles(|| busy(
            &guard(Vec::new(), vec![("127.0.0.1".to_owned(), port)], &none),
            &RealOps
        )
        .is_none()));
    }

    #[test]
    fn a_loaded_launchd_agent_is_busy_unless_it_is_this_process() {
        let other = || {
            Some(Launchd {
                domain: "gui/501".to_owned(),
                label: crate::commands::service::LABEL.to_owned(),
                state: Some("running".to_owned()),
                pid: Some(1),
            })
        };
        let me = || {
            Some(Launchd {
                domain: "gui/501".to_owned(),
                label: crate::commands::service::LABEL.to_owned(),
                state: Some("running".to_owned()),
                pid: Some(u64::from(std::process::id())),
            })
        };
        let got = busy(&guard(Vec::new(), Vec::new(), &other), &RealOps);
        assert!(matches!(got, Some(Busy::Launchd(_))));
        assert!(
            got.map(|b| b.message())
                .is_some_and(|m| m.contains("launchctl bootout"))
        );
        assert_eq!(busy(&guard(Vec::new(), Vec::new(), &me), &RealOps), None);
    }

    #[test]
    fn a_live_daemon_record_is_busy() {
        let d = dir();
        let data = d.to_string_lossy().into_owned();
        let pid = std::process::id();
        let Some(identity) = RealOps.identify(pid) else {
            panic!("ps");
        };
        let rec = crate::daemon::ServerRecord {
            pid,
            identity,
            address: "127.0.0.1".to_owned(),
            port: 1,
            log_path: "/dev/null".to_owned(),
            config_path: "/dev/null".to_owned(),
            started_at: "2026-10-21T00:00:00.000Z".to_owned(),
        };
        assert!(crate::daemon::write_server_record(&data, &rec).is_ok());
        let g = Guard {
            locks: Vec::new(),
            data_dirs: vec![data.clone()],
            endpoints: Vec::new(),
            launchd: &none,
        };
        assert_eq!(busy(&g, &RealOps), Some(Busy::Daemon(data)));
        let _ = std::fs::remove_dir_all(&d);
    }
}
