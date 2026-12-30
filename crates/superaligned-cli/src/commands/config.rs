use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};
use superaligned_engine::core::access::GraphName;
use superaligned_engine::core::compat::Env;
use superaligned_engine::core::rank::DEFAULT_MIN_RELEVANCE;
use superaligned_engine::service::config::{
    DEFAULT_CORROBORATION_THRESHOLD, DEFAULT_OLLAMA_BASE_URL, DEFAULT_OLLAMA_MODEL, EmbeddingMode,
    EmbeddingsConfig, LearningConfig, load_config_file, read_config_path,
};
use toml_edit::{DocumentMut, Item, Table};

use crate::args::{has, parse_long, parse_mixed};
use crate::commands::embeddings::run_embeddings;
use crate::commands::init::{DEFAULT_LISTEN_PORT, listen_port_from_config};
use crate::commands::service;
use crate::commands::worker::{WorkerHealth, probe_worker_healthz_timeout, run_setup};
use crate::harness::aclp::{DEFAULT_ACLP_PORT, aclp_endpoint, worker_config_path};
use crate::harness::settings::{env_trimmed, read_worker_token};
use crate::private_file::write_private;
use crate::result::CommandResult;
use crate::sys::Sys;

mod provider;

pub const DEFAULT_INJECT_MAX_ITEMS: usize = 3;
pub const DEFAULT_INJECT_MAX_TOKENS: usize = 300;
pub const DEFAULT_INJECT_MIN_SCORE: f64 = 0.85;
pub const DEFAULT_CURATOR_TIMEOUT_MS: u64 = 8_000;
pub const DEFAULT_CURATOR_MAX_ITEMS: usize = 3;
pub const DEFAULT_CURATOR_MAX_TOKENS: usize = 450;
pub const DEFAULT_CURATOR_TTL_SECS: u64 = 300;
pub const DEFAULT_CURATOR_MIN_INTERVAL_MS: u64 = 1_500;
pub const DEFAULT_CURATOR_CANDIDATE_LIMIT: u32 = 16;
pub const DEFAULT_CONSOLIDATION_INTERVAL_SECS: u64 = 1_800;
pub const DEFAULT_CONSOLIDATION_BATCH_LIMIT: usize = 100;

const DEFAULT_ACLP_LISTEN: &str = "127.0.0.1";
const DEFAULT_GRAPH: &str = "default";
const SHOW_HEALTH_TIMEOUT: Duration = Duration::from_millis(500);
const SERVER_CONFIG_KEYS: &[&str] = &[
    "database_url",
    "listen_address",
    "listen_port",
    "auth_mode",
    "public_url",
    "allowed_hosts",
    "pg_pool_max",
    "http_max_connections",
    "projection_memory_mb",
    "vector_memory_mb",
    "users",
    "tokens",
];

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
pub struct ResolvedCuratorConfig {
    pub mode: CuratorMode,
    pub base_url: Option<String>,
    pub base_url_inherited: bool,
    pub model: Option<String>,
    pub model_inherited: bool,
    pub api_key_set: bool,
    pub api_key_inherited: bool,
    pub timeout_ms: u64,
    pub max_items: usize,
    pub max_tokens: usize,
    pub ttl_secs: u64,
    pub min_interval_ms: u64,
    pub candidate_limit: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedWorkerLearningConfig {
    pub enabled: bool,
    pub correction_detection: bool,
    pub inferred_corroboration: bool,
    pub consolidation: bool,
    pub consolidation_interval_secs: u64,
    pub consolidation_batch_limit: usize,
    pub corroboration_threshold: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedWorkerConfig {
    pub path: PathBuf,
    pub exists: bool,
    pub aclp_listen_address: String,
    pub aclp_port: u16,
    pub aclp_token: Option<String>,
    pub provider: String,
    pub llm_api_key_set: bool,
    pub default_graph: String,
    pub allow_dm_in_groups: bool,
    pub inject_max_items: usize,
    pub inject_max_tokens: usize,
    pub inject_min_score: f64,
    pub mid_turn_injection: bool,
    pub session_instructions: bool,
    pub session_rules: bool,
    pub session_dedup: bool,
    pub strict_workspace: bool,
    pub min_relevance: Option<f64>,
    pub curator: ResolvedCuratorConfig,
    pub learning: ResolvedWorkerLearningConfig,
    pub env_overrides: Vec<String>,
}

impl ResolvedWorkerConfig {
    #[must_use]
    pub fn aclp_endpoint(&self) -> String {
        aclp_endpoint(&self.aclp_listen_address, self.aclp_port)
    }

    fn has_env(&self, key: &str) -> bool {
        self.env_overrides.iter().any(|k| k == key)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Feature {
    Curator,
    MidTurn,
    SessionInstructions,
    SessionRules,
    Dedup,
    StrictWorkspace,
    RelevanceThreshold,
    DmInGroups,
    Embeddings,
    Learning,
    LearningCorrections,
    LearningCorroboration,
    LearningConsolidation,
    LearningDecay,
}

impl Feature {
    fn parse(raw: &str) -> Option<Self> {
        let norm = normalize_ident(raw);
        match norm.as_str() {
            "helper-model" | "curator" | "async-curator" => Some(Self::Curator),
            "during-work" | "mid-turn" | "mid-turn-injection" => Some(Self::MidTurn),
            "session-instructions" | "session-orientation" => Some(Self::SessionInstructions),
            "session-rules" => Some(Self::SessionRules),
            "no-repeats" | "dedup" | "session-dedup" => Some(Self::Dedup),
            "this-project-only" | "strict-workspace" | "workspace-scoping" => {
                Some(Self::StrictWorkspace)
            }
            "match-strength" | "relevance-threshold" | "min-relevance" => {
                Some(Self::RelevanceThreshold)
            }
            "dm-in-groups" | "allow-dm-in-groups" => Some(Self::DmInGroups),
            "embeddings" | "semantic-embeddings" => Some(Self::Embeddings),
            "learning" | "async-learning" => Some(Self::Learning),
            "learning-corrections" | "correction-detection" => Some(Self::LearningCorrections),
            "learning-confirm" | "learning-corroboration" | "inferred-corroboration" => {
                Some(Self::LearningCorroboration)
            }
            "learning-tidy" | "learning-consolidation" | "consolidation" => {
                Some(Self::LearningConsolidation)
            }
            "learning-fade" | "learning-decay" | "type-decay" => Some(Self::LearningDecay),
            _ => None,
        }
    }

    const fn display_name(self) -> &'static str {
        match self {
            Self::Curator => "helper-model",
            Self::MidTurn => "during-work",
            Self::SessionInstructions => "session-instructions",
            Self::SessionRules => "session-rules",
            Self::Dedup => "no-repeats",
            Self::StrictWorkspace => "this-project-only",
            Self::RelevanceThreshold => "match-strength",
            Self::DmInGroups => "dm-in-groups",
            Self::Embeddings => "embeddings",
            Self::Learning => "learning",
            Self::LearningCorrections => "learning-corrections",
            Self::LearningCorroboration => "learning-confirm",
            Self::LearningConsolidation => "learning-tidy",
            Self::LearningDecay => "learning-fade",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ConfigKey {
    MinRelevance,
    InjectMaxItems,
    InjectMaxTokens,
    InjectMinScore,
    StrictWorkspace,
    MidTurnInjection,
    SessionInstructions,
    SessionRules,
    SessionDedup,
    AllowDmInGroups,
    DefaultGraph,
    CuratorMode,
    CuratorBaseUrl,
    CuratorModel,
    CuratorApiKey,
    CuratorTimeoutMs,
    CuratorMaxItems,
    CuratorMaxTokens,
    CuratorTtlSecs,
    CuratorMinIntervalMs,
    CuratorCandidateLimit,
    EmbeddingsEnabled,
    EmbeddingsMode,
    EmbeddingsBaseUrl,
    EmbeddingsModel,
    EmbeddingsDimensions,
    EmbeddingsApiKey,
    EmbeddingsTimeoutMs,
    EmbeddingsMinCosine,
    LearningEnabled,
    LearningCorrectionDetection,
    LearningInferredCorroboration,
    LearningConsolidation,
    LearningConsolidationIntervalSecs,
    LearningConsolidationBatchLimit,
    LearningCorroborationThreshold,
    LearningTypeDecay,
    LearningCandidateFiltering,
    LearningContradictionSuppression,
    LearningDormancyDaysEphemeral,
    LearningDormancyDaysCode,
}

impl ConfigKey {
    fn parse(raw: &str) -> Option<Self> {
        let norm = normalize_ident(raw);
        match norm.as_str() {
            "match-strength" | "min-relevance" | "relevance-threshold" => Some(Self::MinRelevance),
            "inject-max-items" => Some(Self::InjectMaxItems),
            "inject-max-tokens" => Some(Self::InjectMaxTokens),
            "inject-min-score" => Some(Self::InjectMinScore),
            "this-project-only" | "strict-workspace" | "workspace-scoping" => {
                Some(Self::StrictWorkspace)
            }
            "during-work" | "mid-turn-injection" | "mid-turn" => Some(Self::MidTurnInjection),
            "session-instructions" | "session-orientation" => Some(Self::SessionInstructions),
            "session-rules" => Some(Self::SessionRules),
            "no-repeats" | "session-dedup" | "dedup" => Some(Self::SessionDedup),
            "allow-dm-in-groups" | "dm-in-groups" => Some(Self::AllowDmInGroups),
            "default-graph" => Some(Self::DefaultGraph),
            "helper-model" | "curator.mode" => Some(Self::CuratorMode),
            "curator.base-url" => Some(Self::CuratorBaseUrl),
            "curator.model" => Some(Self::CuratorModel),
            "curator.api-key" => Some(Self::CuratorApiKey),
            "curator.timeout-ms" => Some(Self::CuratorTimeoutMs),
            "curator.max-items" => Some(Self::CuratorMaxItems),
            "curator.max-tokens" => Some(Self::CuratorMaxTokens),
            "curator.ttl-secs" => Some(Self::CuratorTtlSecs),
            "curator.min-interval-ms" => Some(Self::CuratorMinIntervalMs),
            "curator.candidate-limit" => Some(Self::CuratorCandidateLimit),
            "embeddings.enabled" => Some(Self::EmbeddingsEnabled),
            "embeddings.mode" => Some(Self::EmbeddingsMode),
            "embeddings.base-url" => Some(Self::EmbeddingsBaseUrl),
            "embeddings.model" => Some(Self::EmbeddingsModel),
            "embeddings.dimensions" => Some(Self::EmbeddingsDimensions),
            "embeddings.api-key" => Some(Self::EmbeddingsApiKey),
            "embeddings.timeout-ms" => Some(Self::EmbeddingsTimeoutMs),
            "embeddings.min-cosine" => Some(Self::EmbeddingsMinCosine),
            "learning.enabled" => Some(Self::LearningEnabled),
            "learning.correction-detection" => Some(Self::LearningCorrectionDetection),
            "learning.inferred-corroboration" => Some(Self::LearningInferredCorroboration),
            "learning.consolidation" => Some(Self::LearningConsolidation),
            "learning.consolidation-interval-secs" => Some(Self::LearningConsolidationIntervalSecs),
            "learning.consolidation-batch-limit" => Some(Self::LearningConsolidationBatchLimit),
            "learning.corroboration-threshold" => Some(Self::LearningCorroborationThreshold),
            "learning.type-decay" => Some(Self::LearningTypeDecay),
            "learning.candidate-filtering" => Some(Self::LearningCandidateFiltering),
            "learning.contradiction-suppression" => Some(Self::LearningContradictionSuppression),
            "learning.dormancy-days-ephemeral" => Some(Self::LearningDormancyDaysEphemeral),
            "learning.dormancy-days-code" => Some(Self::LearningDormancyDaysCode),
            _ => None,
        }
    }

    const fn display_name(self) -> &'static str {
        match self {
            Self::MinRelevance => "min-relevance",
            Self::InjectMaxItems => "inject-max-items",
            Self::InjectMaxTokens => "inject-max-tokens",
            Self::InjectMinScore => "inject-min-score",
            Self::StrictWorkspace => "strict-workspace",
            Self::MidTurnInjection => "mid-turn-injection",
            Self::SessionInstructions => "session-instructions",
            Self::SessionRules => "session-rules",
            Self::SessionDedup => "session-dedup",
            Self::AllowDmInGroups => "allow-dm-in-groups",
            Self::DefaultGraph => "default-graph",
            Self::CuratorMode => "curator.mode",
            Self::CuratorBaseUrl => "curator.base-url",
            Self::CuratorModel => "curator.model",
            Self::CuratorApiKey => "curator.api-key",
            Self::CuratorTimeoutMs => "curator.timeout-ms",
            Self::CuratorMaxItems => "curator.max-items",
            Self::CuratorMaxTokens => "curator.max-tokens",
            Self::CuratorTtlSecs => "curator.ttl-secs",
            Self::CuratorMinIntervalMs => "curator.min-interval-ms",
            Self::CuratorCandidateLimit => "curator.candidate-limit",
            Self::EmbeddingsEnabled => "embeddings.enabled",
            Self::EmbeddingsMode => "embeddings.mode",
            Self::EmbeddingsBaseUrl => "embeddings.base-url",
            Self::EmbeddingsModel => "embeddings.model",
            Self::EmbeddingsDimensions => "embeddings.dimensions",
            Self::EmbeddingsApiKey => "embeddings.api-key",
            Self::EmbeddingsTimeoutMs => "embeddings.timeout-ms",
            Self::EmbeddingsMinCosine => "embeddings.min-cosine",
            Self::LearningEnabled => "learning.enabled",
            Self::LearningCorrectionDetection => "learning.correction-detection",
            Self::LearningInferredCorroboration => "learning.inferred-corroboration",
            Self::LearningConsolidation => "learning.consolidation",
            Self::LearningConsolidationIntervalSecs => "learning.consolidation-interval-secs",
            Self::LearningConsolidationBatchLimit => "learning.consolidation-batch-limit",
            Self::LearningCorroborationThreshold => "learning.corroboration-threshold",
            Self::LearningTypeDecay => "learning.type-decay",
            Self::LearningCandidateFiltering => "learning.candidate-filtering",
            Self::LearningContradictionSuppression => "learning.contradiction-suppression",
            Self::LearningDormancyDaysEphemeral => "learning.dormancy-days-ephemeral",
            Self::LearningDormancyDaysCode => "learning.dormancy-days-code",
        }
    }

    const fn toml_location(self) -> (Option<&'static str>, &'static str) {
        match self {
            Self::MinRelevance => (None, "min_relevance"),
            Self::InjectMaxItems => (None, "inject_max_items"),
            Self::InjectMaxTokens => (None, "inject_max_tokens"),
            Self::InjectMinScore => (None, "inject_min_score"),
            Self::StrictWorkspace => (None, "strict_workspace"),
            Self::MidTurnInjection => (None, "mid_turn_injection"),
            Self::SessionInstructions => (None, "session_instructions"),
            Self::SessionRules => (None, "session_rules"),
            Self::SessionDedup => (None, "session_dedup"),
            Self::AllowDmInGroups => (None, "allow_dm_in_groups"),
            Self::DefaultGraph => (None, "default_graph"),
            Self::CuratorMode => (Some("curator"), "mode"),
            Self::CuratorBaseUrl => (Some("curator"), "base_url"),
            Self::CuratorModel => (Some("curator"), "model"),
            Self::CuratorApiKey => (Some("curator"), "api_key"),
            Self::CuratorTimeoutMs => (Some("curator"), "timeout_ms"),
            Self::CuratorMaxItems => (Some("curator"), "max_items"),
            Self::CuratorMaxTokens => (Some("curator"), "max_tokens"),
            Self::CuratorTtlSecs => (Some("curator"), "ttl_secs"),
            Self::CuratorMinIntervalMs => (Some("curator"), "min_interval_ms"),
            Self::CuratorCandidateLimit => (Some("curator"), "candidate_limit"),
            Self::EmbeddingsEnabled => (Some("embeddings"), "enabled"),
            Self::EmbeddingsMode => (Some("embeddings"), "mode"),
            Self::EmbeddingsBaseUrl => (Some("embeddings"), "base_url"),
            Self::EmbeddingsModel => (Some("embeddings"), "model"),
            Self::EmbeddingsDimensions => (Some("embeddings"), "dimensions"),
            Self::EmbeddingsApiKey => (Some("embeddings"), "api_key"),
            Self::EmbeddingsTimeoutMs => (Some("embeddings"), "timeout_ms"),
            Self::EmbeddingsMinCosine => (Some("embeddings"), "min_cosine"),
            Self::LearningEnabled => (Some("learning"), "enabled"),
            Self::LearningCorrectionDetection => (Some("learning"), "correction_detection"),
            Self::LearningInferredCorroboration => (Some("learning"), "inferred_corroboration"),
            Self::LearningConsolidation => (Some("learning"), "consolidation"),
            Self::LearningConsolidationIntervalSecs => {
                (Some("learning"), "consolidation_interval_secs")
            }
            Self::LearningConsolidationBatchLimit => {
                (Some("learning"), "consolidation_batch_limit")
            }
            Self::LearningCorroborationThreshold => (Some("learning"), "corroboration_threshold"),
            Self::LearningTypeDecay => (Some("learning"), "type_decay"),
            Self::LearningCandidateFiltering => (Some("learning"), "candidate_filtering"),
            Self::LearningContradictionSuppression => {
                (Some("learning"), "contradiction_suppression")
            }
            Self::LearningDormancyDaysEphemeral => (Some("learning"), "dormancy_days_ephemeral"),
            Self::LearningDormancyDaysCode => (Some("learning"), "dormancy_days_code"),
        }
    }

    const fn is_server_only(self) -> bool {
        matches!(
            self,
            Self::EmbeddingsEnabled
                | Self::EmbeddingsMode
                | Self::EmbeddingsBaseUrl
                | Self::EmbeddingsModel
                | Self::EmbeddingsDimensions
                | Self::EmbeddingsApiKey
                | Self::EmbeddingsTimeoutMs
                | Self::EmbeddingsMinCosine
                | Self::LearningTypeDecay
                | Self::LearningCandidateFiltering
                | Self::LearningContradictionSuppression
                | Self::LearningDormancyDaysEphemeral
                | Self::LearningDormancyDaysCode
        )
    }

    const fn mirrors_to_server(self) -> bool {
        matches!(
            self,
            Self::LearningEnabled | Self::LearningCorroborationThreshold
        )
    }
}

fn normalize_ident(raw: &str) -> String {
    raw.trim().to_ascii_lowercase().replace('_', "-")
}

pub fn config_usage() -> Vec<String> {
    crate::help::for_topic("config")
}

pub fn config_sub_usage(sub: &str) -> Vec<String> {
    crate::help::for_topic(&format!("config {sub}"))
}

pub(crate) fn parse_bool_value(label: &str, raw: &str) -> Result<bool, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Ok(true),
        "false" | "0" | "no" | "off" => Ok(false),
        _ => Err(format!(
            "{label} takes true, false, on, off, 1, or 0, got {raw:?}"
        )),
    }
}

pub(crate) fn parse_min_relevance(label: &str, raw: &str) -> Result<f64, String> {
    let val = raw
        .trim()
        .parse::<f64>()
        .map_err(|_| format!("{label} takes a number between 0.0 and 1.0, got {raw:?}"))?;
    if !val.is_finite() || !(0.0..=1.0).contains(&val) {
        return Err(format!("{label} must be between 0.0 and 1.0, got {raw:?}"));
    }
    Ok(val)
}

pub(crate) fn parse_inject_min_score(label: &str, raw: &str) -> Result<f64, String> {
    let val = raw
        .trim()
        .parse::<f64>()
        .map_err(|_| format!("{label} takes a non-negative finite number, got {raw:?}"))?;
    if !val.is_finite() || val < 0.0 {
        return Err(format!(
            "{label} must be a non-negative finite number, got {raw:?}"
        ));
    }
    Ok(val)
}

pub(crate) fn parse_curator_mode(label: &str, raw: &str) -> Result<CuratorMode, String> {
    CuratorMode::parse(raw)
        .ok_or_else(|| format!("{label} takes off, async, on, true, or false, got {raw:?}"))
}

pub(crate) fn parse_positive_usize(label: &str, raw: &str) -> Result<usize, String> {
    let val = raw
        .trim()
        .parse::<usize>()
        .ok()
        .filter(|&v| v > 0 && i64::try_from(v).is_ok())
        .ok_or_else(|| format!("{label} takes a positive integer, got {raw:?}"))?;
    Ok(val)
}

pub(crate) fn parse_positive_u64(label: &str, raw: &str) -> Result<u64, String> {
    let val = raw
        .trim()
        .parse::<u64>()
        .ok()
        .filter(|&v| v > 0 && i64::try_from(v).is_ok())
        .ok_or_else(|| format!("{label} takes a positive integer, got {raw:?}"))?;
    Ok(val)
}

pub(crate) fn parse_non_negative_u64(label: &str, raw: &str) -> Result<u64, String> {
    let val = raw
        .trim()
        .parse::<u64>()
        .ok()
        .filter(|&v| i64::try_from(v).is_ok())
        .ok_or_else(|| format!("{label} takes a non-negative integer, got {raw:?}"))?;
    Ok(val)
}

pub(crate) fn parse_positive_u32(label: &str, raw: &str) -> Result<u32, String> {
    let val = raw
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|&v| v > 0)
        .ok_or_else(|| format!("{label} takes a positive integer, got {raw:?}"))?;
    Ok(val)
}

pub(crate) fn validate_curator_base_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let parsed =
        url::Url::parse(trimmed).map_err(|e| format!("invalid helper model base_url: {e}"))?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("helper model base_url must not include embedded credentials".to_owned());
    }
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(format!(
            "helper model base_url must use http or https scheme, got {:?}",
            parsed.scheme()
        ));
    }
    if parsed.host().is_none() {
        return Err("helper model base_url must include a host".to_owned());
    }
    if parsed.fragment().is_some() {
        return Err("helper model base_url must not include a URL fragment".to_owned());
    }
    Ok(trimmed.to_owned())
}

