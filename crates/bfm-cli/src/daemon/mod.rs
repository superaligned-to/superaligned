pub mod inspect;
#[cfg(test)]
mod tests;

use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::Duration;

use bfm_core::json::num;
use bfm_core::temporal::{iso_instant, parse_instant};
use bfm_service::config::Config;
use serde_json::Value;

pub use inspect::ManagedService;

use crate::private_file::write_private;
use crate::result::CommandResult;
use crate::server_guard::serve_lock_path;
use crate::sys::{Sys, now_ms};

const POLL_MS: u64 = 100;
const START_TIMEOUT_MS: f64 = 30_000.0;
const STOP_GRACE_MS: f64 = 10_000.0;
const KILL_GRACE_MS: f64 = 2_000.0;
const PORT_FREE_TIMEOUT_MS: f64 = 10_000.0;
const PROBE_TIMEOUT_MS: u64 = 2_000;
const LOG_TAIL: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Health {
    Answering,
    Silent,
    Foreign,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ServerRecord {
    pub pid: u32,
    pub identity: String,
    pub address: String,
    pub port: u16,
    pub log_path: String,
    pub config_path: String,
    pub started_at: String,
}

enum Liveness {
    Stopped,
    Gone(ServerRecord),
    Recycled(ServerRecord),
    Running(ServerRecord),
}

pub trait Ops: Sync {
    fn identify(&self, pid: u32) -> Option<String>;
    fn signal(&self, pid: u32, sig: &str);
    fn launch(&self, args: &[String], log_path: &str, cwd: &str) -> Option<u32>;
    fn probe(&self, address: &str, port: u16) -> impl Future<Output = Health> + Send;
    fn free(&self, address: &str, port: u16) -> impl Future<Output = bool> + Send;
    fn log_tail(&self, log_path: &str) -> Vec<String>;
    fn now(&self) -> f64;
    fn wait(&self, ms: u64) -> impl Future<Output = ()> + Send;

    fn serve_locked(&self, _home: &str) -> bool {
        false
    }

    fn service_state(&self, _sys: &Sys, _config_path: &str) -> Option<ManagedService> {
        None
    }

    fn restart_service(
        &self,
        _cfg: &Config,
        _config_path: &str,
        _sys: &Sys,
        _svc: &ManagedService,
    ) -> impl Future<Output = Option<CommandResult>> + Send {
        async { None }
    }
}

pub struct RealOps;

pub fn server_record_path(data_dir: &str) -> PathBuf {
    Path::new(data_dir).join("state").join("server.json")
}

pub fn server_log_path(data_dir: &str) -> String {
    Path::new(data_dir)
        .join("logs")
        .join("server.log")
        .to_string_lossy()
        .into_owned()
}

pub fn read_server_record(data_dir: &str) -> Option<ServerRecord> {
    let raw = std::fs::read_to_string(server_record_path(data_dir)).ok()?;
    let v = serde_json::from_str::<Value>(&raw).ok()?;
    let s = |k: &str| match v.get(k) {
        Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
        _ => None,
    };
    let n = |k: &str| match v.get(k) {
        Some(Value::Number(n)) => n
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .filter(|n| *n > 0),
        _ => None,
    };
    Some(ServerRecord {
        pid: n("pid")?,
        identity: s("identity")?,
        address: s("address")?,
        port: u16::try_from(n("port")?).ok()?,
        log_path: s("logPath")?,
        config_path: s("configPath")?,
        started_at: s("startedAt")?,
    })
}

pub fn write_server_record(data_dir: &str, r: &ServerRecord) -> std::io::Result<()> {
    let target = server_record_path(data_dir);
    if let Some(dir) = target.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let body = Value::Object(
        vec![
            ("pid".to_owned(), num(f64::from(r.pid))),
            ("identity".to_owned(), Value::String(r.identity.clone())),
            ("address".to_owned(), Value::String(r.address.clone())),
            ("port".to_owned(), num(f64::from(r.port))),
            ("logPath".to_owned(), Value::String(r.log_path.clone())),
            (
                "configPath".to_owned(),
                Value::String(r.config_path.clone()),
            ),
            ("startedAt".to_owned(), Value::String(r.started_at.clone())),
        ]
        .into_iter()
        .collect(),
    );
    write_private(
        &target.to_string_lossy(),
        &format!(
            "{}\n",
            serde_json::to_string_pretty(&body).unwrap_or_default()
        ),
    )
}

pub fn clear_server_record(data_dir: &str) {
    let _ = std::fs::remove_file(server_record_path(data_dir));
}

fn host_for(address: &str) -> &str {
    match address {
        "0.0.0.0" => "127.0.0.1",
        "::" | "::0" => "::1",
        a => a,
    }
}

impl Ops for RealOps {
    fn identify(&self, pid: u32) -> Option<String> {
        crate::platform::identify(pid)
    }

    fn signal(&self, pid: u32, sig: &str) {
        crate::platform::signal(pid, sig);
    }

    fn launch(&self, args: &[String], log_path: &str, cwd: &str) -> Option<u32> {
        if let Some(dir) = Path::new(log_path).parent() {
            std::fs::create_dir_all(dir).ok()?;
        }
        let log = crate::platform::private_opts()
            .create(true)
            .append(true)
            .open(log_path)
            .ok()?;
        crate::platform::set_mode(Path::new(log_path), 0o600).ok()?;
        let err = log.try_clone().ok()?;
        let exe = std::env::current_exe().ok()?;
        let child = crate::platform::spawn_detached(
            std::process::Command::new(exe)
                .args(args)
                .current_dir(cwd)
                .stdin(std::process::Stdio::null())
                .stdout(log)
                .stderr(err),
        )
        .ok()?;
        Some(child.id())
    }

    fn probe(&self, address: &str, port: u16) -> impl Future<Output = Health> + Send {
        let host = host_for(address);
        let host = if host.contains(':') {
            format!("[{host}]")
        } else {
            host.to_owned()
        };
        async move {
            let Ok(client) = crate::http::client() else {
                return Health::Silent;
            };
            let res = client
                .get(format!("http://{host}:{port}/healthz"))
                .timeout(Duration::from_millis(PROBE_TIMEOUT_MS))
                .send()
                .await;
            let Ok(res) = res else {
                return Health::Silent;
            };
            let status = res.status().as_u16();
            let Ok(body) = res.text().await else {
                return Health::Foreign;
            };
            let product = serde_json::from_str::<Value>(&body)
                .ok()
                .and_then(|v| v.get("product").and_then(Value::as_str).map(str::to_owned));
            let ours = product.as_deref().is_some_and(|p| {
                p == bfm_server::routes::HEALTHZ_PRODUCT
                    || p == bfm_server::routes::OLD_HEALTHZ_PRODUCT
            });
            if status == 200 && ours {
                Health::Answering
            } else {
                Health::Foreign
            }
        }
    }

    fn free(&self, address: &str, port: u16) -> impl Future<Output = bool> + Send {
        let address = address.to_owned();
        async move {
            tokio::net::TcpListener::bind((address.as_str(), port))
                .await
                .is_ok()
        }
    }

    fn log_tail(&self, log_path: &str) -> Vec<String> {
        let Ok(raw) = std::fs::read_to_string(log_path) else {
            return Vec::new();
        };
        let lines: Vec<String> = raw
            .split('\n')
            .filter(|l| !l.trim().is_empty())
            .map(str::to_owned)
            .collect();
        lines[lines.len().saturating_sub(LOG_TAIL)..].to_vec()
    }

    fn now(&self) -> f64 {
        now_ms()
    }

    fn wait(&self, ms: u64) -> impl Future<Output = ()> + Send {
        tokio::time::sleep(Duration::from_millis(ms))
    }

    fn serve_locked(&self, home: &str) -> bool {
        inspect::real_serve_locked(home)
    }

    fn service_state(&self, sys: &Sys, config_path: &str) -> Option<ManagedService> {
        inspect::real_service_state(sys, config_path)
    }

    fn restart_service(
        &self,
        cfg: &Config,
        config_path: &str,
        sys: &Sys,
        _svc: &ManagedService,
    ) -> impl Future<Output = Option<CommandResult>> + Send {
        let cfg = cfg.clone();
        let config_path = config_path.to_owned();
        let sys = sys.clone();
        async move {
            let argv = vec!["restart".to_owned()];
            Some(crate::commands::service::run_service(&cfg, &argv, &config_path, &sys).await)
        }
    }
}

fn liveness_of(data_dir: &str, ops: &impl Ops) -> Liveness {
    let Some(record) = read_server_record(data_dir) else {
        return Liveness::Stopped;
    };
    match ops.identify(record.pid) {
        None => Liveness::Gone(record),
        Some(seen) if seen == record.identity => Liveness::Running(record),
        Some(_) => Liveness::Recycled(record),
    }
}

fn stale_note(live: &Liveness, data_dir: &str) -> String {
    match live {
        Liveness::Gone(r) => format!(
            "a record claims pid {} but no such process exists (stale record at {})",
            r.pid,
            server_record_path(data_dir).display()
        ),
        Liveness::Recycled(r) => format!(
            "pid {} is alive but is not the server that wrote the record - the pid was recycled",
            r.pid
        ),
        _ => String::new(),
    }
}

fn tail_note(ops: &impl Ops, log_path: &str) -> Vec<String> {
    let mut v = vec![format!("log: {log_path}")];
    v.extend(ops.log_tail(log_path).into_iter().map(|l| format!("  {l}")));
    v
}

fn health_note(h: Health) -> &'static str {
    match h {
        Health::Answering => "the listener answered /healthz as BFM",
        Health::Silent => "nothing accepted a connection on the port",
        Health::Foreign => "something answered on the port, but it did not identify as BFM",
    }
}

