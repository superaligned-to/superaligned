use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;

pub const DEFAULT_SERVER_URL: &str = "http://127.0.0.1:8787";
pub const DEFAULT_LISTEN_ADDRESS: &str = "127.0.0.1";
pub const DEFAULT_ACLP_PORT: u16 = 8788;
pub const DEFAULT_STATE_DIR: &str = "~/.superaligned/worker";
pub const DEFAULT_IDLE_FLUSH_MS: u64 = 30_000;
pub const DEFAULT_GRAPH: &str = "default";
pub const DEFAULT_CONFIG: &str = "~/.superaligned/worker.toml";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HarnessKind {
    ClaudeCode,
    Codex,
    OpenCode,
    Antigravity,
    Pi,
    Plasma,
    Gemini,
    Cursor,
    Amp,
    Goose,
    Copilot,
}

impl HarnessKind {
    pub const ALL: [Self; 11] = [
        Self::ClaudeCode,
        Self::Codex,
        Self::OpenCode,
        Self::Antigravity,
        Self::Pi,
        Self::Plasma,
        Self::Gemini,
        Self::Cursor,
        Self::Amp,
        Self::Goose,
        Self::Copilot,
    ];

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "claude-code" | "claude" => Some(Self::ClaudeCode),
            "codex" => Some(Self::Codex),
            "opencode" => Some(Self::OpenCode),
            "antigravity" | "agy" => Some(Self::Antigravity),
            "pi" | "pi-coding-agent" => Some(Self::Pi),
            "plasma" => Some(Self::Plasma),
            "gemini" | "gemini-cli" => Some(Self::Gemini),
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
            Self::Gemini => "gemini",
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
            Self::Gemini => "gemini",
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
    Harness {
        kind: HarnessKind,
        model: Option<String>,
        bin: Option<String>,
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
    pub fn graph_for(&self, workspace: Option<&str>) -> &str {
        resolve_graph(&self.default_graph, &self.workspace_graphs, workspace)
    }

    #[must_use]
    pub fn graph_for_session(&self, path: Option<&str>, name: Option<&str>) -> &str {
        resolve_graph_session(&self.default_graph, &self.workspace_graphs, path, name)
    }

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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkerConfig {
    pub server_url: String,
    pub token: Option<String>,
    pub provider: InferenceProvider,
    pub default_graph: String,
    pub workspace_graphs: BTreeMap<String, String>,
    pub agent_graphs: BTreeMap<String, String>,
    pub graph_instructions: BTreeMap<String, String>,
    pub aclp_listen_address: String,
    pub aclp_port: u16,
    pub aclp_token: Option<String>,
    pub allow_dm_in_groups: bool,
    pub capture_tools: Vec<String>,
    pub state_dir: PathBuf,
    pub idle_flush: Duration,
    pub max_concurrency: Option<usize>,
}

impl WorkerConfig {
    #[must_use]
    pub fn graph_for(&self, workspace: Option<&str>) -> &str {
        resolve_graph(&self.default_graph, &self.workspace_graphs, workspace)
    }

    #[must_use]
    pub fn graph_for_session(&self, path: Option<&str>, name: Option<&str>) -> &str {
        resolve_graph_session(&self.default_graph, &self.workspace_graphs, path, name)
    }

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
            InferenceProvider::OpenAi { .. } | InferenceProvider::Passthrough => {
                crate::concurrency::DEFAULT_API_MAX_CONCURRENCY
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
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
        aclp_port: u16,
        dry: bool,
    },
    Probe {
        url: String,
    },
    Check(Box<WorkerConfig>),
    Help,
    Version,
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
    capture_tools: Vec<String>,
    state_dir: Option<String>,
    idle_flush_ms: Option<u64>,
    max_concurrency: Option<usize>,
    concurrency: Option<usize>,
    default_graph: Option<String>,
    workspaces: BTreeMap<String, String>,
    agent_graphs: BTreeMap<String, String>,
    graphs: BTreeMap<String, GraphFileConfig>,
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

fn resolve_graph<'a>(
    default_graph: &'a str,
    workspace_graphs: &'a BTreeMap<String, String>,
    workspace: Option<&str>,
) -> &'a str {
    workspace
        .and_then(|w| match_workspace(workspace_graphs, w))
        .unwrap_or(default_graph)
}

fn resolve_graph_session<'a>(
    default_graph: &'a str,
    workspace_graphs: &'a BTreeMap<String, String>,
    path: Option<&str>,
    name: Option<&str>,
) -> &'a str {
    path.and_then(|p| match_workspace(workspace_graphs, p))
        .or_else(|| name.and_then(|n| match_workspace(workspace_graphs, n)))
        .unwrap_or(default_graph)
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

