//! The parsed configuration and everything that produces one: the reader over
//! an already-merged object, the loader over a file, the home discovery, the config-path rungs and the host predicates.

use std::collections::HashSet;
use std::path::Path;

use bfm_core::js_json::JsonValue;

#[cfg(test)]
use super::schema::Default;
use super::schema::{FIELDS, config_fields};
use super::validate::{default_value, validate};
use super::{ConfigError, SECRET_ENV, expand_tilde, join_path, secret_env_value};
use bfm_core::compat::{Env, env_value};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NamespacePolicy {
    pub name: String,
    pub profiles: Vec<String>,
}

macro_rules! enum_field {
    ($(#[$outer:meta])* $name:ident, $($(#[$attr:meta])* $variant:ident => $text:literal),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        $(#[$outer])*
        pub enum $name {
            $($(#[$attr])* $variant),+
        }

        impl $name {
            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self {
                    $($name::$variant => $text),+
                }
            }

            #[must_use]
            pub fn parse(value: &str) -> Option<Self> {
                match value {
                    $($text => Some($name::$variant),)+
                    _ => None,
                }
            }
        }
    };
}

enum_field!(
    StorageDriver,
    Sqlite => "sqlite",
    Postgres => "postgres",
    PostgresEmbedded => "postgres-embedded",
);
enum_field!(CacheDriver, None => "none", Memory => "memory");
enum_field!(EmbeddingDriver, OpenAiCompatible => "openai-compatible", None => "none");
enum_field!(
    LlmProvider,
    Codex => "codex",
    OpenAi => "openai",
    Claude => "claude",
    OpenCode => "opencode",
    ChatGpt => "chatgpt",
);
enum_field!(LogLevel, Error => "error", Warn => "warn", Info => "info");
enum_field!(BackupDriver, None => "none", Filesystem => "filesystem", S3 => "s3");

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub data_dir: String,
    pub default_namespace: String,
    pub namespaces: Vec<NamespacePolicy>,
    pub listen_address: String,
    pub ui_origins: Vec<String>,
    pub probe_set_path: Option<String>,
    pub listen_port: u32,
    pub aclp_listen_port: Option<u32>,
    pub storage_driver: StorageDriver,
    pub log_level: LogLevel,
    pub database_url: Option<String>,
    pub cache_driver: CacheDriver,
    pub embedding_driver: EmbeddingDriver,
    pub embedding_base_url: String,
    pub embedding_api_key: Option<String>,
    pub embedding_model: String,
    pub embedding_dimensions: Option<u32>,
    pub embedding_timeout_ms: u32,
    pub embedding_max_retries: u32,
    pub llm_provider: LlmProvider,
    pub llm_base_url: String,
    pub llm_api_key: Option<String>,
    pub llm_concurrency: u32,
    pub llm_timeout_ms: u32,
    pub codex_executable: String,
    pub codex_home: String,
    pub claude_executable: String,
    pub claude_home: Option<String>,
    pub opencode_executable: String,
    pub opencode_home: String,
    pub model_fast: String,
    pub model_deep: String,
    pub buffer_max_turns: u32,
    pub buffer_max_minutes: u32,
    pub extraction_min_chars: u32,
    pub recall_token_budget: u32,
    pub recall_max_results: u32,
    pub recall_include_source: bool,
    pub mmr_lambda: f64,
    pub graph_max_hops: u32,
    pub graph_beam_width: u32,
    pub graph_min_score: f64,
    pub graph_hop_decay: f64,
    pub recall_prompt_min_similarity: f64,
    pub semantic_dedup_threshold: f64,
    pub correction_confidence_floor: f64,
    pub never_store_patterns_path: Option<String>,
    pub ingest_log_retention_days: u32,
    pub ingest_log_max_age_days: u32,
    pub ingest_queue_max_depth: u32,
    pub ingest_queue_workers: u32,
    pub ingest_queue_max_attempts: u32,
    pub ingest_queue_lease_secs: u32,
    pub ingest_queue_done_retention_days: u32,
    pub ingest_max_batch: u32,
    pub ingest_max_body_bytes: u32,
    pub ingest_stream_idle_secs: u32,
    pub ingest_stream_max_items: u32,
    pub observability_interval_minutes: u32,
    pub backup_driver: BackupDriver,
    pub backup_dir: Option<String>,
    pub backup_time_of_day: String,
    pub backup_keep_daily: u32,
    pub backup_keep_weekly: u32,
    pub backup_pg_dump: bool,
    pub backup_ingest_log_archive_days: u32,
    pub pg_pool_max: u32,
    pub http_max_connections: u32,
}

fn field<'a>(object: &'a [(String, JsonValue)], key: &str) -> &'a JsonValue {
    static NULL: JsonValue = JsonValue::Null;
    object
        .iter()
        .find(|(name, _)| name == key)
        .map_or(&NULL, |(_, value)| value)
}

fn string_of(object: &[(String, JsonValue)], key: &str) -> String {
    match field(object, key) {
        JsonValue::String(value) => value.clone(),
        _ => String::new(),
    }
}

fn optional_string_of(object: &[(String, JsonValue)], key: &str) -> Option<String> {
    match field(object, key) {
        JsonValue::String(value) => Some(value.clone()),
        _ => None,
    }
}

fn bool_of(object: &[(String, JsonValue)], key: &str) -> bool {
    matches!(field(object, key), JsonValue::Bool(true))
}

fn number_of(object: &[(String, JsonValue)], key: &str) -> u32 {
    match field(object, key) {
        JsonValue::Number(value) if *value >= 0.0 => *value as u32,
        _ => 0,
    }
}

fn optional_number_of(object: &[(String, JsonValue)], key: &str) -> Option<u32> {
    match field(object, key) {
        JsonValue::Number(value) if *value >= 0.0 => Some(*value as u32),
        _ => None,
    }
}

fn ratio_of(object: &[(String, JsonValue)], key: &str) -> f64 {
    match field(object, key) {
        JsonValue::Number(value) => *value,
        _ => 0.0,
    }
}

