//! The field table: one table owns every key's type, validator, mutability and
//! default, and both the config file and the runtime settings store read it.

pub(crate) use super::validate::{issue, type_name};

#[derive(Clone, Copy)]
pub(crate) enum Default {
    None,
    Str(&'static str),
    Bool(bool),
    Int(i64),
    Ratio(f64),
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
    Boolish,
    Intish {
        min: i64,
        max: i64,
    },
    Ratio,
    Url {
        transform: Transform,
    },
    UrlProtocol {
        prefixes: &'static [&'static str],
        message: &'static str,
    },
    Enum(&'static [&'static str]),
    StrList {
        min1: bool,
    },
    Namespaces,
    StrictNumber {
        min: f64,
        max: f64,
    },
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
    AgentOverrides,
}

#[derive(Clone, Copy)]
pub(crate) enum Scope {
    Config,
    Settings,
}

impl Scope {
    pub(crate) const fn in_config(self) -> bool {
        matches!(self, Scope::Config)
    }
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
    pub(crate) scope: Scope,
}

impl Field {
    /// A patch carries what it sets or it carries nothing; a writable secret
    /// may be cleared with an empty string, where the config file may not.
    pub(crate) fn settings_validator(&self) -> Validator {
        match self.mutability {
            Mutability::WritableSecret { .. } => match self.validator {
                Validator::Str { transform, .. } => Validator::Str {
                    min1: false,
                    transform,
                },
                other => other,
            },
            _ => self.validator,
        }
    }
}

pub const EXTRACTION_INSTRUCTION_MAX: usize = 8000;
pub const NEVER_STORE_MAX: usize = 64;
pub const NEVER_STORE_PATTERN_MAX: usize = 256;

pub(crate) const NAMESPACE_PROPERTIES: [&str; 2] = ["name", "profiles"];

const STORAGE_DRIVERS: [&str; 3] = ["sqlite", "postgres", "postgres-embedded"];
const LOG_LEVELS: [&str; 3] = ["error", "warn", "info"];
const NONE_MEMORY: [&str; 2] = ["none", "memory"];
const OPENAI_COMPATIBLE_NONE: [&str; 2] = ["openai-compatible", "none"];
const LLM_PROVIDERS: [&str; 5] = ["codex", "openai", "claude", "opencode", "chatgpt"];
const EXTRACTION_PROVIDERS: [&str; 3] = ["openai", "codex", "chatgpt"];
const BACKUP_DRIVERS: [&str; 3] = ["none", "filesystem", "s3"];

