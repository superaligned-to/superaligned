use std::path::Path;

use crate::core::json::num;
use serde_json::{Map, Value};

use super::auth::{tokens_json, tokens_of, unowned_token, users_json, users_of};
use super::env::{ENV_KEYS, trimmed};
use super::features::{
    EMBEDDINGS_API_KEY_ENV, EmbeddingsConfig, LearningConfig, TelemetryConfig, apply_telemetry_env,
    embeddings_json, embeddings_of, learning_json, learning_of, telemetry_json, telemetry_of,
};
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

enum_field!(LogLevel, Error => "error", Warn => "warn", Info => "info");
enum_field!(AuthMode, None => "none", Tokens => "tokens");

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub listen_address: String,
    pub public_url: Option<String>,
    pub allowed_hosts: Option<String>,
    pub listen_port: u32,
    pub log_level: LogLevel,
    pub database_url: String,
    pub auth_mode: AuthMode,
    pub users: Vec<User>,
    pub tokens: Vec<Token>,
    pub pg_pool_max: u32,
    pub http_max_connections: u32,
    pub projection_memory_mb: u32,
    pub vector_memory_mb: u32,
    pub embeddings: EmbeddingsConfig,
    pub learning: LearningConfig,
    pub telemetry: TelemetryConfig,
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

