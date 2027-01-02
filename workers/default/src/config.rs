use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use aclp_hooks::cloud::{self, Bearer};
use serde::Deserialize;
use serde::de::IgnoredAny;

pub const DEFAULT_SERVER_URL: &str = "http://127.0.0.1:8787";
pub const DEFAULT_LISTEN_ADDRESS: &str = "127.0.0.1";
pub const DEFAULT_ACLP_PORT: u16 = 8788;
pub const DEFAULT_STATE_DIR: &str = "~/.superaligned/worker";
pub const DEFAULT_IDLE_FLUSH_MS: u64 = 30_000;
pub const DEFAULT_GRAPH: &str = "default";
pub const DEFAULT_CONFIG: &str = "~/.superaligned/worker.toml";
pub const DEFAULT_ANTHROPIC_BASE_URL: &str = "https://api.anthropic.com";
pub const DEFAULT_ANTHROPIC_MODEL: &str = "claude-haiku-5-5";
pub const DEFAULT_INJECT_MAX_ITEMS: usize = 3;
pub const DEFAULT_INJECT_MAX_TOKENS: usize = 300;
pub const DEFAULT_INJECT_MIN_SCORE: f64 = 0.85;
pub const DEFAULT_INJECT_PLAYBOOK_MAX_TOKENS: usize = 600;
pub const DEFAULT_SESSION_DEDUP_TURNS: u64 = 0;
pub const DEFAULT_PRETOOL_MAX_INJECTIONS: usize = 8;
pub const DEFAULT_CURATOR_TIMEOUT_MS: u64 = 8_000;
pub const DEFAULT_CURATOR_MAX_ITEMS: usize = 3;
pub const DEFAULT_CURATOR_MAX_TOKENS: usize = 450;
pub const DEFAULT_CURATOR_TTL_SECS: u64 = 300;
pub const DEFAULT_CURATOR_MIN_INTERVAL_MS: u64 = 1_500;
pub const DEFAULT_CURATOR_CANDIDATE_LIMIT: u32 = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HarnessKind {
    ClaudeCode,
    Codex,
    OpenCode,
    Antigravity,
    Pi,
    Plasma,
    Cursor,
    Amp,
    Goose,
    Copilot,
}

impl HarnessKind {
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "claude-code" | "claude" => Some(Self::ClaudeCode),
            "codex" => Some(Self::Codex),
            "opencode" => Some(Self::OpenCode),
            "antigravity" | "agy" => Some(Self::Antigravity),
            "pi" | "pi-coding-agent" => Some(Self::Pi),
            "plasma" => Some(Self::Plasma),
            "cursor" | "cursor-agent" | "agent" => Some(Self::Cursor),
            "amp" => Some(Self::Amp),
            "goose" => Some(Self::Goose),
            "copilot" | "github-copilot" => Some(Self::Copilot),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
            Self::OpenCode => "opencode",
            Self::Antigravity => "antigravity",
            Self::Pi => "pi",
            Self::Plasma => "plasma",
            Self::Cursor => "cursor",
            Self::Amp => "amp",
            Self::Goose => "goose",
            Self::Copilot => "copilot",
        }
    }

    #[must_use]
    pub const fn default_bin(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude",
            Self::Codex => "codex",
            Self::OpenCode => "opencode",
            Self::Antigravity => "agy",
            Self::Pi => "pi",
            Self::Plasma => "plasma",
            Self::Cursor => "agent",
            Self::Amp => "amp",
            Self::Goose => "goose",
            Self::Copilot => "copilot",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum InferenceProvider {
    #[default]
    Passthrough,
    OpenAi {
        base_url: String,
        model: String,
        api_key: Option<String>,
    },
    Anthropic {
        base_url: String,
        model: String,
        api_key: Option<String>,
    },
    Harness {
        kind: HarnessKind,
        model: Option<String>,
        bin: Option<String>,
    },
    Cloud {
        home: Option<PathBuf>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GraphRouter {
    pub default_graph: String,
    pub workspace_graphs: BTreeMap<String, String>,
    pub agent_graphs: BTreeMap<String, String>,
}

impl GraphRouter {
    #[must_use]
    pub fn graph_for_scoped(
        &self,
        agent_id: Option<&str>,
        path: Option<&str>,
        name: Option<&str>,
    ) -> &str {
        resolve_graph_scoped(
            &self.default_graph,
            &self.agent_graphs,
            &self.workspace_graphs,
            agent_id,
            path,
            name,
        )
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CuratorMode {
    #[default]
    Off,
    Async,
}

impl CuratorMode {
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" | "false" | "0" => Some(Self::Off),
            "async" | "on" | "true" | "1" => Some(Self::Async),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Async => "async",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CuratorConfig {
    pub mode: CuratorMode,
    pub base_url: Option<String>,
    pub model: Option<String>,
    pub api_key: Option<String>,
    pub timeout_ms: u64,
    pub max_items: usize,
    pub max_tokens: usize,
    pub ttl_secs: u64,
    pub min_interval_ms: u64,
    pub candidate_limit: u32,
}

impl Default for CuratorConfig {
    fn default() -> Self {
        Self {
            mode: CuratorMode::Off,
            base_url: None,
            model: None,
            api_key: None,
            timeout_ms: DEFAULT_CURATOR_TIMEOUT_MS,
            max_items: DEFAULT_CURATOR_MAX_ITEMS,
            max_tokens: DEFAULT_CURATOR_MAX_TOKENS,
            ttl_secs: DEFAULT_CURATOR_TTL_SECS,
            min_interval_ms: DEFAULT_CURATOR_MIN_INTERVAL_MS,
            candidate_limit: DEFAULT_CURATOR_CANDIDATE_LIMIT,
        }
    }
}

pub const DEFAULT_CONSOLIDATION_INTERVAL_SECS: u64 = 1_800;
pub const DEFAULT_CONSOLIDATION_BATCH_LIMIT: usize = 100;
pub const DEFAULT_CORROBORATION_THRESHOLD: u32 = 2;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LearningConfig {
    pub enabled: bool,
    pub correction_detection: bool,
    pub inferred_corroboration: bool,
    pub consolidation: bool,
    pub playbooks: bool,
    pub consolidation_interval_secs: u64,
    pub consolidation_batch_limit: usize,
    pub corroboration_threshold: u32,
}

impl Default for LearningConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            correction_detection: true,
            inferred_corroboration: true,
            consolidation: true,
            playbooks: true,
            consolidation_interval_secs: DEFAULT_CONSOLIDATION_INTERVAL_SECS,
            consolidation_batch_limit: DEFAULT_CONSOLIDATION_BATCH_LIMIT,
            corroboration_threshold: DEFAULT_CORROBORATION_THRESHOLD,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct WorkerConfig {
    pub server_url: String,
    pub token: Bearer,
    pub provider: InferenceProvider,
    pub default_graph: String,
    pub workspace_graphs: BTreeMap<String, String>,
    pub agent_graphs: BTreeMap<String, String>,
    pub graph_instructions: BTreeMap<String, String>,
    pub aclp_listen_address: String,
    pub aclp_port: u16,
    pub aclp_token: Option<String>,
    pub allow_dm_in_groups: bool,
    pub capture_subagents: bool,
    pub capture_tools: Vec<String>,
    pub state_dir: PathBuf,
    pub idle_flush: Duration,
    pub max_concurrency: Option<usize>,
    pub inject_max_items: usize,
    pub inject_max_tokens: usize,
    pub inject_min_score: f64,
    pub inject_playbook_max_tokens: usize,
    pub mid_turn_injection: bool,
    pub session_dedup: bool,
    pub session_dedup_turns: u64,
    pub pretool_max_injections: usize,
    pub session_instructions: bool,
    pub session_rules: bool,
    pub strict_workspace: bool,
    pub include_playbooks: bool,
    pub playbook_index: bool,
    pub min_relevance: Option<f64>,
    pub holdout_rate: f64,
    pub usefulness_signal: bool,
    pub curator: CuratorConfig,
    pub learning: LearningConfig,
}

impl WorkerConfig {
    #[must_use]
    pub fn graph_router(&self) -> GraphRouter {
        GraphRouter {
            default_graph: self.default_graph.clone(),
            workspace_graphs: self.workspace_graphs.clone(),
            agent_graphs: self.agent_graphs.clone(),
        }
    }

    #[must_use]
    pub fn effective_max_concurrency(&self) -> usize {
        if let Some(limit) = self.max_concurrency {
            return limit.max(1);
        }
        match self.provider {
            InferenceProvider::Harness { .. } => {
                crate::concurrency::DEFAULT_HARNESS_MAX_CONCURRENCY
            }
            InferenceProvider::OpenAi { .. }
            | InferenceProvider::Anthropic { .. }
            | InferenceProvider::Cloud { .. }
            | InferenceProvider::Passthrough => crate::concurrency::DEFAULT_API_MAX_CONCURRENCY,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum ParseOutcome {
    Run(Box<WorkerConfig>),
    Import {
        cfg: Box<WorkerConfig>,
        graph: String,
        paths: Vec<String>,
        session_key: Option<String>,
        workspace: Option<String>,
    },
    Install {
        harness: String,
        aclp_listen_address: String,
        aclp_port: u16,
        aclp_token: Option<String>,
        dry: bool,
    },
    Probe {
        url: String,
        state_dir: Option<PathBuf>,
    },
    Check(Box<WorkerConfig>),
    Help,
    Version,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct CuratorFileConfig {
    mode: Option<String>,
    base_url: Option<String>,
    model: Option<String>,
    api_key: Option<String>,
    timeout_ms: Option<u64>,
    max_items: Option<usize>,
    max_tokens: Option<usize>,
    ttl_secs: Option<u64>,
    min_interval_ms: Option<u64>,
    candidate_limit: Option<u32>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct LearningFileConfig {
    enabled: Option<bool>,
    correction_detection: Option<bool>,
    inferred_corroboration: Option<bool>,
    consolidation: Option<bool>,
    playbooks: Option<bool>,
    consolidation_interval_secs: Option<u64>,
    consolidation_batch_limit: Option<usize>,
    corroboration_threshold: Option<u32>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct WorkerFileConfig {
    server_url: Option<String>,
    token: Option<String>,
    provider: Option<String>,
    llm_base_url: Option<String>,
    llm_model: Option<String>,
    llm_api_key: Option<String>,
    harness_bin: Option<String>,
    aclp_listen_address: Option<String>,
    aclp_port: Option<u16>,
    aclp_token: Option<String>,
    allow_dm_in_groups: Option<bool>,
    capture_subagents: Option<bool>,
    capture_tools: Vec<String>,
    state_dir: Option<String>,
    idle_flush_ms: Option<u64>,
    max_concurrency: Option<usize>,
    concurrency: Option<usize>,
    inject_max_items: Option<usize>,
    inject_max_tokens: Option<usize>,
    inject_min_score: Option<f64>,
    inject_playbook_max_tokens: Option<usize>,
    mid_turn_injection: Option<bool>,
    session_dedup: Option<bool>,
    session_dedup_turns: Option<u64>,
    pretool_max_injections: Option<usize>,
    session_instructions: Option<bool>,
    session_rules: Option<bool>,
    strict_workspace: Option<bool>,
    include_playbooks: Option<bool>,
    playbook_index: Option<bool>,
    min_relevance: Option<f64>,
    holdout_rate: Option<f64>,
    usefulness_signal: Option<bool>,
    curator: CuratorFileConfig,
    learning: LearningFileConfig,
    telemetry: Option<IgnoredAny>,
    metrics_address: Option<IgnoredAny>,
    default_graph: Option<String>,
    workspaces: BTreeMap<String, String>,
    workspace_graphs: BTreeMap<String, String>,
    agent_graphs: BTreeMap<String, String>,
    graphs: BTreeMap<String, GraphFileConfig>,
    graph_instructions: BTreeMap<String, GraphInstructionEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum GraphInstructionEntry {
    Text(String),
    Table(GraphFileConfig),
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct GraphFileConfig {
    instructions: Option<String>,
}

#[must_use]
pub fn graph_name_is_valid(graph: &str) -> bool {
    let mut chars = graph.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_lowercase()
        && graph.len() <= 63
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

fn normalize_workspace(raw: &str) -> String {
    let replaced = raw.trim().replace('\\', "/");
    if replaced == "/" {
        return replaced;
    }
    replaced.trim_end_matches('/').to_owned()
}

fn workspace_prefix_len(pattern: &str, workspace: &str) -> Option<usize> {
    if pattern.is_empty() || workspace.is_empty() {
        return None;
    }
    if workspace == pattern {
        return Some(pattern.len());
    }
    if pattern == "/" {
        return workspace.starts_with('/').then_some(1);
    }
    workspace
        .strip_prefix(pattern)
        .filter(|rest| rest.starts_with('/'))
        .map(|_| pattern.len())
}

fn match_workspace<'a>(
    workspace_graphs: &'a BTreeMap<String, String>,
    workspace: &str,
) -> Option<&'a str> {
    let norm = normalize_workspace(workspace);
    if norm.is_empty() {
        return None;
    }
    let mut best: Option<(usize, &'a str)> = None;
    for (pat, graph) in workspace_graphs {
        let pat_norm = normalize_workspace(pat);
        if let Some(len) = workspace_prefix_len(&pat_norm, &norm)
            && best.is_none_or(|(best_len, _)| len > best_len)
        {
            best = Some((len, graph.as_str()));
        }
    }
    best.map(|(_, graph)| graph)
}

fn resolve_graph_session<'a>(
    default_graph: &'a str,
    workspace_graphs: &'a BTreeMap<String, String>,
    path: Option<&str>,
    name: Option<&str>,
) -> &'a str {
    path.and_then(|p| match_workspace(workspace_graphs, p))
        .or_else(|| name.and_then(|n| match_workspace(workspace_graphs, n)))
        .or_else(|| path.and_then(|p| match_repo(workspace_graphs, p)))
        .unwrap_or(default_graph)
}

fn match_repo<'a>(workspace_graphs: &'a BTreeMap<String, String>, path: &str) -> Option<&'a str> {
    if workspace_graphs.is_empty() {
        return None;
    }
    let repo = crate::git_repo::resolve(Path::new(&normalize_workspace(path)))?;
    match_workspace(workspace_graphs, &repo.root.to_string_lossy()).or_else(|| {
        let origin = repo.origin.as_deref()?;
        workspace_graphs
            .iter()
            .filter(|(pat, _)| {
                let pat = PathBuf::from(normalize_workspace(pat));
                pat.join(".git").exists()
                    && crate::git_repo::resolve(&pat)
                        .is_some_and(|r| r.origin.as_deref() == Some(origin))
            })
            .max_by_key(|(pat, _)| pat.len())
            .map(|(_, graph)| graph.as_str())
    })
}

fn match_agent<'a>(agent_graphs: &'a BTreeMap<String, String>, agent_id: &str) -> Option<&'a str> {
    let trimmed = agent_id.trim();
    if trimmed.is_empty() {
        return None;
    }
    agent_graphs.get(trimmed).map(String::as_str).or_else(|| {
        agent_graphs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(trimmed))
            .map(|(_, v)| v.as_str())
    })
}

fn resolve_graph_scoped<'a>(
    default_graph: &'a str,
    agent_graphs: &'a BTreeMap<String, String>,
    workspace_graphs: &'a BTreeMap<String, String>,
    agent_id: Option<&str>,
    path: Option<&str>,
    name: Option<&str>,
) -> &'a str {
    agent_id
        .and_then(|id| match_agent(agent_graphs, id))
        .unwrap_or_else(|| resolve_graph_session(default_graph, workspace_graphs, path, name))
}

fn non_empty(v: Option<String>) -> Option<String> {
    v.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

fn env_first(env: &BTreeMap<String, String>, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| non_empty(env.get(*k).cloned()))
}

fn expand_for(
    raw: &str,
    env: &BTreeMap<String, String>,
    platform: aclp_hooks::Platform,
) -> PathBuf {
    let Some(home) = aclp_hooks::paths::home_dir_from_vars(env, platform) else {
        return PathBuf::from(raw);
    };
    if raw == "~" {
        return home;
    }
    if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        return home.join(rest);
    }
    PathBuf::from(raw)
}

fn expand(raw: &str, env: &BTreeMap<String, String>) -> PathBuf {
    expand_for(raw, env, aclp_hooks::Platform::current())
}

fn positive<T: std::str::FromStr + PartialEq + Default>(
    flag: &str,
    raw: &str,
) -> Result<T, String> {
    raw.parse::<T>()
        .ok()
        .filter(|v| *v != T::default())
        .ok_or_else(|| format!("{flag} takes a positive integer, got {raw:?}"))
}

fn non_negative_u64(flag: &str, raw: &str) -> Result<u64, String> {
    raw.trim()
        .parse::<u64>()
        .map_err(|_| format!("{flag} takes a non-negative integer, got {raw:?}"))
}

fn non_negative_usize(flag: &str, raw: &str) -> Result<usize, String> {
    raw.trim()
        .parse::<usize>()
        .map_err(|_| format!("{flag} takes a non-negative integer, got {raw:?}"))
}

fn parse_bool_flag(flag: &str, raw: &str) -> Result<bool, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Ok(true),
        "false" | "0" | "no" | "off" => Ok(false),
        _ => Err(format!("{flag} takes true or false, got {raw:?}")),
    }
}

fn parse_min_relevance(flag: &str, raw: &str) -> Result<f64, String> {
    let val = raw
        .trim()
        .parse::<f64>()
        .map_err(|_| format!("{flag} takes a number between 0.0 and 1.0, got {raw:?}"))?;
    if !val.is_finite() || !(0.0..=1.0).contains(&val) {
        return Err(format!("{flag} must be between 0.0 and 1.0, got {raw:?}"));
    }
    Ok(val)
}

fn parse_inject_min_score(flag: &str, raw: &str) -> Result<f64, String> {
    let val = raw
        .trim()
        .parse::<f64>()
        .map_err(|_| format!("{flag} takes a non-negative finite number, got {raw:?}"))?;
    if !val.is_finite() || val < 0.0 {
        return Err(format!(
            "{flag} must be a non-negative finite number, got {raw:?}"
        ));
    }
    Ok(val)
}

fn parse_holdout_rate(flag: &str, raw: &str) -> Result<f64, String> {
    let val = raw
        .trim()
        .parse::<f64>()
        .map_err(|_| format!("{flag} takes a number between 0.0 and 0.5, got {raw:?}"))?;
    if !val.is_finite() || !(0.0..=0.5).contains(&val) {
        return Err(format!("{flag} must be between 0.0 and 0.5, got {raw:?}"));
    }
    Ok(val)
}

fn parse_curator_mode(flag: &str, raw: &str) -> Result<CuratorMode, String> {
    CuratorMode::parse(raw)
        .ok_or_else(|| format!("{flag} takes off or async (or true/false), got {raw:?}"))
}

fn validate_curator_base_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let parsed = url::Url::parse(trimmed)
        .map_err(|e| format!("invalid curator base_url {trimmed:?}: {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(format!(
            "curator base_url must use http or https scheme, got {trimmed:?}"
        ));
    }
    if parsed.host().is_none() {
        return Err(format!("curator base_url must include a host: {trimmed:?}"));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("curator base_url must not include embedded credentials".to_owned());
    }
    if parsed.fragment().is_some() {
        return Err("curator base_url must not include a URL fragment".to_owned());
    }
    Ok(trimmed.to_owned())
}

