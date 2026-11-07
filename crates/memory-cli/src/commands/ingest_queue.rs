use memory_core::js_json::JsonValue;
use memory_core::temporal::parse_instant;
use memory_service::config::Config;
use memory_service::ingest_queue::{
    JOURNAL_STAGES, JOURNAL_VERDICTS, JournalMatch, journal_matches, read_queue_tail,
    select_journal_entries,
};

use crate::args::{last_of, parse_long};
use crate::result::CommandResult;

const FLAGS: [&str; 9] = [
    "--namespace",
    "--stage",
    "--reason",
    "--session",
    "--token",
    "--limit",
    "--since",
    "--until",
    "--config",
];

const DEFAULT_LIMIT: usize = 1000;

pub const INGEST_QUEUE_USAGE: &str = "usage: memory ingest-queue [--namespace <ns>] [--stage <stage>] [--reason <reason>] [--session <key>] [--token <id>] [--limit <n>] [--since <iso>] [--until <iso>]";

fn bad(msg: String) -> CommandResult {
    CommandResult::fail(vec![msg, INGEST_QUEUE_USAGE.to_owned()])
}

fn filters(parsed: &[(String, String)]) -> Result<JournalMatch, String> {
    let stage = last_of(parsed, "--stage");
    if let Some(s) = stage
        && !JOURNAL_STAGES.contains(&s)
    {
        return Err(format!(
            "--stage takes one of: {}",
            JOURNAL_STAGES.join(", ")
        ));
    }
    let reason = last_of(parsed, "--reason");
    if let Some(r) = reason
        && !JOURNAL_VERDICTS.contains(&r)
    {
        return Err(format!(
            "--reason takes one of: {}",
            JOURNAL_VERDICTS.join(", ")
        ));
    }
    let mut limit = DEFAULT_LIMIT;
    if let Some(raw) = last_of(parsed, "--limit") {
        let n = JsonValue::String(raw.to_owned()).to_number();
        if !n.is_finite() || n.fract() != 0.0 || n < 1.0 {
            return Err("--limit takes a whole number of entries, at least 1".to_owned());
        }
        limit = n as usize;
    }
    let bound = |name: &str, key: &str| -> Result<Option<f64>, String> {
        match last_of(parsed, name) {
            None => Ok(None),
            Some(raw) => parse_instant(raw)
                .map(Some)
                .ok_or_else(|| format!("--{key} takes an ISO timestamp")),
        }
    };
    let since = bound("--since", "since")?;
    let until = bound("--until", "until")?;
    if let (Some(s), Some(u)) = (since, until)
        && u < s
    {
        return Err("--until is before --since".to_owned());
    }
    Ok(JournalMatch {
        stage: stage.map(str::to_owned),
        verdict: reason.map(str::to_owned),
        session: last_of(parsed, "--session").map(str::to_owned),
        token_id: last_of(parsed, "--token").map(str::to_owned),
        since,
        until,
        limit,
    })
}

pub async fn run_ingest_queue(cfg: &Config, argv: &[String]) -> CommandResult {
    let parsed = match parse_long(argv, &FLAGS, &[]) {
        Ok(p) => p,
        Err(e) => return bad(e),
    };
    let sel = match filters(&parsed) {
        Ok(f) => f,
        Err(e) => return bad(e),
    };
    let ns = last_of(&parsed, "--namespace").unwrap_or(&cfg.default_namespace);
    let enough =
        |rows: &[_]| journal_matches(rows, &sel).iter().filter(|k| **k).count() >= sel.limit;
    let mut entries = match read_queue_tail(std::path::Path::new(&cfg.data_dir), ns, enough).await {
        Ok(e) => e,
        Err(e) => return CommandResult::fail(vec![e.to_string()]),
    };
    entries.reverse();
    let out = select_journal_entries(&entries, &sel)
        .iter()
        .filter_map(|e| serde_json::to_string(e).ok())
        .collect();
    CommandResult::ok(out)
}
