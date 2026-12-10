use bfm_engine::core::compat::state_dir;
use std::future::Future;
use std::time::Duration;

use bfm_engine::service::config::Config;
use serde_json::Value;

use crate::sys::now_ms;

const POLL_MS: u64 = 100;
const PROBE_TIMEOUT_MS: u64 = 2_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Health {
    Answering,
    Silent,
    Foreign,
}

pub trait Ops: Sync {
    fn probe(&self, address: &str, port: u16) -> impl Future<Output = Health> + Send;
    fn free(&self, address: &str, port: u16) -> impl Future<Output = bool> + Send;
    fn now(&self) -> f64;
    fn wait(&self, ms: u64) -> impl Future<Output = ()> + Send;
}

pub struct RealOps;

pub fn server_log_path(home: &str) -> String {
    format!("{}/logs/server.log", state_dir(home))
}

pub fn worker_log_path(home: &str) -> String {
    format!("{}/logs/worker.log", state_dir(home))
}

fn host_for(address: &str) -> &str {
    match address {
        "0.0.0.0" => "127.0.0.1",
        "::" | "::0" => "::1",
        a => a,
    }
}

impl Ops for RealOps {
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
            let ours = matches!(
                product.as_deref(),
                Some(
                    bfm_engine::server::routes::HEALTHZ_PRODUCT
                        | bfm_engine::server::routes::LEGACY_HEALTHZ_PRODUCT
                )
            );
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

    fn now(&self) -> f64 {
        now_ms()
    }

    fn wait(&self, ms: u64) -> impl Future<Output = ()> + Send {
        tokio::time::sleep(Duration::from_millis(ms))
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
