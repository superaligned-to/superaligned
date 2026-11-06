//! The field table: one table owns every key's type, validator, mutability and
//! default, and both the config file and the runtime settings store read it.
//! `parse` validates a config file through it, `validate` implements the
//! checks, and the settings registries are derived from it rather than listed
//! beside it.

// The field table. One table drives validation, the default values, the
// settings registries and the shape the ceiling guard reads, so they cannot
// drift.

pub(crate) use super::validate::{issue, type_name};

#[derive(Clone, Copy)]
pub(crate) enum Default {
    /// Optional, no default: absent stays absent.
    None,
    Str(&'static str),
    Bool(bool),
    Int(i64),
    Ratio(f64),
    EmptyList,
    StrList(&'static [&'static str]),
}

#[derive(Clone, Copy)]
pub(crate) enum Transform {
    Keep,
    ExpandTilde,
    StripTrailingSlashes,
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
    /// `z.string().url().refine(...)`: the URL check first, then the protocol.
    UrlProtocol {
        prefixes: &'static [&'static str],
        message: &'static str,
    },
    Enum(&'static [&'static str]),
    StrList {
        min1: bool,
    },
    Namespaces,
    /// A settings-store `z.number().int().min().max()`: numbers only.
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
    JanitorSchedule,
    JanitorMode,
    JanitorBudget,
    AgentOverrides,
    /// A settings value with no schema check of its own; preserved as written.
    Any,
}

/// Where a key appears: the config file's schema, the settings store's, or
/// both. A config key may also be read-only in the store.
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

/// The write path's view of a key, with the position its registry lists it in.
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

/// The settings-only value ceilings; the table's validators carry the same
/// numbers, and the settings module re-exports these names.
pub const EXTRACTION_INSTRUCTION_MAX: usize = 8000;
pub const NEVER_STORE_MAX: usize = 64;
pub const NEVER_STORE_PATTERN_MAX: usize = 256;

pub(crate) const NAMESPACE_PROPERTIES: [&str; 1] = ["name"];

const STORAGE_DRIVERS: [&str; 4] = ["filesystem", "sqlite", "postgres", "postgres-embedded"];
const NONE_MEMORY_REDIS: [&str; 3] = ["none", "memory", "redis"];
const OPENAI_COMPATIBLE_NONE: [&str; 2] = ["openai-compatible", "none"];
const LLM_PROVIDERS: [&str; 4] = ["codex", "openai", "claude", "opencode"];
const DECISION_PROVIDERS: [&str; 4] = ["none", "jev", "openai", "chat"];
const LOG_LEVELS: [&str; 4] = ["debug", "info", "warn", "error"];
const DEFAULT_PROTECTED: [&str; 5] = [
    "decision",
    "principle",
    "commitment",
    "preference",
    "procedure",
];

