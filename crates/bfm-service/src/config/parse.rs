//! The parsed configuration and everything that produces one: the reader over
//! an already-merged object, the loader over a file, the home discovery, the config-path rungs and the host predicates.

use std::collections::HashSet;
use std::path::Path;

use bfm_core::json::num;
use serde_json::{Map, Value};

use super::auth::{tokens_json, tokens_of, unowned_token, users_json, users_of};
use super::env::{ENV_KEYS, trimmed};
#[cfg(test)]
use super::schema::Default;
use super::schema::{FIELDS, config_fields};
use super::validate::{default_value, validate};
use super::{ConfigError, SECRET_ENV, expand_tilde, join_path, secret_env_value};
use bfm_core::access::{CatalogScope, Token, User};
use bfm_core::compat::Env;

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
    Postgres => "postgres",
    PostgresEmbedded => "postgres-embedded",
);
enum_field!(CacheDriver, None => "none", Memory => "memory");
enum_field!(EmbeddingDriver, OpenAiCompatible => "openai-compatible", None => "none");
enum_field!(LogLevel, Error => "error", Warn => "warn", Info => "info");
enum_field!(BackupDriver, None => "none", Filesystem => "filesystem");
enum_field!(
    LlmProvider,
    OpenAi => "openai",
    ClaudeCode => "claude-code",
    Codex => "codex",
    OpenCode => "opencode",
    Agy => "agy",
    Pi => "pi",
);
enum_field!(AuthMode, None => "none", Tokens => "tokens");

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub data_dir: String,
    pub default_ontology: String,
    pub profiles: Vec<String>,
    pub listen_address: String,
    pub public_url: Option<String>,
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
    pub vector_max_dimensions: u32,
    pub llm_provider: LlmProvider,
    pub llm_command: Option<String>,
    pub llm_base_url: String,
    pub llm_api_key: Option<String>,
    pub llm_concurrency: u32,
    pub llm_timeout_ms: u32,
    pub extraction_model: Option<String>,
    pub judge_model: Option<String>,
    pub model_fast: String,
    pub model_deep: String,
    pub never_store_patterns_path: Option<String>,
    pub ingest_log_retention_days: u32,
    pub ingest_log_max_age_days: u32,
    pub ingest_queue_max_depth: u32,
    pub ingest_max_batch: u32,
    pub ingest_max_body_bytes: u32,
    pub ingest_stream_idle_secs: u32,
    pub ingest_stream_max_items: u32,
    pub backup_driver: BackupDriver,
    pub backup_dir: Option<String>,
    pub backup_time_of_day: String,
    pub backup_keep_daily: u32,
    pub backup_keep_weekly: u32,
    pub backup_pg_dump: bool,
    pub auth_mode: AuthMode,
    pub users: Vec<User>,
    pub tokens: Vec<Token>,
    pub backup_ingest_log_archive_days: u32,
    pub pg_pool_max: u32,
    pub http_max_connections: u32,
    pub projection_memory_mb: u32,
    pub signal_words: Option<Value>,
    pub extraction_instruction: Option<String>,
    pub judge_enabled: bool,
    pub corrections_enabled: bool,
    pub never_store_patterns: Vec<String>,
}

fn field<'a>(object: &'a Map<String, Value>, key: &str) -> &'a Value {
    static NULL: Value = Value::Null;
    object.get(key).unwrap_or(&NULL)
}

fn string_of(object: &Map<String, Value>, key: &str) -> String {
    match field(object, key) {
        Value::String(value) => value.clone(),
        _ => String::new(),
    }
}

fn optional_string_of(object: &Map<String, Value>, key: &str) -> Option<String> {
    match field(object, key) {
        Value::String(value) => Some(value.clone()),
        _ => None,
    }
}

fn bool_of(object: &Map<String, Value>, key: &str) -> bool {
    matches!(field(object, key), Value::Bool(true))
}

fn number_of(object: &Map<String, Value>, key: &str) -> u32 {
    match field(object, key) {
        Value::Number(n) => n.as_f64().filter(|v| *v >= 0.0).map_or(0, |v| v as u32),
        _ => 0,
    }
}