pub(crate) fn uptime_of(started_at: &str, now: f64) -> String {
    let ms = parse_instant(started_at).map_or(f64::NAN, |t| now - t);
    if !ms.is_finite() || ms < 0.0 {
        return "unknown".to_owned();
    }
    let s = (ms / 1000.0).floor() as u64;
    let parts = [
        (s / 86400, "d"),
        ((s / 3600) % 24, "h"),
        ((s / 60) % 60, "m"),
        (s % 60, "s"),
    ];
    let shown: Vec<String> = parts
        .iter()
        .filter(|(n, _)| *n > 0)
        .take(2)
        .map(|(n, u)| format!("{n}{u}"))
        .collect();
    if shown.is_empty() {
        "0s".to_owned()
    } else {
        shown.join(" ")
    }
}

fn result(code: u32, out: Vec<String>, err: Vec<String>) -> CommandResult {
    CommandResult {
        exit_code: code,
        out,
        err,
        linger: false,
    }
}

fn config_display(config_path: &str, sys: &Sys) -> String {
    inspect::normalize_path(config_path, &sys.cwd)
        .to_string_lossy()
        .into_owned()
}

fn service_prefix(svc: &ManagedService) -> &'static str {
    match svc {
        ManagedService::Launchd { domain, .. } if domain == "system" => "sudo ",
        ManagedService::Launchd { .. } | ManagedService::Systemd { .. } => "",
    }
}

