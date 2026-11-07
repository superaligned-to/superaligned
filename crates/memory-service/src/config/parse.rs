//! The parsed configuration and everything that produces one: the reader over
//! an already-merged object, the loader over a file, the home discovery, the config-path rungs and the host predicates.

use std::collections::HashSet;
use std::path::Path;

use memory_core::js_json::JsonValue;

#[cfg(test)]
use super::schema::Default;
use super::schema::{FIELDS, config_fields};
use super::validate::{default_value, validate};
use super::{ConfigError, SECRET_ENV, expand_tilde, join_path, secret_env_value};
use crate::env_compat::{Env, env_value};

// The parsed configuration.

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NamespacePolicy {
    pub name: String,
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
    Filesystem => "filesystem",
    Sqlite => "sqlite",
    Postgres => "postgres",
    PostgresEmbedded => "postgres-embedded",
);
enum_field!(CacheDriver, None => "none", Memory => "memory", Redis => "redis");
enum_field!(EmbeddingDriver, OpenAiCompatible => "openai-compatible", None => "none");
enum_field!(
    LlmProvider,
    Codex => "codex",
    OpenAi => "openai",
    Claude => "claude",
    OpenCode => "opencode",
);
enum_field!(
    #[derive(Default)]
    DecisionProvider,
    #[default]
    None => "none",
    Jev => "jev",
    OpenAi => "openai",
    Chat => "chat",
);
enum_field!(LogLevel, Debug => "debug", Info => "info", Warn => "warn", Error => "error");
enum_field!(BackupDriver, None => "none", Filesystem => "filesystem", S3 => "s3");

