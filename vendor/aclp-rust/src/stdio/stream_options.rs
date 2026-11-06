use std::io;

use crate::protocol::MAX_SAFE_INTEGER;

pub const DEFAULT_MAX_QUEUED_BYTES: usize = 1_048_576;

#[derive(Debug, thiserror::Error)]
pub enum StdioError {
    #[error("invalid_limits")]
    InvalidLimits,
    #[error("invalid_process_options")]
    InvalidProcessOptions,
    #[error("invalid_environment")]
    InvalidEnvironment,
    #[error("process_start_failed")]
    ProcessStart(#[source] io::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamOptions {
    pub max_queued_bytes: usize,
}

impl Default for StreamOptions {
    fn default() -> Self {
        Self {
            max_queued_bytes: DEFAULT_MAX_QUEUED_BYTES,
        }
    }
}

impl StreamOptions {
    pub fn validate(&self) -> Result<(), StdioError> {
        if self.max_queued_bytes < 1 || self.max_queued_bytes as u64 > MAX_SAFE_INTEGER {
            return Err(StdioError::InvalidLimits);
        }
        Ok(())
    }
}
