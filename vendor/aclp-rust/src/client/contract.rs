use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use crate::protocol::{
    AuthToken, Boundary, Budget, Capabilities, Counter, Grants, HostIdentity, Id, InitializeParams,
    Input, Item, ItemReceipt, Limits, Manifest, NonEmptyString, NonEmptyVec, PositiveCounter,
    Profile, ResolveParams, Scope, Truncation,
};
use crate::stdio::{ClosureReason, Diagnostics, DropReason, SendResult};

use super::auth_requirement::AuthRequirement;

pub const MAX_DURATION: Duration = Duration::from_millis(2_147_483_647);
pub const MAX_CAPACITY: usize = 2_147_483_647;
pub const DEFAULT_INITIALIZE_TIMEOUT: Duration = Duration::from_millis(5000);
pub const DEFAULT_QUEUE_TIMEOUT: Duration = Duration::from_millis(5000);
pub const DEFAULT_MAX_PENDING: usize = 32;
pub const DEFAULT_MAX_RECORDS: usize = 10_000;
pub const DEFAULT_MAX_CHANGES_PER_SECOND: usize = 100;
pub const MAX_CHANGE_LISTENERS: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum ConfigurationError {
    #[error("invalid_configuration")]
    InvalidConfiguration,
    #[error("invalid_duration")]
    InvalidDuration,
    #[error("unsupported_requirements")]
    UnsupportedRequirements,
    #[error("listener_limit")]
    ListenerLimit,
    #[error("session_binding")]
    SessionBinding,
    #[error("event_denied")]
    EventDenied,
    #[error("event_duplicate")]
    EventDuplicate,
    #[error("event_sequence")]
    EventSequence,
    #[error("receipt_connection")]
    ReceiptConnection,
    #[error("receipt_duplicate")]
    ReceiptDuplicate,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConnectionError {
    #[error("initialize_timeout")]
    InitializeTimeout,
    #[error("transport_closed")]
    TransportClosed,
    #[error("invalid_initialize")]
    InvalidInitialize,
    #[error("invalid_negotiation")]
    InvalidNegotiation,
    #[error("auth_required")]
    AuthRequired(AuthRequirement),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConnectError {
    #[error(transparent)]
    Configuration(#[from] ConfigurationError),
    #[error(transparent)]
    Connection(#[from] ConnectionError),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClientState {
    Ready,
    Closing,
    Closed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClosureCause {
    Closed,
    Transport(ClosureReason),
    InvalidEnvelope,
    InvalidChange,
    ChangedDuplicate,
    ChangeLimit,
    ChangeListener,
    SessionLimit,
    EventLimit,
    ReceiptLimit,
    OutboundFrame,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ConnectionClosure {
    pub connection_id: Id,
    pub cause: ClosureCause,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DenialReason {
    UnauthorizedRequest,
    SessionBinding,
    ScopeDenied,
    ItemScope,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExhaustionReason {
    PendingLimit,
    QueueFull,
    RemoteLimit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProtocolFailure {
    OutboundFrame,
    InvalidResult,
    DuplicateItems,
    RemoteError,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContextFailure {
    Timeout,
    Cancelled,
    Stale,
    AuthRequired(Option<AuthRequirement>),
    Denied(DenialReason),
    Transport(ClosureCause),
    ResourceExhausted(ExhaustionReason),
    Protocol { code: i64, reason: ProtocolFailure },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FailureOrigin {
    Local,
    Response,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ResolveOutcome {
    Resolved {
        request_id: Id,
        connection_id: Id,
        items: Vec<Item>,
    },
    Failed {
        request_id: Id,
        connection_id: Id,
        failure: ContextFailure,
        origin: FailureOrigin,
        rejected_items: Vec<ItemReceipt>,
    },
    NotIssued {
        failure: ContextFailure,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EnqueueResult {
    Queued,
    Dropped(DropReason),
    Unsupported,
}

impl From<SendResult> for EnqueueResult {
    fn from(val: SendResult) -> Self {
        match val {
            SendResult::Queued => Self::Queued,
            SendResult::Dropped(reason) => Self::Dropped(reason),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitializeOffer {
    pub versions: NonEmptyVec<NonEmptyString>,
    pub installation_id: Id,
    pub host: HostIdentity,
    pub capabilities: Capabilities,
    pub grants: Grants,
    pub limits: Limits,
    pub auth: Option<AuthToken>,
}

impl InitializeOffer {
    pub(crate) fn into_params(self, connection_id: Id) -> InitializeParams {
        InitializeParams {
            versions: self.versions,
            installation_id: self.installation_id,
            connection_id,
            host: self.host,
            capabilities: self.capabilities,
            grants: self.grants,
            limits: self.limits,
            auth: self.auth,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ResolveInput {
    pub session_id: Id,
    pub model_request_id: Id,
    pub boundary: Boundary,
    pub generation: Counter,
    pub scope: Scope,
    pub cause_event_ids: Vec<Id>,
    pub input: Input,
    pub truncations: Vec<Truncation>,
    pub budget: Budget,
    pub timeout_ms: PositiveCounter,
}

impl ResolveInput {
    pub(crate) fn into_params(self, connection_id: Id) -> ResolveParams {
        ResolveParams {
            connection_id,
            session_id: self.session_id,
            model_request_id: self.model_request_id,
            boundary: self.boundary,
            generation: self.generation,
            scope: self.scope,
            cause_event_ids: self.cause_event_ids,
            input: self.input,
            truncations: self.truncations,
            budget: self.budget,
            timeout_ms: self.timeout_ms,
        }
    }
}

pub type Signal = Pin<Box<dyn Future<Output = ()> + Send>>;

pub struct ResolveOptions {
    pub signal: Option<Signal>,
    pub queue_timeout: Duration,
}

impl Default for ResolveOptions {
    fn default() -> Self {
        Self {
            signal: None,
            queue_timeout: DEFAULT_QUEUE_TIMEOUT,
        }
    }
}

impl fmt::Debug for ResolveOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolveOptions")
            .field("signal", &self.signal.is_some())
            .field("queue_timeout", &self.queue_timeout)
            .finish()
    }
}

#[derive(Clone)]
pub struct ClientOptions {
    pub initialize_timeout: Duration,
    pub max_pending: usize,
    pub max_records: usize,
    pub max_changes_per_second: usize,
    pub diagnostics: Option<Diagnostics>,
}

impl Default for ClientOptions {
    fn default() -> Self {
        Self {
            initialize_timeout: DEFAULT_INITIALIZE_TIMEOUT,
            max_pending: DEFAULT_MAX_PENDING,
            max_records: DEFAULT_MAX_RECORDS,
            max_changes_per_second: DEFAULT_MAX_CHANGES_PER_SECOND,
            diagnostics: None,
        }
    }
}

impl fmt::Debug for ClientOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientOptions")
            .field("initialize_timeout", &self.initialize_timeout)
            .field("max_pending", &self.max_pending)
            .field("max_records", &self.max_records)
            .field("max_changes_per_second", &self.max_changes_per_second)
            .field("diagnostics", &self.diagnostics.is_some())
            .finish()
    }
}

pub(crate) fn duration(val: Duration) -> Result<Duration, ConfigurationError> {
    if val < Duration::from_millis(1) || val > MAX_DURATION {
        return Err(ConfigurationError::InvalidDuration);
    }
    Ok(val)
}

pub(crate) fn capacity(val: usize) -> Result<usize, ConfigurationError> {
    if !(1..=MAX_CAPACITY).contains(&val) {
        return Err(ConfigurationError::InvalidDuration);
    }
    Ok(val)
}

pub(crate) fn requirements_met(
    manifest: &Manifest,
    boundaries: &[Boundary],
    profiles: &[Profile],
) -> bool {
    manifest
        .requires
        .boundaries
        .iter()
        .all(|b| boundaries.contains(b))
        && manifest
            .requires
            .profiles
            .iter()
            .all(|p| profiles.contains(p))
}
