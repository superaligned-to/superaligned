use crate::pg_embedded::pins::{self, Pin};
use crate::pg_embedded::target::{host, target};
use crate::pg_embedded::upgrade::{self, Plan};
use crate::pg_embedded::{Layout, cluster, dist, install, read_install};
use crate::result::CommandResult;
use crate::server_guard::{serve_lock_path, try_exclusive};
use crate::sys::Sys;

const USAGE: [&str; 4] = [
    "usage: bfm postgres install|status|upgrade",
    "  install   download the pinned PostgreSQL for this machine into ~/.bfm/postgres",
    "  status    the installed binaries, the cluster's version, and whether it runs",
    "  upgrade   move the cluster to the pinned major with pg_upgrade (stop `bfm serve` first)",
];

pub async fn run_postgres(argv: &[String], data_dir: &str, sys: &Sys) -> CommandResult {
    let l = Layout::at(&sys.home, data_dir);
    let res = match argv.first().map(String::as_str) {
        Some("install") => run_install(&l).await,
        Some("status") => Ok(status(&l).await),
        Some("upgrade") => run_upgrade(&l, sys).await,
        _ => return CommandResult::fail(USAGE.iter().map(|s| (*s).to_owned()).collect()),
    };
    match res {
        Ok(out) => CommandResult::ok(out),
        Err(e) => CommandResult::fail(vec![e]),
    }
}

pub fn host_pin() -> Result<Pin, String> {
    let t = target(&host())?;
    pins::pin(t).ok_or_else(|| format!("no PostgreSQL pin for {t}"))
}

pub fn client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .build()
        .map_err(|e| e.to_string())
}

pub async fn run_install(l: &Layout) -> Result<Vec<String>, String> {
    let pin = host_pin()?;
    if !dist::installed(&l.dist(pin.version, pin.target)) {
        eprintln!(
            "downloading PostgreSQL {} for {} ({} MB)",
            pin.version,
            pin.target,
            pin.size / 1_000_000
        );
    }
    install(l, &pin, &client()?).await
}

async fn status(l: &Layout) -> Vec<String> {
    let mut out = vec![format!("cluster directory: {}", l.cluster.display())];
    let inst = match read_install(l) {
        Ok(Some(i)) => i,
        Ok(None) => {
            out.push("not installed; run `bfm postgres install`".to_owned());
            return out;
        }
        Err(e) => {
            out.push(e);
            return out;
        }
    };
    let dist = l.dist(&inst.pg, &inst.target);
    out.extend([
        format!(
            "binaries: PostgreSQL {} ({}) in {}",
            inst.pg,
            inst.target,
            dist.display()
        ),
        format!(
            "binaries present: {}",
            if dist::installed(&dist) { "yes" } else { "no" }
        ),
    ]);
    let data = l.data_version();
    out.push(format!(
        "cluster: {}",
        data.as_deref().map_or_else(
            || "not initialised".to_owned(),
            |v| format!("PostgreSQL {}", v.trim())
        )
    ));
    match upgrade::plan(data.as_deref(), &inst.pg) {
        Plan::Major { from, to } => out.push(format!(
            "upgrade needed: {from} -> {to}; run `bfm postgres upgrade`"
        )),
        Plan::Refuse(e) => out.push(e),
        Plan::Fresh | Plan::Same => {}
    }
    if dist::installed(&dist) && cluster::running(&dist, &l.data()).await {
        out.push(format!(
            "running: yes, {}",
            match l.running_addr() {
                Ok(Some(a)) => cluster::describe(&a),
                Ok(None) => "address unknown".to_owned(),
                Err(e) => format!("address unknown ({e})"),
            }
        ));
    } else {
        out.push("running: no".to_owned());
    }
    out
}

async fn run_upgrade(l: &Layout, sys: &Sys) -> Result<Vec<String>, String> {
    let pin = host_pin()?;
    let u = upgrade::prepare(l, &pin)?;
    let lock = serve_lock_path(&sys.home);
    let _held = match try_exclusive(&lock) {
        Ok(Some(f)) => f,
        Ok(None) => {
            return Err("`bfm serve` is running; stop it before upgrading PostgreSQL".to_owned());
        }
        Err(e) => return Err(format!("{}: {e}", lock.display())),
    };
    if !dist::installed(&l.dist(pin.version, pin.target)) {
        eprintln!(
            "downloading PostgreSQL {} for {} ({} MB)",
            pin.version,
            pin.target,
            pin.size / 1_000_000
        );
        dist::fetch(l, &pin, &client()?).await?;
    }
    let old = l.dist(&u.old.pg, &u.old.target);
    if cluster::running(&old, &l.data()).await {
        cluster::stop(&old, &l.data()).await?;
    }
    let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
    upgrade::run(l, &u, &stamp).await
}
