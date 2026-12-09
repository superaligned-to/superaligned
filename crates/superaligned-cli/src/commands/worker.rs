use std::collections::BTreeSet;
use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use bfm_engine::core::access::GraphName;
use bfm_engine::core::compat::{Env, env_value, state_dir};
use bfm_engine::service::config::read_config_path;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::process::Command;

use crate::args::{has, last_of, parse_long};
use crate::commands::doctor::harness::missing_aclp_hooks;
use crate::commands::init::{
    DEFAULT_LISTEN_PORT, PASSTHROUGH_WARNING, WorkerProviderChoice, listen_port_from_config,
    parse_worker_harness_provider, validate_llm_base_url, write_worker_config_preserving,
};
use crate::commands::init_wizard::is_interactive;
#[cfg(unix)]
use crate::commands::init_wizard::{detect_worker_cli_harnesses_in, prompt_worker_provider};
use crate::commands::service::find_worker_binary;
use crate::daemon::worker_log_path;
use crate::harness::aclp::{DEFAULT_ACLP_PORT, worker_config_path};
use crate::harness::settings::{read_settings, read_worker_token};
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
const CHECK_TIMEOUT: Duration = Duration::from_secs(3);

mod diagnostics;
pub use diagnostics::{
    RoutedGraphState, RoutedGraphStatus, WorkerLogSummary, inspect_routed_graphs,
    inspect_worker_log,
};

pub fn worker_usage() -> Vec<String> {
    crate::help::for_topic("worker")
}

pub fn worker_status_usage() -> Vec<String> {
    crate::help::for_topic("worker status")
}

pub fn worker_setup_usage() -> Vec<String> {
    crate::help::for_topic("worker setup")
}

pub fn worker_check_usage() -> Vec<String> {
    crate::help::for_topic("worker check")
}

pub fn worker_logs_usage() -> Vec<String> {
    crate::help::for_topic("worker logs")
}

