use std::path::Path;
use std::time::{Duration, Instant};

use memory_service::config::{Config, EmbeddingDriver};
use memory_service::embeddings::create_embeddings;
use memory_service::embeddings_rebuild::{Outcome, RebuildDeps, RebuildOpts, rebuild};
use memory_store::filesystem::FsStorage;
use memory_store::port::StorageLike;

use super::doctor::embedding_config;
use crate::args::parse_long;
use crate::backend::{Backend, Storage};
use crate::result::CommandResult;
use crate::server_guard::{locked, serve_lock_path};

const USAGE: &str = "usage: memory embeddings rebuild [--namespace <ns>]... [--batch <n>] [--dry-run] [--prune-old]";
const FLAGS: [&str; 3] = ["--namespace", "--batch", "--config"];
const BARE: [&str; 2] = ["--dry-run", "--prune-old"];
const DEFAULT_BATCH: usize = 64;
const PRINT_EVERY: Duration = Duration::from_secs(2);

fn namespaces(cfg: &Config, given: Vec<String>) -> Vec<String> {
    if !given.is_empty() {
        return given;
    }
    let mut all: Vec<String> = cfg.namespaces.iter().map(|n| n.name.clone()).collect();
    if !all.contains(&cfg.default_namespace) {
        all.push(cfg.default_namespace.clone());
    }
    all
}

fn lines(out: &Outcome, dry_run: bool) -> Vec<String> {
    let mut v = Vec::new();
    if let Some(space) = &out.space {
        v.push(format!("target space: {space}"));
    }
    for r in &out.reports {
        let mut line = format!(
            "{}: {} eligible, {} already embedded, {} embedded now, {} without a vector",
            r.namespace, r.eligible, r.present, r.embedded, r.remaining
        );
        if r.turns > 0 {
            line.push_str(&format!(", {} source turns", r.turns));
        }
        if r.pruned > 0 {
            let verb = if dry_run { "would remove" } else { "removed" };
            line.push_str(&format!(", {verb} {} vectors of other spaces", r.pruned));
        }
        v.push(line);
    }
    v
}

async fn run_with<S: StorageLike>(
    cfg: &Config,
    argv: &[String],
    storage: &S,
    home: &str,
) -> CommandResult {
    let parsed = match parse_long(&argv[1..], &FLAGS, &BARE) {
        Ok(p) => p,
        Err(e) => return CommandResult::fail(vec![e, USAGE.to_owned()]),
    };
    let flag = |name: &str| parsed.iter().any(|(k, _)| k == name);
    let given: Vec<String> = parsed
        .iter()
        .filter(|(k, _)| k == "--namespace")
        .map(|(_, v)| v.clone())
        .collect();
    let batch = match parsed.iter().rev().find(|(k, _)| k == "--batch") {
        None => DEFAULT_BATCH,
        Some((_, v)) => match v.parse::<usize>() {
            Ok(n) if n >= 1 => n,
            _ => {
                return CommandResult::fail(vec![
                    "--batch takes a whole number, at least 1".into(),
                ]);
            }
        },
    };
    let (dry_run, prune_old) = (flag("--dry-run"), flag("--prune-old"));
    if cfg.embedding_driver == EmbeddingDriver::None {
        return CommandResult::fail(vec![
            "embeddingDriver is none, so there are no vectors to rebuild".to_owned(),
        ]);
    }
    let emb = match create_embeddings(embedding_config(cfg)) {
        Ok(Some(e)) => e,
        Ok(None) => return CommandResult::fail(vec!["no embedding provider is configured".into()]),
        Err(e) => return CommandResult::fail(vec![e.to_string()]),
    };
    let sidecars = cfg.storage_driver == memory_service::config::StorageDriver::Filesystem;
    if (prune_old || sidecars) && !dry_run && locked(&serve_lock_path(home)) {
        let why = if prune_old {
            "--prune-old removes the vectors a running server searches"
        } else {
            "a filesystem store keeps one vector space per namespace, and rebuilding replaces the one a running server uses"
        };
        return CommandResult::fail(vec![format!(
            "a memory server is running on this install, and {why}. Stop it first (`memory stop`)."
        )]);
    }
    let opts = RebuildOpts {
        namespaces: namespaces(cfg, given),
        batch,
        dry_run,
        prune_old,
        backoff_base_ms: 500,
    };
    let deps = RebuildDeps {
        storage,
        data_dir: Path::new(&cfg.data_dir),
        embeddings: emb.as_ref(),
    };
    let mut last = Instant::now();
    let mut progress = |p: &memory_service::embeddings_rebuild::Progress<'_>| {
        if last.elapsed() >= PRINT_EVERY || p.done == p.total {
            last = Instant::now();
            eprintln!(
                "  {}: {}/{}  {:.0} per second  about {} s left",
                p.namespace, p.done, p.total, p.per_sec, p.eta_secs
            );
        }
    };
    let out = rebuild(&deps, &opts, &mut progress).await;
    let mut text = lines(&out, dry_run);
    if dry_run {
        text.push("dry run: nothing was written".to_owned());
    }
    match out.error {
        None => CommandResult::ok(text),
        Some(e) => {
            let left: usize = out.reports.iter().map(|r| r.remaining).sum();
            CommandResult {
                exit_code: 1,
                out: text,
                err: vec![
                    format!("stopped: {e}"),
                    format!(
                        "{left} memories in the namespaces reached still have no vector. Run the command again to continue."
                    ),
                ],
                linger: false,
            }
        }
    }
}

pub async fn run(
    cfg: &Config,
    argv: &[String],
    backend: Option<&Backend>,
    home: &str,
) -> CommandResult {
    if argv.first().map(String::as_str) != Some("rebuild") {
        return CommandResult::fail(vec![USAGE.to_owned()]);
    }
    match backend.map(|b| &b.storage) {
        Some(Storage::Pg(s)) => run_with(cfg, argv, s, home).await,
        Some(Storage::Sqlite(s)) => run_with(cfg, argv, s, home).await,
        Some(Storage::Fs(s)) => run_with(cfg, argv, s, home).await,
        None => run_with(cfg, argv, &FsStorage::new(Path::new(&cfg.data_dir)), home).await,
    }
}
