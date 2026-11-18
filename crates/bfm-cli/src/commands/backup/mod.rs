use bfm_service::backup::{
    default_zone, expired, expired_archive, list_snapshots, open_sink, orphans,
};
use bfm_service::config::{Config, load_config_file};
use bfm_store::backup::SharedSink;

use crate::args::{last_of, parse_long};
use crate::commands::service::{old_plist_path, plist_path};
use crate::daemon::RealOps;
use crate::result::CommandResult;
use crate::server_guard::{Guard, busy, real_launchd, serve_lock_path};
use crate::sys::{Sys, now_ms};

pub mod allow;
pub mod bundle;
pub mod schedule;
pub mod side;
pub mod units;
pub mod verify;

use bundle::{Manifest, TmpDir, fetch, fetch_dump, manifest};
use side::{Side, open_side, source_of};
use verify::{compare, digest};

pub const USAGE: &str =
    "usage: bfm backup now | list | verify <id> | restore <id> [--into <config>] [--dry-run]";

const VALUED: [&str; 2] = ["--into", "--config"];
const BARE: [&str; 1] = ["--dry-run"];

fn refuse_if_serving(cfg: &Config, home: &str, what: &str) -> Result<(), String> {
    let agent = std::path::Path::new(&plist_path(home)).exists()
        || std::path::Path::new(&old_plist_path(home)).exists();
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

fn sink_of(cfg: &Config) -> Result<SharedSink, String> {
    open_sink(cfg)?.ok_or_else(|| {
        "backups are off: set backup_driver (and backup_dir) in the config".to_owned()
    })
}

fn mb(n: u64) -> String {
    format!("{:.1} MB", n as f64 / 1_048_576.0)
}

fn line(m: &Manifest) -> String {
    format!(
        "{}  {}  {}  {} memories, {} state keys, {} vectors  {}",
        m.id,
        m.created,
        m.driver,
        m.memories,
        m.keys,
        m.vectors,
        mb(m.size())
    )
}

/// Positional words, with every flag and its value taken out wherever it
/// sits.
fn split_args(argv: &[String]) -> (Vec<&str>, Vec<String>) {
    let mut words = Vec::new();
    let mut flags = Vec::new();
    let mut i = 0;
    while i < argv.len() {
        let a = &argv[i];
        i += 1;
        if !a.starts_with("--") {
            words.push(a.as_str());
            continue;
        }
        flags.push(a.clone());
        if VALUED.contains(&a.as_str())
            && let Some(v) = argv.get(i)
        {
            flags.push(v.clone());
            i += 1;
        }
    }
    (words, flags)
}

pub async fn run_backup(cfg: &Config, argv: &[String], sys: &Sys) -> CommandResult {
    let (words, flags) = split_args(argv);
    let parsed = match parse_long(&flags, &VALUED, &BARE) {
        Ok(p) => p,
        Err(e) => return CommandResult::fail(vec![e, USAGE.to_owned()]),
    };
    let on = |f: &str| parsed.iter().any(|(k, _)| k == f);
    let sink = match sink_of(cfg) {
        Ok(s) => s,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let res = match words.as_slice() {
        ["now"] => now(cfg, &sys.home, &sink).await,
        ["list"] => list(&sink).await,
        ["verify", id] => verify(&sink, id).await,
        ["restore", id] => {
            let into = last_of(&parsed, "--into");
            restore(cfg, sys, &sink, id, into, on("--dry-run")).await
        }
        _ => Err(vec![USAGE.to_owned()]),
    };
    match res {
        Ok(out) => CommandResult::ok(out),
        Err(e) => CommandResult::fail(e),
    }
}

pub async fn now(cfg: &Config, home: &str, sink: &SharedSink) -> Result<Vec<String>, Vec<String>> {
    let at = now_ms();
    let m = bundle::create(cfg, home, sink, at)
        .await
        .map_err(|e| vec![format!("backup failed: {e}")])?;
    let mut out = vec![format!("backed up to {}", sink.describe()), line(&m)];
    if m.dump_part().is_some() {
        out.push(format!(
            "warning: {}/{} holds the database as is, secrets included; keep {} private",
            m.id,
            bundle::PG_DUMP,
            sink.describe()
        ));
    }
    if !m.excluded.is_empty() {
        out.push(format!("left out: {}", m.excluded.join(", ")));
    }
    match prune(cfg, sink, at, Some(&m.id)).await {
        Ok(lines) => out.extend(lines),
        Err(e) => out.push(format!(
            "warning: the backup landed but retention failed: {e}"
        )),
    }
    Ok(out)
}

/// Expired snapshots, snapshots that never got a manifest, and ingest log
/// archive older than `backup_ingest_log_archive_days`.
pub async fn prune(
    cfg: &Config,
    sink: &SharedSink,
    now: f64,
    keep: Option<&str>,
) -> Result<Vec<String>, String> {
    let ids = list_snapshots(sink).await?;
    let mut gone = expired(
        &ids,
        cfg.backup_keep_daily as usize,
        cfg.backup_keep_weekly as usize,
        &default_zone(),
        now,
        keep,
    );
    gone.extend(orphans(sink, now).await?);
    for id in &gone {
        bundle::delete(sink, id).await?;
    }
    let mut archive = Vec::new();
    for prefix in [
        bfm_service::backup::INGEST_LOG,
        bfm_service::backup::EARLIER_ARCHIVE[0],
        bfm_service::backup::EARLIER_ARCHIVE[1],
    ] {
        archive.extend(
            sink.list(&format!("{prefix}/"))
                .await
                .map_err(|e| e.to_string())?,
        );
    }
    let old = expired_archive(&archive, cfg.backup_ingest_log_archive_days, now);
    for k in &old {
        sink.delete(k).await.map_err(|e| format!("{k}: {e}"))?;
    }
    let mut out = Vec::new();
    if !gone.is_empty() {
        out.push(format!("retention removed {}", gone.join(", ")));
    }
    if !old.is_empty() {
        out.push(format!(
            "retention removed {} queue archive object(s)",
            old.len()
        ));
    }
    Ok(out)
}

async fn list(sink: &SharedSink) -> Result<Vec<String>, Vec<String>> {
    let ids = list_snapshots(sink).await.map_err(|e| vec![e])?;
    if ids.is_empty() {
        return Ok(vec![format!("no backups in {}", sink.describe())]);
    }
    let mut out = Vec::new();
    for id in ids {
        match manifest(sink, &id).await {
            Ok(m) => out.push(line(&m)),
            Err(e) => out.push(format!("{id}  unreadable: {e}")),
        }
    }
    Ok(out)
}

async fn verify(sink: &SharedSink, id: &str) -> Result<Vec<String>, Vec<String>> {
    let one = |e: String| vec![e];
    let m = manifest(sink, id).await.map_err(one)?;
    let tmp = TmpDir::new("verify").map_err(one)?;
    let tree = tmp.0.join("store");
    fetch(sink, &m, &tree).await.map_err(one)?;
    let dumped = fetch_dump(sink, &m, &tmp.0.join(bundle::PG_DUMP))
        .await
        .map_err(one)?;
    let d = digest(&Side::tree(&tree)).await.map_err(one)?;
    match compare(&m.sums.digest(), &d) {
        None => Ok(vec![format!(
            "verified {}{}",
            line(&m),
            if dumped { ", pg.dump included" } else { "" }
        )]),
        Some(why) => Err(vec![format!("verify failed: {why}")]),
    }
}

async fn restore(
    cfg: &Config,
    sys: &Sys,
    sink: &SharedSink,
    id: &str,
    into: Option<&str>,
    dry: bool,
) -> Result<Vec<String>, Vec<String>> {
    let one = |e: String| vec![e];
    let target = match into {
        Some(p) => {
            load_config_file(p, &sys.env, &sys.home, true).map_err(|e| vec![e.text().to_owned()])?
        }
        None => cfg.clone(),
    };
    let m = manifest(sink, id).await.map_err(one)?;
    if dry {
        return Ok(vec![
            format!("would restore {}", line(&m)),
            format!(
                "into {} at {}; nothing was written",
                target.storage_driver.as_str(),
                target.data_dir
            ),
        ]);
    }
    refuse_if_serving(&target, &sys.home, "backup restore").map_err(one)?;
    let (dst, run) = open_side(&source_of(&target), &sys.home)
        .await
        .map_err(|e| vec![format!("destination: {e}")])?;
    let res = bundle::restore_into(sink, &m, &dst).await;
    let label = dst.label.clone();
    dst.close().await;
    if let Some(r) = run
        && let Err(e) = r.stop_if_started().await
    {
        eprintln!("bfm: could not stop the embedded PostgreSQL: {e}");
    }
    let (c, skipped) = res.map_err(one)?;
    let mut out = vec![
        format!("restored {} into {label}", m.id),
        format!(
            "copied {} memories, {} state keys and {} vectors, and verified them",
            c.memories, c.keys, c.vectors
        ),
    ];
    if !skipped.is_empty() {
        out.push(format!(
            "skipped {} the store no longer keeps: {}",
            skipped.len(),
            skipped.join(", ")
        ));
    }
    if skipped.iter().any(|k| k.starts_with("state/settings.")) {
        out.push(
            "settings now live in the config file; copy any you need from the backup's state/settings.toml"
                .to_owned(),
        );
    }
    Ok(out)
}