fn insert_workspace_route(
    out: &mut BTreeMap<String, String>,
    ws: String,
    g: String,
    env: &BTreeMap<String, String>,
) -> Result<(), String> {
    let ws_trimmed = ws.trim();
    if ws_trimmed.is_empty() {
        return Err("workspace routing key in worker config cannot be empty".to_owned());
    }
    let target = g.trim();
    if !graph_name_is_valid(target) {
        return Err(format!(
            "invalid graph name for workspace {ws_trimmed:?} in worker config: {target}"
        ));
    }
    let key = if ws_trimmed == "~" || ws_trimmed.starts_with("~/") || ws_trimmed.starts_with("~\\")
    {
        expand(ws_trimmed, env).to_string_lossy().into_owned()
    } else {
        ws_trimmed.to_owned()
    };
    out.insert(key, target.to_owned());
    Ok(())
}

fn insert_graph_instruction(
    out: &mut BTreeMap<String, String>,
    graph: String,
    instructions: Option<String>,
) -> Result<(), String> {
    if !graph_name_is_valid(&graph) {
        return Err(format!("invalid graph name in worker config: {graph}"));
    }
    if let Some(instr) = non_empty(instructions) {
        out.insert(graph, instr);
    }
    Ok(())
}

fn load_file_config(path: &Path) -> Result<WorkerFileConfig, String> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("read worker config {}: {e}", path.display()))?;
    toml::from_str::<WorkerFileConfig>(&raw)
        .map_err(|e| format!("parse worker config {}: {e}", path.display()))
}

fn parse_graph_instruction_pair(raw: &str) -> Result<(String, String), String> {
    let Some((graph, text)) = raw.split_once('=') else {
        return Err(format!(
            "invalid --graph-instructions value {raw:?}: expected <graph>=<instructions>"
        ));
    };
    let graph = graph.trim();
    if !graph_name_is_valid(graph) {
        return Err(format!(
            "invalid graph name in --graph-instructions: {graph}"
        ));
    }
    Ok((graph.to_owned(), text.trim().to_owned()))
}

fn parse_probe_args(args: &[String]) -> Result<ParseOutcome, String> {
    let mut port = DEFAULT_ACLP_PORT;
    let mut url: Option<String> = None;
    let mut state_dir = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => return Ok(ParseOutcome::Help),
            "-V" | "--version" => return Ok(ParseOutcome::Version),
            "--port" | "--aclp-port" => {
                let flag = args[i].as_str();
                i += 1;
                let val = args
                    .get(i)
                    .ok_or_else(|| format!("{flag} requires a value"))?;
                port = positive(flag, val)?;
            }
            "--url" => {
                i += 1;
                let val = args
                    .get(i)
                    .cloned()
                    .ok_or_else(|| "--url requires a value".to_owned())?;
                if url::Url::parse(&val).is_err() {
                    return Err(format!("invalid --url: {val}"));
                }
                url = Some(val);
            }
            "--state-dir" => {
                i += 1;
                let val = args
                    .get(i)
                    .ok_or_else(|| "--state-dir requires a value".to_owned())?;
                state_dir = Some(PathBuf::from(val));
            }
            other => return Err(format!("unknown argument: {other}")),
        }
        i += 1;
    }
    let target = url.unwrap_or_else(|| format!("http://127.0.0.1:{port}/healthz"));
    Ok(ParseOutcome::Probe {
        url: target,
        state_dir,
    })
}