pub fn worker_retry_usage() -> Vec<String> {
    crate::help::for_topic("worker retry")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkerConfigSummary {
    pub path: PathBuf,
    pub exists: bool,
    pub server_url: String,
    pub token: Option<String>,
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
    pub agent_routes: usize,
    pub routed_graphs: Vec<String>,
    pub graph_instructions: usize,
    pub max_concurrency: Option<usize>,
}

impl WorkerConfigSummary {
    #[must_use]
    pub fn aclp_endpoint(&self) -> String {
        let host = match self.aclp_listen_address.trim() {
            "" | "0.0.0.0" => "127.0.0.1",
            "::" | "::0" => "::1",
            other => other,
        };
        if host.contains(':') {
            format!("http://[{host}]:{}", self.aclp_port)
        } else {
            format!("http://{host}:{}", self.aclp_port)
        }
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

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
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

fn str_field(doc: &Value, key: &str) -> Option<String> {
    doc.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn table_keys(doc: &Value, key: &str) -> BTreeSet<String> {
    doc.get(key)
        .and_then(Value::as_object)
        .map(|m| m.keys().cloned().collect())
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

fn env_trimmed(env: &Env, name: &str) -> Option<String> {
    env_value(env, name)
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

pub fn load_worker_config_summary(home: &str) -> Result<WorkerConfigSummary, String> {
    load_worker_config_summary_in(home, &Env::new())
}

pub fn load_worker_config_summary_in(home: &str, env: &Env) -> Result<WorkerConfigSummary, String> {
    let path = worker_config_path(home);
    let default_state = Path::new(&state_dir(home)).join("worker");
    let settings = read_settings(env);
    let env_server_url = settings.url.or_else(|| env_trimmed(env, "BFM_SERVER_URL"));
    let env_token = settings
        .token
        .or_else(|| env_trimmed(env, "BFM_WORKER_TOKEN"));
    let env_aclp_token = read_worker_token(env);
    let env_default_graph =
        env_trimmed(env, "SUPERALIGNED_GRAPH").or_else(|| env_trimmed(env, "BFM_DEFAULT_GRAPH"));
    if !path.exists() {
        return Ok(WorkerConfigSummary {
            path,
            exists: false,
            server_url: env_server_url.unwrap_or_else(|| DEFAULT_SERVER_URL.to_owned()),
            token: env_token,
            provider: "passthrough".to_owned(),
            llm_base_url: None,
            llm_model: None,
            llm_api_key: None,
            harness_bin: None,
            aclp_port: DEFAULT_ACLP_PORT,
            aclp_listen_address: DEFAULT_ACLP_LISTEN.to_owned(),
            aclp_token: env_aclp_token,
            state_dir: default_state,
            idle_flush_ms: DEFAULT_IDLE_FLUSH_MS,
            default_graph: env_default_graph.unwrap_or_else(|| DEFAULT_GRAPH.to_owned()),
            allow_dm_in_groups: false,
            workspace_routes: 0,
            agent_routes: 0,
            routed_graphs: Vec::new(),
            graph_instructions: 0,
            max_concurrency: None,
        });
    }
    let raw = std::fs::read_to_string(&path)
        .map_err(|e| format!("could not read {}: {e}", path.display()))?;
    let doc = bfm_engine::core::toml_json::parse(&raw)
        .map_err(|e| format!("invalid TOML in {}: {e}", path.display()))?;

    let server_url = env_server_url
        .or_else(|| str_field(&doc, "server_url"))
        .unwrap_or_else(|| DEFAULT_SERVER_URL.to_owned());
    let token = env_token.or_else(|| str_field(&doc, "token"));
    let llm_base_url = str_field(&doc, "llm_base_url");
    let llm_model = str_field(&doc, "llm_model");
    let llm_api_key = str_field(&doc, "llm_api_key");
    let harness_bin = str_field(&doc, "harness_bin");
    let provider = match str_field(&doc, "provider") {
        Some(p) => {
            let lower = p.to_ascii_lowercase();
            if lower == "claude" {
                "claude-code".to_owned()
            } else {
                lower
            }
        }
        None => {
            if llm_base_url.is_some() && llm_model.is_some() {
                "openai".to_owned()
            } else {
                "passthrough".to_owned()
            }
        }
    };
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
        agent_routes: agent_keys.len(),
        routed_graphs,
        graph_instructions: instr_keys.len(),
        max_concurrency,
    })
}

fn count_jsonl(path: &Path) -> (usize, usize) {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return (0, 0);
    };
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
        turns += 1;
        if let Some(session) = val.get("session").and_then(Value::as_str)
            && !session.trim().is_empty()
        {
            sessions.insert(session.to_owned());
        }
    }
    (sessions.len(), turns)
}

#[must_use]
pub fn inspect_spool(state_dir: &Path) -> SpoolStats {
    let (spool_sessions, spool_turns) = count_jsonl(&state_dir.join("spool.jsonl"));
    let (failed_sessions, failed_turns) = count_jsonl(&state_dir.join("failed.jsonl"));
    SpoolStats {
        spool_sessions,
        spool_turns,
        failed_sessions,
        failed_turns,
    }
}

pub async fn probe_worker_healthz(
    endpoint: &str,
    aclp_token: Option<&str>,
) -> Result<WorkerHealth, String> {
    let http = client()?;
    let url = format!("{}/healthz", endpoint.trim_end_matches('/'));
    let mut req = http.get(&url).timeout(HEALTH_TIMEOUT);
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

async fn probe_server_healthz(server_url: &str, token: Option<&str>) -> Result<(), String> {
    let http = client()?;
    let url = format!("{}/healthz", server_url.trim_end_matches('/'));
    let mut req = http.get(&url).timeout(CHECK_TIMEOUT);
    if let Some(tok) = token.filter(|t| !t.trim().is_empty()) {
        req = req.bearer_auth(tok);
    }
    let res = req.send().await.map_err(|e| failure_text(&e))?;
    let status = res.status().as_u16();
    if status == 200 {
        Ok(())
    } else {
        Err(format!("HTTP {status}"))
    }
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
            "worker: no config at {} (run `superaligned worker setup` to configure LLM extraction)",
            cfg.path.display()
        )];
    }
    let mut out = Vec::new();
    let endpoint = cfg.aclp_endpoint();
    match probe_worker_healthz(&endpoint, cfg.aclp_token.as_deref()).await {
        Ok(health) => {
            let ver = health
                .version
                .as_deref()
                .map(|v| format!(" v{v}"))
                .unwrap_or_default();
            out.push(format!(
                "worker: healthy{ver} at {endpoint} (provider: {})",
                cfg.provider_display()
            ));
        }
        Err(_) => {
            let start_hint = if cfg!(unix) {
                "start with `superaligned service install` or `bfm-worker`"
            } else {
                "start with `bfm-worker`"
            };
            out.push(format!(
                "worker: not reachable at {endpoint}/healthz (provider: {}; {start_hint})",
                cfg.provider_display()
            ));
        }
    }
    if cfg.is_passthrough() {
        out.push(format!("worker: {PASSTHROUGH_WARNING}"));
    }
    let spool = inspect_spool(&cfg.state_dir);
    if spool.failed_turns > 0 {
        out.push(format!(
            "worker: warning: {} failed turn(s) in {}; run `superaligned worker retry`",
            spool.failed_turns,
            cfg.state_dir.join("failed.jsonl").display()
        ));
    }
    if let Some(statuses) =
        inspect_routed_graphs(&cfg.server_url, cfg.token.as_deref(), &cfg.routed_graphs).await
    {
        out.extend(diagnostics::routed_graph_warnings(
            &statuses,
            &cfg.server_url,
            true,
        ));
    }
    let log_summary = inspect_worker_log(home, &cfg.state_dir.to_string_lossy());
    if let Some(warn) = diagnostics::worker_log_warning(&log_summary, true) {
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
        "setup" => run_setup(rest, explicit_config, sys),
        "check" => run_check(rest, sys).await,
        "logs" => run_logs(rest, sys),
        "retry" => run_retry(rest, sys),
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
    let parsed = match parse_long(argv, &[], &["--json"]) {
        Ok(p) => p,
        Err(e) => {
            let mut err = vec![e];
            err.extend(worker_status_usage());
            return CommandResult::fail(err);
        }
    };
    let as_json = parsed.iter().any(|(k, _)| k == "--json");
    let cfg = match load_worker_config_summary_in(&sys.home, &sys.env) {
        Ok(c) => c,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let endpoint = cfg.aclp_endpoint();
    let health = probe_worker_healthz(&endpoint, cfg.aclp_token.as_deref()).await;
    let spool = inspect_spool(&cfg.state_dir);
    let default_log_path = worker_log_path(&sys.home);
    let log_summary = inspect_worker_log(&sys.home, &cfg.state_dir.to_string_lossy());
    let log_path = log_summary.path.clone().unwrap_or(default_log_path);
    let routed_graphs =
        inspect_routed_graphs(&cfg.server_url, cfg.token.as_deref(), &cfg.routed_graphs).await;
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

    if as_json {
        let payload = json!({
            "config_path": cfg.path.display().to_string(),
            "config_exists": cfg.exists,
            "daemon": if health.is_ok() { "running" } else { "not_reachable" },
            "health": health.as_ref().ok(),
            "health_error": health.as_ref().err(),
            "provider": effective_provider,
            "model": effective_model,
            "passthrough_warning": is_passthrough,
            "server_url": cfg.server_url,
            "aclp_endpoint": endpoint,
            "default_graph": cfg.default_graph,
            "allow_dm_in_groups": cfg.allow_dm_in_groups,
            "workspace_routes": cfg.workspace_routes,
            "agent_routes": cfg.agent_routes,
            "graph_instructions": cfg.graph_instructions,
            "state_dir": cfg.state_dir.display().to_string(),
            "spool_sessions": spool.spool_sessions,
            "spool_turns": spool.spool_turns,
            "failed_sessions": spool.failed_sessions,
            "failed_turns": spool.failed_turns,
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
            out.push(format!("daemon: running{ver}"));
        }
        Err(_) => {
            out.push(format!("daemon: not reachable ({endpoint}/healthz)"));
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
    out.push(format!("aclp: {endpoint}"));
    out.push(format!("default graph: {}", cfg.default_graph));
    out.push(format!(
        "routing: {} workspace route(s), {} agent route(s)",
        cfg.workspace_routes, cfg.agent_routes
    ));
    out.push(format!(
        "spool: {} session(s), {} pending turn(s)",
        spool.spool_sessions, spool.spool_turns
    ));
    let mut failed_line = format!(
        "failed: {} failed turn(s) across {} session(s)",
        spool.failed_turns, spool.failed_sessions
    );
    if spool.failed_turns > 0 {
        failed_line.push_str(" (run `superaligned worker retry`)");
    }
    out.push(failed_line);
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
    for h in &missing_hooks {
        out.push(format!(
            "warning: mcp server ({h}) has no aclp hook installed (run: superaligned connect {h})"
        ));
    }
    CommandResult::ok(out)
}

struct SetupArgs {
    provider: Option<String>,
    llm_base_url: Option<String>,
    llm_model: Option<String>,
    llm_api_key: Option<String>,
    default_graph: Option<String>,
    allow_dm_in_groups: Option<bool>,
}

impl SetupArgs {
    fn is_empty(&self) -> bool {
        self.provider.is_none()
            && self.llm_base_url.is_none()
            && self.llm_model.is_none()
            && self.llm_api_key.is_none()
            && self.default_graph.is_none()
            && self.allow_dm_in_groups.is_none()
    }
}

fn parse_bool_str(raw: &str) -> Result<bool, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" => Ok(true),
        "false" | "0" | "no" => Ok(false),
        other => Err(format!(
            "invalid boolean for --allow-dm-in-groups: {other:?} (expected true or false)"
        )),
    }
}

fn parse_setup_args(argv: &[String]) -> Result<SetupArgs, String> {
    let mut out = SetupArgs {
        provider: None,
        llm_base_url: None,
        llm_model: None,
        llm_api_key: None,
        default_graph: None,
        allow_dm_in_groups: None,
    };
    let mut i = 0;
    while i < argv.len() {
        let tok = argv[i].as_str();
        i += 1;
        if !tok.starts_with("--") {
            return Err(format!("unexpected argument: {tok}"));
        }
        let eq = tok.find('=');
        let name = eq.map_or(tok, |idx| &tok[..idx]);
        if name == "--allow-dm-in-groups" {
            if let Some(idx) = eq {
                out.allow_dm_in_groups = Some(parse_bool_str(&tok[idx + 1..])?);
            } else if let Some(next) = argv.get(i)
                && matches!(
                    next.to_ascii_lowercase().as_str(),
                    "true" | "false" | "1" | "0" | "yes" | "no"
                )
            {
                out.allow_dm_in_groups = Some(parse_bool_str(next)?);
                i += 1;
            } else {
                out.allow_dm_in_groups = Some(true);
            }
            continue;
        }
        if !matches!(
            name,
            "--provider" | "--llm-base-url" | "--llm-model" | "--llm-api-key" | "--default-graph"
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
        let Some(v) = val.filter(|s| !s.is_empty()) else {
            return Err(format!("{name} requires a value"));
        };
        match name {
            "--provider" => out.provider = Some(v),
            "--llm-base-url" => out.llm_base_url = Some(v),
            "--llm-model" => out.llm_model = Some(v),
            "--llm-api-key" => out.llm_api_key = Some(v),
            "--default-graph" => out.default_graph = Some(v),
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

#[cfg(unix)]
fn run_setup_interactive(explicit_config: Option<&str>, sys: &Sys) -> CommandResult {
    let cli_harnesses = detect_worker_cli_harnesses_in(&sys.home, &sys.env);
    let choice = {
        let mut term = match rprompts::LiveTerminal::enter() {
            Ok(t) => t,
            Err(rprompts::PromptError::Io(e)) => return CommandResult::fail(vec![e.to_string()]),
            Err(rprompts::PromptError::Cancelled) => {
                return CommandResult::fail(vec!["cancelled".to_owned()]);
            }
        };
        match prompt_worker_provider(&mut term, &sys.env, &cli_harnesses) {
            Ok(c) => c,
            Err(rprompts::PromptError::Cancelled) => {
                return CommandResult {
                    exit_code: 130,
                    out: Vec::new(),
                    err: vec!["worker setup cancelled".to_owned()],
                };
            }
            Err(rprompts::PromptError::Io(e)) => return CommandResult::fail(vec![e.to_string()]),
        }
    };
    let port = resolved_listen_port(explicit_config, sys);
    match write_worker_config_preserving(&sys.home, port, Some(&choice), None, None, None) {
        Ok(wp) => {
            let mut out = vec![
                format!("wrote {wp} (mode 600)"),
                format!("provider: {}", choice.provider_name()),
            ];
            if choice == WorkerProviderChoice::Passthrough {
                out.push(PASSTHROUGH_WARNING.to_owned());
            }
            out.push(
                "next: run `superaligned service restart` (or `superaligned service install`) to apply changes"
                    .to_owned(),
            );
            CommandResult::ok(out)
        }
        Err(e) => CommandResult::fail(vec![e]),
    }
}

#[cfg(not(unix))]
fn run_setup_interactive(_explicit_config: Option<&str>, _sys: &Sys) -> CommandResult {
    let mut err = vec![
        "interactive worker setup requires a Unix TTY; pass flags such as --provider openai --llm-base-url <url> --llm-model <model>".to_owned(),
    ];
    err.extend(worker_setup_usage());
    CommandResult::fail(err)
}

fn run_setup(argv: &[String], explicit_config: Option<&str>, sys: &Sys) -> CommandResult {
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
    if args.is_empty() {
        if is_interactive(&sys.env) {
            return run_setup_interactive(explicit_config, sys);
        }
        let mut err = vec![
            "worker setup requires an interactive TTY or explicit flags (e.g. --provider openai --llm-base-url <url> --llm-model <model>)"
                .to_owned(),
        ];
        err.extend(worker_setup_usage());
        return CommandResult::fail(err);
    }

    let provider_choice = match WorkerProviderChoice::from_flags(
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
    };
    let port = resolved_listen_port(explicit_config, sys);
    let wp = match write_worker_config_preserving(
        &sys.home,
        port,
        provider_choice.as_ref(),
        args.llm_model.as_deref(),
        args.default_graph.as_deref(),
        args.allow_dm_in_groups,
    ) {
        Ok(p) => p,
        Err(e) => return CommandResult::fail(vec![e]),
    };

    let wrote = if cfg!(unix) {
        format!("wrote {wp} (mode 600)")
    } else {
        format!("wrote {wp}")
    };
    let mut out = vec![wrote];
    if let Some(ref choice) = provider_choice {
        match choice {
            WorkerProviderChoice::OpenAi {
                base_url, model, ..
            } => out.push(format!("provider: openai ({base_url}, model: {model})")),
            WorkerProviderChoice::Harness(name) => {
                if let Some(m) = args.llm_model.as_deref() {
                    out.push(format!("provider: {name} (model: {m})"));
                } else {
                    out.push(format!("provider: {name}"));
                }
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
    out.push(
        if cfg!(unix) {
            "next: run `superaligned service restart` (or `superaligned service install`) to apply changes"
        } else {
            "next: restart `bfm-worker` to apply changes"
        }
        .to_owned(),
    );
    CommandResult::ok(out)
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
        return format!("bfm-worker check failed: {detail}");
    }
    let raw_out = String::from_utf8_lossy(stdout);
    let fallback = raw_out.trim();
    if !fallback.is_empty() {
        return format!("bfm-worker check failed: {fallback}");
    }
    format!("bfm-worker check failed: exited with {status}")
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
    let cfg = match load_worker_config_summary_in(&sys.home, &sys.env) {
        Ok(c) => c,
        Err(e) => return CommandResult::fail(vec![e]),
    };

    if !cfg.exists {
        err.push(format!(
            "config: missing {}; run `superaligned worker setup`",
            cfg.path.display()
        ));
    } else {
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
        } else if cfg.provider != "passthrough"
            && parse_worker_harness_provider(&cfg.provider).is_none()
        {
            err.push(format!("config: unknown provider {:?}", cfg.provider));
            cfg_ok = false;
        }
        if cfg_ok {
            out.push(format!(
                "config: valid ({}, provider: {})",
                cfg.path.display(),
                cfg.provider_display()
            ));
        }
    }

    match probe_server_healthz(&cfg.server_url, cfg.token.as_deref()).await {
        Ok(()) => out.push(format!("server: reachable ({})", cfg.server_url)),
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

    let env_path = env_value(&sys.env, "PATH").unwrap_or_default();
    let worker_bin = if env_path.is_empty() {
        None
    } else {
        find_worker_binary(&hook_binary_path(), &env_path)
    };
    if let Some(bin) = worker_bin
        && cfg.exists
    {
        match Command::new(&bin)
            .args(["--check", "--config", &cfg.path.to_string_lossy()])
            .output()
            .await
        {
            Ok(output) if output.status.success() => {
                let stdout = String::from_utf8_lossy(&output.stdout);
                for line in stdout.lines().map(str::trim).filter(|l| !l.is_empty()) {
                    out.push(format!("bfm-worker check: {line}"));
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
        check_provider_directly(&cfg, sys, &mut out, &mut err).await;
    }

    CommandResult {
        exit_code: u32::from(!err.is_empty()),
        out,
        err,
    }
}

fn run_logs(argv: &[String], sys: &Sys) -> CommandResult {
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
                "hint: on systemd systems, check `journalctl --user -u bfm-worker.service`"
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

fn run_retry(argv: &[String], sys: &Sys) -> CommandResult {
    if has(argv, "--help") || has(argv, "-h") {
        return CommandResult::ok(worker_retry_usage());
    }
    if let Err(e) = parse_long(argv, &[], &[]) {
        let mut err = vec![e];
        err.extend(worker_retry_usage());
        return CommandResult::fail(err);
    }

    let cfg = match load_worker_config_summary_in(&sys.home, &sys.env) {
        Ok(c) => c,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let failed_path = cfg.state_dir.join("failed.jsonl");
    let spool_path = cfg.state_dir.join("spool.jsonl");

    if !failed_path.exists() {
        return CommandResult::ok(vec!["no failed turns to retry".to_owned()]);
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
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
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
        to_requeue.push(trimmed.to_owned());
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
    let mut file = match OpenOptions::new()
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
    out.push(
        if cfg!(unix) {
            "hint: run `superaligned service restart` if the worker daemon is already running so it reloads the spool"
        } else {
            "hint: restart `bfm-worker` if the worker daemon is already running so it reloads the spool"
        }
        .to_owned(),
    );
    CommandResult::ok(out)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod check_failure_tests {
    use super::format_worker_check_failure;

    #[cfg(unix)]
    fn exit_status(code: i32) -> std::process::ExitStatus {
        use std::os::unix::process::ExitStatusExt;
        std::process::ExitStatus::from_raw(code << 8)
    }

    #[cfg(windows)]
    fn exit_status(code: i32) -> std::process::ExitStatus {
        use std::os::windows::process::ExitStatusExt;
        std::process::ExitStatus::from_raw(u32::try_from(code).unwrap_or(1))
    }

    #[test]
    fn worker_check_failure_strips_duplicate_prefix_and_falls_back_cleanly() {
        assert_eq!(
            format_worker_check_failure(
                exit_status(1),
                b"failed: opencode exited with exit status: 1: provider.no-route: Model unavailable: varco/deepseek-v4.1-flash\n",
                b"provider: opencode CLI, model varco/deepseek-v4.1-flash\n",
            ),
            "bfm-worker check failed: opencode exited with exit status: 1: provider.no-route: Model unavailable: varco/deepseek-v4.1-flash"
        );
        assert_eq!(
            format_worker_check_failure(exit_status(1), b"", b"provider failed on stdout\n"),
            "bfm-worker check failed: provider failed on stdout"
        );
        let blank = format_worker_check_failure(exit_status(1), b"   \n", b"");
        assert!(
            blank.starts_with("bfm-worker check failed: exited with "),
            "{blank}"
        );
    }
}
