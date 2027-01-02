use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use superaligned_engine::core::access::GraphName;
use superaligned_engine::core::compat::{Env, state_dir};
use superaligned_engine::service::config::read_config_path;

use crate::args::{has, last_of, parse_long};
use crate::cloud::{Bearer, LEARNING_NEEDS_CLOUD, is_cloud_target};
use crate::commands::config::{
    format_min_relevance, load_effective_worker_config, on_off, parse_bool_value,
    parse_curator_mode, parse_min_relevance, parse_positive_u64, parse_positive_usize,
    resolve_worker_config_path, str_field, validate_curator_base_url,
};
use crate::commands::doctor::harness::missing_aclp_hooks;
use crate::commands::init::{
    ANTHROPIC_BASE_URL, ANTHROPIC_DEFAULT_MODEL, DEFAULT_LISTEN_PORT, PASSTHROUGH_WARNING,
    WorkerFeatureOptions, WorkerProviderChoice, listen_port_from_config,
    parse_worker_harness_provider, validate_llm_base_url,
    write_worker_config_preserving_with_options,
};
use crate::commands::init_wizard::{
    CLOUD_LEARNING, choose_worker_provider, is_interactive, signed_out_hint,
};
use crate::commands::service::find_worker_binary;
use crate::commands::update::SemVer;
use crate::commands::use_mode::set_worker_server_url;
use crate::daemon::worker_log_path;
use crate::harness::aclp::{DEFAULT_ACLP_PORT, aclp_endpoint};
use crate::harness::settings::{env_trimmed, read_settings, read_worker_token};
use crate::http::{client, failure_text};
use crate::install_paths::hook_binary_path;
use crate::platform;
use crate::private_file::write_private;
use crate::result::CommandResult;
use crate::sys::Sys;

const DEFAULT_SERVER_URL: &str = "http://127.0.0.1:8787";
const DEFAULT_ACLP_LISTEN: &str = "127.0.0.1";
const DEFAULT_GRAPH: &str = "default";
const DEFAULT_IDLE_FLUSH_MS: u64 = 30_000;
const DEFAULT_LOG_LINES: usize = 50;
const HEALTH_TIMEOUT: Duration = Duration::from_secs(2);
const RETRY_TIMEOUT: Duration = Duration::from_secs(5);
const RESTART_WORKER: &str = "run `superaligned start --again`";
const CHECK_TIMEOUT: Duration = Duration::from_secs(3);
const CLOUD_SINCE: &str = "0.6.32";

mod diagnostics;
mod learning;
pub(crate) use diagnostics::read_tail_bounded;
pub use diagnostics::{
    IgnoredMemory, RoutedGraphState, RoutedGraphStatus, SpoolHealth, WorkerLogSummary,
    format_ignored_memories, ignored_memories_warning, inspect_routed_graphs, inspect_spool_health,
    inspect_spool_health_for, inspect_worker_log, load_ignored_memories_offline, spool_warnings,
};
pub use learning::{LearningReport, LearningState, UNTIL_FIXED, cloud_state, learning_report};

pub fn worker_usage() -> Vec<String> {
    crate::help::for_topic("worker")
}

pub fn worker_status_usage() -> Vec<String> {
    crate::help::for_topic("status")
}

pub fn worker_setup_usage() -> Vec<String> {
    crate::help::for_topic("config learning")
}

pub fn worker_check_usage() -> Vec<String> {
    crate::help::for_topic("doctor")
}

pub fn worker_logs_usage() -> Vec<String> {
    crate::help::for_topic("status")
}