/// The parsed configuration: every key, defaulted or absent, as Node's
/// `parseConfig` returns it.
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
    pub database_url: Option<String>,
    pub cache_driver: CacheDriver,
    pub redis_url: Option<String>,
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
    pub decision_provider: DecisionProvider,
    pub decision_base_url: Option<String>,
    pub decision_model: Option<String>,
    pub decision_api_key: Option<String>,
    pub decision_timeout_ms: u32,
    pub buffer_max_turns: u32,
    pub buffer_max_minutes: u32,
    pub extraction_min_chars: u32,
    pub recall_token_budget: u32,
    pub recall_max_results: u32,
    pub mmr_lambda: f64,
    pub graph_enabled: bool,
    pub graph_max_hops: u32,
    pub graph_beam_width: u32,
    pub graph_min_score: f64,
    pub graph_hop_decay: f64,
    pub semantic_dedup_threshold: f64,
    pub correction_confidence_floor: f64,
    pub never_store_patterns_path: Option<String>,
    pub journal_retention_days: u32,
    pub journal_max_age_days: u32,
    pub observability_interval_minutes: u32,
    pub alarm_window_hours: u32,
    pub alarm_baseline_days: u32,
    pub alarm_cooldown_hours: u32,
    pub alarm_duplicate_share: f64,
    pub telegram_bot_token: Option<String>,
    pub telegram_chat_id: Option<String>,
    pub telegram_thread_id: Option<u32>,
    pub log_level: LogLevel,
    pub backup_driver: BackupDriver,
    pub backup_dir: Option<String>,
    pub backup_time_of_day: String,
    pub backup_keep_daily: u32,
    pub backup_keep_weekly: u32,
    pub backup_pg_dump: bool,
    pub backup_journal_archive_days: u32,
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
            data_dir: string_of(object, "dataDir"),
            default_namespace: string_of(object, "defaultNamespace"),
            namespaces: namespaces_of(object),
            listen_address: string_of(object, "listenAddress"),
            ui_origins: strings_of(object, "uiOrigins"),
            probe_set_path: optional_string_of(object, "probeSetPath"),
            listen_port: number_of(object, "listenPort"),
            aclp_listen_port: optional_number_of(object, "aclpListenPort"),
            storage_driver: StorageDriver::parse(enum_of("storageDriver"))
                .unwrap_or(StorageDriver::PostgresEmbedded),
            database_url: optional_string_of(object, "databaseUrl"),
            cache_driver: CacheDriver::parse(enum_of("cacheDriver")).unwrap_or(CacheDriver::None),
            redis_url: optional_string_of(object, "redisUrl"),
            embedding_driver: EmbeddingDriver::parse(enum_of("embeddingDriver"))
                .unwrap_or(EmbeddingDriver::OpenAiCompatible),
            embedding_base_url: string_of(object, "embeddingBaseUrl"),
            embedding_api_key: optional_string_of(object, "embeddingApiKey"),
            embedding_model: string_of(object, "embeddingModel"),
            embedding_dimensions: optional_number_of(object, "embeddingDimensions"),
            embedding_timeout_ms: number_of(object, "embeddingTimeoutMs"),
            embedding_max_retries: number_of(object, "embeddingMaxRetries"),
            llm_provider: LlmProvider::parse(enum_of("llmProvider")).unwrap_or(LlmProvider::OpenAi),
            llm_base_url: string_of(object, "llmBaseUrl"),
            llm_api_key: optional_string_of(object, "llmApiKey"),
            llm_concurrency: number_of(object, "llmConcurrency"),
            llm_timeout_ms: number_of(object, "llmTimeoutMs"),
            codex_executable: string_of(object, "codexExecutable"),
            codex_home: string_of(object, "codexHome"),
            claude_executable: string_of(object, "claudeExecutable"),
            claude_home: optional_string_of(object, "claudeHome"),
            opencode_executable: string_of(object, "opencodeExecutable"),
            opencode_home: string_of(object, "opencodeHome"),
            model_fast: string_of(object, "modelFast"),
            model_deep: string_of(object, "modelDeep"),
            decision_provider: DecisionProvider::parse(enum_of("decisionProvider"))
                .unwrap_or(DecisionProvider::None),
            decision_base_url: optional_string_of(object, "decisionBaseUrl"),
            decision_model: optional_string_of(object, "decisionModel"),
            decision_api_key: optional_string_of(object, "decisionApiKey"),
            decision_timeout_ms: number_of(object, "decisionTimeoutMs"),
            buffer_max_turns: number_of(object, "bufferMaxTurns"),
            buffer_max_minutes: number_of(object, "bufferMaxMinutes"),
            extraction_min_chars: number_of(object, "extractionMinChars"),
            recall_token_budget: number_of(object, "recallTokenBudget"),
            recall_max_results: number_of(object, "recallMaxResults"),
            mmr_lambda: ratio_of(object, "mmrLambda"),
            graph_enabled: bool_of(object, "graphEnabled"),
            graph_max_hops: number_of(object, "graphMaxHops"),
            graph_beam_width: number_of(object, "graphBeamWidth"),
            graph_min_score: ratio_of(object, "graphMinScore"),
            graph_hop_decay: ratio_of(object, "graphHopDecay"),
            semantic_dedup_threshold: ratio_of(object, "semanticDedupThreshold"),
            correction_confidence_floor: ratio_of(object, "correctionConfidenceFloor"),
            never_store_patterns_path: optional_string_of(object, "neverStorePatternsPath"),
            journal_retention_days: number_of(object, "journalRetentionDays"),
            journal_max_age_days: number_of(object, "journalMaxAgeDays"),
            observability_interval_minutes: number_of(object, "observabilityIntervalMinutes"),
            alarm_window_hours: number_of(object, "alarmWindowHours"),
            alarm_baseline_days: number_of(object, "alarmBaselineDays"),
            alarm_cooldown_hours: number_of(object, "alarmCooldownHours"),
            alarm_duplicate_share: ratio_of(object, "alarmDuplicateShare"),
            telegram_bot_token: optional_string_of(object, "telegramBotToken"),
            telegram_chat_id: optional_string_of(object, "telegramChatId"),
            telegram_thread_id: optional_number_of(object, "telegramThreadId"),
            log_level: LogLevel::parse(enum_of("logLevel")).unwrap_or(LogLevel::Info),
            backup_driver: BackupDriver::parse(enum_of("backupDriver"))
                .unwrap_or(BackupDriver::None),
            backup_dir: optional_string_of(object, "backupDir"),
            backup_time_of_day: string_of(object, "backupTimeOfDay"),
            backup_keep_daily: number_of(object, "backupKeepDaily"),
            backup_keep_weekly: number_of(object, "backupKeepWeekly"),
            backup_pg_dump: bool_of(object, "backupPgDump"),
            backup_journal_archive_days: number_of(object, "backupJournalArchiveDays"),
        }
    }
}

