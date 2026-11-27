use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use serde::Deserialize;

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

/// Supported local agent harness CLIs usable as headless extraction inference providers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HarnessKind {
    ClaudeCode,
    Codex,
    OpenCode,
    Agy,
    Pi,
}

impl HarnessKind {
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "claude-code" | "claude" => Some(Self::ClaudeCode),
            "codex" => Some(Self::Codex),
            "opencode" => Some(Self::OpenCode),
            "agy" => Some(Self::Agy),
            "pi" => Some(Self::Pi),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
            Self::OpenCode => "opencode",
            Self::Agy => "agy",
            Self::Pi => "pi",
        }
    }
}

/// Inference provider configured on the worker (never on the engine).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum InferenceProvider {
    /// Deterministic local pass-through extractor (no external LLM call).
    #[default]
    Passthrough,
    /// OpenAI-compatible HTTP `/v1/chat/completions` provider.
    OpenAi {
        base_url: String,
        model: String,
        api_key: Option<String>,
    },
    /// Headless local agent harness CLI (`claude-code`, `codex`, `opencode`, `agy`, `pi`).
    Harness {
        kind: HarnessKind,
        model: Option<String>,
        bin: Option<String>,
    },
}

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
    pub provider: InferenceProvider,
    pub graph_instructions: BTreeMap<String, String>,
    pub once: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParseOutcome {
    Run(Box<WorkerConfig>),
    Help,
    Version,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct WorkerFileConfig {
    server_url: Option<String>,
    token: Option<String>,
    database_url: Option<String>,
    worker_schema: Option<String>,
    engine_schema: Option<String>,
    default_graph: Option<String>,
    provider: Option<String>,
    llm_base_url: Option<String>,
    llm_model: Option<String>,
    llm_api_key: Option<String>,
    harness_bin: Option<String>,
    graphs: BTreeMap<String, GraphFileConfig>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct GraphFileConfig {
    instructions: Option<String>,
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

fn load_file_config(path: &Path) -> Result<WorkerFileConfig, String> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("read worker config {}: {e}", path.display()))?;
    serde_json::from_str::<WorkerFileConfig>(&raw)
        .map_err(|e| format!("parse worker config {}: {e}", path.display()))
}

fn parse_graph_instruction_pair(raw: &str) -> Result<(String, String), String> {
    let Some((graph, text)) = raw.split_once('=') else {
        return Err(format!(
            "invalid --graph-instructions value {raw:?}: expected <graph>=<instructions>"
        ));
    };
    let graph = graph.trim();
    if !schema_name_is_valid(graph) {
        return Err(format!("invalid graph name in --graph-instructions: {graph}"));
    }
    Ok((graph.to_owned(), text.trim().to_owned()))
}

pub fn parse_args(
    args: &[String],
    env: &BTreeMap<String, String>,
) -> Result<ParseOutcome, String> {
    // Pre-scan for --config or BFM_WORKER_CONFIG so file defaults apply before env and CLI overrides.
    let mut config_path = non_empty(env.get("BFM_WORKER_CONFIG").cloned());
    {
        let mut idx = 0;
        while idx < args.len() {
            if args[idx] == "--config" {
                idx += 1;
                let p = args
                    .get(idx)
                    .cloned()
                    .ok_or_else(|| "--config requires a value".to_owned())?;
                config_path = non_empty(Some(p));
            }
            idx += 1;
        }
    }

    let file_cfg = match config_path {
        Some(ref p) => load_file_config(Path::new(p))?,
        None => WorkerFileConfig::default(),
    };

    let mut server_url = non_empty(env.get("BFM_SERVER_URL").cloned())
        .or_else(|| non_empty(file_cfg.server_url))
        .unwrap_or_else(|| DEFAULT_SERVER_URL.to_owned());
    let mut token =
        non_empty(env.get("BFM_WORKER_TOKEN").cloned()).or_else(|| non_empty(file_cfg.token));
    let mut database_url = non_empty(env.get("BFM_DATABASE_URL").cloned())
        .or_else(|| non_empty(file_cfg.database_url));
    let mut worker_schema = non_empty(env.get("BFM_WORKER_SCHEMA").cloned())
        .or_else(|| non_empty(file_cfg.worker_schema))
        .unwrap_or_else(|| DEFAULT_WORKER_SCHEMA.to_owned());
    let mut engine_schema = non_empty(env.get("BFM_ENGINE_SCHEMA").cloned())
        .or_else(|| non_empty(file_cfg.engine_schema))
        .or_else(|| Some(DEFAULT_ENGINE_SCHEMA.to_owned()));
    let mut default_graph = non_empty(env.get("BFM_DEFAULT_GRAPH").cloned())
        .or_else(|| non_empty(file_cfg.default_graph))
        .unwrap_or_else(|| DEFAULT_GRAPH.to_owned());
    let mut poll_ms = DEFAULT_POLL_MS;
    let mut idle_flush_ms = DEFAULT_IDLE_FLUSH_MS;
    let mut batch_size = DEFAULT_BATCH_SIZE;
    let mut provider_name = non_empty(env.get("BFM_WORKER_PROVIDER").cloned())
        .or_else(|| non_empty(file_cfg.provider));
    let mut llm_base_url = non_empty(env.get("BFM_LLM_BASE_URL").cloned())
        .or_else(|| non_empty(file_cfg.llm_base_url));
    let mut llm_model =
        non_empty(env.get("BFM_LLM_MODEL").cloned()).or_else(|| non_empty(file_cfg.llm_model));
    let mut llm_api_key = non_empty(env.get("BFM_LLM_API_KEY").cloned())
        .or_else(|| non_empty(file_cfg.llm_api_key));
    let mut harness_bin = non_empty(env.get("BFM_HARNESS_BIN").cloned())
        .or_else(|| non_empty(file_cfg.harness_bin));
    let mut once = false;

    let mut graph_instructions = BTreeMap::new();
    for (g, gcfg) in file_cfg.graphs {
        if !schema_name_is_valid(&g) {
            return Err(format!("invalid graph name in worker config: {g}"));
        }
        if let Some(instr) = non_empty(gcfg.instructions) {
            graph_instructions.insert(g, instr);
        }
    }
    if let Some(raw_map) = non_empty(env.get("BFM_GRAPH_INSTRUCTIONS").cloned()) {
        let parsed: BTreeMap<String, String> = serde_json::from_str(&raw_map)
            .map_err(|e| format!("invalid BFM_GRAPH_INSTRUCTIONS JSON object: {e}"))?;
        for (g, instr) in parsed {
            if !schema_name_is_valid(&g) {
                return Err(format!("invalid graph name in BFM_GRAPH_INSTRUCTIONS: {g}"));
            }
            if let Some(text) = non_empty(Some(instr)) {
                graph_instructions.insert(g, text);
            }
        }
    }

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
            "--config" => {
                let _ = next_val(&mut i, "--config")?;
            }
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
            "--provider" => {
                provider_name = non_empty(Some(next_val(&mut i, "--provider")?));
            }
            "--harness-bin" => {
                harness_bin = non_empty(Some(next_val(&mut i, "--harness-bin")?));
            }
            "--llm-base-url" => {
                llm_base_url = non_empty(Some(next_val(&mut i, "--llm-base-url")?));
            }
            "--llm-model" => {
                llm_model = non_empty(Some(next_val(&mut i, "--llm-model")?));
            }
            "--llm-api-key" => {
                llm_api_key = non_empty(Some(next_val(&mut i, "--llm-api-key")?));
            }
            "--graph-instructions" => {
                let raw = next_val(&mut i, "--graph-instructions")?;
                let (g, text) = parse_graph_instruction_pair(&raw)?;
                if !text.is_empty() {
                    graph_instructions.insert(g, text);
                }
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

    let provider = resolve_provider(
        provider_name.as_deref(),
        llm_base_url,
        llm_model,
        llm_api_key,
        harness_bin,
    )?;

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
        provider,
        graph_instructions,
        once,
    })))
}