pub(crate) const FIELDS: [Field; 81] = [
    Field {
        key: "data_dir",
        mutability: Mutability::ReadOnly { registry: 2 },
        scope: Scope::Config,
        default: Default::Str("~/.bfm/data"),
        validator: Validator::Str {
            min1: true,
            transform: Transform::ExpandTilde,
        },
    },
    Field {
        key: "default_namespace",
        mutability: Mutability::ReadOnly { registry: 3 },
        scope: Scope::Config,
        default: Default::Str("default"),
        validator: Validator::Str {
            min1: true,
            transform: Transform::Keep,
        },
    },
    Field {
        key: "namespaces",
        mutability: Mutability::Mutable { settings: 0 },
        scope: Scope::Config,
        default: Default::EmptyList,
        validator: Validator::Namespaces,
    },
    Field {
        key: "listen_address",
        mutability: Mutability::ReadOnly { registry: 4 },
        scope: Scope::Config,
        default: Default::Str("127.0.0.1"),
        validator: Validator::Str {
            min1: true,
            transform: Transform::Keep,
        },
    },
    Field {
        key: "ui_origins",
        mutability: Mutability::ReadOnly { registry: 6 },
        scope: Scope::Config,
        default: Default::EmptyList,
        validator: Validator::StrList { min1: true },
    },
    Field {
        key: "probe_set_path",
        mutability: Mutability::ReadOnly { registry: 7 },
        scope: Scope::Config,
        default: Default::None,
        validator: Validator::Str {
            min1: false,
            transform: Transform::Keep,
        },
    },
    Field {
        key: "listen_port",
        mutability: Mutability::ReadOnly { registry: 5 },
        scope: Scope::Config,
        default: Default::Int(8787),
        validator: Validator::Intish { min: 1, max: 65535 },
    },
    // Unset means listen_port + 1, so the ACLP callback endpoint follows a moved
    // HTTP port without a second edit.
    Field {
        key: "aclp_listen_port",
        mutability: Mutability::ReadOnly { registry: 24 },
        scope: Scope::Config,
        default: Default::None,
        validator: Validator::Intish { min: 1, max: 65535 },
    },
    Field {
        key: "storage_driver",
        mutability: Mutability::ReadOnly { registry: 0 },
        scope: Scope::Config,
        default: Default::Str("postgres-embedded"),
        validator: Validator::Enum(&STORAGE_DRIVERS),
    },
    Field {
        key: "database_url",
        mutability: Mutability::Secret { registry: 2 },
        scope: Scope::Config,
        default: Default::None,
        validator: Validator::UrlProtocol {
            prefixes: &["postgres:", "postgresql:", "sqlite:"],
            message: "must use postgres protocol",
        },
    },
    Field {
        key: "cache_driver",
        mutability: Mutability::ReadOnly { registry: 1 },
        scope: Scope::Config,
        default: Default::Str("none"),
        validator: Validator::Enum(&NONE_MEMORY),
    },
    Field {
        key: "embedding_driver",
        mutability: Mutability::ReadOnly { registry: 8 },
        scope: Scope::Config,
        default: Default::Str("openai-compatible"),
        validator: Validator::Enum(&OPENAI_COMPATIBLE_NONE),
    },
    Field {
        key: "embedding_base_url",
        mutability: Mutability::ReadOnly { registry: 9 },
        scope: Scope::Config,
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
        scope: Scope::Config,
        default: Default::None,
        validator: Validator::Str {
            min1: true,
            transform: Transform::Keep,
        },
    },
    Field {
        key: "embedding_model",
        mutability: Mutability::ReadOnly { registry: 10 },
        scope: Scope::Config,
        default: Default::Str("text-embedding-3-small"),
        validator: Validator::Str {
            min1: true,
            transform: Transform::Keep,
        },
    },
    Field {
        key: "embedding_dimensions",
        mutability: Mutability::ReadOnly { registry: 11 },
        scope: Scope::Config,
        default: Default::None,
        validator: Validator::Intish { min: 1, max: 32768 },
    },
    Field {
        key: "embedding_timeout_ms",
        mutability: Mutability::ReadOnly { registry: 12 },
        scope: Scope::Config,
        default: Default::Int(30000),
        validator: Validator::Intish {
            min: 1000,
            max: 600000,
        },
    },
    Field {
        key: "embedding_max_retries",
        mutability: Mutability::ReadOnly { registry: 13 },
        scope: Scope::Config,
        default: Default::Int(2),
        validator: Validator::Intish { min: 0, max: 10 },
    },
    Field {
        key: "llm_provider",
        mutability: Mutability::Mutable { settings: 1 },
        scope: Scope::Config,
        default: Default::Str("openai"),
        validator: Validator::Enum(&LLM_PROVIDERS),
    },
    Field {
        key: "llm_base_url",
        mutability: Mutability::Mutable { settings: 2 },
        scope: Scope::Config,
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
        scope: Scope::Config,
        default: Default::None,
        validator: Validator::Str {
            min1: true,
            transform: Transform::Keep,
        },
    },
    Field {
        key: "llm_concurrency",
        mutability: Mutability::ReadOnly { registry: 14 },
        scope: Scope::Config,
        default: Default::Int(2),
        validator: Validator::Intish { min: 1, max: 32 },
    },
    Field {
        key: "llm_timeout_ms",
        mutability: Mutability::ReadOnly { registry: 15 },
        scope: Scope::Config,
        default: Default::Int(120000),
        validator: Validator::Intish {
            min: 1000,
            max: 600000,
        },
    },
    Field {
        key: "codex_executable",
        mutability: Mutability::ReadOnly { registry: 16 },
        scope: Scope::Config,
        default: Default::Str("codex"),
        validator: Validator::Str {
            min1: true,
            transform: Transform::Keep,
        },
    },
    Field {
        key: "codex_home",
        mutability: Mutability::ReadOnly { registry: 17 },
        scope: Scope::Config,
        default: Default::Str("~/.codex"),
        validator: Validator::Str {
            min1: true,
            transform: Transform::ExpandTilde,
        },
    },
    Field {
        key: "claude_executable",
        mutability: Mutability::ReadOnly { registry: 18 },
        scope: Scope::Config,
        default: Default::Str("claude"),
        validator: Validator::Str {
            min1: true,
            transform: Transform::Keep,
        },
    },
    Field {
        key: "claude_home",
        mutability: Mutability::ReadOnly { registry: 19 },
        scope: Scope::Config,
        default: Default::None,
        validator: Validator::Str {
            min1: true,
            transform: Transform::ExpandTilde,
        },
    },
    Field {
        key: "opencode_executable",
        mutability: Mutability::ReadOnly { registry: 20 },
        scope: Scope::Config,
        default: Default::Str("opencode"),
        validator: Validator::Str {
            min1: true,
            transform: Transform::Keep,
        },
    },
    Field {
        key: "opencode_home",
        mutability: Mutability::ReadOnly { registry: 21 },
        scope: Scope::Config,
        default: Default::Str("~/.config/opencode"),
        validator: Validator::Str {
            min1: true,
            transform: Transform::ExpandTilde,
        },
    },
    Field {
        key: "model_fast",
        mutability: Mutability::Mutable { settings: 3 },
        scope: Scope::Config,
        default: Default::Str("gpt-5.5"),
        validator: Validator::Str {
            min1: true,
            transform: Transform::Keep,
        },
    },
    Field {
        key: "model_deep",
        mutability: Mutability::Mutable { settings: 4 },
        scope: Scope::Config,
        default: Default::Str("gpt-5.6-sol"),
        validator: Validator::Str {
            min1: true,
            transform: Transform::Keep,
        },
    },
    Field {
        key: "extraction_provider",
        mutability: Mutability::Mutable { settings: 35 },
        scope: Scope::Config,
        default: Default::None,
        validator: Validator::Enum(&EXTRACTION_PROVIDERS),
    },
    Field {
        key: "extraction_model",
        mutability: Mutability::Mutable { settings: 36 },
        scope: Scope::Config,
        default: Default::None,
        validator: Validator::Str {
            min1: true,
            transform: Transform::Keep,
        },
    },
    Field {
        key: "judge_provider",
        mutability: Mutability::Mutable { settings: 37 },
        scope: Scope::Config,
        default: Default::None,
        validator: Validator::Enum(&LLM_PROVIDERS),
    },
    Field {
        key: "judge_model",
        mutability: Mutability::Mutable { settings: 38 },
        scope: Scope::Config,
        default: Default::None,
        validator: Validator::Str {
            min1: true,
            transform: Transform::Keep,
        },
    },
    Field {
        key: "buffer_max_turns",
        mutability: Mutability::Mutable { settings: 8 },
        scope: Scope::Config,
        default: Default::Int(8),
        validator: Validator::Intish { min: 1, max: 200 },
    },
    Field {
        key: "buffer_max_minutes",
        mutability: Mutability::Mutable { settings: 9 },
        scope: Scope::Config,
        default: Default::Int(15),
        validator: Validator::Intish { min: 1, max: 1440 },
    },
    Field {
        key: "extraction_min_chars",
        mutability: Mutability::Mutable { settings: 10 },
        scope: Scope::Config,
        default: Default::Int(80),
        validator: Validator::Intish {
            min: 0,
            max: 100000,
        },
    },
    Field {
        key: "recall_token_budget",
        mutability: Mutability::Mutable { settings: 11 },
        scope: Scope::Config,
        default: Default::Int(4000),
        validator: Validator::Intish {
            min: 0,
            max: 100000,
        },
    },
    Field {
        key: "recall_max_results",
        mutability: Mutability::Mutable { settings: 12 },
        scope: Scope::Config,
        default: Default::Int(0),
        validator: Validator::Intish { min: 0, max: 500 },
    },
    Field {
        key: "recall_include_source",
        mutability: Mutability::Mutable { settings: 25 },
        scope: Scope::Config,
        default: Default::Bool(true),
        validator: Validator::Boolish,
    },
    Field {
        key: "mmr_lambda",
        mutability: Mutability::Mutable { settings: 13 },
        scope: Scope::Config,
        default: Default::Ratio(0.7),
        validator: Validator::Ratio,
    },
    Field {
        key: "graph_max_hops",
        mutability: Mutability::Mutable { settings: 14 },
        scope: Scope::Config,
        default: Default::Int(3),
        validator: Validator::Intish { min: 0, max: 16 },
    },
    Field {
        key: "graph_beam_width",
        mutability: Mutability::Mutable { settings: 15 },
        scope: Scope::Config,
        default: Default::Int(16),
        validator: Validator::Intish { min: 0, max: 256 },
    },
    Field {
        key: "graph_min_score",
        mutability: Mutability::Mutable { settings: 16 },
        scope: Scope::Config,
        default: Default::Ratio(0.08),
        validator: Validator::Ratio,
    },
    Field {
        key: "graph_hop_decay",
        mutability: Mutability::Mutable { settings: 17 },
        scope: Scope::Config,
        default: Default::Ratio(0.75),
        validator: Validator::Ratio,
    },
    Field {
        key: "recall_prompt_min_similarity",
        mutability: Mutability::Mutable { settings: 26 },
        scope: Scope::Config,
        default: Default::Ratio(0.55),
        validator: Validator::Ratio,
    },
    Field {
        key: "semantic_dedup_threshold",
        mutability: Mutability::Mutable { settings: 18 },
        scope: Scope::Config,
        default: Default::Ratio(0.92),
        validator: Validator::Ratio,
    },
    Field {
        key: "correction_confidence_floor",
        mutability: Mutability::Mutable { settings: 19 },
        scope: Scope::Config,
        default: Default::Ratio(0.75),
        validator: Validator::Ratio,
    },
    Field {
        key: "never_store_patterns_path",
        mutability: Mutability::ReadOnly { registry: 22 },
        scope: Scope::Config,
        default: Default::None,
        validator: Validator::Str {
            min1: true,
            transform: Transform::ExpandTilde,
        },
    },
    Field {
        key: "ingest_log_retention_days",
        mutability: Mutability::Mutable { settings: 20 },
        scope: Scope::Config,
        default: Default::Int(14),
        validator: Validator::Intish { min: 0, max: 3650 },
    },
    Field {
        key: "ingest_log_max_age_days",
        mutability: Mutability::Mutable { settings: 21 },
        scope: Scope::Config,
        default: Default::Int(90),
        validator: Validator::Intish { min: 1, max: 3650 },
    },
    Field {
        key: "ingest_queue_max_depth",
        mutability: Mutability::ReadOnly { registry: 32 },
        scope: Scope::Config,
        default: Default::Int(10_000),
        validator: Validator::Intish {
            min: 1,
            max: 10_000_000,
        },
    },
    Field {
        key: "ingest_queue_workers",
        mutability: Mutability::ReadOnly { registry: 33 },
        scope: Scope::Config,
        default: Default::Int(4),
        validator: Validator::Intish { min: 1, max: 64 },
    },
    Field {
        key: "ingest_queue_max_attempts",
        mutability: Mutability::ReadOnly { registry: 34 },
        scope: Scope::Config,
        default: Default::Int(8),
        validator: Validator::Intish { min: 1, max: 100 },
    },
    Field {
        key: "ingest_queue_lease_secs",
        mutability: Mutability::ReadOnly { registry: 35 },
        scope: Scope::Config,
        default: Default::Int(300),
        validator: Validator::Intish {
            min: 10,
            max: 86_400,
        },
    },
    Field {
        key: "ingest_queue_done_retention_days",
        mutability: Mutability::ReadOnly { registry: 36 },
        scope: Scope::Config,
        default: Default::Int(7),
        validator: Validator::Intish { min: 0, max: 3650 },
    },
    Field {
        key: "ingest_max_batch",
        mutability: Mutability::ReadOnly { registry: 37 },
        scope: Scope::Config,
        default: Default::Int(500),
        validator: Validator::Intish {
            min: 1,
            max: 10_000,
        },
    },
    Field {
        key: "ingest_max_body_bytes",
        mutability: Mutability::ReadOnly { registry: 38 },
        scope: Scope::Config,
        default: Default::Int(8_388_608),
        validator: Validator::Intish {
            min: 1_024,
            max: 268_435_456,
        },
    },
    Field {
        key: "ingest_stream_idle_secs",
        mutability: Mutability::ReadOnly { registry: 39 },
        scope: Scope::Config,
        default: Default::Int(60),
        validator: Validator::Intish { min: 1, max: 3_600 },
    },
    Field {
        key: "ingest_stream_max_items",
        mutability: Mutability::ReadOnly { registry: 40 },
        scope: Scope::Config,
        default: Default::Int(1_000_000),
        validator: Validator::Intish {
            min: 1,
            max: 100_000_000,
        },
    },
    Field {
        key: "log_level",
        mutability: Mutability::ReadOnly { registry: 43 },
        scope: Scope::Config,
        default: Default::Str("info"),
        validator: Validator::Enum(&LOG_LEVELS),
    },
    Field {
        key: "observability_interval_minutes",
        mutability: Mutability::ReadOnly { registry: 23 },
        scope: Scope::Config,
        default: Default::Int(60),
        validator: Validator::Intish { min: 1, max: 1440 },
    },
    Field {
        key: "backup_driver",
        mutability: Mutability::ReadOnly { registry: 25 },
        scope: Scope::Config,
        default: Default::Str("none"),
        validator: Validator::Enum(&BACKUP_DRIVERS),
    },
    Field {
        key: "backup_dir",
        mutability: Mutability::ReadOnly { registry: 26 },
        scope: Scope::Config,
        default: Default::None,
        validator: Validator::Str {
            min1: true,
            transform: Transform::ExpandTilde,
        },
    },
    Field {
        key: "backup_time_of_day",
        mutability: Mutability::ReadOnly { registry: 27 },
        scope: Scope::Config,
        default: Default::Str("03:30"),
        validator: Validator::Str {
            min1: true,
            transform: Transform::Keep,
        },
    },
    Field {
        key: "backup_keep_daily",
        mutability: Mutability::ReadOnly { registry: 28 },
        scope: Scope::Config,
        default: Default::Int(7),
        validator: Validator::Intish { min: 1, max: 365 },
    },
    Field {
        key: "backup_keep_weekly",
        mutability: Mutability::ReadOnly { registry: 29 },
        scope: Scope::Config,
        default: Default::Int(4),
        validator: Validator::Intish { min: 0, max: 520 },
    },
    Field {
        key: "backup_pg_dump",
        mutability: Mutability::ReadOnly { registry: 30 },
        scope: Scope::Config,
        default: Default::Bool(false),
        validator: Validator::Boolish,
    },
    Field {
        key: "backup_ingest_log_archive_days",
        mutability: Mutability::ReadOnly { registry: 31 },
        scope: Scope::Config,
        default: Default::Int(365),
        validator: Validator::Intish { min: 1, max: 36500 },
    },
    Field {
        key: "pg_pool_max",
        mutability: Mutability::ReadOnly { registry: 41 },
        scope: Scope::Config,
        default: Default::Int(10),
        validator: Validator::Intish { min: 4, max: 1000 },
    },
    Field {
        key: "http_max_connections",
        mutability: Mutability::ReadOnly { registry: 42 },
        scope: Scope::Config,
        default: Default::Int(64),
        validator: Validator::Intish { min: 1, max: 65535 },
    },
    // The settings store's own keys: they never appear in the config file,
    // and their defaults are computed at runtime rather than read from here.
    Field {
        key: "signal_words",
        default: Default::None,
        validator: Validator::SignalWords,
        mutability: Mutability::Mutable { settings: 26 },
        scope: Scope::Settings,
    },
    Field {
        key: "extraction_instruction",
        default: Default::None,
        validator: Validator::TrimmedStr {
            min: 1,
            max: EXTRACTION_INSTRUCTION_MAX,
        },
        mutability: Mutability::Mutable { settings: 27 },
        scope: Scope::Settings,
    },
    Field {
        key: "judge_enabled",
        default: Default::None,
        validator: Validator::StrictBool,
        mutability: Mutability::Mutable { settings: 28 },
        scope: Scope::Settings,
    },
    Field {
        key: "corrections_enabled",
        default: Default::None,
        validator: Validator::StrictBool,
        mutability: Mutability::Mutable { settings: 29 },
        scope: Scope::Settings,
    },
    Field {
        key: "never_store_patterns",
        default: Default::None,
        validator: Validator::BoundedStrList {
            item_min: 1,
            item_max: NEVER_STORE_PATTERN_MAX,
            list_max: NEVER_STORE_MAX,
            trim: false,
        },
        mutability: Mutability::Mutable { settings: 30 },
        scope: Scope::Settings,
    },
    Field {
        key: "recall_log_retention_days",
        default: Default::None,
        validator: Validator::StrictNumber {
            min: 0.0,
            max: 3650.0,
        },
        mutability: Mutability::Mutable { settings: 31 },
        scope: Scope::Settings,
    },
    Field {
        key: "agent_silence_hours",
        default: Default::None,
        validator: Validator::StrictNumber {
            min: 1.0,
            max: 8760.0,
        },
        mutability: Mutability::Mutable { settings: 32 },
        scope: Scope::Settings,
    },
    Field {
        key: "audit_retention_days",
        default: Default::None,
        validator: Validator::StrictNumber {
            min: 1.0,
            max: 3650.0,
        },
        mutability: Mutability::Mutable { settings: 33 },
        scope: Scope::Settings,
    },
    Field {
        key: "agent_overrides",
        default: Default::None,
        validator: Validator::AgentOverrides,
        mutability: Mutability::Mutable { settings: 34 },
        scope: Scope::Settings,
    },
];

