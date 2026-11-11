use memory_core::js_json::JsonValue;
use memory_core::temporal::iso_instant;
use memory_service::config::Config;
use memory_store::ingest_queue::{IngestQueueStore, Item, Stats, Status};
use memory_store::queue_any::queue_store;

use crate::args::{last_of, parse_long};
use crate::result::CommandResult;

const FLAGS: [&str; 5] = [
    "--namespace",
    "--status",
    "--limit",
    "--older-than",
    "--config",
];

const DEFAULT_LIMIT: usize = 100;
const DAY_MS: i64 = 86_400_000;

pub const INGEST_QUEUE_USAGE: &str = "usage: memory ingest-queue [list|stats|retry|purge] [--namespace <ns>] [--status queued|claimed|done|failed] [--limit <n>] [--older-than <days>]";

fn bad(msg: String) -> CommandResult {
    CommandResult::fail(vec![msg, INGEST_QUEUE_USAGE.to_owned()])
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

fn whole(raw: &str, what: &str) -> Result<usize, String> {
    let n = JsonValue::String(raw.to_owned()).to_number();
    if !n.is_finite() || n.fract() != 0.0 || n < 1.0 {
        return Err(format!("{what} takes a whole number, at least 1"));
    }
    Ok(n as usize)
}

fn item_line(item: &Item) -> String {
    let at = |ms: i64| iso_instant(ms as f64).unwrap_or_default();
    serde_json::json!({
        "id": item.id,
        "namespace": item.namespace,
        "source": item.source,
        "kind": item.kind,
        "status": item.status.as_str(),
        "attempts": item.attempts,
        "session": item.session,
        "externalId": item.external_id,
        "error": item.last_error,
        "createdAt": at(item.created_ms),
        "updatedAt": at(item.updated_ms),
    })
    .to_string()
}

fn stats_line(st: &Stats, now: i64) -> String {
    serde_json::json!({
        "queued": st.queued,
        "claimed": st.claimed,
        "failed": st.failed,
        "done": st.done,
        "oldestQueuedAgeMs": st.oldest_queued_ms.map(|ms| (now - ms).max(0)),
    })
    .to_string()
}

pub async fn run_ingest_queue(cfg: &Config, argv: &[String]) -> CommandResult {
    let (sub, rest) = match argv.first() {
        Some(first) if !first.starts_with("--") => (first.as_str(), &argv[1..]),
        _ => ("list", argv),
    };
    let parsed = match parse_long(rest, &FLAGS, &[]) {
        Ok(p) => p,
        Err(e) => return bad(e),
    };
    let store = match queue_store(std::path::Path::new(&cfg.data_dir)) {
        Ok(s) => s,
        Err(e) => return CommandResult::fail(vec![e.to_string()]),
    };
    let ns = last_of(&parsed, "--namespace");
    let now = now_ms();
    match sub {
        "list" => {
            let status = match last_of(&parsed, "--status") {
                None => None,
                Some(raw) => match Status::parse(raw) {
                    Some(s) => Some(s),
                    None => {
                        return bad(
                            "--status takes one of: queued, claimed, done, failed".to_owned()
                        );
                    }
                },
            };
            let limit = match last_of(&parsed, "--limit").map(|raw| whole(raw, "--limit")) {
                None => DEFAULT_LIMIT,
                Some(Ok(n)) => n,
                Some(Err(e)) => return bad(e),
            };
            match IngestQueueStore::list(&*store, status, ns, 0, limit).await {
                Ok(items) => CommandResult::ok(items.iter().map(item_line).collect()),
                Err(e) => CommandResult::fail(vec![e.to_string()]),
            }
        }
        "stats" => match store.stats(ns).await {
            Ok(st) => CommandResult::ok(vec![stats_line(&st, now)]),
            Err(e) => CommandResult::fail(vec![e.to_string()]),
        },
        "retry" => match store.retry_failed(ns, now).await {
            Ok(n) => CommandResult::ok(vec![serde_json::json!({ "retried": n }).to_string()]),
            Err(e) => CommandResult::fail(vec![e.to_string()]),
        },
        "purge" => {
            let days = match last_of(&parsed, "--older-than").map(|raw| whole(raw, "--older-than"))
            {
                None => i64::from(cfg.ingest_queue_done_retention_days),
                Some(Ok(n)) => i64::try_from(n).unwrap_or(i64::MAX),
                Some(Err(e)) => return bad(e),
            };
            match store.purge_done(now - days.saturating_mul(DAY_MS)).await {
                Ok(n) => CommandResult::ok(vec![serde_json::json!({ "purged": n }).to_string()]),
                Err(e) => CommandResult::fail(vec![e.to_string()]),
            }
        }
        other => bad(format!("unknown subcommand: {other}")),
    }
}
