use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub mod cluster;
pub mod dist;
pub mod pins;
pub mod target;
pub mod upgrade;

use pins::Pin;
use upgrade::Plan;

#[must_use]
pub(crate) fn normalize_path(p: &Path) -> PathBuf {
    p.components().collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout {
    pub root: PathBuf,
    pub cluster: PathBuf,
}

impl Layout {
    #[must_use]
    pub fn at(home: &str, data_dir: &str) -> Self {
        Self {
            root: normalize_path(&shared_root(home)),
            cluster: normalize_path(&Path::new(data_dir).join("postgres")),
        }
    }

    #[must_use]
    pub fn local(home: &str) -> Self {
        Self::at(
            home,
            &format!("{}/data", bfm_engine::core::compat::state_dir(home)),
        )
    }

    #[must_use]
    pub fn dist(&self, version: &str, target: &str) -> PathBuf {
        self.root.join("dist").join(format!("{version}-{target}"))
    }

    #[must_use]
    pub fn data(&self) -> PathBuf {
        self.cluster.join("data")
    }

    #[must_use]
    pub fn run(&self) -> PathBuf {
        self.cluster.join("run")
    }

    #[must_use]
    pub fn log(&self) -> PathBuf {
        self.cluster.join("postgres.log")
    }

    #[must_use]
    pub fn install_file(&self) -> PathBuf {
        self.root.join("install.json")
    }

    #[must_use]
    pub fn stranded(&self) -> Option<PathBuf> {
        let mut found: Vec<PathBuf> = std::fs::read_dir(&self.cluster)
            .ok()?
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n == "data.next" || n.starts_with("data.pg"))
            })
            .collect();
        found.sort();
        found.pop()
    }

    #[must_use]
    pub fn data_version(&self) -> Option<String> {
        std::fs::read_to_string(self.data().join("PG_VERSION")).ok()
    }

    #[must_use]
    pub(crate) fn password_file(&self) -> PathBuf {
        self.cluster.join("password")
    }

    pub fn init_auth(&self) -> Result<Option<PathBuf>, String> {
        if crate::platform::UNIX_SOCKETS {
            return Ok(None);
        }
        private_dir(&self.cluster)?;
        let f = self.password_file();
        if !f.exists() {
            let pw = uuid::Uuid::new_v4().simple().to_string();
            crate::private_file::write_private(&f.to_string_lossy(), &pw)
                .map_err(|e| format!("{}: {e}", f.display()))?;
        }
        Ok(Some(f))
    }

    fn password(&self) -> Result<String, String> {
        let f = self.password_file();
        std::fs::read_to_string(&f)
            .map(|s| s.trim().to_owned())
            .map_err(|e| format!("{}: {e}", f.display()))
    }

    pub fn running_addr(&self) -> Result<Option<cluster::Addr>, String> {
        cluster::pid_addr(&self.data(), || self.password())
    }

    pub fn addr(&self) -> Result<cluster::Addr, String> {
        if crate::platform::UNIX_SOCKETS {
            return self.socket_dir().map(cluster::Addr::Socket);
        }
        self.init_auth()?;
        Ok(cluster::Addr::Tcp {
            port: cluster::free_port()?,
            password: self.password()?,
        })
    }

    pub fn socket_dir(&self) -> Result<PathBuf, String> {
        let uid = private_dir(&self.cluster)?
            .ok_or_else(|| format!("{}: no owner uid to name a socket", self.cluster.display()))?;
        let dir = cluster::socket_dir(&self.run(), &std::env::temp_dir(), uid);
        owned_private_dir(&dir, uid)?;
        Ok(dir)
    }

    fn owner_uid(&self) -> Result<u32, String> {
        [self.cluster.as_path(), self.root.as_path()]
            .into_iter()
            .chain(self.root.ancestors())
            .chain(self.cluster.ancestors())
            .find_map(|p| {
                std::fs::symlink_metadata(p)
                    .ok()
                    .and_then(|m| crate::platform::uid(&m))
            })
            .ok_or_else(|| format!("{}: no owner uid to name a socket", self.cluster.display()))
    }

    pub fn expected_dsn(&self) -> Result<Option<String>, String> {
        if !crate::platform::UNIX_SOCKETS {
            return Ok(None);
        }
        let uid = self.owner_uid()?;
        let dir = cluster::socket_dir(&self.run(), &std::env::temp_dir(), uid);
        Ok(Some(cluster::dsn(
            &cluster::Addr::Socket(dir),
            &cluster::NEW,
        )))
    }

    #[must_use]
    pub fn is_local_dsn(&self, dsn: &str) -> bool {
        let Ok(u) = url::Url::parse(dsn) else {
            return false;
        };
        if crate::platform::UNIX_SOCKETS {
            let Ok(uid) = self.owner_uid() else {
                return false;
            };
            if !matches!(u.scheme(), "postgres" | "postgresql")
                || !u.username().is_empty()
                || u.password().is_some()
                || u.host_str().is_some()
                || u.port().is_some()
                || u.path().trim_start_matches('/') != cluster::DB
            {
                return false;
            }
            let mut user_ok = false;
            let mut port_ok = false;
            let mut ssl_ok = false;
            let mut host: Option<String> = None;
            for (k, v) in u.query_pairs() {
                match k.as_ref() {
                    "user" => user_ok = v == cluster::USER,
                    "port" => port_ok = v == cluster::PORT.to_string(),
                    "sslmode" => ssl_ok = v == "disable",
                    "host" => host = Some(v.into_owned()),
                    _ => return false,
                }
            }
            if !(user_ok && port_ok && ssl_ok) {
                return false;
            }
            let Some(host) = host else {
                return false;
            };
            let host_path = Path::new(&host);
            if !host_path.is_absolute() {
                return false;
            }
            let expected_run = normalize_path(&self.run());
            if normalize_path(host_path) == expected_run {
                return true;
            }
            let fallback = cluster::fallback_name(&expected_run, uid);
            return host_path.file_name().and_then(|n| n.to_str()) == Some(fallback.as_str());
        }
        let Ok(pw) = self.password() else {
            return false;
        };
        matches!(u.scheme(), "postgres" | "postgresql")
            && u.username() == cluster::USER
            && u.password() == Some(pw.as_str())
            && u.host_str() == Some(cluster::LOOPBACK)
            && u.path().trim_start_matches('/') == cluster::DB
    }
}