// ---------------------------------------------------------------------------

// Host classification: loopback and "not the public internet".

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

/// The four dotted-decimal parts when the whole host is one: 1-3 ASCII digits
/// each, every value at most 255.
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

// ---------------------------------------------------------------------------

// The rules that span keys. Shared with the runtime store, which edits them one
// at a time.

/// `configInvariant`'s input. `uiOrigins` is in Node's `Pick` but the function
/// never reads it; the port leaves it out.
#[must_use]
pub fn config_invariant(
    journal_max_age_days: u32,
    journal_retention_days: u32,
    alarm_window_hours: u32,
    alarm_baseline_days: u32,
    default_namespace: &str,
    namespaces: &[NamespacePolicy],
) -> Option<String> {
    if journal_max_age_days <= journal_retention_days {
        return Some(format!(
            "journalMaxAgeDays ({journal_max_age_days}) must exceed journalRetentionDays ({journal_retention_days})"
        ));
    }
    let need_hours = alarm_window_hours + alarm_baseline_days * 24;
    if journal_max_age_days * 24 < need_hours {
        return Some(format!(
            "journalMaxAgeDays ({journal_max_age_days}) drops journal entries before the alarm can see them: \
             alarmWindowHours ({alarm_window_hours}) over alarmBaselineDays ({alarm_baseline_days}) needs at least {} days",
            need_hours.div_ceil(24)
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
    None
}

impl Config {
    /// The ACLP callback port: `aclpListenPort`, else the port after `listenPort`.
    #[must_use]
    pub fn aclp_port(&self) -> Option<u16> {
        let port = self
            .aclp_listen_port
            .unwrap_or(self.listen_port.saturating_add(1));
        u16::try_from(port).ok()
    }

    /// `configInvariant(cfg)` over the seven keys it reads.
    #[must_use]
    pub fn invariant(&self) -> Option<String> {
        config_invariant(
            self.journal_max_age_days,
            self.journal_retention_days,
            self.alarm_window_hours,
            self.alarm_baseline_days,
            &self.default_namespace,
            &self.namespaces,
        )
    }
}

// ---------------------------------------------------------------------------

// Discovery and the loader.

/// `~/.memory/memory.json`, the file `init` writes.
#[must_use]
pub fn home_config_path(home: &str) -> String {
    join_path(home, ".memory/memory.json")
}

fn valid_time_of_day(text: &str) -> bool {
    let Some((h, m)) = text.split_once(':') else {
        return false;
    };
    let ok = |v: &str, max: u32| v.len() == 2 && v.parse::<u32>().is_ok_and(|n| n <= max);
    ok(h, 23) && ok(m, 59)
}

fn default_from_home(home: &str, file: &str) -> String {
    join_path(home, &format!(".memory/{file}"))
}

/// The working directory first, so a project-local file still wins, then the
/// home config `init` writes, so every command works from any directory. An
/// explicit `--config` bypasses discovery entirely.
pub fn read_config_path(argv: &[String], cwd: &str, home: &str) -> Result<String, ConfigError> {
    if let Some(index) = argv.iter().position(|argument| argument == "--config") {
        return match argv.get(index + 1) {
            Some(value) if !value.starts_with("--") => Ok(value.clone()),
            _ => Err(ConfigError::message("--config requires a path")),
        };
    }
    if Path::new(&join_path(cwd, "memory.json")).exists() {
        return Ok("memory.json".to_owned());
    }
    Ok(home_config_path(home))
}

/// The loader: not found, then the permission check, then the JSON parse, then
/// `parse_config` — the same order and the same messages as Node.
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
                "config file is not valid JSON: {resolved} ({error})"
            )));
        }
    };
    let parsed = match JsonValue::from_json_str(&raw) {
        Ok(parsed) => parsed,
        Err(error) => {
            return Err(ConfigError::message(format!(
                "config file is not valid JSON: {resolved} ({error})"
            )));
        }
    };
    parse_config(&parsed, env, home)
}

