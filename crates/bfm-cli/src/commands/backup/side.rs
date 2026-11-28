pub use bfm_engine::service::backup::side::{Kind, Side, keep, redact, render_sidecar};
use bfm_engine::service::config::{Config, StorageDriver};

use crate::pg_embedded::{Layout, Running, ensure_running};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub driver: StorageDriver,
    pub url: Option<String>,
    pub data_dir: String,
}

#[must_use]
pub fn source_of(cfg: &Config) -> Target {
    Target {
        driver: cfg.storage_driver,
        url: cfg.database_url.clone(),
        data_dir: cfg.data_dir.clone(),
    }
}

pub async fn open_side(t: &Target, home: &str) -> Result<(Side, Option<Running>), String> {
    match t.driver {
        StorageDriver::Postgres => {
            let url = t
                .url
                .as_deref()
                .ok_or_else(|| "database_url is required for postgres storage".to_owned())?;
            let label = format!("postgres {}", redact(url));
            Ok((Side::postgres(&label, url, None).await?, None))
        }
        StorageDriver::PostgresEmbedded => {
            let run = ensure_running(&Layout::at(home, &t.data_dir)).await?;
            match Side::postgres("embedded PostgreSQL", &run.dsn, None).await {
                Ok(s) => Ok((s, Some(run))),
                Err(e) => {
                    let _ = run.stop_if_started().await;
                    Err(e)
                }
            }
        }
    }
}
