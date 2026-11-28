//! The field table: one table owns every key's type, validator, mutability and
//! default, and both the config file and the runtime settings store read it.

#[derive(Clone, Copy)]
pub(crate) enum Default {
    None,
    Str(&'static str),
    Bool(bool),
    Int(i64),
    EmptyList,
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
    Model,
    Boolish,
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
    Profiles,
    StrictBool,
    TrimmedStr {
        min: usize,
        max: usize,
    },
    BoundedStrList {
        item_min: usize,
        item_max: usize,
        list_max: usize,
        trim: bool,
    },
    SignalWords,
    Users,
    Tokens,
}

#[derive(Clone, Copy)]
pub(crate) enum Mutability {
    Mutable { settings: u16 },
    ReadOnly { registry: u16 },
    Secret { registry: u16 },
    WritableSecret { settings: u16, registry: u16 },
}

impl Mutability {
    const fn settings_order(self) -> Option<u16> {
        match self {
            Mutability::Mutable { settings } | Mutability::WritableSecret { settings, .. } => {
                Some(settings)
            }
            Mutability::ReadOnly { .. } | Mutability::Secret { .. } => None,
        }
    }

    const fn registry_order(self) -> Option<u16> {
        match self {
            Mutability::ReadOnly { registry }
            | Mutability::Secret { registry }
            | Mutability::WritableSecret { registry, .. } => Some(registry),
            Mutability::Mutable { .. } => None,
        }
    }

    pub(crate) const fn is_secret(self) -> bool {
        matches!(
            self,
            Mutability::Secret { .. } | Mutability::WritableSecret { .. }
        )
    }

    const fn is_writable_secret(self) -> bool {
        matches!(self, Mutability::WritableSecret { .. })
    }