/// The permission bits; on a non-Unix host there is no mode to check, which is
/// also what the Node implementation finds on Windows (its `stat.mode` is a
/// synthesized 0666 there).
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

// ---------------------------------------------------------------------------

// The parser.

// Every config `memory init` wrote before OSS dropped authentication and the
// janitor carries some of these; refusing them as unrecognized would stop each
// existing install from starting, so they are discarded on read and never
// written.
const RETIRED_KEYS: [&str; 5] = [
    "tokenStorePath",
    "publicUrl",
    "retentionArchiveDays",
    "retentionProtectedCategories",
    "maintenanceProposalOnly",
];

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

/// `parseConfig`: merge, validate, post-check — with the issue list joined the
/// way Node joins it.
pub fn parse_config(raw: &JsonValue, env: &Env, home: &str) -> Result<Config, ConfigError> {
    let JsonValue::Object(input) = raw else {
        return Err(ConfigError::message("config must be a JSON object"));
    };
    let mut merged = input.clone();
    merged.retain(|(key, _)| !RETIRED_KEYS.contains(&key.as_str()));
    if !has_key(&merged, "dataDir") {
        set_key(
            &mut merged,
            "dataDir",
            JsonValue::String(default_from_home(home, "data")),
        );
    }
    for entry in &SECRET_ENV {
        if let Some(value) = secret_env_value(env, entry.key) {
            set_key(&mut merged, entry.key, JsonValue::String(value));
        }
    }
    if let Some(value) = env_value(env, "MEMORY_STORAGE_DRIVER") {
        set_key(&mut merged, "storageDriver", JsonValue::String(value));
    }
    if let Some(value) = env_value(env, "MEMORY_CACHE_DRIVER") {
        set_key(&mut merged, "cacheDriver", JsonValue::String(value));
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
            "backupDir ({dir}) must be outside dataDir ({}): a backup inside the store would back itself up",
            config.data_dir
        )));
    }
    if !valid_time_of_day(&config.backup_time_of_day) {
        return Err(ConfigError::message(format!(
            "backupTimeOfDay must be HH:MM, got {:?}",
            config.backup_time_of_day
        )));
    }
    if config.storage_driver == StorageDriver::Postgres && config.database_url.is_none() {
        return Err(ConfigError::message(
            "databaseUrl is required for postgres storage",
        ));
    }
    let sqlite_url = config
        .database_url
        .as_deref()
        .is_some_and(|url| url.starts_with("sqlite:"));
    if config.storage_driver == StorageDriver::Postgres && sqlite_url {
        return Err(ConfigError::message(
            "databaseUrl must use postgres protocol for postgres storage",
        ));
    }
    if config.storage_driver == StorageDriver::Sqlite
        && config.database_url.is_some()
        && !sqlite_url
    {
        return Err(ConfigError::message(
            "databaseUrl must use sqlite protocol for sqlite storage",
        ));
    }
    if config.cache_driver == CacheDriver::Redis && config.redis_url.is_none() {
        return Err(ConfigError::message("redisUrl is required for redis cache"));
    }
    if config.storage_driver != StorageDriver::Postgres
        && let Ok(metadata) = std::fs::metadata(&config.data_dir)
        && !metadata.is_dir()
    {
        return Err(ConfigError::message(format!(
            "dataDir must be a directory, not a file: {}",
            config.data_dir
        )));
    }
    if let Some(broken) = config.invariant() {
        return Err(ConfigError::message(broken));
    }
    Ok(config)
}

