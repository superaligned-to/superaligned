use std::path::Path;

pub use bfm_service::backup::bundle::{
    FORMAT, MANIFEST_MAX, Manifest, PG_DUMP, Part, Sums, TmpDir, create_bundle, delete, fetch,
    fetch_dump, manifest, restore_into,
};
use bfm_service::config::{Config, StorageDriver};
use bfm_store::backup::SharedSink;

use super::side::{Side, open_side, source_of};
use crate::pg_embedded::{Running, dump_into};

/// Opt-in: a database dump cannot be scrubbed, so it carries the install's
/// secrets in plain text.
async fn pg_dump(cfg: &Config, run: Option<&Running>, out: &Path) -> Result<bool, String> {
    if !cfg.backup_pg_dump {
        return Ok(false);
    }
    if let Some(r) = run {
        r.dump(out).await?;
        return Ok(true);
    }
    if cfg.storage_driver != StorageDriver::Postgres {
        return Ok(false);
    }
    let raw = cfg.database_url.as_deref().unwrap_or_default();
    dump_url(raw, out).await.map(|()| true)
}

pub async fn dump_url(raw: &str, out: &Path) -> Result<(), String> {
    let mut url = url::Url::parse(raw).map_err(|e| format!("database_url: {e}"))?;
    let pass = url.password().map(str::to_owned);
    let _ = url.set_password(None);
    let mut cmd = tokio::process::Command::new("pg_dump");
    cmd.args(["-Fc", "-Z", "6", "-n", bfm_store::schema::DEFAULT_SCHEMA])
        .arg(format!("--dbname={url}"));
    if let Some(p) = pass {
        cmd.env("PGPASSWORD", p);
    }
    dump_into(&mut cmd, out).await
}

/// One snapshot of the live store: a portable tree of plain files any driver
/// restores from, an opt-in `pg_dump` beside it, and the manifest last, so a
/// snapshot without one never counts.
pub async fn create(
    cfg: &Config,
    home: &str,
    sink: &SharedSink,
    now: f64,
) -> Result<Manifest, String> {
    let (src, run) = open_side(&source_of(cfg), home).await?;
    let res = create_from(cfg, &src, run.as_ref(), sink, now).await;
    src.close().await;
    if let Some(r) = run
        && let Err(e) = r.stop_if_started().await
    {
        eprintln!("bfm: could not stop the embedded PostgreSQL: {e}");
    }
    res
}

pub async fn create_from(
    cfg: &Config,
    src: &Side,
    run: Option<&Running>,
    sink: &SharedSink,
    now: f64,
) -> Result<Manifest, String> {
    let tmp = TmpDir::new("backup-dump")?;
    let dump_path = tmp.0.join(PG_DUMP);
    let dumped = pg_dump(cfg, run, &dump_path).await?;
    create_bundle(
        cfg.storage_driver.as_str(),
        src,
        dumped.then_some(dump_path.as_path()),
        sink,
        now,
    )
    .await
}