#[must_use]
pub fn shared_root(home: &str) -> PathBuf {
    Path::new(&bfm_engine::core::compat::state_dir(home)).join("postgres")
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Install {
    pub pg: String,
    pub target: String,
    pub sha256: String,
}

impl Install {
    #[must_use]
    pub fn of(p: &Pin) -> Self {
        Self {
            pg: p.version.to_owned(),
            target: p.target.to_owned(),
            sha256: p.sha256.to_owned(),
        }
    }
}

pub fn read_install(l: &Layout) -> Result<Option<Install>, String> {
    let path = l.install_file();
    match std::fs::read_to_string(&path) {
        Ok(s) => serde_json::from_str(&s)
            .map(Some)
            .map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

pub fn write_install(l: &Layout, i: &Install) -> Result<(), String> {
    private_dir(&l.root)?;
    let path = l.install_file();
    let tmp = l.root.join("install.json.tmp");
    let body = serde_json::to_string_pretty(i).map_err(|e| e.to_string())? + "\n";
    let err = |e: std::io::Error| format!("{}: {e}", path.display());
    let mut f = crate::platform::private_opts()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&tmp)
        .map_err(err)?;
    std::io::Write::write_all(&mut f, body.as_bytes()).map_err(err)?;
    crate::platform::set_file_mode(&f, 0o600).map_err(err)?;
    f.sync_all().map_err(err)?;
    drop(f);
    std::fs::rename(&tmp, &path).map_err(err)
}

#[must_use]
pub fn installed(l: &Layout) -> bool {
    read_install(l)
        .ok()
        .flatten()
        .is_some_and(|i| dist::installed(&l.dist(&i.pg, &i.target)))
}

pub fn private_dir(p: &Path) -> Result<Option<u32>, String> {
    let err = |e: std::io::Error| format!("{}: {e}", p.display());
    crate::platform::create_private_dir(p).map_err(err)?;
    let m = std::fs::symlink_metadata(p).map_err(err)?;
    if !m.is_dir() {
        return Err(format!("{} is not a directory", p.display()));
    }
    if crate::platform::is_owner_only_dir(&m) == Some(false) {
        crate::platform::set_mode(p, 0o700).map_err(err)?;
    }
    Ok(crate::platform::uid(&m))
}

pub fn owned_private_dir(p: &Path, uid: u32) -> Result<(), String> {
    if private_dir(p)? != Some(uid) {
        return Err(format!("{} is owned by another user", p.display()));
    }
    Ok(())
}

#[must_use]
pub fn not_installed() -> String {
    "local PostgreSQL is not installed; run `superaligned doctor --fix` (superaligned never downloads PostgreSQL while serving)".to_owned()
}

pub struct Running {
    pub dsn: String,
    password: Option<String>,
    pub names: cluster::Names,
    pub started: bool,
    dist: PathBuf,
    data: PathBuf,
}

impl std::fmt::Debug for Running {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let dsn = match self.password.as_deref().filter(|p| !p.is_empty()) {
            Some(p) => self.dsn.replace(p, "<redacted>"),
            None => self.dsn.clone(),
        };
        f.debug_struct("Running")
            .field("dsn", &dsn)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .field("names", &self.names)
            .field("started", &self.started)
            .field("dist", &self.dist)
            .field("data", &self.data)
            .finish()
    }
}

impl Running {
    pub async fn stop(&self) -> Result<(), String> {
        cluster::stop(&self.dist, &self.data).await
    }

    pub async fn dump(&self, out: &Path) -> Result<(), String> {
        let addr = cluster::pid_addr(&self.data, || {
            self.password
                .clone()
                .ok_or_else(|| format!("{}: no password for a TCP cluster", self.data.display()))
        })?
        .ok_or_else(|| format!("{}: no address in postmaster.pid", self.data.display()))?;
        let mut cmd = cluster::tool(&self.dist, "pg_dump");
        cluster::connect(&mut cmd, &addr);
        cmd.args(["-U", self.names.user, "-d", self.names.db, "-Fc", "-Z", "6"]);
        dump_into(&mut cmd, out).await
    }

    pub async fn stop_if_started(&self) -> Result<(), String> {
        if !self.started {
            return Ok(());
        }
        self.stop().await
    }
}

pub async fn dump_into(cmd: &mut tokio::process::Command, out: &Path) -> Result<(), String> {
    let f = crate::platform::private_opts()
        .write(true)
        .create_new(true)
        .open(out)
        .map_err(|e| format!("{}: {e}", out.display()))?;
    let name = format!("{:?}", cmd.as_std().get_program());
    let res = cmd
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::from(f))
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("{name}: {e}"))?
        .wait_with_output()
        .await
        .map_err(|e| format!("{name}: {e}"))
        .and_then(|o| {
            if o.status.success() {
                return Ok(());
            }
            let msg = String::from_utf8_lossy(&o.stderr).trim().to_owned();
            Err(format!("{name} failed ({}): {msg}", o.status))
        });
    if res.is_err() {
        let _ = std::fs::remove_file(out);
    }
    res
}

