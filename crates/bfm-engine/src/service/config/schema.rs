//! The field table: one table owns every key's validator and default.

#[derive(Clone, Copy)]
pub(crate) enum Default {
    None,
    Str(&'static str),
    Int(i64),
}

#[derive(Clone, Copy)]
pub(crate) enum Transform {
    Keep,
    ExpandTilde,
}

#[derive(Clone, Copy)]
pub(crate) enum Validator {
    Str {
        min1: bool,
        transform: Transform,
    },
    Intish {
        min: i64,
        max: i64,
    },
    Url {
        transform: Transform,
    },
    UrlProtocol {
        prefixes: &'static [&'static str],
        message: &'static str,
    },
    Enum(&'static [&'static str]),
    Users,
    Tokens,
}

pub(crate) struct Field {
    pub(crate) key: &'static str,
    pub(crate) default: Default,
    pub(crate) validator: Validator,
}

const LOG_LEVELS: [&str; 3] = ["error", "warn", "info"];
const NONE_MEMORY: [&str; 2] = ["none", "memory"];
const OPENAI_COMPATIBLE_NONE: [&str; 2] = ["openai-compatible", "none"];

const AUTH_MODES: [&str; 2] = ["none", "tokens"];

pub(crate) const FIELDS: [Field; 22] = [
    Field {
        key: "data_dir",
        default: Default::Str("~/.bfm/data"),
        validator: Validator::Str {
            min1: true,
            transform: Transform::ExpandTilde,
        },
    },
    Field {
        key: "listen_address",
        default: Default::Str("127.0.0.1"),
        validator: Validator::Str {
            min1: true,
            transform: Transform::Keep,
        },
    },
    Field {
        key: "public_url",
        default: Default::None,
        validator: Validator::Url {
            transform: Transform::Keep,
        },
    },
    Field {
        key: "listen_port",
        default: Default::Int(8787),
        validator: Validator::Intish { min: 1, max: 65535 },
    },
    Field {
        key: "database_url",
        default: Default::None,
        validator: Validator::UrlProtocol {
            prefixes: &["postgres:", "postgresql:"],
            message: "must use postgres protocol",
        },
    },
    Field {
        key: "cache_driver",
        default: Default::Str("none"),
        validator: Validator::Enum(&NONE_MEMORY),
    },
    Field {
        key: "embedding_driver",
        default: Default::Str("none"),
        validator: Validator::Enum(&OPENAI_COMPATIBLE_NONE),
    },
    Field {
        key: "embedding_base_url",
        default: Default::Str("https://api.openai.com/v1"),
        validator: Validator::Url {
            transform: Transform::Keep,
        },
    },
    Field {
        key: "embedding_api_key",
        default: Default::None,
        validator: Validator::Str {
            min1: true,
            transform: Transform::Keep,
        },
    },
    Field {
        key: "embedding_model",
        default: Default::Str("text-embedding-3-small"),
        validator: Validator::Str {
            min1: true,
            transform: Transform::Keep,
        },
    },
    Field {
        key: "embedding_dimensions",
        default: Default::None,
        validator: Validator::Intish { min: 1, max: 32768 },
    },
    Field {
        key: "embedding_timeout_ms",
        default: Default::Int(30000),
        validator: Validator::Intish {
            min: 1000,
            max: 600000,
        },
    },
    Field {
        key: "vector_max_dimensions",
        default: Default::Int(4096),
        validator: Validator::Intish { min: 1, max: 16000 },
    },
    Field {
        key: "log_retention_days",
        default: Default::Int(14),
        validator: Validator::Intish { min: 0, max: 3650 },
    },
    Field {
        key: "log_max_age_days",
        default: Default::Int(90),
        validator: Validator::Intish { min: 1, max: 3650 },
    },
    Field {
        key: "log_level",
        default: Default::Str("info"),
        validator: Validator::Enum(&LOG_LEVELS),
    },
    Field {
        key: "pg_pool_max",
        default: Default::Int(10),
        validator: Validator::Intish { min: 4, max: 1000 },
    },
    Field {
        key: "http_max_connections",
        default: Default::Int(64),
        validator: Validator::Intish { min: 1, max: 65535 },
    },
    Field {
        key: "projection_memory_mb",
        default: Default::Int(4096),
        validator: Validator::Intish {
            min: 1,
            max: 1_048_576,
        },
    },
    Field {
        key: "auth_mode",
        default: Default::Str("none"),
        validator: Validator::Enum(&AUTH_MODES),
    },
    Field {
        key: "users",
        default: Default::None,
        validator: Validator::Users,
    },
    Field {
        key: "tokens",
        default: Default::None,
        validator: Validator::Tokens,
    },
];

#[must_use]
pub fn config_key_count() -> usize {
    config_fields().count()
}

pub(crate) fn config_fields() -> impl Iterator<Item = &'static Field> {
    FIELDS.iter()
}

#[must_use]
pub fn config_keys() -> Vec<&'static str> {
    config_keys_of(&FIELDS)
}

pub(crate) fn config_keys_of(fields: &[Field]) -> Vec<&'static str> {
    fields.iter().map(|field| field.key).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_keys_are_unique_and_every_default_passes_its_own_validator() {
        let mut keys = std::collections::HashSet::new();
        for field in &FIELDS {
            assert!(keys.insert(field.key), "{} is defined twice", field.key);
            if let Some(value) = crate::service::config::validate::default_value(field) {
                let mut issues = Vec::new();
                let out = crate::service::config::validate::validate(
                    &mut vec![field.key.to_owned()],
                    field.validator,
                    &value,
                    &mut issues,
                );
                assert!(
                    out.is_some() && issues.is_empty(),
                    "{}: {issues:?}",
                    field.key
                );
            }
        }
    }
}