pub(crate) fn scrub_url_credentials(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Ok(mut parsed) = url::Url::parse(trimmed) {
        if !parsed.username().is_empty() || parsed.password().is_some() {
            let _ = parsed.set_username("");
            let _ = parsed.set_password(None);
            return parsed.to_string();
        }
        return trimmed.to_owned();
    }
    if let Some((scheme, rest)) = trimmed.split_once("://") {
        let auth_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let (authority, tail) = rest.split_at(auth_end);
        if let Some((_, host_part)) = authority.rsplit_once('@') {
            return format!("{scheme}://{host_part}{tail}");
        }
    }
    trimmed.to_owned()
}

#[must_use]
pub(crate) fn format_min_relevance(val: Option<f64>) -> String {
    match val {
        None => format!("default ({DEFAULT_MIN_RELEVANCE})"),
        Some(v) if v <= 0.0 => "off (0.0)".to_owned(),
        Some(v) => format!("{v}"),
    }
}

#[must_use]
pub(crate) fn on_off(flag: bool) -> &'static str {
    if flag { "on" } else { "off" }
}

fn env_first(env: &Env, names: &[&str]) -> Option<(String, String)> {
    names
        .iter()
        .find_map(|name| env_trimmed(env, name).map(|val| ((*name).to_owned(), val)))
}

fn expand_path(raw: &str, cwd: &str, home: &str) -> PathBuf {
    if raw == "~" {
        return PathBuf::from(home);
    }
    if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        return Path::new(home).join(rest);
    }
    let p = Path::new(raw);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        Path::new(cwd).join(p)
    }
}

fn strip_worker_config(argv: &[String]) -> Result<(Option<String>, Vec<String>), String> {
    let mut worker_config: Option<String> = None;
    let mut rest = Vec::with_capacity(argv.len());
    let mut i = 0;
    while i < argv.len() {
        let arg = argv[i].as_str();
        if arg == "--worker-config" {
            match argv.get(i + 1) {
                Some(v) if !v.is_empty() && !v.starts_with("--") => {
                    worker_config = Some(v.clone());
                    i += 2;
                    continue;
                }
                _ => return Err("--worker-config requires a path".to_owned()),
            }
        }
        if let Some(v) = arg.strip_prefix("--worker-config=") {
            if v.is_empty() {
                return Err("--worker-config requires a path".to_owned());
            }
            worker_config = Some(v.to_owned());
            i += 1;
            continue;
        }
        rest.push(argv[i].clone());
        i += 1;
    }
    Ok((worker_config, rest))
}