fn service_start_refusal(svc: &ManagedService, cfg: &Config) -> Vec<String> {
    let prefix = service_prefix(svc);
    let manager = match svc {
        ManagedService::Launchd { domain, label, .. } => format!("launchd ({domain}, {label})"),
        ManagedService::Systemd { unit, .. } => format!("systemd ({unit})"),
    };
    vec![
        format!(
            "BFM is managed by {manager} on {}:{}.",
            cfg.listen_address, cfg.listen_port
        ),
        format!(
            "Run `{prefix}bfm service restart` to restart it, or `{prefix}bfm service uninstall` first."
        ),
    ]
}

fn service_stop_guidance(svc: &ManagedService) -> Vec<String> {
    let prefix = service_prefix(svc);
    let manager = match svc {
        ManagedService::Launchd { domain, label, .. } => format!("launchd ({domain}, {label})"),
        ManagedService::Systemd { unit, .. } => format!("systemd ({unit})"),
    };
    vec![
        format!("BFM is managed by {manager}, which restarts stopped processes."),
        format!(
            "Run `{prefix}bfm service uninstall` to stop and remove it, or `{prefix}bfm service restart` to restart it."
        ),
    ]
}

fn service_restart_fallback(svc: &ManagedService) -> String {
    let prefix = service_prefix(svc);
    format!("Run `{prefix}bfm service restart` to restart the service.")
}