pub fn worker_retry_usage() -> Vec<String> {
    crate::help::for_topic("doctor")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkerConfigSummary {
    pub path: PathBuf,
    pub exists: bool,
    pub server_url: String,
    pub token: Bearer,
    pub provider: String,
    pub llm_base_url: Option<String>,
    pub llm_model: Option<String>,
    pub llm_api_key: Option<String>,
    pub harness_bin: Option<String>,
    pub aclp_port: u16,
    pub aclp_listen_address: String,
    pub aclp_token: Option<String>,
    pub state_dir: PathBuf,
    pub idle_flush_ms: u64,
    pub default_graph: String,
    pub allow_dm_in_groups: bool,
    pub workspace_routes: usize,
    pub workspace_graphs: BTreeMap<String, String>,
    pub agent_routes: usize,
    pub routed_graphs: Vec<String>,
    pub graph_instructions: usize,
    pub max_concurrency: Option<usize>,
}

impl WorkerConfigSummary {
    #[must_use]
    pub fn aclp_endpoint(&self) -> String {
        aclp_endpoint(&self.aclp_listen_address, self.aclp_port)
    }

    #[must_use]
    pub fn is_passthrough(&self) -> bool {
        self.provider == "passthrough"
    }

    #[must_use]
    pub fn provider_display(&self) -> String {
        match &self.llm_model {
            Some(model) if !model.is_empty() => format!("{} (model: {model})", self.provider),
            _ => self.provider.clone(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct WorkerHealthFeatures {
    #[serde(default)]
    pub curator: Option<String>,
    #[serde(default)]
    pub mid_turn_injection: Option<bool>,
    #[serde(default)]
    pub session_instructions: Option<bool>,
    pub session_rules: Option<bool>,
    #[serde(default)]
    pub session_dedup: Option<bool>,
    #[serde(default)]
    pub strict_workspace: Option<bool>,
    #[serde(default)]
    pub min_relevance: Option<f64>,
    #[serde(default)]
    pub inject_max_items: Option<usize>,
    #[serde(default)]
    pub inject_max_tokens: Option<usize>,
    #[serde(default)]
    pub inject_min_score: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerHealthCurator {
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub runs: u64,
    #[serde(default)]
    pub queued: u64,
    #[serde(default)]
    pub delivered: u64,
    #[serde(default)]
    pub dropped_ungrounded: u64,
    #[serde(default)]
    pub dropped_dedup: u64,
    #[serde(default)]
    pub errors: u64,
    #[serde(default)]
    pub timeouts: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct WorkerHealth {
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub default_graph: Option<String>,
    #[serde(default)]
    pub spool_sessions: Option<usize>,
    #[serde(default)]
    pub spool_turns: Option<usize>,
    #[serde(default)]
    pub failed_turns: Option<usize>,
    #[serde(default)]
    pub recall_failures: Option<u64>,
    #[serde(default)]
    pub ignored_memories: Option<Vec<IgnoredMemory>>,
    #[serde(default)]
    pub features: Option<WorkerHealthFeatures>,
    #[serde(default)]
    pub curator: Option<WorkerHealthCurator>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct SpoolStats {
    pub spool_sessions: usize,
    pub spool_turns: usize,
    pub failed_sessions: usize,
    pub failed_turns: usize,
}

fn expand_home(raw: &str, home: &str) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/") {
        Path::new(home).join(rest)
    } else if raw == "~" {
        PathBuf::from(home)
    } else {
        PathBuf::from(raw)
    }
}

fn table_keys(doc: &Value, key: &str) -> BTreeSet<String> {
    doc.get(key)
        .and_then(Value::as_object)
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default()
}

fn table_pairs(doc: &Value, key: &str) -> BTreeMap<String, String> {
    doc.get(key)
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.trim().to_owned())))
                .filter(|(_, v)| !v.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn table_string_values(doc: &Value, key: &str) -> BTreeSet<String> {
    doc.get(key)
        .and_then(Value::as_object)
        .map(|m| {
            m.values()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

pub fn load_worker_config_summary(home: &str) -> Result<WorkerConfigSummary, String> {
    load_worker_config_summary_in(home, &Env::new())
}

pub fn load_worker_config_summary_in(home: &str, env: &Env) -> Result<WorkerConfigSummary, String> {
    let sys = Sys {
        home: home.to_owned(),
        cwd: home.to_owned(),
        env: env.clone(),
    };
    load_worker_config_summary_for(&sys)
}

fn normalize_worker_provider(raw: String) -> String {
    match raw.to_ascii_lowercase().as_str() {
        "claude" => "claude-code".to_owned(),
        "claude-api" => "anthropic".to_owned(),
        other => other.to_owned(),
    }
}

fn worker_bearer(key: Option<String>, home: &str, server_url: &str) -> Bearer {
    match key {
        Some(key) => Bearer::Key(key),
        None if crate::cloud::active(home).is_some() => Bearer::for_url(home, server_url),
        None => Bearer::None,
    }
}

pub fn load_worker_config_summary_for(sys: &Sys) -> Result<WorkerConfigSummary, String> {
    let home = sys.home.as_str();
    let env = &sys.env;
    let path = resolve_worker_config_path(None, sys);
    let default_state = Path::new(&state_dir(home)).join("worker");
    let settings = read_settings(env);
    let cloud_profile = crate::cloud::active(home);
    let env_server_url = settings.url;
    let env_token = settings.token;
    let env_aclp_token = read_worker_token(env);
    let env_default_graph = env_trimmed(env, "SUPERALIGNED_GRAPH");
    let env_provider = env_trimmed(env, "SUPERALIGNED_PROVIDER");
    let env_llm_base_url = env_trimmed(env, "SUPERALIGNED_LLM_BASE_URL");
    let env_llm_model = env_trimmed(env, "SUPERALIGNED_LLM_MODEL");
    let env_llm_api_key = env_trimmed(env, "SUPERALIGNED_LLM_API_KEY");
    if !path.exists() {
        let server_url = env_server_url
            .or_else(|| cloud_profile.as_ref().map(|p| p.url.clone()))
            .unwrap_or_else(|| DEFAULT_SERVER_URL.to_owned());
        let token = worker_bearer(env_token, home, &server_url);
        let provider = match env_provider {
            Some(p) => normalize_worker_provider(p),
            None if env_llm_base_url.is_some() && env_llm_model.is_some() => "openai".to_owned(),
            None => "passthrough".to_owned(),
        };
        let llm_base_url = env_llm_base_url
            .or_else(|| (provider == "anthropic").then(|| ANTHROPIC_BASE_URL.to_owned()));
        let llm_model = env_llm_model
            .or_else(|| (provider == "anthropic").then(|| ANTHROPIC_DEFAULT_MODEL.to_owned()));
        let llm_api_key = env_llm_api_key.or_else(|| {
            (provider == "anthropic")
                .then(|| env_trimmed(env, "ANTHROPIC_API_KEY"))
                .flatten()
        });
        return Ok(WorkerConfigSummary {
            path,
            exists: false,
            server_url,
            token,
            provider,
            llm_base_url,
            llm_model,
            llm_api_key,
            harness_bin: None,
            aclp_port: DEFAULT_ACLP_PORT,
            aclp_listen_address: DEFAULT_ACLP_LISTEN.to_owned(),
            aclp_token: env_aclp_token,
            state_dir: default_state,
            idle_flush_ms: DEFAULT_IDLE_FLUSH_MS,
            default_graph: env_default_graph.unwrap_or_else(|| DEFAULT_GRAPH.to_owned()),
            allow_dm_in_groups: false,
            workspace_routes: 0,
            workspace_graphs: BTreeMap::new(),
            agent_routes: 0,
            routed_graphs: Vec::new(),
            graph_instructions: 0,
            max_concurrency: None,
        });
    }
    let raw = std::fs::read_to_string(&path)
        .map_err(|e| format!("could not read {}: {e}", path.display()))?;
    let doc = superaligned_engine::core::toml_json::parse(&raw)
        .map_err(|e| format!("invalid TOML in {}: {e}", path.display()))?;

    let server_url = env_server_url
        .or_else(|| str_field(&doc, "server_url"))
        .or_else(|| cloud_profile.as_ref().map(|p| p.url.clone()))
        .unwrap_or_else(|| DEFAULT_SERVER_URL.to_owned());
    let token = worker_bearer(
        env_token.or_else(|| str_field(&doc, "token")),
        home,
        &server_url,
    );
    let raw_llm_base_url = env_llm_base_url.or_else(|| str_field(&doc, "llm_base_url"));
    let raw_llm_model = env_llm_model.or_else(|| str_field(&doc, "llm_model"));
    let raw_llm_api_key = env_llm_api_key.or_else(|| str_field(&doc, "llm_api_key"));
    let harness_bin = str_field(&doc, "harness_bin");
    let provider = match env_provider.or_else(|| str_field(&doc, "provider")) {
        Some(p) => normalize_worker_provider(p),
        None => {
            if raw_llm_base_url.is_some() && raw_llm_model.is_some() {
                "openai".to_owned()
            } else {
                "passthrough".to_owned()
            }
        }
    };
    let llm_base_url = raw_llm_base_url
        .or_else(|| (provider == "anthropic").then(|| ANTHROPIC_BASE_URL.to_owned()));
    let llm_model = raw_llm_model
        .or_else(|| (provider == "anthropic").then(|| ANTHROPIC_DEFAULT_MODEL.to_owned()));
    let llm_api_key = raw_llm_api_key.or_else(|| {
        (provider == "anthropic")
            .then(|| env_trimmed(env, "ANTHROPIC_API_KEY"))
            .flatten()
    });
    let aclp_port = doc
        .get("aclp_port")
        .and_then(Value::as_u64)
        .and_then(|p| u16::try_from(p).ok())
        .filter(|&p| p > 0)
        .unwrap_or(DEFAULT_ACLP_PORT);
    let aclp_listen_address =
        str_field(&doc, "aclp_listen_address").unwrap_or_else(|| DEFAULT_ACLP_LISTEN.to_owned());
    let aclp_token = env_aclp_token.or_else(|| str_field(&doc, "aclp_token"));
    let state_path = str_field(&doc, "state_dir")
        .map(|s| expand_home(&s, home))
        .unwrap_or(default_state);
    let idle_flush_ms = doc
        .get("idle_flush_ms")
        .and_then(Value::as_u64)
        .filter(|&n| n > 0)
        .unwrap_or(DEFAULT_IDLE_FLUSH_MS);
    let default_graph = env_default_graph
        .or_else(|| str_field(&doc, "default_graph"))
        .unwrap_or_else(|| DEFAULT_GRAPH.to_owned());
    let allow_dm_in_groups = doc
        .get("allow_dm_in_groups")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let parse_positive_usize = |key: &str| {
        doc.get(key)
            .and_then(Value::as_u64)
            .and_then(|n| usize::try_from(n).ok())
            .filter(|&n| n > 0)
    };
    let max_concurrency =
        parse_positive_usize("max_concurrency").or_else(|| parse_positive_usize("concurrency"));

    let mut workspace_graphs = table_pairs(&doc, "workspace_graphs");
    workspace_graphs.extend(table_pairs(&doc, "workspaces"));
    let mut ws_keys = table_keys(&doc, "workspace_graphs");
    ws_keys.extend(table_keys(&doc, "workspaces"));
    let agent_keys = table_keys(&doc, "agent_graphs");
    let mut routed = table_string_values(&doc, "workspace_graphs");
    routed.extend(table_string_values(&doc, "workspaces"));
    routed.extend(table_string_values(&doc, "agent_graphs"));
    let routed_graphs: Vec<String> = routed.into_iter().collect();
    let mut instr_keys = table_keys(&doc, "graph_instructions");
    instr_keys.extend(table_keys(&doc, "graphs"));

    Ok(WorkerConfigSummary {
        path,
        exists: true,
        server_url,
        token,
        provider,
        llm_base_url,
        llm_model,
        llm_api_key,
        harness_bin,
        aclp_port,
        aclp_listen_address,
        aclp_token,
        state_dir: state_path,
        idle_flush_ms,
        default_graph,
        allow_dm_in_groups,
        workspace_routes: ws_keys.len(),
        workspace_graphs,
        agent_routes: agent_keys.len(),
        routed_graphs,
        graph_instructions: instr_keys.len(),
        max_concurrency,
    })
}

fn read_turns(path: &Path, pick: fn(&Value) -> bool) -> (BTreeSet<String>, usize) {
    let Ok(raw) = std::fs::read(path) else {
        return (BTreeSet::new(), 0);
    };
    let raw = String::from_utf8_lossy(&raw);
    let mut sessions = BTreeSet::new();
    let mut turns = 0usize;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if !pick(&val) {
            continue;
        }
        turns += 1;
        if let Some(session) = val.get("session").and_then(Value::as_str)
            && !session.trim().is_empty()
        {
            sessions.insert(session.to_owned());
        }
    }
    (sessions, turns)
}

#[must_use]
pub fn inspect_spool(state_dir: &Path) -> SpoolStats {
    spool_stats(state_dir, |_| true)
}

fn spool_stats(state_dir: &Path, pick: fn(&Value) -> bool) -> SpoolStats {
    let (waiting, spool_turns) = read_turns(&state_dir.join("spool.jsonl"), pick);
    let (failed, failed_turns) = read_turns(&state_dir.join("failed.jsonl"), pick);
    SpoolStats {
        spool_sessions: waiting.len(),
        spool_turns,
        failed_sessions: failed.len(),
        failed_turns,
    }
}

pub async fn probe_worker_healthz(
    endpoint: &str,
    aclp_token: Option<&str>,
) -> Result<WorkerHealth, String> {
    probe_worker_healthz_timeout(endpoint, aclp_token, HEALTH_TIMEOUT).await
}

pub(crate) async fn probe_worker_healthz_timeout(
    endpoint: &str,
    aclp_token: Option<&str>,
    timeout: Duration,
) -> Result<WorkerHealth, String> {
    let http = client()?;
    let url = format!("{}/healthz", endpoint.trim_end_matches('/'));
    let mut req = http.get(&url).timeout(timeout);
    if let Some(tok) = aclp_token.filter(|t| !t.trim().is_empty()) {
        req = req.bearer_auth(tok);
    }
    let res = req.send().await.map_err(|e| failure_text(&e))?;
    let status = res.status().as_u16();
    let body = res.text().await.unwrap_or_default();
    if status != 200 {
        return Err(format!("HTTP {status}: {}", body.trim()));
    }
    let parsed: WorkerHealth =
        serde_json::from_str(&body).map_err(|e| format!("invalid /healthz JSON: {e}"))?;
    if !parsed.ok {
        return Err("worker reported ok=false".to_owned());
    }
    Ok(parsed)
}

async fn probe_worker_readyz(endpoint: &str, aclp_token: Option<&str>) -> Result<(), String> {
    let http = client()?;
    let url = format!("{}/readyz", endpoint.trim_end_matches('/'));
    let mut req = http.get(&url).timeout(HEALTH_TIMEOUT);
    if let Some(tok) = aclp_token.filter(|t| !t.trim().is_empty()) {
        req = req.bearer_auth(tok);
    }
    let res = req.send().await.map_err(|e| failure_text(&e))?;
    let status = res.status().as_u16();
    let body = res.text().await.unwrap_or_default();
    if status == 200 {
        let ok = serde_json::from_str::<Value>(&body)
            .ok()
            .and_then(|v| v.get("ok").and_then(Value::as_bool))
            .unwrap_or(true);
        if ok {
            return Ok(());
        }
    }
    let detail = serde_json::from_str::<Value>(&body)
        .ok()
        .and_then(|v| v.get("error").and_then(Value::as_str).map(str::to_owned))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| body.trim().to_owned());
    Err(if detail.is_empty() {
        format!("HTTP {status}")
    } else {
        format!("HTTP {status}: {detail}")
    })
}

async fn probe_server_healthz(server_url: &str, token: &Bearer) -> Result<(), String> {
    let http = client()?;
    let base = server_url.trim_end_matches('/');
    let paths: &[&str] = if token.is_some() {
        &["/v1/health", "/healthz"]
    } else {
        &["/healthz", "/v1/health"]
    };
    let mut last_err = String::new();
    for path in paths {
        let url = format!("{base}{path}");
        match token.send(http.get(&url).timeout(CHECK_TIMEOUT)).await {
            Ok(res) => {
                let status = res.status().as_u16();
                if status == 200 {
                    return Ok(());
                }
                last_err = format!("HTTP {status}");
                if status != 404 {
                    return Err(last_err);
                }
            }
            Err(e) => return Err(e),
        }
    }
    Err(last_err)
}

fn failed_recalls(health: &WorkerHealth) -> Option<u64> {
    health.recall_failures.filter(|n| *n > 0)
}

fn start_hint(cfg: &WorkerConfigSummary, home: &str) -> &'static str {
    if is_cloud_target(Some(Path::new(home)), &cfg.server_url, &cfg.token) {
        "start the worker with `superaligned start`, or open the Superaligned desktop app"
    } else {
        "start the worker with `superaligned start` or `superaligned-worker`"
    }
}

pub(crate) async fn check_worker_learns_in_cloud(sys: &Sys) -> Result<(), String> {
    let cfg = load_worker_config_summary_for(sys)?;
    let Ok(health) = probe_worker_healthz(&cfg.aclp_endpoint(), cfg.aclp_token.as_deref()).await
    else {
        return Ok(());
    };
    let version = health.version.unwrap_or_else(|| "unknown".to_owned());
    if SemVer::parse(&version).is_ok_and(|v| SemVer::parse(CLOUD_SINCE).is_ok_and(|min| v >= min)) {
        return Ok(());
    }
    Err(format!(
        "the running worker (version {version}) cannot learn through Superaligned Cloud, which needs version {CLOUD_SINCE} or later. Update the Superaligned desktop app, or run `superaligned update` if the worker runs as a service, then try again"
    ))
}

pub(crate) fn resolve_ignored_memories(
    health: Option<&WorkerHealth>,
    state_dir: &Path,
) -> Vec<IgnoredMemory> {
    health
        .and_then(|h| h.ignored_memories.clone())
        .unwrap_or_else(|| {
            load_ignored_memories_offline(state_dir, 10, chrono::Utc::now().timestamp())
        })
}

pub async fn doctor_report(home: &str) -> Vec<String> {
    doctor_report_in(home, &Env::new()).await
}

pub async fn doctor_report_in(home: &str, env: &Env) -> Vec<String> {
    let cfg = match load_worker_config_summary_in(home, env) {
        Ok(c) => c,
        Err(e) => return vec![format!("worker: warning: {e}")],
    };
    if !cfg.exists {
        return vec![format!(
            "worker: no config at {} (run `superaligned config learning` to choose a model for learning)",
            cfg.path.display()
        )];
    }
    let mut out = Vec::new();
    let endpoint = cfg.aclp_endpoint();
    let health = probe_worker_healthz(&endpoint, cfg.aclp_token.as_deref())
        .await
        .ok();
    match &health {
        Some(health) => {
            let ver = health
                .version
                .as_deref()
                .map(|v| format!(" v{v}"))
                .unwrap_or_default();
            out.push(format!(
                "worker: healthy{ver} at {endpoint} (provider: {})",
                cfg.provider_display()
            ));
            if let Some(v) = health.version.as_deref() {
                out.extend(diagnostics::version_mismatch_warning(
                    v,
                    env!("CARGO_PKG_VERSION"),
                ));
            }
        }
        None => {
            out.push(format!(
                "worker: not reachable at {endpoint}/healthz (provider: {}; {})",
                cfg.provider_display(),
                start_hint(&cfg, home)
            ));
        }
    }
    if let Some(n) = health.as_ref().and_then(failed_recalls) {
        out.push(format!(
            "worker: warning: {n} recall(s) failed in the last 24 hours, so the agent got no memory"
        ));
    }
    let sys = Sys {
        home: home.to_owned(),
        cwd: home.to_owned(),
        env: env.clone(),
    };
    let report = learning_report(&cfg, health.as_ref(), &sys).await;
    if report.provider == "passthrough" {
        out.push(format!("worker: {PASSTHROUGH_WARNING}"));
    }
    out.extend(report.lines());
    if let Some(statuses) =
        inspect_routed_graphs(&cfg.server_url, &cfg.token, &cfg.routed_graphs).await
    {
        out.extend(diagnostics::routed_graph_warnings(
            &statuses,
            &cfg.server_url,
            true,
        ));
        out.extend(
            diagnostics::starved_route_warnings(
                &cfg.server_url,
                &cfg.token,
                &cfg.default_graph,
                &cfg.workspace_graphs,
                &statuses,
                true,
            )
            .await,
        );
    }
    let spool_health = inspect_spool_health_for(
        &cfg.state_dir,
        chrono::Utc::now(),
        report.provider == "cloud",
        report.last_learned_at.as_deref(),
    );
    out.extend(diagnostics::spool_warnings(&spool_health, true));
    let log_summary = inspect_worker_log(home, &cfg.state_dir.to_string_lossy());
    if let Some(warn) = diagnostics::worker_log_warning(&log_summary, true) {
        out.push(warn);
    }
    if let Some(warn) = diagnostics::worker_embeddings_warning(&log_summary, true) {
        out.push(warn);
    }
    let ignored = resolve_ignored_memories(health.as_ref(), &cfg.state_dir);
    if let Some(warn) = diagnostics::ignored_memories_warning(&ignored, true) {
        out.push(warn);
    }
    out
}

pub async fn run_worker(
    argv: &[String],
    explicit_config: Option<&str>,
    sys: &Sys,
) -> CommandResult {
    let Some(sub) = argv.first().map(String::as_str) else {
        return CommandResult {
            exit_code: 1,
            out: worker_usage(),
            err: Vec::new(),
        };
    };
    if sub == "--help" || sub == "-h" {
        return CommandResult::ok(worker_usage());
    }
    let rest = &argv[1..];
    match sub {
        "status" => run_status(rest, sys).await,
        "setup" => run_setup(rest, explicit_config, sys).await,
        "check" => run_check(rest, sys).await,
        "logs" => run_logs(rest, sys),
        "retry" => run_retry(rest, sys).await,
        other => {
            let mut err = vec![format!("unknown worker command: {other}")];
            err.extend(worker_usage());
            CommandResult::fail(err)
        }
    }
}

async fn run_status(argv: &[String], sys: &Sys) -> CommandResult {
    if has(argv, "--help") || has(argv, "-h") {
        return CommandResult::ok(worker_status_usage());
    }
    let parsed = match parse_long(argv, &[], &["--json", "--verbose"]) {
        Ok(p) => p,
        Err(e) => {
            let mut err = vec![e];
            err.extend(worker_status_usage());
            return CommandResult::fail(err);
        }
    };
    let as_json = parsed.iter().any(|(k, _)| k == "--json");
    let verbose = parsed.iter().any(|(k, _)| k == "--verbose");
    let cfg = match load_worker_config_summary_for(sys) {
        Ok(c) => c,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let effective = match load_effective_worker_config(&cfg.path, &sys.env) {
        Ok(c) => c,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let endpoint = cfg.aclp_endpoint();
    let health = probe_worker_healthz(&endpoint, cfg.aclp_token.as_deref()).await;
    let ignored_memories = resolve_ignored_memories(health.as_ref().ok(), &cfg.state_dir);
    let spool = inspect_spool(&cfg.state_dir);
    let default_log_path = worker_log_path(&sys.home);
    let log_summary = inspect_worker_log(&sys.home, &cfg.state_dir.to_string_lossy());
    let log_path = log_summary.path.clone().unwrap_or(default_log_path);
    let routed_graphs =
        inspect_routed_graphs(&cfg.server_url, &cfg.token, &cfg.routed_graphs).await;
    let missing_hooks = missing_aclp_hooks(&sys.home, &sys.env);

    let effective_provider = health
        .as_ref()
        .ok()
        .and_then(|h| h.provider.clone())
        .unwrap_or_else(|| cfg.provider.clone());
    let effective_model = health
        .as_ref()
        .ok()
        .and_then(|h| h.model.clone())
        .or_else(|| cfg.llm_model.clone());
    let is_passthrough = effective_provider == "passthrough";

    let live_features = health.as_ref().ok().and_then(|h| h.features.as_ref());
    let live_curator = health.as_ref().ok().and_then(|h| h.curator.as_ref());
    let inject_max_items = live_features
        .and_then(|f| f.inject_max_items)
        .unwrap_or(effective.inject_max_items);
    let inject_max_tokens = live_features
        .and_then(|f| f.inject_max_tokens)
        .unwrap_or(effective.inject_max_tokens);
    let inject_min_score = live_features
        .and_then(|f| f.inject_min_score)
        .unwrap_or(effective.inject_min_score);
    let session_dedup = live_features
        .and_then(|f| f.session_dedup)
        .unwrap_or(effective.session_dedup);
    let mid_turn_injection = live_features
        .and_then(|f| f.mid_turn_injection)
        .unwrap_or(effective.mid_turn_injection);
    let session_instructions = live_features
        .and_then(|f| f.session_instructions)
        .unwrap_or(effective.session_instructions);
    let session_rules = live_features
        .and_then(|f| f.session_rules)
        .unwrap_or(effective.session_rules);
    let strict_workspace = live_features
        .and_then(|f| f.strict_workspace)
        .unwrap_or(effective.strict_workspace);
    let min_relevance = match live_features {
        Some(f) => f.min_relevance,
        None => effective.min_relevance,
    };
    let curator_mode = live_curator
        .and_then(|c| c.mode.clone())
        .or_else(|| live_features.and_then(|f| f.curator.clone()))
        .unwrap_or_else(|| effective.curator.mode.as_str().to_owned());

    if as_json {
        let payload = json!({
            "config_path": cfg.path.display().to_string(),
            "config_exists": cfg.exists,
            "daemon": if health.is_ok() { "running" } else { "not_reachable" },
            "health": health.as_ref().ok(),
            "health_error": health.as_ref().err(),
            "provider": effective_provider,
            "model": effective_model,
            "llm_base_url": cfg.llm_base_url.as_deref().map(crate::commands::config::scrub_url_credentials),
            "llm_model": effective_model,
            "api_key_set": cfg.llm_api_key.is_some(),
            "harness_bin": cfg.harness_bin,
            "passthrough_warning": is_passthrough,
            "server_url": cfg.server_url,
            "aclp_endpoint": endpoint,
            "default_graph": cfg.default_graph,
            "allow_dm_in_groups": cfg.allow_dm_in_groups,
            "features": {
                "curator": curator_mode,
                "mid_turn_injection": mid_turn_injection,
                "session_instructions": session_instructions,
                "session_rules": session_rules,
                "session_dedup": session_dedup,
                "strict_workspace": strict_workspace,
                "min_relevance": min_relevance,
                "inject_max_items": inject_max_items,
                "inject_max_tokens": inject_max_tokens,
                "inject_min_score": inject_min_score,
            },
            "curator": {
                "mode": curator_mode,
                "model": effective.curator.model,
                "base_url": effective.curator.base_url,
                "api_key_set": effective.curator.api_key_set,
                "metrics": live_curator,
            },
            "workspace_routes": cfg.workspace_routes,
            "agent_routes": cfg.agent_routes,
            "graph_instructions": cfg.graph_instructions,
            "state_dir": cfg.state_dir.display().to_string(),
            "spool_sessions": spool.spool_sessions,
            "spool_turns": spool.spool_turns,
            "failed_sessions": spool.failed_sessions,
            "failed_turns": spool.failed_turns,
            "recall_failures": health.as_ref().ok().and_then(|h| h.recall_failures),
            "ignored_memories": ignored_memories,
            "log_path": log_path,
            "routed_graphs": routed_graphs.as_deref().unwrap_or(&[]),
            "log_errors": log_summary.error_count,
            "last_log_error": log_summary.last_error,
            "missing_aclp_hooks": missing_hooks,
        });
        let rendered = serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".to_owned());
        return CommandResult::ok(vec![rendered]);
    }

    let mut out = Vec::new();
    let cfg_state = if cfg.exists { "present" } else { "missing" };
    out.push(format!("config: {} ({cfg_state})", cfg.path.display()));
    match &health {
        Ok(h) => {
            let ver = h
                .version
                .as_deref()
                .map(|v| format!(" (version {v})"))
                .unwrap_or_default();
            out.push(format!("worker: running{ver}"));
        }
        Err(_) => {
            out.push(format!("worker: not reachable ({endpoint}/healthz)"));
        }
    }
    let provider_line = match &effective_model {
        Some(m) if !m.is_empty() => format!("provider: {effective_provider} (model: {m})"),
        _ => format!("provider: {effective_provider}"),
    };
    out.push(provider_line);
    if is_passthrough {
        out.push(PASSTHROUGH_WARNING.to_owned());
    }
    out.push(format!("server: {}", cfg.server_url));
    out.push(format!("listens for agents on: {endpoint}"));
    out.push(format!("default graph: {}", cfg.default_graph));
    out.push(format!(
        "added to sessions: max {inject_max_items} memories, max {inject_max_tokens} tokens, no-repeats: {}, during-work: {}, session-instructions: {}, session-rules: {}, this-project-only: {}, match-strength: {}",
        on_off(session_dedup),
        on_off(mid_turn_injection),
        on_off(session_instructions),
        on_off(session_rules),
        on_off(strict_workspace),
        format_min_relevance(min_relevance),
    ));
    let curator_model_suffix = if curator_mode == "async" {
        effective
            .curator
            .model
            .as_deref()
            .filter(|m| !m.is_empty())
            .map(|m| format!(" (model: {m})"))
            .unwrap_or_default()
    } else {
        String::new()
    };
    let curator_line = match live_curator {
        Some(m) if curator_mode == "async" || m.runs > 0 => {
            let mut line = format!(
                "helper model: {curator_mode}{curator_model_suffix} - runs: {}, queued: {}, delivered: {}, dropped as unproven: {}, errors: {}",
                m.runs, m.queued, m.delivered, m.dropped_ungrounded, m.errors
            );
            if m.timeouts > 0 {
                line.push_str(&format!(", timeouts: {}", m.timeouts));
            }
            line
        }
        _ => format!("helper model: {curator_mode}{curator_model_suffix}"),
    };
    out.push(curator_line);
    out.push(format!(
        "graphs by project: {}, by agent: {}",
        cfg.workspace_routes, cfg.agent_routes
    ));
    out.push(format!(
        "waiting: {} session(s), {} turn(s)",
        spool.spool_sessions, spool.spool_turns
    ));
    let mut failed_line = format!(
        "failed: {} failed turn(s) across {} session(s)",
        spool.failed_turns, spool.failed_sessions
    );
    if spool.failed_turns > 0 {
        failed_line.push_str(" (run `superaligned doctor --retry`)");
    }
    out.push(failed_line);
    if let Some(n) = health.as_ref().ok().and_then(failed_recalls) {
        out.push(format!(
            "failed recalls: {n} in the last 24 hours, so the agent got no memory"
        ));
    }
    if let Some(ref statuses) = routed_graphs {
        for item in statuses {
            if let RoutedGraphState::Active {
                nodes,
                edges,
                revision,
            } = item.state
            {
                out.push(format!(
                    "routed graph '{}': {nodes} node(s), {edges} edge(s) (rev {revision})",
                    item.graph
                ));
            }
        }
        out.extend(diagnostics::routed_graph_warnings(
            statuses,
            &cfg.server_url,
            false,
        ));
    }
    if let Some(warn) = diagnostics::worker_log_warning(&log_summary, false) {
        out.push(warn);
    }
    if verbose && !ignored_memories.is_empty() {
        out.push("ignored memories:".to_owned());
        out.extend(diagnostics::format_ignored_memories(
            &ignored_memories,
            "  ",
        ));
    } else if let Some(warn) = diagnostics::ignored_memories_warning(&ignored_memories, false) {
        out.push(warn);
    }
    for h in &missing_hooks {
        out.push(format!(
            "warning: {h} has the tools but no hooks (run: superaligned connect {h})"
        ));
    }
    CommandResult::ok(out)
}

#[derive(Default)]
struct SetupArgs {
    provider: Option<String>,
    llm_base_url: Option<String>,
    llm_model: Option<String>,
    llm_api_key: Option<String>,
    default_graph: Option<String>,
    allow_dm_in_groups: Option<bool>,
    curator_mode: Option<String>,
    curator_base_url: Option<String>,
    curator_model: Option<String>,
    curator_api_key: Option<String>,
    curator_timeout_ms: Option<u64>,
    inject_max_items: Option<usize>,
    inject_max_tokens: Option<usize>,
    min_relevance: Option<f64>,
    mid_turn_injection: Option<bool>,
    session_instructions: Option<bool>,
    session_rules: Option<bool>,
    session_dedup: Option<bool>,
    strict_workspace: Option<bool>,
}

impl SetupArgs {
    fn is_empty(&self) -> bool {
        self.provider.is_none()
            && self.llm_base_url.is_none()
            && self.llm_model.is_none()
            && self.llm_api_key.is_none()
            && self.default_graph.is_none()
            && self.allow_dm_in_groups.is_none()
            && self.curator_mode.is_none()
            && self.curator_base_url.is_none()
            && self.curator_model.is_none()
            && self.curator_api_key.is_none()
            && self.curator_timeout_ms.is_none()
            && self.inject_max_items.is_none()
            && self.inject_max_tokens.is_none()
            && self.min_relevance.is_none()
            && self.mid_turn_injection.is_none()
            && self.session_instructions.is_none()
            && self.session_rules.is_none()
            && self.session_dedup.is_none()
            && self.strict_workspace.is_none()
    }
}

fn parse_optional_bool_flag(
    name: &str,
    tok: &str,
    eq: Option<usize>,
    argv: &[String],
    idx: &mut usize,
) -> Result<bool, String> {
    if let Some(eq_idx) = eq {
        return parse_bool_value(name, &tok[eq_idx + 1..]);
    }
    if let Some(next) = argv.get(*idx)
        && matches!(
            next.trim().to_ascii_lowercase().as_str(),
            "true" | "false" | "1" | "0" | "yes" | "no" | "on" | "off"
        )
    {
        *idx += 1;
        return parse_bool_value(name, next);
    }
    Ok(true)
}

fn current_name(name: &str) -> &str {
    match name {
        "--curator" => "--helper-model",
        "--curator-base-url" => "--helper-model-base-url",
        "--curator-model" => "--helper-model-name",
        "--curator-api-key" => "--helper-model-api-key",
        "--curator-timeout-ms" => "--helper-model-timeout-ms",
        "--strict-workspace" => "--this-project-only",
        "--mid-turn-injection" => "--during-work",
        "--session-dedup" => "--no-repeats",
        "--min-relevance" => "--match-strength",
        other => other,
    }
}

fn parse_setup_args(argv: &[String]) -> Result<SetupArgs, String> {
    let mut out = SetupArgs::default();
    let mut i = 0;
    while i < argv.len() {
        let tok = argv[i].as_str();
        i += 1;
        if !tok.starts_with("--") {
            return Err(format!("unexpected argument: {tok}"));
        }
        let eq = tok.find('=');
        let name = current_name(eq.map_or(tok, |idx| &tok[..idx]));
        match name {
            "--allow-dm-in-groups" => {
                out.allow_dm_in_groups =
                    Some(parse_optional_bool_flag(name, tok, eq, argv, &mut i)?);
                continue;
            }
            "--during-work" => {
                out.mid_turn_injection =
                    Some(parse_optional_bool_flag(name, tok, eq, argv, &mut i)?);
                continue;
            }
            "--session-instructions" => {
                out.session_instructions =
                    Some(parse_optional_bool_flag(name, tok, eq, argv, &mut i)?);
                continue;
            }
            "--session-rules" => {
                out.session_rules = Some(parse_optional_bool_flag(name, tok, eq, argv, &mut i)?);
                continue;
            }
            "--no-repeats" => {
                out.session_dedup = Some(parse_optional_bool_flag(name, tok, eq, argv, &mut i)?);
                continue;
            }
            "--this-project-only" => {
                out.strict_workspace = Some(parse_optional_bool_flag(name, tok, eq, argv, &mut i)?);
                continue;
            }
            _ => {}
        }
        if !matches!(
            name,
            "--provider"
                | "--llm-base-url"
                | "--llm-model"
                | "--llm-api-key"
                | "--default-graph"
                | "--helper-model"
                | "--helper-model-base-url"
                | "--helper-model-name"
                | "--helper-model-api-key"
                | "--helper-model-timeout-ms"
                | "--inject-max-items"
                | "--inject-max-tokens"
                | "--match-strength"
        ) {
            return Err(format!("unknown flag: {name}"));
        }
        let val = match eq {
            Some(idx) => Some(tok[idx + 1..].to_owned()),
            None => match argv.get(i) {
                Some(n) if !n.starts_with("--") => {
                    i += 1;
                    Some(n.clone())
                }
                _ => None,
            },
        };
        let Some(v) = val.filter(|s| !s.trim().is_empty()) else {
            return Err(format!("{name} requires a value"));
        };
        match name {
            "--provider" => out.provider = Some(v),
            "--llm-base-url" => out.llm_base_url = Some(v),
            "--llm-model" => out.llm_model = Some(v),
            "--llm-api-key" => out.llm_api_key = Some(v),
            "--default-graph" => out.default_graph = Some(v),
            "--helper-model" => {
                let mode = parse_curator_mode(name, &v)?;
                out.curator_mode = Some(mode.as_str().to_owned());
            }
            "--helper-model-base-url" => {
                out.curator_base_url = Some(validate_curator_base_url(&v)?);
            }
            "--helper-model-name" => out.curator_model = Some(v.trim().to_owned()),
            "--helper-model-api-key" => out.curator_api_key = Some(v.trim().to_owned()),
            "--helper-model-timeout-ms" => {
                out.curator_timeout_ms = Some(parse_positive_u64(name, &v)?);
            }
            "--inject-max-items" => {
                out.inject_max_items = Some(parse_positive_usize(name, &v)?);
            }
            "--inject-max-tokens" => {
                out.inject_max_tokens = Some(parse_positive_usize(name, &v)?);
            }
            "--match-strength" => {
                out.min_relevance = Some(parse_min_relevance(name, &v)?);
            }
            _ => {}
        }
    }
    Ok(out)
}

fn resolved_listen_port(explicit_config: Option<&str>, sys: &Sys) -> u16 {
    if let Some(p) = explicit_config {
        return listen_port_from_config(Path::new(p));
    }
    read_config_path(&[], &sys.cwd, &sys.home)
        .ok()
        .map(|p| listen_port_from_config(Path::new(&p)))
        .unwrap_or(DEFAULT_LISTEN_PORT)
}

pub(crate) async fn run_setup(
    argv: &[String],
    explicit_config: Option<&str>,
    sys: &Sys,
) -> CommandResult {
    if has(argv, "--help") || has(argv, "-h") {
        return CommandResult::ok(worker_setup_usage());
    }
    let args = match parse_setup_args(argv) {
        Ok(a) => a,
        Err(e) => {
            let mut err = vec![e];
            err.extend(worker_setup_usage());
            return CommandResult::fail(err);
        }
    };
    let provider_choice = if args.is_empty() {
        if !is_interactive(&sys.env) {
            let mut err = vec![
                "config learning needs a terminal or explicit flags (e.g. --provider openai --llm-base-url <url> --llm-model <model>)"
                    .to_owned(),
            ];
            err.extend(worker_setup_usage());
            return CommandResult::fail(err);
        }
        match choose_worker_provider(sys).await {
            Ok(choice) => Some(choice),
            Err(res) => return res,
        }
    } else {
        match WorkerProviderChoice::from_flags(
            args.provider.as_deref(),
            args.llm_base_url.as_deref(),
            args.llm_model.as_deref(),
            args.llm_api_key.as_deref(),
        ) {
            Ok(choice) => choice,
            Err(e) => {
                let mut err = vec![e];
                err.extend(worker_setup_usage());
                return CommandResult::fail(err);
            }
        }
    };
    let cloud = crate::cloud::active(&sys.home)
        .filter(|_| provider_choice == Some(WorkerProviderChoice::Cloud));
    if provider_choice == Some(WorkerProviderChoice::Cloud) && cloud.is_none() {
        return CommandResult::fail(vec![LEARNING_NEEDS_CLOUD.to_owned()]);
    }
    if cloud.is_some()
        && let Err(e) = check_worker_learns_in_cloud(sys).await
    {
        return CommandResult::fail(vec![e]);
    }
    let port = resolved_listen_port(explicit_config, sys);
    let feature_opts = WorkerFeatureOptions {
        inject_max_items: args.inject_max_items,
        inject_max_tokens: args.inject_max_tokens,
        mid_turn_injection: args.mid_turn_injection,
        session_instructions: args.session_instructions,
        session_rules: args.session_rules,
        session_dedup: args.session_dedup,
        strict_workspace: args.strict_workspace,
        min_relevance: args.min_relevance,
        curator_mode: args.curator_mode.clone(),
        curator_base_url: args.curator_base_url.clone(),
        curator_model: args.curator_model.clone(),
        curator_api_key: args.curator_api_key.clone(),
        curator_timeout_ms: args.curator_timeout_ms,
        ..WorkerFeatureOptions::default()
    };
    let (wp, kept) = match write_worker_config_preserving_with_options(
        &sys.home,
        port,
        provider_choice.as_ref(),
        args.llm_model.as_deref(),
        args.default_graph.as_deref(),
        args.allow_dm_in_groups,
        &feature_opts,
    ) {
        Ok(p) => p,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    if let Some(profile) = cloud
        && let Err(e) = set_worker_server_url(&sys.home, &profile.url)
    {
        return CommandResult::fail(vec![e]);
    }

    let wrote = if cfg!(unix) {
        format!("wrote {wp} (mode 600)")
    } else {
        format!("wrote {wp}")
    };
    let mut out = vec![wrote];
    out.extend(kept);
    if let Some(ref choice) = provider_choice {
        match choice {
            WorkerProviderChoice::OpenAi {
                base_url, model, ..
            } => out.push(format!("provider: openai ({base_url}, model: {model})")),
            WorkerProviderChoice::Anthropic {
                base_url, model, ..
            } => out.push(format!("provider: anthropic ({base_url}, model: {model})")),
            WorkerProviderChoice::Harness(name) => {
                if let Some(m) = args.llm_model.as_deref() {
                    out.push(format!("provider: {name} (model: {m})"));
                } else {
                    out.push(format!("provider: {name}"));
                }
                if !args.is_empty() {
                    out.extend(signed_out_hint(name, sys));
                }
            }
            WorkerProviderChoice::Cloud => {
                out.push("provider: cloud".to_owned());
                if !args.is_empty() {
                    out.push(CLOUD_LEARNING.to_owned());
                }
                out.extend(cloud_not_ready(sys).await);
            }
            WorkerProviderChoice::Passthrough => {
                out.push("provider: passthrough".to_owned());
                out.push(PASSTHROUGH_WARNING.to_owned());
            }
        }
    }
    if let Some(ref graph) = args.default_graph {
        out.push(format!("default graph: {graph}"));
    }
    if let Some(allow) = args.allow_dm_in_groups {
        out.push(format!("allow_dm_in_groups: {allow}"));
    }
    if let Some(n) = args.inject_max_items {
        out.push(format!("inject_max_items: {n}"));
    }
    if let Some(n) = args.inject_max_tokens {
        out.push(format!("inject_max_tokens: {n}"));
    }
    if let Some(v) = args.min_relevance {
        out.push(format!("min_relevance: {v}"));
    }
    if let Some(v) = args.mid_turn_injection {
        out.push(format!("mid_turn_injection: {v}"));
    }
    if let Some(v) = args.session_instructions {
        out.push(format!("session_instructions: {v}"));
    }
    if let Some(v) = args.session_rules {
        out.push(format!("session_rules: {v}"));
    }
    if let Some(v) = args.session_dedup {
        out.push(format!("session_dedup: {v}"));
    }
    if let Some(v) = args.strict_workspace {
        out.push(format!("strict_workspace: {v}"));
    }
    if let Some(ref mode) = args.curator_mode {
        out.push(format!("curator.mode: {mode}"));
    }
    if let Some(ref url) = args.curator_base_url {
        out.push(format!("curator.base_url: {url}"));
    }
    if let Some(ref model) = args.curator_model {
        out.push(format!("curator.model: {model}"));
    }
    if args.curator_api_key.is_some() {
        out.push("curator.api_key: (set)".to_owned());
    }
    if let Some(ms) = args.curator_timeout_ms {
        out.push(format!("curator.timeout_ms: {ms}"));
    }
    out.push("next: run `superaligned start --again` to apply changes".to_owned());
    CommandResult::ok(out)
}

pub(crate) async fn cloud_not_ready(sys: &Sys) -> Vec<String> {
    let Ok(cfg) = load_worker_config_summary_for(sys) else {
        return Vec::new();
    };
    if cfg.provider != "cloud" {
        return Vec::new();
    }
    cloud_state(&cfg, sys)
        .await
        .1
        .map_or_else(Vec::new, |(problem, fix)| {
            vec![
                format!("learning: not ready, {problem}"),
                format!("  fix: {fix}"),
                format!("  {UNTIL_FIXED}"),
            ]
        })
}

async fn check_provider_directly(
    cfg: &WorkerConfigSummary,
    sys: &Sys,
    out: &mut Vec<String>,
    err: &mut Vec<String>,
) {
    match cfg.provider.as_str() {
        "passthrough" => {
            out.push(PASSTHROUGH_WARNING.to_owned());
        }
        "cloud" => match cloud_state(cfg, sys).await.1 {
            None => out.push(format!(
                "provider: cloud learning is on at {}",
                cfg.server_url
            )),
            Some((problem, fix)) => err.push(format!("provider: {problem}; {fix}")),
        },
        "openai" => {
            let Some(ref base) = cfg.llm_base_url else {
                err.push("provider: openai requires llm_base_url in worker.toml".to_owned());
                return;
            };
            let Some(ref model) = cfg.llm_model else {
                err.push("provider: openai requires llm_model in worker.toml".to_owned());
                return;
            };
            let url = format!("{}/models", base.trim_end_matches('/'));
            let Ok(http) = client() else {
                err.push("provider: failed to build HTTP client".to_owned());
                return;
            };
            let mut req = http.get(&url).timeout(CHECK_TIMEOUT);
            if let Some(ref key) = cfg.llm_api_key {
                req = req.bearer_auth(key);
            }
            match req.send().await {
                Ok(res) if res.status().is_success() => {
                    out.push(format!(
                        "provider: openai reachable at {base} (model: {model})"
                    ));
                }
                Ok(res) if matches!(res.status().as_u16(), 403..=405) => {
                    let models_status = res.status().as_u16();
                    let chat_url = format!("{}/chat/completions", base.trim_end_matches('/'));
                    let mut chat_req = http.post(&chat_url).timeout(CHECK_TIMEOUT).json(&json!({
                        "model": model,
                        "max_tokens": 1,
                        "messages": [{ "role": "user", "content": "ping" }]
                    }));
                    if let Some(ref key) = cfg.llm_api_key {
                        chat_req = chat_req.bearer_auth(key);
                    }
                    match chat_req.send().await {
                        Ok(chat_res)
                            if chat_res.status().is_success()
                                || matches!(chat_res.status().as_u16(), 400 | 422) =>
                        {
                            out.push(format!(
                                "provider: openai reachable at {base} (model: {model})"
                            ));
                        }
                        Ok(chat_res) => {
                            err.push(format!(
                                "provider: {url} returned HTTP {models_status}; {chat_url} returned HTTP {}",
                                chat_res.status().as_u16()
                            ));
                        }
                        Err(e) => {
                            err.push(format!(
                                "provider: openai endpoint {base} unreachable: {}",
                                failure_text(&e)
                            ));
                        }
                    }
                }
                Ok(res) => {
                    err.push(format!(
                        "provider: {url} returned HTTP {}",
                        res.status().as_u16()
                    ));
                }
                Err(e) => {
                    err.push(format!(
                        "provider: openai endpoint {base} unreachable: {}",
                        failure_text(&e)
                    ));
                }
            }
        }
        "anthropic" => {
            let base = cfg.llm_base_url.as_deref().unwrap_or(ANTHROPIC_BASE_URL);
            let model = cfg.llm_model.as_deref().unwrap_or(ANTHROPIC_DEFAULT_MODEL);
            let trimmed = base.trim_end_matches('/');
            let models_url = if trimmed.ends_with("/v1") {
                format!("{trimmed}/models")
            } else {
                format!("{trimmed}/v1/models")
            };
            let Ok(http) = client() else {
                err.push("provider: failed to build HTTP client".to_owned());
                return;
            };
            let mut req = http
                .get(&models_url)
                .header("anthropic-version", "2023-06-01")
                .timeout(CHECK_TIMEOUT);
            if let Some(ref key) = cfg.llm_api_key {
                req = req.header("x-api-key", key);
            }
            match req.send().await {
                Ok(res) if res.status().is_success() => {
                    out.push(format!(
                        "provider: anthropic reachable at {base} (model: {model})"
                    ));
                }
                Ok(res) if matches!(res.status().as_u16(), 403..=405) => {
                    let models_status = res.status().as_u16();
                    let msg_url = if trimmed.ends_with("/v1/messages") {
                        trimmed.to_owned()
                    } else if trimmed.ends_with("/v1") {
                        format!("{trimmed}/messages")
                    } else {
                        format!("{trimmed}/v1/messages")
                    };
                    let mut msg_req = http
                        .post(&msg_url)
                        .header("anthropic-version", "2023-06-01")
                        .timeout(CHECK_TIMEOUT)
                        .json(&json!({
                            "model": model,
                            "max_tokens": 1,
                            "messages": [{ "role": "user", "content": "ping" }]
                        }));
                    if let Some(ref key) = cfg.llm_api_key {
                        msg_req = msg_req.header("x-api-key", key);
                    }
                    match msg_req.send().await {
                        Ok(msg_res)
                            if msg_res.status().is_success()
                                || matches!(msg_res.status().as_u16(), 400 | 422) =>
                        {
                            out.push(format!(
                                "provider: anthropic reachable at {base} (model: {model})"
                            ));
                        }
                        Ok(msg_res) => {
                            err.push(format!(
                                "provider: {models_url} returned HTTP {models_status}; {msg_url} returned HTTP {}",
                                msg_res.status().as_u16()
                            ));
                        }
                        Err(e) => {
                            err.push(format!(
                                "provider: anthropic endpoint {base} unreachable: {}",
                                failure_text(&e)
                            ));
                        }
                    }
                }
                Ok(res) => {
                    err.push(format!(
                        "provider: {models_url} returned HTTP {}",
                        res.status().as_u16()
                    ));
                }
                Err(e) => {
                    err.push(format!(
                        "provider: anthropic endpoint {base} unreachable: {}",
                        failure_text(&e)
                    ));
                }
            }
        }
        other => match parse_worker_harness_provider(other) {
            Some((canonical, default_bin)) => {
                let bin = cfg.harness_bin.as_deref().unwrap_or(default_bin);
                let search_path = platform::cli_search_path(&sys.home, &sys.env);
                let found = if Path::new(bin).is_absolute() {
                    platform::is_executable(Path::new(bin)).then(|| PathBuf::from(bin))
                } else {
                    platform::find_bin(bin, &search_path)
                };
                match found {
                    Some(p) => out.push(format!(
                        "provider: {canonical} CLI found at {}",
                        p.display()
                    )),
                    None => err.push(format!(
                        "provider: {canonical} binary {bin:?} not found on PATH"
                    )),
                }
            }
            None => {
                err.push(format!(
                    "provider: unknown provider {other:?} in worker.toml"
                ));
            }
        },
    }
}

fn format_worker_check_failure(
    status: std::process::ExitStatus,
    stderr: &[u8],
    stdout: &[u8],
) -> String {
    let raw_err = String::from_utf8_lossy(stderr);
    let trimmed_err = raw_err.trim();
    let detail = trimmed_err
        .strip_prefix("failed:")
        .map_or(trimmed_err, str::trim);
    if !detail.is_empty() {
        return format!("superaligned-worker check failed: {detail}");
    }
    let raw_out = String::from_utf8_lossy(stdout);
    let fallback = raw_out.trim();
    if !fallback.is_empty() {
        return format!("superaligned-worker check failed: {fallback}");
    }
    format!("superaligned-worker check failed: exited with {status}")
}

fn validate_worker_summary_config(cfg: &WorkerConfigSummary, err: &mut Vec<String>) -> bool {
    let mut cfg_ok = true;
    if url::Url::parse(&cfg.server_url).is_err() {
        err.push(format!("config: invalid server_url {:?}", cfg.server_url));
        cfg_ok = false;
    }
    if GraphName::parse(&cfg.default_graph).is_none() {
        err.push(format!(
            "config: invalid default_graph {:?}",
            cfg.default_graph
        ));
        cfg_ok = false;
    }
    if cfg.provider == "openai" {
        match cfg.llm_base_url.as_deref() {
            Some(u) => {
                if let Err(e) = validate_llm_base_url(u) {
                    err.push(format!("config: {e}"));
                    cfg_ok = false;
                }
            }
            None => {
                err.push("config: provider openai requires llm_base_url".to_owned());
                cfg_ok = false;
            }
        }
        if cfg.llm_model.is_none() {
            err.push("config: provider openai requires llm_model".to_owned());
            cfg_ok = false;
        }
    } else if cfg.provider == "anthropic" {
        if let Some(u) = cfg.llm_base_url.as_deref()
            && let Err(e) = validate_llm_base_url(u)
        {
            err.push(format!("config: {e}"));
            cfg_ok = false;
        }
    } else if !matches!(cfg.provider.as_str(), "passthrough" | "cloud")
        && parse_worker_harness_provider(&cfg.provider).is_none()
    {
        err.push(format!("config: unknown provider {:?}", cfg.provider));
        cfg_ok = false;
    }
    cfg_ok
}

fn is_configured(cfg: &WorkerConfigSummary, sys: &Sys) -> bool {
    cfg.exists
        || env_trimmed(&sys.env, "SUPERALIGNED_PROVIDER").is_some()
        || (cfg.llm_base_url.is_some() && cfg.llm_model.is_some())
}

async fn check_provider(
    cfg: &WorkerConfigSummary,
    sys: &Sys,
    out: &mut Vec<String>,
    err: &mut Vec<String>,
) {
    let search_path = platform::cli_search_path(&sys.home, &sys.env);
    let worker_bin = find_worker_binary(&hook_binary_path(), &search_path);
    if let Some(bin) = worker_bin
        && is_configured(cfg, sys)
    {
        let mut cmd = platform::tokio_command(&bin);
        if cfg.exists {
            cmd.args(["--check", "--config", &cfg.path.to_string_lossy()]);
        } else {
            cmd.arg("--check");
        }
        cmd.envs(&sys.env);
        match cmd.output().await {
            Ok(output) if output.status.success() => {
                let stdout = String::from_utf8_lossy(&output.stdout);
                for line in stdout.lines().map(str::trim).filter(|l| !l.is_empty()) {
                    out.push(format!("superaligned-worker check: {line}"));
                }
            }
            Ok(output) => {
                err.push(format_worker_check_failure(
                    output.status,
                    &output.stderr,
                    &output.stdout,
                ));
            }
            Err(e) => err.push(format!("failed to run {bin}: {e}")),
        }
    } else {
        check_provider_directly(cfg, sys, out, err).await;
    }
}

pub(crate) async fn provider_report(sys: &Sys) -> (Vec<String>, Vec<String>) {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    if let Ok(cfg) = load_worker_config_summary_for(sys)
        && is_configured(&cfg, sys)
    {
        check_provider(&cfg, sys, &mut out, &mut err).await;
    }
    (out, err)
}

async fn run_check(argv: &[String], sys: &Sys) -> CommandResult {
    if has(argv, "--help") || has(argv, "-h") {
        return CommandResult::ok(worker_check_usage());
    }
    if let Err(e) = parse_long(argv, &[], &[]) {
        let mut err = vec![e];
        err.extend(worker_check_usage());
        return CommandResult::fail(err);
    }

    let mut out = Vec::new();
    let mut err = Vec::new();
    let cfg = match load_worker_config_summary_for(sys) {
        Ok(c) => c,
        Err(e) => return CommandResult::fail(vec![e]),
    };

    if !is_configured(&cfg, sys) {
        err.push(format!(
            "config: missing {}; run `superaligned config learning`",
            cfg.path.display()
        ));
    } else if validate_worker_summary_config(&cfg, &mut err) {
        if cfg.exists {
            out.push(format!(
                "config: valid ({}, provider: {})",
                cfg.path.display(),
                cfg.provider_display()
            ));
        } else {
            out.push(format!(
                "config: valid (env-only, provider: {})",
                cfg.provider_display()
            ));
        }
    }

    match probe_server_healthz(&cfg.server_url, &cfg.token).await {
        Ok(()) => {
            out.push(format!("server: reachable ({})", cfg.server_url));
            if let Some(statuses) =
                inspect_routed_graphs(&cfg.server_url, &cfg.token, &cfg.routed_graphs).await
            {
                out.extend(
                    diagnostics::starved_route_warnings(
                        &cfg.server_url,
                        &cfg.token,
                        &cfg.default_graph,
                        &cfg.workspace_graphs,
                        &statuses,
                        false,
                    )
                    .await,
                );
            }
        }
        Err(e) => err.push(format!("server: unreachable ({}): {e}", cfg.server_url)),
    }

    let endpoint = cfg.aclp_endpoint();
    match probe_worker_healthz(&endpoint, cfg.aclp_token.as_deref()).await {
        Ok(h) => {
            let ver = h
                .version
                .as_deref()
                .map(|v| format!(" v{v}"))
                .unwrap_or_default();
            out.push(format!("worker healthz: ok{ver} ({endpoint})"));
        }
        Err(e) => err.push(format!("worker healthz: unreachable ({endpoint}): {e}")),
    }

    match probe_worker_readyz(&endpoint, cfg.aclp_token.as_deref()).await {
        Ok(()) => out.push(format!("worker readyz: ready ({endpoint})")),
        Err(e) => err.push(format!("worker readyz: not ready ({endpoint}): {e}")),
    }

    check_provider(&cfg, sys, &mut out, &mut err).await;

    CommandResult {
        exit_code: u32::from(!err.is_empty()),
        out,
        err,
    }
}

pub(crate) fn run_logs(argv: &[String], sys: &Sys) -> CommandResult {
    if has(argv, "--help") || has(argv, "-h") {
        return CommandResult::ok(worker_logs_usage());
    }
    let parsed = match parse_long(argv, &["--lines"], &["--all"]) {
        Ok(p) => p,
        Err(e) => {
            let mut err = vec![e];
            err.extend(worker_logs_usage());
            return CommandResult::fail(err);
        }
    };
    let show_all = parsed.iter().any(|(k, _)| k == "--all");
    let count = match last_of(&parsed, "--lines") {
        None => DEFAULT_LOG_LINES,
        Some(raw) => match raw.parse::<usize>() {
            Ok(n) if n > 0 => n,
            _ => {
                let mut err = vec![format!("--lines requires a positive integer, got {raw:?}")];
                err.extend(worker_logs_usage());
                return CommandResult::fail(err);
            }
        },
    };

    let path = worker_log_path(&sys.home);
    if !Path::new(&path).exists() {
        let mut out = vec![format!("no worker log found at {path}")];
        if cfg!(target_os = "linux") {
            out.push(
                "hint: on systemd systems, check `journalctl --user -u superaligned-worker.service`"
                    .to_owned(),
            );
        }
        return CommandResult::ok(out);
    }
    let raw = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) => return CommandResult::fail(vec![format!("could not read {path}: {e}")]),
    };
    let lines: Vec<String> = raw.lines().map(str::to_owned).collect();
    if lines.is_empty() {
        return CommandResult::ok(vec![format!("worker log is empty ({path})")]);
    }
    if show_all {
        return CommandResult::ok(lines);
    }
    let start = lines.len().saturating_sub(count);
    CommandResult::ok(lines[start..].to_vec())
}

fn line_dedup_key(raw: &str, parsed: &Value) -> String {
    let session = parsed.get("session").and_then(Value::as_str);
    let id = parsed.get("id").and_then(Value::as_str);
    match (session, id) {
        (Some(s), Some(i)) if !s.is_empty() && !i.is_empty() => format!("{s}\u{0}{i}"),
        _ => raw.trim().to_owned(),
    }
}

async fn request_worker_retry(
    endpoint: &str,
    aclp_token: Option<&str>,
) -> Result<Option<Value>, String> {
    let http = client()?;
    let url = format!("{}/retry", endpoint.trim_end_matches('/'));
    let mut req = http.post(&url).timeout(RETRY_TIMEOUT);
    if let Some(tok) = aclp_token.filter(|t| !t.trim().is_empty()) {
        req = req.bearer_auth(tok);
    }
    let res = match req.send().await {
        Ok(res) => res,
        Err(e) if e.is_connect() => return Ok(None),
        Err(e) if e.is_timeout() => {
            return Err(
                "the running worker did not answer in time and may still finish the retry; check `superaligned status` before you try again"
                    .to_owned(),
            );
        }
        Err(e) => return Err(failure_text(&e)),
    };
    let status = res.status().as_u16();
    if status != 200 {
        return Err(format!(
            "the running worker answered HTTP {status}; {RESTART_WORKER} and try again, or stop the worker, run `superaligned doctor --retry` and start it again"
        ));
    }
    let body = res.text().await.map_err(|e| failure_text(&e))?;
    serde_json::from_str(&body)
        .map(Some)
        .map_err(|e| format!("invalid /retry JSON: {e}"))
}

pub(crate) async fn run_retry(argv: &[String], sys: &Sys) -> CommandResult {
    if has(argv, "--help") || has(argv, "-h") {
        return CommandResult::ok(worker_retry_usage());
    }
    if let Err(e) = parse_long(argv, &[], &[]) {
        let mut err = vec![e];
        err.extend(worker_retry_usage());
        return CommandResult::fail(err);
    }

    let cfg = match load_worker_config_summary_for(sys) {
        Ok(c) => c,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let failed_path = cfg.state_dir.join("failed.jsonl");
    let spool_path = cfg.state_dir.join("spool.jsonl");

    if !failed_path.exists() {
        return CommandResult::ok(vec!["no failed turns to retry".to_owned()]);
    }
    let reply = match request_worker_retry(&cfg.aclp_endpoint(), cfg.aclp_token.as_deref()).await {
        Ok(reply) => reply,
        Err(e) => {
            return CommandResult::fail(vec![
                e,
                format!("the failed turns are still in {}", failed_path.display()),
            ]);
        }
    };
    if let Some(res) = reply {
        let count = |k: &str| res.get(k).and_then(Value::as_u64).unwrap_or(0);
        let (turns, sessions, dups) = (count("turns"), count("sessions"), count("duplicates"));
        if turns == 0 && dups == 0 {
            return CommandResult::ok(vec!["no failed turns to retry".to_owned()]);
        }
        let mut out = vec![format!(
            "re-queued {turns} turn(s) across {sessions} session(s) in the running worker"
        )];
        if dups > 0 {
            out.push(format!("skipped {dups} duplicate turn(s)"));
        }
        return CommandResult::ok(out);
    }
    let failed_raw = match std::fs::read_to_string(&failed_path) {
        Ok(text) => text,
        Err(e) => {
            return CommandResult::fail(vec![format!(
                "could not read {}: {e}",
                failed_path.display()
            )]);
        }
    };

    let mut seen_keys = BTreeSet::new();
    if let Ok(spool_raw) = std::fs::read_to_string(&spool_path) {
        for line in spool_raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
                seen_keys.insert(line_dedup_key(trimmed, &val));
            }
        }
    }

    let mut to_requeue = Vec::new();
    let mut sessions = BTreeSet::new();
    let mut skipped_dups = 0usize;
    for line in failed_raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(mut val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let tried = val.as_object_mut().and_then(|o| o.remove("retries"));
        let key = line_dedup_key(trimmed, &val);
        if !seen_keys.insert(key) {
            skipped_dups += 1;
            continue;
        }
        if let Some(session) = val.get("session").and_then(Value::as_str)
            && !session.is_empty()
        {
            sessions.insert(session.to_owned());
        }
        to_requeue.push(tried.map_or_else(|| trimmed.to_owned(), |_| val.to_string()));
    }

    if to_requeue.is_empty() {
        let failed_str = failed_path.to_string_lossy().into_owned();
        if let Err(e) = write_private(&failed_str, "") {
            return CommandResult::fail(vec![format!("could not truncate {failed_str}: {e}")]);
        }
        if skipped_dups > 0 {
            return CommandResult::ok(vec![format!(
                "re-queued 0 turns ({skipped_dups} duplicate turn(s) already present in spool); cleared {}",
                failed_path.display()
            )]);
        }
        return CommandResult::ok(vec!["no failed turns to retry".to_owned()]);
    }

    if let Some(parent) = spool_path.parent()
        && let Err(e) = std::fs::create_dir_all(parent)
    {
        return CommandResult::fail(vec![format!("could not create {}: {e}", parent.display())]);
    }
    let mut file = match crate::platform::private_opts()
        .create(true)
        .append(true)
        .open(&spool_path)
    {
        Ok(f) => f,
        Err(e) => {
            return CommandResult::fail(vec![format!(
                "could not open {}: {e}",
                spool_path.display()
            )]);
        }
    };
    for line in &to_requeue {
        if let Err(e) = writeln!(file, "{line}") {
            return CommandResult::fail(vec![format!(
                "could not append to {}: {e}",
                spool_path.display()
            )]);
        }
    }
    if let Err(e) = file.flush() {
        return CommandResult::fail(vec![format!(
            "could not flush {}: {e}",
            spool_path.display()
        )]);
    }
    let failed_str = failed_path.to_string_lossy().into_owned();
    if let Err(e) = write_private(&failed_str, "") {
        return CommandResult::fail(vec![format!("could not clear {failed_str}: {e}")]);
    }

    let mut out = vec![format!(
        "re-queued {} turn(s) across {} session(s) into {}",
        to_requeue.len(),
        sessions.len(),
        spool_path.display()
    )];
    if skipped_dups > 0 {
        out.push(format!("skipped {skipped_dups} duplicate turn(s)"));
    }
    out.push(format!(
        "hint: {RESTART_WORKER} if the worker is running, so that it tries them again"
    ));
    CommandResult::ok(out)
}

#[cfg(test)]
mod tests;