fn optional_number_of(object: &Map<String, Value>, key: &str) -> Option<u32> {
    match field(object, key) {
        Value::Number(n) => n.as_f64().filter(|v| *v >= 0.0).map(|v| v as u32),
        _ => None,
    }
}

fn strings_of(object: &Map<String, Value>, key: &str) -> Vec<String> {
    match field(object, key) {
        Value::Array(items) => items
            .iter()
            .filter_map(|item| match item {
                Value::String(value) => Some(value.clone()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

impl Config {
    fn from_object(object: &Map<String, Value>) -> Self {
        let enum_of = |key: &str| -> &str {
            match field(object, key) {
                Value::String(value) => value.as_str(),
                _ => "",
            }
        };
        Self {
            data_dir: string_of(object, "data_dir"),
            default_ontology: string_of(object, "default_ontology"),
            profiles: strings_of(object, "profiles"),
            listen_address: string_of(object, "listen_address"),
            public_url: optional_string_of(object, "public_url"),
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
            vector_max_dimensions: number_of(object, "vector_max_dimensions"),
            llm_provider: LlmProvider::parse(enum_of("llm_provider"))
                .unwrap_or(LlmProvider::OpenAi),
            llm_command: optional_string_of(object, "llm_command"),
            llm_base_url: string_of(object, "llm_base_url"),
            llm_api_key: optional_string_of(object, "llm_api_key"),
            llm_concurrency: number_of(object, "llm_concurrency"),
            llm_timeout_ms: number_of(object, "llm_timeout_ms"),
            extraction_model: optional_string_of(object, "extraction_model"),
            judge_model: optional_string_of(object, "judge_model"),
            model_fast: string_of(object, "model_fast"),
            model_deep: string_of(object, "model_deep"),
            never_store_patterns_path: optional_string_of(object, "never_store_patterns_path"),
            ingest_log_retention_days: number_of(object, "ingest_log_retention_days"),
            ingest_log_max_age_days: number_of(object, "ingest_log_max_age_days"),
            ingest_queue_max_depth: number_of(object, "ingest_queue_max_depth"),
            ingest_max_batch: number_of(object, "ingest_max_batch"),
            ingest_max_body_bytes: number_of(object, "ingest_max_body_bytes"),
            ingest_stream_idle_secs: number_of(object, "ingest_stream_idle_secs"),
            ingest_stream_max_items: number_of(object, "ingest_stream_max_items"),
            backup_driver: BackupDriver::parse(enum_of("backup_driver"))
                .unwrap_or(BackupDriver::None),
            backup_dir: optional_string_of(object, "backup_dir"),
            backup_time_of_day: string_of(object, "backup_time_of_day"),
            backup_keep_daily: number_of(object, "backup_keep_daily"),
            backup_keep_weekly: number_of(object, "backup_keep_weekly"),
            backup_pg_dump: bool_of(object, "backup_pg_dump"),
            auth_mode: AuthMode::parse(enum_of("auth_mode")).unwrap_or(AuthMode::None),
            users: users_of(object),
            tokens: tokens_of(object),
            backup_ingest_log_archive_days: number_of(object, "backup_ingest_log_archive_days"),
            pg_pool_max: number_of(object, "pg_pool_max"),
            http_max_connections: number_of(object, "http_max_connections"),
            projection_memory_mb: number_of(object, "projection_memory_mb"),
            signal_words: object.get("signal_words").cloned(),
            extraction_instruction: optional_string_of(object, "extraction_instruction"),
            judge_enabled: bool_of(object, "judge_enabled"),
            corrections_enabled: bool_of(object, "corrections_enabled"),
            never_store_patterns: strings_of(object, "never_store_patterns"),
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
    profiles: &[String],
) -> Option<String> {
    if ingest_log_max_age_days <= ingest_log_retention_days {
        return Some(format!(
            "ingest_log_max_age_days ({ingest_log_max_age_days}) must exceed ingest_log_retention_days ({ingest_log_retention_days})"
        ));
    }
    let mut ids: HashSet<&str> = HashSet::with_capacity(profiles.len());
    profiles
        .iter()
        .find(|id| !ids.insert(id.as_str()))
        .map(|id| format!("profiles lists {id} twice"))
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
    pub fn profile_ids(&self) -> Vec<String> {
        if self.default_ontology == "none" {
            return self.profiles.clone();
        }
        std::iter::once(&self.default_ontology)
            .chain(
                self.profiles
                    .iter()
                    .filter(|&id| id != &self.default_ontology),
            )
            .cloned()
            .collect()
    }

    #[must_use]
    pub fn invariant(&self) -> Option<String> {
        if !crate::profile::valid_id(&self.default_ontology) {
            return Some("default_ontology must be a profile id, not a path".to_owned());
        }
        config_invariant(
            self.ingest_log_max_age_days,
            self.ingest_log_retention_days,
            &self.profiles,
        )
        .or_else(|| unowned_token(&self.users, &self.tokens))
        .or_else(|| {
            let ignored = self.auth_mode == AuthMode::None
                && !(self.users.is_empty() && self.tokens.is_empty());
            ignored.then(|| {
                "accounts are declared (users, tokens or BFM_ADMIN_TOKEN), but auth_mode \"none\" would admit every caller without them: set auth_mode = \"tokens\" (BFM_AUTH_MODE=tokens) or remove them".to_owned()
            })
        })
        .or_else(|| {
            let host = self
                .public_url
                .as_deref()
                .filter(|_| self.auth_mode == AuthMode::None)
                .and_then(|raw| url::Url::parse(raw).ok())
                .and_then(|parsed| parsed.host_str().map(str::to_owned))
                .filter(|host| !is_loopback_host(host))?;
            Some(format!(
                "public_url names {host}, which is not a loopback host, and auth_mode \"none\" admits every caller with every scope: set auth_mode = \"tokens\" (BFM_AUTH_MODE=tokens) and declare an administrator, or remove public_url"
            ))
        })
    }

    #[must_use]
    pub fn has_admin(&self) -> bool {
        self.tokens.iter().any(|t| {
            !t.revoked
                && t.catalog.has(CatalogScope::Admin)
                && self.users.iter().any(|u| u.id == t.user && !u.disabled)
        })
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
    if Path::new(&join_path(cwd, "bfm.toml")).exists() {
        return Ok("bfm.toml".to_owned());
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

pub fn parse_config(raw: &Value, env: &Env, home: &str) -> Result<Config, ConfigError> {
    let Value::Object(input) = raw else {
        return Err(ConfigError::message("config must be a TOML table"));
    };
    let mut merged = input.clone();
    if !merged.contains_key("data_dir") {
        merged.insert(
            "data_dir".to_owned(),
            Value::String(default_from_home(home, "data")),
        );
    }
    for entry in &SECRET_ENV {
        if let Some(value) = secret_env_value(env, entry.key) {
            merged.insert(entry.key.to_owned(), Value::String(value));
        }
    }
    for e in ENV_KEYS.iter().filter(|e| e.file) {
        if let Some(value) = trimmed(env, e.name) {
            merged.insert(e.key.to_owned(), Value::String(value));
        }
    }
    if merged.contains_key("namespaces")
        || merged.contains_key("default_namespace")
        || trimmed(env, "BFM_NAMESPACE").is_some()
    {
        return Err(ConfigError::message(
            "namespaces were removed: delete the namespaces and default_namespace keys, unset BFM_NAMESPACE and move profile ids to profiles; a store that holds data under another namespace is refused at start with the statements that rename it",
        ));
    }
    if merged.contains_key("ui_origins") {
        return Err(ConfigError::message(
            "ui_origins was removed: the server no longer answers browser origins; delete the key, and set public_url to the address clients use when the server sits behind a proxy",
        ));
    }
    if merged.get("storage_driver").and_then(Value::as_str) == Some("filesystem") {
        return Err(ConfigError::message(
            "storage_driver \"filesystem\" was removed: set postgres or postgres-embedded",
        ));
    }

    let harness = merged
        .get("llm_provider")
        .and_then(Value::as_str)
        .is_some_and(|p| p != LlmProvider::OpenAi.as_str());
    let mut issues: Vec<String> = Vec::new();
    let mut validated = Map::new();
    for field in config_fields() {
        match merged.get_key_value(field.key) {
            Some((_, value)) => {
                let mut path = vec![field.key.to_owned()];
                if let Some(value) = validate(&mut path, field.validator, value, &mut issues) {
                    validated.insert(field.key.to_owned(), value);
                }
            }
            None if harness && matches!(field.key, "model_fast" | "model_deep") => {}
            None => {
                if let Some(value) = default_value(field) {
                    validated.insert(field.key.to_owned(), value);
                }
            }
        }
    }
    let unknown: Vec<String> = merged
        .keys()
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
    pub fn to_json_value(&self) -> Value {
        let mut object: Vec<(String, Value)> = Vec::with_capacity(FIELDS.len());
        let mut put = |key: &str, value: Value| object.push((key.to_owned(), value));
        put("data_dir", Value::String(self.data_dir.clone()));
        put(
            "default_ontology",
            Value::String(self.default_ontology.clone()),
        );
        put("profiles", string_array(&self.profiles));
        put("listen_address", Value::String(self.listen_address.clone()));
        put_optional(&mut put, "public_url", self.public_url.as_deref());
        put("listen_port", num(f64::from(self.listen_port)));
        if let Some(value) = self.aclp_listen_port {
            put("aclp_listen_port", num(f64::from(value)));
        }
        put(
            "storage_driver",
            Value::String(self.storage_driver.as_str().to_owned()),
        );
        put_optional(&mut put, "database_url", self.database_url.as_deref());
        put(
            "cache_driver",
            Value::String(self.cache_driver.as_str().to_owned()),
        );
        put(
            "embedding_driver",
            Value::String(self.embedding_driver.as_str().to_owned()),
        );
        put(
            "embedding_base_url",
            Value::String(self.embedding_base_url.clone()),
        );
        put_optional(
            &mut put,
            "embedding_api_key",
            self.embedding_api_key.as_deref(),
        );
        put(
            "embedding_model",
            Value::String(self.embedding_model.clone()),
        );
        if let Some(value) = self.embedding_dimensions {
            put("embedding_dimensions", num(f64::from(value)));
        }
        put(
            "embedding_timeout_ms",
            num(f64::from(self.embedding_timeout_ms)),
        );
        put(
            "vector_max_dimensions",
            num(f64::from(self.vector_max_dimensions)),
        );
        put(
            "llm_provider",
            Value::String(self.llm_provider.as_str().to_owned()),
        );
        put_optional(&mut put, "llm_command", self.llm_command.as_deref());
        put("llm_base_url", Value::String(self.llm_base_url.clone()));
        put_optional(&mut put, "llm_api_key", self.llm_api_key.as_deref());
        put("llm_concurrency", num(f64::from(self.llm_concurrency)));
        put("llm_timeout_ms", num(f64::from(self.llm_timeout_ms)));
        put_optional(
            &mut put,
            "extraction_model",
            self.extraction_model.as_deref(),
        );
        put_optional(&mut put, "judge_model", self.judge_model.as_deref());
        for (key, model) in [
            ("model_fast", &self.model_fast),
            ("model_deep", &self.model_deep),
        ] {
            put_optional(
                &mut put,
                key,
                Some(model).filter(|m| !m.is_empty()).map(|m| m.as_str()),
            );
        }
        put_optional(
            &mut put,
            "never_store_patterns_path",
            self.never_store_patterns_path.as_deref(),
        );
        put(
            "ingest_log_retention_days",
            num(f64::from(self.ingest_log_retention_days)),
        );
        put(
            "ingest_log_max_age_days",
            num(f64::from(self.ingest_log_max_age_days)),
        );
        for (key, val) in [
            ("ingest_queue_max_depth", self.ingest_queue_max_depth),
            ("ingest_max_batch", self.ingest_max_batch),
            ("ingest_max_body_bytes", self.ingest_max_body_bytes),
            ("ingest_stream_idle_secs", self.ingest_stream_idle_secs),
            ("ingest_stream_max_items", self.ingest_stream_max_items),
        ] {
            put(key, num(f64::from(val)));
        }
        put(
            "log_level",
            Value::String(self.log_level.as_str().to_owned()),
        );
        put(
            "backup_driver",
            Value::String(self.backup_driver.as_str().to_owned()),
        );
        put_optional(&mut put, "backup_dir", self.backup_dir.as_deref());
        put(
            "backup_time_of_day",
            Value::String(self.backup_time_of_day.clone()),
        );
        put("backup_keep_daily", num(f64::from(self.backup_keep_daily)));
        put(
            "backup_keep_weekly",
            num(f64::from(self.backup_keep_weekly)),
        );
        put("backup_pg_dump", Value::Bool(self.backup_pg_dump));
        put(
            "backup_ingest_log_archive_days",
            num(f64::from(self.backup_ingest_log_archive_days)),
        );
        put("pg_pool_max", num(f64::from(self.pg_pool_max)));
        put(
            "http_max_connections",
            num(f64::from(self.http_max_connections)),
        );
        put(
            "projection_memory_mb",
            num(f64::from(self.projection_memory_mb)),
        );
        put(
            "auth_mode",
            Value::String(self.auth_mode.as_str().to_owned()),
        );
        if !self.users.is_empty() {
            put("users", users_json(&self.users));
        }
        if !self.tokens.is_empty() {
            put("tokens", tokens_json(&self.tokens));
        }
        if let Some(words) = &self.signal_words {
            put("signal_words", words.clone());
        }
        put_optional(
            &mut put,
            "extraction_instruction",
            self.extraction_instruction.as_deref(),
        );
        put("judge_enabled", Value::Bool(self.judge_enabled));
        put("corrections_enabled", Value::Bool(self.corrections_enabled));
        put(
            "never_store_patterns",
            string_array(&self.never_store_patterns),
        );
        Value::Object(object.into_iter().collect())
    }

    #[must_use]
    pub fn backup_root(&self) -> String {
        match &self.backup_dir {
            Some(dir) => dir.clone(),
            None => crate::backup::default_root(&self.data_dir),
        }
    }

    #[must_use]
    pub fn get(&self, key: &str) -> Option<Value> {
        self.to_json_value().get(key).cloned()
    }
}

fn string_array(values: &[String]) -> Value {
    Value::Array(
        values
            .iter()
            .map(|value| Value::String(value.clone()))
            .collect(),
    )
}

fn put_optional(put: &mut impl FnMut(&str, Value), key: &str, value: Option<&str>) {
    if let Some(value) = value {
        put(key, Value::String(value.to_owned()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{
        config_key_count, config_keys, expand_tilde_in, home_config_path, is_loopback_host,
        is_private_host,
    };
    use bfm_core::compat::env_of;

    fn parse(raw: &str) -> Result<Config, ConfigError> {
        let value = match serde_json::from_str::<Value>(raw) {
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
    fn removed_keys_are_refused_by_name() {
        assert!(parse(r#"{"judge_model":"j"}"#).is_ok());
        for key in [
            "judge_provider",
            "extraction_provider",
            "codex_home",
            "mmr_lambda",
            "buffer_max_turns",
            "ingest_queue_workers",
        ] {
            let e = error_of(&format!(r#"{{"{key}":"x"}}"#));
            assert!(
                e.contains(&format!("Unrecognized key(s) in object: '{key}'")),
                "{e}"
            );
        }
    }

    #[test]
    fn the_provider_is_one_of_six_and_a_harness_has_no_default_model() {
        for p in ["openai", "claude-code", "codex", "opencode", "agy", "pi"] {
            let cfg =
                parse(&format!(r#"{{"llm_provider":"{p}"}}"#)).unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(cfg.llm_provider.as_str(), p);
            assert_eq!(cfg.model_fast.is_empty(), p != "openai", "{p}");
            assert_eq!(cfg.model_deep.is_empty(), p != "openai", "{p}");
            assert_eq!(parse(&cfg.to_json_value().to_string()).ok(), Some(cfg));
        }
        assert_eq!(
            parse("{}").map(|c| c.llm_provider).ok(),
            Some(LlmProvider::OpenAi)
        );
        assert!(
            error_of(r#"{"llm_provider":"gemini"}"#).contains("llm_provider: Invalid enum value"),
        );
        let cfg = parse(r#"{"llm_provider":"codex","model_fast":"gpt-5.5","llm_command":"~/c"}"#)
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(cfg.model_fast, "gpt-5.5");
        assert!(
            cfg.llm_command
                .is_some_and(|c| c.ends_with("/c") && !c.starts_with('~'))
        );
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
    fn auth_mode_and_declared_accounts_survive_a_write_and_reparse() {
        let hash = "ab".repeat(32);
        let raw = format!(
            r#"{{"auth_mode":"tokens",
                "users":[{{"id":"ada","name":"Ada","email":"ada@example.com"}},
                         {{"id":"bot","kind":"service","name":"Bot","disabled":true}}],
                "tokens":[{{"id":"t1","user":"ada","hash":"{hash}","catalog":["admin"]}},
                          {{"id":"t2","user":"bot","hash":"{}","revoked":true,
                            "grants":{{"*":["read"],"default":["write","erase"]}}}}]}}"#,
            "cd".repeat(32)
        );
        let cfg = parse(&raw).unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(cfg.auth_mode, super::AuthMode::Tokens);
        assert!(cfg.has_admin());
        let written = cfg.to_json_value();
        assert_eq!(parse(&written.to_string()).as_ref(), Ok(&cfg));
        let toml = bfm_core::toml_json::to_string(&written);
        assert!(
            toml.contains("[[users]]") && toml.contains("[[tokens]]"),
            "{toml}"
        );
        let reread = bfm_core::toml_json::parse(&toml).unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            parse_config(&reread, &Env::new(), "/fixture-home").as_ref(),
            Ok(&cfg)
        );
    }

    #[test]
    fn other_auth_modes_ownerless_tokens_and_the_removed_override_are_refused() {
        assert!(error_of(r#"{"auth_mode":"oidc"}"#).contains(
            "auth_mode: Invalid enum value. Expected 'none' | 'tokens', received 'oidc'"
        ));
        assert!(
            error_of(r#"{"allow_open_network":true}"#)
                .contains("Unrecognized key(s) in object: 'allow_open_network'")
        );
        let orphan = format!(
            r#"{{"users":[],"tokens":[{{"id":"t1","user":"bob","hash":"{}"}}]}}"#,
            "ab".repeat(32)
        );
        assert_eq!(
            error_of(&orphan),
            "token t1 names user bob, which users does not declare"
        );
        let unused = r#"{"users":[{"id":"ada","name":"Ada"}]}"#;
        assert!(
            error_of(unused).starts_with(
                "accounts are declared (users, tokens or BFM_ADMIN_TOKEN), but auth_mode \"none\""
            ),
            "{}",
            error_of(unused)
        );
        let open = error_of(r#"{"public_url":"https://bfm.example.com"}"#);
        assert!(
            open.starts_with("public_url names bfm.example.com, which is not a loopback host"),
            "{open}"
        );
        for kept in [
            r#"{"public_url":"http://127.0.0.1:8787"}"#,
            r#"{"public_url":"http://localhost:8787"}"#,
            r#"{"public_url":"http://[::1]:8787"}"#,
            r#"{"public_url":"https://bfm.example.com","auth_mode":"tokens"}"#,
        ] {
            assert!(parse(kept).is_ok(), "{kept}");
        }
        let cfg = parse(r#"{"auth_mode":"tokens"}"#).unwrap_or_else(|error| panic!("{error}"));
        assert!(!cfg.has_admin());
        assert_eq!(
            parse("{}").map(|cfg| cfg.auth_mode),
            Ok(super::AuthMode::None)
        );
    }

    #[test]
    fn the_schema_views_agree_with_the_table() {
        let fields = config_fields().count();
        assert_eq!(config_keys().len(), fields);
        assert_eq!(config_key_count(), fields);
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
        let written = first.to_json_value().to_string();
        let second = parse(&written).unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(second.to_json_value().to_string(), written);
    }

    #[test]
    fn the_defaults_are_the_node_defaults() {
        let config = parse("{}").unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(config.data_dir, "/fixture-home/.bfm/data");
        assert_eq!(config.listen_port, 8787);
        assert_eq!(config.storage_driver, StorageDriver::PostgresEmbedded);
        assert_eq!(config.cache_driver, CacheDriver::None);
        assert_eq!(config.public_url, None);
    }

    #[test]
    fn string_numbers_and_booleans_are_coerced() {
        let config =
            parse(r#"{"listen_port":"8788","backup_pg_dump":"YES","llm_concurrency":"3"}"#)
                .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(config.listen_port, 8788);
        assert!(config.backup_pg_dump);
        assert_eq!(config.llm_concurrency, 3);
    }

    #[test]
    fn refusal_text_matches_the_recorded_node_text() {
        for (raw, expected) in [
            (
                r#"{"listen_port":3.5,"backup_pg_dump":"maybe","nope":1}"#,
                "invalid config - listen_port: must be an integer in [1, 65535], got 3.5; backup_pg_dump: not a boolean: \"maybe\"; <root>: Unrecognized key(s) in object: 'nope'",
            ),
            (
                r#"{"data_dir":""}"#,
                "invalid config - data_dir: String must contain at least 1 character(s)",
            ),
            (
                r#"{"model_fast":"--dangerously-skip","model_deep":"a b","judge_model":"org/m-1.5:8b_x"}"#,
                "invalid config - model_fast: a model name holds only letters, digits and . _ : / -, and does not start with -; model_deep: a model name holds only letters, digits and . _ : / -, and does not start with -",
            ),
            (
                r#"{"storage_driver":"mysql"}"#,
                "invalid config - storage_driver: Invalid enum value. Expected 'postgres' | 'postgres-embedded', received 'mysql'",
            ),
            (
                r#"{"storage_driver":"filesystem"}"#,
                "storage_driver \"filesystem\" was removed: set postgres or postgres-embedded",
            ),
            (
                r#"{"storage_driver":"sqlite"}"#,
                "invalid config - storage_driver: Invalid enum value. Expected 'postgres' | 'postgres-embedded', received 'sqlite'",
            ),
            (
                r#"{"storage_driver":"postgres","database_url":"sqlite:///tmp/x.sqlite3"}"#,
                "invalid config - database_url: must use postgres protocol",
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
                r#"{"default_ontology":"../support.toml"}"#,
                "default_ontology must be a profile id, not a path",
            ),
            (
                r#"{"profiles":"coding"}"#,
                "invalid config - profiles: Expected array, received string",
            ),
            (
                r#"{"profiles":[1]}"#,
                "invalid config - profiles.0: Expected string, received number",
            ),
            (
                r#"{"profiles":["coding","Bad Id"]}"#,
                "invalid config - profiles.1: must be a profile id: lowercase letters, digits, '.', '_' and '-'",
            ),
            (
                r#"{"profiles":["coding","coding"]}"#,
                "profiles lists coding twice",
            ),
            (
                r#"{"profiles":["default","coding","default"]}"#,
                "profiles lists default twice",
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
    fn profile_ids_list_the_base_once_before_the_overlays() {
        let cases: &[(&str, &[&str])] = &[
            ("{}", &["default"]),
            (
                r#"{"profiles":["coding","default","org"]}"#,
                &["default", "coding", "org"],
            ),
            (r#"{"default_ontology":"none"}"#, &[]),
            (
                r#"{"default_ontology":"none","profiles":["coding","default"]}"#,
                &["coding", "default"],
            ),
            (
                r#"{"default_ontology":"org","profiles":["coding","org","product"]}"#,
                &["org", "coding", "product"],
            ),
        ];
        for &(raw, expected) in cases {
            let config = parse(raw).unwrap_or_else(|error| panic!("{error}"));
            assert_eq!(config.profile_ids().as_slice(), expected, "{raw}");
        }
    }

    #[test]
    fn the_writer_keeps_the_profile_list() {
        let config =
            parse(r#"{"profiles":["coding","product"]}"#).unwrap_or_else(|error| panic!("{error}"));

        assert_eq!(config.profiles, ["coding", "product"]);

        let written = config.to_json_value().to_string();

        assert!(
            written.contains(r#""profiles":["coding","product"]"#),
            "{written}"
        );
    }

    #[test]
    fn namespace_keys_are_refused_with_what_to_do() {
        for raw in [
            r#"{"namespaces":[{"name":"team"}]}"#,
            r#"{"default_namespace":"team"}"#,
        ] {
            let msg = error_of(raw);
            assert!(msg.starts_with("namespaces were removed"), "{msg}");
            assert!(msg.contains("profiles"), "{msg}");
        }
    }

    #[test]
    fn the_origins_key_is_refused_with_what_to_do() {
        let msg = error_of(r#"{"ui_origins":["https://app.example"]}"#);
        assert!(msg.starts_with("ui_origins was removed"), "{msg}");
        assert!(msg.contains("public_url"), "{msg}");
    }

    #[test]
    fn model_and_public_urls_take_http_or_https_only() {
        for key in ["llm_base_url", "embedding_base_url", "public_url"] {
            for url in ["file:///etc/passwd", "ftp://x.test/v1", "gopher://x.test"] {
                let msg = error_of(&format!(r#"{{"{key}":"{url}"}}"#));
                assert_eq!(
                    msg,
                    format!("invalid config - {key}: must be an http or https url")
                );
            }
            for url in ["http://127.0.0.1:11434/v1", "https://api.x.test/v1"] {
                let raw = format!(r#"{{"auth_mode":"tokens","{key}":"{url}"}}"#);
                assert!(parse(&raw).is_ok(), "{key}");
            }
        }
    }

    #[test]
    fn keys_of_removed_features_and_earlier_names_are_refused() {
        for key in [
            "token_store_path",
            "journal_retention_days",
            "probe_set_path",
        ] {
            let msg = error_of(&format!(r#"{{"{key}":1}}"#));
            assert!(
                msg.contains(&format!("Unrecognized key(s) in object: '{key}'")),
                "{msg}"
            );
        }
    }

    #[test]
    fn a_non_object_is_refused_with_the_same_sentence() {
        assert_eq!(error_of("null"), "config must be a TOML table");
        assert_eq!(error_of("[]"), "config must be a TOML table");
        assert_eq!(error_of("\"config\""), "config must be a TOML table");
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
            &serde_json::from_str::<Value>("{}").unwrap_or_else(|error| panic!("{error}")),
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
            &serde_json::from_str::<Value>("{}").unwrap_or_else(|e| panic!("{e}")),
            &env,
            "/fixture-home",
        )
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(cfg.log_level, LogLevel::Warn);
        let env = env_of([("BFM_LOG_LEVEL", "debug")]);
        let res = parse_config(
            &serde_json::from_str::<Value>("{}").unwrap_or_else(|e| panic!("{e}")),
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
    fn a_config_in_the_working_directory_is_found_by_its_name() {
        let dir = std::env::temp_dir().join(format!("bfm-cwd-{}", std::process::id()));
        assert!(std::fs::create_dir_all(&dir).is_ok());
        let cwd = dir.to_string_lossy().into_owned();
        let found = |a: &[String]| read_config_path(a, &cwd, "/no-home").unwrap_or_default();
        assert_eq!(found(&[]), "/no-home/.bfm/bfm.toml");
        assert!(std::fs::write(dir.join("bfm.toml"), "").is_ok());
        assert_eq!(found(&[]), "bfm.toml");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_home_config_path_is_bfm_toml() {
        assert_eq!(home_config_path("/h"), "/h/.bfm/bfm.toml".to_owned());
    }
}