pub async fn attached(l: &Layout) -> Result<Option<String>, String> {
    let Some(inst) = read_install(l)? else {
        return Ok(None);
    };
    let dist = l.dist(&inst.pg, &inst.target);
    if !dist::installed(&dist) || !cluster::running(&dist, &l.data()).await {
        return Ok(None);
    }
    let Some(addr) = l.running_addr()? else {
        return Ok(None);
    };
    Ok(Some(cluster::dsn(&addr, &cluster::NEW)))
}

#[cfg(any(unix, test))]
fn parse_proc_uid_is_root(status: &str) -> Option<bool> {
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("Uid:") {
            let mut fields = rest.split_whitespace();
            let real = fields.next();
            let effective = fields.next();
            return Some(effective == Some("0") || real == Some("0"));
        }
    }
    None
}

#[cfg(unix)]
fn is_root_user() -> bool {
    if let Ok(status) = std::fs::read_to_string("/proc/self/status")
        && let Some(root) = parse_proc_uid_is_root(&status)
    {
        return root;
    }
    std::process::Command::new("id")
        .arg("-u")
        .output()
        .ok()
        .is_some_and(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == "0")
}

#[cfg(not(unix))]
fn is_root_user() -> bool {
    false
}

pub(crate) fn refuse_root_for_local_pg() -> Result<(), String> {
    if is_root_user() {
        return Err(
            "local PostgreSQL cannot run as root; run as a non-root user, or pass --docker or --database-url <url>"
                .to_owned(),
        );
    }
    Ok(())
}

