use std::path::{Path, PathBuf};
use std::process::Stdio;

use sha2::{Digest as _, Sha256};
use tokio::process::Command;

pub const USER: &str = "memory";
pub const DB: &str = "superaligned";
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

pub const LEGACY: Names = Names {
    user: "bfm",
    db: "bfm",
};

const RENAMER: &str = "superaligned_rename";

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

pub fn tool(dist: &Path, name: &str) -> Command {
    let mut c = crate::platform::tokio_command(bin(dist, name));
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
    let shm = if cfg!(target_os = "linux") {
        "dynamic_shared_memory_type = mmap\n"
    } else {
        ""
    };
    format!(
        "{net}shared_buffers = 256MB\neffective_cache_size = 2GB\nwork_mem = 32MB\nmaintenance_work_mem = 128MB\n\
         random_page_cost = 1.1\njit = off\nmax_parallel_workers_per_gather = 0\n{shm}"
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
    let st = tool(dist, "pg_ctl")
        .arg("-D")
        .arg(data)
        .arg("-l")
        .arg(log)
        .args(["-w", "-t", "60", "start"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await
        .map_err(|e| format!("the local database did not start: {e}"))?;
    if st.success() {
        return Ok(());
    }
    Err(format!(
        "the local database did not start ({st}) (see {})",
        log.display()
    ))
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

pub const MIGRATING: Names = Names {
    user: USER,
    db: LEGACY.db,
};

async fn rename_legacy_role(dist: &Path, addr: &Addr) -> Result<(), String> {
    if psql(dist, addr, USER, "postgres", "select 1").await.is_ok()
        || psql(dist, addr, LEGACY.user, "postgres", "select 1")
            .await
            .is_err()
    {
        return Ok(());
    }
    let login = match addr.password() {
        Some(pw) => format!("login password '{}'", pw.replace('\'', "''")),
        None => "login".to_owned(),
    };
    psql(
        dist,
        addr,
        LEGACY.user,
        "postgres",
        &format!("drop role if exists {RENAMER}; create role {RENAMER} superuser {login}"),
    )
    .await?;
    let renamed = psql(
        dist,
        addr,
        RENAMER,
        "postgres",
        &format!("alter role {} rename to {USER}", LEGACY.user),
    )
    .await;
    let owner = if renamed.is_ok() { USER } else { LEGACY.user };
    let dropped = psql(
        dist,
        addr,
        owner,
        "postgres",
        &format!("drop role {RENAMER}"),
    )
    .await;
    renamed.map_err(|e| {
        format!(
            "renaming the local PostgreSQL role {} to {USER}: {e}",
            LEGACY.user
        )
    })?;
    dropped.map(|_| ())
}

async fn databases(dist: &Path, addr: &Addr, user: &str) -> Result<Vec<String>, String> {
    let found = psql(
        dist,
        addr,
        user,
        "postgres",
        &format!(
            "select datname from pg_database where datname in ('{DB}', '{}')",
            LEGACY.db
        ),
    )
    .await?;
    Ok(found.lines().map(|l| l.trim().to_owned()).collect())
}

pub async fn current(dist: &Path, addr: &Addr) -> Result<Names, String> {
    let user = if psql(dist, addr, USER, "postgres", "select 1").await.is_ok() {
        USER
    } else {
        LEGACY.user
    };
    let dbs = databases(dist, addr, user).await?;
    let db = if dbs.iter().any(|d| d == DB) || !dbs.iter().any(|d| d == LEGACY.db) {
        DB
    } else {
        LEGACY.db
    };
    Ok(Names { user, db })
}

pub async fn ensure_db(dist: &Path, addr: &Addr) -> Result<(Names, Option<String>), String> {
    rename_legacy_role(dist, addr).await?;
    let dbs = databases(dist, addr, USER).await?;
    if dbs.iter().any(|d| d == DB) {
        return Ok((NEW, None));
    }
    if !dbs.iter().any(|d| d == LEGACY.db) {
        psql(
            dist,
            addr,
            USER,
            "postgres",
            &format!("create database {DB}"),
        )
        .await?;
        return Ok((NEW, None));
    }
    let sessions = psql(
        dist,
        addr,
        USER,
        "postgres",
        &format!(
            "select count(*) from pg_stat_activity where datname = '{}'",
            LEGACY.db
        ),
    )
    .await?;
    let renamed = if sessions.trim() == "0" {
        psql(
            dist,
            addr,
            USER,
            "postgres",
            &format!("alter database {} rename to {DB}", LEGACY.db),
        )
        .await
        .map(|_| ())
    } else {
        Err(format!("{} other sessions are connected", sessions.trim()))
    };
    Ok(match renamed {
        Ok(()) => (NEW, None),
        Err(e) => (
            MIGRATING,
            Some(format!(
                "database {} keeps its name while it is in use; `superaligned serve` tries again on its next start ({})",
                LEGACY.db,
                e.trim()
            )),
        ),
    })
}

#[must_use]
pub fn with_names(dsn: &str, names: &Names) -> Option<String> {
    let mut u = url::Url::parse(dsn).ok()?;
    u.set_path(&format!("/{}", names.db));
    if !u.username().is_empty() {
        u.set_username(names.user).ok()?;
    }
    let pairs: Vec<(String, String)> = u
        .query_pairs()
        .map(|(k, v)| {
            let v = if k == "user" {
                names.user.to_owned()
            } else {
                v.into_owned()
            };
            (k.into_owned(), v)
        })
        .collect();
    if !pairs.is_empty() {
        u.query_pairs_mut().clear().extend_pairs(pairs);
    }
    Some(u.to_string())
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
            "postgresql:///superaligned?user=memory&host=%2FUsers%2Fme%2F.superaligned%2Fpostgres%2Frun&port=5432&sslmode=disable"
        );
        let body = conf_body(&Addr::Socket(PathBuf::from("/tmp/it's")));
        assert!(body.contains("listen_addresses = ''"));
        assert!(body.contains("unix_socket_directories = '/tmp/it''s'"));
        assert!(body.contains("unix_socket_permissions = 0700"));
        assert_eq!(
            body.contains("dynamic_shared_memory_type = mmap\n"),
            cfg!(target_os = "linux")
        );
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
            "postgresql://memory:s3cret@127.0.0.1:49152/superaligned?sslmode=disable"
        );
        for names in [LEGACY, MIGRATING] {
            assert_eq!(
                with_names(&dsn(&tcp(49152), &names), &NEW).as_deref(),
                Some(d.as_str())
            );
        }
        let sock = Addr::Socket(PathBuf::from("/tmp/it's"));
        assert_eq!(
            with_names(&dsn(&sock, &LEGACY), &MIGRATING),
            Some(dsn(&sock, &MIGRATING))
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
}