fn strings_of(object: &[(String, JsonValue)], key: &str) -> Vec<String> {
    match field(object, key) {
        JsonValue::Array(items) => items
            .iter()
            .filter_map(|item| match item {
                JsonValue::String(value) => Some(value.clone()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn namespaces_of(object: &[(String, JsonValue)]) -> Vec<NamespacePolicy> {
    match field(object, "namespaces") {
        JsonValue::Array(items) => items
            .iter()
            .filter_map(|item| match item {
                JsonValue::Object(entries) => Some(NamespacePolicy {
                    name: string_of(entries, "name"),
                    profiles: strings_of(entries, "profiles"),
                }),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

impl Config {
    fn from_object(object: &[(String, JsonValue)]) -> Self {
        let enum_of = |key: &str| -> &str {
            match field(object, key) {
                JsonValue::String(value) => value.as_str(),
                _ => "",
            }
        };
        Self {
            data_dir: string_of(object, "data_dir"),
            default_namespace: string_of(object, "default_namespace"),
            namespaces: namespaces_of(object),
            listen_address: string_of(object, "listen_address"),
            ui_origins: strings_of(object, "ui_origins"),
            probe_set_path: optional_string_of(object, "probe_set_path"),
            listen_port: number_of(object, "listen_port"),
            aclp_listen_port: optional_number_of(object, "aclp_listen_port"),
            storage_driver: StorageDriver::parse(enum_of("storage_driver"))
                .unwrap_or(StorageDriver::PostgresEmbedded),
            log_level: LogLevel::parse(enum_of("log_level")).unwrap_or(LogLevel::Info),
            database_url: optional_string_of(object, "database_url"),
            cache_driver: CacheDriver::parse(enum_of("cache_driver")).unwrap_or(CacheDriver::None),
            embedding_driver: EmbeddingDriver::parse(enum_of("embedding_driver"))
                .unwrap_or(EmbeddingDriver::OpenAiCompatible),
            embedding_base_url: string_of(object, "embedding_base_url"),
            embedding_api_key: optional_string_of(object, "embedding_api_key"),
            embedding_model: string_of(object, "embedding_model"),
            embedding_dimensions: optional_number_of(object, "embedding_dimensions"),
            embedding_timeout_ms: number_of(object, "embedding_timeout_ms"),
            embedding_max_retries: number_of(object, "embedding_max_retries"),
            llm_provider: LlmProvider::parse(enum_of("llm_provider"))
                .unwrap_or(LlmProvider::OpenAi),
            llm_base_url: string_of(object, "llm_base_url"),
            llm_api_key: optional_string_of(object, "llm_api_key"),
            llm_concurrency: number_of(object, "llm_concurrency"),
            llm_timeout_ms: number_of(object, "llm_timeout_ms"),
            codex_executable: string_of(object, "codex_executable"),
            codex_home: string_of(object, "codex_home"),
            claude_executable: string_of(object, "claude_executable"),
            claude_home: optional_string_of(object, "claude_home"),
            opencode_executable: string_of(object, "opencode_executable"),
            opencode_home: string_of(object, "opencode_home"),
            model_fast: string_of(object, "model_fast"),
            model_deep: string_of(object, "model_deep"),
            buffer_max_turns: number_of(object, "buffer_max_turns"),
            buffer_max_minutes: number_of(object, "buffer_max_minutes"),
            extraction_min_chars: number_of(object, "extraction_min_chars"),
            recall_token_budget: number_of(object, "recall_token_budget"),
            recall_max_results: number_of(object, "recall_max_results"),
            recall_include_source: bool_of(object, "recall_include_source"),
            mmr_lambda: ratio_of(object, "mmr_lambda"),
            graph_max_hops: number_of(object, "graph_max_hops"),
            graph_beam_width: number_of(object, "graph_beam_width"),
            graph_min_score: ratio_of(object, "graph_min_score"),
            graph_hop_decay: ratio_of(object, "graph_hop_decay"),
            recall_prompt_min_similarity: ratio_of(object, "recall_prompt_min_similarity"),
            semantic_dedup_threshold: ratio_of(object, "semantic_dedup_threshold"),
            correction_confidence_floor: ratio_of(object, "correction_confidence_floor"),
            never_store_patterns_path: optional_string_of(object, "never_store_patterns_path"),
            ingest_log_retention_days: number_of(object, "ingest_log_retention_days"),
            ingest_log_max_age_days: number_of(object, "ingest_log_max_age_days"),
            ingest_queue_max_depth: number_of(object, "ingest_queue_max_depth"),
            ingest_queue_workers: number_of(object, "ingest_queue_workers"),
            ingest_queue_max_attempts: number_of(object, "ingest_queue_max_attempts"),
            ingest_queue_lease_secs: number_of(object, "ingest_queue_lease_secs"),
            ingest_queue_done_retention_days: number_of(object, "ingest_queue_done_retention_days"),
            ingest_max_batch: number_of(object, "ingest_max_batch"),
            ingest_max_body_bytes: number_of(object, "ingest_max_body_bytes"),
            ingest_stream_idle_secs: number_of(object, "ingest_stream_idle_secs"),
            ingest_stream_max_items: number_of(object, "ingest_stream_max_items"),
            observability_interval_minutes: number_of(object, "observability_interval_minutes"),
            backup_driver: BackupDriver::parse(enum_of("backup_driver"))
                .unwrap_or(BackupDriver::None),
            backup_dir: optional_string_of(object, "backup_dir"),
            backup_time_of_day: string_of(object, "backup_time_of_day"),
            backup_keep_daily: number_of(object, "backup_keep_daily"),
            backup_keep_weekly: number_of(object, "backup_keep_weekly"),
            backup_pg_dump: bool_of(object, "backup_pg_dump"),
            backup_ingest_log_archive_days: number_of(object, "backup_ingest_log_archive_days"),
            pg_pool_max: number_of(object, "pg_pool_max"),
            http_max_connections: number_of(object, "http_max_connections"),
        }
    }
}

fn bare(hostname: &str) -> String {
    let mut host = hostname;
    if let Some(stripped) = host.strip_prefix('[') {
        host = stripped;
    }
    if let Some(stripped) = host.strip_suffix(']') {
        host = stripped;
    }
    host.to_lowercase()
}

fn dotted_quad(host: &str) -> Option<[u16; 4]> {
    let parts: Vec<&str> = host.split('.').collect();
    if parts.len() != 4 {
        return None;
    }
    let mut values = [0_u16; 4];
    for (index, part) in parts.iter().enumerate() {
        if part.is_empty() || part.len() > 3 || !part.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        let value: u16 = match part.parse() {
            Ok(value) => value,
            Err(_) => return None,
        };
        if value > 255 {
            return None;
        }
        values[index] = value;
    }
    Some(values)
}

#[must_use]
pub fn is_loopback_host(hostname: &str) -> bool {
    let host = bare(hostname);
    if host == "localhost" || host.ends_with(".localhost") {
        return true;
    }
    if host == "::1" || host == "0:0:0:0:0:0:0:1" {
        return true;
    }
    // The whole 127.0.0.0/8 block is loopback, not just 127.0.0.1.
    matches!(dotted_quad(&host), Some(parts) if parts[0] == 127)
}

/// Anywhere an endpoint can sit without being on the public internet: loopback,
/// the RFC 1918 ranges, link-local, the CGNAT block, a bare hostname only a
/// local resolver can answer, and the suffixes an internal resolver serves.
#[must_use]
pub fn is_private_host(hostname: &str) -> bool {
    let host = bare(hostname);
    if is_loopback_host(&host) {
        return true;
    }
    for suffix in [
        "local",
        "internal",
        "lan",
        "home",
        "intranet",
        "localdomain",
    ] {
        if host == suffix || host.ends_with(&format!(".{suffix}")) {
            return true;
        }
    }
    if !host.contains('.') && !host.contains(':') {
        return true;
    }
    if is_ipv6_private(&host) {
        return true;
    }
    let Some([a, b, _, _]) = dotted_quad(&host) else {
        return false;
    };
    if a == 10 {
        return true;
    }
    if a == 192 && b == 168 {
        return true;
    }
    if a == 172 && (16..=31).contains(&b) {
        return true;
    }
    if a == 169 && b == 254 {
        return true;
    }
    // 100.64.0.0/10, the carrier-grade NAT range.
    a == 100 && (64..=127).contains(&b)
}

/// Unique local addresses, fc00::/7, and IPv6 link-local, fe80::/10.
fn is_ipv6_private(host: &str) -> bool {
    let bytes = host.as_bytes();
    if bytes.len() >= 5 && bytes[0] == b'f' && (bytes[1] == b'c' || bytes[1] == b'd') {
        return bytes[2..4].iter().all(u8::is_ascii_hexdigit) && bytes[4] == b':';
    }
    if bytes.len() >= 4 && bytes[0] == b'f' && bytes[1] == b'e' {
        return matches!(bytes[2], b'8' | b'9' | b'a' | b'b')
            && bytes[3].is_ascii_hexdigit()
            && bytes.get(4) == Some(&b':');
    }
    false
}

#[must_use]
pub fn config_invariant(
    ingest_log_max_age_days: u32,
    ingest_log_retention_days: u32,
    default_namespace: &str,
    namespaces: &[NamespacePolicy],
) -> Option<String> {
    if ingest_log_max_age_days <= ingest_log_retention_days {
        return Some(format!(
            "ingest_log_max_age_days ({ingest_log_max_age_days}) must exceed ingest_log_retention_days ({ingest_log_retention_days})"
        ));
    }
    let mut declared: HashSet<&str> = HashSet::with_capacity(namespaces.len() + 1);
    declared.insert(default_namespace);
    for policy in namespaces {
        declared.insert(policy.name.as_str());
    }
    let overlap = usize::from(
        namespaces
            .iter()
            .any(|policy| policy.name == default_namespace),
    );
    if declared.len() != namespaces.len() + 1 - overlap {
        return Some("namespaces must not repeat a name".to_owned());
    }
    for policy in namespaces {
        let mut ids: HashSet<&str> = HashSet::with_capacity(policy.profiles.len());
        if let Some(id) = policy.profiles.iter().find(|id| !ids.insert(id.as_str())) {
            return Some(format!(
                "namespace {} lists profile {id} twice",
                policy.name
            ));
        }
    }
    None
}

impl Config {
    #[must_use]
    pub fn aclp_port(&self) -> Option<u16> {
        let port = self
            .aclp_listen_port
            .unwrap_or(self.listen_port.saturating_add(1));
        u16::try_from(port).ok()
    }

    #[must_use]
    pub fn invariant(&self) -> Option<String> {
        config_invariant(
            self.ingest_log_max_age_days,
            self.ingest_log_retention_days,
            &self.default_namespace,
            &self.namespaces,
        )
    }
}

#[must_use]
pub fn home_config_path(home: &str) -> String {
    bfm_core::compat::home_config(home)
}

fn valid_time_of_day(text: &str) -> bool {
    let Some((h, m)) = text.split_once(':') else {
        return false;
    };
    let ok = |v: &str, max: u32| v.len() == 2 && v.parse::<u32>().is_ok_and(|n| n <= max);
    ok(h, 23) && ok(m, 59)
}

fn default_from_home(home: &str, file: &str) -> String {
    format!("{}/{file}", bfm_core::compat::state_dir(home))
}

pub fn read_config_path(argv: &[String], cwd: &str, home: &str) -> Result<String, ConfigError> {
    if let Some(index) = argv.iter().position(|argument| argument == "--config") {
        return match argv.get(index + 1) {
            Some(value) if !value.starts_with("--") => Ok(value.clone()),
            _ => Err(ConfigError::message("--config requires a path")),
        };
    }
    let local = bfm_core::compat::config_name_in(cwd);
    if Path::new(&join_path(cwd, local)).exists() {
        return Ok(local.to_owned());
    }
    Ok(home_config_path(home))
}

pub fn load_config_file(
    config_path: &str,
    env: &Env,
    home: &str,
    check_permissions: bool,
) -> Result<Config, ConfigError> {
    let resolved = expand_tilde(config_path);
    let metadata = match std::fs::metadata(&resolved) {
        Ok(metadata) => metadata,
        Err(_) => {
            return Err(ConfigError::message(format!(
                "config file not found: {resolved}"
            )));
        }
    };
    if check_permissions {
        let mode = unix_mode(&metadata);
        if mode & 0o077 != 0 {
            return Err(ConfigError::message(format!(
                "config file is group- or world-readable ({mode:o}): {resolved} - chmod 600 it",
                mode = mode & 0o777
            )));
        }
    }
    let raw = match std::fs::read_to_string(&resolved) {
        Ok(raw) => raw,
        Err(error) => {
            return Err(ConfigError::message(format!(
                "config file is not valid TOML: {resolved} ({error})"
            )));
        }
    };
    let parsed = match bfm_core::toml_json::parse(&raw) {
        Ok(parsed) => parsed,
        Err(error) => {
            return Err(ConfigError::message(format!(
                "config file is not valid TOML: {resolved} ({error})"
            )));
        }
    };
    parse_config(&parsed, env, home)
}

fn unix_mode(metadata: &std::fs::Metadata) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        metadata.permissions().mode()
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        0
    }
}

// Keys of removed features. A config or stored settings file written by an
// earlier release carries some of them; refusing them as unrecognized would
// stop each existing install from starting, so they are discarded on read and
// never written.
pub const LEGACY_KEYS: [&str; 24] = [
    "token_store_path",
    "public_url",
    "retention_archive_days",
    "retention_protected_categories",
    "maintenance_proposal_only",
    "alarm_window_hours",
    "alarm_baseline_days",
    "alarm_cooldown_hours",
    "alarm_duplicate_share",
    "telegram_bot_token",
    "telegram_chat_id",
    "telegram_thread_id",
    "redis_url",
    "privateTiers",
    "identityAllowList",
    "credentialIndex",
    "tokenLabels",
    "machineClients",
    "graph_enabled",
    "decision_provider",
    "decision_base_url",
    "decision_model",
    "decision_api_key",
    "decision_timeout_ms",
];

pub const RENAMED_KEYS: [(&str, &str); 7] = [
    ("journal_retention_days", "ingest_log_retention_days"),
    ("journal_max_age_days", "ingest_log_max_age_days"),
    ("recall_journal_retention_days", "recall_log_retention_days"),
    (
        "backup_journal_archive_days",
        "backup_ingest_log_archive_days",
    ),
    ("queue_retention_days", "ingest_log_retention_days"),
    ("queue_max_age_days", "ingest_log_max_age_days"),
    (
        "backup_queue_archive_days",
        "backup_ingest_log_archive_days",
    ),
];

/// Moves a value written under a key's earlier name to its current name, so
/// an install that stored the earlier name keeps its setting.
pub fn rename_legacy_keys(object: &mut Vec<(String, JsonValue)>) {
    for (old, new) in RENAMED_KEYS {
        let Some(at) = object.iter().position(|(k, _)| k == old) else {
            continue;
        };
        let (_, value) = object.remove(at);
        if !object.iter().any(|(k, _)| k == new) {
            object.push((new.to_owned(), value));
        }
    }
}

fn has_key(object: &[(String, JsonValue)], key: &str) -> bool {
    object.iter().any(|(name, _)| name == key)
}

fn set_key(object: &mut Vec<(String, JsonValue)>, key: &str, value: JsonValue) {
    if let Some(slot) = object.iter_mut().find(|(name, _)| name == key) {
        slot.1 = value;
        return;
    }
    object.push((key.to_owned(), value));
}

pub fn parse_config(raw: &JsonValue, env: &Env, home: &str) -> Result<Config, ConfigError> {
    let JsonValue::Object(input) = raw else {
        return Err(ConfigError::message("config must be a TOML table"));
    };
    let mut merged = input.clone();
    merged.retain(|(key, _)| !LEGACY_KEYS.contains(&key.as_str()));
    rename_legacy_keys(&mut merged);
    if !has_key(&merged, "data_dir") {
        set_key(
            &mut merged,
            "data_dir",
            JsonValue::String(default_from_home(home, "data")),
        );
    }
    for entry in &SECRET_ENV {
        if let Some(value) = secret_env_value(env, entry.key) {
            set_key(&mut merged, entry.key, JsonValue::String(value));
        }
    }
    if let Some(value) = env_value(env, "BFM_STORAGE_DRIVER") {
        set_key(&mut merged, "storage_driver", JsonValue::String(value));
    }
    if let Some(value) = env_value(env, "BFM_LOG_LEVEL") {
        set_key(&mut merged, "log_level", JsonValue::String(value));
    }
    if let Some(value) = env_value(env, "BFM_CACHE_DRIVER") {
        set_key(&mut merged, "cache_driver", JsonValue::String(value));
    }
    if merged
        .iter()
        .any(|(k, v)| k == "storage_driver" && v.as_str() == Some("filesystem"))
    {
        return Err(ConfigError::message(
            "storage_driver \"filesystem\" was removed: set sqlite, postgres or postgres-embedded, then run bfm migrate-store --from-tree <data_dir>",
        ));
    }

    let mut issues: Vec<String> = Vec::new();
    let mut validated: Vec<(String, JsonValue)> = Vec::with_capacity(FIELDS.len());
    for field in config_fields() {
        match merged.iter().find(|(name, _)| name == field.key) {
            Some((_, value)) => {
                let mut path = vec![field.key.to_owned()];
                if let Some(value) = validate(&mut path, field.validator, value, &mut issues) {
                    validated.push((field.key.to_owned(), value));
                }
            }
            None => {
                if let Some(value) = default_value(field) {
                    validated.push((field.key.to_owned(), value));
                }
            }
        }
    }
    let unknown: Vec<String> = merged
        .iter()
        .map(|(key, _)| key)
        .filter(|key| !config_fields().any(|field| field.key == key.as_str()))
        .map(|key| format!("'{key}'"))
        .collect();
    if !unknown.is_empty() {
        issues.push(format!(
            "<root>: Unrecognized key(s) in object: {}",
            unknown.join(", ")
        ));
    }
    if !issues.is_empty() {
        return Err(ConfigError::message(format!(
            "invalid config - {}",
            issues.join("; ")
        )));
    }

    let config = Config::from_object(&validated);
    if let Some(dir) = &config.backup_dir
        && Path::new(dir).starts_with(&config.data_dir)
    {
        return Err(ConfigError::message(format!(
            "backup_dir ({dir}) must be outside data_dir ({}): a backup inside the store would back itself up",
            config.data_dir
        )));
    }
    if !valid_time_of_day(&config.backup_time_of_day) {
        return Err(ConfigError::message(format!(
            "backup_time_of_day must be HH:MM, got {:?}",
            config.backup_time_of_day
        )));
    }
    if config.storage_driver == StorageDriver::Postgres && config.database_url.is_none() {
        return Err(ConfigError::message(
            "database_url is required for postgres storage",
        ));
    }
    let sqlite_url = config
        .database_url
        .as_deref()
        .is_some_and(|url| url.starts_with("sqlite:"));
    if config.storage_driver == StorageDriver::Postgres && sqlite_url {
        return Err(ConfigError::message(
            "database_url must use postgres protocol for postgres storage",
        ));
    }
    if config.storage_driver == StorageDriver::Sqlite
        && config.database_url.is_some()
        && !sqlite_url
    {
        return Err(ConfigError::message(
            "database_url must use sqlite protocol for sqlite storage",
        ));
    }
    if config.storage_driver != StorageDriver::Postgres
        && let Ok(metadata) = std::fs::metadata(&config.data_dir)
        && !metadata.is_dir()
    {
        return Err(ConfigError::message(format!(
            "data_dir must be a directory, not a file: {}",
            config.data_dir
        )));
    }
    if let Some(broken) = config.invariant() {
        return Err(ConfigError::message(broken));
    }
    Ok(config)
}

impl Config {
    #[must_use]
    pub fn to_json_value(&self) -> JsonValue {
        let mut object: Vec<(String, JsonValue)> = Vec::with_capacity(FIELDS.len());
        let mut put = |key: &str, value: JsonValue| object.push((key.to_owned(), value));
        put("data_dir", JsonValue::String(self.data_dir.clone()));
        put(
            "default_namespace",
            JsonValue::String(self.default_namespace.clone()),
        );
        put(
            "namespaces",
            JsonValue::Array(
                self.namespaces
                    .iter()
                    .map(|policy| {
                        let mut entries =
                            vec![("name".to_owned(), JsonValue::String(policy.name.clone()))];

                        if !policy.profiles.is_empty() {
                            entries.push(("profiles".to_owned(), string_array(&policy.profiles)));
                        }

                        JsonValue::Object(entries)
                    })
                    .collect(),
            ),
        );
        put(
            "listen_address",
            JsonValue::String(self.listen_address.clone()),
        );
        put("ui_origins", string_array(&self.ui_origins));
        put_optional(&mut put, "probe_set_path", self.probe_set_path.as_deref());
        put(
            "listen_port",
            JsonValue::Number(f64::from(self.listen_port)),
        );
        if let Some(value) = self.aclp_listen_port {
            put("aclp_listen_port", JsonValue::Number(f64::from(value)));
        }
        put(
            "storage_driver",
            JsonValue::String(self.storage_driver.as_str().to_owned()),
        );
        put_optional(&mut put, "database_url", self.database_url.as_deref());
        put(
            "cache_driver",
            JsonValue::String(self.cache_driver.as_str().to_owned()),
        );
        put(
            "embedding_driver",
            JsonValue::String(self.embedding_driver.as_str().to_owned()),
        );
        put(
            "embedding_base_url",
            JsonValue::String(self.embedding_base_url.clone()),
        );
        put_optional(
            &mut put,
            "embedding_api_key",
            self.embedding_api_key.as_deref(),
        );
        put(
            "embedding_model",
            JsonValue::String(self.embedding_model.clone()),
        );
        if let Some(value) = self.embedding_dimensions {
            put("embedding_dimensions", JsonValue::Number(f64::from(value)));
        }
        put(
            "embedding_timeout_ms",
            JsonValue::Number(f64::from(self.embedding_timeout_ms)),
        );
        put(
            "embedding_max_retries",
            JsonValue::Number(f64::from(self.embedding_max_retries)),
        );
        put(
            "llm_provider",
            JsonValue::String(self.llm_provider.as_str().to_owned()),
        );
        put("llm_base_url", JsonValue::String(self.llm_base_url.clone()));
        put_optional(&mut put, "llm_api_key", self.llm_api_key.as_deref());
        put(
            "llm_concurrency",
            JsonValue::Number(f64::from(self.llm_concurrency)),
        );
        put(
            "llm_timeout_ms",
            JsonValue::Number(f64::from(self.llm_timeout_ms)),
        );
        put(
            "codex_executable",
            JsonValue::String(self.codex_executable.clone()),
        );
        put("codex_home", JsonValue::String(self.codex_home.clone()));
        put(
            "claude_executable",
            JsonValue::String(self.claude_executable.clone()),
        );
        put_optional(&mut put, "claude_home", self.claude_home.as_deref());
        put(
            "opencode_executable",
            JsonValue::String(self.opencode_executable.clone()),
        );
        put(
            "opencode_home",
            JsonValue::String(self.opencode_home.clone()),
        );
        put("model_fast", JsonValue::String(self.model_fast.clone()));
        put("model_deep", JsonValue::String(self.model_deep.clone()));
        put(
            "buffer_max_turns",
            JsonValue::Number(f64::from(self.buffer_max_turns)),
        );
        put(
            "buffer_max_minutes",
            JsonValue::Number(f64::from(self.buffer_max_minutes)),
        );
        put(
            "extraction_min_chars",
            JsonValue::Number(f64::from(self.extraction_min_chars)),
        );
        put(
            "recall_token_budget",
            JsonValue::Number(f64::from(self.recall_token_budget)),
        );
        put(
            "recall_max_results",
            JsonValue::Number(f64::from(self.recall_max_results)),
        );
        put(
            "recall_include_source",
            JsonValue::Bool(self.recall_include_source),
        );
        put("mmr_lambda", JsonValue::Number(self.mmr_lambda));
        put(
            "graph_max_hops",
            JsonValue::Number(f64::from(self.graph_max_hops)),
        );
        put(
            "graph_beam_width",
            JsonValue::Number(f64::from(self.graph_beam_width)),
        );
        put("graph_min_score", JsonValue::Number(self.graph_min_score));
        put("graph_hop_decay", JsonValue::Number(self.graph_hop_decay));
        put(
            "recall_prompt_min_similarity",
            JsonValue::Number(self.recall_prompt_min_similarity),
        );
        put(
            "semantic_dedup_threshold",
            JsonValue::Number(self.semantic_dedup_threshold),
        );
        put(
            "correction_confidence_floor",
            JsonValue::Number(self.correction_confidence_floor),
        );
        put_optional(
            &mut put,
            "never_store_patterns_path",
            self.never_store_patterns_path.as_deref(),
        );
        put(
            "ingest_log_retention_days",
            JsonValue::Number(f64::from(self.ingest_log_retention_days)),
        );
        put(
            "ingest_log_max_age_days",
            JsonValue::Number(f64::from(self.ingest_log_max_age_days)),
        );
        for (key, val) in [
            ("ingest_queue_max_depth", self.ingest_queue_max_depth),
            ("ingest_queue_workers", self.ingest_queue_workers),
            ("ingest_queue_max_attempts", self.ingest_queue_max_attempts),
            ("ingest_queue_lease_secs", self.ingest_queue_lease_secs),
            (
                "ingest_queue_done_retention_days",
                self.ingest_queue_done_retention_days,
            ),
            ("ingest_max_batch", self.ingest_max_batch),
            ("ingest_max_body_bytes", self.ingest_max_body_bytes),
            ("ingest_stream_idle_secs", self.ingest_stream_idle_secs),
            ("ingest_stream_max_items", self.ingest_stream_max_items),
        ] {
            put(key, JsonValue::Number(f64::from(val)));
        }
        put(
            "log_level",
            JsonValue::String(self.log_level.as_str().to_owned()),
        );
        put(
            "observability_interval_minutes",
            JsonValue::Number(f64::from(self.observability_interval_minutes)),
        );
        put(
            "backup_driver",
            JsonValue::String(self.backup_driver.as_str().to_owned()),
        );
        put_optional(&mut put, "backup_dir", self.backup_dir.as_deref());
        put(
            "backup_time_of_day",
            JsonValue::String(self.backup_time_of_day.clone()),
        );
        put(
            "backup_keep_daily",
            JsonValue::Number(f64::from(self.backup_keep_daily)),
        );
        put(
            "backup_keep_weekly",
            JsonValue::Number(f64::from(self.backup_keep_weekly)),
        );
        put("backup_pg_dump", JsonValue::Bool(self.backup_pg_dump));
        put(
            "backup_ingest_log_archive_days",
            JsonValue::Number(f64::from(self.backup_ingest_log_archive_days)),
        );
        put(
            "pg_pool_max",
            JsonValue::Number(f64::from(self.pg_pool_max)),
        );
        put(
            "http_max_connections",
            JsonValue::Number(f64::from(self.http_max_connections)),
        );
        JsonValue::Object(object)
    }

    #[must_use]
    pub fn backup_root(&self) -> String {
        match &self.backup_dir {
            Some(dir) => dir.clone(),
            None => crate::backup::default_root(&self.data_dir),
        }
    }

    #[must_use]
    pub fn get(&self, key: &str) -> Option<JsonValue> {
        self.to_json_value().get(key).cloned()
    }
}

fn string_array(values: &[String]) -> JsonValue {
    JsonValue::Array(
        values
            .iter()
            .map(|value| JsonValue::String(value.clone()))
            .collect(),
    )
}

fn put_optional(put: &mut impl FnMut(&str, JsonValue), key: &str, value: Option<&str>) {
    if let Some(value) = value {
        put(key, JsonValue::String(value.to_owned()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{
        config_key_count, config_keys, expand_tilde_in, home_config_path, is_loopback_host,
        is_private_host, schema_shape,
    };
    use bfm_core::compat::env_of;

    fn parse(raw: &str) -> Result<Config, ConfigError> {
        let value = match JsonValue::from_json_str(raw) {
            Ok(value) => value,
            Err(error) => panic!("{raw} is not JSON: {error}"),
        };
        parse_config(&value, &Env::new(), "/fixture-home")
    }

    fn error_of(raw: &str) -> String {
        match parse(raw) {
            Ok(_) => panic!("{raw} should have been refused"),
            Err(error) => error.to_string(),
        }
    }

    #[test]
    fn backups_are_off_by_default_and_never_inside_the_store() {
        let cfg = parse(r#"{"data_dir":"/srv/m/data"}"#).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(cfg.backup_driver, super::BackupDriver::None);
        assert_eq!(cfg.backup_root(), "/srv/m/backups");
        assert!(
            error_of(r#"{"data_dir":"/srv/m/data","backup_dir":"/srv/m/data/b"}"#)
                .contains("backup_dir (/srv/m/data/b) must be outside data_dir")
        );
        assert!(
            error_of(r#"{"backup_time_of_day":"25:00"}"#)
                .contains("backup_time_of_day must be HH:MM")
        );
    }

    #[test]
    fn the_schema_views_agree_with_the_table() {
        let fields = config_fields().count();
        assert_eq!(schema_shape().len(), fields);
        assert_eq!(config_keys().len(), fields);
        assert_eq!(
            config_key_count(),
            fields - 1 + crate::config::schema::NAMESPACE_PROPERTIES.len()
        );
        let object_arrays: Vec<&str> = schema_shape()
            .iter()
            .filter(|field| field.object_array_properties.is_some())
            .map(|field| field.name)
            .collect();
        assert_eq!(object_arrays, ["namespaces"]);
    }

    #[test]
    fn the_writer_emits_every_schema_key_in_schema_order() {
        let config = parse("{}").unwrap_or_else(|error| panic!("{error}"));
        let object = config.to_json_value();
        let keys: Vec<&str> = match object.as_object() {
            Some(entries) => entries.iter().map(|(key, _)| key.as_str()).collect(),
            None => panic!("not an object"),
        };
        let mut remaining = FIELDS.iter().map(|field| field.key);
        for key in &keys {
            assert!(
                remaining.any(|schema_key| schema_key == *key),
                "{key} is out of schema order"
            );
        }
        for field in &FIELDS {
            if !matches!(field.default, Default::None) {
                assert!(keys.contains(&field.key), "{} is missing", field.key);
            }
        }
    }

    #[test]
    fn the_defaults_survive_a_write_and_reparse() {
        let first = parse("{}").unwrap_or_else(|error| panic!("{error}"));
        let written = first.to_json_value().to_json_string();
        let second = parse(&written).unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(second.to_json_value().to_json_string(), written);
    }

    #[test]
    fn a_config_written_before_auth_was_removed_still_loads() {
        let config = parse(
            r#"{"token_store_path":"~/.memory/tokens.json","public_url":"https://m.example.com/"}"#,
        )
        .unwrap_or_else(|error| panic!("{error}"));

        let written = config.to_json_value().to_json_string();

        assert!(!written.contains("token_store_path"), "{written}");
        assert!(!written.contains("public_url"), "{written}");
    }

    #[test]
    fn a_config_holding_removed_keys_still_loads() {
        let config = parse(
            r#"{"retention_archive_days":365,"retention_protected_categories":["decision"],"maintenance_proposal_only":true,"telegram_chat_id":"1","alarm_window_hours":24}"#,
        )
        .unwrap_or_else(|error| panic!("{error}"));

        let written = config.to_json_value().to_json_string();

        assert!(!written.contains("retention_archive_days"), "{written}");
        assert!(!written.contains("maintenance_proposal_only"), "{written}");
        assert!(!written.contains("telegram_chat_id"), "{written}");
        assert!(!written.contains("alarm_window_hours"), "{written}");
    }

    #[test]
    fn the_defaults_are_the_node_defaults() {
        let config = parse("{}").unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(config.data_dir, "/fixture-home/.bfm/data");
        assert_eq!(config.listen_port, 8787);
        assert_eq!(config.storage_driver, StorageDriver::PostgresEmbedded);
        assert_eq!(config.cache_driver, CacheDriver::None);
        assert_eq!(config.llm_provider, LlmProvider::OpenAi);
        assert_eq!(config.mmr_lambda, 0.7);
        assert_eq!(
            config.codex_home,
            format!("{}/.codex", crate::config::default_home())
        );
        assert_eq!(config.claude_executable, "claude");
        assert_eq!(config.claude_home, None);
        assert_eq!(config.opencode_executable, "opencode");
        assert_eq!(
            config.opencode_home,
            format!("{}/.config/opencode", crate::config::default_home())
        );
        assert!(config.ui_origins.is_empty());
    }

    #[test]
    fn string_numbers_and_booleans_are_coerced() {
        let config = parse(
            r#"{"listen_port":"8788","backup_pg_dump":"YES","mmr_lambda":"0.25","buffer_max_turns":"3"}"#,
        )
        .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(config.listen_port, 8788);
        assert_eq!(config.mmr_lambda, 0.25);
        assert_eq!(config.buffer_max_turns, 3);
    }

    #[test]
    fn refusal_text_matches_the_recorded_node_text() {
        for (raw, expected) in [
            (
                r#"{"listen_port":3.5,"mmr_lambda":2,"backup_pg_dump":"maybe","nope":1,"ui_origins":[1]}"#,
                "invalid config - ui_origins.0: Expected string, received number; listen_port: must be an integer in [1, 65535], got 3.5; mmr_lambda: must be a number in [0, 1]; backup_pg_dump: not a boolean: \"maybe\"; <root>: Unrecognized key(s) in object: 'nope'",
            ),
            (
                r#"{"data_dir":""}"#,
                "invalid config - data_dir: String must contain at least 1 character(s)",
            ),
            (
                r#"{"namespaces":[{}]}"#,
                "invalid config - namespaces.0.name: Required",
            ),
            (
                r#"{"namespaces":[{"name":"team","readPrincipals":["*"]}]}"#,
                "invalid config - namespaces.0: Unrecognized key(s) in object: 'readPrincipals'",
            ),
            (
                r#"{"namespaces":[{"name":"a","nope":true}]}"#,
                "invalid config - namespaces.0: Unrecognized key(s) in object: 'nope'",
            ),
            (
                r#"{"storage_driver":"mysql"}"#,
                "invalid config - storage_driver: Invalid enum value. Expected 'sqlite' | 'postgres' | 'postgres-embedded', received 'mysql'",
            ),
            (
                r#"{"storage_driver":"filesystem"}"#,
                "storage_driver \"filesystem\" was removed: set sqlite, postgres or postgres-embedded, then run bfm migrate-store --from-tree <data_dir>",
            ),
            (
                r#"{"storage_driver":"sqlite","database_url":"postgres://user@host/db"}"#,
                "database_url must use sqlite protocol for sqlite storage",
            ),
            (
                r#"{"storage_driver":"postgres","database_url":"sqlite:///tmp/x.sqlite3"}"#,
                "database_url must use postgres protocol for postgres storage",
            ),
            (
                r#"{"backup_pg_dump":1}"#,
                "invalid config - backup_pg_dump: Invalid input",
            ),
            (
                r#"{"database_url":"mysql://user@host/db","storage_driver":"postgres"}"#,
                "invalid config - database_url: must use postgres protocol",
            ),
            (
                r#"{"ingest_log_max_age_days":2}"#,
                "ingest_log_max_age_days (2) must exceed ingest_log_retention_days (14)",
            ),
            (
                r#"{"namespaces":[{"name":"a"},{"name":"a"}]}"#,
                "namespaces must not repeat a name",
            ),
            (
                r#"{"namespaces":[{"name":"a","profiles":"coding"}]}"#,
                "invalid config - namespaces.0.profiles: Expected array, received string",
            ),
            (
                r#"{"namespaces":[{"name":"a","profiles":[1]}]}"#,
                "invalid config - namespaces.0.profiles.0: Expected string, received number",
            ),
            (
                r#"{"namespaces":[{"name":"a","profiles":["coding","Bad Id"]}]}"#,
                "invalid config - namespaces.0.profiles.1: must be a profile id: lowercase letters, digits, '.', '_' and '-'",
            ),
            (
                r#"{"namespaces":[{"name":"a","profiles":["coding","coding"]}]}"#,
                "namespace a lists profile coding twice",
            ),
            (
                r#"{"storage_driver":"postgres"}"#,
                "database_url is required for postgres storage",
            ),
            (
                r#"{"storage_driver":"postgres-embedded","data_dir":"/dev/null"}"#,
                "data_dir must be a directory, not a file: /dev/null",
            ),
        ] {
            assert_eq!(error_of(raw), expected, "{raw}");
        }
    }

    #[test]
    fn a_namespace_binds_a_list_of_profiles_that_the_writer_keeps() {
        let config = parse(
            r#"{"namespaces":[{"name":"work","profiles":["coding","product"]},{"name":"home"}]}"#,
        )
        .unwrap_or_else(|error| panic!("{error}"));

        assert_eq!(config.namespaces[0].profiles, ["coding", "product"]);
        assert!(config.namespaces[1].profiles.is_empty());

        let written = config.to_json_value().to_json_string();

        assert!(
            written.contains(r#"{"name":"work","profiles":["coding","product"]},{"name":"home"}"#),
            "{written}"
        );
    }

    #[test]
    fn sqlite_storage_takes_a_sqlite_url_or_none() {
        for raw in [
            r#"{"storage_driver":"sqlite"}"#,
            r#"{"storage_driver":"sqlite","database_url":"sqlite:///tmp/nm.sqlite3"}"#,
        ] {
            let cfg = parse(raw).unwrap_or_else(|err| panic!("{raw}: {err}"));
            assert_eq!(cfg.storage_driver, StorageDriver::Sqlite);
        }
    }

    #[test]
    fn a_non_object_is_refused_with_the_same_sentence() {
        assert_eq!(error_of("null"), "config must be a TOML table");
        assert_eq!(error_of("[]"), "config must be a TOML table");
        assert_eq!(error_of("\"config\""), "config must be a TOML table");
    }

    #[test]
    fn the_earlier_names_of_renamed_keys_still_load() {
        let cfg = parse(
            r#"{"journal_max_age_days":30,"journal_retention_days":20,"backup_journal_archive_days":9}"#,
        )
        .unwrap_or_else(|e| panic!("{}", e.text()));
        assert_eq!(
            (cfg.ingest_log_max_age_days, cfg.ingest_log_retention_days),
            (30, 20)
        );
        assert_eq!(cfg.backup_ingest_log_archive_days, 9);
        let cfg = parse(
            r#"{"queue_max_age_days":31,"queue_retention_days":21,"backup_queue_archive_days":8}"#,
        )
        .unwrap_or_else(|e| panic!("{}", e.text()));
        assert_eq!(
            (cfg.ingest_log_max_age_days, cfg.ingest_log_retention_days),
            (31, 21)
        );
        assert_eq!(cfg.backup_ingest_log_archive_days, 8);
    }

    #[test]
    fn an_invariant_that_only_shows_up_on_a_later_edit_is_reported() {
        assert!(parse(r#"{"ingest_log_max_age_days":30,"ingest_log_retention_days":20}"#).is_ok());
        assert_eq!(
            error_of(r#"{"ingest_log_max_age_days":7,"ingest_log_retention_days":7}"#),
            "ingest_log_max_age_days (7) must exceed ingest_log_retention_days (7)"
        );
    }

    #[test]
    fn the_env_chain_supplies_secrets_and_drivers() {
        let env = env_of([
            ("BFM_LLM_API_KEY", "from-env"),
            ("BFM_STORAGE_DRIVER", "postgres"),
            ("BFM_DATABASE_URL", "postgres://user@host/db"),
        ]);
        let config = parse_config(
            &JsonValue::from_json_str("{}").unwrap_or_else(|error| panic!("{error}")),
            &env,
            "/fixture-home",
        )
        .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(config.llm_api_key.as_deref(), Some("from-env"));
        assert_eq!(config.storage_driver, StorageDriver::Postgres);
        assert_eq!(
            config.database_url.as_deref(),
            Some("postgres://user@host/db")
        );
    }

    #[test]
    fn log_level_comes_from_config_or_env_and_rejects_unknown_values() {
        assert_eq!(
            parse("{}").unwrap_or_else(|e| panic!("{e}")).log_level,
            LogLevel::Info
        );
        let cfg = parse(r#"{"log_level":"error"}"#).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(cfg.log_level, LogLevel::Error);
        let env = env_of([("BFM_LOG_LEVEL", "warn")]);
        let cfg = parse_config(
            &JsonValue::from_json_str("{}").unwrap_or_else(|e| panic!("{e}")),
            &env,
            "/fixture-home",
        )
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(cfg.log_level, LogLevel::Warn);
        let env = env_of([("BFM_LOG_LEVEL", "debug")]);
        let res = parse_config(
            &JsonValue::from_json_str("{}").unwrap_or_else(|e| panic!("{e}")),
            &env,
            "/fixture-home",
        );
        assert!(res.is_err());
        assert!(parse(r#"{"log_level":"debug"}"#).is_err());
    }

    #[test]
    fn tilde_expansion_matches_path_join() {
        assert_eq!(expand_tilde_in("~", "/h"), "/h");
        assert_eq!(expand_tilde_in("~/", "/h"), "/h");
        assert_eq!(expand_tilde_in("~/a/b", "/h"), "/h/a/b");
        assert_eq!(expand_tilde_in("~/a/../b", "/h"), "/h/b");
        assert_eq!(expand_tilde_in("~x", "/h"), "~x");
        assert_eq!(expand_tilde_in("/a/~/x", "/h"), "/a/~/x");
        assert_eq!(expand_tilde_in("", "/h"), "");
    }

    #[test]
    fn host_classification_matches_the_node_predicates() {
        for host in [
            "localhost",
            "LOCALHOST",
            "sub.localhost",
            "[::1]",
            "127.0.0.1",
            "127.1.2.3",
        ] {
            assert!(is_loopback_host(host), "{host} is loopback");
        }
        for host in ["128.0.0.1", "example.com", "10.0.0.256", "::2"] {
            assert!(!is_loopback_host(host), "{host} is not loopback");
        }
        for host in [
            "10.0.0.1",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.1",
            "169.254.1.1",
            "100.64.0.1",
            "100.127.255.255",
            "service.local",
            "box.lan",
            "fluffy",
            "fd00::1",
            "fe80::1",
            "fe90::1",
        ] {
            assert!(is_private_host(host), "{host} is private");
        }
        for host in [
            "example.com",
            "172.32.0.1",
            "100.128.0.1",
            "2606:4700::1",
            "8.8.8.8",
        ] {
            assert!(!is_private_host(host), "{host} is public");
        }
    }

    #[test]
    fn a_config_in_the_working_directory_is_found_under_either_name() {
        let dir = std::env::temp_dir().join(format!("bfm-cwd-{}", std::process::id()));
        assert!(std::fs::create_dir_all(&dir).is_ok());
        let cwd = dir.to_string_lossy().into_owned();
        let found = |a: &[String]| read_config_path(a, &cwd, "/no-home").unwrap_or_default();
        assert_eq!(found(&[]), "/no-home/.bfm/bfm.toml");
        assert!(std::fs::write(dir.join("memory.toml"), "").is_ok());
        assert_eq!(found(&[]), "memory.toml");
        assert!(std::fs::write(dir.join("bfm.toml"), "").is_ok());
        assert_eq!(found(&[]), "bfm.toml");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_home_config_path_is_bfm_toml_unless_only_the_old_one_exists() {
        assert_eq!(home_config_path("/h"), "/h/.bfm/bfm.toml".to_owned());
    }
}
