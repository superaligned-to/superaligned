use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::Duration;

use bfm_core::json::num;
use bfm_core::temporal::{iso_instant, parse_instant};
use bfm_service::config::Config;
use serde_json::Value;

use crate::private_file::write_private;
use crate::result::CommandResult;
use crate::sys::now_ms;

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
        let out = std::process::Command::new("ps")
            .args(["-o", "lstart=,command=", "-p", &pid.to_string()])
            .output()
            .ok()
            .filter(|o| o.status.success())?;
        let line = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        (!line.is_empty()).then_some(line)
    }

    fn signal(&self, pid: u32, sig: &str) {
        let _ = std::process::Command::new("kill")
            .args([format!("-{sig}"), pid.to_string()])
            .stderr(std::process::Stdio::null())
            .status();
    }

    fn launch(&self, args: &[String], log_path: &str, cwd: &str) -> Option<u32> {
        use std::os::unix::fs::OpenOptionsExt as _;
        use std::os::unix::fs::PermissionsExt as _;
        use std::os::unix::process::CommandExt as _;
        if let Some(dir) = Path::new(log_path).parent() {
            std::fs::create_dir_all(dir).ok()?;
        }
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(log_path)
            .ok()?;
        std::fs::set_permissions(log_path, std::fs::Permissions::from_mode(0o600)).ok()?;
        let err = log.try_clone().ok()?;
        let exe = std::env::current_exe().ok()?;
        let child = std::process::Command::new(exe)
            .args(args)
            .current_dir(cwd)
            .stdin(std::process::Stdio::null())
            .stdout(log)
            .stderr(err)
            .process_group(0)
            .spawn()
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

fn uptime_of(started_at: &str, now: f64) -> String {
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

async fn start(cfg: &Config, config_path: &str, ops: &impl Ops) -> CommandResult {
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

async fn stop(cfg: &Config, ops: &impl Ops) -> CommandResult {
    let live = liveness_of(&cfg.data_dir, ops);
    let r = match &live {
        Liveness::Stopped => {
            return result(0, vec!["BFM is not running".to_owned()], Vec::new());
        }
        Liveness::Running(r) => r.clone(),
        _ => {
            clear_server_record(&cfg.data_dir);
            return result(
                0,
                vec![
                    stale_note(&live, &cfg.data_dir),
                    "nothing to stop".to_owned(),
                ],
                Vec::new(),
            );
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

async fn restart(cfg: &Config, config_path: &str, ops: &impl Ops) -> CommandResult {
    let halted = stop(cfg, ops).await;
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
    let mut started = start(cfg, config_path, ops).await;
    let mut out = halted.out;
    out.append(&mut started.out);
    started.out = out;
    started
}

async fn status(cfg: &Config, ops: &impl Ops) -> CommandResult {
    let live = liveness_of(&cfg.data_dir, ops);
    let r = match &live {
        Liveness::Stopped => {
            return result(
                1,
                vec![
                    "BFM is not running".to_owned(),
                    format!(
                        "record: {} (absent)",
                        server_record_path(&cfg.data_dir).display()
                    ),
                ],
                Vec::new(),
            );
        }
        Liveness::Running(r) => r.clone(),
        Liveness::Gone(r) | Liveness::Recycled(r) => {
            return result(
                1,
                vec![
                    stale_note(&live, &cfg.data_dir),
                    format!("log: {}", r.log_path),
                    "Run `bfm start` to bring it back.".to_owned(),
                ],
                Vec::new(),
            );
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
    ops: &impl Ops,
) -> CommandResult {
    match command {
        "start" => start(cfg, config_path, ops).await,
        "stop" => stop(cfg, ops).await,
        "restart" => restart(cfg, config_path, ops).await,
        _ => status(cfg, ops).await,
    }
}

pub async fn run_daemon_command(cfg: &Config, command: &str, config_path: &str) -> CommandResult {
    run_daemon_with(cfg, command, config_path, &RealOps).await
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    struct Fake {
        alive: Mutex<Option<String>>,
        health: Mutex<Health>,
        signals: Mutex<Vec<String>>,
        clock: Mutex<f64>,
        launched: Mutex<u32>,
    }

    impl Fake {
        fn new() -> Self {
            Self {
                alive: Mutex::new(None),
                health: Mutex::new(Health::Silent),
                signals: Mutex::new(Vec::new()),
                clock: Mutex::new(1_000_000.0),
                launched: Mutex::new(0),
            }
        }
    }

    impl Ops for Fake {
        fn identify(&self, _pid: u32) -> Option<String> {
            self.alive.lock().map(|a| a.clone()).unwrap_or(None)
        }
        fn signal(&self, _pid: u32, sig: &str) {
            if let Ok(mut s) = self.signals.lock() {
                s.push(sig.to_owned());
            }
            if sig == "TERM"
                && let Ok(mut a) = self.alive.lock()
            {
                *a = None;
            }
        }
        fn launch(&self, _args: &[String], _log: &str, _cwd: &str) -> Option<u32> {
            if let Ok(mut a) = self.alive.lock() {
                *a = Some("Mon Oct 19 memory serve".to_owned());
            }
            if let Ok(mut h) = self.health.lock() {
                *h = Health::Answering;
            }
            if let Ok(mut l) = self.launched.lock() {
                *l += 1;
            }
            Some(4242)
        }
        fn probe(&self, _a: &str, _p: u16) -> impl Future<Output = Health> + Send {
            let h = self.health.lock().map(|h| *h).unwrap_or(Health::Silent);
            async move { h }
        }
        async fn free(&self, _a: &str, _p: u16) -> bool {
            true
        }
        fn log_tail(&self, _l: &str) -> Vec<String> {
            Vec::new()
        }
        fn now(&self) -> f64 {
            self.clock.lock().map_or(0.0, |mut c| {
                *c += 50.0;
                *c
            })
        }
        async fn wait(&self, _ms: u64) {}
    }

    fn cfg(dir: &Path) -> Config {
        let raw = Value::Object(
            vec![
                (
                    "data_dir".to_owned(),
                    Value::String(dir.to_string_lossy().into_owned()),
                ),
                (
                    "embedding_api_key".to_owned(),
                    Value::String("sk".to_owned()),
                ),
            ]
            .into_iter()
            .collect(),
        );
        match bfm_service::config::parse_config(&raw, &bfm_core::compat::Env::new(), "/h") {
            Ok(c) => c,
            Err(e) => panic!("{}", e.text()),
        }
    }

    fn tmp() -> PathBuf {
        let p = std::env::temp_dir().join(format!("nm-daemon-{}", uuid::Uuid::new_v4()));
        let _ = std::fs::create_dir_all(&p);
        p
    }

    #[tokio::test]
    async fn start_records_the_process_and_stop_clears_it() {
        let d = tmp();
        let c = cfg(&d);
        let ops = Fake::new();
        let started = run_daemon_with(&c, "start", "/tmp/bfm.toml", &ops).await;
        assert_eq!(started.exit_code, 0, "{:?}", started.err);
        assert!(started.out[0].contains("(pid 4242)"));
        assert_eq!(read_server_record(&c.data_dir).map(|r| r.pid), Some(4242));
        let again = run_daemon_with(&c, "start", "/tmp/bfm.toml", &ops).await;
        assert_eq!(again.exit_code, 1);
        assert!(again.err[0].contains("already running (pid 4242)"));
        let status = run_daemon_with(&c, "status", "/tmp/bfm.toml", &ops).await;
        assert_eq!(status.exit_code, 0);
        assert!(status.out[0].contains("running and answering"));
        let stopped = run_daemon_with(&c, "stop", "/tmp/bfm.toml", &ops).await;
        assert_eq!(stopped.out, vec!["stopped BFM (pid 4242)".to_owned()]);
        assert!(read_server_record(&c.data_dir).is_none());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test]
    async fn a_stale_record_is_reported_and_replaced_on_start() {
        let d = tmp();
        let c = cfg(&d);
        let ops = Fake::new();
        let stale = ServerRecord {
            pid: 99,
            identity: "old".to_owned(),
            address: "127.0.0.1".to_owned(),
            port: 8787,
            log_path: "/tmp/x.log".to_owned(),
            config_path: "/tmp/c.json".to_owned(),
            started_at: "2026-01-01T00:00:00.000Z".to_owned(),
        };
        assert!(write_server_record(&c.data_dir, &stale).is_ok());
        let status = run_daemon_with(&c, "status", "/tmp/c.json", &ops).await;
        assert_eq!(status.exit_code, 1);
        assert!(status.out[0].contains("no such process exists"));
        let started = run_daemon_with(&c, "start", "/tmp/c.json", &ops).await;
        assert_eq!(started.exit_code, 0);
        assert!(started.out[0].contains("no such process exists"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn uptime_shows_the_two_largest_units() {
        let at = "2026-01-01T00:00:00.000Z";
        let t0 = parse_instant(at).unwrap_or(0.0);
        assert_eq!(uptime_of(at, t0 + 93_784_000.0), "1d 2h");
        assert_eq!(uptime_of(at, t0 + 400.0), "0s");
        assert_eq!(uptime_of(at, t0 - 1.0), "unknown");
        assert_eq!(uptime_of("junk", t0), "unknown");
    }
}
