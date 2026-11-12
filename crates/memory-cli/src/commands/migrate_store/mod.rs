use std::path::Path;

use memory_service::config::{Config, StorageDriver, expand_tilde};
use memory_store::sqlite::sqlite_file;

use crate::args::{last_of, parse_long};
use crate::commands::service::{old_plist_path, plist_path};
use crate::daemon::RealOps;
use crate::pg_embedded::{Layout, Running, ensure_running};
use crate::result::CommandResult;
use crate::server_guard::{Guard, busy, real_launchd, serve_lock_path};
use crate::sys::Sys;

pub mod manifest;
pub mod side;
pub mod units;
pub mod verify;

use manifest::{Manifest, Switch, open_run, runs_dir, save, switch_config};
use side::Side;
use units::{Opts, copy, preflight};
use verify::{compare, digest};

pub const USAGE: &str = "usage: bfm migrate-store (--to <sqlite|postgres|postgres-embedded> | --from-tree <dir> [--to <driver>]) [--database-url <url>] [--data-dir <dir>] [--resume] [--verify-only] [--dry-run] [--no-switch]";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub driver: StorageDriver,
    pub url: Option<String>,
    pub data_dir: String,
}

#[must_use]
pub fn redact(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(mut u) if u.password().is_some() => {
            let _ = u.set_password(Some("***"));
            u.to_string()
        }
        _ => url.to_owned(),
    }
}

pub fn target_of(cfg: &Config, parsed: &[(String, String)]) -> Result<Target, String> {
    let from_tree = last_of(parsed, "--from-tree").is_some();
    let to = match last_of(parsed, "--to") {
        Some(to) => to,
        None if from_tree => cfg.storage_driver.as_str(),
        None => return Err("--to is required".to_owned()),
    };
    let driver = StorageDriver::parse(to).ok_or_else(|| format!("unknown driver: {to}"))?;
    if driver == cfg.storage_driver && !from_tree {
        return Err(format!(
            "this install already stores in {to}; nothing to migrate"
        ));
    }
    let url = last_of(parsed, "--database-url").map(str::to_owned);
    match (driver, url.as_deref()) {
        (StorageDriver::Postgres, None) => {
            return Err("--to postgres needs --database-url postgres://...".to_owned());
        }
        (StorageDriver::Postgres, Some(u))
            if !u.starts_with("postgres://") && !u.starts_with("postgresql://") =>
        {
            return Err("--database-url must be a postgres:// URL for postgres".to_owned());
        }
        (StorageDriver::Sqlite, Some(u)) if !u.starts_with("sqlite:") => {
            return Err("--database-url must be a sqlite: URL for sqlite".to_owned());
        }
        (StorageDriver::PostgresEmbedded, Some(_)) => {
            return Err(format!("--database-url does not apply to {to}"));
        }
        _ => {}
    }
    Ok(Target {
        driver,
        url,
        data_dir: last_of(parsed, "--data-dir").map_or_else(|| cfg.data_dir.clone(), expand_tilde),
    })
}

