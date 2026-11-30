//! The parsed configuration and everything that produces one: the reader over
//! an already-merged object, the loader over a file, the home discovery, the config-path rungs and the host predicates.

use std::path::Path;

use crate::core::json::num;
use serde_json::{Map, Value};

use super::auth::{tokens_json, tokens_of, unowned_token, users_json, users_of};
use super::env::{ENV_KEYS, trimmed};
#[cfg(test)]
use super::schema::Default;
use super::schema::{FIELDS, config_fields};
use super::validate::{default_value, validate};
use super::{ConfigError, SECRET_ENV, expand_tilde, join_path, secret_env_value};
use crate::core::access::{CatalogScope, Token, User};
use crate::core::compat::Env;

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

enum_field!(CacheDriver, None => "none", Memory => "memory");
enum_field!(EmbeddingDriver, OpenAiCompatible => "openai-compatible", None => "none");
enum_field!(LogLevel, Error => "error", Warn => "warn", Info => "info");
enum_field!(AuthMode, None => "none", Tokens => "tokens");

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub data_dir: String,
    pub listen_address: String,
    pub public_url: Option<String>,
    pub listen_port: u32,
    pub log_level: LogLevel,
    pub database_url: String,
    pub cache_driver: CacheDriver,
    pub embedding_driver: EmbeddingDriver,
    pub embedding_base_url: String,
    pub embedding_api_key: Option<String>,
    pub embedding_model: String,
    pub embedding_dimensions: Option<u32>,
    pub embedding_timeout_ms: u32,
    pub vector_max_dimensions: u32,
    pub log_retention_days: u32,
    pub log_max_age_days: u32,
    pub auth_mode: AuthMode,
    pub users: Vec<User>,
    pub tokens: Vec<Token>,
    pub pg_pool_max: u32,
    pub http_max_connections: u32,
    pub projection_memory_mb: u32,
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
            listen_address: string_of(object, "listen_address"),
            public_url: optional_string_of(object, "public_url"),
            listen_port: number_of(object, "listen_port"),
            log_level: LogLevel::parse(enum_of("log_level")).unwrap_or(LogLevel::Info),
            database_url: string_of(object, "database_url"),
            cache_driver: CacheDriver::parse(enum_of("cache_driver")).unwrap_or(CacheDriver::None),
            embedding_driver: EmbeddingDriver::parse(enum_of("embedding_driver"))
                .unwrap_or(EmbeddingDriver::None),
            embedding_base_url: string_of(object, "embedding_base_url"),
            embedding_api_key: optional_string_of(object, "embedding_api_key"),
            embedding_model: string_of(object, "embedding_model"),
            embedding_dimensions: optional_number_of(object, "embedding_dimensions"),
            embedding_timeout_ms: number_of(object, "embedding_timeout_ms"),
            vector_max_dimensions: number_of(object, "vector_max_dimensions"),
            log_retention_days: number_of(object, "log_retention_days"),
            log_max_age_days: number_of(object, "log_max_age_days"),
            auth_mode: AuthMode::parse(enum_of("auth_mode")).unwrap_or(AuthMode::None),
            users: users_of(object),
            tokens: tokens_of(object),
            pg_pool_max: number_of(object, "pg_pool_max"),
            http_max_connections: number_of(object, "http_max_connections"),
            projection_memory_mb: number_of(object, "projection_memory_mb"),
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
pub fn config_invariant(log_max_age_days: u32, log_retention_days: u32) -> Option<String> {
    (log_max_age_days <= log_retention_days).then(|| {
        format!(
            "log_max_age_days ({log_max_age_days}) must exceed log_retention_days ({log_retention_days})"
        )
    })
}