fn resolve_provider(
    provider_name: Option<&str>,
    llm_base_url: Option<String>,
    llm_model: Option<String>,
    llm_api_key: Option<String>,
    harness_bin: Option<String>,
) -> Result<InferenceProvider, String> {
    match provider_name.map(|s| s.trim().to_ascii_lowercase()) {
        None => match (llm_base_url, llm_model) {
            (Some(base_url), Some(model)) => Ok(InferenceProvider::OpenAi {
                base_url,
                model,
                api_key: llm_api_key,
            }),
            _ => Ok(InferenceProvider::Passthrough),
        },
        Some(ref p) if p == "passthrough" => Ok(InferenceProvider::Passthrough),
        Some(ref p) if p == "openai" => {
            let base_url = llm_base_url.ok_or_else(|| {
                "--provider openai requires --llm-base-url or BFM_LLM_BASE_URL".to_owned()
            })?;
            let model = llm_model.ok_or_else(|| {
                "--provider openai requires --llm-model or BFM_LLM_MODEL".to_owned()
            })?;
            Ok(InferenceProvider::OpenAi {
                base_url,
                model,
                api_key: llm_api_key,
            })
        }
        Some(ref p) => {
            let kind = HarnessKind::parse(p).ok_or_else(|| {
                format!(
                    "unknown --provider {p:?}: expected passthrough, openai, claude-code, codex, opencode, agy, or pi"
                )
            })?;
            Ok(InferenceProvider::Harness {
                kind,
                model: llm_model,
                bin: harness_bin,
            })
        }
    }
}

