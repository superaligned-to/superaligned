use std::path::{Path, PathBuf};
use std::process::Stdio;

use sha2::{Digest as _, Sha256};
use tokio::process::Command;

pub const USER: &str = "bfm";
pub const DB: &str = "bfm";
pub const PORT: u16 = 5432;
pub const SOCKET_MAX: usize = 103;
pub const CONF: &str = "memory.conf";
const INCLUDE: &str = "include_if_exists = 'memory.conf'";

#[derive(Clone, PartialEq, Eq)]
pub enum Addr {
    Socket(PathBuf),
    Tcp { port: u16, password: String },
}

impl Addr {
    #[must_use]
    pub fn password(&self) -> Option<&str> {
        match self {
            Self::Socket(_) => None,
            Self::Tcp { password, .. } => Some(password),
        }
    }
}

impl std::fmt::Debug for Addr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Socket(p) => f.debug_tuple("Socket").field(p).finish(),
            Self::Tcp { port, .. } => f
                .debug_struct("Tcp")
                .field("port", port)
                .field("password", &"<redacted>")
                .finish(),
        }
    }
}

pub const LOOPBACK: &str = "127.0.0.1";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Names {
    pub user: &'static str,
    pub db: &'static str,
}

pub const NEW: Names = Names { user: USER, db: DB };

#[must_use]
pub fn socket_len(dir: &Path) -> usize {
    dir.join(format!(".s.PGSQL.{PORT}")).as_os_str().len()
}

#[must_use]
pub fn fallback_name(run: &Path, uid: u32) -> String {
    let run = super::normalize_path(run);
    let key = super::dist::hex(&Sha256::digest(run.as_os_str().as_encoded_bytes()));
    format!("memory-{uid}-{}", &key[..8])
}

#[must_use]
pub fn socket_dir(run: &Path, tmp: &Path, uid: u32) -> PathBuf {
    let run = super::normalize_path(run);
    let tmp = super::normalize_path(tmp);
    let name = fallback_name(&run, uid);
    [run, tmp.join(&name), Path::new("/tmp").join(&name)]
        .into_iter()
        .find(|d| socket_len(d) <= SOCKET_MAX)
        .unwrap_or_else(|| Path::new("/tmp").join(name))
}

#[must_use]
pub fn dsn(addr: &Addr, names: &Names) -> String {
    match addr {
        Addr::Socket(sock) => {
            let user: String =
                url::form_urlencoded::byte_serialize(names.user.as_bytes()).collect();
            let host: String =
                url::form_urlencoded::byte_serialize(sock.as_os_str().as_encoded_bytes()).collect();
            format!(
                "postgresql:///{}?user={user}&host={host}&port={PORT}&sslmode=disable",
                names.db
            )
        }
        Addr::Tcp { port, password } => format!(
            "postgresql://{}:{password}@{LOOPBACK}:{port}/{}?sslmode=disable",
            names.user, names.db
        ),
    }
}

#[must_use]
pub fn bin(dist: &Path, name: &str) -> PathBuf {
    dist.join("bin")
        .join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
}

/// Pins the locale: without `LANG`, as when an app opens from Finder, the macOS postmaster refuses to start.
pub fn tool(dist: &Path, name: &str) -> Command {
    let mut c = Command::new(bin(dist, name));
    c.env("LC_ALL", "C");
    c
}

#[must_use]
pub fn conf_body(addr: &Addr) -> String {
    let net = match addr {
        Addr::Socket(sock) => {
            let dir = sock.to_string_lossy().replace('\'', "''");
            format!(
                "listen_addresses = ''\nport = {PORT}\nunix_socket_directories = '{dir}'\nunix_socket_permissions = 0700\n"
            )
        }
        Addr::Tcp { port, .. } => format!(
            "listen_addresses = '{LOOPBACK}'\nport = {port}\nunix_socket_directories = ''\n"
        ),
    };
    format!(
        "{net}shared_buffers = 256MB\neffective_cache_size = 2GB\nwork_mem = 32MB\nmaintenance_work_mem = 128MB\n\
         random_page_cost = 1.1\njit = off\nmax_parallel_workers_per_gather = 0\n"
    )
}