fn answering_stop_guidance(cfg: &Config, locked: bool) -> Vec<String> {
    if locked {
        vec![
            format!(
                "BFM is running in the foreground (`bfm serve`) on {}:{}.",
                cfg.listen_address, cfg.listen_port
            ),
            "Stop it with Ctrl-C in its terminal.".to_owned(),
        ]
    } else {
        vec![
            format!(
                "BFM is answering on {}:{}, not managed by `bfm start` or a service.",
                cfg.listen_address, cfg.listen_port
            ),
            "Stop the process listening on that port directly.".to_owned(),
        ]
    }
}

fn answering_restart_guidance(cfg: &Config, locked: bool) -> Vec<String> {
    if locked {
        vec![
            format!(
                "BFM is running in the foreground (`bfm serve`) on {}:{}.",
                cfg.listen_address, cfg.listen_port
            ),
            "Stop it with Ctrl-C in its terminal and start it again.".to_owned(),
        ]
    } else {
        vec![
            format!(
                "BFM is answering on {}:{}, not managed by `bfm start` or a service.",
                cfg.listen_address, cfg.listen_port
            ),
            "Stop the process listening on that port before starting BFM again.".to_owned(),
        ]
    }
}

fn service_status(
    cfg: &Config,
    config_path: &str,
    sys: &Sys,
    svc: &ManagedService,
    health: Health,
    stale: Option<String>,
) -> CommandResult {
    let up = health == Health::Answering;
    let log_path = server_log_path(&cfg.data_dir);
    let config_line = format!("config: {}", config_display(config_path, sys));
    let mut out = match svc {
        ManagedService::Launchd {
            domain,
            label,
            state,
            pid,
        } => {
            let headline = if up {
                "BFM is running and answering"
            } else {
                "BFM is loaded as a service but not answering"
            };
            let mut lines = vec![
                headline.to_owned(),
                format!("mode: service (launchd {domain})"),
                format!("service: {label}"),
                format!("state: {}", state.as_deref().unwrap_or("unknown")),
                format!(
                    "pid: {}",
                    pid.map_or_else(|| "none".to_owned(), |p| p.to_string())
                ),
                format!("address: {}:{}", cfg.listen_address, cfg.listen_port),
                config_line,
                format!("log: {log_path}"),
                format!("health: {}", health_note(health)),
            ];
            if domain.starts_with("user/") {
                lines.push(crate::commands::service::BOOT_NOTE.to_owned());
            }
            lines
        }
        ManagedService::Systemd { unit, active, pid } => {
            let headline = if up {
                "BFM is running and answering"
            } else {
                "BFM is installed as a service but not answering"
            };
            vec![
                headline.to_owned(),
                "mode: service (systemd user)".to_owned(),
                format!("service: {unit}"),
                format!("state: {active}"),
                format!(
                    "pid: {}",
                    pid.map_or_else(|| "none".to_owned(), |p| p.to_string())
                ),
                format!("address: {}:{}", cfg.listen_address, cfg.listen_port),
                config_line,
                format!("log: {log_path}"),
                format!("health: {}", health_note(health)),
            ]
        }
    };
    if let Some(note) = stale {
        out.push(note);
    }
    result(u32::from(!up), out, Vec::new())
}

fn serve_status(
    cfg: &Config,
    config_path: &str,
    sys: &Sys,
    locked: bool,
    stale: Option<String>,
) -> CommandResult {
    let mode = if locked {
        "foreground (serve)"
    } else {
        "external"
    };
    let mut out = vec![
        "BFM is running and answering".to_owned(),
        format!("mode: {mode}"),
        format!("address: {}:{}", cfg.listen_address, cfg.listen_port),
        format!("config: {}", config_display(config_path, sys)),
    ];
    if locked {
        out.push(format!("lock: {}", serve_lock_path(&sys.home).display()));
    }
    out.push(format!("log: {}", server_log_path(&cfg.data_dir)));
    out.push(format!("health: {}", health_note(Health::Answering)));
    if let Some(note) = stale {
        out.push(note);
    }
    result(0, out, Vec::new())
}

fn locked_silent_status(
    cfg: &Config,
    config_path: &str,
    sys: &Sys,
    stale: Option<String>,
) -> CommandResult {
    let mut out = vec![
        "BFM is not answering".to_owned(),
        "mode: none on this port (serve.lock held under this home)".to_owned(),
        format!("address: {}:{}", cfg.listen_address, cfg.listen_port),
        format!("config: {}", config_display(config_path, sys)),
        format!("lock: {}", serve_lock_path(&sys.home).display()),
        format!("health: {}", health_note(Health::Silent)),
        "note: another server under this home holds serve.lock, or this config is starting up"
            .to_owned(),
    ];
    if let Some(note) = stale {
        out.push(note);
    }
    result(1, out, Vec::new())
}