impl Config {
    /// The parsed configuration as a JSON object, in schema order, with an
    /// absent optional key absent — the shape a writer (`init`, the container
    /// entrypoint) and the settings store's `resolve` both need. This is the
    /// writer half of the round-trip the lane checks: a file written this way
    /// must read back in Node.
    #[must_use]
    pub fn to_json_value(&self) -> JsonValue {
        let mut object: Vec<(String, JsonValue)> = Vec::with_capacity(FIELDS.len());
        let mut put = |key: &str, value: JsonValue| object.push((key.to_owned(), value));
        put("dataDir", JsonValue::String(self.data_dir.clone()));
        put(
            "defaultNamespace",
            JsonValue::String(self.default_namespace.clone()),
        );
        put(
            "namespaces",
            JsonValue::Array(
                self.namespaces
                    .iter()
                    .map(|policy| {
                        JsonValue::Object(vec![(
                            "name".to_owned(),
                            JsonValue::String(policy.name.clone()),
                        )])
                    })
                    .collect(),
            ),
        );
        put(
            "listenAddress",
            JsonValue::String(self.listen_address.clone()),
        );
        put("uiOrigins", string_array(&self.ui_origins));
        put_optional(&mut put, "probeSetPath", self.probe_set_path.as_deref());
        put("listenPort", JsonValue::Number(f64::from(self.listen_port)));
        if let Some(value) = self.aclp_listen_port {
            put("aclpListenPort", JsonValue::Number(f64::from(value)));
        }
        put(
            "storageDriver",
            JsonValue::String(self.storage_driver.as_str().to_owned()),
        );
        put_optional(&mut put, "databaseUrl", self.database_url.as_deref());
        put(
            "cacheDriver",
            JsonValue::String(self.cache_driver.as_str().to_owned()),
        );
        put_optional(&mut put, "redisUrl", self.redis_url.as_deref());
        put(
            "embeddingDriver",
            JsonValue::String(self.embedding_driver.as_str().to_owned()),
        );
        put(
            "embeddingBaseUrl",
            JsonValue::String(self.embedding_base_url.clone()),
        );
        put_optional(
            &mut put,
            "embeddingApiKey",
            self.embedding_api_key.as_deref(),
        );
        put(
            "embeddingModel",
            JsonValue::String(self.embedding_model.clone()),
        );
        if let Some(value) = self.embedding_dimensions {
            put("embeddingDimensions", JsonValue::Number(f64::from(value)));
        }
        put(
            "embeddingTimeoutMs",
            JsonValue::Number(f64::from(self.embedding_timeout_ms)),
        );
        put(
            "embeddingMaxRetries",
            JsonValue::Number(f64::from(self.embedding_max_retries)),
        );
        put(
            "llmProvider",
            JsonValue::String(self.llm_provider.as_str().to_owned()),
        );
        put("llmBaseUrl", JsonValue::String(self.llm_base_url.clone()));
        put_optional(&mut put, "llmApiKey", self.llm_api_key.as_deref());
        put(
            "llmConcurrency",
            JsonValue::Number(f64::from(self.llm_concurrency)),
        );
        put(
            "llmTimeoutMs",
            JsonValue::Number(f64::from(self.llm_timeout_ms)),
        );
        put(
            "codexExecutable",
            JsonValue::String(self.codex_executable.clone()),
        );
        put("codexHome", JsonValue::String(self.codex_home.clone()));
        put(
            "claudeExecutable",
            JsonValue::String(self.claude_executable.clone()),
        );
        put_optional(&mut put, "claudeHome", self.claude_home.as_deref());
        put(
            "opencodeExecutable",
            JsonValue::String(self.opencode_executable.clone()),
        );
        put(
            "opencodeHome",
            JsonValue::String(self.opencode_home.clone()),
        );
        put("modelFast", JsonValue::String(self.model_fast.clone()));
        put("modelDeep", JsonValue::String(self.model_deep.clone()));
        put(
            "decisionProvider",
            JsonValue::String(self.decision_provider.as_str().to_owned()),
        );
        put_optional(
            &mut put,
            "decisionBaseUrl",
            self.decision_base_url.as_deref(),
        );
        put_optional(&mut put, "decisionModel", self.decision_model.as_deref());
        put_optional(&mut put, "decisionApiKey", self.decision_api_key.as_deref());
        put(
            "decisionTimeoutMs",
            JsonValue::Number(f64::from(self.decision_timeout_ms)),
        );
        put(
            "bufferMaxTurns",
            JsonValue::Number(f64::from(self.buffer_max_turns)),
        );
        put(
            "bufferMaxMinutes",
            JsonValue::Number(f64::from(self.buffer_max_minutes)),
        );
        put(
            "extractionMinChars",
            JsonValue::Number(f64::from(self.extraction_min_chars)),
        );
        put(
            "recallTokenBudget",
            JsonValue::Number(f64::from(self.recall_token_budget)),
        );
        put(
            "recallMaxResults",
            JsonValue::Number(f64::from(self.recall_max_results)),
        );
        put("mmrLambda", JsonValue::Number(self.mmr_lambda));
        put("graphEnabled", JsonValue::Bool(self.graph_enabled));
        put(
            "graphMaxHops",
            JsonValue::Number(f64::from(self.graph_max_hops)),
        );
        put(
            "graphBeamWidth",
            JsonValue::Number(f64::from(self.graph_beam_width)),
        );
        put("graphMinScore", JsonValue::Number(self.graph_min_score));
        put("graphHopDecay", JsonValue::Number(self.graph_hop_decay));
        put(
            "semanticDedupThreshold",
            JsonValue::Number(self.semantic_dedup_threshold),
        );
        put(
            "correctionConfidenceFloor",
            JsonValue::Number(self.correction_confidence_floor),
        );
        put_optional(
            &mut put,
            "neverStorePatternsPath",
            self.never_store_patterns_path.as_deref(),
        );
        put(
            "journalRetentionDays",
            JsonValue::Number(f64::from(self.journal_retention_days)),
        );
        put(
            "journalMaxAgeDays",
            JsonValue::Number(f64::from(self.journal_max_age_days)),
        );
        put(
            "observabilityIntervalMinutes",
            JsonValue::Number(f64::from(self.observability_interval_minutes)),
        );
        put(
            "alarmWindowHours",
            JsonValue::Number(f64::from(self.alarm_window_hours)),
        );
        put(
            "alarmBaselineDays",
            JsonValue::Number(f64::from(self.alarm_baseline_days)),
        );
        put(
            "alarmCooldownHours",
            JsonValue::Number(f64::from(self.alarm_cooldown_hours)),
        );
        put(
            "alarmDuplicateShare",
            JsonValue::Number(self.alarm_duplicate_share),
        );
        put_optional(
            &mut put,
            "telegramBotToken",
            self.telegram_bot_token.as_deref(),
        );
        put_optional(&mut put, "telegramChatId", self.telegram_chat_id.as_deref());
        if let Some(value) = self.telegram_thread_id {
            put("telegramThreadId", JsonValue::Number(f64::from(value)));
        }
        put(
            "logLevel",
            JsonValue::String(self.log_level.as_str().to_owned()),
        );
        put(
            "backupDriver",
            JsonValue::String(self.backup_driver.as_str().to_owned()),
        );
        put_optional(&mut put, "backupDir", self.backup_dir.as_deref());
        put(
            "backupTimeOfDay",
            JsonValue::String(self.backup_time_of_day.clone()),
        );
        put(
            "backupKeepDaily",
            JsonValue::Number(f64::from(self.backup_keep_daily)),
        );
        put(
            "backupKeepWeekly",
            JsonValue::Number(f64::from(self.backup_keep_weekly)),
        );
        put("backupPgDump", JsonValue::Bool(self.backup_pg_dump));
        put(
            "backupJournalArchiveDays",
            JsonValue::Number(f64::from(self.backup_journal_archive_days)),
        );
        JsonValue::Object(object)
    }

