use std::path::Path;

use memory_service::config::{Config, EmbeddingDriver};
use memory_service::embeddings::create_embeddings;
use memory_service::sanitize::{NeverStoreRule, parse_never_store};
use memory_service::sources_backfill::backfill;
use memory_store::filesystem::FsStorage;
use memory_store::port::StorageLike;

use super::doctor::embedding_config;
use crate::args::parse_long;
use crate::backend::{Backend, Storage};
use crate::result::CommandResult;

const USAGE: &str =
    "usage: memory sources backfill [--namespace <ns>]... [--batch <n>] [--dry-run]";
const FLAGS: [&str; 3] = ["--namespace", "--batch", "--config"];
const BARE: [&str; 1] = ["--dry-run"];
const DEFAULT_BATCH: usize = 64;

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

fn rules(cfg: &Config) -> Result<Vec<NeverStoreRule>, String> {
    let Some(path) = &cfg.never_store_patterns_path else {
        return Ok(Vec::new());
    };
    let text = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    parse_never_store(&text).map_err(|e| e.to_string())
}

async fn run_with<S: StorageLike>(cfg: &Config, argv: &[String], storage: &S) -> CommandResult {
    let parsed = match parse_long(&argv[1..], &FLAGS, &BARE) {
        Ok(p) => p,
        Err(e) => return CommandResult::fail(vec![e, USAGE.to_owned()]),
    };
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
    let dry_run = parsed.iter().any(|(k, _)| k == "--dry-run");
    let emb = if cfg.embedding_driver == EmbeddingDriver::None {
        None
    } else {
        match create_embeddings(embedding_config(cfg)) {
            Ok(e) => e,
            Err(e) => return CommandResult::fail(vec![e.to_string()]),
        }
    };
    let never_store = match rules(cfg) {
        Ok(r) => r,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let mut out = Vec::new();
    for ns in namespaces(cfg, given) {
        match backfill(
            storage,
            Path::new(&cfg.data_dir),
            emb.as_deref(),
            &never_store,
            &ns,
            batch,
            dry_run,
        )
        .await
        {
            Ok(r) => out.push(format!(
                "{ns}: {} observed, {} source turns written, {} already held, {} embedded, {} memories linked, {} without a link",
                r.observed, r.written, r.existing, r.embedded, r.linked, r.unlinked
            )),
            Err(e) => {
                return CommandResult {
                    exit_code: 1,
                    out,
                    err: vec![format!("{ns}: {e}")],
                    linger: false,
                };
            }
        }
    }
    if dry_run {
        out.push("dry run: nothing was written".to_owned());
    }
    CommandResult::ok(out)
}

pub async fn run(cfg: &Config, argv: &[String], backend: Option<&Backend>) -> CommandResult {
    if argv.first().map(String::as_str) != Some("backfill") {
        return CommandResult::fail(vec![USAGE.to_owned()]);
    }
    match backend.map(|b| &b.storage) {
        Some(Storage::Pg(s)) => run_with(cfg, argv, s).await,
        Some(Storage::Sqlite(s)) => run_with(cfg, argv, s).await,
        Some(Storage::Fs(s)) => run_with(cfg, argv, s).await,
        None => run_with(cfg, argv, &FsStorage::new(Path::new(&cfg.data_dir))).await,
    }
}