pub async fn exec(cmd: &mut Command) -> Result<String, String> {
    let name = format!("{:?}", cmd.as_std().get_program());
    let out = cmd
        .stdin(Stdio::null())
        .output()
        .await
        .map_err(|e| format!("{name}: {e}"))?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    let mut msg = String::from_utf8_lossy(&out.stderr).trim().to_owned();
    if msg.is_empty() {
        msg = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    }
    Err(format!("{name} failed ({}): {msg}", out.status))
}

pub async fn initdb(
    dist: &Path,
    data: &Path,
    user: &str,
    pwfile: Option<&Path>,
    extra: &[&str],
) -> Result<(), String> {
    super::private_dir(data)?;
    let mut c = tool(dist, "initdb");
    c.arg("-D")
        .arg(data)
        .args(["-U", user, "-E", "UTF8", "--locale=C"])
        .arg("--auth-local=trust");
    match pwfile {
        Some(f) => c.arg("--auth-host=scram-sha-256").arg("--pwfile").arg(f),
        None => c.arg("--auth-host=reject"),
    };
    exec(c.args(extra)).await?;
    let conf = data.join("postgresql.conf");
    let mut body =
        std::fs::read_to_string(&conf).map_err(|e| format!("{}: {e}", conf.display()))?;
    body.push('\n');
    body.push_str(INCLUDE);
    body.push('\n');
    std::fs::write(&conf, body).map_err(|e| format!("{}: {e}", conf.display()))
}

pub fn write_conf(data: &Path, addr: &Addr) -> Result<(), String> {
    let p = data.join(CONF);
    std::fs::write(&p, conf_body(addr)).map_err(|e| format!("{}: {e}", p.display()))
}

pub async fn running(dist: &Path, data: &Path) -> bool {
    tool(dist, "pg_ctl")
        .arg("-D")
        .arg(data)
        .arg("status")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await
        .is_ok_and(|s| s.success())
}

pub fn pid_addr(
    data: &Path,
    password: impl FnOnce() -> Result<String, String>,
) -> Result<Option<Addr>, String> {
    let Ok(pid) = std::fs::read_to_string(data.join("postmaster.pid")) else {
        return Ok(None);
    };
    let mut lines = pid.lines().skip(3).map(str::trim);
    let Some(port) = lines.next().and_then(|p| p.parse::<u16>().ok()) else {
        return Ok(None);
    };
    match lines.next().filter(|s| !s.is_empty()) {
        Some(sock) => Ok(Some(Addr::Socket(PathBuf::from(sock)))),
        None => Ok(Some(Addr::Tcp {
            port,
            password: password()?,
        })),
    }
}

pub fn free_port() -> Result<u16, String> {
    std::net::TcpListener::bind((LOOPBACK, 0))
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .map_err(|e| format!("no free port on {LOOPBACK}: {e}"))
}

pub async fn start(dist: &Path, data: &Path, log: &Path, addr: &Addr) -> Result<(), String> {
    write_conf(data, addr)?;
    exec(
        tool(dist, "pg_ctl")
            .arg("-D")
            .arg(data)
            .arg("-l")
            .arg(log)
            .args(["-w", "-t", "60", "start"]),
    )
    .await
    .map(|_| ())
    .map_err(|e| format!("{e} (see {})", log.display()))
}

pub async fn stop(dist: &Path, data: &Path) -> Result<(), String> {
    exec(
        tool(dist, "pg_ctl")
            .arg("-D")
            .arg(data)
            .args(["-m", "fast", "-w", "-t", "60", "stop"]),
    )
    .await
    .map(|_| ())
}