impl Config {
    fn from_object(object: &Map<String, Value>) -> Self {
        let enum_of = |key: &str| -> &str {
            match field(object, key) {
                Value::String(value) => value.as_str(),
                _ => "",
            }
        };
        Self {
            listen_address: string_of(object, "listen_address"),
            public_url: optional_string_of(object, "public_url"),
            allowed_hosts: optional_string_of(object, "allowed_hosts"),
            listen_port: number_of(object, "listen_port"),
            log_level: LogLevel::parse(enum_of("log_level")).unwrap_or(LogLevel::Info),
            database_url: string_of(object, "database_url"),
            auth_mode: AuthMode::parse(enum_of("auth_mode")).unwrap_or(AuthMode::None),
            users: users_of(object),
            tokens: tokens_of(object),
            pg_pool_max: number_of(object, "pg_pool_max"),
            http_max_connections: number_of(object, "http_max_connections"),
            projection_memory_mb: number_of(object, "projection_memory_mb"),
            vector_memory_mb: number_of(object, "vector_memory_mb"),
            embeddings: embeddings_of(object),
            learning: learning_of(object),
            telemetry: telemetry_of(object),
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
    matches!(dotted_quad(&host), Some(parts) if parts[0] == 127)
}

impl Config {
    #[must_use]
    pub fn invariant(&self) -> Option<String> {
        unowned_token(&self.users, &self.tokens)
        .or_else(|| {
            let ignored = self.auth_mode == AuthMode::None
                && !(self.users.is_empty() && self.tokens.is_empty());
            ignored.then(|| {
                "accounts are declared (users, tokens or SUPERALIGNED_ADMIN_TOKEN), but auth_mode \"none\" would admit every caller without them: set auth_mode = \"tokens\" (SUPERALIGNED_AUTH_MODE=tokens) or remove them".to_owned()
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
                "public_url names {host}, which is not a loopback host, and auth_mode \"none\" admits every caller with every scope: set auth_mode = \"tokens\" (SUPERALIGNED_AUTH_MODE=tokens) and declare an administrator, or remove public_url"
            ))
        })
        .or_else(|| {
            let host = self
                .allowed_hosts
                .as_deref()
                .filter(|_| self.auth_mode == AuthMode::None)?
                .split(',')
                .map(str::trim)
                .filter(|h| !h.is_empty())
                .find(|h| !is_loopback_host(h))?;
            Some(format!(
                "allowed_hosts names {host}, which is not a loopback host, and auth_mode \"none\" admits every caller with every scope: set auth_mode = \"tokens\" (SUPERALIGNED_AUTH_MODE=tokens) and declare an administrator, or remove allowed_hosts"
            ))
        })
        .or_else(|| {
            if !self.embeddings.enabled {
                return None;
            }
            if self.embeddings.mode == super::features::EmbeddingMode::Off {
                return Some(
                    "embeddings.enabled is true but embeddings.mode is \"off\": set embeddings.mode = \"ollama\" or \"openai\""
                        .to_owned(),
                );
            }
            if self.embeddings.effective_model().is_empty() {
                return Some(
                    "embeddings.enabled is true but embeddings.model is not set".to_owned(),
                );
            }
            None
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
    let path = crate::core::compat::home_config(home);
    let legacy = crate::core::compat::legacy_home_config(home);
    if !Path::new(&path).exists() && Path::new(&legacy).exists() {
        let _ = std::fs::rename(&legacy, &path);
    }
    path
}

pub fn read_config_path(argv: &[String], cwd: &str, home: &str) -> Result<String, ConfigError> {
    let mut explicit: Option<String> = None;
    let mut i = 0;
    while i < argv.len() {
        let arg = argv[i].as_str();
        if arg == "--config" {
            match argv.get(i + 1) {
                Some(value) if !value.is_empty() && !value.starts_with("--") => {
                    explicit = Some(value.clone());
                    i += 2;
                    continue;
                }
                _ => return Err(ConfigError::message("--config requires a path")),
            }
        }
        if let Some(value) = arg.strip_prefix("--config=") {
            if value.is_empty() {
                return Err(ConfigError::message("--config requires a path"));
            }
            explicit = Some(value.to_owned());
        }
        i += 1;
    }
    if let Some(path) = explicit {
        return Ok(path);
    }
    if Path::new(&join_path(cwd, "config.toml")).exists() {
        return Ok("config.toml".to_owned());
    }
    Ok(home_config_path(home))
}

pub const NO_DATABASE_URL: &str = "database_url is required: a PostgreSQL URL";

pub fn require_database_url(cfg: Config) -> Result<Config, ConfigError> {
    if cfg.database_url.is_empty() {
        return Err(ConfigError::message(NO_DATABASE_URL));
    }
    Ok(cfg)
}

pub fn load_config_file(
    config_path: &str,
    env: &Env,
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
    parse_config(&parsed, env).and_then(require_database_url)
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

pub fn parse_config(raw: &Value, env: &Env) -> Result<Config, ConfigError> {
    let Value::Object(input) = raw else {
        return Err(ConfigError::message("config must be a TOML table"));
    };
    let mut merged = input.clone();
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

    let mut config = Config::from_object(&validated);
    if let Some(env_key) = crate::core::compat::env_value(env, EMBEDDINGS_API_KEY_ENV)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
    {
        config.embeddings.api_key = Some(env_key);
    }
    if let Err(err) = apply_telemetry_env(&mut config.telemetry, env) {
        return Err(ConfigError::message(err));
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
        put("listen_address", Value::String(self.listen_address.clone()));
        put_optional(&mut put, "public_url", self.public_url.as_deref());
        put_optional(&mut put, "allowed_hosts", self.allowed_hosts.as_deref());
        put("listen_port", num(f64::from(self.listen_port)));
        if !self.database_url.is_empty() {
            put("database_url", Value::String(self.database_url.clone()));
        }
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
        put("vector_memory_mb", num(f64::from(self.vector_memory_mb)));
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
        if !self.embeddings.is_default() {
            put("embeddings", embeddings_json(&self.embeddings));
        }
        if !self.learning.is_default() {
            put("learning", learning_json(&self.learning));
        }
        if !self.telemetry.is_default() {
            put("telemetry", telemetry_json(&self.telemetry));
        }
        Value::Object(object.into_iter().collect())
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
    use crate::service::config::{expand_tilde_in, is_loopback_host};

    fn parse(raw: &str) -> Result<Config, ConfigError> {
        let value = match serde_json::from_str::<Value>(raw) {
            Ok(value) => value,
            Err(error) => panic!("{raw} is not JSON: {error}"),
        };
        parse_config(&value, &Env::new())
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
        assert_eq!(parse_config(&reread, &Env::new()).as_ref(), Ok(&cfg));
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
                "accounts are declared (users, tokens or SUPERALIGNED_ADMIN_TOKEN), but auth_mode \"none\""
            ),
            "{}",
            error_of(unused)
        );
        let open = error_of(r#"{"public_url":"https://superaligned.example.com"}"#);
        assert!(
            open.starts_with(
                "public_url names superaligned.example.com, which is not a loopback host"
            ),
            "{open}"
        );
        for kept in [
            r#"{"public_url":"http://127.0.0.1:8787"}"#,
            r#"{"public_url":"http://localhost:8787"}"#,
            r#"{"public_url":"http://[::1]:8787"}"#,
            r#"{"public_url":"https://superaligned.example.com","auth_mode":"tokens"}"#,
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
    fn string_numbers_are_coerced() {
        let config = parse(r#"{"listen_port":"8788","pg_pool_max":"20"}"#)
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(config.listen_port, 8788);
        assert_eq!(config.pg_pool_max, 20);
    }

    #[test]
    fn refusal_text_matches_the_recorded_node_text() {
        for (raw, expected) in [
            (
                r#"{"listen_port":3.5,"nope":1}"#,
                "invalid config - listen_port: must be an integer in [1, 65535], got 3.5; <root>: Unrecognized key(s) in object: 'nope'",
            ),
            (
                r#"{"listen_address":""}"#,
                "invalid config - listen_address: String must contain at least 1 character(s)",
            ),
            (
                r#"{"database_url":"sqlite:///tmp/x.sqlite3"}"#,
                "invalid config - database_url: must use postgres protocol",
            ),
            (
                r#"{"database_url":"mysql://user@host/db"}"#,
                "invalid config - database_url: must use postgres protocol",
            ),
        ] {
            assert_eq!(error_of(raw), expected, "{raw}");
        }
    }

    #[test]
    fn public_url_takes_http_or_https_only() {
        for url in ["file:///etc/passwd", "ftp://x.test/v1", "gopher://x.test"] {
            let msg = error_of(&format!(r#"{{"public_url":"{url}"}}"#));
            assert_eq!(
                msg,
                "invalid config - public_url: must be an http or https url"
            );
        }
        for url in ["http://127.0.0.1:11434/v1", "https://api.x.test/v1"] {
            let raw = format!(r#"{{"auth_mode":"tokens","public_url":"{url}"}}"#);
            assert!(parse(&raw).is_ok(), "{url}");
        }
    }

    #[test]
    fn a_non_object_is_refused_with_the_same_sentence() {
        assert_eq!(error_of("null"), "config must be a TOML table");
        assert_eq!(error_of("[]"), "config must be a TOML table");
        assert_eq!(error_of("\"config\""), "config must be a TOML table");
    }

    #[test]
    fn the_env_chain_supplies_database_url() {
        let env = env_of([("SUPERALIGNED_DATABASE_URL", "postgres://user@host/db")]);
        let config = parse_config(
            &serde_json::from_str::<Value>("{}").unwrap_or_else(|error| panic!("{error}")),
            &env,
        )
        .unwrap_or_else(|error| panic!("{error}"));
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
        let env = env_of([("SUPERALIGNED_LOG_LEVEL", "warn")]);
        let cfg = parse_config(
            &serde_json::from_str::<Value>("{}").unwrap_or_else(|e| panic!("{e}")),
            &env,
        )
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(cfg.log_level, LogLevel::Warn);
        let env = env_of([("SUPERALIGNED_LOG_LEVEL", "debug")]);
        let res = parse_config(
            &serde_json::from_str::<Value>("{}").unwrap_or_else(|e| panic!("{e}")),
            &env,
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
    }

    #[test]
    fn a_config_in_the_working_directory_is_found_by_its_name() {
        let dir = std::env::temp_dir().join(format!("superaligned-cwd-{}", std::process::id()));
        assert!(std::fs::create_dir_all(&dir).is_ok());
        let cwd = dir.to_string_lossy().into_owned();
        let found = |a: &[String]| read_config_path(a, &cwd, "/no-home").unwrap_or_default();
        assert_eq!(found(&[]), "/no-home/.superaligned/config.toml");
        assert_eq!(
            found(&["--config".to_owned(), "/custom/a.toml".to_owned()]),
            "/custom/a.toml"
        );
        assert_eq!(
            found(&["--config=/custom/b.toml".to_owned()]),
            "/custom/b.toml"
        );
        assert!(read_config_path(&["--config".to_owned()], &cwd, "/no-home").is_err());
        assert!(read_config_path(&["--config=".to_owned()], &cwd, "/no-home").is_err());
        assert!(std::fs::write(dir.join("config.toml"), "").is_ok());
        assert_eq!(found(&[]), "config.toml");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_legacy_home_config_is_renamed_once_and_never_overwrites_config_toml() {
        let home = std::env::temp_dir().join(format!("superaligned-home-{}", std::process::id()));
        let state = home.join(".superaligned");
        assert!(std::fs::create_dir_all(&state).is_ok());
        let home_s = home.to_string_lossy().into_owned();
        assert!(std::fs::write(state.join("bfm.toml"), "database_url = \"legacy\"").is_ok());

        let path = home_config_path(&home_s);
        assert_eq!(path, format!("{home_s}/.superaligned/config.toml"));
        assert_eq!(
            std::fs::read_to_string(&path).unwrap_or_default(),
            "database_url = \"legacy\""
        );
        assert!(!state.join("bfm.toml").exists());

        assert!(std::fs::write(state.join("bfm.toml"), "stale").is_ok());
        assert_eq!(home_config_path(&home_s), path);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap_or_default(),
            "database_url = \"legacy\""
        );
        assert!(state.join("bfm.toml").exists());
        let _ = std::fs::remove_dir_all(&home);
    }
}