pub async fn await_answer(cfg: &Config, ops: &impl Ops, timeout_ms: f64) -> Health {
    let deadline = ops.now() + timeout_ms;
    loop {
        let h = ops.probe(&cfg.listen_address, cfg.listen_port as u16).await;
        if h == Health::Answering || ops.now() >= deadline {
            return h;
        }
        ops.wait(POLL_MS).await;
    }
}

async fn await_gone(r: &ServerRecord, ops: &impl Ops, timeout_ms: f64) -> bool {
    let deadline = ops.now() + timeout_ms;
    loop {
        if ops.identify(r.pid).as_deref() != Some(r.identity.as_str()) {
            return true;
        }
        if ops.now() >= deadline {
            return false;
        }
        ops.wait(POLL_MS).await;
    }
}

async fn await_free(cfg: &Config, ops: &impl Ops, timeout_ms: f64) -> bool {
    let deadline = ops.now() + timeout_ms;
    loop {
        if ops.free(&cfg.listen_address, cfg.listen_port as u16).await {
            return true;
        }
        if ops.now() >= deadline {
            return false;
        }
        ops.wait(POLL_MS).await;
    }
}

async fn start(cfg: &Config, config_path: &str, sys: &Sys, ops: &impl Ops) -> CommandResult {
    let live = liveness_of(&cfg.data_dir, ops);
    if let Liveness::Running(r) = &live {
        return result(
            1,
            Vec::new(),
            vec![
                format!(
                    "BFM is already running (pid {}) on {}:{}",
                    r.pid, r.address, r.port
                ),
                "Run `bfm restart` to replace it, or `bfm stop` first.".to_owned(),
            ],
        );
    }
    let mut out = Vec::new();
    if !matches!(live, Liveness::Stopped) {
        out.push(stale_note(&live, &cfg.data_dir));
        clear_server_record(&cfg.data_dir);
    }
    if let Some(svc) = ops.service_state(sys, config_path) {
        return result(1, out, service_start_refusal(&svc, cfg));
    }
    let health = ops.probe(&cfg.listen_address, cfg.listen_port as u16).await;
    if health == Health::Answering {
        let locked = ops.serve_locked(&sys.home);
        let err = if locked {
            vec![
                format!(
                    "BFM is already running in the foreground (`bfm serve`) on {}:{}.",
                    cfg.listen_address, cfg.listen_port
                ),
                "Stop it with Ctrl-C in its terminal first.".to_owned(),
            ]
        } else {
            vec![
                format!(
                    "BFM is already answering on {}:{}.",
                    cfg.listen_address, cfg.listen_port
                ),
                "Stop that listener before running `bfm start`.".to_owned(),
            ]
        };
        return result(1, out, err);
    }
    if health == Health::Foreign {
        return result(
            1,
            out,
            vec![format!(
                "cannot start BFM on {}:{}: {}",
                cfg.listen_address,
                cfg.listen_port,
                health_note(health)
            )],
        );
    }
    let log_path = server_log_path(&cfg.data_dir);
    let target = std::path::absolute(config_path)
        .unwrap_or_else(|_| PathBuf::from(config_path))
        .to_string_lossy()
        .into_owned();
    let cwd = Path::new(&target)
        .parent()
        .map_or_else(|| ".".to_owned(), |p| p.to_string_lossy().into_owned());
    let args = vec!["serve".to_owned(), "--config".to_owned(), target.clone()];
    let Some(pid) = ops.launch(&args, &log_path, &cwd) else {
        let mut e = vec!["could not launch the server".to_owned()];
        e.extend(tail_note(ops, &log_path));
        return result(1, out, e);
    };
    let Some(seen) = ops.identify(pid) else {
        let mut e = vec![format!("the server exited immediately (pid {pid})")];
        e.extend(tail_note(ops, &log_path));
        return result(1, out, e);
    };
    let _ = write_server_record(
        &cfg.data_dir,
        &ServerRecord {
            pid,
            identity: seen,
            address: cfg.listen_address.clone(),
            port: cfg.listen_port as u16,
            log_path: log_path.clone(),
            config_path: target,
            started_at: iso_instant(ops.now()).unwrap_or_default(),
        },
    );
    if await_answer(cfg, ops, START_TIMEOUT_MS).await == Health::Answering {
        out.push(format!(
            "BFM listening on {}:{} (pid {pid})",
            cfg.listen_address, cfg.listen_port
        ));
        out.push(format!("log: {log_path}"));
        return result(0, out, Vec::new());
    }
    if !matches!(liveness_of(&cfg.data_dir, ops), Liveness::Running(_)) {
        clear_server_record(&cfg.data_dir);
        let mut e = vec![format!("the server exited before it listened (pid {pid})")];
        e.extend(tail_note(ops, &log_path));
        return result(1, out, e);
    }
    let mut e = vec![format!(
        "pid {pid} is up but nothing answered on {}:{}",
        cfg.listen_address, cfg.listen_port
    )];
    e.extend(tail_note(ops, &log_path));
    result(1, out, e)
}