#[must_use]
pub fn usage() -> &'static str {
    "bfm-worker — standalone BFM ingestion worker\n\n\
     USAGE:\n  \
       bfm-worker --database-url <DSN> [OPTIONS]\n\n\
     OPTIONS:\n  \
       --config <PATH>                  Worker JSON config file (env: BFM_WORKER_CONFIG)\n  \
       --server-url <URL>               BFM engine HTTP base URL (env: BFM_SERVER_URL, default: http://127.0.0.1:8787)\n  \
       --token <TOKEN>                  Non-admin delegating bearer token (env: BFM_WORKER_TOKEN)\n  \
       --database-url <DSN>             PostgreSQL connection URL (env: BFM_DATABASE_URL)\n  \
       --worker-schema <NAME>           Worker-owned PostgreSQL schema (env: BFM_WORKER_SCHEMA, default: bfm_worker)\n  \
       --engine-schema <NAME>           Legacy engine schema to drain ingest_queue from (env: BFM_ENGINE_SCHEMA, default: bfm)\n  \
       --no-legacy-migrate              Skip migrating rows from the legacy engine ingest_queue table\n  \
       --graph <NAME>                   Default graph for items without an explicit graph (default: default)\n  \
       --poll-ms <MS>                   Queue poll interval in milliseconds (default: 1000)\n  \
       --idle-flush-ms <MS>             Signal buffer idle flush interval in milliseconds (default: 30000)\n  \
       --batch-size <N>                 Maximum queue items claimed per tick (default: 32)\n  \
       --provider <NAME>                Inference provider: passthrough|openai|claude-code|codex|opencode|agy|pi (env: BFM_WORKER_PROVIDER)\n  \
       --harness-bin <PATH>             Optional override path for harness CLI binary (env: BFM_HARNESS_BIN)\n  \
       --llm-base-url <URL>             OpenAI-compatible chat completions base URL (env: BFM_LLM_BASE_URL)\n  \
       --llm-model <MODEL>              Model name for OpenAI or harness provider (env: BFM_LLM_MODEL)\n  \
       --llm-api-key <KEY>              API key for OpenAI-compatible provider (env: BFM_LLM_API_KEY)\n  \
       --graph-instructions <G>=<TEXT>  Per-graph ingestion instructions (repeatable; env: BFM_GRAPH_INSTRUCTIONS JSON)\n  \
       --once                           Run one migration + drain pass and exit\n  \
       -h, --help                       Show this help\n  \
       -V, --version                    Show version"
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
        assert_eq!(cfg.provider, InferenceProvider::Passthrough);
        assert!(cfg.once);
    }

    #[test]
    fn parses_all_harness_providers_and_graph_instructions() {
        for (raw, expected) in [
            ("claude-code", HarnessKind::ClaudeCode),
            ("codex", HarnessKind::Codex),
            ("opencode", HarnessKind::OpenCode),
            ("agy", HarnessKind::Agy),
            ("pi", HarnessKind::Pi),
        ] {
            let mut env = BTreeMap::new();
            env.insert(
                "BFM_DATABASE_URL".to_owned(),
                "postgres://u@127.0.0.1:5432/bfm".to_owned(),
            );
            env.insert(
                "BFM_GRAPH_INSTRUCTIONS".to_owned(),
                r#"{"ops":"Focus on P0/P1 incidents."}"#.to_owned(),
            );
            let args = vec![
                "--provider".to_owned(),
                raw.to_owned(),
                "--llm-model".to_owned(),
                "sonnet".to_owned(),
                "--graph-instructions".to_owned(),
                "projects=Track milestones and blockers.".to_owned(),
            ];
            let ParseOutcome::Run(cfg) = parse_args(&args, &env).unwrap_or_else(|e| panic!("{e}"))
            else {
                panic!("expected Run");
            };
            assert_eq!(
                cfg.provider,
                InferenceProvider::Harness {
                    kind: expected,
                    model: Some("sonnet".to_owned()),
                    bin: None,
                }
            );
            assert_eq!(
                cfg.graph_instructions.get("ops").map(String::as_str),
                Some("Focus on P0/P1 incidents.")
            );
            assert_eq!(
                cfg.graph_instructions.get("projects").map(String::as_str),
                Some("Track milestones and blockers.")
            );
        }
    }

    #[test]
    fn loads_worker_json_config_file() {
        let dir = std::env::temp_dir().join(format!(
            "bfm_worker_cfg_test_{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("mkdir: {e}"));
        let path = dir.join("worker.json");
        std::fs::write(
            &path,
            r#"{
                "database_url": "postgres://u@127.0.0.1:5432/bfm",
                "provider": "openai",
                "llm_base_url": "http://127.0.0.1:8080/v1",
                "llm_model": "gpt-4.1-mini",
                "llm_api_key": "sk-test",
                "graphs": {
                    "ops": { "instructions": "Extract incidents and affected services." }
                }
            }"#,
        )
        .unwrap_or_else(|e| panic!("write cfg: {e}"));

        let args = vec!["--config".to_owned(), path.display().to_string()];
        let env = BTreeMap::new();
        let ParseOutcome::Run(cfg) = parse_args(&args, &env).unwrap_or_else(|e| panic!("{e}"))
        else {
            panic!("expected Run");
        };
        assert_eq!(
            cfg.provider,
            InferenceProvider::OpenAi {
                base_url: "http://127.0.0.1:8080/v1".to_owned(),
                model: "gpt-4.1-mini".to_owned(),
                api_key: Some("sk-test".to_owned()),
            }
        );
        assert_eq!(
            cfg.graph_instructions.get("ops").map(String::as_str),
            Some("Extract incidents and affected services.")
        );

        let _ = std::fs::remove_dir_all(&dir);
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