fn home_dir(env: &BTreeMap<String, String>) -> Option<String> {
    if let Some(home) = env_first(env, &["HOME", "USERPROFILE"]) {
        return Some(home);
    }
    let drive = env_first(env, &["HOMEDRIVE"])?;
    let path = env_first(env, &["HOMEPATH"])?;
    Some(format!("{drive}{path}"))
}

fn expand(raw: &str, env: &BTreeMap<String, String>) -> PathBuf {
    let Some(home) = home_dir(env) else {
        return PathBuf::from(raw);
    };
    if raw == "~" {
        return PathBuf::from(home);
    }
    if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        return Path::new(&home).join(rest);
    }
    PathBuf::from(raw)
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
            other => return Err(format!("unknown argument: {other}")),
        }
        i += 1;
    }
    let target = url.unwrap_or_else(|| format!("http://127.0.0.1:{port}/healthz"));
    Ok(ParseOutcome::Probe { url: target })
}

pub fn parse_args(args: &[String], env: &BTreeMap<String, String>) -> Result<ParseOutcome, String> {
    let sub = args.first().map(String::as_str);
    if sub == Some("probe") {
        return parse_probe_args(&args[1..]);
    }
    let import = sub == Some("import");
    let install = sub == Some("install");
    let args = if import || install { &args[1..] } else { args };
    let mut config_path = env_first(env, &["SUPERALIGNED_WORKER_CONFIG", "BFM_WORKER_CONFIG"]);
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

    let mut server_url = env_first(env, &["SUPERALIGNED_URL", "BFM_SERVER_URL"])
        .or_else(|| non_empty(file_cfg.server_url))
        .unwrap_or_else(|| DEFAULT_SERVER_URL.to_owned());
    let mut token =
        env_first(env, &["SUPERALIGNED_TOKEN", "BFM_TOKEN"]).or_else(|| non_empty(file_cfg.token));
    let mut aclp_listen_address = non_empty(file_cfg.aclp_listen_address)
        .unwrap_or_else(|| DEFAULT_LISTEN_ADDRESS.to_owned());
    let mut aclp_port = file_cfg.aclp_port.unwrap_or(DEFAULT_ACLP_PORT);
    let mut aclp_token = env_first(
        env,
        &[
            "SUPERALIGNED_WORKER_TOKEN",
            "BFM_WORKER_AUTH_TOKEN",
            "SUPERALIGNED_ACLP_TOKEN",
        ],
    )
    .or_else(|| non_empty(file_cfg.aclp_token));
    let mut allow_dm_in_groups = file_cfg.allow_dm_in_groups.unwrap_or(false);
    let mut state_dir =
        non_empty(file_cfg.state_dir).unwrap_or_else(|| DEFAULT_STATE_DIR.to_owned());
    let mut idle_ms = file_cfg.idle_flush_ms.unwrap_or(DEFAULT_IDLE_FLUSH_MS);
    let mut max_concurrency = file_cfg.max_concurrency.or(file_cfg.concurrency);
    for key in [
        "SUPERALIGNED_WORKER_MAX_CONCURRENCY",
        "BFM_WORKER_MAX_CONCURRENCY",
    ] {
        if let Some(raw) = non_empty(env.get(key).cloned()) {
            max_concurrency = Some(positive(key, &raw)?);
            break;
        }
    }
    let mut default_graph = env_first(env, &["SUPERALIGNED_GRAPH", "BFM_DEFAULT_GRAPH"])
        .or_else(|| non_empty(file_cfg.default_graph))
        .unwrap_or_else(|| DEFAULT_GRAPH.to_owned());
    let mut graph: Option<String> = None;
    let mut session_key: Option<String> = None;
    let mut workspace: Option<String> = None;
    let mut paths: Vec<String> = Vec::new();
    let mut provider_name = env_first(env, &["SUPERALIGNED_PROVIDER", "BFM_PROVIDER"])
        .or_else(|| non_empty(file_cfg.provider));
    let mut llm_base_url = env_first(env, &["SUPERALIGNED_LLM_BASE_URL", "BFM_LLM_BASE_URL"])
        .or_else(|| non_empty(file_cfg.llm_base_url));
    let mut llm_model = env_first(env, &["SUPERALIGNED_LLM_MODEL", "BFM_LLM_MODEL"])
        .or_else(|| non_empty(file_cfg.llm_model));
    let mut llm_api_key = env_first(env, &["SUPERALIGNED_LLM_API_KEY", "BFM_LLM_API_KEY"])
        .or_else(|| non_empty(file_cfg.llm_api_key));
    let mut harness_bin = non_empty(file_cfg.harness_bin);
    let mut check = false;
    let mut dry = false;

    let mut workspace_graphs = BTreeMap::new();
    for (ws, g) in file_cfg.workspaces {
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
        let key =
            if ws_trimmed == "~" || ws_trimmed.starts_with("~/") || ws_trimmed.starts_with("~\\") {
                expand(ws_trimmed, env).to_string_lossy().into_owned()
            } else {
                ws_trimmed.to_owned()
            };
        workspace_graphs.insert(key, target.to_owned());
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
    for (g, gcfg) in file_cfg.graphs {
        if !graph_name_is_valid(&g) {
            return Err(format!("invalid graph name in worker config: {g}"));
        }
        if let Some(instr) = non_empty(gcfg.instructions) {
            graph_instructions.insert(g, instr);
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
            "--check" => check = true,
            "--dry-run" if install => dry = true,
            "--allow-dm-in-groups" => allow_dm_in_groups = true,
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

    if install {
        let [harness] = paths.as_slice() else {
            return Err("install takes one harness, such as claude-code".to_owned());
        };
        return Ok(ParseOutcome::Install {
            harness: harness.clone(),
            aclp_port,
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
    )?;

    if idle_ms == 0 {
        return Err("idle_flush_ms must be positive".to_owned());
    }
    if !graph_name_is_valid(&default_graph) {
        return Err(format!("invalid default_graph: {default_graph}"));
    }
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
        capture_tools,
        state_dir: expand(&state_dir, env),
        idle_flush: Duration::from_millis(idle_ms),
        max_concurrency,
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
                    "unknown --provider {p:?}: expected passthrough, openai, claude-code, codex, opencode, antigravity, pi, plasma, gemini, cursor, amp, goose, or copilot"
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
    "bfm-worker: serves ACLP for agent harnesses, buffers each session, extracts it, and writes to the engine over its HTTP API\n\n\
     USAGE:\n  \
       bfm-worker [OPTIONS]\n  \
       bfm-worker import [--graph <NAME>] [--session-key <KEY>] [--workspace <WS>] [--concurrency <N>] <FILE>... | -\n  \
       bfm-worker install <HARNESS> [--dry-run]\n  \
       bfm-worker probe [--port <PORT>] [--url <URL>]\n  \
       bfm-worker --check [OPTIONS]\n\n\
     OPTIONS:\n  \
       --config <PATH>                  Worker TOML config file (env: SUPERALIGNED_WORKER_CONFIG, default: ~/.superaligned/worker.toml)\n  \
       --check                          Verify the provider reaches the bfm graph tools (read-only) and exit\n  \
       --server, --server-url <URL>     Superaligned engine HTTP base URL (env: SUPERALIGNED_URL, default: http://127.0.0.1:8787)\n  \
       --token <TOKEN>                  Bearer token for the engine (env: SUPERALIGNED_TOKEN)\n  \
       --listen <ADDR>                  ACLP listener address (alias: --aclp-listen-address, default: 127.0.0.1)\n  \
       --port <PORT>                    ACLP listener port (alias: --aclp-port, default: 8788)\n  \
       --aclp-token <TOKEN>             Optional bearer token required on /aclp and /aclp/hooks/* (env: SUPERALIGNED_WORKER_TOKEN)\n  \
       --allow-dm-in-groups             Allow DM memories to be recalled in group chats (default: false)\n  \
       --state-dir <DIR>                Session spool directory (default: ~/.superaligned/worker)\n  \
       --idle-flush-ms <MS>             Extract a session after this much quiet (default: 30000)\n  \
       --concurrency <N>                Maximum concurrent extraction jobs (env: SUPERALIGNED_WORKER_MAX_CONCURRENCY, default: 4 harness, 8 api)\n  \
       --provider <NAME>                passthrough|openai|claude-code|codex|opencode|antigravity|pi|plasma|gemini|cursor|amp|goose|copilot (env: SUPERALIGNED_PROVIDER)\n  \
       --harness-bin <PATH>             Override path for the harness CLI binary\n  \
       --llm-base-url <URL>             OpenAI-compatible chat completions base URL (env: SUPERALIGNED_LLM_BASE_URL)\n  \
       --llm-model <MODEL>              Model name for the openai or harness provider (env: SUPERALIGNED_LLM_MODEL)\n  \
       --llm-api-key <KEY>              API key for the openai provider (env: SUPERALIGNED_LLM_API_KEY)\n  \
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
        assert_eq!(cfg.token.as_deref(), Some("tok-worker-1"));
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
            ("gemini", HarnessKind::Gemini),
            ("gemini-cli", HarnessKind::Gemini),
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
            "bfm_worker_cfg_test_{}",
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
        let env = BTreeMap::from([("BFM_LLM_MODEL".to_owned(), "from-env".to_owned())]);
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
            "postgres://u@127.0.0.1:5432/bfm".to_owned(),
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
                aclp_port: 9001,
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
        assert_eq!(cfg.graph_for(None), "personal");
        assert_eq!(cfg.graph_for(Some("")), "personal");
        assert_eq!(cfg.graph_for(Some("/Users/alice/other")), "personal");
        assert_eq!(cfg.graph_for(Some("/Users/alice/workshop")), "personal");
        assert_eq!(cfg.graph_for(Some("/Users/alice/work")), "work");
        assert_eq!(cfg.graph_for(Some("/Users/alice/work/")), "work");
        assert_eq!(cfg.graph_for(Some("/Users/alice/work/other")), "work");
        assert_eq!(cfg.graph_for(Some("/Users/alice/work/acme")), "acme");
        assert_eq!(cfg.graph_for(Some("/Users/alice/work/acme/crates")), "acme");
        assert_eq!(cfg.graph_for(Some("/Users/alice/work/acme2")), "work");
        assert_eq!(cfg.graph_for(Some("/Users/alice/sandbox/demo")), "sandbox");
        assert_eq!(cfg.graph_for(Some("solo_repo")), "solo");
        assert_eq!(cfg.graph_for(Some("solo_repo/sub")), "solo");
        assert_eq!(cfg.graph_for(Some("solo_repo2")), "personal");
        assert_eq!(cfg.graph_for(Some(r"C:\Projects\Alpha\src")), "alpha");
        assert_eq!(cfg.graph_for(Some("C:/Projects/Alpha")), "alpha");
        assert_eq!(cfg.graph_for(Some(r"C:\Projects\Alphabet")), "personal");

        let env_sa = BTreeMap::from([
            ("HOME".to_owned(), "/Users/alice".to_owned()),
            ("SUPERALIGNED_GRAPH".to_owned(), "from_sa".to_owned()),
            ("BFM_DEFAULT_GRAPH".to_owned(), "from_bfm".to_owned()),
        ]);
        let ParseOutcome::Run(cfg) = parse_args(&args, &env_sa).unwrap_or_else(|e| panic!("{e}"))
        else {
            panic!("expected Run");
        };
        assert_eq!(cfg.default_graph, "from_sa");

        let env_bfm = BTreeMap::from([
            ("HOME".to_owned(), "/Users/alice".to_owned()),
            ("BFM_DEFAULT_GRAPH".to_owned(), "from_bfm".to_owned()),
        ]);
        let ParseOutcome::Run(cfg) = parse_args(&args, &env_bfm).unwrap_or_else(|e| panic!("{e}"))
        else {
            panic!("expected Run");
        };
        assert_eq!(cfg.default_graph, "from_bfm");

        let _ = std::fs::remove_dir_all(&dir);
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
    fn configures_from_minimal_superaligned_env_vars_and_legacy_fallbacks() {
        let env = BTreeMap::from([
            ("HOME".to_owned(), "/nonexistent-home-dir".to_owned()),
            ("SUPERALIGNED_URL".to_owned(), "http://bfm:8787".to_owned()),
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
            ("BFM_ACLP_PORT".to_owned(), "9888".to_owned()),
            ("BFM_WORKER_LISTEN_ADDRESS".to_owned(), "0.0.0.0".to_owned()),
            ("BFM_STATE_DIR".to_owned(), "/ignored/state".to_owned()),
            ("BFM_IDLE_FLUSH_MS".to_owned(), "12000".to_owned()),
            ("BFM_ALLOW_DM_IN_GROUPS".to_owned(), "true".to_owned()),
            ("BFM_CAPTURE_TOOLS".to_owned(), "deploy, notify".to_owned()),
            (
                "BFM_AGENT_GRAPHS".to_owned(),
                r#"{"work":"work_graph"}"#.to_owned(),
            ),
            (
                "BFM_GRAPH_INSTRUCTIONS".to_owned(),
                r#"{"ops":"ignored"}"#.to_owned(),
            ),
        ]);
        let ParseOutcome::Run(cfg) = parse_args(&[], &env).unwrap_or_else(|e| panic!("{e}")) else {
            panic!("expected Run");
        };
        assert_eq!(cfg.server_url, "http://bfm:8787");
        assert_eq!(cfg.token.as_deref(), Some("admin-tok-123"));
        assert_eq!(cfg.aclp_listen_address, DEFAULT_LISTEN_ADDRESS);
        assert_eq!(cfg.aclp_port, DEFAULT_ACLP_PORT);
        assert_eq!(cfg.aclp_token.as_deref(), Some("worker-secret-tok"));
        assert!(!cfg.allow_dm_in_groups);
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

        let legacy_env = BTreeMap::from([
            ("HOME".to_owned(), "/nonexistent-home-dir".to_owned()),
            ("BFM_SERVER_URL".to_owned(), "http://legacy:8787".to_owned()),
            ("BFM_TOKEN".to_owned(), "legacy-tok".to_owned()),
            (
                "BFM_WORKER_AUTH_TOKEN".to_owned(),
                "legacy-worker-tok".to_owned(),
            ),
            ("BFM_PROVIDER".to_owned(), "openai".to_owned()),
            (
                "BFM_LLM_BASE_URL".to_owned(),
                "https://legacy.example.com/v1".to_owned(),
            ),
            ("BFM_LLM_MODEL".to_owned(), "legacy-model".to_owned()),
            ("BFM_LLM_API_KEY".to_owned(), "sk-legacy".to_owned()),
            ("BFM_DEFAULT_GRAPH".to_owned(), "legacy_g".to_owned()),
        ]);
        let ParseOutcome::Run(cfg) = parse_args(&[], &legacy_env).unwrap_or_else(|e| panic!("{e}"))
        else {
            panic!("expected Run");
        };
        assert_eq!(cfg.server_url, "http://legacy:8787");
        assert_eq!(cfg.token.as_deref(), Some("legacy-tok"));
        assert_eq!(cfg.aclp_token.as_deref(), Some("legacy-worker-tok"));
        assert_eq!(cfg.default_graph, "legacy_g");
        assert_eq!(
            cfg.provider,
            InferenceProvider::OpenAi {
                base_url: "https://legacy.example.com/v1".to_owned(),
                model: "legacy-model".to_owned(),
                api_key: Some("sk-legacy".to_owned()),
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
        let env = BTreeMap::from([("BFM_ACLP_PORT".to_owned(), "9876".to_owned())]);
        assert_eq!(
            parse_args(&["probe".to_owned()], &env),
            Ok(ParseOutcome::Probe {
                url: "http://127.0.0.1:8788/healthz".to_owned()
            })
        );
        assert_eq!(
            parse_args(
                &["probe".to_owned(), "--port".to_owned(), "8899".to_owned()],
                &env
            ),
            Ok(ParseOutcome::Probe {
                url: "http://127.0.0.1:8899/healthz".to_owned()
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
                url: "http://127.0.0.1:8900/healthz".to_owned()
            })
        );
        assert_eq!(
            parse_args(
                &[
                    "probe".to_owned(),
                    "--url".to_owned(),
                    "http://127.0.0.1:8788/readyz".to_owned()
                ],
                &BTreeMap::new()
            ),
            Ok(ParseOutcome::Probe {
                url: "http://127.0.0.1:8788/readyz".to_owned()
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
            ("HOMEDRIVE".to_owned(), "C:".to_owned()),
            ("HOMEPATH".to_owned(), r"\Users\bob".to_owned()),
        ]);
        assert_eq!(
            expand(r"~\spool", &homedrive_env),
            Path::new(r"C:\Users\bob").join("spool")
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
            cfg.graph_for(Some(r"C:\Users\alice\sandbox\repo")),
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

        let env_bfm = BTreeMap::from([("BFM_WORKER_MAX_CONCURRENCY".to_owned(), "5".to_owned())]);
        let Ok(ParseOutcome::Run(cfg_bfm)) = parse_args(&args_main, &env_bfm) else {
            panic!("expected Run");
        };
        assert_eq!(cfg_bfm.max_concurrency, Some(5));

        let env_both = BTreeMap::from([
            (
                "SUPERALIGNED_WORKER_MAX_CONCURRENCY".to_owned(),
                "7".to_owned(),
            ),
            ("BFM_WORKER_MAX_CONCURRENCY".to_owned(), "5".to_owned()),
        ]);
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
}