pub fn parse_args(args: &[String], env: &BTreeMap<String, String>) -> Result<ParseOutcome, String> {
    let sub = args.first().map(String::as_str);
    if sub == Some("probe") {
        return parse_probe_args(&args[1..]);
    }
    let import = sub == Some("import");
    let install = sub == Some("install");
    let args = if import || install { &args[1..] } else { args };
    let mut config_path = env_first(env, &["SUPERALIGNED_WORKER_CONFIG"]);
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

    let home_cfg = expand(DEFAULT_CONFIG, env);
    let file_cfg = match config_path {
        Some(ref p) => load_file_config(Path::new(p))?,
        None if home_cfg.is_file() => load_file_config(&home_cfg)?,
        None => WorkerFileConfig::default(),
    };

    if file_cfg.aclp_port == Some(0) {
        return Err("aclp_port must be a positive port".to_owned());
    }
    if file_cfg.idle_flush_ms == Some(0) {
        return Err("idle_flush_ms must be positive".to_owned());
    }
    if file_cfg.max_concurrency == Some(0) {
        return Err("max_concurrency must be a positive integer".to_owned());
    }
    if file_cfg.concurrency == Some(0) {
        return Err("concurrency must be a positive integer".to_owned());
    }
    if file_cfg.inject_max_items == Some(0) {
        return Err("inject_max_items must be a positive integer".to_owned());
    }
    if file_cfg.inject_max_tokens == Some(0) {
        return Err("inject_max_tokens must be a positive integer".to_owned());
    }
    if let Some(val) = file_cfg.inject_min_score
        && (!val.is_finite() || val < 0.0)
    {
        return Err(format!(
            "inject_min_score must be a non-negative finite number, got {val}"
        ));
    }
    if file_cfg.inject_playbook_max_tokens == Some(0) {
        return Err("inject_playbook_max_tokens must be a positive integer".to_owned());
    }
    if let Some(val) = file_cfg.min_relevance
        && (!val.is_finite() || !(0.0..=1.0).contains(&val))
    {
        return Err(format!(
            "min_relevance must be between 0.0 and 1.0, got {val}"
        ));
    }
    if let Some(val) = file_cfg.holdout_rate
        && (!val.is_finite() || !(0.0..=0.5).contains(&val))
    {
        return Err(format!(
            "holdout_rate must be between 0.0 and 0.5, got {val}"
        ));
    }
    if file_cfg.curator.timeout_ms == Some(0) {
        return Err("curator.timeout_ms must be a positive integer".to_owned());
    }
    if file_cfg.curator.max_items == Some(0) {
        return Err("curator.max_items must be a positive integer".to_owned());
    }
    if file_cfg.curator.max_tokens == Some(0) {
        return Err("curator.max_tokens must be a positive integer".to_owned());
    }
    if file_cfg.curator.ttl_secs == Some(0) {
        return Err("curator.ttl_secs must be a positive integer".to_owned());
    }
    if file_cfg.curator.candidate_limit == Some(0) {
        return Err("curator.candidate_limit must be a positive integer".to_owned());
    }

    let home = aclp_hooks::paths::home_dir_from_vars(env, aclp_hooks::Platform::current());
    let mut server_url = env_first(env, &["SUPERALIGNED_URL"])
        .or_else(|| non_empty(file_cfg.server_url))
        .or_else(|| home.as_ref().and_then(cloud::active).map(|p| p.url))
        .unwrap_or_else(|| DEFAULT_SERVER_URL.to_owned());
    let mut token = env_first(env, &["SUPERALIGNED_TOKEN"]).or_else(|| non_empty(file_cfg.token));
    let mut aclp_listen_address = non_empty(file_cfg.aclp_listen_address)
        .unwrap_or_else(|| DEFAULT_LISTEN_ADDRESS.to_owned());
    let mut aclp_port = file_cfg.aclp_port.unwrap_or(DEFAULT_ACLP_PORT);
    let mut aclp_token = env_first(
        env,
        &["SUPERALIGNED_WORKER_TOKEN", "SUPERALIGNED_ACLP_TOKEN"],
    )
    .or_else(|| non_empty(file_cfg.aclp_token));
    let mut allow_dm_in_groups = file_cfg.allow_dm_in_groups.unwrap_or(false);
    let mut capture_subagents = file_cfg.capture_subagents.unwrap_or(false);
    if let Some(raw) = non_empty(env.get("SUPERALIGNED_CAPTURE_SUBAGENTS").cloned()) {
        capture_subagents = parse_bool_flag("SUPERALIGNED_CAPTURE_SUBAGENTS", &raw)?;
    }
    let mut state_dir =
        non_empty(file_cfg.state_dir).unwrap_or_else(|| DEFAULT_STATE_DIR.to_owned());
    let mut idle_ms = file_cfg.idle_flush_ms.unwrap_or(DEFAULT_IDLE_FLUSH_MS);
    let mut max_concurrency = file_cfg.max_concurrency.or(file_cfg.concurrency);
    if let Some(raw) = non_empty(env.get("SUPERALIGNED_WORKER_MAX_CONCURRENCY").cloned()) {
        max_concurrency = Some(positive("SUPERALIGNED_WORKER_MAX_CONCURRENCY", &raw)?);
    }
    let mut default_graph = env_first(env, &["SUPERALIGNED_GRAPH"])
        .or_else(|| non_empty(file_cfg.default_graph))
        .unwrap_or_else(|| DEFAULT_GRAPH.to_owned());
    let mut graph: Option<String> = None;
    let mut session_key: Option<String> = None;
    let mut workspace: Option<String> = None;
    let mut paths: Vec<String> = Vec::new();
    let mut provider_name =
        env_first(env, &["SUPERALIGNED_PROVIDER"]).or_else(|| non_empty(file_cfg.provider));
    let mut llm_base_url =
        env_first(env, &["SUPERALIGNED_LLM_BASE_URL"]).or_else(|| non_empty(file_cfg.llm_base_url));
    let mut llm_model =
        env_first(env, &["SUPERALIGNED_LLM_MODEL"]).or_else(|| non_empty(file_cfg.llm_model));
    let mut llm_api_key =
        env_first(env, &["SUPERALIGNED_LLM_API_KEY"]).or_else(|| non_empty(file_cfg.llm_api_key));
    let mut harness_bin = non_empty(file_cfg.harness_bin);
    let mut inject_max_items = file_cfg
        .inject_max_items
        .unwrap_or(DEFAULT_INJECT_MAX_ITEMS);
    if let Some(raw) = non_empty(env.get("SUPERALIGNED_INJECT_MAX_ITEMS").cloned()) {
        inject_max_items = positive("SUPERALIGNED_INJECT_MAX_ITEMS", &raw)?;
    }
    let mut inject_max_tokens = file_cfg
        .inject_max_tokens
        .unwrap_or(DEFAULT_INJECT_MAX_TOKENS);
    if let Some(raw) = non_empty(env.get("SUPERALIGNED_INJECT_MAX_TOKENS").cloned()) {
        inject_max_tokens = positive("SUPERALIGNED_INJECT_MAX_TOKENS", &raw)?;
    }
    let mut inject_min_score = file_cfg
        .inject_min_score
        .unwrap_or(DEFAULT_INJECT_MIN_SCORE);
    if let Some(raw) = non_empty(env.get("SUPERALIGNED_INJECT_MIN_SCORE").cloned()) {
        inject_min_score = parse_inject_min_score("SUPERALIGNED_INJECT_MIN_SCORE", &raw)?;
    }
    let mut inject_playbook_max_tokens = file_cfg
        .inject_playbook_max_tokens
        .unwrap_or(DEFAULT_INJECT_PLAYBOOK_MAX_TOKENS);
    if let Some(raw) = non_empty(env.get("SUPERALIGNED_INJECT_PLAYBOOK_MAX_TOKENS").cloned()) {
        inject_playbook_max_tokens = positive("SUPERALIGNED_INJECT_PLAYBOOK_MAX_TOKENS", &raw)?;
    }
    let mut mid_turn_injection = file_cfg.mid_turn_injection.unwrap_or(true);
    if let Some(raw) = non_empty(env.get("SUPERALIGNED_MID_TURN_INJECTION").cloned()) {
        mid_turn_injection = parse_bool_flag("SUPERALIGNED_MID_TURN_INJECTION", &raw)?;
    }
    let mut session_dedup = file_cfg.session_dedup.unwrap_or(true);
    if let Some(raw) = non_empty(env.get("SUPERALIGNED_SESSION_DEDUP").cloned()) {
        session_dedup = parse_bool_flag("SUPERALIGNED_SESSION_DEDUP", &raw)?;
    }
    let mut session_dedup_turns = file_cfg
        .session_dedup_turns
        .unwrap_or(DEFAULT_SESSION_DEDUP_TURNS);
    if let Some(raw) = non_empty(env.get("SUPERALIGNED_SESSION_DEDUP_TURNS").cloned()) {
        session_dedup_turns = non_negative_u64("SUPERALIGNED_SESSION_DEDUP_TURNS", &raw)?;
    }
    let mut pretool_max_injections = file_cfg
        .pretool_max_injections
        .unwrap_or(DEFAULT_PRETOOL_MAX_INJECTIONS);
    if let Some(raw) = non_empty(env.get("SUPERALIGNED_PRETOOL_MAX_INJECTIONS").cloned()) {
        pretool_max_injections = non_negative_usize("SUPERALIGNED_PRETOOL_MAX_INJECTIONS", &raw)?;
    }
    let mut session_instructions = file_cfg.session_instructions.unwrap_or(true);
    if let Some(raw) = non_empty(env.get("SUPERALIGNED_SESSION_INSTRUCTIONS").cloned()) {
        session_instructions = parse_bool_flag("SUPERALIGNED_SESSION_INSTRUCTIONS", &raw)?;
    }
    let mut session_rules = file_cfg.session_rules.unwrap_or(true);
    if let Some(raw) = non_empty(env.get("SUPERALIGNED_SESSION_RULES").cloned()) {
        session_rules = parse_bool_flag("SUPERALIGNED_SESSION_RULES", &raw)?;
    }
    let mut strict_workspace = file_cfg.strict_workspace.unwrap_or(true);
    if let Some(raw) = non_empty(env.get("SUPERALIGNED_STRICT_WORKSPACE").cloned()) {
        strict_workspace = parse_bool_flag("SUPERALIGNED_STRICT_WORKSPACE", &raw)?;
    }
    let mut include_playbooks = file_cfg.include_playbooks.unwrap_or(true);
    if let Some(raw) = non_empty(env.get("SUPERALIGNED_INCLUDE_PLAYBOOKS").cloned()) {
        include_playbooks = parse_bool_flag("SUPERALIGNED_INCLUDE_PLAYBOOKS", &raw)?;
    }
    let mut playbook_index = file_cfg.playbook_index.unwrap_or(true);
    if let Some(raw) = non_empty(env.get("SUPERALIGNED_PLAYBOOK_INDEX").cloned()) {
        playbook_index = parse_bool_flag("SUPERALIGNED_PLAYBOOK_INDEX", &raw)?;
    }
    let mut min_relevance = file_cfg.min_relevance;
    if let Some(raw) = non_empty(env.get("SUPERALIGNED_MIN_RELEVANCE").cloned()) {
        min_relevance = Some(parse_min_relevance("SUPERALIGNED_MIN_RELEVANCE", &raw)?);
    }
    let mut holdout_rate = file_cfg.holdout_rate.unwrap_or(0.0);
    if let Some(raw) = non_empty(env.get("SUPERALIGNED_HOLDOUT_RATE").cloned()) {
        holdout_rate = parse_holdout_rate("SUPERALIGNED_HOLDOUT_RATE", &raw)?;
    }
    let mut usefulness_signal = file_cfg.usefulness_signal.unwrap_or(true);
    if let Some(raw) = non_empty(env.get("SUPERALIGNED_USEFULNESS_SIGNAL").cloned()) {
        usefulness_signal = parse_bool_flag("SUPERALIGNED_USEFULNESS_SIGNAL", &raw)?;
    }
    let mut curator_mode: Option<CuratorMode> = match non_empty(file_cfg.curator.mode) {
        Some(raw) => Some(parse_curator_mode("curator.mode", &raw)?),
        None => None,
    };
    if let Some(raw) = non_empty(env.get("SUPERALIGNED_CURATOR_MODE").cloned()) {
        curator_mode = Some(parse_curator_mode("SUPERALIGNED_CURATOR_MODE", &raw)?);
    }
    let mut curator_base_url = env_first(env, &["SUPERALIGNED_CURATOR_BASE_URL"])
        .or_else(|| non_empty(file_cfg.curator.base_url));
    let mut curator_model = env_first(env, &["SUPERALIGNED_CURATOR_MODEL"])
        .or_else(|| non_empty(file_cfg.curator.model));
    let mut curator_api_key = env_first(env, &["SUPERALIGNED_CURATOR_API_KEY"])
        .or_else(|| non_empty(file_cfg.curator.api_key));
    let mut curator_timeout_ms = file_cfg
        .curator
        .timeout_ms
        .unwrap_or(DEFAULT_CURATOR_TIMEOUT_MS);
    let mut curator_max_items = file_cfg
        .curator
        .max_items
        .unwrap_or(DEFAULT_CURATOR_MAX_ITEMS);
    let mut curator_max_tokens = file_cfg
        .curator
        .max_tokens
        .unwrap_or(DEFAULT_CURATOR_MAX_TOKENS);
    let mut curator_ttl_secs = file_cfg
        .curator
        .ttl_secs
        .unwrap_or(DEFAULT_CURATOR_TTL_SECS);
    let mut curator_min_interval_ms = file_cfg
        .curator
        .min_interval_ms
        .unwrap_or(DEFAULT_CURATOR_MIN_INTERVAL_MS);
    let mut curator_candidate_limit = file_cfg
        .curator
        .candidate_limit
        .unwrap_or(DEFAULT_CURATOR_CANDIDATE_LIMIT);
    let mut removed: Vec<&str> = [
        ("telemetry", file_cfg.telemetry.is_some()),
        ("metrics_address", file_cfg.metrics_address.is_some()),
        (
            "SUPERALIGNED_WORKER_METRICS_ADDRESS",
            env_first(env, &["SUPERALIGNED_WORKER_METRICS_ADDRESS"]).is_some(),
        ),
    ]
    .into_iter()
    .filter_map(|(name, set)| set.then_some(name))
    .collect();
    let mut check = false;
    let mut dry = false;

    let mut workspace_graphs = BTreeMap::new();
    for (ws, g) in file_cfg
        .workspace_graphs
        .into_iter()
        .chain(file_cfg.workspaces)
    {
        insert_workspace_route(&mut workspace_graphs, ws, g, env)?;
    }

    let mut agent_graphs = BTreeMap::new();
    for (agent, g) in file_cfg.agent_graphs {
        let agent_trimmed = agent.trim();
        if agent_trimmed.is_empty() {
            return Err("agent_graphs key in worker config cannot be empty".to_owned());
        }
        let target = g.trim();
        if !graph_name_is_valid(target) {
            return Err(format!(
                "invalid graph name for agent {agent_trimmed:?} in worker config: {target}"
            ));
        }
        agent_graphs.insert(agent_trimmed.to_owned(), target.to_owned());
    }

    let capture_tools: Vec<String> = file_cfg
        .capture_tools
        .into_iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();

    let mut graph_instructions = BTreeMap::new();
    for (g, entry) in file_cfg.graph_instructions {
        let instr = match entry {
            GraphInstructionEntry::Text(s) => Some(s),
            GraphInstructionEntry::Table(cfg) => cfg.instructions,
        };
        insert_graph_instruction(&mut graph_instructions, g, instr)?;
    }
    for (g, gcfg) in file_cfg.graphs {
        insert_graph_instruction(&mut graph_instructions, g, gcfg.instructions)?;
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
            "--check" => check = true,
            "--dry-run" if install => dry = true,
            "--allow-dm-in-groups" => allow_dm_in_groups = true,
            "--capture-subagents" => capture_subagents = true,
            "--config" => {
                let _ = next_val(&mut i, "--config")?;
            }
            "--server" | "--server-url" => server_url = next_val(&mut i, arg)?,
            "--token" => token = non_empty(Some(next_val(&mut i, "--token")?)),
            "--listen" | "--aclp-listen-address" => {
                let val = next_val(&mut i, arg)?;
                aclp_listen_address =
                    non_empty(Some(val)).ok_or_else(|| format!("{arg} cannot be empty"))?;
            }
            "--port" | "--aclp-port" => aclp_port = positive(arg, &next_val(&mut i, arg)?)?,
            "--metrics-listen" => {
                let _ = next_val(&mut i, "--metrics-listen")?;
                removed.push("--metrics-listen");
            }
            "--aclp-token" => aclp_token = non_empty(Some(next_val(&mut i, "--aclp-token")?)),
            "--state-dir" => state_dir = next_val(&mut i, "--state-dir")?,
            "--idle-flush-ms" => {
                idle_ms = positive("--idle-flush-ms", &next_val(&mut i, "--idle-flush-ms")?)?;
            }
            "--concurrency" => {
                max_concurrency = Some(positive(
                    "--concurrency",
                    &next_val(&mut i, "--concurrency")?,
                )?);
            }
            "--default-graph" => {
                default_graph = next_val(&mut i, "--default-graph")?;
            }
            "--graph" if import => graph = Some(next_val(&mut i, "--graph")?),
            "--session-key" if import => {
                session_key = non_empty(Some(next_val(&mut i, "--session-key")?));
            }
            "--workspace" if import => {
                workspace = non_empty(Some(next_val(&mut i, "--workspace")?));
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
            "--inject-max-items" => {
                inject_max_items = positive(
                    "--inject-max-items",
                    &next_val(&mut i, "--inject-max-items")?,
                )?;
            }
            "--inject-max-tokens" => {
                inject_max_tokens = positive(
                    "--inject-max-tokens",
                    &next_val(&mut i, "--inject-max-tokens")?,
                )?;
            }
            "--inject-min-score" => {
                inject_min_score = parse_inject_min_score(
                    "--inject-min-score",
                    &next_val(&mut i, "--inject-min-score")?,
                )?;
            }
            "--inject-playbook-max-tokens" => {
                inject_playbook_max_tokens = positive(
                    "--inject-playbook-max-tokens",
                    &next_val(&mut i, "--inject-playbook-max-tokens")?,
                )?;
            }
            "--session-dedup-turns" => {
                session_dedup_turns = non_negative_u64(
                    "--session-dedup-turns",
                    &next_val(&mut i, "--session-dedup-turns")?,
                )?;
            }
            "--pretool-max-injections" => {
                pretool_max_injections = non_negative_usize(
                    "--pretool-max-injections",
                    &next_val(&mut i, "--pretool-max-injections")?,
                )?;
            }
            "--mid-turn-injection" => {
                mid_turn_injection = parse_bool_flag(
                    "--mid-turn-injection",
                    &next_val(&mut i, "--mid-turn-injection")?,
                )?;
            }
            "--session-dedup" => {
                session_dedup =
                    parse_bool_flag("--session-dedup", &next_val(&mut i, "--session-dedup")?)?;
            }
            "--session-instructions" => {
                session_instructions = parse_bool_flag(
                    "--session-instructions",
                    &next_val(&mut i, "--session-instructions")?,
                )?;
            }
            "--session-rules" => {
                session_rules =
                    parse_bool_flag("--session-rules", &next_val(&mut i, "--session-rules")?)?;
            }
            "--strict-workspace" => {
                strict_workspace = parse_bool_flag(
                    "--strict-workspace",
                    &next_val(&mut i, "--strict-workspace")?,
                )?;
            }
            "--include-playbooks" => {
                include_playbooks = parse_bool_flag(
                    "--include-playbooks",
                    &next_val(&mut i, "--include-playbooks")?,
                )?;
            }
            "--playbook-index" => {
                playbook_index =
                    parse_bool_flag("--playbook-index", &next_val(&mut i, "--playbook-index")?)?;
            }
            "--min-relevance" => {
                min_relevance = Some(parse_min_relevance(
                    "--min-relevance",
                    &next_val(&mut i, "--min-relevance")?,
                )?);
            }
            "--holdout-rate" => {
                holdout_rate =
                    parse_holdout_rate("--holdout-rate", &next_val(&mut i, "--holdout-rate")?)?;
            }
            "--usefulness-signal" => {
                usefulness_signal = parse_bool_flag(
                    "--usefulness-signal",
                    &next_val(&mut i, "--usefulness-signal")?,
                )?;
            }
            "--curator-mode" => {
                curator_mode = Some(parse_curator_mode(
                    "--curator-mode",
                    &next_val(&mut i, "--curator-mode")?,
                )?);
            }
            "--curator-base-url" => {
                curator_base_url = non_empty(Some(next_val(&mut i, "--curator-base-url")?));
            }
            "--curator-model" => {
                curator_model = non_empty(Some(next_val(&mut i, "--curator-model")?));
            }
            "--curator-api-key" => {
                curator_api_key = non_empty(Some(next_val(&mut i, "--curator-api-key")?));
            }
            "--curator-timeout-ms" => {
                curator_timeout_ms = positive(
                    "--curator-timeout-ms",
                    &next_val(&mut i, "--curator-timeout-ms")?,
                )?;
            }
            "--curator-max-items" => {
                curator_max_items = positive(
                    "--curator-max-items",
                    &next_val(&mut i, "--curator-max-items")?,
                )?;
            }
            "--curator-max-tokens" => {
                curator_max_tokens = positive(
                    "--curator-max-tokens",
                    &next_val(&mut i, "--curator-max-tokens")?,
                )?;
            }
            "--curator-ttl-secs" => {
                curator_ttl_secs = positive(
                    "--curator-ttl-secs",
                    &next_val(&mut i, "--curator-ttl-secs")?,
                )?;
            }
            "--curator-min-interval-ms" => {
                curator_min_interval_ms = non_negative_u64(
                    "--curator-min-interval-ms",
                    &next_val(&mut i, "--curator-min-interval-ms")?,
                )?;
            }
            "--curator-candidate-limit" => {
                curator_candidate_limit = positive(
                    "--curator-candidate-limit",
                    &next_val(&mut i, "--curator-candidate-limit")?,
                )?;
            }
            "--graph-instructions" => {
                let raw = next_val(&mut i, "--graph-instructions")?;
                let (g, text) = parse_graph_instruction_pair(&raw)?;
                if !text.is_empty() {
                    graph_instructions.insert(g, text);
                }
            }
            p if (import || install) && (p == "-" || !p.starts_with('-')) => {
                paths.push(p.to_owned());
            }
            other => return Err(format!("unknown argument: {other}")),
        }
        i += 1;
    }

    if !removed.is_empty() {
        crate::log_line!(
            "superaligned-worker: ignored {}: the worker no longer exports metrics or traces",
            removed.join(", ")
        );
    }

    if install {
        let [harness] = paths.as_slice() else {
            return Err("install takes one harness, such as claude-code".to_owned());
        };
        return Ok(ParseOutcome::Install {
            harness: harness.clone(),
            aclp_listen_address,
            aclp_port,
            aclp_token,
            dry,
        });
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
        env,
    )?;

    let (fallback_base, fallback_model, fallback_key) = match &provider {
        InferenceProvider::OpenAi {
            base_url,
            model,
            api_key,
        } => (Some(base_url.clone()), Some(model.clone()), api_key.clone()),
        InferenceProvider::Passthrough
        | InferenceProvider::Cloud { .. }
        | InferenceProvider::Anthropic { .. }
        | InferenceProvider::Harness { .. } => (None, None, None),
    };
    let inherited_primary_url = curator_base_url.is_none();
    let resolved_curator_base = match curator_base_url.or(fallback_base) {
        Some(url) => Some(validate_curator_base_url(&url)?),
        None => None,
    };
    let resolved_curator_model = curator_model.or(fallback_model);
    let resolved_curator_key =
        curator_api_key.or_else(|| inherited_primary_url.then_some(fallback_key).flatten());
    let resolved_curator_mode = match curator_mode {
        Some(CuratorMode::Async) => {
            if resolved_curator_base.is_none() {
                return Err(
                    "curator.mode = async requires curator.base_url (or --provider openai with llm_base_url)"
                        .to_owned(),
                );
            }
            if resolved_curator_model.is_none() {
                return Err(
                    "curator.mode = async requires curator.model (or --provider openai with llm_model)"
                        .to_owned(),
                );
            }
            CuratorMode::Async
        }
        Some(CuratorMode::Off) | None => CuratorMode::Off,
    };
    let curator = CuratorConfig {
        mode: resolved_curator_mode,
        base_url: resolved_curator_base,
        model: resolved_curator_model,
        api_key: resolved_curator_key,
        timeout_ms: curator_timeout_ms,
        max_items: curator_max_items,
        max_tokens: curator_max_tokens,
        ttl_secs: curator_ttl_secs,
        min_interval_ms: curator_min_interval_ms,
        candidate_limit: curator_candidate_limit,
    };

    let mut learning_enabled = file_cfg.learning.enabled.unwrap_or(true);
    if let Some(raw) = non_empty(env.get("SUPERALIGNED_LEARNING_ENABLED").cloned()) {
        learning_enabled = parse_bool_flag("SUPERALIGNED_LEARNING_ENABLED", &raw)?;
    }
    let mut learning_playbooks = file_cfg.learning.playbooks.unwrap_or(true);
    if let Some(raw) = env_first(
        env,
        &[
            "SUPERALIGNED_LEARNING_PLAYBOOKS",
            "SUPERALIGNED_PLAYBOOK_EXTRACTION",
        ],
    ) {
        learning_playbooks = parse_bool_flag("SUPERALIGNED_LEARNING_PLAYBOOKS", &raw)?;
    }
    let learning = LearningConfig {
        enabled: learning_enabled,
        correction_detection: file_cfg.learning.correction_detection.unwrap_or(true),
        inferred_corroboration: file_cfg.learning.inferred_corroboration.unwrap_or(true),
        consolidation: file_cfg.learning.consolidation.unwrap_or(true),
        playbooks: learning_playbooks,
        consolidation_interval_secs: file_cfg
            .learning
            .consolidation_interval_secs
            .filter(|&v| v > 0)
            .unwrap_or(DEFAULT_CONSOLIDATION_INTERVAL_SECS),
        consolidation_batch_limit: file_cfg
            .learning
            .consolidation_batch_limit
            .filter(|&v| v > 0)
            .unwrap_or(DEFAULT_CONSOLIDATION_BATCH_LIMIT),
        corroboration_threshold: file_cfg
            .learning
            .corroboration_threshold
            .filter(|&v| (1..=20).contains(&v))
            .unwrap_or(DEFAULT_CORROBORATION_THRESHOLD),
    };

    if !graph_name_is_valid(&default_graph) {
        return Err(format!("invalid default_graph: {default_graph}"));
    }
    let token = match (token, home) {
        (Some(key), _) => Bearer::Key(key),
        (None, Some(home)) => Bearer::Cloud {
            home,
            url: server_url.clone(),
            active_only: true,
        },
        (None, None) => Bearer::None,
    };
    let cfg = Box::new(WorkerConfig {
        server_url,
        token,
        provider,
        default_graph: default_graph.clone(),
        workspace_graphs,
        agent_graphs,
        graph_instructions,
        aclp_listen_address,
        aclp_port,
        aclp_token,
        allow_dm_in_groups,
        capture_subagents,
        capture_tools,
        state_dir: expand(&state_dir, env),
        idle_flush: Duration::from_millis(idle_ms),
        max_concurrency,
        inject_max_items,
        inject_max_tokens,
        inject_min_score,
        inject_playbook_max_tokens,
        mid_turn_injection,
        session_dedup,
        session_dedup_turns,
        pretool_max_injections,
        session_instructions,
        session_rules,
        strict_workspace,
        include_playbooks,
        playbook_index,
        min_relevance,
        holdout_rate,
        usefulness_signal,
        curator,
        learning,
    });
    if check {
        return Ok(ParseOutcome::Check(cfg));
    }
    if !import {
        return Ok(ParseOutcome::Run(cfg));
    }
    let graph = graph.unwrap_or(default_graph);
    if !graph_name_is_valid(&graph) {
        return Err(format!("invalid --graph: {graph}"));
    }
    if paths.is_empty() {
        return Err("import needs a file, or - for stdin".to_owned());
    }
    Ok(ParseOutcome::Import {
        cfg,
        graph,
        paths,
        session_key,
        workspace,
    })
}