    /// `backupDir`, or `backups` beside the data directory.
    #[must_use]
    pub fn backup_root(&self) -> String {
        match &self.backup_dir {
            Some(dir) => dir.clone(),
            None => crate::backup::default_root(&self.data_dir),
        }
    }

    /// One key of [`Config::to_json_value`]; the settings store's keyed view.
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
    use crate::env_compat::env_of;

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
        let cfg = parse(r#"{"dataDir":"/srv/m/data"}"#).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(cfg.backup_driver, super::BackupDriver::None);
        assert_eq!(cfg.backup_root(), "/srv/m/backups");
        assert!(
            error_of(r#"{"dataDir":"/srv/m/data","backupDir":"/srv/m/data/b"}"#)
                .contains("backupDir (/srv/m/data/b) must be outside dataDir")
        );
        assert!(
            error_of(r#"{"backupTimeOfDay":"25:00"}"#).contains("backupTimeOfDay must be HH:MM")
        );
    }

    #[test]
    fn the_schema_is_sixty_nine_fields_and_keys() {
        assert_eq!(config_fields().count(), 69);
        assert_eq!(config_key_count(), 69);
        assert_eq!(schema_shape().len(), 69);
        let object_arrays: Vec<&str> = schema_shape()
            .iter()
            .filter(|field| field.object_array_properties.is_some())
            .map(|field| field.name)
            .collect();
        assert_eq!(object_arrays, ["namespaces"]);
        assert_eq!(config_keys().len(), 69);
    }

    #[test]
    fn the_writer_emits_every_schema_key_in_schema_order() {
        let config = parse("{}").unwrap_or_else(|error| panic!("{error}"));
        let object = config.to_json_value();
        let keys: Vec<&str> = match object.as_object() {
            Some(entries) => entries.iter().map(|(key, _)| key.as_str()).collect(),
            None => panic!("not an object"),
        };
        // The writer's keys are a subsequence of the schema order, and every
        // field with a default is present.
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
        assert!(keys.contains(&"logLevel"), "the last field is written");
    }

    #[test]
    fn a_config_written_before_auth_was_removed_still_loads() {
        let config = parse(
            r#"{"tokenStorePath":"~/.memory/tokens.json","publicUrl":"https://m.example.com/"}"#,
        )
        .unwrap_or_else(|error| panic!("{error}"));

        let written = config.to_json_value().to_json_string();

        assert!(!written.contains("tokenStorePath"), "{written}");
        assert!(!written.contains("publicUrl"), "{written}");
    }

    #[test]
    fn a_config_written_before_the_janitor_was_removed_still_loads() {
        let config = parse(
            r#"{"retentionArchiveDays":365,"retentionProtectedCategories":["decision"],"maintenanceProposalOnly":true}"#,
        )
        .unwrap_or_else(|error| panic!("{error}"));

        let written = config.to_json_value().to_json_string();

        assert!(!written.contains("retention"), "{written}");
        assert!(!written.contains("maintenanceProposalOnly"), "{written}");
    }

    #[test]
    fn the_defaults_are_the_node_defaults() {
        let config = parse("{}").unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(config.data_dir, "/fixture-home/.memory/data");
        assert_eq!(config.listen_port, 8787);
        assert_eq!(config.storage_driver, StorageDriver::PostgresEmbedded);
        assert_eq!(config.cache_driver, CacheDriver::None);
        assert_eq!(config.llm_provider, LlmProvider::OpenAi);
        assert_eq!(config.log_level, LogLevel::Info);
        assert!(config.graph_enabled);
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
            r#"{"listenPort":"8788","graphEnabled":"YES","mmrLambda":"0.25","bufferMaxTurns":"3"}"#,
        )
        .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(config.listen_port, 8788);
        assert!(config.graph_enabled);
        assert_eq!(config.mmr_lambda, 0.25);
        assert_eq!(config.buffer_max_turns, 3);
    }

    #[test]
    fn refusal_text_matches_the_recorded_node_text() {
        for (raw, expected) in [
            (
                r#"{"listenPort":3.5,"mmrLambda":2,"graphEnabled":"maybe","nope":1,"uiOrigins":[1]}"#,
                "invalid config - uiOrigins.0: Expected string, received number; listenPort: must be an integer in [1, 65535], got 3.5; mmrLambda: must be a number in [0, 1]; graphEnabled: not a boolean: \"maybe\"; <root>: Unrecognized key(s) in object: 'nope'",
            ),
            (
                r#"{"dataDir":""}"#,
                "invalid config - dataDir: String must contain at least 1 character(s)",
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
                r#"{"storageDriver":"mysql"}"#,
                "invalid config - storageDriver: Invalid enum value. Expected 'filesystem' | 'sqlite' | 'postgres' | 'postgres-embedded', received 'mysql'",
            ),
            (
                r#"{"storageDriver":"sqlite","databaseUrl":"postgres://user@host/db"}"#,
                "databaseUrl must use sqlite protocol for sqlite storage",
            ),
            (
                r#"{"storageDriver":"postgres","databaseUrl":"sqlite:///tmp/x.sqlite3"}"#,
                "databaseUrl must use postgres protocol for postgres storage",
            ),
            (
                r#"{"graphEnabled":1}"#,
                "invalid config - graphEnabled: Invalid input",
            ),
            (
                r#"{"databaseUrl":"mysql://user@host/db","storageDriver":"postgres"}"#,
                "invalid config - databaseUrl: must use postgres protocol",
            ),
            (
                r#"{"journalMaxAgeDays":2,"alarmWindowHours":24,"alarmBaselineDays":7}"#,
                "journalMaxAgeDays (2) must exceed journalRetentionDays (14)",
            ),
            (
                r#"{"namespaces":[{"name":"a"},{"name":"a"}]}"#,
                "namespaces must not repeat a name",
            ),
            (
                r#"{"storageDriver":"postgres"}"#,
                "databaseUrl is required for postgres storage",
            ),
            (
                r#"{"storageDriver":"postgres-embedded","dataDir":"/dev/null"}"#,
                "dataDir must be a directory, not a file: /dev/null",
            ),
        ] {
            assert_eq!(error_of(raw), expected, "{raw}");
        }
    }

    #[test]
    fn sqlite_storage_takes_a_sqlite_url_or_none() {
        for raw in [
            r#"{"storageDriver":"sqlite"}"#,
            r#"{"storageDriver":"sqlite","databaseUrl":"sqlite:///tmp/nm.sqlite3"}"#,
        ] {
            let cfg = parse(raw).unwrap_or_else(|err| panic!("{raw}: {err}"));
            assert_eq!(cfg.storage_driver, StorageDriver::Sqlite);
        }
    }

    #[test]
    fn a_non_object_is_refused_with_the_same_sentence() {
        assert_eq!(error_of("null"), "config must be a JSON object");
        assert_eq!(error_of("[]"), "config must be a JSON object");
        assert_eq!(error_of("\"config\""), "config must be a JSON object");
    }

    #[test]
    fn an_invariant_that_only_shows_up_on_a_later_edit_is_reported() {
        // journalMaxAgeDays 30 with retention 20 is fine; the alarm window
        // needs 24 + 7*24 = 192 hours = 8 days, so 30 is still fine.
        assert!(parse(r#"{"journalMaxAgeDays":30,"journalRetentionDays":20}"#).is_ok());
        assert_eq!(
            error_of(r#"{"journalMaxAgeDays":7,"journalRetentionDays":7}"#),
            "journalMaxAgeDays (7) must exceed journalRetentionDays (7)"
        );
        assert_eq!(
            error_of(r#"{"journalMaxAgeDays":7,"journalRetentionDays":6}"#),
            "journalMaxAgeDays (7) drops journal entries before the alarm can see them: alarmWindowHours (24) over alarmBaselineDays (7) needs at least 8 days"
        );
    }

    #[test]
    fn the_env_chain_supplies_secrets_and_drivers() {
        let env = env_of([
            ("MEMORY_LLM_API_KEY", "from-env"),
            ("MEMORY_STORAGE_DRIVER", "postgres"),
            ("MEMORY_DATABASE_URL", "postgres://user@host/db"),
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
    fn the_home_config_path_is_the_current_name() {
        assert_eq!(home_config_path("/h"), "/h/.memory/memory.json".to_owned());
    }
}
