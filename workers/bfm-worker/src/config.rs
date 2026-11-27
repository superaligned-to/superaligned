use std::collections::BTreeMap;
use std::time::Duration;

pub const DEFAULT_SERVER_URL: &str = "http://127.0.0.1:8787";
pub const DEFAULT_WORKER_SCHEMA: &str = "bfm_worker";
pub const DEFAULT_ENGINE_SCHEMA: &str = "bfm";
pub const DEFAULT_GRAPH: &str = "default";
pub const DEFAULT_POLL_MS: u64 = 1_000;
pub const DEFAULT_IDLE_FLUSH_MS: u64 = 30_000;
pub const DEFAULT_BATCH_SIZE: usize = 32;
pub const DEFAULT_MAX_ATTEMPTS: u32 = 8;
pub const DEFAULT_LEASE_MS: i64 = 300_000;
pub const DEFAULT_RETRY_BASE_MS: i64 = 60_000;
pub const DEFAULT_DONE_RETENTION_DAYS: u32 = 7;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkerConfig {
    pub server_url: String,
    pub token: Option<String>,
    pub database_url: String,
    pub worker_schema: String,
    pub engine_schema: Option<String>,
    pub default_graph: String,
    pub poll_interval: Duration,
    pub idle_flush_interval: Duration,
    pub batch_size: usize,
    pub max_attempts: u32,
    pub lease_ms: i64,
    pub retry_base_ms: i64,
    pub done_retention_days: u32,
    pub llm_base_url: Option<String>,
    pub llm_model: Option<String>,
    pub llm_api_key: Option<String>,
    pub once: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParseOutcome {
    Run(Box<WorkerConfig>),
    Help,
    Version,
}

/// Validates a PostgreSQL schema identifier (`/^[a-z][a-z0-9_]{0,62}$/`).
#[must_use]
pub fn schema_name_is_valid(schema: &str) -> bool {
    let mut chars = schema.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_lowercase()
        && schema.len() <= 63
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

fn non_empty(v: Option<String>) -> Option<String> {
    v.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

pub fn parse_args(
    args: &[String],
    env: &BTreeMap<String, String>,
) -> Result<ParseOutcome, String> {
    let mut server_url = non_empty(env.get("BFM_SERVER_URL").cloned())
        .unwrap_or_else(|| DEFAULT_SERVER_URL.to_owned());
    let mut token = non_empty(env.get("BFM_WORKER_TOKEN").cloned());
    let mut database_url = non_empty(env.get("BFM_DATABASE_URL").cloned());
    let mut worker_schema = non_empty(env.get("BFM_WORKER_SCHEMA").cloned())
        .unwrap_or_else(|| DEFAULT_WORKER_SCHEMA.to_owned());
    let mut engine_schema = non_empty(env.get("BFM_ENGINE_SCHEMA").cloned())
        .or_else(|| Some(DEFAULT_ENGINE_SCHEMA.to_owned()));
    let mut default_graph = non_empty(env.get("BFM_DEFAULT_GRAPH").cloned())
        .unwrap_or_else(|| DEFAULT_GRAPH.to_owned());
    let mut poll_ms = DEFAULT_POLL_MS;
    let mut idle_flush_ms = DEFAULT_IDLE_FLUSH_MS;
    let mut batch_size = DEFAULT_BATCH_SIZE;
    let mut llm_base_url = non_empty(env.get("BFM_LLM_BASE_URL").cloned());
    let mut llm_model = non_empty(env.get("BFM_LLM_MODEL").cloned());
    let llm_api_key = non_empty(env.get("BFM_LLM_API_KEY").cloned());
    let mut once = false;

    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        let next_val = |idx: &mut usize, flag: &str| -> Result<String, String> {
            *idx += 1;
            args.get(*idx)
                .cloned()
                .ok_or_else(|| format!("{flag} requires a value"))
        };
        match arg {
            "-h" | "--help" => return Ok(ParseOutcome::Help),
            "-V" | "--version" => return Ok(ParseOutcome::Version),
            "--once" => once = true,
            "--no-legacy-migrate" => engine_schema = None,
            "--server-url" => server_url = next_val(&mut i, "--server-url")?,
            "--token" => token = non_empty(Some(next_val(&mut i, "--token")?)),
            "--database-url" => database_url = non_empty(Some(next_val(&mut i, "--database-url")?)),
            "--worker-schema" => worker_schema = next_val(&mut i, "--worker-schema")?,
            "--engine-schema" => {
                engine_schema = non_empty(Some(next_val(&mut i, "--engine-schema")?));
            }
            "--graph" => default_graph = next_val(&mut i, "--graph")?,
            "--poll-ms" => {
                let raw = next_val(&mut i, "--poll-ms")?;
                poll_ms = raw
                    .parse::<u64>()
                    .map_err(|_| format!("invalid --poll-ms: {raw}"))?;
                if poll_ms == 0 {
                    return Err("--poll-ms must be greater than 0".to_owned());
                }
            }
            "--idle-flush-ms" => {
                let raw = next_val(&mut i, "--idle-flush-ms")?;
                idle_flush_ms = raw
                    .parse::<u64>()
                    .map_err(|_| format!("invalid --idle-flush-ms: {raw}"))?;
                if idle_flush_ms == 0 {
                    return Err("--idle-flush-ms must be greater than 0".to_owned());
                }
            }
            "--batch-size" => {
                let raw = next_val(&mut i, "--batch-size")?;
                batch_size = raw
                    .parse::<usize>()
                    .map_err(|_| format!("invalid --batch-size: {raw}"))?;
                if batch_size == 0 {
                    return Err("--batch-size must be greater than 0".to_owned());
                }
            }
            "--llm-base-url" => {
                llm_base_url = non_empty(Some(next_val(&mut i, "--llm-base-url")?));
            }
            "--llm-model" => {
                llm_model = non_empty(Some(next_val(&mut i, "--llm-model")?));
            }
            other => return Err(format!("unknown argument: {other}")),
        }
        i += 1;
    }

    let database_url =
        database_url.ok_or_else(|| "--database-url or BFM_DATABASE_URL is required".to_owned())?;
    if !schema_name_is_valid(&worker_schema) {
        return Err(format!("invalid PostgreSQL worker schema: {worker_schema}"));
    }
    if let Some(ref eng) = engine_schema
        && !schema_name_is_valid(eng)
    {
        return Err(format!("invalid PostgreSQL engine schema: {eng}"));
    }
    if !schema_name_is_valid(&default_graph) {
        return Err(format!("invalid default graph name: {default_graph}"));
    }
    if url::Url::parse(&server_url).is_err() {
        return Err(format!("invalid --server-url: {server_url}"));
    }

    Ok(ParseOutcome::Run(Box::new(WorkerConfig {
        server_url,
        token,
        database_url,
        worker_schema,
        engine_schema,
        default_graph,
        poll_interval: Duration::from_millis(poll_ms),
        idle_flush_interval: Duration::from_millis(idle_flush_ms),
        batch_size,
        max_attempts: DEFAULT_MAX_ATTEMPTS,
        lease_ms: DEFAULT_LEASE_MS,
        retry_base_ms: DEFAULT_RETRY_BASE_MS,
        done_retention_days: DEFAULT_DONE_RETENTION_DAYS,
        llm_base_url,
        llm_model,
        llm_api_key,
        once,
    })))
}

#[must_use]
pub fn usage() -> &'static str {
    "bfm-worker — standalone BFM ingestion worker\n\n\
     USAGE:\n  \
       bfm-worker --database-url <DSN> [OPTIONS]\n\n\
     OPTIONS:\n  \
       --server-url <URL>       BFM engine HTTP base URL (env: BFM_SERVER_URL, default: http://127.0.0.1:8787)\n  \
       --token <TOKEN>          Non-admin delegating bearer token (env: BFM_WORKER_TOKEN)\n  \
       --database-url <DSN>     PostgreSQL connection URL (env: BFM_DATABASE_URL)\n  \
       --worker-schema <NAME>   Worker-owned PostgreSQL schema (env: BFM_WORKER_SCHEMA, default: bfm_worker)\n  \
       --engine-schema <NAME>   Legacy engine schema to drain ingest_queue from (env: BFM_ENGINE_SCHEMA, default: bfm)\n  \
       --no-legacy-migrate      Skip migrating rows from the legacy engine ingest_queue table\n  \
       --graph <NAME>           Default graph for items without an explicit graph (default: default)\n  \
       --poll-ms <MS>           Queue poll interval in milliseconds (default: 1000)\n  \
       --idle-flush-ms <MS>     Signal buffer idle flush interval in milliseconds (default: 30000)\n  \
       --batch-size <N>         Maximum queue items claimed per tick (default: 32)\n  \
       --llm-base-url <URL>     Optional OpenAI-compatible chat completions base URL (env: BFM_LLM_BASE_URL)\n  \
       --llm-model <MODEL>      Optional LLM model name for extraction (env: BFM_LLM_MODEL)\n  \
       --once                   Run one migration + drain pass and exit\n  \
       -h, --help               Show this help\n  \
       -V, --version            Show version"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cli_and_env_defaults() {
        let mut env = BTreeMap::new();
        env.insert(
            "BFM_DATABASE_URL".to_owned(),
            "postgres://u:p@127.0.0.1:5432/bfm".to_owned(),
        );
        env.insert("BFM_WORKER_TOKEN".to_owned(), "tok-worker-1".to_owned());
        let args = vec![
            "--server-url".to_owned(),
            "http://127.0.0.1:9999".to_owned(),
            "--worker-schema".to_owned(),
            "bfm_worker_custom".to_owned(),
            "--once".to_owned(),
        ];
        let outcome = parse_args(&args, &env).unwrap_or_else(|e| panic!("{e}"));
        let ParseOutcome::Run(cfg) = outcome else {
            panic!("expected Run");
        };
        assert_eq!(cfg.server_url, "http://127.0.0.1:9999");
        assert_eq!(cfg.token.as_deref(), Some("tok-worker-1"));
        assert_eq!(cfg.worker_schema, "bfm_worker_custom");
        assert_eq!(cfg.engine_schema.as_deref(), Some("bfm"));
        assert!(cfg.once);
    }

    #[test]
    fn rejects_invalid_schema_name() {
        let env = BTreeMap::new();
        let args = vec![
            "--database-url".to_owned(),
            "postgres://u@127.0.0.1:5432/bfm".to_owned(),
            "--worker-schema".to_owned(),
            "Bad-Schema;drop".to_owned(),
        ];
        assert!(parse_args(&args, &env).is_err());
    }
}