#[must_use]
pub fn describe(addr: &Addr) -> String {
    match addr {
        Addr::Socket(s) => format!("socket {}", s.display()),
        Addr::Tcp { port, .. } => format!("{LOOPBACK}:{port}"),
    }
}

pub fn connect(c: &mut Command, addr: &Addr) {
    match addr {
        Addr::Socket(sock) => c.arg("-h").arg(sock).args(["-p", &PORT.to_string()]),
        Addr::Tcp { port, password } => c
            .args(["-h", LOOPBACK, "-p", &port.to_string()])
            .env("PGPASSWORD", password),
    };
}

pub async fn psql(
    dist: &Path,
    addr: &Addr,
    user: &str,
    db: &str,
    sql: &str,
) -> Result<String, String> {
    let mut c = tool(dist, "psql");
    connect(&mut c, addr);
    exec(c.args(["-U", user, "-d", db]).args([
        "-X",
        "-A",
        "-t",
        "-v",
        "ON_ERROR_STOP=1",
        "-c",
        sql,
    ]))
    .await
}

pub async fn ensure_db(dist: &Path, addr: &Addr) -> Result<Names, String> {
    let found = psql(
        dist,
        addr,
        NEW.user,
        "postgres",
        &format!("select 1 from pg_database where datname = '{}'", NEW.db),
    )
    .await?;
    if found.trim() != "1" {
        psql(
            dist,
            addr,
            NEW.user,
            "postgres",
            &format!("create database {}", NEW.db),
        )
        .await?;
    }
    Ok(NEW)
}

pub async fn checksums(dist: &Path, data: &Path) -> Result<bool, String> {
    let out = exec(tool(dist, "pg_controldata").arg("-D").arg(data)).await?;
    checksums_of(&out)
        .ok_or_else(|| "pg_controldata reported no data page checksum version".to_owned())
}

#[must_use]
pub fn checksums_of(controldata: &str) -> Option<bool> {
    controldata
        .lines()
        .find_map(|l| l.strip_prefix("Data page checksum version:"))
        .map(|v| v.trim() != "0")
}

pub const FINGERPRINT: &str = "select table_schema || '.' || table_name || '=' || (xpath('/row/c/text()', query_to_xml(format('select count(*) as c from %I.%I', table_schema, table_name), false, true, '')))[1]::text from information_schema.tables where table_type = 'BASE TABLE' and table_schema not in ('pg_catalog', 'information_schema') order by 1";

