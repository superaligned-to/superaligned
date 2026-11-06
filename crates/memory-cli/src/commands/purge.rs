use std::path::Path;

use memory_core::js_json::JsonValue;
use memory_service::config::Config;
use memory_service::embeddings::create_embeddings;
use memory_service::purge::{PurgeDeps, PurgeOptions, run_purge as purge_run};
use memory_store::filesystem::FsStorage;
use memory_store::port::StorageLike;

use super::doctor::embedding_config;
use super::store_write::now_iso;
use crate::args::{last_of, parse_long};
use crate::backend::{Backend, Storage};
use crate::result::CommandResult;

const FLAGS: [&str; 3] = ["--namespace", "--older-than", "--config"];
const MIN_WINDOW_DAYS: f64 = 30.0;
const USAGE: &str = "usage: memory purge [--namespace <ns>] [--older-than <days>] [--apply]";

async fn run_with<S: StorageLike>(cfg: &Config, argv: &[String], storage: &S) -> CommandResult {
    let parsed = match parse_long(argv, &FLAGS, &["--apply"]) {
        Ok(p) => p,
        Err(e) => return CommandResult::fail(vec![e, USAGE.to_owned()]),
    };
    let ns = last_of(&parsed, "--namespace").unwrap_or(&cfg.default_namespace);
    let days = last_of(&parsed, "--older-than")
        .map_or(365.0, |s| JsonValue::String(s.to_owned()).to_number());
    if !days.is_finite() || days < MIN_WINDOW_DAYS {
        return CommandResult::fail(vec![format!(
            "--older-than takes a number of days, at least {MIN_WINDOW_DAYS}"
        )]);
    }
    let apply = parsed.iter().any(|(k, _)| k == "--apply");
    let emb = create_embeddings(embedding_config(cfg)).ok().flatten();
    let now = now_iso;
    let deps = PurgeDeps {
        storage,
        data_dir: Path::new(&cfg.data_dir),
        now: &now,
        embeddings: emb.as_deref(),
    };
    let report = match purge_run(
        &deps,
        ns,
        &PurgeOptions {
            window_days: days,
            apply,
        },
    )
    .await
    {
        Ok(r) => r,
        Err(e) => return CommandResult::fail(vec![e.to_string()]),
    };
    let lines: Vec<String> = report
        .purged
        .iter()
        .map(|c| format!("  {}  {}  {}d", c.id, c.status, c.age_days))
        .collect();
    let count = report.purged.len();
    if !report.failed.is_empty() {
        let out = if count == 0 {
            Vec::new()
        } else {
            let mut o = vec![format!("removed {} record(s):", count)];
            o.extend(lines);
            o
        };
        let mut err = vec![format!(
            "{} record(s) could not be removed:",
            report.failed.len()
        )];
        err.extend(
            report
                .failed
                .iter()
                .map(|f| format!("  {}  {}", f.id, f.reason)),
        );
        return CommandResult {
            exit_code: 1,
            out,
            err,
            linger: false,
        };
    }
    if count == 0 {
        return CommandResult::ok(vec![
            format!(
                "nothing to purge in {ns}: no confirmed, invisible record is older than {} days",
                JsonValue::Number(days).to_display_string()
            ),
            format!("examined {} records", report.examined),
        ]);
    }
    if !apply {
        let mut out = vec![format!(
            "{} record(s) in {ns} would be removed from disk:",
            count
        )];
        out.extend(lines);
        out.push(String::new());
        out.push("This cannot be undone. Re-run with --apply to do it.".to_owned());
        return CommandResult::ok(out);
    }
    let mut out = vec![format!("removed {} record(s) from {ns}:", count)];
    out.extend(lines);
    CommandResult::ok(out)
}

pub async fn run_purge(cfg: &Config, argv: &[String], backend: Option<&Backend>) -> CommandResult {
    match backend.map(|b| &b.storage) {
        Some(Storage::Pg(s)) => run_with(cfg, argv, s).await,
        Some(Storage::Fs(s)) => run_with(cfg, argv, s).await,
        Some(Storage::Sqlite(s)) => run_with(cfg, argv, s).await,
        None => run_with(cfg, argv, &FsStorage::new(Path::new(&cfg.data_dir))).await,
    }
}