pub async fn open_side(t: &Target, home: &str) -> Result<(Side, Option<Running>), String> {
    match t.driver {
        StorageDriver::Sqlite => {
            let file =
                sqlite_file(t.url.as_deref(), Path::new(&t.data_dir)).map_err(|e| e.to_string())?;
            Ok((Side::sqlite(&file)?, None))
        }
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

#[must_use]
pub fn source_of(cfg: &Config) -> Target {
    Target {
        driver: cfg.storage_driver,
        url: cfg.database_url.clone(),
        data_dir: cfg.data_dir.clone(),
    }
}

pub fn refuse_if_serving(cfg: &Config, home: &str, what: &str) -> Result<(), String> {
    let agent = Path::new(&plist_path(home)).exists() || Path::new(&old_plist_path(home)).exists();
    let none = || None;
    let g = Guard {
        locks: vec![serve_lock_path(home)],
        data_dirs: vec![cfg.data_dir.clone()],
        endpoints: vec![(
            cfg.listen_address.clone(),
            u16::try_from(cfg.listen_port).unwrap_or(0),
        )],
        launchd: if agent { &real_launchd } else { &none },
    };
    match busy(&g, &RealOps) {
        Some(b) => Err(format!(
            "{what} refused: a BFM server is running. {}",
            b.message()
        )),
        None => Ok(()),
    }
}

fn summary(what: &str, d: &verify::Digest) -> String {
    let (m, k, v) = d.totals();
    format!(
        "{what}: {m} memories in {} namespace(s), {k} state keys, {v} vectors in {} space(s)",
        d.memories.len(),
        d.vectors.len()
    )
}

struct Flags {
    resume: bool,
    verify_only: bool,
    dry_run: bool,
    no_switch: bool,
}

pub async fn run_migrate_store(
    cfg: &Config,
    argv: &[String],
    config_path: &str,
    sys: &Sys,
) -> CommandResult {
    let parsed = match parse_long(
        argv,
        &[
            "--to",
            "--from-tree",
            "--database-url",
            "--data-dir",
            "--config",
        ],
        &["--resume", "--verify-only", "--dry-run", "--no-switch"],
    ) {
        Ok(p) => p,
        Err(e) => return CommandResult::fail(vec![e, USAGE.to_owned()]),
    };
    let on = |f: &str| parsed.iter().any(|(k, _)| k == f);
    let from_tree = last_of(&parsed, "--from-tree").map(expand_tilde);
    let flags = Flags {
        resume: on("--resume"),
        verify_only: on("--verify-only"),
        dry_run: on("--dry-run"),
        no_switch: on("--no-switch") || from_tree.is_some(),
    };
    let dst = match target_of(cfg, &parsed) {
        Ok(t) => t,
        Err(e) => return CommandResult::fail(vec![e, USAGE.to_owned()]),
    };
    if let Err(e) = refuse_if_serving(cfg, &sys.home, "migrate-store") {
        return CommandResult::fail(vec![e]);
    }
    let (src, src_pg) = match &from_tree {
        Some(dir) => (Side::legacy_tree(Path::new(dir)), None),
        None => match open_side(&source_of(cfg), &sys.home).await {
            Ok(s) => s,
            Err(e) => return CommandResult::fail(vec![format!("source: {e}")]),
        },
    };
    let res = if flags.dry_run {
        dry_run(&src, &dst).await
    } else {
        match open_side(&dst, &sys.home).await {
            Ok((d, dst_pg)) => {
                let r = run_with(cfg, config_path, sys, &src, &d, &dst, &flags).await;
                d.close().await;
                stop(dst_pg).await;
                r
            }
            Err(e) => Err(vec![format!("destination: {e}")]),
        }
    };
    src.close().await;
    stop(src_pg).await;
    match res {
        Ok(out) => CommandResult::ok(out),
        Err(e) => CommandResult::fail(e),
    }
}

async fn stop(r: Option<Running>) {
    if let Some(r) = r
        && let Err(e) = r.stop_if_started().await
    {
        eprintln!("bfm: could not stop the embedded PostgreSQL: {e}");
    }
}

async fn dry_run(src: &Side, dst: &Target) -> Result<Vec<String>, Vec<String>> {
    let d = digest(src).await.map_err(|e| vec![e])?;
    Ok(vec![
        summary(&format!("would copy from {}", src.label), &d),
        format!(
            "to {}{}; nothing was written",
            dst.driver.as_str(),
            dst.url
                .as_deref()
                .map(|u| format!(" {}", redact(u)))
                .unwrap_or_default()
        ),
    ])
}

async fn run_with(
    cfg: &Config,
    config_path: &str,
    sys: &Sys,
    src: &Side,
    dst: &Side,
    t: &Target,
    flags: &Flags,
) -> Result<Vec<String>, Vec<String>> {
    let one = |e: String| vec![e];
    if flags.verify_only {
        let (a, b) = (
            digest(src).await.map_err(one)?,
            digest(dst).await.map_err(one)?,
        );
        return match compare(&a, &b) {
            None => Ok(vec![summary("verified", &a)]),
            Some(d) => Err(vec![format!("verify failed: {d}")]),
        };
    }
    let from = if matches!(src.kind, side::Kind::Tree { .. }) {
        "files"
    } else {
        cfg.storage_driver.as_str()
    };
    let open = open_run(&sys.home, from, t.driver.as_str(), &dst.label);
    if flags.resume && open.is_none() {
        return Err(vec![format!(
            "--resume found no unfinished run from {from} to {}",
            dst.label
        )]);
    }
    let mut m = open.filter(|_| flags.resume).unwrap_or_else(|| Manifest {
        run: chrono::Utc::now().format("%Y%m%dT%H%M%SZ").to_string(),
        from: from.to_owned(),
        to: t.driver.as_str().to_owned(),
        dst: dst.label.clone(),
        copied: false,
        verified: false,
        switched: false,
    });
    preflight(src, dst, flags.resume).await.map_err(one)?;
    let path = save(&sys.home, &m).map_err(one)?;
    let mut out = vec![format!(
        "migrating {} -> {} (run {}, manifest {})",
        src.label,
        dst.label,
        m.run,
        path.display()
    )];
    let started = std::time::Instant::now();
    let c = copy(src, dst, Opts { fail_after: None })
        .await
        .map_err(|e| {
            vec![
                format!("migrate-store stopped: {e}"),
                "nothing was switched; rerun with --resume to continue".to_owned(),
            ]
        })?;
    m.copied = true;
    save(&sys.home, &m).map_err(one)?;
    let (a, b) = (
        digest(src).await.map_err(one)?,
        digest(dst).await.map_err(one)?,
    );
    if let Some(d) = compare(&a, &b) {
        return Err(vec![
            format!("verify failed: {d}"),
            "nothing was switched".to_owned(),
        ]);
    }
    m.verified = true;
    save(&sys.home, &m).map_err(one)?;
    out.push(format!(
        "copied {} memories, {} state keys and {} vectors, and verified them, in {:.1}s",
        c.memories,
        c.keys,
        c.vectors,
        started.elapsed().as_secs_f64()
    ));
    out.push(summary("verified", &a));
    if flags.no_switch {
        out.push(format!("left {config_path} unchanged (--no-switch)"));
    } else {
        let data_dir = (t.data_dir != cfg.data_dir).then_some(t.data_dir.as_str());
        let backup = switch_config(
            config_path,
            &runs_dir(&sys.home).join(&m.run),
            &Switch {
                driver: t.driver.as_str(),
                database_url: t.url.as_deref(),
                data_dir,
            },
        )
        .map_err(one)?;
        m.switched = true;
        save(&sys.home, &m).map_err(one)?;
        out.push(format!(
            "switched {config_path} to {} (the previous config is at {})",
            t.driver.as_str(),
            backup.display()
        ));
    }
    out.push(format!(
        "the source is untouched: {}. Remove it yourself once you trust the copy.",
        src.label
    ));
    Ok(out)
}