pub async fn ensure_running(l: &Layout) -> Result<Running, String> {
    let inst = read_install(l)?.ok_or_else(not_installed)?;
    let dist = l.dist(&inst.pg, &inst.target);
    if !cluster::bin(&dist, "postgres").exists() {
        return Err(not_installed());
    }
    match upgrade::plan(l.data_version().as_deref(), &inst.pg) {
        Plan::Fresh => {
            if let Some(p) = l.stranded() {
                return Err(format!(
                    "{} has no cluster but {} is left from an upgrade; move it back to {} or remove it",
                    l.data().display(),
                    p.display(),
                    l.data().display()
                ));
            }
            refuse_root_for_local_pg()?;
            private_dir(&l.cluster)?;
            let pw = l.init_auth()?;
            cluster::initdb(&dist, &l.data(), cluster::USER, pw.as_deref(), &[]).await?;
        }
        Plan::Same => {}
        Plan::Major { from, to } => {
            return Err(format!(
                "the local cluster is PostgreSQL {from} but the installed binaries are {to}; run `superaligned doctor --fix`"
            ));
        }
        Plan::Refuse(e) => return Err(e),
    }
    refuse_root_for_local_pg()?;
    let data = l.data();
    if cluster::running(&dist, &data).await {
        let addr = l
            .running_addr()?
            .ok_or_else(|| format!("{}: no address in postmaster.pid", data.display()))?;
        let names = cluster::ensure_db(&dist, &addr).await?;
        return Ok(Running {
            dsn: cluster::dsn(&addr, &names),
            password: addr.password().map(str::to_owned),
            names,
            started: false,
            dist,
            data,
        });
    }
    let addr = l.addr()?;
    cluster::start(&dist, &data, &l.log(), &addr).await?;
    let names = match cluster::ensure_db(&dist, &addr).await {
        Ok(n) => n,
        Err(e) => {
            let _ = cluster::stop(&dist, &data).await;
            return Err(e);
        }
    };
    Ok(Running {
        dsn: cluster::dsn(&addr, &names),
        password: addr.password().map(str::to_owned),
        names,
        started: true,
        dist,
        data,
    })
}

pub async fn install_with_progress(
    l: &Layout,
    pin: &Pin,
    client: &reqwest::Client,
    url_override: Option<&str>,
    progress: Option<dist::Progress<'_>>,
) -> Result<Vec<String>, String> {
    let dst = dist::fetch_with_progress(l, pin, client, url_override, progress).await?;
    let mut out = vec![format!(
        "PostgreSQL {} ({}) is in {}",
        pin.version,
        pin.target,
        dst.display()
    )];
    match upgrade::plan(l.data_version().as_deref(), pin.version) {
        Plan::Fresh | Plan::Same => {
            let prev = read_install(l)?;
            write_install(l, &Install::of(pin))?;
            if let Some(p) = prev.filter(|p| p.pg != pin.version) {
                out.push(format!(
                    "switched from PostgreSQL {}; a running `superaligned serve` picks it up on its next start",
                    p.pg
                ));
            }
        }
        Plan::Major { from, to } => out.push(format!(
            "the local cluster is PostgreSQL {from}; run `superaligned doctor --fix` to move it to {to}"
        )),
        Plan::Refuse(e) => return Err(e),
    }
    Ok(out)
}

pub async fn install(
    l: &Layout,
    pin: &Pin,
    client: &reqwest::Client,
) -> Result<Vec<String>, String> {
    install_with_progress(l, pin, client, None, None).await
}

pub fn host_pin() -> Result<Pin, String> {
    let t = target::target(&target::host())?;
    pins::pin(t).ok_or_else(|| format!("no PostgreSQL pin for {t}"))
}

pub fn http_client() -> Result<reqwest::Client, String> {
    crate::http::client()
}

pub async fn run_install(l: &Layout) -> Result<Vec<String>, String> {
    refuse_root_for_local_pg()?;
    let pin = host_pin()?;
    if !dist::installed(&l.dist(pin.version, pin.target)) {
        eprintln!(
            "downloading PostgreSQL {} for {} ({} MB)",
            pin.version,
            pin.target,
            pin.size / 1_000_000
        );
    }
    install(l, &pin, &http_client()?).await
}

#[cfg(test)]
mod tests;
