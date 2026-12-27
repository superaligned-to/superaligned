#[derive(Clone, Copy)]
pub(crate) enum Default {
    None,
    Str(&'static str),
    Int(i64),
}

#[derive(Clone, Copy)]
pub(crate) enum Validator {
    Str,
    Intish {
        min: i64,
        max: i64,
    },
    Url,
    UrlProtocol {
        prefixes: &'static [&'static str],
        message: &'static str,
    },
    Enum(&'static [&'static str]),
    Users,
    Tokens,
    Embeddings,
    Learning,
    Telemetry,
}

pub(crate) struct Field {
    pub(crate) key: &'static str,
    pub(crate) default: Default,
    pub(crate) validator: Validator,
}

const LOG_LEVELS: [&str; 3] = ["error", "warn", "info"];

const AUTH_MODES: [&str; 2] = ["none", "tokens"];

pub(crate) const FIELDS: [Field; 16] = [
    Field {
        key: "listen_address",
        default: Default::Str("127.0.0.1"),
        validator: Validator::Str,
    },
    Field {
        key: "public_url",
        default: Default::None,
        validator: Validator::Url,
    },
    Field {
        key: "allowed_hosts",
        default: Default::None,
        validator: Validator::Str,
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
        key: "vector_memory_mb",
        default: Default::Int(512),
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
    Field {
        key: "embeddings",
        default: Default::None,
        validator: Validator::Embeddings,
    },
    Field {
        key: "learning",
        default: Default::None,
        validator: Validator::Learning,
    },
    Field {
        key: "telemetry",
        default: Default::None,
        validator: Validator::Telemetry,
    },
];

pub(crate) fn config_fields() -> impl Iterator<Item = &'static Field> {
    FIELDS.iter()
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