fn reject_server_config_value(path: &Path, doc: &Value) -> Result<(), String> {
    let Some(obj) = doc.as_object() else {
        return Ok(());
    };
    if let Some(found) = SERVER_CONFIG_KEYS.iter().find(|&&k| obj.contains_key(k)) {
        return Err(format!(
            "{} appears to be a server config (config.toml) because it contains {found:?}; pass a worker.toml path via --worker-config or SUPERALIGNED_WORKER_CONFIG",
            path.display()
        ));
    }
    Ok(())
}

pub(crate) fn reject_server_config_doc(path: &Path, doc: &DocumentMut) -> Result<(), String> {
    if let Some(found) = SERVER_CONFIG_KEYS.iter().find(|&&k| doc.get(k).is_some()) {
        return Err(format!(
            "{} appears to be a server config (config.toml) because it contains {found:?}; pass a worker.toml path via --worker-config or SUPERALIGNED_WORKER_CONFIG",
            path.display()
        ));
    }
    Ok(())
}

pub(crate) fn resolve_worker_config_path(worker_config: Option<&str>, sys: &Sys) -> PathBuf {
    if let Some(p) = worker_config.map(str::trim).filter(|s| !s.is_empty()) {
        return expand_path(p, &sys.cwd, &sys.home);
    }
    if let Some((_, p)) = env_first(&sys.env, &["SUPERALIGNED_WORKER_CONFIG"]) {
        return expand_path(&p, &sys.cwd, &sys.home);
    }
    worker_config_path(&sys.home)
}

pub(crate) fn str_field(doc: &Value, key: &str) -> Option<String> {
    doc.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn u64_positive(doc: &Value, key: &str) -> Option<u64> {
    doc.get(key).and_then(Value::as_u64).filter(|&n| n > 0)
}

fn usize_positive(doc: &Value, key: &str) -> Option<usize> {
    u64_positive(doc, key).and_then(|n| usize::try_from(n).ok())
}

fn u32_positive(doc: &Value, key: &str) -> Option<u32> {
    u64_positive(doc, key).and_then(|n| u32::try_from(n).ok())
}

pub fn load_effective_worker_config(
    path: &Path,
    env: &Env,
) -> Result<ResolvedWorkerConfig, String> {
    let exists = path.exists();
    let doc = if exists {
        let raw = std::fs::read_to_string(path)
            .map_err(|e| format!("could not read {}: {e}", path.display()))?;
        let parsed = superaligned_engine::core::toml_json::parse(&raw)
            .map_err(|e| format!("invalid TOML in {}: {e}", path.display()))?;
        reject_server_config_value(path, &parsed)?;
        parsed
    } else {
        Value::Object(serde_json::Map::new())
    };
    let curator_doc = doc
        .get("curator")
        .filter(|v| v.is_object())
        .cloned()
        .unwrap_or_else(|| Value::Object(serde_json::Map::new()));

    let mut env_overrides = Vec::new();
    let mut note_env = |name: String| {
        if !env_overrides.contains(&name) {
            env_overrides.push(name);
        }
    };

    let aclp_listen_address =
        str_field(&doc, "aclp_listen_address").unwrap_or_else(|| DEFAULT_ACLP_LISTEN.to_owned());
    let aclp_port = doc
        .get("aclp_port")
        .and_then(Value::as_u64)
        .and_then(|p| u16::try_from(p).ok())
        .filter(|&p| p > 0)
        .unwrap_or(DEFAULT_ACLP_PORT);
    let aclp_token = read_worker_token(env).or_else(|| str_field(&doc, "aclp_token"));

    let provider_raw = match env_first(env, &["SUPERALIGNED_PROVIDER"]) {
        Some((k, v)) => {
            note_env(k);
            Some(v)
        }
        None => str_field(&doc, "provider"),
    };
    let llm_base_url = match env_first(env, &["SUPERALIGNED_LLM_BASE_URL"]) {
        Some((k, v)) => {
            note_env(k);
            Some(v)
        }
        None => str_field(&doc, "llm_base_url"),
    };
    let llm_model = match env_first(env, &["SUPERALIGNED_LLM_MODEL"]) {
        Some((k, v)) => {
            note_env(k);
            Some(v)
        }
        None => str_field(&doc, "llm_model"),
    };
    let llm_api_key_set = match env_first(env, &["SUPERALIGNED_LLM_API_KEY"]) {
        Some((k, _)) => {
            note_env(k);
            true
        }
        None => str_field(&doc, "llm_api_key").is_some(),
    };

    let (provider, is_openai) = match provider_raw {
        Some(p) => {
            let lower = p.to_ascii_lowercase();
            let canonical = match lower.as_str() {
                "claude" => "claude-code".to_owned(),
                "claude-api" => "anthropic".to_owned(),
                _ => lower,
            };
            let openai = canonical == "openai";
            (canonical, openai)
        }
        None => {
            if llm_base_url.is_some() && llm_model.is_some() {
                ("openai".to_owned(), true)
            } else {
                ("passthrough".to_owned(), false)
            }
        }
    };
    let llm_api_key_set = llm_api_key_set
        || (provider == "anthropic"
            && env_first(env, &["ANTHROPIC_API_KEY"]).is_some_and(|(k, _)| {
                note_env(k);
                true
            }));

    let default_graph = match env_first(env, &["SUPERALIGNED_GRAPH"]) {
        Some((k, v)) => {
            note_env(k);
            v
        }
        None => str_field(&doc, "default_graph").unwrap_or_else(|| DEFAULT_GRAPH.to_owned()),
    };

    let allow_dm_in_groups = doc
        .get("allow_dm_in_groups")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let mut inject_max_items =
        usize_positive(&doc, "inject_max_items").unwrap_or(DEFAULT_INJECT_MAX_ITEMS);
    if let Some(raw) = env_trimmed(env, "SUPERALIGNED_INJECT_MAX_ITEMS") {
        inject_max_items = parse_positive_usize("SUPERALIGNED_INJECT_MAX_ITEMS", &raw)?;
        note_env("SUPERALIGNED_INJECT_MAX_ITEMS".to_owned());
    }

    let mut inject_max_tokens =
        usize_positive(&doc, "inject_max_tokens").unwrap_or(DEFAULT_INJECT_MAX_TOKENS);
    if let Some(raw) = env_trimmed(env, "SUPERALIGNED_INJECT_MAX_TOKENS") {
        inject_max_tokens = parse_positive_usize("SUPERALIGNED_INJECT_MAX_TOKENS", &raw)?;
        note_env("SUPERALIGNED_INJECT_MAX_TOKENS".to_owned());
    }

    let mut inject_min_score = match doc.get("inject_min_score").and_then(Value::as_f64) {
        Some(v) if v.is_finite() && v >= 0.0 => v,
        Some(v) => {
            return Err(format!(
                "inject_min_score in {} must be a non-negative finite number, got {v}",
                path.display()
            ));
        }
        None => DEFAULT_INJECT_MIN_SCORE,
    };
    if let Some(raw) = env_trimmed(env, "SUPERALIGNED_INJECT_MIN_SCORE") {
        inject_min_score = parse_inject_min_score("SUPERALIGNED_INJECT_MIN_SCORE", &raw)?;
        note_env("SUPERALIGNED_INJECT_MIN_SCORE".to_owned());
    }

    let mut mid_turn_injection = doc
        .get("mid_turn_injection")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    if let Some(raw) = env_trimmed(env, "SUPERALIGNED_MID_TURN_INJECTION") {
        mid_turn_injection = parse_bool_value("SUPERALIGNED_MID_TURN_INJECTION", &raw)?;
        note_env("SUPERALIGNED_MID_TURN_INJECTION".to_owned());
    }

    let mut session_instructions = doc
        .get("session_instructions")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    if let Some(raw) = env_trimmed(env, "SUPERALIGNED_SESSION_INSTRUCTIONS") {
        session_instructions = parse_bool_value("SUPERALIGNED_SESSION_INSTRUCTIONS", &raw)?;
        note_env("SUPERALIGNED_SESSION_INSTRUCTIONS".to_owned());
    }

    let mut session_rules = doc
        .get("session_rules")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    if let Some(raw) = env_trimmed(env, "SUPERALIGNED_SESSION_RULES") {
        session_rules = parse_bool_value("SUPERALIGNED_SESSION_RULES", &raw)?;
        note_env("SUPERALIGNED_SESSION_RULES".to_owned());
    }

    let mut session_dedup = doc
        .get("session_dedup")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    if let Some(raw) = env_trimmed(env, "SUPERALIGNED_SESSION_DEDUP") {
        session_dedup = parse_bool_value("SUPERALIGNED_SESSION_DEDUP", &raw)?;
        note_env("SUPERALIGNED_SESSION_DEDUP".to_owned());
    }

    let mut strict_workspace = doc
        .get("strict_workspace")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    if let Some(raw) = env_trimmed(env, "SUPERALIGNED_STRICT_WORKSPACE") {
        strict_workspace = parse_bool_value("SUPERALIGNED_STRICT_WORKSPACE", &raw)?;
        note_env("SUPERALIGNED_STRICT_WORKSPACE".to_owned());
    }

    let mut min_relevance = match doc.get("min_relevance").and_then(Value::as_f64) {
        Some(v) if v.is_finite() && (0.0..=1.0).contains(&v) => Some(v),
        Some(v) => {
            return Err(format!(
                "min_relevance in {} must be between 0.0 and 1.0, got {v}",
                path.display()
            ));
        }
        None => None,
    };
    if let Some(raw) = env_trimmed(env, "SUPERALIGNED_MIN_RELEVANCE") {
        min_relevance = Some(parse_min_relevance("SUPERALIGNED_MIN_RELEVANCE", &raw)?);
        note_env("SUPERALIGNED_MIN_RELEVANCE".to_owned());
    }

    let mut explicit_curator_mode = match str_field(&curator_doc, "mode") {
        Some(raw) => Some(parse_curator_mode("curator.mode", &raw)?),
        None => None,
    };
    if let Some(raw) = env_trimmed(env, "SUPERALIGNED_CURATOR_MODE") {
        explicit_curator_mode = Some(parse_curator_mode("SUPERALIGNED_CURATOR_MODE", &raw)?);
        note_env("SUPERALIGNED_CURATOR_MODE".to_owned());
    }

    let explicit_curator_base = match env_trimmed(env, "SUPERALIGNED_CURATOR_BASE_URL") {
        Some(v) => {
            note_env("SUPERALIGNED_CURATOR_BASE_URL".to_owned());
            Some(v)
        }
        None => str_field(&curator_doc, "base_url"),
    };
    let explicit_curator_model = match env_trimmed(env, "SUPERALIGNED_CURATOR_MODEL") {
        Some(v) => {
            note_env("SUPERALIGNED_CURATOR_MODEL".to_owned());
            Some(v)
        }
        None => str_field(&curator_doc, "model"),
    };
    let explicit_curator_key_set = match env_trimmed(env, "SUPERALIGNED_CURATOR_API_KEY") {
        Some(_) => {
            note_env("SUPERALIGNED_CURATOR_API_KEY".to_owned());
            true
        }
        None => str_field(&curator_doc, "api_key").is_some(),
    };

    let (fallback_base, fallback_model, fallback_key_set) = if is_openai {
        (llm_base_url, llm_model, llm_api_key_set)
    } else {
        (None, None, false)
    };
    let inherited_primary_url = explicit_curator_base.is_none();
    let base_url = explicit_curator_base
        .or(fallback_base)
        .map(|u| scrub_url_credentials(&u));
    let base_url_inherited = inherited_primary_url && base_url.is_some();
    let model_was_explicit = explicit_curator_model.is_some();
    let model = explicit_curator_model.or(fallback_model);
    let model_inherited = !model_was_explicit && model.is_some();
    let api_key_inherited = !explicit_curator_key_set && inherited_primary_url && fallback_key_set;
    let api_key_set = explicit_curator_key_set || api_key_inherited;

    let curator_mode = explicit_curator_mode.unwrap_or(CuratorMode::Off);

    let curator = ResolvedCuratorConfig {
        mode: curator_mode,
        base_url,
        base_url_inherited,
        model,
        model_inherited,
        api_key_set,
        api_key_inherited,
        timeout_ms: u64_positive(&curator_doc, "timeout_ms").unwrap_or(DEFAULT_CURATOR_TIMEOUT_MS),
        max_items: usize_positive(&curator_doc, "max_items").unwrap_or(DEFAULT_CURATOR_MAX_ITEMS),
        max_tokens: usize_positive(&curator_doc, "max_tokens")
            .unwrap_or(DEFAULT_CURATOR_MAX_TOKENS),
        ttl_secs: u64_positive(&curator_doc, "ttl_secs").unwrap_or(DEFAULT_CURATOR_TTL_SECS),
        min_interval_ms: curator_doc
            .get("min_interval_ms")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_CURATOR_MIN_INTERVAL_MS),
        candidate_limit: u32_positive(&curator_doc, "candidate_limit")
            .unwrap_or(DEFAULT_CURATOR_CANDIDATE_LIMIT),
    };

    let learning_doc = doc
        .get("learning")
        .filter(|v| v.is_object())
        .cloned()
        .unwrap_or_else(|| Value::Object(serde_json::Map::new()));
    let mut learning_enabled = learning_doc
        .get("enabled")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    if let Some(raw) = env_trimmed(env, "SUPERALIGNED_LEARNING_ENABLED") {
        learning_enabled = parse_bool_value("SUPERALIGNED_LEARNING_ENABLED", &raw)?;
        note_env("SUPERALIGNED_LEARNING_ENABLED".to_owned());
    }
    let learning = ResolvedWorkerLearningConfig {
        enabled: learning_enabled,
        correction_detection: learning_doc
            .get("correction_detection")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        inferred_corroboration: learning_doc
            .get("inferred_corroboration")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        consolidation: learning_doc
            .get("consolidation")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        consolidation_interval_secs: u64_positive(&learning_doc, "consolidation_interval_secs")
            .unwrap_or(DEFAULT_CONSOLIDATION_INTERVAL_SECS),
        consolidation_batch_limit: usize_positive(&learning_doc, "consolidation_batch_limit")
            .unwrap_or(DEFAULT_CONSOLIDATION_BATCH_LIMIT),
        corroboration_threshold: u32_positive(&learning_doc, "corroboration_threshold")
            .unwrap_or(DEFAULT_CORROBORATION_THRESHOLD),
    };

    Ok(ResolvedWorkerConfig {
        path: path.to_path_buf(),
        exists,
        aclp_listen_address,
        aclp_port,
        aclp_token,
        provider,
        llm_api_key_set,
        default_graph,
        allow_dm_in_groups,
        inject_max_items,
        inject_max_tokens,
        inject_min_score,
        mid_turn_injection,
        session_instructions,
        session_rules,
        session_dedup,
        strict_workspace,
        min_relevance,
        curator,
        learning,
        env_overrides,
    })
}

