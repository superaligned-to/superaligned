use std::future::Future;
use std::time::Duration;
use superaligned_engine::core::compat::state_dir;

use serde_json::Value;
use superaligned_engine::service::config::Config;

use crate::sys::now_ms;

const POLL_MS: u64 = 100;
const PROBE_TIMEOUT_MS: u64 = 2_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Health {
    Answering,
    Silent,
    Foreign,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StartupPhase {
    pub name: String,
    pub ms: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StartupInfo {
    pub state: String,
    pub phases: Vec<StartupPhase>,
    pub warming: Vec<String>,
    pub error: Option<String>,
}

#[must_use]
pub fn parse_startup(val: &Value) -> Option<StartupInfo> {
    let obj = val.get("startup")?.as_object()?;
    let state = obj.get("state")?.as_str()?.to_owned();
    let phases = obj
        .get("phases")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let m = item.as_object()?;
                    let name = m.get("name")?.as_str()?.to_owned();
                    let ms = m.get("ms")?.as_f64()?;
                    Some(StartupPhase { name, ms })
                })
                .collect()
        })
        .unwrap_or_default();
    let warming = obj
        .get("warming")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let error = obj.get("error").and_then(Value::as_str).map(str::to_owned);
    Some(StartupInfo {
        state,
        phases,
        warming,
        error,
    })
}

#[must_use]
pub fn format_startup_lines(info: &StartupInfo) -> Vec<String> {
    let mut out = vec![format!("startup: {}", info.state)];
    if !info.warming.is_empty() {
        out.push(format!("  warming: {}", info.warming.join(", ")));
    }
    if let Some(err) = info.error.as_deref().filter(|s| !s.is_empty()) {
        out.push(format!("  error: {err}"));
    }
    for phase in &info.phases {
        let secs = if phase.ms.is_finite() && phase.ms >= 0.0 {
            phase.ms / 1000.0
        } else {
            0.0
        };
        let name = if phase.name == "ontology" {
            "schema"
        } else {
            &phase.name
        };
        out.push(format!("  {name}: {secs:.1}s"));
    }
    out
}

pub trait Ops: Sync {
    fn probe(&self, address: &str, port: u16) -> impl Future<Output = Health> + Send;
    fn free(&self, address: &str, port: u16) -> impl Future<Output = bool> + Send;
    fn now(&self) -> f64;
    fn wait(&self, ms: u64) -> impl Future<Output = ()> + Send;
    fn startup(
        &self,
        _address: &str,
        _port: u16,
    ) -> impl Future<Output = Option<StartupInfo>> + Send {
        std::future::ready(None)
    }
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

fn healthz_url(address: &str, port: u16) -> String {
    let host = host_for(address);
    let host = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.to_owned()
    };
    format!("http://{host}:{port}/healthz")
}

impl Ops for RealOps {
    fn probe(&self, address: &str, port: u16) -> impl Future<Output = Health> + Send {
        let url = healthz_url(address, port);
        async move {
            let Ok(client) = crate::http::client() else {
                return Health::Silent;
            };
            let res = client
                .get(url)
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
            let ours =
                product.as_deref() == Some(superaligned_engine::server::routes::HEALTHZ_PRODUCT);
            if status == 200 && ours {
                Health::Answering
            } else {
                Health::Foreign
            }
        }
    }

    fn startup(
        &self,
        address: &str,
        port: u16,
    ) -> impl Future<Output = Option<StartupInfo>> + Send {
        let url = healthz_url(address, port);
        async move {
            let client = crate::http::client().ok()?;
            let res = client
                .get(url)
                .timeout(Duration::from_millis(PROBE_TIMEOUT_MS))
                .send()
                .await
                .ok()?;
            if res.status().as_u16() != 200 {
                return None;
            }
            let body = res.text().await.ok()?;
            let val = serde_json::from_str::<Value>(&body).ok()?;
            let product = val.get("product").and_then(Value::as_str);
            if product != Some(superaligned_engine::server::routes::HEALTHZ_PRODUCT) {
                return None;
            }
            parse_startup(&val)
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parse_and_format_startup_lines_renders_state_warming_and_phase_seconds() {
        let val = json!({
            "ok": true,
            "product": "superaligned",
            "startup": {
                "state": "starting",
                "warming": ["default"],
                "phases": [
                    {"name": "store open", "ms": 23500.0},
                    {"name": "listen", "ms": 40.0},
                    {"name": "ontology", "ms": 120.0},
                    {"name": "derive", "ms": 12340.0}
                ]
            }
        });
        let parsed = parse_startup(&val).unwrap_or_else(|| panic!("expected startup info"));
        assert_eq!(parsed.state, "starting");
        assert_eq!(parsed.warming, vec!["default".to_owned()]);
        let lines = format_startup_lines(&parsed);
        assert_eq!(
            lines,
            vec![
                "startup: starting",
                "  warming: default",
                "  store open: 23.5s",
                "  listen: 0.0s",
                "  schema: 0.1s",
                "  derive: 12.3s",
            ]
        );
    }
}