pub async fn fingerprint(dist: &Path, addr: &Addr, names: &Names) -> Result<String, String> {
    psql(dist, addr, names.user, names.db, FINGERPRINT).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_socket_falls_back_to_tmp_when_the_home_path_is_too_long() {
        let short = Path::new("/Users/me/.superaligned/postgres/run");
        let tmp = Path::new("/var/folders/ab/cdefgh/T");
        assert_eq!(socket_dir(short, tmp, 501), short);
        let long = PathBuf::from(format!(
            "/Users/{}/.superaligned/postgres/run",
            "x".repeat(70)
        ));
        assert!(socket_len(&long) > SOCKET_MAX);
        let fallback = socket_dir(&long, tmp, 501);
        assert_eq!(fallback.parent(), Some(tmp));
        let name = fallback
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        assert!(
            name.starts_with("memory-501-") && name.len() == 19,
            "{name}"
        );
        let other = PathBuf::from(format!(
            "/Users/{}/.superaligned/postgres/run",
            "y".repeat(70)
        ));
        assert_ne!(socket_dir(&other, tmp, 501), fallback);
        let long_tmp = PathBuf::from(format!("/var/{}", "t".repeat(100)));
        assert_eq!(
            socket_dir(&long, &long_tmp, 501),
            Path::new("/tmp").join(&name)
        );
        let edge = PathBuf::from(format!(
            "/{}",
            "r".repeat(SOCKET_MAX - 1 - ".s.PGSQL.5432".len() - 1)
        ));
        assert_eq!(socket_len(&edge), SOCKET_MAX);
        assert_eq!(socket_dir(&edge, tmp, 7), edge);
    }

    #[test]
    fn the_dsn_names_the_socket_directory_and_no_tcp() {
        assert_eq!(
            dsn(
                &Addr::Socket(PathBuf::from("/Users/me/.superaligned/postgres/run")),
                &NEW
            ),
            "postgresql:///bfm?user=bfm&host=%2FUsers%2Fme%2F.superaligned%2Fpostgres%2Frun&port=5432&sslmode=disable"
        );
        let body = conf_body(&Addr::Socket(PathBuf::from("/tmp/it's")));
        assert!(body.contains("listen_addresses = ''"));
        assert!(body.contains("unix_socket_directories = '/tmp/it''s'"));
        assert!(body.contains("unix_socket_permissions = 0700"));
    }

    fn tcp(port: u16) -> Addr {
        Addr::Tcp {
            port,
            password: "s3cret".to_owned(),
        }
    }

    #[test]
    fn the_tcp_dsn_carries_loopback_port_and_password() {
        let d = dsn(&tcp(49152), &NEW);
        assert_eq!(
            d,
            "postgresql://bfm:s3cret@127.0.0.1:49152/bfm?sslmode=disable"
        );
        let body = conf_body(&tcp(49152));
        assert!(body.contains("listen_addresses = '127.0.0.1'\n"));
        assert!(body.contains("port = 49152\n"));
        assert!(body.contains("unix_socket_directories = ''\n"));
        assert!(!body.contains("unix_socket_permissions"));
        assert!(!body.contains("0.0.0.0"));
    }

    #[test]
    fn debug_output_hides_the_tcp_password() {
        let d = format!("{:?}", tcp(49152));
        assert!(!d.contains("s3cret"), "{d}");
        assert!(d.contains("49152"), "{d}");
        assert_eq!(tcp(1).password(), Some("s3cret"));
        assert_eq!(Addr::Socket(PathBuf::from("/s")).password(), None);
    }

    #[test]
    fn postmaster_pid_names_the_socket_or_the_tcp_port() {
        let d = std::env::temp_dir().join(format!("nm-pid-{}", uuid::Uuid::new_v4()));
        let _ = std::fs::create_dir_all(&d);
        let pw = || Ok("pw".to_owned());
        let unread = || -> Result<String, String> { panic!("password read for a socket") };
        assert_eq!(pid_addr(&d, unread), Ok(None));
        let _ = std::fs::write(
            d.join("postmaster.pid"),
            "123\n/data\n1700000000\n5432\n/tmp/memory-501\n\n  1234   5678\nready   \n",
        );
        assert_eq!(
            pid_addr(&d, unread),
            Ok(Some(Addr::Socket(PathBuf::from("/tmp/memory-501"))))
        );
        let _ = std::fs::write(
            d.join("postmaster.pid"),
            "123\nC:/data\n1700000000\n49152\n\n127.0.0.1\n  1234   5678\nready   \n",
        );
        assert_eq!(
            pid_addr(&d, pw),
            Ok(Some(Addr::Tcp {
                port: 49152,
                password: "pw".to_owned()
            }))
        );
        assert_eq!(
            pid_addr(&d, || Err("password: missing".to_owned())),
            Err("password: missing".to_owned())
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_free_port_is_nonzero() {
        assert!(free_port().is_ok_and(|p| p > 0));
    }

    #[test]
    fn controldata_names_the_checksum_setting() {
        assert_eq!(
            checksums_of("Mock authentication nonce: x\nData page checksum version:           1\n"),
            Some(true)
        );
        assert_eq!(
            checksums_of("Data page checksum version:           0\n"),
            Some(false)
        );
        assert_eq!(checksums_of("nothing"), None);
    }
}