fn doc_str(doc: &DocumentMut, key: &str) -> Option<String> {
    doc.get(key)
        .and_then(Item::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn doc_curator_str(doc: &DocumentMut, key: &str) -> Option<String> {
    doc.get("curator")
        .and_then(Item::as_table_like)
        .and_then(|t| t.get(key))
        .and_then(Item::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn doc_float(doc: &DocumentMut, key: &str) -> Option<f64> {
    let item = doc.get(key)?;
    if let Some(f) = item.as_float() {
        return Some(f);
    }
    item.as_integer().map(|i| i as f64)
}

pub(crate) fn curator_table_mut(
    doc: &mut DocumentMut,
) -> Result<&mut dyn toml_edit::TableLike, String> {
    named_table_mut(doc, "curator", "worker.toml")
}

fn named_table_mut<'a>(
    doc: &'a mut DocumentMut,
    table: &str,
    label: &str,
) -> Result<&'a mut dyn toml_edit::TableLike, String> {
    if doc.get(table).is_none() {
        doc.insert(table, Item::Table(Table::new()));
    }
    doc.get_mut(table)
        .and_then(Item::as_table_like_mut)
        .ok_or_else(|| format!("{table} in {label} must be a table"))
}

fn remove_table_key(
    doc: &mut DocumentMut,
    table: &str,
    key: &str,
    label: &str,
) -> Result<bool, String> {
    let Some(item) = doc.get_mut(table) else {
        return Ok(false);
    };
    let Some(tbl) = item.as_table_like_mut() else {
        return Err(format!("{table} in {label} must be a table"));
    };
    let removed = tbl.remove(key).is_some();
    let empty = tbl.is_empty();
    if empty {
        doc.remove(table);
    }
    Ok(removed)
}

fn resolve_server_config_path(server_config: Option<&str>, sys: &Sys) -> PathBuf {
    if let Some(p) = server_config {
        return PathBuf::from(p);
    }
    read_config_path(&[], &sys.cwd, &sys.home)
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            PathBuf::from(superaligned_engine::service::config::home_config_path(
                &sys.home,
            ))
        })
}

fn load_server_doc_for_edit(path: &Path) -> Result<DocumentMut, String> {
    if !path.exists() {
        return Err(format!(
            "server config not found at {}; run `superaligned init` first",
            path.display()
        ));
    }
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("could not read {}: {e}", path.display()))?;
    raw.parse::<DocumentMut>()
        .map_err(|e| format!("could not parse {}: {e}", path.display()))
}

fn load_server_features(path: &Path, env: &Env) -> (EmbeddingsConfig, LearningConfig, bool) {
    if !path.exists() {
        return (
            EmbeddingsConfig::default(),
            LearningConfig::default(),
            false,
        );
    }
    match load_config_file(&path.to_string_lossy(), env, false) {
        Ok(cfg) => (cfg.embeddings, cfg.learning, true),
        Err(_) => (EmbeddingsConfig::default(), LearningConfig::default(), true),
    }
}

pub(crate) fn validate_curator_enable_prereqs(doc: &DocumentMut) -> Result<(), String> {
    if let Some(item) = doc.get("curator")
        && item.as_table_like().is_none()
    {
        return Err("curator in worker.toml must be a table".to_owned());
    }
    let provider = doc_str(doc, "provider").map(|s| s.to_ascii_lowercase());
    let llm_base = doc_str(doc, "llm_base_url");
    let llm_model = doc_str(doc, "llm_model");
    let is_openai = match provider.as_deref() {
        Some("openai") => true,
        None => llm_base.is_some() && llm_model.is_some(),
        _ => false,
    };
    let (fallback_base, fallback_model) = if is_openai {
        (llm_base, llm_model)
    } else {
        (None, None)
    };
    let base_url = doc_curator_str(doc, "base_url").or(fallback_base);
    let model = doc_curator_str(doc, "model").or(fallback_model);

    match (base_url, model) {
        (None, None) => Err(
            "cannot turn on the helper model: curator.base_url and curator.model are not configured; run: superaligned config set curator.base-url <url> && superaligned config set curator.model <model>"
                .to_owned(),
        ),
        (None, Some(_)) => Err(
            "cannot turn on the helper model: curator.base_url is not configured; run: superaligned config set curator.base-url <url>"
                .to_owned(),
        ),
        (Some(_), None) => Err(
            "cannot turn on the helper model: curator.model is not configured; run: superaligned config set curator.model <model>"
                .to_owned(),
        ),
        (Some(u), Some(_)) => {
            validate_curator_base_url(&u)?;
            Ok(())
        }
    }
}

pub(crate) fn doc_effective_explicit_curator_mode(doc: &DocumentMut) -> Option<CuratorMode> {
    doc_curator_str(doc, "mode").and_then(|m| CuratorMode::parse(&m))
}

fn default_listen_port(server_config: Option<&str>, sys: &Sys) -> u16 {
    if let Some(p) = server_config {
        return listen_port_from_config(Path::new(p));
    }
    read_config_path(&[], &sys.cwd, &sys.home)
        .ok()
        .map(|p| listen_port_from_config(Path::new(&p)))
        .unwrap_or(DEFAULT_LISTEN_PORT)
}

fn load_doc_for_edit(
    path: &Path,
    create_defaults: bool,
    listen_port: u16,
) -> Result<DocumentMut, String> {
    if path.exists() {
        let raw = std::fs::read_to_string(path)
            .map_err(|e| format!("could not read {}: {e}", path.display()))?;
        let doc = raw
            .parse::<DocumentMut>()
            .map_err(|e| format!("could not parse {}: {e}", path.display()))?;
        reject_server_config_doc(path, &doc)?;
        return Ok(doc);
    }
    let mut doc = DocumentMut::new();
    if create_defaults {
        doc["server_url"] = toml_edit::value(format!("http://127.0.0.1:{listen_port}"));
        doc["aclp_port"] = toml_edit::value(i64::from(DEFAULT_ACLP_PORT));
        doc["default_graph"] = toml_edit::value(DEFAULT_GRAPH);
    }
    Ok(doc)
}

fn save_doc(path: &Path, doc: &DocumentMut) -> Result<String, String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("could not create {}: {e}", parent.display()))?;
    }
    let mut body = doc.to_string();
    if !body.ends_with('\n') {
        body.push('\n');
    }
    let path_str = path.to_string_lossy().into_owned();
    write_private(&path_str, &body).map_err(|e| format!("could not write {path_str}: {e}"))?;
    Ok(path_str)
}

fn wrote_line(path: &str) -> String {
    if cfg!(unix) {
        format!("wrote {path} (mode 600)")
    } else {
        format!("wrote {path}")
    }
}

#[derive(Clone, Copy)]
enum RestartTarget<'a> {
    Real {
        server_config: Option<&'a str>,
    },
    #[cfg(test)]
    Stub(&'a (dyn Fn(&Sys) -> Result<(), String> + Sync)),
}

#[derive(Clone, Copy)]
enum RestartKind {
    Worker,
    Server,
    ServerAndWorker,
}

async fn run_restart(
    sys: &Sys,
    target: RestartTarget<'_>,
    kind: RestartKind,
) -> Result<(), String> {
    match target {
        #[cfg(test)]
        RestartTarget::Stub(restart_fn) => match kind {
            RestartKind::Worker | RestartKind::ServerAndWorker => restart_fn(sys),
            RestartKind::Server => Ok(()),
        },
        RestartTarget::Real { server_config } => match kind {
            RestartKind::Worker => service::restart_worker_or_migrate(server_config, sys).await,
            RestartKind::Server => service::restart_server_or_migrate(server_config, sys).await,
            RestartKind::ServerAndWorker => {
                let (server_legacy, worker_legacy) = service::migration_state(sys);
                if server_legacy || worker_legacy {
                    service::restart_server_or_migrate(server_config, sys).await
                } else {
                    let _ = service::restart_server_or_migrate(server_config, sys).await;
                    service::restart_worker_or_migrate(server_config, sys).await
                }
            }
        },
    }
}

async fn finish_mutation(
    mut out: Vec<String>,
    restart: bool,
    sys: &Sys,
    target: RestartTarget<'_>,
    kind: RestartKind,
) -> CommandResult {
    if restart {
        match run_restart(sys, target, kind).await {
            Ok(()) => {
                out.push("restarted worker service".to_owned());
                CommandResult::ok(out)
            }
            Err(e) => CommandResult {
                exit_code: 1,
                out,
                err: vec![
                    format!("restart failed: {e}"),
                    "hint: run `superaligned start --again`".to_owned(),
                ],
            },
        }
    } else {
        out.push("next: run superaligned start --again to apply changes".to_owned());
        CommandResult::ok(out)
    }
}

fn live_differs_from_config(cfg: &ResolvedWorkerConfig, health: &WorkerHealth) -> bool {
    let Some(ref live) = health.features else {
        return false;
    };
    if live
        .curator
        .as_deref()
        .is_some_and(|m| m != cfg.curator.mode.as_str())
    {
        return true;
    }
    if live
        .mid_turn_injection
        .is_some_and(|v| v != cfg.mid_turn_injection)
    {
        return true;
    }
    if live
        .session_instructions
        .is_some_and(|v| v != cfg.session_instructions)
    {
        return true;
    }
    if live.session_rules.is_some_and(|v| v != cfg.session_rules) {
        return true;
    }
    if live.session_dedup.is_some_and(|v| v != cfg.session_dedup) {
        return true;
    }
    if live
        .strict_workspace
        .is_some_and(|v| v != cfg.strict_workspace)
    {
        return true;
    }
    if live
        .inject_max_items
        .is_some_and(|v| v != cfg.inject_max_items)
    {
        return true;
    }
    if live
        .inject_max_tokens
        .is_some_and(|v| v != cfg.inject_max_tokens)
    {
        return true;
    }
    if live
        .inject_min_score
        .is_some_and(|v| (v - cfg.inject_min_score).abs() > 1e-9)
    {
        return true;
    }
    match (live.min_relevance, cfg.min_relevance) {
        (None, None) => false,
        (Some(a), Some(b)) => (a - b).abs() > 1e-9,
        _ => true,
    }
}