pub(crate) const FIELDS: [Field; 80] = [
    Field {
        key: "dataDir",
        mutability: Mutability::ReadOnly { registry: 2 },
        scope: Scope::Config,
        default: Default::Str("~/.memory/data"),
        validator: Validator::Str {
            min1: true,
            transform: Transform::ExpandTilde,
        },
    },
    Field {
        key: "defaultNamespace",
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
        key: "tokenStorePath",
        mutability: Mutability::ReadOnly { registry: 4 },
        scope: Scope::Config,
        default: Default::Str("~/.memory/tokens.json"),
        validator: Validator::Str {
            min1: true,
            transform: Transform::ExpandTilde,
        },
    },
    Field {
        key: "listenAddress",
        mutability: Mutability::ReadOnly { registry: 5 },
        scope: Scope::Config,
        default: Default::Str("127.0.0.1"),
        validator: Validator::Str {
            min1: true,
            transform: Transform::Keep,
        },
    },
    Field {
        key: "uiOrigins",
        mutability: Mutability::ReadOnly { registry: 7 },
        scope: Scope::Config,
        default: Default::EmptyList,
        validator: Validator::StrList { min1: true },
    },
    Field {
        key: "probeSetPath",
        mutability: Mutability::ReadOnly { registry: 9 },
        scope: Scope::Config,
        default: Default::None,
        validator: Validator::Str {
            min1: false,
            transform: Transform::Keep,
        },
    },
    Field {
        key: "listenPort",
        mutability: Mutability::ReadOnly { registry: 6 },
        scope: Scope::Config,
        default: Default::Int(8787),
        validator: Validator::Intish { min: 1, max: 65535 },
    },
    // Unset means listenPort + 1, so the ACLP callback endpoint follows a moved
    // HTTP port without a second edit.
    Field {
        key: "aclpListenPort",
        mutability: Mutability::ReadOnly { registry: 29 },
        scope: Scope::Config,
        default: Default::None,
        validator: Validator::Intish { min: 1, max: 65535 },
    },
    // The address agents and browsers use when a proxy stands in front of the
    // listener; the transform strips the trailing slashes install commands and
    // the MCP endpoint would double up.
    Field {
        key: "publicUrl",
        mutability: Mutability::ReadOnly { registry: 8 },
        scope: Scope::Config,
        default: Default::None,
        validator: Validator::Url {
            transform: Transform::StripTrailingSlashes,
        },
    },
    Field {
        key: "storageDriver",
        mutability: Mutability::ReadOnly { registry: 0 },
        scope: Scope::Config,
        default: Default::Str("postgres-embedded"),
        validator: Validator::Enum(&STORAGE_DRIVERS),
    },
    Field {
        key: "databaseUrl",
        mutability: Mutability::Secret { registry: 4 },
        scope: Scope::Config,
        default: Default::None,
        validator: Validator::UrlProtocol {
            prefixes: &["postgres:", "postgresql:", "sqlite:"],
            message: "must use postgres protocol",
        },
    },
    Field {
        key: "cacheDriver",
        mutability: Mutability::ReadOnly { registry: 1 },
        scope: Scope::Config,
        default: Default::Str("none"),
        validator: Validator::Enum(&NONE_MEMORY_REDIS),
    },
    Field {
        key: "redisUrl",
        mutability: Mutability::Secret { registry: 5 },
        scope: Scope::Config,
        default: Default::None,
        validator: Validator::UrlProtocol {
            prefixes: &["redis:", "rediss:"],
            message: "must use redis protocol",
        },
    },
    Field {
        key: "embeddingDriver",
        mutability: Mutability::ReadOnly { registry: 11 },
        scope: Scope::Config,
        default: Default::Str("openai-compatible"),
        validator: Validator::Enum(&OPENAI_COMPATIBLE_NONE),
    },
    Field {
        key: "embeddingBaseUrl",
        mutability: Mutability::ReadOnly { registry: 12 },
        scope: Scope::Config,
        default: Default::Str("https://api.openai.com/v1"),
        validator: Validator::Url {
            transform: Transform::Keep,
        },
    },
    Field {
        key: "embeddingApiKey",
        mutability: Mutability::WritableSecret {
            settings: 33,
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
        key: "embeddingModel",
        mutability: Mutability::ReadOnly { registry: 13 },
        scope: Scope::Config,
        default: Default::Str("text-embedding-3-small"),
        validator: Validator::Str {
            min1: true,
            transform: Transform::Keep,
        },
    },
    Field {
        key: "embeddingDimensions",
        mutability: Mutability::ReadOnly { registry: 14 },
        scope: Scope::Config,
        default: Default::None,
        validator: Validator::Intish { min: 1, max: 32768 },
    },
    Field {
        key: "embeddingTimeoutMs",
        mutability: Mutability::ReadOnly { registry: 15 },
        scope: Scope::Config,
        default: Default::Int(30000),
        validator: Validator::Intish {
            min: 1000,
            max: 600000,
        },
    },
    Field {
        key: "embeddingMaxRetries",
        mutability: Mutability::ReadOnly { registry: 16 },
        scope: Scope::Config,
        default: Default::Int(2),
        validator: Validator::Intish { min: 0, max: 10 },
    },
    Field {
        key: "llmProvider",
        mutability: Mutability::Mutable { settings: 1 },
        scope: Scope::Config,
        default: Default::Str("openai"),
        validator: Validator::Enum(&LLM_PROVIDERS),
    },
    Field {
        key: "llmBaseUrl",
        mutability: Mutability::Mutable { settings: 2 },
        scope: Scope::Config,
        default: Default::Str("https://api.openai.com/v1"),
        validator: Validator::Url {
            transform: Transform::Keep,
        },
    },
    Field {
        key: "llmApiKey",
        mutability: Mutability::WritableSecret {
            settings: 32,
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
        key: "llmConcurrency",
        mutability: Mutability::ReadOnly { registry: 17 },
        scope: Scope::Config,
        default: Default::Int(2),
        validator: Validator::Intish { min: 1, max: 32 },
    },
    Field {
        key: "llmTimeoutMs",
        mutability: Mutability::ReadOnly { registry: 18 },
        scope: Scope::Config,
        default: Default::Int(120000),
        validator: Validator::Intish {
            min: 1000,
            max: 600000,
        },
    },
    Field {
        key: "codexExecutable",
        mutability: Mutability::ReadOnly { registry: 20 },
        scope: Scope::Config,
        default: Default::Str("codex"),
        validator: Validator::Str {
            min1: true,
            transform: Transform::Keep,
        },
    },
    Field {
        key: "codexHome",
        mutability: Mutability::ReadOnly { registry: 21 },
        scope: Scope::Config,
        default: Default::Str("~/.codex"),
        validator: Validator::Str {
            min1: true,
            transform: Transform::ExpandTilde,
        },
    },
    Field {
        key: "claudeExecutable",
        mutability: Mutability::ReadOnly { registry: 22 },
        scope: Scope::Config,
        default: Default::Str("claude"),
        validator: Validator::Str {
            min1: true,
            transform: Transform::Keep,
        },
    },
    Field {
        key: "claudeHome",
        mutability: Mutability::ReadOnly { registry: 23 },
        scope: Scope::Config,
        default: Default::None,
        validator: Validator::Str {
            min1: true,
            transform: Transform::ExpandTilde,
        },
    },
    Field {
        key: "opencodeExecutable",
        mutability: Mutability::ReadOnly { registry: 24 },
        scope: Scope::Config,
        default: Default::Str("opencode"),
        validator: Validator::Str {
            min1: true,
            transform: Transform::Keep,
        },
    },
    Field {
        key: "opencodeHome",
        mutability: Mutability::ReadOnly { registry: 25 },
        scope: Scope::Config,
        default: Default::Str("~/.config/opencode"),
        validator: Validator::Str {
            min1: true,
            transform: Transform::ExpandTilde,
        },
    },
    Field {
        key: "modelFast",
        mutability: Mutability::Mutable { settings: 3 },
        scope: Scope::Config,
        default: Default::Str("gpt-5.5"),
        validator: Validator::Str {
            min1: true,
            transform: Transform::Keep,
        },
    },
    Field {
        key: "modelDeep",
        mutability: Mutability::Mutable { settings: 4 },
        scope: Scope::Config,
        default: Default::Str("gpt-5.6-sol"),
        validator: Validator::Str {
            min1: true,
            transform: Transform::Keep,
        },
    },
    Field {
        key: "decisionProvider",
        mutability: Mutability::Mutable { settings: 5 },
        scope: Scope::Config,
        default: Default::Str("none"),
        validator: Validator::Enum(&DECISION_PROVIDERS),
    },
    Field {
        key: "decisionBaseUrl",
        mutability: Mutability::Mutable { settings: 6 },
        scope: Scope::Config,
        default: Default::None,
        validator: Validator::Url {
            transform: Transform::Keep,
        },
    },
    Field {
        key: "decisionModel",
        mutability: Mutability::Mutable { settings: 7 },
        scope: Scope::Config,
        default: Default::None,
        validator: Validator::Str {
            min1: true,
            transform: Transform::Keep,
        },
    },
    Field {
        key: "decisionApiKey",
        mutability: Mutability::WritableSecret {
            settings: 34,
            registry: 2,
        },
        scope: Scope::Config,
        default: Default::None,
        validator: Validator::Str {
            min1: true,
            transform: Transform::Keep,
        },
    },
    Field {
        key: "decisionTimeoutMs",
        mutability: Mutability::ReadOnly { registry: 19 },
        scope: Scope::Config,
        default: Default::Int(10000),
        validator: Validator::Intish {
            min: 100,
            max: 600000,
        },
    },
    Field {
        key: "bufferMaxTurns",
        mutability: Mutability::Mutable { settings: 8 },
        scope: Scope::Config,
        default: Default::Int(8),
        validator: Validator::Intish { min: 1, max: 200 },
    },
    Field {
        key: "bufferMaxMinutes",
        mutability: Mutability::Mutable { settings: 9 },
        scope: Scope::Config,
        default: Default::Int(15),
        validator: Validator::Intish { min: 1, max: 1440 },
    },
    Field {
        key: "extractionMinChars",
        mutability: Mutability::Mutable { settings: 10 },
        scope: Scope::Config,
        default: Default::Int(80),
        validator: Validator::Intish {
            min: 0,
            max: 100000,
        },
    },
    Field {
        key: "recallTokenBudget",
        mutability: Mutability::Mutable { settings: 11 },
        scope: Scope::Config,
        default: Default::Int(2000),
        validator: Validator::Intish {
            min: 0,
            max: 100000,
        },
    },
    Field {
        key: "recallMaxResults",
        mutability: Mutability::Mutable { settings: 12 },
        scope: Scope::Config,
        default: Default::Int(20),
        validator: Validator::Intish { min: 0, max: 500 },
    },
    Field {
        key: "mmrLambda",
        mutability: Mutability::Mutable { settings: 13 },
        scope: Scope::Config,
        default: Default::Ratio(0.7),
        validator: Validator::Ratio,
    },
    Field {
        key: "graphEnabled",
        mutability: Mutability::Mutable { settings: 14 },
        scope: Scope::Config,
        default: Default::Bool(true),
        validator: Validator::Boolish,
    },
    Field {
        key: "graphMaxHops",
        mutability: Mutability::Mutable { settings: 15 },
        scope: Scope::Config,
        default: Default::Int(3),
        validator: Validator::Intish { min: 0, max: 16 },
    },
    Field {
        key: "graphBeamWidth",
        mutability: Mutability::Mutable { settings: 16 },
        scope: Scope::Config,
        default: Default::Int(16),
        validator: Validator::Intish { min: 0, max: 256 },
    },
    Field {
        key: "graphMinScore",
        mutability: Mutability::Mutable { settings: 17 },
        scope: Scope::Config,
        default: Default::Ratio(0.08),
        validator: Validator::Ratio,
    },
    Field {
        key: "graphHopDecay",
        mutability: Mutability::Mutable { settings: 18 },
        scope: Scope::Config,
        default: Default::Ratio(0.75),
        validator: Validator::Ratio,
    },
    Field {
        key: "semanticDedupThreshold",
        mutability: Mutability::Mutable { settings: 19 },
        scope: Scope::Config,
        default: Default::Ratio(0.92),
        validator: Validator::Ratio,
    },
    Field {
        key: "correctionConfidenceFloor",
        mutability: Mutability::Mutable { settings: 20 },
        scope: Scope::Config,
        default: Default::Ratio(0.75),
        validator: Validator::Ratio,
    },
    Field {
        key: "retentionArchiveDays",
        mutability: Mutability::Mutable { settings: 21 },
        scope: Scope::Config,
        default: Default::Int(365),
        validator: Validator::Intish { min: 0, max: 36500 },
    },
    Field {
        key: "retentionProtectedCategories",
        mutability: Mutability::Mutable { settings: 22 },
        scope: Scope::Config,
        default: Default::StrList(&DEFAULT_PROTECTED),
        validator: Validator::StrList { min1: true },
    },
    Field {
        key: "maintenanceProposalOnly",
        mutability: Mutability::Mutable { settings: 23 },
        scope: Scope::Config,
        default: Default::Bool(false),
        validator: Validator::Boolish,
    },
    Field {
        key: "neverStorePatternsPath",
        mutability: Mutability::ReadOnly { registry: 26 },
        scope: Scope::Config,
        default: Default::None,
        validator: Validator::Str {
            min1: true,
            transform: Transform::ExpandTilde,
        },
    },
    Field {
        key: "journalRetentionDays",
        mutability: Mutability::Mutable { settings: 24 },
        scope: Scope::Config,
        default: Default::Int(14),
        validator: Validator::Intish { min: 0, max: 3650 },
    },
    Field {
        key: "journalMaxAgeDays",
        mutability: Mutability::Mutable { settings: 25 },
        scope: Scope::Config,
        default: Default::Int(90),
        validator: Validator::Intish { min: 1, max: 3650 },
    },
    Field {
        key: "observabilityIntervalMinutes",
        mutability: Mutability::ReadOnly { registry: 27 },
        scope: Scope::Config,
        default: Default::Int(60),
        validator: Validator::Intish { min: 1, max: 1440 },
    },
    Field {
        key: "alarmWindowHours",
        mutability: Mutability::Mutable { settings: 26 },
        scope: Scope::Config,
        default: Default::Int(24),
        validator: Validator::Intish { min: 1, max: 168 },
    },
    Field {
        key: "alarmBaselineDays",
        mutability: Mutability::Mutable { settings: 27 },
        scope: Scope::Config,
        default: Default::Int(7),
        validator: Validator::Intish { min: 1, max: 365 },
    },
    Field {
        key: "alarmCooldownHours",
        mutability: Mutability::Mutable { settings: 28 },
        scope: Scope::Config,
        default: Default::Int(24),
        validator: Validator::Intish { min: 0, max: 168 },
    },
    Field {
        key: "alarmDuplicateShare",
        mutability: Mutability::Mutable { settings: 29 },
        scope: Scope::Config,
        default: Default::Ratio(0.8),
        validator: Validator::Ratio,
    },
    Field {
        key: "telegramBotToken",
        mutability: Mutability::Secret { registry: 3 },
        scope: Scope::Config,
        default: Default::None,
        validator: Validator::Str {
            min1: true,
            transform: Transform::Keep,
        },
    },
    Field {
        key: "telegramChatId",
        mutability: Mutability::Mutable { settings: 30 },
        scope: Scope::Config,
        default: Default::None,
        validator: Validator::Str {
            min1: true,
            transform: Transform::Keep,
        },
    },
    Field {
        key: "telegramThreadId",
        mutability: Mutability::Mutable { settings: 31 },
        scope: Scope::Config,
        default: Default::None,
        validator: Validator::Intish {
            min: 1,
            max: 2147483647,
        },
    },
    Field {
        key: "logLevel",
        mutability: Mutability::ReadOnly { registry: 28 },
        scope: Scope::Config,
        default: Default::Str("info"),
        validator: Validator::Enum(&LOG_LEVELS),
    },
    // The settings store's own keys: they never appear in the config file,
    // and their defaults are computed at runtime rather than read from here.
    Field {
        key: "importRoot",
        default: Default::None,
        validator: Validator::Any,
        mutability: Mutability::ReadOnly { registry: 10 },
        scope: Scope::Settings,
    },
    Field {
        key: "signalWords",
        default: Default::None,
        validator: Validator::SignalWords,
        mutability: Mutability::Mutable { settings: 35 },
        scope: Scope::Settings,
    },
    Field {
        key: "extractionInstruction",
        default: Default::None,
        validator: Validator::TrimmedStr {
            min: 1,
            max: EXTRACTION_INSTRUCTION_MAX,
        },
        mutability: Mutability::Mutable { settings: 36 },
        scope: Scope::Settings,
    },
    Field {
        key: "judgeEnabled",
        default: Default::None,
        validator: Validator::StrictBool,
        mutability: Mutability::Mutable { settings: 37 },
        scope: Scope::Settings,
    },
    Field {
        key: "correctionsEnabled",
        default: Default::None,
        validator: Validator::StrictBool,
        mutability: Mutability::Mutable { settings: 38 },
        scope: Scope::Settings,
    },
    Field {
        key: "neverStorePatterns",
        default: Default::None,
        validator: Validator::BoundedStrList {
            item_min: 1,
            item_max: NEVER_STORE_PATTERN_MAX,
            list_max: NEVER_STORE_MAX,
            trim: false,
        },
        mutability: Mutability::Mutable { settings: 39 },
        scope: Scope::Settings,
    },
    Field {
        key: "janitorSchedule",
        default: Default::None,
        validator: Validator::JanitorSchedule,
        mutability: Mutability::Mutable { settings: 40 },
        scope: Scope::Settings,
    },
    Field {
        key: "janitorMode",
        default: Default::None,
        validator: Validator::JanitorMode,
        mutability: Mutability::Mutable { settings: 41 },
        scope: Scope::Settings,
    },
    Field {
        key: "janitorBudget",
        default: Default::None,
        validator: Validator::JanitorBudget,
        mutability: Mutability::Mutable { settings: 42 },
        scope: Scope::Settings,
    },
    Field {
        key: "recallJournalRetentionDays",
        default: Default::None,
        validator: Validator::StrictNumber {
            min: 0.0,
            max: 3650.0,
        },
        mutability: Mutability::Mutable { settings: 43 },
        scope: Scope::Settings,
    },
    Field {
        key: "agentSilenceHours",
        default: Default::None,
        validator: Validator::StrictNumber {
            min: 1.0,
            max: 8760.0,
        },
        mutability: Mutability::Mutable { settings: 44 },
        scope: Scope::Settings,
    },
    Field {
        key: "auditRetentionDays",
        default: Default::None,
        validator: Validator::StrictNumber {
            min: 1.0,
            max: 3650.0,
        },
        mutability: Mutability::Mutable { settings: 45 },
        scope: Scope::Settings,
    },
    Field {
        key: "agentOverrides",
        default: Default::None,
        validator: Validator::AgentOverrides,
        mutability: Mutability::Mutable { settings: 46 },
        scope: Scope::Settings,
    },
];

/// The schema shape the ceiling guard reads: every scalar path counts one, an
/// array of objects counts one per property on its element type.
pub struct SchemaField {
    pub name: &'static str,
    pub object_array_properties: Option<&'static [&'static str]>,
}

/// The shape, in schema order.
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

/// The key-ceiling count sums config fields and nested namespace properties.
#[must_use]
pub fn config_key_count() -> usize {
    config_fields()
        .map(|field| match field.validator {
            Validator::Namespaces => NAMESPACE_PROPERTIES.len(),
            _ => 1,
        })
        .sum()
}

/// The fields the config file's schema carries, in schema order.
pub(crate) fn config_fields() -> impl Iterator<Item = &'static Field> {
    FIELDS.iter().filter(|field| field.scope.in_config())
}

/// Keys that may appear in a config file or the merged object.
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

/// The one field for a key, if the table owns it.
pub(crate) fn field_of(key: &str) -> Option<&'static Field> {
    FIELDS.iter().find(|field| field.key == key)
}

// ---------------------------------------------------------------------------
// The derived registries. Each list is collected from the table by mutability
// and its recorded position; there is no second place to add a key.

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

/// Keys a generic settings write may not touch.
pub const READ_ONLY_KEYS: [&str; count_of(READ_ONLY_LIST)] = collect_of(READ_ONLY_LIST);

/// Secrets: a value is reported as set/unset, never read back, and only the
/// writable ones may be set through the settings path.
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

/// Rotatable from the settings view; the rest stay file or environment only.
pub const WRITABLE_SECRET_KEYS: [&str; count_writable_secrets()] = collect_writable_secrets();

/// Every editable key, in the settings schema's order.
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

// ---------------------------------------------------------------------------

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
        assert_eq!(READ_ONLY_KEYS.len(), 30);
        assert_eq!(SECRET_KEYS.len(), 6);
        assert_eq!(WRITABLE_SECRET_KEYS.len(), 3);
        assert_eq!(editable_keys().len(), 47);
        assert_eq!(config_keys().len(), 67);
    }
}