async fn stop(cfg: &Config, config_path: &str, sys: &Sys, ops: &impl Ops) -> CommandResult {
    let live = liveness_of(&cfg.data_dir, ops);
    let r = match &live {
        Liveness::Running(r) => r.clone(),
        _ => {
            let stale =
                (!matches!(live, Liveness::Stopped)).then(|| stale_note(&live, &cfg.data_dir));
            if let Some(svc) = ops.service_state(sys, config_path) {
                if stale.is_some() {
                    clear_server_record(&cfg.data_dir);
                }
                return result(1, stale.into_iter().collect(), service_stop_guidance(&svc));
            }
            let locked = ops.serve_locked(&sys.home);
            let health = ops.probe(&cfg.listen_address, cfg.listen_port as u16).await;
            if health == Health::Answering {
                if stale.is_some() {
                    clear_server_record(&cfg.data_dir);
                }
                return result(
                    1,
                    stale.into_iter().collect(),
                    answering_stop_guidance(cfg, locked),
                );
            }
            if let Some(note) = stale {
                clear_server_record(&cfg.data_dir);
                return result(0, vec![note, "nothing to stop".to_owned()], Vec::new());
            }
            return result(0, vec!["BFM is not running".to_owned()], Vec::new());
        }
    };
    ops.signal(r.pid, "TERM");
    if await_gone(&r, ops, STOP_GRACE_MS).await {
        clear_server_record(&cfg.data_dir);
        return result(0, vec![format!("stopped BFM (pid {})", r.pid)], Vec::new());
    }
    ops.signal(r.pid, "KILL");
    if await_gone(&r, ops, KILL_GRACE_MS).await {
        clear_server_record(&cfg.data_dir);
        return result(
            0,
            vec![format!(
                "pid {} ignored SIGTERM for {}s and was killed",
                r.pid,
                STOP_GRACE_MS / 1000.0
            )],
            Vec::new(),
        );
    }
    result(
        1,
        Vec::new(),
        vec![format!("pid {} is still alive after SIGKILL", r.pid)],
    )
}

async fn restart(cfg: &Config, config_path: &str, sys: &Sys, ops: &impl Ops) -> CommandResult {
    let live = liveness_of(&cfg.data_dir, ops);
    if !matches!(live, Liveness::Running(_)) {
        let stale = (!matches!(live, Liveness::Stopped)).then(|| stale_note(&live, &cfg.data_dir));
        if let Some(svc) = ops.service_state(sys, config_path) {
            if stale.is_some() {
                clear_server_record(&cfg.data_dir);
            }
            if let Some(mut res) = ops.restart_service(cfg, config_path, sys, &svc).await {
                if let Some(note) = stale {
                    res.out.insert(0, note);
                }
                return res;
            }
            return result(
                1,
                stale.into_iter().collect(),
                vec![service_restart_fallback(&svc)],
            );
        }
        let locked = ops.serve_locked(&sys.home);
        let health = ops.probe(&cfg.listen_address, cfg.listen_port as u16).await;
        if health == Health::Answering {
            if stale.is_some() {
                clear_server_record(&cfg.data_dir);
            }
            return result(
                1,
                stale.into_iter().collect(),
                answering_restart_guidance(cfg, locked),
            );
        }
        if health == Health::Foreign {
            if stale.is_some() {
                clear_server_record(&cfg.data_dir);
            }
            return result(
                1,
                stale.into_iter().collect(),
                vec![format!(
                    "cannot start BFM on {}:{}: {}",
                    cfg.listen_address,
                    cfg.listen_port,
                    health_note(health)
                )],
            );
        }
    }
    let halted = stop(cfg, config_path, sys, ops).await;
    if halted.exit_code != 0 {
        return halted;
    }
    if !await_free(cfg, ops, PORT_FREE_TIMEOUT_MS).await {
        return result(
            1,
            halted.out,
            vec![format!(
                "{}:{} is still bound, so nothing was started",
                cfg.listen_address, cfg.listen_port
            )],
        );
    }
    let mut started = start(cfg, config_path, sys, ops).await;
    let mut out = halted.out;
    out.append(&mut started.out);
    started.out = out;
    started
}

