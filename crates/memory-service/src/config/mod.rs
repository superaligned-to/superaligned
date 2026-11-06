//! The configuration surface: schema, env chains, discovery and the loader.
//!
//! Ported from `apps/server/src/config.ts` and the config-path discovery in
//! `apps/server/src/cli/main.ts`. Configuration compatibility is a fixture, not
//! an interpretation.
//!
//! What is reproduced verbatim, because Node is the oracle and
//! `fixtures/config/config-cases.json` records it:
//!
//! - the 66-key schema with the same defaults, the same transforms (`~`
//!   expansion, `publicUrl` trailing-slash stripping) and the same refusal
//!   text, including zod's wording (`Expected string, received number`, `String
//!   must contain at least 1 character(s)`, `Invalid enum value. Expected 'a' |
//!   'b', received 'x'`, `Unrecognized key(s) in object: 'a'`, `Invalid input`,
//!   `Invalid url`, `Required`);
//! - the issue order: fields in schema order, each object's unrecognized-keys
//!   issue last, the whole set joined with `"; "` behind `invalid config - `;
//! - the secret overrides (`MEMORY_*`) and the driver overrides
//!   (`storageDriver`, `cacheDriver`);
//! - the home defaults under `.memory`;
//! - `loadConfigFile`'s order — not found, then the 0600 permission check, then
//!   JSON parse, then `parseConfig` — and its messages;
//! - `readConfigPath`: `--config` bypasses discovery entirely (a missing value
//!   refuses, a value that looks like a flag refuses), then the working
//!   directory's `memory.json`, then the home's.
//!
//! The one deliberate divergence: the parenthesised detail of `config file is
//! not valid JSON: <path> (<detail>)` is the JSON engine's own text, and it
//! differs (`serde_json` says `expected value at line 1 column 1` where V8 says
//! `Expected property name or '}' in JSON at position 1`). The fixture records
//! the Node text for evidence, marks it as engine detail, and the lane asserts
//! the prefix and a non-empty detail. Same class as the store port's raw-OS
//! text.
//!
//! Date arithmetic, `Intl` and `statSync` have no counterpart here: `dataDir`
//! is checked with `std::fs::metadata` (a stat error reads as "nothing to
//! judge", exactly as `safeStat`'s `undefined` does).
//!
//! **Module tree:** this file is the seam everything else imports — the secret
//! chain, `~` expansion, `ConfigError`, and the public re-exports. `schema` is
//! the one field table (key, type, validator, mutability, default) plus the
//! registries derived from it; `validate` is the shared validator both the
//! config file and the settings patch path use; `parse` is the reader, the
//! loader, the discovery chains, the host predicates and the cross-key
//! invariant. The split is the 1500-line ceiling's, and it keeps the table (one
//! file) away from the code that walks it (the others).

use crate::env_compat::{Env, env_value};

/// One secret-bearing key: the config field and its environment name.
pub struct SecretEnv {
    pub key: &'static str,
    pub name: &'static str,
}

/// Every one of these names can override the file.
pub const SECRET_ENV: [SecretEnv; 7] = [
    SecretEnv {
        key: "embeddingApiKey",
        name: "MEMORY_EMBEDDING_API_KEY",
    },
    SecretEnv {
        key: "llmApiKey",
        name: "MEMORY_LLM_API_KEY",
    },
    SecretEnv {
        key: "decisionApiKey",
        name: "MEMORY_DECISION_API_KEY",
    },
    SecretEnv {
        key: "telegramBotToken",
        name: "MEMORY_TELEGRAM_BOT_TOKEN",
    },
    SecretEnv {
        key: "tokenStorePath",
        name: "MEMORY_TOKEN_STORE",
    },
    SecretEnv {
        key: "databaseUrl",
        name: "MEMORY_DATABASE_URL",
    },
    SecretEnv {
        key: "redisUrl",
        name: "MEMORY_REDIS_URL",
    },
];

/// One secret from its environment name. `init-plan.ts` asks the same question
/// to decide whether quick setup can skip a prompt, so it lives here rather
/// than inline.
#[must_use]
pub fn secret_env_value(env: &Env, key: &str) -> Option<String> {
    let entry = SECRET_ENV.iter().find(|entry| entry.key == key)?;
    env_value(env, entry.name)
}

/// The home directory `os.homedir()` answers with on this machine. Node falls
/// back to `getpwuid`; this port reads `HOME` and documents the difference
/// (nothing in the tested surface reaches the fallback).
#[must_use]
pub fn default_home() -> String {
    std::env::var("HOME").unwrap_or_else(|_| "/".to_owned())
}

/// `path.join(home, rest)` for the shapes `expandTilde` builds: empty and `.`
/// segments drop, `..` pops.
pub(crate) fn join_path(base: &str, rest: &str) -> String {
    let mut parts: Vec<&str> = base.split('/').filter(|part| !part.is_empty()).collect();
    for part in rest.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    if base.starts_with('/') {
        format!("/{}", parts.join("/"))
    } else {
        parts.join("/")
    }
}

/// `~` and `~/…` against an explicit home (the test seam).
#[must_use]
pub fn expand_tilde_in(input: &str, home: &str) -> String {
    if input == "~" {
        return home.to_owned();
    }
    if let Some(rest) = input.strip_prefix("~/") {
        return join_path(home, rest);
    }
    input.to_owned()
}

/// `~` and `~/…` against the real home, as `os.homedir()` answers it.
#[must_use]
pub fn expand_tilde(input: &str) -> String {
    expand_tilde_in(input, &default_home())
}

/// A `ConfigError`: the same shape Node throws, message-only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError {
    message: String,
}

impl ConfigError {
    #[must_use]
    pub fn message(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }

    #[must_use]
    pub fn text(&self) -> &str {
        &self.message
    }
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for ConfigError {}

// ---------------------------------------------------------------------------

mod parse;
pub(crate) mod schema;
pub(crate) mod validate;

pub use parse::{
    CacheDriver, Config, DecisionProvider, EmbeddingDriver, LlmProvider, LogLevel, NamespacePolicy,
    StorageDriver, config_invariant, home_config_path, is_loopback_host, is_private_host,
    load_config_file, parse_config, read_config_path,
};
pub use schema::{SchemaField, config_key_count, config_keys, schema_shape};
