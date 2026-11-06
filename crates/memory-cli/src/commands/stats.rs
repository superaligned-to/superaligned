use crate::backend::{Backend, Storage};
use crate::result::CommandResult;
use memory_service::config::Config;
use memory_store::filesystem::FsStorage;
use memory_store::port::StorageLike;
use std::path::Path;

async fn rebuild<S: StorageLike>(cfg: &Config, args: &[String], storage: &S) -> CommandResult {
    if args.first().map(String::as_str) != Some("rebuild") {
        return CommandResult::fail(vec![
            "usage: memory stats rebuild [--namespace <name>]".to_owned(),
        ]);
    }
    let ns = args
        .iter()
        .position(|a| a == "--namespace")
        .and_then(|i| args.get(i + 1))
        .map(String::as_str)
        .unwrap_or(&cfg.default_namespace);
    let now = memory_service::settings::now_epoch_ms();
    match memory_service::overview_stats::rebuild(storage, Path::new(&cfg.data_dir), ns, now).await
    {
        Ok(stats) => match serde_json::to_string_pretty(&stats) {
            Ok(json) => CommandResult::ok(vec![json]),
            Err(err) => CommandResult::fail(vec![err.to_string()]),
        },
        Err(err) => CommandResult::fail(vec![err.to_string()]),
    }
}

pub async fn run(cfg: &Config, args: &[String], backend: Option<&Backend>) -> CommandResult {
    match backend.map(|b| &b.storage) {
        Some(Storage::Pg(s)) => rebuild(cfg, args, s).await,
        Some(Storage::Sqlite(s)) => rebuild(cfg, args, s).await,
        Some(Storage::Fs(s)) => rebuild(cfg, args, s).await,
        None => rebuild(cfg, args, &FsStorage::new(Path::new(&cfg.data_dir))).await,
    }
}