fn resolve_provider(
    provider_name: Option<&str>,
    llm_base_url: Option<String>,
    llm_model: Option<String>,
    llm_api_key: Option<String>,
    harness_bin: Option<String>,
    env: &BTreeMap<String, String>,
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
        Some(ref p) if p == "cloud" => Ok(InferenceProvider::Cloud {
            home: aclp_hooks::paths::home_dir_from_vars(env, aclp_hooks::Platform::current()),
        }),
        Some(ref p) if p == "anthropic" || p == "claude-api" => {
            let base_url = llm_base_url.unwrap_or_else(|| DEFAULT_ANTHROPIC_BASE_URL.to_owned());
            let model = llm_model.unwrap_or_else(|| DEFAULT_ANTHROPIC_MODEL.to_owned());
            let api_key = llm_api_key.or_else(|| env_first(env, &["ANTHROPIC_API_KEY"]));
            Ok(InferenceProvider::Anthropic {
                base_url,
                model,
                api_key,
            })
        }
        Some(ref p) if p == "openai" => {
            let base_url = llm_base_url.ok_or_else(|| {
                "--provider openai requires --llm-base-url or SUPERALIGNED_LLM_BASE_URL".to_owned()
            })?;
            let model = llm_model.ok_or_else(|| {
                "--provider openai requires --llm-model or SUPERALIGNED_LLM_MODEL".to_owned()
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
                    "unknown --provider {p:?}: expected passthrough, cloud, anthropic, openai, claude-code, codex, opencode, antigravity, pi, plasma, cursor, amp, goose, or copilot"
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
    "superaligned-worker: serves ACLP for agent harnesses, buffers each session, extracts it, and writes to the engine over its HTTP API\n\n\
     USAGE:\n  \
       superaligned-worker [OPTIONS]\n  \
       superaligned-worker import [--graph <NAME>] [--session-key <KEY>] [--workspace <WS>] [--concurrency <N>] <FILE>... | -\n  \
       superaligned-worker install <HARNESS> [--dry-run]\n  \
       superaligned-worker fetch [--provider <NAME>] [--llm-model <MODEL>]\n  \
       superaligned-worker probe [--port <PORT>] [--url <URL>] [--state-dir <DIR>]\n  \
       superaligned-worker --check [OPTIONS]\n\n\
     OPTIONS:\n  \
       --config <PATH>                  Worker TOML config file (env: SUPERALIGNED_WORKER_CONFIG, default: ~/.superaligned/worker.toml)\n  \
       --check                          Verify the provider reaches the Superaligned graph tools (read-only) and exit\n  \
       --server, --server-url <URL>     Superaligned engine HTTP base URL (env: SUPERALIGNED_URL, default: http://127.0.0.1:8787)\n  \
       --token <TOKEN>                  Bearer token for the engine (env: SUPERALIGNED_TOKEN)\n  \
       --listen <ADDR>                  ACLP listener address (alias: --aclp-listen-address, default: 127.0.0.1)\n  \
       --port <PORT>                    ACLP listener port (alias: --aclp-port, default: 8788)\n  \
       --aclp-token <TOKEN>             Optional bearer token required on /aclp and /aclp/hooks/* (env: SUPERALIGNED_WORKER_TOKEN)\n  \
       --allow-dm-in-groups             Allow DM memories to be recalled in group chats (default: false)\n  \
       --capture-subagents              Capture turns from detected subagent sessions (env: SUPERALIGNED_CAPTURE_SUBAGENTS, default: false)\n  \
       --state-dir <DIR>                Session spool directory (default: ~/.superaligned/worker)\n  \
       --idle-flush-ms <MS>             Extract a session after this much quiet (default: 30000)\n  \
       --concurrency <N>                Maximum concurrent extraction jobs (env: SUPERALIGNED_WORKER_MAX_CONCURRENCY, default: 4 harness, 8 api)\n  \
       --provider <NAME>                passthrough|cloud|anthropic|openai|claude-code|codex|opencode|antigravity|pi|plasma|cursor|amp|goose|copilot (env: SUPERALIGNED_PROVIDER)\n  \
       --harness-bin <PATH>             Override path for the harness CLI binary\n  \
       --llm-base-url <URL>             Anthropic or OpenAI-compatible API base URL (env: SUPERALIGNED_LLM_BASE_URL)\n  \
       --llm-model <MODEL>              Model name for the anthropic, openai, or harness provider (env: SUPERALIGNED_LLM_MODEL)\n  \
       --llm-api-key <KEY>              API key for the anthropic or openai provider (env: SUPERALIGNED_LLM_API_KEY, ANTHROPIC_API_KEY)\n  \
       --inject-max-items <N>           Max memory items injected per hook (env: SUPERALIGNED_INJECT_MAX_ITEMS, default: 3)\n  \
       --inject-max-tokens <N>          Max token budget injected per hook (env: SUPERALIGNED_INJECT_MAX_TOKENS, default: 300)\n  \
       --inject-min-score <SCORE>       Minimum ranked score for prompt-time memory injection, 0 disables (env: SUPERALIGNED_INJECT_MIN_SCORE, default: 0.85)\n  \
       --inject-playbook-max-tokens <N> Extra token budget for matched playbooks per prompt (env: SUPERALIGNED_INJECT_PLAYBOOK_MAX_TOKENS, default: 600)\n  \
       --mid-turn-injection <BOOL>      Enable mid-turn outbox injection on tool/re-invocation hooks (env: SUPERALIGNED_MID_TURN_INJECTION, default: true)\n  \
       --session-dedup <BOOL>           Deduplicate injected memory IDs per session (env: SUPERALIGNED_SESSION_DEDUP, default: true)\n  \
       --session-dedup-turns <N>        Allow re-injecting an unchanged memory or playbook after N prompts, 0 = never (env: SUPERALIGNED_SESSION_DEDUP_TURNS, default: 0)\n  \
       --pretool-max-injections <N>     Max non-empty PreToolUse injections per session, 0 = unlimited (env: SUPERALIGNED_PRETOOL_MAX_INJECTIONS, default: 8)\n  \
       --strict-workspace <BOOL>        Restrict recall to the active workspace (env: SUPERALIGNED_STRICT_WORKSPACE, default: true)\n  \
       --include-playbooks <BOOL>       Include matched schema composite playbooks during recall (env: SUPERALIGNED_INCLUDE_PLAYBOOKS, default: true)\n  \
       --playbook-index <BOOL>          Inject a compact index of active playbooks and workspace decisions at session start (env: SUPERALIGNED_PLAYBOOK_INDEX, default: true)\n  \
       --min-relevance <0..1>           Minimum relevance threshold for recall (env: SUPERALIGNED_MIN_RELEVANCE)\n  \
       --holdout-rate <0..0.5>          Share of sessions that get no injected context, for measurement (env: SUPERALIGNED_HOLDOUT_RATE, default: 0)\n  \
       --usefulness-signal <BOOL>       Emit memory.usefulness verdicts at session end (env: SUPERALIGNED_USEFULNESS_SIGNAL, default: true)\n  \
       --curator-mode <MODE>            Async curator mode: off|async (env: SUPERALIGNED_CURATOR_MODE)\n  \
       --curator-base-url <URL>         OpenAI-compatible base URL for curator (env: SUPERALIGNED_CURATOR_BASE_URL)\n  \
       --curator-model <MODEL>          Model name for curator (env: SUPERALIGNED_CURATOR_MODEL)\n  \
       --curator-api-key <KEY>          API key for curator (env: SUPERALIGNED_CURATOR_API_KEY)\n  \
       --curator-timeout-ms <MS>        Per-request timeout for curator LLM call (default: 8000)\n  \
       --curator-max-items <N>          Max items queued per curator run (default: 3)\n  \
       --curator-max-tokens <N>         Max token budget drained from curator outbox (default: 450)\n  \
       --curator-ttl-secs <SECS>        Outbox item TTL in seconds (default: 300)\n  \
       --curator-min-interval-ms <MS>   Minimum interval between curator runs per session (default: 1500)\n  \
       --curator-candidate-limit <N>    Recall candidate limit sent to curator (default: 16)\n  \
       --default-graph <NAME>           Default graph for recall and writes (env: SUPERALIGNED_GRAPH, default: default)\n  \
       --graph-instructions <G>=<TEXT>  Per-graph agent instructions (repeatable)\n  \
       --graph <NAME>                   import only: target graph (default: default_graph)\n  \
       --session-key <KEY>              import only: explicit session key for imported chunks\n  \
       --workspace <WS>                 import only: workspace tag for imported chunks\n  \
       --dry-run                        install only: print planned hook and registry changes without writing files\n  \
       -h, --help                       Show this help\n  \
       -V, --version                    Show version"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cli_and_env_defaults() {
        let mut env = BTreeMap::new();
        env.insert("SUPERALIGNED_TOKEN".to_owned(), "tok-worker-1".to_owned());
        let args = vec![
            "--server".to_owned(),
            "http://127.0.0.1:9999".to_owned(),
            "--listen".to_owned(),
            "0.0.0.0".to_owned(),
            "--port".to_owned(),
            "9100".to_owned(),
            "--state-dir".to_owned(),
            "/var/lib/superaligned".to_owned(),
            "--idle-flush-ms".to_owned(),
            "500".to_owned(),
        ];
        let outcome = parse_args(&args, &env).unwrap_or_else(|e| panic!("{e}"));
        let ParseOutcome::Run(cfg) = outcome else {
            panic!("expected Run");
        };
        assert_eq!(cfg.server_url, "http://127.0.0.1:9999");
        assert_eq!(cfg.token.stored().as_deref(), Some("tok-worker-1"));
        assert_eq!(cfg.aclp_listen_address, "0.0.0.0");
        assert_eq!(cfg.aclp_port, 9100);
        assert_eq!(cfg.state_dir, PathBuf::from("/var/lib/superaligned"));
        assert_eq!(cfg.idle_flush, Duration::from_millis(500));
        assert_eq!(cfg.provider, InferenceProvider::Passthrough);
    }

    #[test]
    fn parses_all_harness_providers_and_graph_instructions() {
        for (raw, expected) in [
            ("claude-code", HarnessKind::ClaudeCode),
            ("claude", HarnessKind::ClaudeCode),
            ("codex", HarnessKind::Codex),
            ("opencode", HarnessKind::OpenCode),
            ("antigravity", HarnessKind::Antigravity),
            ("agy", HarnessKind::Antigravity),
            ("pi", HarnessKind::Pi),
            ("pi-coding-agent", HarnessKind::Pi),
            ("plasma", HarnessKind::Plasma),
            ("cursor", HarnessKind::Cursor),
            ("cursor-agent", HarnessKind::Cursor),
            ("agent", HarnessKind::Cursor),
            ("amp", HarnessKind::Amp),
            ("goose", HarnessKind::Goose),
            ("copilot", HarnessKind::Copilot),
            ("github-copilot", HarnessKind::Copilot),
        ] {
            let env = BTreeMap::new();
            let args = vec![
                "--provider".to_owned(),
                raw.to_owned(),
                "--llm-model".to_owned(),
                "sonnet".to_owned(),
                "--graph-instructions".to_owned(),
                "ops=Focus on P0/P1 incidents.".to_owned(),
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

    fn write_cfg(body: &str) -> (std::path::PathBuf, Vec<String>) {
        let dir = std::env::temp_dir().join(format!(
            "superaligned_worker_cfg_test_{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("mkdir: {e}"));
        let path = dir.join("worker.toml");
        std::fs::write(&path, body).unwrap_or_else(|e| panic!("write cfg: {e}"));
        let args = vec!["--config".to_owned(), path.display().to_string()];
        (dir, args)
    }

    #[test]
    fn loads_worker_toml_config_file() {
        let (dir, args) = write_cfg(
            r#"server_url = "http://127.0.0.1:9000"
aclp_port = 18788
state_dir = "~/spool"
idle_flush_ms = 1500
provider = "openai"
llm_base_url = "http://127.0.0.1:8080/v1"
llm_model = "gpt-4.1-mini"
llm_api_key = "sk-test"

[graphs.ops]
instructions = "Extract incidents and affected services."
"#,
        );
        let env = BTreeMap::from([("HOME".to_owned(), "/home/op".to_owned())]);
        let ParseOutcome::Run(cfg) = parse_args(&args, &env).unwrap_or_else(|e| panic!("{e}"))
        else {
            panic!("expected Run");
        };
        assert_eq!(cfg.aclp_port, 18788);
        assert_eq!(cfg.state_dir, PathBuf::from("/home/op/spool"));
        assert_eq!(cfg.idle_flush, Duration::from_millis(1500));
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
    fn an_unknown_config_key_is_refused() {
        for body in [
            "unknown_provider = \"openai\"\n",
            "[graphs.ops]\ninstruction = \"x\"\n",
        ] {
            let (dir, args) = write_cfg(body);
            let e = parse_args(&args, &BTreeMap::new())
                .err()
                .unwrap_or_else(|| panic!("{body} should be refused"));
            assert!(e.contains("unknown field"), "{e}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn removed_metrics_and_tracing_keys_change_nothing() {
        let env = BTreeMap::new();
        let (dir, args) = write_cfg("default_graph = \"eng\"\n");
        let kept = parse_args(&args, &env);
        for removed in [
            "metrics_address = \"not an address\"\n",
            "[telemetry]\notlp_endpoint = \"http://127.0.0.1:4318\"\nsample_ratio = 0.5\nother = true\n",
        ] {
            std::fs::write(
                dir.join("worker.toml"),
                format!("default_graph = \"eng\"\n{removed}"),
            )
            .unwrap_or_else(|e| panic!("write cfg: {e}"));
            assert_eq!(parse_args(&args, &env), kept, "{removed}");
        }
        assert!(kept.is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn check_resolves_the_full_config_and_flags_override_the_file() {
        let env = BTreeMap::new();
        let Ok(ParseOutcome::Check(cfg)) = parse_args(&["--check".to_owned()], &env) else {
            panic!("expected Check");
        };
        assert_eq!(cfg.provider, InferenceProvider::Passthrough);
        assert_eq!(cfg.server_url, DEFAULT_SERVER_URL);
        let (dir, mut args) = write_cfg("provider = \"codex\"\nllm_model = \"from-file\"\n");
        args.extend(
            ["--check", "--llm-model", "from-flag"]
                .iter()
                .map(|s| (*s).to_owned()),
        );
        let env = BTreeMap::from([("SUPERALIGNED_LLM_MODEL".to_owned(), "from-env".to_owned())]);
        let Ok(ParseOutcome::Check(cfg)) = parse_args(&args, &env) else {
            panic!("expected Check");
        };
        assert_eq!(
            cfg.provider,
            InferenceProvider::Harness {
                kind: HarnessKind::Codex,
                model: Some("from-flag".to_owned()),
                bin: None,
            }
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_an_invalid_graph_name_and_removed_database_flags() {
        let env = BTreeMap::new();
        let bad_graph = vec![
            "--graph-instructions".to_owned(),
            "Bad-Graph;drop=x".to_owned(),
        ];
        assert!(parse_args(&bad_graph, &env).is_err());
        let db = vec![
            "--database-url".to_owned(),
            "postgres://u@127.0.0.1:5432/superaligned".to_owned(),
        ];
        assert_eq!(
            parse_args(&db, &env),
            Err("unknown argument: --database-url".to_owned())
        );
    }

    #[test]
    fn defaults_and_the_import_subcommand() {
        let env = BTreeMap::from([("HOME".to_owned(), "/home/op".to_owned())]);
        let Ok(ParseOutcome::Run(cfg)) = parse_args(&[], &env) else {
            panic!("expected Run");
        };
        assert_eq!(cfg.aclp_port, DEFAULT_ACLP_PORT);
        assert_eq!(
            cfg.state_dir,
            PathBuf::from("/home/op/.superaligned/worker")
        );
        assert_eq!(cfg.idle_flush, Duration::from_millis(DEFAULT_IDLE_FLUSH_MS));

        let args: Vec<String> = ["import", "--graph", "ops", "a.md", "-"]
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        let Ok(ParseOutcome::Import { graph, paths, .. }) = parse_args(&args, &env) else {
            panic!("expected Import");
        };
        assert_eq!(graph, "ops");
        assert_eq!(paths, ["a.md", "-"]);
        assert!(parse_args(&["import".to_owned()], &env).is_err());
        let args: Vec<String> = ["install", "codex", "--dry-run", "--aclp-port", "9001"]
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        assert_eq!(
            parse_args(&args, &env),
            Ok(ParseOutcome::Install {
                harness: "codex".to_owned(),
                aclp_listen_address: DEFAULT_LISTEN_ADDRESS.to_owned(),
                aclp_port: 9001,
                aclp_token: None,
                dry: true
            })
        );
        assert!(parse_args(&["install".to_owned()], &env).is_err());
        assert!(parse_args(&["a.md".to_owned()], &env).is_err());
        assert!(parse_args(&["--aclp-port".to_owned(), "0".to_owned()], &env).is_err());
    }

    #[test]
    fn parses_default_graph_and_workspace_routing_with_longest_prefix_matching() {
        let (dir, args) = write_cfg(
            r#"default_graph = "personal"

[workspaces]
"/Users/alice/work/" = "work"
"/Users/alice/work/acme" = "acme"
"~/sandbox" = "sandbox"
"solo_repo" = "solo"
'C:\Projects\Alpha\' = "alpha"
"#,
        );
        let env = BTreeMap::from([("HOME".to_owned(), "/Users/alice".to_owned())]);
        let ParseOutcome::Run(cfg) = parse_args(&args, &env).unwrap_or_else(|e| panic!("{e}"))
        else {
            panic!("expected Run");
        };
        assert_eq!(cfg.default_graph, "personal");
        let router = cfg.graph_router();
        let route = |ws| router.graph_for_scoped(None, ws, None);
        assert_eq!(route(None), "personal");
        assert_eq!(route(Some("")), "personal");
        assert_eq!(route(Some("/Users/alice/other")), "personal");
        assert_eq!(route(Some("/Users/alice/workshop")), "personal");
        assert_eq!(route(Some("/Users/alice/work")), "work");
        assert_eq!(route(Some("/Users/alice/work/")), "work");
        assert_eq!(route(Some("/Users/alice/work/other")), "work");
        assert_eq!(route(Some("/Users/alice/work/acme")), "acme");
        assert_eq!(route(Some("/Users/alice/work/acme/crates")), "acme");
        assert_eq!(route(Some("/Users/alice/work/acme2")), "work");
        assert_eq!(route(Some("/Users/alice/sandbox/demo")), "sandbox");
        assert_eq!(route(Some("solo_repo")), "solo");
        assert_eq!(route(Some("solo_repo/sub")), "solo");
        assert_eq!(route(Some("solo_repo2")), "personal");
        assert_eq!(route(Some(r"C:\Projects\Alpha\src")), "alpha");
        assert_eq!(route(Some("C:/Projects/Alpha")), "alpha");
        assert_eq!(route(Some(r"C:\Projects\Alphabet")), "personal");

        let env_sa = BTreeMap::from([
            ("HOME".to_owned(), "/Users/alice".to_owned()),
            ("SUPERALIGNED_GRAPH".to_owned(), "from_sa".to_owned()),
        ]);
        let ParseOutcome::Run(cfg) = parse_args(&args, &env_sa).unwrap_or_else(|e| panic!("{e}"))
        else {
            panic!("expected Run");
        };
        assert_eq!(cfg.default_graph, "from_sa");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn routes_worktrees_and_clones_by_git_repo_identity() {
        let base = std::env::temp_dir().join(format!("sa-route-repo-{}", uuid::Uuid::new_v4()));
        let mkrepo = |dir: &Path, origin: &str| {
            std::fs::create_dir_all(dir.join(".git")).unwrap_or_else(|e| panic!("{e}"));
            std::fs::write(
                dir.join(".git/config"),
                format!("[remote \"origin\"]\n\turl = {origin}\n"),
            )
            .unwrap_or_else(|e| panic!("{e}"));
        };
        let repo = base.join("repos/acme");
        mkrepo(&repo, "git@github.com:acme/acme.git");
        let wt_git = repo.join(".git/worktrees/feat");
        std::fs::create_dir_all(&wt_git).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(wt_git.join("commondir"), "../..").unwrap_or_else(|e| panic!("{e}"));
        let wt = base.join("tmp/wt/feat");
        std::fs::create_dir_all(wt.join("crates")).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(wt.join(".git"), format!("gitdir: {}", wt_git.display()))
            .unwrap_or_else(|e| panic!("{e}"));
        let clone = base.join("elsewhere/acme-copy");
        mkrepo(&clone, "https://github.com/acme/acme");
        let other = base.join("elsewhere/other");
        mkrepo(&other, "https://github.com/acme/other");
        let plain = base.join("plain/dir");
        std::fs::create_dir_all(&plain).unwrap_or_else(|e| panic!("{e}"));

        let router = GraphRouter {
            default_graph: "default".to_owned(),
            workspace_graphs: BTreeMap::from([
                (repo.to_string_lossy().into_owned(), "acme".to_owned()),
                (
                    base.join("tmp/wt/pinned").to_string_lossy().into_owned(),
                    "pinned".to_owned(),
                ),
            ]),
            agent_graphs: BTreeMap::from([("ops".to_owned(), "ops_graph".to_owned())]),
        };
        let route = |p: &Path| router.graph_for_scoped(None, Some(&p.to_string_lossy()), None);
        assert_eq!(route(&wt.join("crates")), "acme");
        assert_eq!(route(&clone), "acme");
        assert_eq!(route(&other), "default");
        assert_eq!(route(&plain), "default");
        assert_eq!(
            router.graph_for_scoped(Some("ops"), Some(&wt.to_string_lossy()), None),
            "ops_graph"
        );

        let pinned = base.join("tmp/wt/pinned");
        std::fs::create_dir_all(&pinned).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(pinned.join(".git"), format!("gitdir: {}", wt_git.display()))
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(route(&pinned), "pinned");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn origin_fallback_ignores_patterns_that_are_not_repo_roots() {
        let base = std::env::temp_dir().join(format!("sa-route-nonroot-{}", uuid::Uuid::new_v4()));
        let mkrepo = |dir: &Path, origin: &str| {
            std::fs::create_dir_all(dir.join(".git")).unwrap_or_else(|e| panic!("{e}"));
            std::fs::write(
                dir.join(".git/config"),
                format!("[remote \"origin\"]\n\turl = {origin}\n"),
            )
            .unwrap_or_else(|e| panic!("{e}"));
        };
        let home = base.join("home");
        mkrepo(&home, "git@github.com:me/dotfiles.git");
        let mono = home.join("repos/mono");
        mkrepo(&mono, "git@github.com:acme/mono.git");
        let api = mono.join("services/api");
        let web = mono.join("web");
        let clone = base.join("elsewhere/mono-copy");
        mkrepo(&clone, "https://github.com/acme/mono");
        let downloads = home.join("Downloads");
        for d in [&api, &web, &downloads] {
            std::fs::create_dir_all(d).unwrap_or_else(|e| panic!("{e}"));
        }

        let router = GraphRouter {
            default_graph: "default".to_owned(),
            workspace_graphs: BTreeMap::from([
                (api.to_string_lossy().into_owned(), "api".to_owned()),
                (
                    home.join("repos").to_string_lossy().into_owned(),
                    "work".to_owned(),
                ),
            ]),
            agent_graphs: BTreeMap::new(),
        };
        let route = |p: &Path| router.graph_for_scoped(None, Some(&p.to_string_lossy()), None);
        assert_eq!(route(&api), "api");
        assert_eq!(route(&web), "work");
        assert_eq!(route(&clone), "default");
        assert_eq!(route(&downloads), "default");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn rejects_invalid_default_graph_or_workspace_target_graph() {
        let (dir, args) = write_cfg("default_graph = \"Bad-Graph\"\n");
        assert!(parse_args(&args, &BTreeMap::new()).is_err());
        let _ = std::fs::remove_dir_all(&dir);

        let (dir, args) = write_cfg("[workspaces]\n\"/work\" = \"Bad-Graph\"\n");
        assert!(parse_args(&args, &BTreeMap::new()).is_err());
        let _ = std::fs::remove_dir_all(&dir);

        let env = BTreeMap::from([("SUPERALIGNED_GRAPH".to_owned(), "INVALID".to_owned())]);
        assert!(parse_args(&[], &env).is_err());
    }

    #[test]
    fn configures_from_minimal_superaligned_env_vars() {
        let env = BTreeMap::from([
            ("HOME".to_owned(), "/nonexistent-home-dir".to_owned()),
            (
                "SUPERALIGNED_URL".to_owned(),
                "http://superaligned:8787".to_owned(),
            ),
            ("SUPERALIGNED_TOKEN".to_owned(), "admin-tok-123".to_owned()),
            (
                "SUPERALIGNED_WORKER_TOKEN".to_owned(),
                "worker-secret-tok".to_owned(),
            ),
            ("SUPERALIGNED_PROVIDER".to_owned(), "openai".to_owned()),
            (
                "SUPERALIGNED_LLM_BASE_URL".to_owned(),
                "https://api.example.com/v1".to_owned(),
            ),
            (
                "SUPERALIGNED_LLM_MODEL".to_owned(),
                "gpt-4.1-mini".to_owned(),
            ),
            (
                "SUPERALIGNED_LLM_API_KEY".to_owned(),
                "sk-env-key".to_owned(),
            ),
            ("SUPERALIGNED_GRAPH".to_owned(), "ops".to_owned()),
            ("SUPERALIGNED_ACLP_PORT".to_owned(), "9888".to_owned()),
            (
                "SUPERALIGNED_WORKER_LISTEN_ADDRESS".to_owned(),
                "0.0.0.0".to_owned(),
            ),
            (
                "SUPERALIGNED_STATE_DIR".to_owned(),
                "/ignored/state".to_owned(),
            ),
            ("SUPERALIGNED_IDLE_FLUSH_MS".to_owned(), "12000".to_owned()),
            (
                "SUPERALIGNED_ALLOW_DM_IN_GROUPS".to_owned(),
                "true".to_owned(),
            ),
            (
                "SUPERALIGNED_CAPTURE_TOOLS".to_owned(),
                "deploy, notify".to_owned(),
            ),
            (
                "SUPERALIGNED_AGENT_GRAPHS".to_owned(),
                r#"{"work":"work_graph"}"#.to_owned(),
            ),
            (
                "SUPERALIGNED_GRAPH_INSTRUCTIONS".to_owned(),
                r#"{"ops":"ignored"}"#.to_owned(),
            ),
        ]);
        let ParseOutcome::Run(cfg) = parse_args(&[], &env).unwrap_or_else(|e| panic!("{e}")) else {
            panic!("expected Run");
        };
        assert_eq!(cfg.server_url, "http://superaligned:8787");
        assert_eq!(cfg.token.stored().as_deref(), Some("admin-tok-123"));
        assert_eq!(cfg.aclp_listen_address, DEFAULT_LISTEN_ADDRESS);
        assert_eq!(cfg.aclp_port, DEFAULT_ACLP_PORT);
        assert_eq!(cfg.aclp_token.as_deref(), Some("worker-secret-tok"));
        assert!(!cfg.allow_dm_in_groups);
        assert!(!cfg.capture_subagents);
        assert_eq!(cfg.default_graph, "ops");
        assert_eq!(
            cfg.state_dir,
            PathBuf::from("/nonexistent-home-dir/.superaligned/worker")
        );
        assert_eq!(cfg.idle_flush, Duration::from_millis(DEFAULT_IDLE_FLUSH_MS));
        assert!(cfg.capture_tools.is_empty());
        assert!(cfg.agent_graphs.is_empty());
        assert!(cfg.graph_instructions.is_empty());
        assert_eq!(
            cfg.provider,
            InferenceProvider::OpenAi {
                base_url: "https://api.example.com/v1".to_owned(),
                model: "gpt-4.1-mini".to_owned(),
                api_key: Some("sk-env-key".to_owned()),
            }
        );

        let aclp_tok_env = BTreeMap::from([
            ("HOME".to_owned(), "/nonexistent-home-dir".to_owned()),
            (
                "SUPERALIGNED_ACLP_TOKEN".to_owned(),
                "aclp-alias-tok".to_owned(),
            ),
        ]);
        let ParseOutcome::Run(cfg) =
            parse_args(&[], &aclp_tok_env).unwrap_or_else(|e| panic!("{e}"))
        else {
            panic!("expected Run");
        };
        assert_eq!(cfg.aclp_token.as_deref(), Some("aclp-alias-tok"));
    }

    #[test]
    fn agent_graphs_take_priority_over_workspace_graphs_and_default_graph() {
        let (dir, args) = write_cfg(
            r#"default_graph = "personal"
aclp_listen_address = "0.0.0.0"
aclp_token = "file-tok"
allow_dm_in_groups = false
capture_subagents = true
capture_tools = ["deploy_prod"]

[workspaces]
"/Users/alice/work" = "work"

[agent_graphs]
work = "work_agent"
main = "personal_main"
"#,
        );
        let env = BTreeMap::from([("HOME".to_owned(), "/Users/alice".to_owned())]);
        let ParseOutcome::Run(cfg) = parse_args(&args, &env).unwrap_or_else(|e| panic!("{e}"))
        else {
            panic!("expected Run");
        };
        let router = cfg.graph_router();
        assert_eq!(cfg.aclp_listen_address, "0.0.0.0");
        assert_eq!(cfg.aclp_token.as_deref(), Some("file-tok"));
        assert!(!cfg.allow_dm_in_groups);
        assert!(cfg.capture_subagents);
        assert_eq!(cfg.capture_tools, vec!["deploy_prod"]);
        assert_eq!(
            router.graph_for_scoped(Some("work"), Some("/Users/alice/work/repo"), Some("repo")),
            "work_agent"
        );
        assert_eq!(
            router.graph_for_scoped(Some("other"), Some("/Users/alice/work/repo"), Some("repo")),
            "work"
        );
        assert_eq!(
            router.graph_for_scoped(Some("other"), Some("/tmp/x"), Some("x")),
            "personal"
        );
        assert_eq!(
            router.graph_for_scoped(Some("MAIN"), None, None),
            "personal_main"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_probe_subcommand_and_import_session_workspace_flags() {
        let env = BTreeMap::from([("SUPERALIGNED_ACLP_PORT".to_owned(), "9876".to_owned())]);
        assert_eq!(
            parse_args(&["probe".to_owned()], &env),
            Ok(ParseOutcome::Probe {
                url: "http://127.0.0.1:8788/healthz".to_owned(),
                state_dir: None,
            })
        );
        assert_eq!(
            parse_args(
                &["probe".to_owned(), "--port".to_owned(), "8899".to_owned()],
                &env
            ),
            Ok(ParseOutcome::Probe {
                url: "http://127.0.0.1:8899/healthz".to_owned(),
                state_dir: None,
            })
        );
        assert_eq!(
            parse_args(
                &[
                    "probe".to_owned(),
                    "--aclp-port".to_owned(),
                    "8900".to_owned()
                ],
                &env
            ),
            Ok(ParseOutcome::Probe {
                url: "http://127.0.0.1:8900/healthz".to_owned(),
                state_dir: None,
            })
        );
        assert_eq!(
            parse_args(
                &[
                    "probe".to_owned(),
                    "--url".to_owned(),
                    "http://127.0.0.1:8788/readyz".to_owned(),
                    "--state-dir".to_owned(),
                    "/tmp/state".to_owned()
                ],
                &BTreeMap::new()
            ),
            Ok(ParseOutcome::Probe {
                url: "http://127.0.0.1:8788/readyz".to_owned(),
                state_dir: Some(PathBuf::from("/tmp/state")),
            })
        );

        let args: Vec<String> = [
            "import",
            "--graph",
            "ops",
            "--session-key",
            "agent:main:whatsapp:dm:42",
            "--workspace",
            "openclaw:dm:main",
            "history.md",
        ]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
        let Ok(ParseOutcome::Import {
            graph,
            paths,
            session_key,
            workspace,
            ..
        }) = parse_args(&args, &BTreeMap::new())
        else {
            panic!("expected Import");
        };
        assert_eq!(graph, "ops");
        assert_eq!(paths, ["history.md"]);
        assert_eq!(session_key.as_deref(), Some("agent:main:whatsapp:dm:42"));
        assert_eq!(workspace.as_deref(), Some("openclaw:dm:main"));
    }

    #[test]
    fn expands_tilde_with_userprofile_homedrive_and_backslash() {
        let userprofile_env =
            BTreeMap::from([("USERPROFILE".to_owned(), r"C:\Users\alice".to_owned())]);
        assert_eq!(
            expand("~", &userprofile_env),
            PathBuf::from(r"C:\Users\alice")
        );
        assert_eq!(
            expand(r"~\.superaligned\worker", &userprofile_env),
            Path::new(r"C:\Users\alice").join(r".superaligned\worker")
        );
        assert_eq!(
            expand("~/.superaligned/worker", &userprofile_env),
            Path::new(r"C:\Users\alice").join(".superaligned/worker")
        );
        assert_eq!(
            expand("~other/dir", &userprofile_env),
            PathBuf::from("~other/dir")
        );

        let homedrive_env = BTreeMap::from([
            ("HOME".to_owned(), "   ".to_owned()),
            ("HomeDrive".to_owned(), "C:".to_owned()),
            ("homepath".to_owned(), r"\Users\bob".to_owned()),
        ]);
        assert_eq!(
            expand_for(r"~\spool", &homedrive_env, aclp_hooks::Platform::Windows),
            Path::new(r"C:\Users\bob").join("spool")
        );
        assert_eq!(
            expand_for(r"~\spool", &homedrive_env, aclp_hooks::Platform::Linux),
            PathBuf::from(r"~\spool")
        );

        let precedence_env = BTreeMap::from([
            ("HOME".to_owned(), "/msys/home/alice".to_owned()),
            ("USERPROFILE".to_owned(), r"C:\Users\alice".to_owned()),
            ("HOMEDRIVE".to_owned(), "D:".to_owned()),
            ("HOMEPATH".to_owned(), r"\Users\alt".to_owned()),
        ]);
        assert_eq!(
            expand_for("~/spool", &precedence_env, aclp_hooks::Platform::Windows),
            Path::new(r"C:\Users\alice").join("spool")
        );
        assert_eq!(
            expand_for("~/spool", &precedence_env, aclp_hooks::Platform::Linux),
            Path::new("/msys/home/alice").join("spool")
        );
        assert_eq!(
            expand("~/spool", &precedence_env),
            expand_for("~/spool", &precedence_env, aclp_hooks::Platform::current())
        );

        let blank_shadow_env = BTreeMap::from([
            ("USERPROFILE".to_owned(), "  ".to_owned()),
            ("UserProfile".to_owned(), r"C:\Users\mixed".to_owned()),
            ("HOME".to_owned(), "/msys/home/alice".to_owned()),
        ]);
        assert_eq!(
            expand_for("~", &blank_shadow_env, aclp_hooks::Platform::Windows),
            PathBuf::from(r"C:\Users\mixed")
        );
        assert_eq!(
            expand_for("~", &blank_shadow_env, aclp_hooks::Platform::MacOs),
            PathBuf::from("/msys/home/alice")
        );

        let partial_drive_env = BTreeMap::from([
            ("HOMEDRIVE".to_owned(), "C:".to_owned()),
            ("Home".to_owned(), r"C:\Users\fallback".to_owned()),
        ]);
        assert_eq!(
            expand_for("~", &partial_drive_env, aclp_hooks::Platform::Windows),
            PathBuf::from(r"C:\Users\fallback")
        );
        assert_eq!(
            expand_for("~", &partial_drive_env, aclp_hooks::Platform::Linux),
            PathBuf::from("~")
        );

        let (dir, args) =
            write_cfg("state_dir = '~\\spool'\n\n[workspaces]\n'~\\sandbox' = \"sandbox\"\n");
        let ParseOutcome::Run(cfg) =
            parse_args(&args, &userprofile_env).unwrap_or_else(|e| panic!("{e}"))
        else {
            panic!("expected Run");
        };
        assert_eq!(cfg.state_dir, Path::new(r"C:\Users\alice").join("spool"));
        assert_eq!(
            cfg.graph_router()
                .graph_for_scoped(None, Some(r"C:\Users\alice\sandbox\repo"), None),
            "sandbox"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn concurrency_defaults_file_env_cli_and_validation() {
        let env = BTreeMap::new();
        let Ok(ParseOutcome::Run(passthrough)) = parse_args(&[], &env) else {
            panic!("expected Run");
        };
        assert_eq!(passthrough.max_concurrency, None);
        assert_eq!(passthrough.effective_max_concurrency(), 8);

        let Ok(ParseOutcome::Run(openai)) = parse_args(
            &[
                "--provider".to_owned(),
                "openai".to_owned(),
                "--llm-base-url".to_owned(),
                "http://127.0.0.1:8080/v1".to_owned(),
                "--llm-model".to_owned(),
                "gpt-4.1-mini".to_owned(),
            ],
            &env,
        ) else {
            panic!("expected Run");
        };
        assert_eq!(openai.effective_max_concurrency(), 8);

        let Ok(ParseOutcome::Run(harness)) =
            parse_args(&["--provider".to_owned(), "codex".to_owned()], &env)
        else {
            panic!("expected Run");
        };
        assert_eq!(harness.effective_max_concurrency(), 4);

        let (dir_main, args_main) = write_cfg("max_concurrency = 6\nconcurrency = 2\n");
        let Ok(ParseOutcome::Run(cfg_main)) = parse_args(&args_main, &env) else {
            panic!("expected Run");
        };
        assert_eq!(cfg_main.max_concurrency, Some(6));
        assert_eq!(cfg_main.effective_max_concurrency(), 6);

        let env_both = BTreeMap::from([(
            "SUPERALIGNED_WORKER_MAX_CONCURRENCY".to_owned(),
            "7".to_owned(),
        )]);
        let Ok(ParseOutcome::Run(cfg_sa)) = parse_args(&args_main, &env_both) else {
            panic!("expected Run");
        };
        assert_eq!(cfg_sa.max_concurrency, Some(7));

        let mut cli_args = args_main.clone();
        cli_args.extend(["--concurrency".to_owned(), "3".to_owned()]);
        let Ok(ParseOutcome::Run(cfg_cli)) = parse_args(&cli_args, &env_both) else {
            panic!("expected Run");
        };
        assert_eq!(cfg_cli.max_concurrency, Some(3));
        let _ = std::fs::remove_dir_all(&dir_main);

        let (dir_alias, args_alias) = write_cfg("concurrency = 3\n");
        let Ok(ParseOutcome::Run(cfg_alias)) = parse_args(&args_alias, &env) else {
            panic!("expected Run");
        };
        assert_eq!(cfg_alias.max_concurrency, Some(3));
        let _ = std::fs::remove_dir_all(&dir_alias);

        let import_args: Vec<String> = ["import", "--concurrency", "6", "a.md", "b.md"]
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        let Ok(ParseOutcome::Import { cfg, paths, .. }) = parse_args(&import_args, &env) else {
            panic!("expected Import");
        };
        assert_eq!(cfg.max_concurrency, Some(6));
        assert_eq!(paths, ["a.md", "b.md"]);

        for body in [
            "max_concurrency = 0\n",
            "concurrency = 0\n",
            "max_concurrency = -1\n",
            "concurrency = -2\n",
        ] {
            let (dir_bad, args_bad) = write_cfg(body);
            assert!(
                parse_args(&args_bad, &env).is_err(),
                "{body} should be rejected"
            );
            let _ = std::fs::remove_dir_all(&dir_bad);
        }
        assert!(parse_args(&["--concurrency".to_owned(), "0".to_owned()], &env).is_err());
        assert!(
            parse_args(
                &[
                    "import".to_owned(),
                    "--concurrency".to_owned(),
                    "0".to_owned(),
                    "a.md".to_owned()
                ],
                &env
            )
            .is_err()
        );
        let bad_env = BTreeMap::from([(
            "SUPERALIGNED_WORKER_MAX_CONCURRENCY".to_owned(),
            "0".to_owned(),
        )]);
        assert!(parse_args(&[], &bad_env).is_err());
    }

    #[test]
    fn session_rules_are_on_until_the_file_the_environment_or_the_flag_says_otherwise() {
        let read = |args: &[String], env: &BTreeMap<String, String>| match parse_args(args, env) {
            Ok(ParseOutcome::Run(cfg)) => cfg.session_rules,
            _ => panic!("expected Run"),
        };
        let empty = BTreeMap::new();
        assert!(read(&[], &empty));
        let (dir, mut args) = write_cfg("session_rules = false\n");
        assert!(!read(&args, &empty));
        let env = BTreeMap::from([("SUPERALIGNED_SESSION_RULES".to_owned(), "true".to_owned())]);
        assert!(read(&args, &env));
        args.extend(["--session-rules".to_owned(), "false".to_owned()]);
        assert!(!read(&args, &env));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_injection_budget_feature_toggles_and_curator_config_from_toml_env_and_cli() {
        let empty = BTreeMap::new();
        let Ok(ParseOutcome::Run(defaults)) = parse_args(&[], &empty) else {
            panic!("expected Run");
        };
        assert_eq!(defaults.inject_max_items, 3);
        assert_eq!(defaults.inject_max_tokens, 300);
        assert!((defaults.inject_min_score - DEFAULT_INJECT_MIN_SCORE).abs() < f64::EPSILON);
        assert_eq!(defaults.inject_playbook_max_tokens, 600);
        assert_eq!(defaults.session_dedup_turns, 0);
        assert_eq!(
            defaults.pretool_max_injections,
            DEFAULT_PRETOOL_MAX_INJECTIONS
        );
        assert!(defaults.mid_turn_injection);
        assert!(defaults.session_dedup);
        assert!(defaults.strict_workspace);
        assert_eq!(defaults.min_relevance, None);
        assert!(defaults.holdout_rate.abs() < f64::EPSILON);
        assert!(defaults.usefulness_signal);
        assert_eq!(defaults.curator.mode, CuratorMode::Off);
        assert_eq!(defaults.curator.timeout_ms, DEFAULT_CURATOR_TIMEOUT_MS);
        assert_eq!(defaults.curator.max_items, DEFAULT_CURATOR_MAX_ITEMS);
        assert_eq!(defaults.curator.max_tokens, DEFAULT_CURATOR_MAX_TOKENS);
        assert_eq!(defaults.curator.ttl_secs, DEFAULT_CURATOR_TTL_SECS);
        assert_eq!(
            defaults.curator.min_interval_ms,
            DEFAULT_CURATOR_MIN_INTERVAL_MS
        );
        assert_eq!(
            defaults.curator.candidate_limit,
            DEFAULT_CURATOR_CANDIDATE_LIMIT
        );

        let (dir_openai, args_openai) = write_cfg(
            r#"provider = "openai"
llm_base_url = "http://127.0.0.1:8080/v1"
llm_model = "gpt-4.1-mini"
llm_api_key = "sk-top"
"#,
        );
        let Ok(ParseOutcome::Run(openai_cfg)) = parse_args(&args_openai, &empty) else {
            panic!("expected Run");
        };
        assert_eq!(openai_cfg.curator.mode, CuratorMode::Off);
        assert_eq!(
            openai_cfg.curator.base_url.as_deref(),
            Some("http://127.0.0.1:8080/v1")
        );
        assert_eq!(openai_cfg.curator.model.as_deref(), Some("gpt-4.1-mini"));
        assert_eq!(openai_cfg.curator.api_key.as_deref(), Some("sk-top"));
        let _ = std::fs::remove_dir_all(&dir_openai);

        let (dir_full, args_full) = write_cfg(
            r#"inject_max_items = 6
inject_max_tokens = 900
inject_min_score = 1.1
inject_playbook_max_tokens = 700
session_dedup_turns = 12
pretool_max_injections = 4
mid_turn_injection = false
session_dedup = false
strict_workspace = false
min_relevance = 0.35
holdout_rate = 0.05
usefulness_signal = false

[curator]
mode = "on"
base_url = "http://127.0.0.1:9999/v1"
model = "curate-mini"
api_key = "sk-cur"
timeout_ms = 4000
max_items = 2
max_tokens = 300
ttl_secs = 120
min_interval_ms = 500
candidate_limit = 12
"#,
        );
        let Ok(ParseOutcome::Run(toml_cfg)) = parse_args(&args_full, &empty) else {
            panic!("expected Run");
        };
        assert_eq!(toml_cfg.inject_max_items, 6);
        assert_eq!(toml_cfg.inject_max_tokens, 900);
        assert!((toml_cfg.inject_min_score - 1.1).abs() < f64::EPSILON);
        assert_eq!(toml_cfg.inject_playbook_max_tokens, 700);
        assert_eq!(toml_cfg.session_dedup_turns, 12);
        assert_eq!(toml_cfg.pretool_max_injections, 4);
        assert!(!toml_cfg.mid_turn_injection);
        assert!(!toml_cfg.session_dedup);
        assert!(!toml_cfg.strict_workspace);
        assert_eq!(toml_cfg.min_relevance, Some(0.35));
        assert!((toml_cfg.holdout_rate - 0.05).abs() < f64::EPSILON);
        assert!(!toml_cfg.usefulness_signal);
        assert_eq!(toml_cfg.curator.mode, CuratorMode::Async);
        assert_eq!(
            toml_cfg.curator.base_url.as_deref(),
            Some("http://127.0.0.1:9999/v1")
        );
        assert_eq!(toml_cfg.curator.model.as_deref(), Some("curate-mini"));
        assert_eq!(toml_cfg.curator.api_key.as_deref(), Some("sk-cur"));
        assert_eq!(toml_cfg.curator.timeout_ms, 4000);
        assert_eq!(toml_cfg.curator.max_items, 2);
        assert_eq!(toml_cfg.curator.max_tokens, 300);
        assert_eq!(toml_cfg.curator.ttl_secs, 120);
        assert_eq!(toml_cfg.curator.min_interval_ms, 500);
        assert_eq!(toml_cfg.curator.candidate_limit, 12);

        let env = BTreeMap::from([
            ("SUPERALIGNED_INJECT_MAX_ITEMS".to_owned(), "5".to_owned()),
            (
                "SUPERALIGNED_INJECT_MAX_TOKENS".to_owned(),
                "750".to_owned(),
            ),
            (
                "SUPERALIGNED_INJECT_MIN_SCORE".to_owned(),
                "1.25".to_owned(),
            ),
            (
                "SUPERALIGNED_MID_TURN_INJECTION".to_owned(),
                "true".to_owned(),
            ),
            ("SUPERALIGNED_SESSION_DEDUP".to_owned(), "1".to_owned()),
            (
                "SUPERALIGNED_INJECT_PLAYBOOK_MAX_TOKENS".to_owned(),
                "800".to_owned(),
            ),
            (
                "SUPERALIGNED_SESSION_DEDUP_TURNS".to_owned(),
                "6".to_owned(),
            ),
            (
                "SUPERALIGNED_PRETOOL_MAX_INJECTIONS".to_owned(),
                "3".to_owned(),
            ),
            (
                "SUPERALIGNED_STRICT_WORKSPACE".to_owned(),
                "true".to_owned(),
            ),
            ("SUPERALIGNED_MIN_RELEVANCE".to_owned(), "0.42".to_owned()),
            ("SUPERALIGNED_HOLDOUT_RATE".to_owned(), "0.1".to_owned()),
            (
                "SUPERALIGNED_USEFULNESS_SIGNAL".to_owned(),
                "true".to_owned(),
            ),
            ("SUPERALIGNED_CURATOR_MODE".to_owned(), "0".to_owned()),
            (
                "SUPERALIGNED_CURATOR_BASE_URL".to_owned(),
                "http://127.0.0.1:7777/v1".to_owned(),
            ),
            (
                "SUPERALIGNED_CURATOR_MODEL".to_owned(),
                "env-model".to_owned(),
            ),
            (
                "SUPERALIGNED_CURATOR_API_KEY".to_owned(),
                "sk-env".to_owned(),
            ),
        ]);
        let Ok(ParseOutcome::Run(env_cfg)) = parse_args(&args_full, &env) else {
            panic!("expected Run");
        };
        assert_eq!(env_cfg.inject_max_items, 5);
        assert_eq!(env_cfg.inject_max_tokens, 750);
        assert!((env_cfg.inject_min_score - 1.25).abs() < f64::EPSILON);
        assert_eq!(env_cfg.inject_playbook_max_tokens, 800);
        assert_eq!(env_cfg.session_dedup_turns, 6);
        assert_eq!(env_cfg.pretool_max_injections, 3);
        assert!(env_cfg.mid_turn_injection);
        assert!(env_cfg.session_dedup);
        assert!(env_cfg.strict_workspace);
        assert_eq!(env_cfg.min_relevance, Some(0.42));
        assert!((env_cfg.holdout_rate - 0.1).abs() < f64::EPSILON);
        assert!(env_cfg.usefulness_signal);
        assert_eq!(env_cfg.curator.mode, CuratorMode::Off);
        assert_eq!(
            env_cfg.curator.base_url.as_deref(),
            Some("http://127.0.0.1:7777/v1")
        );
        assert_eq!(env_cfg.curator.model.as_deref(), Some("env-model"));
        assert_eq!(env_cfg.curator.api_key.as_deref(), Some("sk-env"));

        let mut cli_args = args_full.clone();
        cli_args.extend(
            [
                "--inject-max-items",
                "3",
                "--inject-max-tokens",
                "400",
                "--inject-min-score",
                "0.0",
                "--mid-turn-injection",
                "false",
                "--session-dedup",
                "false",
                "--inject-playbook-max-tokens",
                "300",
                "--session-dedup-turns",
                "0",
                "--pretool-max-injections",
                "0",
                "--strict-workspace",
                "false",
                "--min-relevance",
                "0.0",
                "--holdout-rate",
                "0.5",
                "--usefulness-signal",
                "false",
                "--curator-mode",
                "1",
                "--curator-min-interval-ms",
                "0",
            ]
            .into_iter()
            .map(str::to_owned),
        );
        let Ok(ParseOutcome::Run(cli_cfg)) = parse_args(&cli_args, &env) else {
            panic!("expected Run");
        };
        assert_eq!(cli_cfg.inject_max_items, 3);
        assert_eq!(cli_cfg.inject_max_tokens, 400);
        assert!(cli_cfg.inject_min_score.abs() < f64::EPSILON);
        assert_eq!(cli_cfg.inject_playbook_max_tokens, 300);
        assert_eq!(cli_cfg.session_dedup_turns, 0);
        assert_eq!(cli_cfg.pretool_max_injections, 0);
        assert!(!cli_cfg.mid_turn_injection);
        assert!(!cli_cfg.session_dedup);
        assert!(!cli_cfg.strict_workspace);
        assert_eq!(cli_cfg.min_relevance, Some(0.0));
        assert!((cli_cfg.holdout_rate - 0.5).abs() < f64::EPSILON);
        assert!(!cli_cfg.usefulness_signal);
        assert_eq!(cli_cfg.curator.mode, CuratorMode::Async);
        assert_eq!(cli_cfg.curator.min_interval_ms, 0);

        let mut env_sub = env.clone();
        env_sub.insert(
            "SUPERALIGNED_CAPTURE_SUBAGENTS".to_owned(),
            "true".to_owned(),
        );
        let Ok(ParseOutcome::Run(sub_env_cfg)) = parse_args(&[], &env_sub) else {
            panic!("expected Run");
        };
        assert!(sub_env_cfg.capture_subagents);

        let Ok(ParseOutcome::Run(sub_cli_cfg)) =
            parse_args(&["--capture-subagents".to_owned()], &env)
        else {
            panic!("expected Run");
        };
        assert!(sub_cli_cfg.capture_subagents);
        let _ = std::fs::remove_dir_all(&dir_full);

        for raw in ["off", "false", "0"] {
            assert_eq!(CuratorMode::parse(raw), Some(CuratorMode::Off));
        }
        for raw in ["async", "on", "true", "1"] {
            assert_eq!(CuratorMode::parse(raw), Some(CuratorMode::Async));
        }
        assert_eq!(CuratorMode::parse("sync"), None);

        assert!(parse_args(&["--min-relevance".to_owned(), "1.5".to_owned()], &empty).is_err());
        assert!(parse_args(&["--min-relevance".to_owned(), "-0.1".to_owned()], &empty).is_err());
        assert!(
            parse_args(
                &["--inject-min-score".to_owned(), "-0.1".to_owned()],
                &empty
            )
            .is_err()
        );
        assert!(parse_args(&["--inject-min-score".to_owned(), "NaN".to_owned()], &empty).is_err());
        assert!(parse_args(&["--inject-min-score".to_owned(), "inf".to_owned()], &empty).is_err());
        let (dir_bad_score, args_bad_score) = write_cfg("inject_min_score = -0.5\n");
        assert!(parse_args(&args_bad_score, &empty).is_err());
        let _ = std::fs::remove_dir_all(&dir_bad_score);
        assert!(parse_args(&["--holdout-rate".to_owned(), "0.6".to_owned()], &empty).is_err());
        let (dir_bad, args_bad) = write_cfg("holdout_rate = 0.9\n");
        assert!(parse_args(&args_bad, &empty).is_err());
        let _ = std::fs::remove_dir_all(&dir_bad);
        assert!(parse_args(&["--inject-max-items".to_owned(), "0".to_owned()], &empty).is_err());
        assert!(
            parse_args(
                &["--mid-turn-injection".to_owned(), "maybe".to_owned()],
                &empty
            )
            .is_err()
        );
        assert!(parse_args(&["--curator-mode".to_owned(), "sync".to_owned()], &empty).is_err());

        let (dir_iso, args_iso) = write_cfg(
            r#"provider = "openai"
llm_base_url = "http://127.0.0.1:8080/v1"
llm_model = "gpt-4.1-mini"
llm_api_key = "sk-primary-secret"

[curator]
base_url = "http://127.0.0.1:9090/v1"
model = "local-curator"
"#,
        );
        let Ok(ParseOutcome::Run(iso_cfg)) = parse_args(&args_iso, &empty) else {
            panic!("expected Run");
        };
        assert_eq!(iso_cfg.curator.mode, CuratorMode::Off);
        assert_eq!(iso_cfg.curator.api_key, None);
        let _ = std::fs::remove_dir_all(&dir_iso);

        assert!(parse_args(&["--curator-mode".to_owned(), "async".to_owned()], &empty).is_err());
        assert!(
            parse_args(
                &[
                    "--curator-mode".to_owned(),
                    "async".to_owned(),
                    "--curator-base-url".to_owned(),
                    "http://127.0.0.1:8080/v1".to_owned(),
                ],
                &empty
            )
            .is_err()
        );

        let with_creds = format!("http://{}:{}@127.0.0.1:8080/v1", "alice", "pw");
        for bad_url in [
            "file:///etc/passwd",
            "ftp://127.0.0.1:8080/v1",
            with_creds.as_str(),
            "http://127.0.0.1:8080/v1#frag",
            "not-a-url",
        ] {
            assert!(
                parse_args(
                    &[
                        "--curator-mode".to_owned(),
                        "async".to_owned(),
                        "--curator-base-url".to_owned(),
                        bad_url.to_owned(),
                        "--curator-model".to_owned(),
                        "m1".to_owned(),
                    ],
                    &empty
                )
                .is_err(),
                "{bad_url} should be rejected"
            );
        }
    }

    #[test]
    fn cloud_json_fallback_populates_server_url_and_origin_matched_token() {
        let dir = std::env::temp_dir().join(format!(
            "superaligned-worker-cloud-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let sa_dir = dir.join(".superaligned");
        std::fs::create_dir_all(&sa_dir).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(
            sa_dir.join("cloud.json"),
            r#"{"url":"https://platform.superaligned.to","token":"sa_pat_worker_123"}"#,
        )
        .unwrap_or_else(|e| panic!("{e}"));

        let home_env = BTreeMap::from([("HOME".to_owned(), dir.to_string_lossy().into_owned())]);
        let ParseOutcome::Run(cfg) = parse_args(&[], &home_env).unwrap_or_else(|e| panic!("{e}"))
        else {
            panic!("expected Run");
        };
        assert_eq!(cfg.server_url, "https://platform.superaligned.to");
        assert_eq!(cfg.token.stored().as_deref(), Some("sa_pat_worker_123"));

        let legacy_url_env = BTreeMap::from([
            ("HOME".to_owned(), dir.to_string_lossy().into_owned()),
            (
                "SUPERALIGNED_URL".to_owned(),
                "https://app.superaligned.to".to_owned(),
            ),
        ]);
        let ParseOutcome::Run(legacy_url_cfg) =
            parse_args(&[], &legacy_url_env).unwrap_or_else(|e| panic!("{e}"))
        else {
            panic!("expected Run");
        };
        assert_eq!(legacy_url_cfg.server_url, "https://app.superaligned.to");
        assert_eq!(
            legacy_url_cfg.token.stored().as_deref(),
            Some("sa_pat_worker_123")
        );

        let other_host_env = BTreeMap::from([
            ("HOME".to_owned(), dir.to_string_lossy().into_owned()),
            (
                "SUPERALIGNED_URL".to_owned(),
                "http://127.0.0.1:8787".to_owned(),
            ),
        ]);
        let ParseOutcome::Run(local_cfg) =
            parse_args(&[], &other_host_env).unwrap_or_else(|e| panic!("{e}"))
        else {
            panic!("expected Run");
        };
        assert_eq!(local_cfg.server_url, "http://127.0.0.1:8787");
        assert_eq!(local_cfg.token.stored(), None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cloud_json_fallback_is_ignored_when_inactive() {
        let dir = std::env::temp_dir().join(format!(
            "superaligned-worker-cloud-off-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let sa_dir = dir.join(".superaligned");
        std::fs::create_dir_all(&sa_dir).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(
            sa_dir.join("cloud.json"),
            r#"{"url":"https://platform.superaligned.to","token":"sa_pat_worker_123","active":false}"#,
        )
        .unwrap_or_else(|e| panic!("{e}"));

        let home_env = BTreeMap::from([("HOME".to_owned(), dir.to_string_lossy().into_owned())]);
        let ParseOutcome::Run(cfg) = parse_args(&[], &home_env).unwrap_or_else(|e| panic!("{e}"))
        else {
            panic!("expected Run");
        };
        assert_ne!(cfg.server_url, "https://platform.superaligned.to");
        assert_eq!(cfg.token.stored(), None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_app_cloud_json_matches_platform_server_url() {
        let dir = std::env::temp_dir().join(format!(
            "superaligned-worker-cloud-legacy-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let sa_dir = dir.join(".superaligned");
        std::fs::create_dir_all(&sa_dir).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(
            sa_dir.join("cloud.json"),
            r#"{"url":"https://app.superaligned.to","token":"sa_pat_worker_legacy"}"#,
        )
        .unwrap_or_else(|e| panic!("{e}"));

        let env = BTreeMap::from([
            ("HOME".to_owned(), dir.to_string_lossy().into_owned()),
            (
                "SUPERALIGNED_URL".to_owned(),
                "https://platform.superaligned.to".to_owned(),
            ),
        ]);
        let ParseOutcome::Run(cfg) = parse_args(&[], &env).unwrap_or_else(|e| panic!("{e}")) else {
            panic!("expected Run");
        };
        assert_eq!(cfg.server_url, "https://platform.superaligned.to");
        assert_eq!(cfg.token.stored().as_deref(), Some("sa_pat_worker_legacy"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn workspace_graphs_and_graph_instructions_aliases_parse_and_merge_with_canonical_tables() {
        let (dir, args) = write_cfg(
            r#"default_graph = "default"

[workspace_graphs]
"/tmp/a" = "work"
"/tmp/shared" = "work"

[workspaces]
"/tmp/shared" = "ops"
"/tmp/b" = "personal"

[graph_instructions]
work = "extract decisions"

[graph_instructions.notes]
instructions = "keep notes concise"

[graphs.ops]
instructions = "track deploys"
"#,
        );
        let env = BTreeMap::new();
        let ParseOutcome::Run(cfg) = parse_args(&args, &env).unwrap_or_else(|e| panic!("{e}"))
        else {
            panic!("expected Run");
        };
        assert_eq!(
            cfg.workspace_graphs.get("/tmp/a").map(String::as_str),
            Some("work")
        );
        assert_eq!(
            cfg.workspace_graphs.get("/tmp/shared").map(String::as_str),
            Some("ops")
        );
        assert_eq!(
            cfg.workspace_graphs.get("/tmp/b").map(String::as_str),
            Some("personal")
        );
        assert_eq!(
            cfg.graph_instructions.get("work").map(String::as_str),
            Some("extract decisions")
        );
        assert_eq!(
            cfg.graph_instructions.get("notes").map(String::as_str),
            Some("keep notes concise")
        );
        assert_eq!(
            cfg.graph_instructions.get("ops").map(String::as_str),
            Some("track deploys")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn anthropic_provider_supports_defaults_alias_and_api_key_precedence() {
        let empty = BTreeMap::new();
        let Ok(ParseOutcome::Run(default_cfg)) =
            parse_args(&["--provider".to_owned(), "anthropic".to_owned()], &empty)
        else {
            panic!("expected Run");
        };
        assert_eq!(
            default_cfg.provider,
            InferenceProvider::Anthropic {
                base_url: DEFAULT_ANTHROPIC_BASE_URL.to_owned(),
                model: DEFAULT_ANTHROPIC_MODEL.to_owned(),
                api_key: None,
            }
        );
        assert_eq!(default_cfg.effective_max_concurrency(), 8);
        assert_eq!(default_cfg.curator.mode, CuratorMode::Off);

        let env_anth = BTreeMap::from([("ANTHROPIC_API_KEY".to_owned(), "sk-ant-env".to_owned())]);
        let Ok(ParseOutcome::Run(alias_cfg)) = parse_args(
            &["--provider".to_owned(), "claude-api".to_owned()],
            &env_anth,
        ) else {
            panic!("expected Run");
        };
        assert_eq!(
            alias_cfg.provider,
            InferenceProvider::Anthropic {
                base_url: DEFAULT_ANTHROPIC_BASE_URL.to_owned(),
                model: DEFAULT_ANTHROPIC_MODEL.to_owned(),
                api_key: Some("sk-ant-env".to_owned()),
            }
        );

        let (dir, args) = write_cfg(
            r#"provider = "anthropic"
llm_base_url = "https://proxy.anthropic.local"
llm_model = "claude-sonnet-4-6"
llm_api_key = "sk-ant-file"
"#,
        );
        let Ok(ParseOutcome::Run(file_cfg)) = parse_args(&args, &env_anth) else {
            panic!("expected Run");
        };
        assert_eq!(
            file_cfg.provider,
            InferenceProvider::Anthropic {
                base_url: "https://proxy.anthropic.local".to_owned(),
                model: "claude-sonnet-4-6".to_owned(),
                api_key: Some("sk-ant-file".to_owned()),
            }
        );

        let env_override = BTreeMap::from([
            ("ANTHROPIC_API_KEY".to_owned(), "sk-ant-env".to_owned()),
            (
                "SUPERALIGNED_LLM_API_KEY".to_owned(),
                "sk-ant-super".to_owned(),
            ),
        ]);
        let Ok(ParseOutcome::Run(override_cfg)) = parse_args(&args, &env_override) else {
            panic!("expected Run");
        };
        assert_eq!(
            override_cfg.provider,
            InferenceProvider::Anthropic {
                base_url: "https://proxy.anthropic.local".to_owned(),
                model: "claude-sonnet-4-6".to_owned(),
                api_key: Some("sk-ant-super".to_owned()),
            }
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