async fn status(cfg: &Config, config_path: &str, sys: &Sys, ops: &impl Ops) -> CommandResult {
    let live = liveness_of(&cfg.data_dir, ops);
    let r = match &live {
        Liveness::Running(r) => r.clone(),
        _ => {
            let stale =
                (!matches!(live, Liveness::Stopped)).then(|| stale_note(&live, &cfg.data_dir));
            if let Some(svc) = ops.service_state(sys, config_path) {
                let health = ops.probe(&cfg.listen_address, cfg.listen_port as u16).await;
                return service_status(cfg, config_path, sys, &svc, health, stale);
            }
            let locked = ops.serve_locked(&sys.home);
            let health = ops.probe(&cfg.listen_address, cfg.listen_port as u16).await;
            if health == Health::Answering {
                return serve_status(cfg, config_path, sys, locked, stale);
            }
            if locked && health == Health::Silent {
                return locked_silent_status(cfg, config_path, sys, stale);
            }
            return match &live {
                Liveness::Gone(r) | Liveness::Recycled(r) => {
                    let mut out = vec![
                        stale_note(&live, &cfg.data_dir),
                        format!("log: {}", r.log_path),
                        "Run `bfm start` to bring it back.".to_owned(),
                    ];
                    if health == Health::Foreign {
                        out.push(format!("health: {}", health_note(health)));
                    }
                    result(1, out, Vec::new())
                }
                Liveness::Stopped => {
                    if health == Health::Foreign {
                        result(
                            1,
                            vec![
                                "BFM is not running".to_owned(),
                                format!("address: {}:{}", cfg.listen_address, cfg.listen_port),
                                format!("health: {}", health_note(health)),
                            ],
                            Vec::new(),
                        )
                    } else {
                        result(
                            1,
                            vec![
                                "BFM is not running".to_owned(),
                                format!(
                                    "record: {} (absent)",
                                    server_record_path(&cfg.data_dir).display()
                                ),
                            ],
                            Vec::new(),
                        )
                    }
                }
                Liveness::Running(_) => result(1, Vec::new(), Vec::new()),
            };
        }
    };
    let health = ops.probe(&r.address, r.port).await;
    let up = health == Health::Answering;
    result(
        u32::from(!up),
        vec![
            if up {
                "BFM is running and answering"
            } else {
                "BFM is running but not answering"
            }
            .to_owned(),
            format!("pid: {}", r.pid),
            format!("address: {}:{}", r.address, r.port),
            format!("uptime: {}", uptime_of(&r.started_at, ops.now())),
            format!("config: {}", r.config_path),
            format!("log: {}", r.log_path),
            format!("health: {}", health_note(health)),
        ],
        Vec::new(),
    )
}

pub fn daemon_running(data_dir: &str, ops: &impl Ops) -> bool {
    matches!(liveness_of(data_dir, ops), Liveness::Running(_))
}

pub async fn run_daemon_with(
    cfg: &Config,
    command: &str,
    config_path: &str,
    sys: &Sys,
    ops: &impl Ops,
) -> CommandResult {
    match command {
        "start" => start(cfg, config_path, sys, ops).await,
        "stop" => stop(cfg, config_path, sys, ops).await,
        "restart" => restart(cfg, config_path, sys, ops).await,
        _ => status(cfg, config_path, sys, ops).await,
    }
}

pub async fn run_daemon_command(
    cfg: &Config,
    command: &str,
    config_path: &str,
    sys: &Sys,
) -> CommandResult {
    run_daemon_with(cfg, command, config_path, sys, &RealOps).await
}