async fn run_show(argv: &[String], path: &Path, server_path: &Path, sys: &Sys) -> CommandResult {
    if has(argv, "--help") || has(argv, "-h") {
        return CommandResult::ok(config_sub_usage("show"));
    }
    let parsed = match parse_long(argv, &[], &["--all", "--json"]) {
        Ok(p) => p,
        Err(e) => {
            let mut err = vec![e];
            err.extend(config_sub_usage("show"));
            return CommandResult::fail(err);
        }
    };
    let as_json = parsed.iter().any(|(k, _)| k == "--json");
    let cfg = match load_effective_worker_config(path, &sys.env) {
        Ok(c) => c,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let (emb_cfg, engine_learning, server_exists) = load_server_features(server_path, &sys.env);
    let endpoint = cfg.aclp_endpoint();
    let health =
        probe_worker_healthz_timeout(&endpoint, cfg.aclp_token.as_deref(), SHOW_HEALTH_TIMEOUT)
            .await
            .ok();

    if as_json {
        let effective_min_rel = cfg.min_relevance.unwrap_or(DEFAULT_MIN_RELEVANCE);
        let payload = json!({
            "config_path": cfg.path.display().to_string(),
            "config_exists": cfg.exists,
            "server_config_path": server_path.display().to_string(),
            "server_config_exists": server_exists,
            "daemon": if health.is_some() { "running" } else { "not_reachable" },
            "live_health": health,
            "provider": cfg.provider,
            "llm_api_key_set": cfg.llm_api_key_set,
            "default_graph": cfg.default_graph,
            "features": {
                "curator": cfg.curator.mode.as_str(),
                "mid_turn_injection": cfg.mid_turn_injection,
                "session_instructions": cfg.session_instructions,
                "session_rules": cfg.session_rules,
                "session_dedup": cfg.session_dedup,
                "strict_workspace": cfg.strict_workspace,
                "min_relevance": cfg.min_relevance,
                "effective_min_relevance": effective_min_rel,
                "relevance_threshold_enabled": effective_min_rel > 0.0,
                "inject_max_items": cfg.inject_max_items,
                "inject_max_tokens": cfg.inject_max_tokens,
                "inject_min_score": cfg.inject_min_score,
                "allow_dm_in_groups": cfg.allow_dm_in_groups,
                "embeddings": emb_cfg.enabled,
                "learning": cfg.learning.enabled && engine_learning.enabled,
            },
            "curator": {
                "mode": cfg.curator.mode.as_str(),
                "base_url": cfg.curator.base_url,
                "model": cfg.curator.model,
                "api_key_set": cfg.curator.api_key_set,
                "timeout_ms": cfg.curator.timeout_ms,
                "max_items": cfg.curator.max_items,
                "max_tokens": cfg.curator.max_tokens,
                "ttl_secs": cfg.curator.ttl_secs,
                "min_interval_ms": cfg.curator.min_interval_ms,
                "candidate_limit": cfg.curator.candidate_limit,
            },
            "embeddings": {
                "enabled": emb_cfg.enabled,
                "mode": emb_cfg.mode.as_str(),
                "base_url": emb_cfg.effective_base_url(),
                "model": emb_cfg.effective_model(),
                "dimensions": emb_cfg.dimensions,
                "api_key_set": emb_cfg.api_key.is_some(),
                "timeout_ms": emb_cfg.effective_timeout_ms(),
                "min_cosine": emb_cfg.min_cosine,
            },
            "learning": {
                "enabled": cfg.learning.enabled && engine_learning.enabled,
                "worker_enabled": cfg.learning.enabled,
                "engine_enabled": engine_learning.enabled,
                "correction_detection": cfg.learning.correction_detection,
                "inferred_corroboration": cfg.learning.inferred_corroboration,
                "consolidation": cfg.learning.consolidation,
                "consolidation_interval_secs": cfg.learning.consolidation_interval_secs,
                "consolidation_batch_limit": cfg.learning.consolidation_batch_limit,
                "corroboration_threshold": cfg.learning.corroboration_threshold,
                "type_decay": engine_learning.type_decay,
                "candidate_filtering": engine_learning.candidate_filtering,
                "contradiction_suppression": engine_learning.contradiction_suppression,
                "dormancy_days_ephemeral": engine_learning.dormancy_days_ephemeral,
                "dormancy_days_code": engine_learning.dormancy_days_code,
            },
            "env_overrides": cfg.env_overrides,
        });
        let rendered = serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".to_owned());
        return CommandResult::ok(vec![rendered]);
    }

    let mut out = Vec::new();
    let state = if cfg.exists { "present" } else { "missing" };
    out.push(format!("config: {} ({state})", cfg.path.display()));
    out.push(format!("provider: {}", cfg.provider));
    match &health {
        Some(h) => {
            let ver = h
                .version
                .as_deref()
                .map(|v| format!(" (version {v})"))
                .unwrap_or_default();
            out.push(format!("worker: running{ver}"));
        }
        None => {
            out.push(format!("worker: not reachable ({endpoint}/healthz)"));
        }
    }

    let tag_env = |val: String, env_keys: &[&str]| -> String {
        if env_keys.iter().any(|k| cfg.has_env(k)) {
            format!("{val} [env]")
        } else {
            val
        }
    };

    let restart_note = health
        .as_ref()
        .filter(|h| live_differs_from_config(&cfg, h))
        .map(|_| {
            "\nnote: the running worker uses other settings; run superaligned start --again to apply these"
                .to_owned()
        });
    let learning_on = tag_env(
        on_off(cfg.learning.enabled && engine_learning.enabled).to_owned(),
        &["SUPERALIGNED_LEARNING_ENABLED"],
    );
    out.push(String::new());
    out.push("Settings:".to_owned());
    let rows = [
        (
            "helper-model",
            tag_env(
                on_off(!matches!(cfg.curator.mode, CuratorMode::Off)).to_owned(),
                &["SUPERALIGNED_CURATOR_MODE"],
            ),
        ),
        (
            "during-work",
            tag_env(
                on_off(cfg.mid_turn_injection).to_owned(),
                &["SUPERALIGNED_MID_TURN_INJECTION"],
            ),
        ),
        (
            "session-instructions",
            tag_env(
                on_off(cfg.session_instructions).to_owned(),
                &["SUPERALIGNED_SESSION_INSTRUCTIONS"],
            ),
        ),
        (
            "session-rules",
            tag_env(
                on_off(cfg.session_rules).to_owned(),
                &["SUPERALIGNED_SESSION_RULES"],
            ),
        ),
        (
            "no-repeats",
            tag_env(
                on_off(cfg.session_dedup).to_owned(),
                &["SUPERALIGNED_SESSION_DEDUP"],
            ),
        ),
        (
            "this-project-only",
            tag_env(
                on_off(cfg.strict_workspace).to_owned(),
                &["SUPERALIGNED_STRICT_WORKSPACE"],
            ),
        ),
        (
            "match-strength",
            tag_env(
                format_min_relevance(cfg.min_relevance),
                &["SUPERALIGNED_MIN_RELEVANCE"],
            ),
        ),
        (
            "inject-max-items",
            tag_env(
                cfg.inject_max_items.to_string(),
                &["SUPERALIGNED_INJECT_MAX_ITEMS"],
            ),
        ),
        (
            "inject-max-tokens",
            tag_env(
                cfg.inject_max_tokens.to_string(),
                &["SUPERALIGNED_INJECT_MAX_TOKENS"],
            ),
        ),
        (
            "inject-min-score",
            tag_env(
                if cfg.inject_min_score <= 0.0 {
                    "off (0.0)".to_owned()
                } else {
                    format!("{}", cfg.inject_min_score)
                },
                &["SUPERALIGNED_INJECT_MIN_SCORE"],
            ),
        ),
        ("dm-in-groups", on_off(cfg.allow_dm_in_groups).to_owned()),
        (
            "default-graph",
            tag_env(cfg.default_graph.clone(), &["SUPERALIGNED_GRAPH"]),
        ),
    ];
    if !parsed.iter().any(|(k, _)| k == "--all") {
        let main_rows = rows
            .into_iter()
            .filter(|(label, _)| {
                !matches!(
                    *label,
                    "dm-in-groups" | "inject-max-tokens" | "inject-min-score"
                )
            })
            .chain([
                ("embeddings", on_off(emb_cfg.enabled).to_owned()),
                ("learning", learning_on),
            ]);
        out.extend(main_rows.map(|(label, value)| format!("  {label:<22}{value}")));
        out.extend(restart_note);
        out.push(String::new());
        out.push("All settings: superaligned config show --all".to_owned());
        return CommandResult::ok(out);
    }
    for (label, value) in rows {
        out.push(format!("  {label:<22}{value}"));
    }

    out.push(String::new());
    out.push("Helper model:".to_owned());
    let base_url_display = match &cfg.curator.base_url {
        Some(u) if cfg.curator.base_url_inherited => format!("{u} (inherited)"),
        Some(u) => tag_env(u.clone(), &["SUPERALIGNED_CURATOR_BASE_URL"]),
        None => "(unset)".to_owned(),
    };
    let model_display = match &cfg.curator.model {
        Some(m) if cfg.curator.model_inherited => format!("{m} (inherited)"),
        Some(m) => tag_env(m.clone(), &["SUPERALIGNED_CURATOR_MODEL"]),
        None => "(unset)".to_owned(),
    };
    let api_key_display = if cfg.curator.api_key_set {
        if cfg.curator.api_key_inherited {
            "configured (inherited)".to_owned()
        } else {
            tag_env("configured".to_owned(), &["SUPERALIGNED_CURATOR_API_KEY"])
        }
    } else {
        "unset".to_owned()
    };
    let curator_rows = [
        (
            "curator.mode",
            tag_env(
                cfg.curator.mode.as_str().to_owned(),
                &["SUPERALIGNED_CURATOR_MODE"],
            ),
        ),
        ("curator.base-url", base_url_display),
        ("curator.model", model_display),
        ("curator.api-key", api_key_display),
        ("curator.timeout-ms", cfg.curator.timeout_ms.to_string()),
        ("curator.max-items", cfg.curator.max_items.to_string()),
        ("curator.max-tokens", cfg.curator.max_tokens.to_string()),
        ("curator.ttl-secs", cfg.curator.ttl_secs.to_string()),
        (
            "curator.min-interval-ms",
            cfg.curator.min_interval_ms.to_string(),
        ),
        (
            "curator.candidate-limit",
            cfg.curator.candidate_limit.to_string(),
        ),
    ];
    for (label, value) in curator_rows {
        out.push(format!("  {label:<25}{value}"));
    }

    out.push(String::new());
    out.push("Embeddings:".to_owned());
    let emb_rows = [
        ("embeddings", on_off(emb_cfg.enabled).to_owned()),
        ("embeddings.mode", emb_cfg.mode.as_str().to_owned()),
        (
            "embeddings.base-url",
            emb_cfg
                .effective_base_url()
                .unwrap_or_else(|| "(unset)".to_owned()),
        ),
        (
            "embeddings.model",
            if emb_cfg.effective_model().is_empty() {
                "(unset)".to_owned()
            } else {
                emb_cfg.effective_model()
            },
        ),
        ("embeddings.min-cosine", format!("{}", emb_cfg.min_cosine)),
        (
            "embeddings.timeout-ms",
            emb_cfg.effective_timeout_ms().to_string(),
        ),
        (
            "embeddings.api-key",
            if emb_cfg.api_key.is_some() {
                "configured".to_owned()
            } else {
                "unset".to_owned()
            },
        ),
    ];
    for (label, value) in emb_rows {
        out.push(format!("  {label:<25}{value}"));
    }

    out.push(String::new());
    out.push("Learning:".to_owned());
    let learning_rows = [
        ("learning", learning_on),
        (
            "learning-corrections",
            on_off(cfg.learning.correction_detection).to_owned(),
        ),
        (
            "learning-confirm",
            on_off(cfg.learning.inferred_corroboration && engine_learning.candidate_filtering)
                .to_owned(),
        ),
        (
            "learning-tidy",
            on_off(cfg.learning.consolidation).to_owned(),
        ),
        (
            "learning-fade",
            on_off(engine_learning.type_decay).to_owned(),
        ),
        (
            "learning.corroboration-threshold",
            cfg.learning.corroboration_threshold.to_string(),
        ),
        (
            "learning.consolidation-interval-secs",
            cfg.learning.consolidation_interval_secs.to_string(),
        ),
        (
            "learning.consolidation-batch-limit",
            cfg.learning.consolidation_batch_limit.to_string(),
        ),
    ];
    for (label, value) in learning_rows {
        out.push(format!("  {label:<37}{value}"));
    }

    out.extend(restart_note);

    CommandResult::ok(out)
}

async fn run_toggle(
    enable: bool,
    argv: &[String],
    path: &Path,
    server_path: &Path,
    listen_port: u16,
    sys: &Sys,
    target: RestartTarget<'_>,
) -> CommandResult {
    let sub = if enable { "enable" } else { "disable" };
    if has(argv, "--help") || has(argv, "-h") {
        return CommandResult::ok(config_sub_usage(sub));
    }
    let (pos, flags) = match parse_mixed(argv, &[], &["--restart", "--help"]) {
        Ok(v) => v,
        Err(e) => {
            let mut err = vec![e];
            err.extend(config_sub_usage(sub));
            return CommandResult::fail(err);
        }
    };
    if flags.iter().any(|(k, _)| k == "--help") {
        return CommandResult::ok(config_sub_usage(sub));
    }
    let restart = flags.iter().any(|(k, _)| k == "--restart");
    let [raw_feature] = pos.as_slice() else {
        let mut err = vec![format!(
            "config {sub} takes one setting (learning, helper-model, during-work, session-instructions, session-rules, no-repeats, this-project-only, match-strength, dm-in-groups, embeddings, learning-corrections, learning-confirm, learning-tidy, learning-fade)"
        )];
        err.extend(config_sub_usage(sub));
        return CommandResult::fail(err);
    };
    let Some(feature) = Feature::parse(raw_feature) else {
        return CommandResult::fail(vec![format!(
            "unknown setting {raw_feature:?}; choose one of: learning, helper-model, during-work, session-instructions, session-rules, no-repeats, this-project-only, match-strength, dm-in-groups, embeddings, learning-corrections, learning-confirm, learning-tidy, learning-fade"
        )]);
    };

    if matches!(feature, Feature::Embeddings | Feature::LearningDecay) {
        let mut sdoc = match load_server_doc_for_edit(server_path) {
            Ok(d) => d,
            Err(e) => return CommandResult::fail(vec![e]),
        };
        let detail = match feature {
            Feature::Embeddings => {
                let tbl = match named_table_mut(&mut sdoc, "embeddings", "config.toml") {
                    Ok(t) => t,
                    Err(e) => return CommandResult::fail(vec![e]),
                };
                tbl.insert("enabled", toml_edit::value(enable));
                if enable {
                    let cur_mode = tbl
                        .get("mode")
                        .and_then(Item::as_str)
                        .map(str::trim)
                        .unwrap_or("off");
                    if cur_mode == "off" || cur_mode.is_empty() {
                        let had_api_key = tbl.get("api_key").is_some();
                        let stale_openai_url =
                            tbl.get("base_url").and_then(Item::as_str).is_some_and(|u| {
                                let trimmed = u.trim();
                                trimmed.contains("openai.com")
                                    || trimmed.ends_with("/v1")
                                    || had_api_key
                            });
                        let stale_openai_model =
                            tbl.get("model").and_then(Item::as_str).is_some_and(|m| {
                                let trimmed = m.trim();
                                trimmed.starts_with("text-embedding-") || had_api_key
                            });
                        tbl.insert("mode", toml_edit::value("ollama"));
                        tbl.remove("api_key");
                        if stale_openai_url || had_api_key {
                            tbl.remove("base_url");
                            tbl.remove("dimensions");
                        }
                        if stale_openai_model || had_api_key {
                            tbl.remove("model");
                        }
                    }
                    if tbl.get("base_url").is_none()
                        && tbl.get("mode").and_then(Item::as_str) == Some("ollama")
                    {
                        tbl.insert("base_url", toml_edit::value(DEFAULT_OLLAMA_BASE_URL));
                    }
                    if tbl.get("model").is_none()
                        && tbl.get("mode").and_then(Item::as_str) == Some("ollama")
                    {
                        tbl.insert("model", toml_edit::value(DEFAULT_OLLAMA_MODEL));
                    }
                    format!(
                        "embeddings: on (mode {})",
                        tbl.get("mode").and_then(Item::as_str).unwrap_or("ollama")
                    )
                } else {
                    "embeddings: off".to_owned()
                }
            }
            Feature::LearningDecay => {
                let tbl = match named_table_mut(&mut sdoc, "learning", "config.toml") {
                    Ok(t) => t,
                    Err(e) => return CommandResult::fail(vec![e]),
                };
                tbl.insert("type_decay", toml_edit::value(enable));
                format!("learning-fade: {}", on_off(enable))
            }
            _ => String::new(),
        };
        let written = match save_doc(server_path, &sdoc) {
            Ok(p) => p,
            Err(e) => return CommandResult::fail(vec![e]),
        };
        let out = vec![wrote_line(&written), detail];
        return finish_mutation(out, restart, sys, target, RestartKind::Server).await;
    }

    let mut doc = match load_doc_for_edit(path, true, listen_port) {
        Ok(d) => d,
        Err(e) => return CommandResult::fail(vec![e]),
    };

    let mut mirrored_server_out: Option<String> = None;
    let detail = match (feature, enable) {
        (Feature::Curator, true) => {
            if let Err(e) = validate_curator_enable_prereqs(&doc) {
                return CommandResult::fail(vec![e]);
            }
            let tbl = match curator_table_mut(&mut doc) {
                Ok(t) => t,
                Err(e) => return CommandResult::fail(vec![e]),
            };
            tbl.insert("mode", toml_edit::value("async"));
            "helper-model: on".to_owned()
        }
        (Feature::Curator, false) => {
            let tbl = match curator_table_mut(&mut doc) {
                Ok(t) => t,
                Err(e) => return CommandResult::fail(vec![e]),
            };
            tbl.insert("mode", toml_edit::value("off"));
            "helper-model: off".to_owned()
        }
        (Feature::MidTurn, on) => {
            doc["mid_turn_injection"] = toml_edit::value(on);
            format!("{}: {}", feature.display_name(), on_off(on))
        }
        (Feature::SessionInstructions, on) => {
            doc["session_instructions"] = toml_edit::value(on);
            format!("{}: {}", feature.display_name(), on_off(on))
        }
        (Feature::SessionRules, on) => {
            doc["session_rules"] = toml_edit::value(on);
            format!("{}: {}", feature.display_name(), on_off(on))
        }
        (Feature::Dedup, on) => {
            doc["session_dedup"] = toml_edit::value(on);
            format!("{}: {}", feature.display_name(), on_off(on))
        }
        (Feature::StrictWorkspace, on) => {
            doc["strict_workspace"] = toml_edit::value(on);
            format!("{}: {}", feature.display_name(), on_off(on))
        }
        (Feature::DmInGroups, on) => {
            doc["allow_dm_in_groups"] = toml_edit::value(on);
            format!("{}: {}", feature.display_name(), on_off(on))
        }
        (Feature::RelevanceThreshold, true) => {
            if doc.get("min_relevance").is_none() {
                format!("match-strength: on (default {DEFAULT_MIN_RELEVANCE})")
            } else if let Some(v) = doc_float(&doc, "min_relevance")
                && v.is_finite()
                && v > 0.0
                && v <= 1.0
            {
                format!("match-strength: on (keeping min_relevance = {v})")
            } else {
                doc.remove("min_relevance");
                format!("match-strength: on (restored default {DEFAULT_MIN_RELEVANCE})")
            }
        }
        (Feature::RelevanceThreshold, false) => {
            doc["min_relevance"] = toml_edit::value(0.0_f64);
            "match-strength: off (min_relevance = 0.0)".to_owned()
        }
        (Feature::Learning, on) => {
            let tbl = match named_table_mut(&mut doc, "learning", "worker.toml") {
                Ok(t) => t,
                Err(e) => return CommandResult::fail(vec![e]),
            };
            tbl.insert("enabled", toml_edit::value(on));
            if server_path.exists()
                && let Ok(mut sdoc) = load_server_doc_for_edit(server_path)
                && let Ok(stbl) = named_table_mut(&mut sdoc, "learning", "config.toml")
            {
                stbl.insert("enabled", toml_edit::value(on));
                if let Ok(sp) = save_doc(server_path, &sdoc) {
                    mirrored_server_out = Some(wrote_line(&sp));
                }
            }
            format!("learning: {}", on_off(on))
        }
        (Feature::LearningCorrections, on) => {
            let tbl = match named_table_mut(&mut doc, "learning", "worker.toml") {
                Ok(t) => t,
                Err(e) => return CommandResult::fail(vec![e]),
            };
            tbl.insert("correction_detection", toml_edit::value(on));
            format!("learning-corrections: {}", on_off(on))
        }
        (Feature::LearningCorroboration, on) => {
            let tbl = match named_table_mut(&mut doc, "learning", "worker.toml") {
                Ok(t) => t,
                Err(e) => return CommandResult::fail(vec![e]),
            };
            tbl.insert("inferred_corroboration", toml_edit::value(on));
            if server_path.exists()
                && let Ok(mut sdoc) = load_server_doc_for_edit(server_path)
                && let Ok(stbl) = named_table_mut(&mut sdoc, "learning", "config.toml")
            {
                stbl.insert("candidate_filtering", toml_edit::value(on));
                if let Ok(sp) = save_doc(server_path, &sdoc) {
                    mirrored_server_out = Some(wrote_line(&sp));
                }
            }
            format!("learning-confirm: {}", on_off(on))
        }
        (Feature::LearningConsolidation, on) => {
            let tbl = match named_table_mut(&mut doc, "learning", "worker.toml") {
                Ok(t) => t,
                Err(e) => return CommandResult::fail(vec![e]),
            };
            tbl.insert("consolidation", toml_edit::value(on));
            format!("learning-tidy: {}", on_off(on))
        }
        (Feature::Embeddings | Feature::LearningDecay, _) => unreachable!(),
    };

    let written = match save_doc(path, &doc) {
        Ok(p) => p,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let mut out = vec![wrote_line(&written)];
    if let Some(sp) = mirrored_server_out {
        out.push(sp);
    }
    out.push(detail);
    let kind = if matches!(feature, Feature::Learning | Feature::LearningCorroboration) {
        RestartKind::ServerAndWorker
    } else {
        RestartKind::Worker
    };
    finish_mutation(out, restart, sys, target, kind).await
}

async fn run_set(
    argv: &[String],
    path: &Path,
    server_path: &Path,
    listen_port: u16,
    sys: &Sys,
    target: RestartTarget<'_>,
) -> CommandResult {
    if has(argv, "--help") || has(argv, "-h") {
        return CommandResult::ok(config_sub_usage("set"));
    }
    let (pos, flags) = match parse_mixed(argv, &[], &["--restart", "--help"]) {
        Ok(v) => v,
        Err(e) => {
            let mut err = vec![e];
            err.extend(config_sub_usage("set"));
            return CommandResult::fail(err);
        }
    };
    if flags.iter().any(|(k, _)| k == "--help") {
        return CommandResult::ok(config_sub_usage("set"));
    }
    let restart = flags.iter().any(|(k, _)| k == "--restart");
    let [raw_key, raw_val] = pos.as_slice() else {
        let mut err = vec!["config set requires <key> <value>".to_owned()];
        err.extend(config_sub_usage("set"));
        return CommandResult::fail(err);
    };
    let Some(key) = ConfigKey::parse(raw_key) else {
        return CommandResult::fail(vec![format!(
            "unknown setting {raw_key:?}; run `superaligned config set --help` to see them all"
        )]);
    };

    if key.is_server_only() {
        let mut sdoc = match load_server_doc_for_edit(server_path) {
            Ok(d) => d,
            Err(e) => return CommandResult::fail(vec![e]),
        };
        let display_val = match key {
            ConfigKey::EmbeddingsEnabled => {
                let v = match parse_bool_value(key.display_name(), raw_val) {
                    Ok(v) => v,
                    Err(e) => return CommandResult::fail(vec![e]),
                };
                let tbl = match named_table_mut(&mut sdoc, "embeddings", "config.toml") {
                    Ok(t) => t,
                    Err(e) => return CommandResult::fail(vec![e]),
                };
                tbl.insert("enabled", toml_edit::value(v));
                v.to_string()
            }
            ConfigKey::EmbeddingsMode => {
                let norm = raw_val.trim().to_ascii_lowercase();
                let Some(mode) = EmbeddingMode::parse(&norm) else {
                    return CommandResult::fail(vec![format!(
                        "embeddings.mode takes off, ollama, or openai, got {raw_val:?}"
                    )]);
                };
                let tbl = match named_table_mut(&mut sdoc, "embeddings", "config.toml") {
                    Ok(t) => t,
                    Err(e) => return CommandResult::fail(vec![e]),
                };
                tbl.insert("mode", toml_edit::value(mode.as_str()));
                mode.as_str().to_owned()
            }
            ConfigKey::EmbeddingsBaseUrl => {
                let validated = match validate_curator_base_url(raw_val) {
                    Ok(u) => u,
                    Err(e) => return CommandResult::fail(vec![e]),
                };
                let tbl = match named_table_mut(&mut sdoc, "embeddings", "config.toml") {
                    Ok(t) => t,
                    Err(e) => return CommandResult::fail(vec![e]),
                };
                tbl.insert("base_url", toml_edit::value(validated.as_str()));
                validated
            }
            ConfigKey::EmbeddingsModel => {
                let trimmed = raw_val.trim();
                if trimmed.is_empty() {
                    return CommandResult::fail(vec![
                        "embeddings.model must be a non-empty string".to_owned(),
                    ]);
                }
                let tbl = match named_table_mut(&mut sdoc, "embeddings", "config.toml") {
                    Ok(t) => t,
                    Err(e) => return CommandResult::fail(vec![e]),
                };
                tbl.insert("model", toml_edit::value(trimmed));
                trimmed.to_owned()
            }
            ConfigKey::EmbeddingsDimensions => {
                let v = match parse_positive_usize(key.display_name(), raw_val) {
                    Ok(v) if (16..=4096).contains(&v) => v,
                    Ok(_) => {
                        return CommandResult::fail(vec![
                            "embeddings.dimensions must be in [16, 4096]".to_owned(),
                        ]);
                    }
                    Err(e) => return CommandResult::fail(vec![e]),
                };
                let tbl = match named_table_mut(&mut sdoc, "embeddings", "config.toml") {
                    Ok(t) => t,
                    Err(e) => return CommandResult::fail(vec![e]),
                };
                tbl.insert(
                    "dimensions",
                    toml_edit::value(i64::try_from(v).unwrap_or(512)),
                );
                v.to_string()
            }
            ConfigKey::EmbeddingsApiKey => {
                let trimmed = raw_val.trim();
                if trimmed.is_empty() {
                    return CommandResult::fail(vec![
                        "embeddings.api-key must be a non-empty string".to_owned(),
                    ]);
                }
                let tbl = match named_table_mut(&mut sdoc, "embeddings", "config.toml") {
                    Ok(t) => t,
                    Err(e) => return CommandResult::fail(vec![e]),
                };
                tbl.insert("api_key", toml_edit::value(trimmed));
                "(set)".to_owned()
            }
            ConfigKey::EmbeddingsTimeoutMs => {
                let v = match parse_positive_u64(key.display_name(), raw_val) {
                    Ok(v) if (10..=60_000).contains(&v) => v,
                    Ok(_) => {
                        return CommandResult::fail(vec![
                            "embeddings.timeout-ms must be in [10, 60000]".to_owned(),
                        ]);
                    }
                    Err(e) => return CommandResult::fail(vec![e]),
                };
                let tbl = match named_table_mut(&mut sdoc, "embeddings", "config.toml") {
                    Ok(t) => t,
                    Err(e) => return CommandResult::fail(vec![e]),
                };
                tbl.insert(
                    "timeout_ms",
                    toml_edit::value(i64::try_from(v).unwrap_or(350)),
                );
                v.to_string()
            }
            ConfigKey::EmbeddingsMinCosine => {
                let v = match parse_min_relevance(key.display_name(), raw_val) {
                    Ok(v) => v,
                    Err(e) => return CommandResult::fail(vec![e]),
                };
                let tbl = match named_table_mut(&mut sdoc, "embeddings", "config.toml") {
                    Ok(t) => t,
                    Err(e) => return CommandResult::fail(vec![e]),
                };
                tbl.insert("min_cosine", toml_edit::value(v));
                format!("{v}")
            }
            ConfigKey::LearningTypeDecay
            | ConfigKey::LearningCandidateFiltering
            | ConfigKey::LearningContradictionSuppression => {
                let v = match parse_bool_value(key.display_name(), raw_val) {
                    Ok(v) => v,
                    Err(e) => return CommandResult::fail(vec![e]),
                };
                let (_, toml_key) = key.toml_location();
                let tbl = match named_table_mut(&mut sdoc, "learning", "config.toml") {
                    Ok(t) => t,
                    Err(e) => return CommandResult::fail(vec![e]),
                };
                tbl.insert(toml_key, toml_edit::value(v));
                v.to_string()
            }
            ConfigKey::LearningDormancyDaysEphemeral => {
                let v = match raw_val.trim().parse::<f64>() {
                    Ok(v) if v.is_finite() && (1.0..=3650.0).contains(&v) => v,
                    _ => {
                        return CommandResult::fail(vec![
                            "learning.dormancy-days-ephemeral must be in [1.0, 3650.0]".to_owned(),
                        ]);
                    }
                };
                let tbl = match named_table_mut(&mut sdoc, "learning", "config.toml") {
                    Ok(t) => t,
                    Err(e) => return CommandResult::fail(vec![e]),
                };
                tbl.insert("dormancy_days_ephemeral", toml_edit::value(v));
                format!("{v}")
            }
            ConfigKey::LearningDormancyDaysCode => {
                let v = match raw_val.trim().parse::<f64>() {
                    Ok(v) if v.is_finite() && (0.0..=3650.0).contains(&v) => v,
                    _ => {
                        return CommandResult::fail(vec![
                            "learning.dormancy-days-code must be in [0.0, 3650.0]".to_owned(),
                        ]);
                    }
                };
                let tbl = match named_table_mut(&mut sdoc, "learning", "config.toml") {
                    Ok(t) => t,
                    Err(e) => return CommandResult::fail(vec![e]),
                };
                tbl.insert("dormancy_days_code", toml_edit::value(v));
                format!("{v}")
            }
            _ => unreachable!(),
        };
        let written = match save_doc(server_path, &sdoc) {
            Ok(p) => p,
            Err(e) => return CommandResult::fail(vec![e]),
        };
        let out = vec![
            wrote_line(&written),
            format!("set {} = {display_val}", key.display_name()),
        ];
        return finish_mutation(out, restart, sys, target, RestartKind::Server).await;
    }

    let mut doc = match load_doc_for_edit(path, true, listen_port) {
        Ok(d) => d,
        Err(e) => return CommandResult::fail(vec![e]),
    };

    let display_val = match key {
        ConfigKey::MinRelevance => {
            let v = match parse_min_relevance(key.display_name(), raw_val) {
                Ok(v) => v,
                Err(e) => return CommandResult::fail(vec![e]),
            };
            doc["min_relevance"] = toml_edit::value(v);
            format!("{v}")
        }
        ConfigKey::InjectMaxItems => {
            let v = match parse_positive_usize(key.display_name(), raw_val) {
                Ok(v) => v,
                Err(e) => return CommandResult::fail(vec![e]),
            };
            let n = i64::try_from(v).unwrap_or(i64::MAX);
            doc["inject_max_items"] = toml_edit::value(n);
            v.to_string()
        }
        ConfigKey::InjectMaxTokens => {
            let v = match parse_positive_usize(key.display_name(), raw_val) {
                Ok(v) => v,
                Err(e) => return CommandResult::fail(vec![e]),
            };
            let n = i64::try_from(v).unwrap_or(i64::MAX);
            doc["inject_max_tokens"] = toml_edit::value(n);
            v.to_string()
        }
        ConfigKey::InjectMinScore => {
            let v = match parse_inject_min_score(key.display_name(), raw_val) {
                Ok(v) => v,
                Err(e) => return CommandResult::fail(vec![e]),
            };
            doc["inject_min_score"] = toml_edit::value(v);
            format!("{v}")
        }
        ConfigKey::StrictWorkspace => {
            let v = match parse_bool_value(key.display_name(), raw_val) {
                Ok(v) => v,
                Err(e) => return CommandResult::fail(vec![e]),
            };
            doc["strict_workspace"] = toml_edit::value(v);
            v.to_string()
        }
        ConfigKey::MidTurnInjection => {
            let v = match parse_bool_value(key.display_name(), raw_val) {
                Ok(v) => v,
                Err(e) => return CommandResult::fail(vec![e]),
            };
            doc["mid_turn_injection"] = toml_edit::value(v);
            v.to_string()
        }
        ConfigKey::SessionInstructions => {
            let v = match parse_bool_value(key.display_name(), raw_val) {
                Ok(v) => v,
                Err(e) => return CommandResult::fail(vec![e]),
            };
            doc["session_instructions"] = toml_edit::value(v);
            v.to_string()
        }
        ConfigKey::SessionRules => {
            let v = match parse_bool_value(key.display_name(), raw_val) {
                Ok(v) => v,
                Err(e) => return CommandResult::fail(vec![e]),
            };
            doc["session_rules"] = toml_edit::value(v);
            v.to_string()
        }
        ConfigKey::SessionDedup => {
            let v = match parse_bool_value(key.display_name(), raw_val) {
                Ok(v) => v,
                Err(e) => return CommandResult::fail(vec![e]),
            };
            doc["session_dedup"] = toml_edit::value(v);
            v.to_string()
        }
        ConfigKey::AllowDmInGroups => {
            let v = match parse_bool_value(key.display_name(), raw_val) {
                Ok(v) => v,
                Err(e) => return CommandResult::fail(vec![e]),
            };
            doc["allow_dm_in_groups"] = toml_edit::value(v);
            v.to_string()
        }
        ConfigKey::DefaultGraph => {
            let g = raw_val.trim();
            if GraphName::parse(g).is_none() {
                return CommandResult::fail(vec![format!(
                    "invalid graph name {g:?} (must start with a lowercase letter and use only lowercase letters, digits, or _)"
                )]);
            }
            doc["default_graph"] = toml_edit::value(g);
            g.to_owned()
        }
        ConfigKey::CuratorMode => {
            let mode = match parse_curator_mode(key.display_name(), raw_val) {
                Ok(m) => m,
                Err(e) => return CommandResult::fail(vec![e]),
            };
            if mode == CuratorMode::Async
                && let Err(e) = validate_curator_enable_prereqs(&doc)
            {
                return CommandResult::fail(vec![e]);
            }
            let tbl = match curator_table_mut(&mut doc) {
                Ok(t) => t,
                Err(e) => return CommandResult::fail(vec![e]),
            };
            tbl.insert("mode", toml_edit::value(mode.as_str()));
            mode.as_str().to_owned()
        }
        ConfigKey::CuratorBaseUrl => {
            let validated = match validate_curator_base_url(raw_val) {
                Ok(u) => u,
                Err(e) => return CommandResult::fail(vec![e]),
            };
            let tbl = match curator_table_mut(&mut doc) {
                Ok(t) => t,
                Err(e) => return CommandResult::fail(vec![e]),
            };
            tbl.insert("base_url", toml_edit::value(validated.as_str()));
            validated
        }
        ConfigKey::CuratorModel => {
            let trimmed = raw_val.trim();
            if trimmed.is_empty() {
                return CommandResult::fail(vec![
                    "curator.model must be a non-empty string".to_owned(),
                ]);
            }
            let tbl = match curator_table_mut(&mut doc) {
                Ok(t) => t,
                Err(e) => return CommandResult::fail(vec![e]),
            };
            tbl.insert("model", toml_edit::value(trimmed));
            trimmed.to_owned()
        }
        ConfigKey::CuratorApiKey => {
            let trimmed = raw_val.trim();
            if trimmed.is_empty() {
                return CommandResult::fail(vec![
                    "curator.api-key must be a non-empty string".to_owned(),
                ]);
            }
            let tbl = match curator_table_mut(&mut doc) {
                Ok(t) => t,
                Err(e) => return CommandResult::fail(vec![e]),
            };
            tbl.insert("api_key", toml_edit::value(trimmed));
            "(set)".to_owned()
        }
        ConfigKey::CuratorTimeoutMs => {
            let v = match parse_positive_u64(key.display_name(), raw_val) {
                Ok(v) => v,
                Err(e) => return CommandResult::fail(vec![e]),
            };
            let n = i64::try_from(v).unwrap_or(i64::MAX);
            let tbl = match curator_table_mut(&mut doc) {
                Ok(t) => t,
                Err(e) => return CommandResult::fail(vec![e]),
            };
            tbl.insert("timeout_ms", toml_edit::value(n));
            v.to_string()
        }
        ConfigKey::CuratorMaxItems => {
            let v = match parse_positive_usize(key.display_name(), raw_val) {
                Ok(v) => v,
                Err(e) => return CommandResult::fail(vec![e]),
            };
            let n = i64::try_from(v).unwrap_or(i64::MAX);
            let tbl = match curator_table_mut(&mut doc) {
                Ok(t) => t,
                Err(e) => return CommandResult::fail(vec![e]),
            };
            tbl.insert("max_items", toml_edit::value(n));
            v.to_string()
        }
        ConfigKey::CuratorMaxTokens => {
            let v = match parse_positive_usize(key.display_name(), raw_val) {
                Ok(v) => v,
                Err(e) => return CommandResult::fail(vec![e]),
            };
            let n = i64::try_from(v).unwrap_or(i64::MAX);
            let tbl = match curator_table_mut(&mut doc) {
                Ok(t) => t,
                Err(e) => return CommandResult::fail(vec![e]),
            };
            tbl.insert("max_tokens", toml_edit::value(n));
            v.to_string()
        }
        ConfigKey::CuratorTtlSecs => {
            let v = match parse_positive_u64(key.display_name(), raw_val) {
                Ok(v) => v,
                Err(e) => return CommandResult::fail(vec![e]),
            };
            let n = i64::try_from(v).unwrap_or(i64::MAX);
            let tbl = match curator_table_mut(&mut doc) {
                Ok(t) => t,
                Err(e) => return CommandResult::fail(vec![e]),
            };
            tbl.insert("ttl_secs", toml_edit::value(n));
            v.to_string()
        }
        ConfigKey::CuratorMinIntervalMs => {
            let v = match parse_non_negative_u64(key.display_name(), raw_val) {
                Ok(v) => v,
                Err(e) => return CommandResult::fail(vec![e]),
            };
            let n = i64::try_from(v).unwrap_or(i64::MAX);
            let tbl = match curator_table_mut(&mut doc) {
                Ok(t) => t,
                Err(e) => return CommandResult::fail(vec![e]),
            };
            tbl.insert("min_interval_ms", toml_edit::value(n));
            v.to_string()
        }
        ConfigKey::CuratorCandidateLimit => {
            let v = match parse_positive_u32(key.display_name(), raw_val) {
                Ok(v) => v,
                Err(e) => return CommandResult::fail(vec![e]),
            };
            let tbl = match curator_table_mut(&mut doc) {
                Ok(t) => t,
                Err(e) => return CommandResult::fail(vec![e]),
            };
            tbl.insert("candidate_limit", toml_edit::value(i64::from(v)));
            v.to_string()
        }
        ConfigKey::LearningEnabled
        | ConfigKey::LearningCorrectionDetection
        | ConfigKey::LearningInferredCorroboration
        | ConfigKey::LearningConsolidation => {
            let v = match parse_bool_value(key.display_name(), raw_val) {
                Ok(v) => v,
                Err(e) => return CommandResult::fail(vec![e]),
            };
            let (_, toml_key) = key.toml_location();
            let tbl = match named_table_mut(&mut doc, "learning", "worker.toml") {
                Ok(t) => t,
                Err(e) => return CommandResult::fail(vec![e]),
            };
            tbl.insert(toml_key, toml_edit::value(v));
            v.to_string()
        }
        ConfigKey::LearningConsolidationIntervalSecs => {
            let v = match parse_positive_u64(key.display_name(), raw_val) {
                Ok(v) => v,
                Err(e) => return CommandResult::fail(vec![e]),
            };
            let tbl = match named_table_mut(&mut doc, "learning", "worker.toml") {
                Ok(t) => t,
                Err(e) => return CommandResult::fail(vec![e]),
            };
            tbl.insert(
                "consolidation_interval_secs",
                toml_edit::value(i64::try_from(v).unwrap_or(i64::MAX)),
            );
            v.to_string()
        }
        ConfigKey::LearningConsolidationBatchLimit => {
            let v = match parse_positive_usize(key.display_name(), raw_val) {
                Ok(v) => v,
                Err(e) => return CommandResult::fail(vec![e]),
            };
            let tbl = match named_table_mut(&mut doc, "learning", "worker.toml") {
                Ok(t) => t,
                Err(e) => return CommandResult::fail(vec![e]),
            };
            tbl.insert(
                "consolidation_batch_limit",
                toml_edit::value(i64::try_from(v).unwrap_or(i64::MAX)),
            );
            v.to_string()
        }
        ConfigKey::LearningCorroborationThreshold => {
            let v = match parse_positive_u32(key.display_name(), raw_val) {
                Ok(v) if (1..=20).contains(&v) => v,
                Ok(_) => {
                    return CommandResult::fail(vec![
                        "learning.corroboration-threshold must be in [1, 20]".to_owned(),
                    ]);
                }
                Err(e) => return CommandResult::fail(vec![e]),
            };
            let tbl = match named_table_mut(&mut doc, "learning", "worker.toml") {
                Ok(t) => t,
                Err(e) => return CommandResult::fail(vec![e]),
            };
            tbl.insert("corroboration_threshold", toml_edit::value(i64::from(v)));
            v.to_string()
        }
        _ => unreachable!(),
    };

    let written = match save_doc(path, &doc) {
        Ok(p) => p,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let mut out = vec![wrote_line(&written)];
    if key.mirrors_to_server()
        && server_path.exists()
        && let Ok(mut sdoc) = load_server_doc_for_edit(server_path)
        && let Ok(stbl) = named_table_mut(&mut sdoc, "learning", "config.toml")
    {
        match key {
            ConfigKey::LearningEnabled => {
                if let Ok(v) = parse_bool_value(key.display_name(), raw_val) {
                    stbl.insert("enabled", toml_edit::value(v));
                }
            }
            ConfigKey::LearningCorroborationThreshold => {
                if let Ok(v) = parse_positive_u32(key.display_name(), raw_val) {
                    stbl.insert("corroboration_threshold", toml_edit::value(i64::from(v)));
                }
            }
            _ => {}
        }
        if let Ok(sp) = save_doc(server_path, &sdoc) {
            out.push(wrote_line(&sp));
        }
    }
    out.push(format!("set {} = {display_val}", key.display_name()));
    finish_mutation(out, restart, sys, target, RestartKind::Worker).await
}

async fn run_reset(
    argv: &[String],
    path: &Path,
    server_path: &Path,
    listen_port: u16,
    sys: &Sys,
    target: RestartTarget<'_>,
) -> CommandResult {
    if has(argv, "--help") || has(argv, "-h") {
        return CommandResult::ok(config_sub_usage("reset"));
    }
    let (pos, flags) = match parse_mixed(argv, &[], &["--restart", "--help"]) {
        Ok(v) => v,
        Err(e) => {
            let mut err = vec![e];
            err.extend(config_sub_usage("reset"));
            return CommandResult::fail(err);
        }
    };
    if flags.iter().any(|(k, _)| k == "--help") {
        return CommandResult::ok(config_sub_usage("reset"));
    }
    let restart = flags.iter().any(|(k, _)| k == "--restart");
    let [raw_key] = pos.as_slice() else {
        let mut err = vec!["config reset requires <key>".to_owned()];
        err.extend(config_sub_usage("reset"));
        return CommandResult::fail(err);
    };
    let Some(key) = ConfigKey::parse(raw_key) else {
        return CommandResult::fail(vec![format!(
            "unknown setting {raw_key:?}; run `superaligned config reset --help` to see them all"
        )]);
    };

    if key.is_server_only() {
        if !server_path.exists() {
            let out = vec![format!(
                "{} is already at default (no config at {})",
                key.display_name(),
                server_path.display()
            )];
            return CommandResult::ok(out);
        }
        let mut sdoc = match load_server_doc_for_edit(server_path) {
            Ok(d) => d,
            Err(e) => return CommandResult::fail(vec![e]),
        };
        let (Some(table), toml_key) = key.toml_location() else {
            return CommandResult::fail(vec!["invalid server key".to_owned()]);
        };
        let removed = match remove_table_key(&mut sdoc, table, toml_key, "config.toml") {
            Ok(r) => r,
            Err(e) => return CommandResult::fail(vec![e]),
        };
        if !removed {
            return CommandResult::ok(vec![format!(
                "{} is already at default",
                key.display_name()
            )]);
        }
        let written = match save_doc(server_path, &sdoc) {
            Ok(p) => p,
            Err(e) => return CommandResult::fail(vec![e]),
        };
        let out = vec![
            wrote_line(&written),
            format!("reset {} to default", key.display_name()),
        ];
        return finish_mutation(out, restart, sys, target, RestartKind::Server).await;
    }

    if !path.exists() {
        let out = vec![format!(
            "{} is already at default (no config at {})",
            key.display_name(),
            path.display()
        )];
        return if restart {
            finish_mutation(out, true, sys, target, RestartKind::Worker).await
        } else {
            CommandResult::ok(out)
        };
    }

    let mut doc = match load_doc_for_edit(path, false, listen_port) {
        Ok(d) => d,
        Err(e) => return CommandResult::fail(vec![e]),
    };

    let removed = match key.toml_location() {
        (None, toml_key) => doc.remove(toml_key).is_some(),
        (Some(table), toml_key) => match remove_table_key(&mut doc, table, toml_key, "worker.toml")
        {
            Ok(r) => r,
            Err(e) => return CommandResult::fail(vec![e]),
        },
    };

    if !removed {
        let out = vec![format!("{} is already at default", key.display_name())];
        return if restart {
            finish_mutation(out, true, sys, target, RestartKind::Worker).await
        } else {
            CommandResult::ok(out)
        };
    }

    let mut out = Vec::new();
    let written = match save_doc(path, &doc) {
        Ok(p) => p,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    out.push(wrote_line(&written));
    out.push(format!("reset {} to default", key.display_name()));

    if matches!(key, ConfigKey::CuratorBaseUrl | ConfigKey::CuratorModel)
        && doc_effective_explicit_curator_mode(&doc) == Some(CuratorMode::Async)
        && let Err(warn) = validate_curator_enable_prereqs(&doc)
    {
        out.push(format!("warning: {warn}"));
    }

    finish_mutation(out, restart, sys, target, RestartKind::Worker).await
}

async fn run_config_inner(
    argv: &[String],
    server_config: Option<&str>,
    sys: &Sys,
    target: RestartTarget<'_>,
) -> CommandResult {
    let (worker_config, stripped) = match strip_worker_config(argv) {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let path = resolve_worker_config_path(worker_config.as_deref(), sys);
    let server_path = resolve_server_config_path(server_config, sys);
    let listen_port = default_listen_port(server_config, sys);
    let Some(first) = stripped.first().map(String::as_str) else {
        return run_show(&[], &path, &server_path, sys).await;
    };
    if first == "--help" || first == "-h" {
        return CommandResult::ok(config_usage());
    }
    if first.starts_with("--") {
        return run_show(&stripped, &path, &server_path, sys).await;
    }
    let rest = &stripped[1..];
    match first {
        "show" => run_show(rest, &path, &server_path, sys).await,
        "enable" => run_toggle(true, rest, &path, &server_path, listen_port, sys, target).await,
        "disable" => run_toggle(false, rest, &path, &server_path, listen_port, sys, target).await,
        "set" => run_set(rest, &path, &server_path, listen_port, sys, target).await,
        "reset" => run_reset(rest, &path, &server_path, listen_port, sys, target).await,
        other => {
            let mut err = vec![format!("unknown config command: {other}")];
            err.extend(config_usage());
            CommandResult::fail(err)
        }
    }
}

#[cfg(test)]
async fn run_config_with_restart(
    argv: &[String],
    server_config: Option<&str>,
    sys: &Sys,
    restart_fn: &(dyn Fn(&Sys) -> Result<(), String> + Sync),
) -> CommandResult {
    run_config_inner(argv, server_config, sys, RestartTarget::Stub(restart_fn)).await
}

pub async fn run_config(argv: &[String], server_config: Option<&str>, sys: &Sys) -> CommandResult {
    match argv.first().map(String::as_str) {
        Some("learning") => return run_setup(&argv[1..], server_config, sys).await,
        Some("embeddings") => return run_embeddings(&argv[1..], server_config, sys).await,
        Some("provider") => return provider::run_provider(&argv[1..], sys).await,
        _ => {}
    }
    run_config_inner(
        argv,
        server_config,
        sys,
        RestartTarget::Real { server_config },
    )
    .await
}

#[cfg(test)]
mod tests;
