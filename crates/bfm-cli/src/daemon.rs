use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::Duration;

use bfm_engine::core::json::num;
use bfm_engine::service::config::Config;
use serde_json::Value;

use crate::private_file::write_private;
use crate::result::CommandResult;
use crate::sys::now_ms;

const POLL_MS: u64 = 100;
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

    fn launch(&self, _args: &[String], _log_path: &str, _cwd: &str) -> Option<u32> {
        None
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
                p == bfm_engine::server::routes::HEALTHZ_PRODUCT
                    || p == bfm_engine::server::routes::OLD_HEALTHZ_PRODUCT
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

pub fn daemon_running(data_dir: &str, ops: &impl Ops) -> bool {
    let Some(r) = read_server_record(data_dir) else {
        return false;
    };
    ops.identify(r.pid).as_deref() == Some(r.identity.as_str())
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

pub async fn run_status(cfg: &Config) -> CommandResult {
    let port = cfg.listen_port as u16;
    match RealOps.probe(&cfg.listen_address, port).await {
        Health::Answering => CommandResult::ok(vec![
            "BFM is running and answering".to_owned(),
            format!("address: {}:{}", cfg.listen_address, port),
        ]),
        Health::Foreign => CommandResult {
            exit_code: 1,
            out: vec![
                "BFM is not running".to_owned(),
                format!("address: {}:{}", cfg.listen_address, port),
                "health: another program is answering on this port".to_owned(),
            ],
            err: Vec::new(),
            linger: false,
        },
        Health::Silent => CommandResult {
            exit_code: 1,
            out: vec![
                "BFM is not running".to_owned(),
                format!("address: {}:{}", cfg.listen_address, port),
            ],
            err: Vec::new(),
            linger: false,
        },
    }
}