pub struct SchemaField {
    pub name: &'static str,
    pub object_array_properties: Option<&'static [&'static str]>,
}

#[must_use]
pub fn schema_shape() -> Vec<SchemaField> {
    config_fields()
        .map(|field| SchemaField {
            name: field.key,
            object_array_properties: match field.validator {
                Validator::Namespaces => Some(&NAMESPACE_PROPERTIES),
                _ => None,
            },
        })
        .collect()
}

#[must_use]
pub fn config_key_count() -> usize {
    config_fields()
        .map(|field| match field.validator {
            Validator::Namespaces => NAMESPACE_PROPERTIES.len(),
            _ => 1,
        })
        .sum()
}

pub(crate) fn config_fields() -> impl Iterator<Item = &'static Field> {
    FIELDS.iter().filter(|field| field.scope.in_config())
}

#[must_use]
pub fn config_keys() -> Vec<&'static str> {
    config_keys_of(&FIELDS)
}

pub(crate) fn config_keys_of(fields: &[Field]) -> Vec<&'static str> {
    fields
        .iter()
        .filter(|field| field.scope.in_config())
        .map(|field| field.key)
        .collect()
}

pub(crate) fn field_of(key: &str) -> Option<&'static Field> {
    FIELDS.iter().find(|field| field.key == key)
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
        scope: Scope::Config,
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
            if file.scope.in_config() {
                assert!(config_keys().contains(&key), "{key} is not a config key");
            }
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
            if let Some(value) = crate::config::validate::default_value(field) {
                let mut issues = Vec::new();
                let out = crate::config::validate::validate(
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
