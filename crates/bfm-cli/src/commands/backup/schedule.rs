use std::time::Duration;

use bfm_engine::service::backup::{default_zone, due, last_backup_ms, local_day, open_sink};
use bfm_engine::service::config::{BackupDriver, Config};

const TICK: Duration = Duration::from_secs(60);
const RETRY_MS: f64 = 3_600_000.0;

async fn seeded(cfg: &Config, zone: &chrono::Local) -> Option<String> {
    let sink = open_sink(cfg).ok().flatten()?;
    let at = last_backup_ms(&sink, crate::sys::now_ms()).await?;
    local_day(at, zone)
}

/// A separate `bfm backup now` process per run: a snapshot reads whole
/// queues into memory, and the server should not carry that peak.
async fn run_once(config_path: &str) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let out = tokio::process::Command::new(exe)
        .args(["backup", "now", "--config", config_path])
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        return Ok(());
    }
    Err(String::from_utf8_lossy(&out.stderr).trim().to_owned())
}

pub fn spawn(cfg: Config, config_path: String) -> Option<tokio::task::JoinHandle<()>> {
    if cfg.backup_driver == BackupDriver::None {
        return None;
    }
    Some(tokio::spawn(async move {
        let zone = default_zone();
        let mut last = seeded(&cfg, &zone).await;
        let mut retry_at = 0.0;
        loop {
            tokio::time::sleep(TICK).await;
            let now = crate::sys::now_ms();
            if now < retry_at {
                continue;
            }
            let Some(day) = due(last.as_deref(), now, &cfg.backup_time_of_day, &zone) else {
                continue;
            };
            match run_once(&config_path).await {
                Ok(()) => last = Some(day),
                Err(e) => {
                    eprintln!("bfm: scheduled backup failed, retrying in an hour: {e}");
                    retry_at = now + RETRY_MS;
                }
            }
        }
    }))
}