impl Config {
    #[must_use]
    pub fn invariant(&self) -> Option<String> {
        config_invariant(self.log_max_age_days, self.log_retention_days)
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
    crate::core::compat::home_config(home)
}

fn default_from_home(home: &str, file: &str) -> String {
    format!("{}/{file}", crate::core::compat::state_dir(home))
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

pub const NO_DATABASE_URL: &str =
    "database_url is required: a PostgreSQL URL with the pgvector extension available";

pub fn require_database_url(cfg: Config) -> Result<Config, ConfigError> {
    if cfg.database_url.is_empty() {
        return Err(ConfigError::message(NO_DATABASE_URL));
    }
    Ok(cfg)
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
    let parsed = match crate::core::toml_json::parse(&raw) {
        Ok(parsed) => parsed,
        Err(error) => {
            return Err(ConfigError::message(format!(
                "config file is not valid TOML: {resolved} ({error})"
            )));
        }
    };
    parse_config(&parsed, env, home).and_then(require_database_url)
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
        put("listen_address", Value::String(self.listen_address.clone()));
        put_optional(&mut put, "public_url", self.public_url.as_deref());
        put("listen_port", num(f64::from(self.listen_port)));
        if !self.database_url.is_empty() {
            put("database_url", Value::String(self.database_url.clone()));
        }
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
            "log_retention_days",
            num(f64::from(self.log_retention_days)),
        );
        put("log_max_age_days", num(f64::from(self.log_max_age_days)));
        put(
            "log_level",
            Value::String(self.log_level.as_str().to_owned()),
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
        Value::Object(object.into_iter().collect())
    }

    #[must_use]
    pub fn get(&self, key: &str) -> Option<Value> {
        self.to_json_value().get(key).cloned()
    }
}

fn put_optional(put: &mut impl FnMut(&str, Value), key: &str, value: Option<&str>) {
    if let Some(value) = value {
        put(key, Value::String(value.to_owned()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::compat::env_of;
    use crate::service::config::{
        config_key_count, config_keys, expand_tilde_in, is_loopback_host, is_private_host,
    };

    fn parse(raw: &str) -> Result<Config, ConfigError> {
        let value = match serde_json::from_str::<Value>(raw) {
            Ok(value) => value,
            Err(error) => panic!("{raw} is not JSON: {error}"),
        };
        parse_config(&value, &Env::new(), "/fixture-home")
    }

    #[test]
    fn a_config_without_a_database_url_is_refused() {
        let cfg = parse("{}").unwrap_or_else(|e| panic!("{e}"));
        let e = require_database_url(cfg)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert_eq!(e, NO_DATABASE_URL);
    }

    fn error_of(raw: &str) -> String {
        match parse(raw) {
            Ok(_) => panic!("{raw} should have been refused"),
            Err(error) => error.to_string(),
        }
    }

    #[test]
    fn embeddings_are_off_until_the_driver_is_named() {
        assert_eq!(
            parse("{}").map(|c| c.embedding_driver).ok(),
            Some(EmbeddingDriver::None)
        );
        let cfg = parse(r#"{"embedding_driver":"openai-compatible","embedding_model":"m"}"#)
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(cfg.embedding_driver, EmbeddingDriver::OpenAiCompatible);
        assert!(parse(r#"{"embedding_driver":"none","embedding_model":"m"}"#).is_ok());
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
        let toml = crate::core::toml_json::to_string(&written);
        assert!(
            toml.contains("[[users]]") && toml.contains("[[tokens]]"),
            "{toml}"
        );
        let reread = crate::core::toml_json::parse(&toml).unwrap_or_else(|error| panic!("{error}"));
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
        assert_eq!(config.cache_driver, CacheDriver::None);
        assert_eq!(config.public_url, None);
    }

    #[test]
    fn string_numbers_are_coerced() {
        let config = parse(r#"{"listen_port":"8788","embedding_timeout_ms":"5000"}"#)
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(config.listen_port, 8788);
        assert_eq!(config.embedding_timeout_ms, 5000);
    }

    #[test]
    fn refusal_text_matches_the_recorded_node_text() {
        for (raw, expected) in [
            (
                r#"{"listen_port":3.5,"nope":1}"#,
                "invalid config - listen_port: must be an integer in [1, 65535], got 3.5; <root>: Unrecognized key(s) in object: 'nope'",
            ),
            (
                r#"{"data_dir":""}"#,
                "invalid config - data_dir: String must contain at least 1 character(s)",
            ),
            (
                r#"{"database_url":"sqlite:///tmp/x.sqlite3"}"#,
                "invalid config - database_url: must use postgres protocol",
            ),
            (
                r#"{"database_url":"mysql://user@host/db"}"#,
                "invalid config - database_url: must use postgres protocol",
            ),
            (
                r#"{"log_max_age_days":2}"#,
                "log_max_age_days (2) must exceed log_retention_days (14)",
            ),
        ] {
            assert_eq!(error_of(raw), expected, "{raw}");
        }
    }

    #[test]
    fn embedding_and_public_urls_take_http_or_https_only() {
        for key in ["embedding_base_url", "public_url"] {
            for url in ["file:///etc/passwd", "ftp://x.test/v1", "gopher://x.test"] {
                let msg = error_of(&format!(
                    r#"{{"embedding_driver":"openai-compatible","{key}":"{url}"}}"#
                ));
                assert_eq!(
                    msg,
                    format!("invalid config - {key}: must be an http or https url")
                );
            }
            for url in ["http://127.0.0.1:11434/v1", "https://api.x.test/v1"] {
                let raw = format!(
                    r#"{{"auth_mode":"tokens","embedding_driver":"openai-compatible","{key}":"{url}"}}"#
                );
                assert!(parse(&raw).is_ok(), "{key}");
            }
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
        assert!(parse(r#"{"log_max_age_days":30,"log_retention_days":20}"#).is_ok());
        assert_eq!(
            error_of(r#"{"log_max_age_days":7,"log_retention_days":7}"#),
            "log_max_age_days (7) must exceed log_retention_days (7)"
        );
    }

    #[test]
    fn the_env_chain_supplies_secrets_and_drivers() {
        let env = env_of([
            ("BFM_EMBEDDING_API_KEY", "from-env"),
            ("BFM_DATABASE_URL", "postgres://user@host/db"),
        ]);
        let config = parse_config(
            &serde_json::from_str::<Value>(r#"{"embedding_driver":"openai-compatible"}"#)
                .unwrap_or_else(|error| panic!("{error}")),
            &env,
            "/fixture-home",
        )
        .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(config.embedding_api_key.as_deref(), Some("from-env"));
        assert_eq!(config.database_url, "postgres://user@host/db");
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
}
