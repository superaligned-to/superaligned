use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MigrateError {
    SubscriptionRequired {
        message: String,
    },
    GraphLimitExceeded {
        existing: usize,
        needed: usize,
        limit: usize,
    },
    MemoryQuotaExceeded {
        existing: usize,
        needed: usize,
        limit: usize,
    },
    AliasCollision {
        cloud_graph: String,
        local_graphs: Vec<String>,
    },
    PayloadTooLarge {
        message: String,
    },
    Unauthorized {
        status: u16,
        message: String,
    },
    RateLimited {
        message: String,
        retry_after_secs: Option<u64>,
    },
    Cancelled {
        run_id: String,
        checkpoint_path: Option<String>,
    },
    CheckpointNotFound {
        message: String,
    },
    GraphNotFound {
        graph: String,
    },
    InvalidArgument {
        message: String,
    },
    ChecksumMismatch {
        expected: String,
        actual: String,
    },
    Http {
        status: Option<u16>,
        message: String,
    },
    TimedOut {
        message: String,
    },
    Io {
        message: String,
    },
    Json {
        message: String,
    },
}

impl MigrateError {
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::SubscriptionRequired { .. } => "subscription_required",
            Self::GraphLimitExceeded { .. } => "graph_limit_exceeded",
            Self::MemoryQuotaExceeded { .. } => "memory_quota_exceeded",
            Self::AliasCollision { .. } => "alias_collision",
            Self::PayloadTooLarge { .. } => "payload_too_large",
            Self::Unauthorized { .. } => "unauthorized",
            Self::RateLimited { .. } => "rate_limited",
            Self::Cancelled { .. } => "cancelled",
            Self::CheckpointNotFound { .. } => "checkpoint_not_found",
            Self::GraphNotFound { .. } => "graph_not_found",
            Self::InvalidArgument { .. } => "invalid_argument",
            Self::ChecksumMismatch { .. } => "checksum_mismatch",
            Self::Http { .. } | Self::TimedOut { .. } => "http_error",
            Self::Io { .. } => "io_error",
            Self::Json { .. } => "json_error",
        }
    }

    #[must_use]
    pub const fn is_refusal(&self) -> bool {
        matches!(
            self,
            Self::Http {
                status: Some(400 | 422),
                ..
            }
        )
    }

    #[must_use]
    pub const fn is_too_slow(&self) -> bool {
        matches!(
            self,
            Self::TimedOut { .. }
                | Self::Http {
                    status: Some(502 | 504),
                    ..
                }
        )
    }

    #[must_use]
    pub const fn is_resumable(&self) -> bool {
        matches!(
            self,
            Self::Cancelled { .. }
                | Self::RateLimited { .. }
                | Self::SubscriptionRequired { .. }
                | Self::PayloadTooLarge { .. }
                | Self::Http { .. }
                | Self::TimedOut { .. }
        )
    }
}

impl fmt::Display for MigrateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SubscriptionRequired { message } => {
                if message.trim().is_empty() {
                    write!(
                        f,
                        "Superaligned Cloud subscription required (HTTP 402); upgrade your plan and retry"
                    )
                } else {
                    write!(f, "subscription required (HTTP 402): {message}")
                }
            }
            Self::GraphLimitExceeded {
                existing,
                needed,
                limit,
            } => write!(
                f,
                "cloud graph limit exceeded: {existing} existing + {needed} new = {} exceeds limit of {limit} graphs",
                existing.saturating_add(*needed)
            ),
            Self::MemoryQuotaExceeded {
                existing,
                needed,
                limit,
            } => write!(
                f,
                "cloud memory quota exceeded: {existing} existing + {needed} new = {} exceeds limit of {limit} memories",
                existing.saturating_add(*needed)
            ),
            Self::AliasCollision {
                cloud_graph,
                local_graphs,
            } => write!(
                f,
                "multiple local graphs ({}) map to the same cloud graph alias {cloud_graph:?}",
                local_graphs.join(", ")
            ),
            Self::PayloadTooLarge { message } => {
                write!(f, "payload too large (HTTP 413): {message}")
            }
            Self::Unauthorized { status, message } => {
                write!(f, "authentication failed (HTTP {status}): {message}")
            }
            Self::RateLimited {
                message,
                retry_after_secs,
            } => match retry_after_secs {
                Some(secs) => write!(f, "rate limited (HTTP 429, retry after {secs}s): {message}"),
                None => write!(f, "rate limited (HTTP 429): {message}"),
            },
            Self::Cancelled {
                run_id,
                checkpoint_path,
            } => match checkpoint_path {
                Some(path) => write!(
                    f,
                    "migration {run_id} cancelled; resume later from checkpoint {path}"
                ),
                None => write!(f, "migration {run_id} cancelled"),
            },
            Self::CheckpointNotFound { message } => write!(f, "{message}"),
            Self::GraphNotFound { graph } => {
                write!(f, "source graph {graph:?} does not exist")
            }
            Self::InvalidArgument { message } => write!(f, "{message}"),
            Self::ChecksumMismatch { expected, actual } => write!(
                f,
                "context pack checksum mismatch (expected {expected}, got {actual})"
            ),
            Self::Http { status, message } => match status {
                Some(code) => write!(f, "HTTP {code}: {message}"),
                None => write!(f, "{message}"),
            },
            Self::TimedOut { message } | Self::Io { message } | Self::Json { message } => {
                write!(f, "{message}")
            }
        }
    }
}

impl std::error::Error for MigrateError {}
