use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use super::model_adapter::{DispatchDisposition, ModelTarget};
use crate::client::{ContextClient, MAX_DURATION, Signal};
use crate::protocol::{Counter, Id, Input, ReceiptParams, Truncation};
use crate::stdio::Diagnostics;

pub const MAX_LIMIT: usize = 2_147_483_647;
pub const DEFAULT_MAX_SESSIONS: usize = 10_000;
pub const DEFAULT_MAX_ACCOUNTING_WORKERS: usize = 4;
pub const DEFAULT_DISPOSITION_TIMEOUT: Duration = Duration::from_millis(5000);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum HostError {
    #[error("invalid_limit")]
    InvalidLimit,
    #[error("invalid_provider")]
    InvalidProvider,
    #[error("session_unavailable")]
    SessionUnavailable,
    #[error("invalid_event")]
    InvalidEvent,
    #[error("invalid_reconnect")]
    InvalidReconnect,
}

#[derive(Clone)]
pub struct ProviderBinding {
    pub installation_id: Id,
    pub client: Arc<ContextClient>,
    pub order: Counter,
    pub max_tokens: Counter,
    pub max_items: Counter,
    pub max_bytes: Counter,
    pub timeout: Duration,
    pub required: bool,
}

impl fmt::Debug for ProviderBinding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderBinding")
            .field("installation_id", &self.installation_id)
            .field("connection_id", &self.client.negotiated().connection_id)
            .field("order", &self.order)
            .field("max_tokens", &self.max_tokens)
            .field("max_items", &self.max_items)
            .field("max_bytes", &self.max_bytes)
            .field("timeout", &self.timeout)
            .field("required", &self.required)
            .finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostLimits {
    pub max_sessions: usize,
    pub max_accounting_workers: usize,
    pub disposition_timeout: Duration,
}

impl Default for HostLimits {
    fn default() -> Self {
        Self {
            max_sessions: DEFAULT_MAX_SESSIONS,
            max_accounting_workers: DEFAULT_MAX_ACCOUNTING_WORKERS,
            disposition_timeout: DEFAULT_DISPOSITION_TIMEOUT,
        }
    }
}

impl HostLimits {
    pub(crate) fn validate(&self) -> Result<(), HostError> {
        for val in [self.max_sessions, self.max_accounting_workers] {
            if !(1..=MAX_LIMIT).contains(&val) {
                return Err(HostError::InvalidLimit);
            }
        }
        duration(self.disposition_timeout).map(|_| ())
    }
}

pub struct HostOptions<A> {
    pub providers: Vec<ProviderBinding>,
    pub adapter: A,
    pub limits: HostLimits,
    pub diagnostics: Option<Diagnostics>,
}

impl<A> HostOptions<A> {
    pub fn new(providers: Vec<ProviderBinding>, adapter: A) -> Self {
        Self {
            providers,
            adapter,
            limits: HostLimits::default(),
            diagnostics: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ModelAttemptInput {
    pub target: ModelTarget,
    pub baseline: Vec<String>,
    pub current_input: Input,
    pub current_input_truncations: Vec<Truncation>,
    pub cause_event_ids: Vec<Id>,
    pub input_limit: Counter,
    pub context_limit: Counter,
    pub reserved_output_tokens: Counter,
}

pub struct AttemptOptions {
    pub signal: Option<Signal>,
    pub deadline: Duration,
}

impl AttemptOptions {
    pub fn new(deadline: Duration) -> Self {
        Self {
            signal: None,
            deadline,
        }
    }
}

impl fmt::Debug for AttemptOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AttemptOptions")
            .field("signal", &self.signal.is_some())
            .field("deadline", &self.deadline)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttemptResult {
    pub model_request_id: Id,
    pub disposition: DispatchDisposition,
    pub receipts: Vec<ReceiptParams>,
}

pub(crate) fn duration(val: Duration) -> Result<Duration, HostError> {
    if val < Duration::from_millis(1) || val > MAX_DURATION {
        return Err(HostError::InvalidLimit);
    }
    Ok(val)
}