    const fn is_read_only(self) -> bool {
        matches!(self, Mutability::ReadOnly { .. })
    }
}

pub(crate) struct Field {
    pub(crate) key: &'static str,
    pub(crate) default: Default,
    pub(crate) validator: Validator,
    pub(crate) mutability: Mutability,
}

pub(crate) const EXTRACTION_INSTRUCTION_MAX: usize = 8000;
pub(crate) const NEVER_STORE_MAX: usize = 64;
pub(crate) const NEVER_STORE_PATTERN_MAX: usize = 256;

const STORAGE_DRIVERS: [&str; 2] = ["postgres", "postgres-embedded"];
const LOG_LEVELS: [&str; 3] = ["error", "warn", "info"];
const NONE_MEMORY: [&str; 2] = ["none", "memory"];
const OPENAI_COMPATIBLE_NONE: [&str; 2] = ["openai-compatible", "none"];
const BACKUP_DRIVERS: [&str; 2] = ["none", "filesystem"];
const LLM_PROVIDERS: [&str; 6] = ["openai", "claude-code", "codex", "opencode", "agy", "pi"];

const AUTH_MODES: [&str; 2] = ["none", "tokens"];

pub(crate) const FIELDS: [Field; 54] = [
    Field {
        key: "data_dir",
        mutability: Mutability::ReadOnly { registry: 2 },
        default: Default::Str("~/.bfm/data"),
        validator: Validator::Str {
            min1: true,
            transform: Transform::ExpandTilde,
        },
    },
    Field {
        key: "default_ontology",
        mutability: Mutability::ReadOnly { registry: 31 },
        default: Default::Str("default"),
        validator: Validator::Str {
            min1: true,
            transform: Transform::Keep,
        },
    },
    Field {
        key: "profiles",
        mutability: Mutability::Mutable { settings: 0 },
        default: Default::EmptyList,
        validator: Validator::Profiles,
    },
    Field {
        key: "listen_address",
        mutability: Mutability::ReadOnly { registry: 3 },
        default: Default::Str("127.0.0.1"),
        validator: Validator::Str {
            min1: true,
            transform: Transform::Keep,
        },
    },
    Field {
        key: "public_url",
        mutability: Mutability::ReadOnly { registry: 5 },
        default: Default::None,
        validator: Validator::Url {
            transform: Transform::Keep,
        },
    },
    Field {
        key: "listen_port",
        mutability: Mutability::ReadOnly { registry: 4 },
        default: Default::Int(8787),
        validator: Validator::Intish { min: 1, max: 65535 },
    },
    // Unset means listen_port + 1, so the ACLP callback endpoint follows a moved
    // HTTP port without a second edit.
    Field {
        key: "aclp_listen_port",
        mutability: Mutability::ReadOnly { registry: 14 },
        default: Default::None,
        validator: Validator::Intish { min: 1, max: 65535 },
    },
    Field {
        key: "storage_driver",
        mutability: Mutability::ReadOnly { registry: 0 },
        default: Default::Str("postgres-embedded"),
        validator: Validator::Enum(&STORAGE_DRIVERS),
    },
    Field {
        key: "database_url",
        mutability: Mutability::Secret { registry: 2 },
        default: Default::None,
        validator: Validator::UrlProtocol {
            prefixes: &["postgres:", "postgresql:"],
            message: "must use postgres protocol",
        },
    },
    Field {
        key: "cache_driver",
        mutability: Mutability::ReadOnly { registry: 1 },
        default: Default::Str("none"),
        validator: Validator::Enum(&NONE_MEMORY),
    },
    Field {
        key: "embedding_driver",
        mutability: Mutability::ReadOnly { registry: 6 },
        default: Default::Str("openai-compatible"),
        validator: Validator::Enum(&OPENAI_COMPATIBLE_NONE),
    },
    Field {
        key: "embedding_base_url",
        mutability: Mutability::ReadOnly { registry: 7 },
        default: Default::Str("https://api.openai.com/v1"),
        validator: Validator::Url {
            transform: Transform::Keep,
        },
    },
    Field {
        key: "embedding_api_key",
        mutability: Mutability::WritableSecret {
            settings: 23,
            registry: 0,
        },
        default: Default::None,
        validator: Validator::Str {
            min1: true,
            transform: Transform::Keep,
        },
    },
    Field {
        key: "embedding_model",
        mutability: Mutability::ReadOnly { registry: 8 },
        default: Default::Str("text-embedding-3-small"),
        validator: Validator::Str {
            min1: true,
            transform: Transform::Keep,
        },
    },
    Field {
        key: "embedding_dimensions",
        mutability: Mutability::ReadOnly { registry: 9 },
        default: Default::None,
        validator: Validator::Intish { min: 1, max: 32768 },
    },
    Field {
        key: "embedding_timeout_ms",
        mutability: Mutability::ReadOnly { registry: 10 },
        default: Default::Int(30000),
        validator: Validator::Intish {
            min: 1000,
            max: 600000,
        },
    },
    Field {
        key: "vector_max_dimensions",
        mutability: Mutability::ReadOnly { registry: 36 },
        default: Default::Int(4096),
        validator: Validator::Intish { min: 1, max: 16000 },
    },
    Field {
        key: "llm_provider",
        mutability: Mutability::ReadOnly { registry: 32 },
        default: Default::Str("openai"),
        validator: Validator::Enum(&LLM_PROVIDERS),
    },
    Field {
        key: "llm_command",
        mutability: Mutability::ReadOnly { registry: 33 },
        default: Default::None,
        validator: Validator::Str {
            min1: true,
            transform: Transform::ExpandTilde,
        },
    },
    Field {
        key: "llm_base_url",
        mutability: Mutability::Mutable { settings: 2 },
        default: Default::Str("https://api.openai.com/v1"),
        validator: Validator::Url {
            transform: Transform::Keep,
        },
    },
    Field {
        key: "llm_api_key",
        mutability: Mutability::WritableSecret {
            settings: 22,
            registry: 1,
        },
        default: Default::None,
        validator: Validator::Str {
            min1: true,
            transform: Transform::Keep,
        },
    },
    Field {
        key: "llm_concurrency",
        mutability: Mutability::ReadOnly { registry: 11 },
        default: Default::Int(2),
        validator: Validator::Intish { min: 1, max: 32 },
    },
    Field {
        key: "llm_timeout_ms",
        mutability: Mutability::ReadOnly { registry: 12 },
        default: Default::Int(120000),
        validator: Validator::Intish {
            min: 1000,
            max: 600000,
        },
    },
    Field {
        key: "model_fast",
        mutability: Mutability::Mutable { settings: 3 },
        default: Default::Str("gpt-5.5"),
        validator: Validator::Model,
    },
    Field {
        key: "model_deep",
        mutability: Mutability::Mutable { settings: 4 },
        default: Default::Str("gpt-5.6-sol"),
        validator: Validator::Model,
    },
    Field {
        key: "extraction_model",
        mutability: Mutability::Mutable { settings: 35 },
        default: Default::None,
        validator: Validator::Model,
    },
    Field {
        key: "judge_model",
        mutability: Mutability::Mutable { settings: 36 },
        default: Default::None,
        validator: Validator::Model,
    },
    Field {
        key: "never_store_patterns_path",
        mutability: Mutability::ReadOnly { registry: 13 },
        default: Default::None,
        validator: Validator::Str {
            min1: true,
            transform: Transform::ExpandTilde,
        },
    },
    Field {
        key: "ingest_log_retention_days",
        mutability: Mutability::Mutable { settings: 20 },
        default: Default::Int(14),
        validator: Validator::Intish { min: 0, max: 3650 },
    },
    Field {
        key: "ingest_log_max_age_days",
        mutability: Mutability::Mutable { settings: 21 },
        default: Default::Int(90),
        validator: Validator::Intish { min: 1, max: 3650 },
    },
    Field {
        key: "ingest_queue_max_depth",
        mutability: Mutability::ReadOnly { registry: 22 },
        default: Default::Int(10_000),
        validator: Validator::Intish {
            min: 1,
            max: 10_000_000,
        },
    },
    Field {
        key: "ingest_max_batch",
        mutability: Mutability::ReadOnly { registry: 23 },
        default: Default::Int(500),
        validator: Validator::Intish {
            min: 1,
            max: 10_000,
        },
    },
    Field {
        key: "ingest_max_body_bytes",
        mutability: Mutability::ReadOnly { registry: 24 },
        default: Default::Int(8_388_608),
        validator: Validator::Intish {
            min: 1_024,
            max: 268_435_456,
        },
    },
    Field {
        key: "ingest_stream_idle_secs",
        mutability: Mutability::ReadOnly { registry: 25 },
        default: Default::Int(60),
        validator: Validator::Intish { min: 1, max: 3_600 },
    },
    Field {
        key: "ingest_stream_max_items",
        mutability: Mutability::ReadOnly { registry: 26 },
        default: Default::Int(1_000_000),
        validator: Validator::Intish {
            min: 1,
            max: 100_000_000,
        },
    },
    Field {
        key: "log_level",
        mutability: Mutability::ReadOnly { registry: 29 },
        default: Default::Str("info"),
        validator: Validator::Enum(&LOG_LEVELS),
    },
    Field {
        key: "backup_driver",
        mutability: Mutability::ReadOnly { registry: 15 },
        default: Default::Str("none"),
        validator: Validator::Enum(&BACKUP_DRIVERS),
    },
    Field {
        key: "backup_dir",
        mutability: Mutability::ReadOnly { registry: 16 },
        default: Default::None,
        validator: Validator::Str {
            min1: true,
            transform: Transform::ExpandTilde,
        },
    },
    Field {
        key: "backup_time_of_day",
        mutability: Mutability::ReadOnly { registry: 17 },
        default: Default::Str("03:30"),
        validator: Validator::Str {
            min1: true,
            transform: Transform::Keep,
        },
    },
    Field {
        key: "backup_keep_daily",
        mutability: Mutability::ReadOnly { registry: 18 },
        default: Default::Int(7),
        validator: Validator::Intish { min: 1, max: 365 },
    },
    Field {
        key: "backup_keep_weekly",
        mutability: Mutability::ReadOnly { registry: 19 },
        default: Default::Int(4),
        validator: Validator::Intish { min: 0, max: 520 },
    },
    Field {
        key: "backup_pg_dump",
        mutability: Mutability::ReadOnly { registry: 20 },
        default: Default::Bool(false),
        validator: Validator::Boolish,
    },
    Field {
        key: "backup_ingest_log_archive_days",
        mutability: Mutability::ReadOnly { registry: 21 },
        default: Default::Int(365),
        validator: Validator::Intish { min: 1, max: 36500 },
    },
    Field {
        key: "pg_pool_max",
        mutability: Mutability::ReadOnly { registry: 27 },
        default: Default::Int(10),
        validator: Validator::Intish { min: 4, max: 1000 },
    },
    Field {
        key: "http_max_connections",
        mutability: Mutability::ReadOnly { registry: 28 },
        default: Default::Int(64),
        validator: Validator::Intish { min: 1, max: 65535 },
    },
    Field {
        key: "projection_memory_mb",
        mutability: Mutability::ReadOnly { registry: 34 },
        default: Default::Int(4096),
        validator: Validator::Intish {
            min: 1,
            max: 1_048_576,
        },
    },
    Field {
        key: "auth_mode",
        mutability: Mutability::ReadOnly { registry: 30 },
        default: Default::Str("none"),
        validator: Validator::Enum(&AUTH_MODES),
    },
    Field {
        key: "users",
        mutability: Mutability::ReadOnly { registry: 35 },
        default: Default::None,
        validator: Validator::Users,
    },
    Field {
        key: "tokens",
        mutability: Mutability::Secret { registry: 3 },
        default: Default::None,
        validator: Validator::Tokens,
    },
    Field {
        key: "signal_words",
        default: Default::None,
        validator: Validator::SignalWords,
        mutability: Mutability::Mutable { settings: 26 },
    },
    Field {
        key: "extraction_instruction",
        default: Default::None,
        validator: Validator::TrimmedStr {
            min: 1,
            max: EXTRACTION_INSTRUCTION_MAX,
        },
        mutability: Mutability::Mutable { settings: 27 },
    },
    Field {
        key: "judge_enabled",
        default: Default::Bool(true),
        validator: Validator::StrictBool,
        mutability: Mutability::Mutable { settings: 28 },
    },
    Field {
        key: "corrections_enabled",
        default: Default::Bool(true),
        validator: Validator::StrictBool,
        mutability: Mutability::Mutable { settings: 29 },
    },
    Field {
        key: "never_store_patterns",
        default: Default::EmptyList,
        validator: Validator::BoundedStrList {
            item_min: 1,
            item_max: NEVER_STORE_PATTERN_MAX,
            list_max: NEVER_STORE_MAX,
            trim: false,
        },
        mutability: Mutability::Mutable { settings: 30 },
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

const SETTINGS_LIST: u8 = 0;
const READ_ONLY_LIST: u8 = 1;
const SECRET_LIST: u8 = 2;

const fn in_list(field: &Field, list: u8) -> bool {
    match list {
        SETTINGS_LIST => field.mutability.settings_order().is_some(),
        READ_ONLY_LIST => field.mutability.is_read_only(),
        _ => field.mutability.is_secret(),
    }
}

const fn order_in(field: &Field, list: u8) -> Option<u16> {
    if list == SETTINGS_LIST {
        field.mutability.settings_order()
    } else {
        field.mutability.registry_order()
    }
}

const fn count_of(list: u8) -> usize {
    let mut index = 0;
    let mut count = 0;
    while index < FIELDS.len() {
        if in_list(&FIELDS[index], list) {
            count += 1;
        }
        index += 1;
    }
    count
}

const fn collect_of<const N: usize>(list: u8) -> [&'static str; N] {
    let mut out = [""; N];
    let mut rank = 0;
    while rank < N {
        let mut index = 0;
        while index < FIELDS.len() {
            match order_in(&FIELDS[index], list) {
                Some(order) if order as usize == rank && in_list(&FIELDS[index], list) => {
                    out[rank] = FIELDS[index].key;
                }
                _ => {}
            }
            index += 1;
        }
        rank += 1;
    }
    out
}

pub const READ_ONLY_KEYS: [&str; count_of(READ_ONLY_LIST)] = collect_of(READ_ONLY_LIST);

pub const SECRET_KEYS: [&str; count_of(SECRET_LIST)] = collect_of(SECRET_LIST);

const fn count_writable_secrets() -> usize {
    let mut index = 0;
    let mut count = 0;
    while index < FIELDS.len() {
        if FIELDS[index].mutability.is_writable_secret() {
            count += 1;
        }
        index += 1;
    }
    count
}

const fn collect_writable_secrets<const N: usize>() -> [&'static str; N] {
    let mut out = [""; N];
    let mut count = 0;
    let mut rank = 0;
    while rank < count_of(SECRET_LIST) {
        let mut index = 0;
        while index < FIELDS.len() {
            if FIELDS[index].mutability.is_writable_secret() {
                match FIELDS[index].mutability.registry_order() {
                    Some(order) if order as usize == rank => {
                        out[count] = FIELDS[index].key;
                        count += 1;
                    }
                    _ => {}
                }
            }
            index += 1;
        }
        rank += 1;
    }
    out
}

pub const WRITABLE_SECRET_KEYS: [&str; count_writable_secrets()] = collect_writable_secrets();

#[must_use]
pub fn editable_keys() -> Vec<&'static str> {
    editable_keys_of(&FIELDS)
}

pub(crate) fn editable_keys_of(fields: &[Field]) -> Vec<&'static str> {
    let mut ordered: Vec<(u16, &'static str)> = fields
        .iter()
        .filter_map(|field| {
            field
                .mutability
                .settings_order()
                .map(|order| (order, field.key))
        })
        .collect();
    ordered.sort_by_key(|(order, _)| *order);
    ordered.into_iter().map(|(_, key)| key).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NEW_KEY: Field = Field {
        key: "newKey",
        default: Default::None,
        validator: Validator::Str {
            min1: false,
            transform: Transform::Keep,
        },
        mutability: Mutability::Mutable { settings: 0 },
    };

    #[test]
    fn a_new_table_key_reaches_config_and_settings_without_a_second_list() {
        let fields = [NEW_KEY];
        assert_eq!(config_keys_of(&fields), ["newKey"]);
        assert_eq!(editable_keys_of(&fields), ["newKey"]);
    }

    #[test]
    fn every_table_key_lands_in_the_registry_its_mutability_names() {
        for file in &FIELDS {
            let key = file.key;
            assert!(config_keys().contains(&key), "{key} is not a config key");
            if file.mutability.is_secret() {
                assert!(SECRET_KEYS.contains(&key), "{key} is not a secret");
            }
            if file.mutability.is_writable_secret() {
                assert!(
                    WRITABLE_SECRET_KEYS.contains(&key),
                    "{key} is not a writable secret"
                );
            }
            match file.mutability {
                Mutability::ReadOnly { .. } => {
                    assert!(READ_ONLY_KEYS.contains(&key), "{key} is not read-only");
                    assert!(!editable_keys().contains(&key), "{key} is editable");
                }
                Mutability::Secret { .. } => {
                    assert!(!editable_keys().contains(&key), "{key} is editable");
                }
                Mutability::Mutable { .. } | Mutability::WritableSecret { .. } => {
                    assert!(editable_keys().contains(&key), "{key} is not editable");
                }
            }
        }
    }
    #[test]
    fn the_registries_are_dense_unique_and_partition_the_table() {
        for list in [
            READ_ONLY_KEYS.as_slice(),
            SECRET_KEYS.as_slice(),
            WRITABLE_SECRET_KEYS.as_slice(),
        ] {
            assert!(list.iter().all(|key| !key.is_empty()), "{list:?}");
        }
        let editable = editable_keys();
        let mut seen = std::collections::HashSet::new();
        for key in editable
            .iter()
            .chain(READ_ONLY_KEYS.iter())
            .chain(SECRET_KEYS.iter().filter(|key| !editable.contains(key)))
        {
            assert!(seen.insert(*key), "{key} is listed twice");
        }
        assert_eq!(
            FIELDS
                .iter()
                .filter(|field| field.mutability.settings_order().is_some())
                .count(),
            editable.len()
        );
        assert_eq!(
            FIELDS
                .iter()
                .filter(|field| field.mutability.registry_order().is_some())
                .count(),
            READ_ONLY_KEYS.len() + SECRET_KEYS.len()
        );
    }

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
