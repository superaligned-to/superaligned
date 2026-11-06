use std::fmt;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
use tokio::time::Instant;

use crate::protocol::{
    AuthMetadata, Event, Id, Item, Limits, NegotiatedConnection, NonEmptyString, PROTOCOL_VERSION,
    Profile, ReceiptParams, ResolveParams, ServerIdentity,
};
use crate::stdio::{Diagnostics, DropReason};

pub const DEFAULT_MAX_RECORDS: usize = 10_000;
pub const DEFAULT_DRAIN_GRACE: Duration = Duration::from_secs(1);
pub const DEFAULT_MAX_EVENT_QUEUE: usize = 32;
pub const DEFAULT_MAX_EVENT_WORKERS: usize = 128;
pub const DEFAULT_MAX_RECEIPT_QUEUE: usize = 32;
pub const MAX_LIMIT: usize = 2_147_483_647;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum ServerError {
    #[error("invalid_configuration")]
    InvalidConfiguration,
    #[error("invalid_limit")]
    InvalidLimit,
    #[error("unobserved_session")]
    UnobservedSession,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum HandlerError {
    #[error("auth_required")]
    AuthRequired,
    #[error("handler_failed")]
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ChangeResult {
    Queued,
    Coalesced,
    Fenced(DropReason),
    Unsupported,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionChange {
    pub change_id: Id,
    pub session_id: Id,
    pub invalidated: Vec<Id>,
}

#[derive(Debug, Clone)]
pub struct Signal(watch::Receiver<bool>);

impl Signal {
    pub(crate) fn new(rx: watch::Receiver<bool>) -> Self {
        Self(rx)
    }

    pub fn is_cancelled(&self) -> bool {
        *self.0.borrow() || self.0.has_changed().is_err()
    }

    pub async fn cancelled(&self) {
        let mut rx = self.0.clone();
        let _ = rx.wait_for(|v| *v).await;
    }
}

pub struct ResolveContext {
    pub(crate) connection: Arc<NegotiatedConnection>,
    pub(crate) request: Arc<ResolveParams>,
    pub(crate) signal: Signal,
    pub(crate) deadline: Instant,
    pub(crate) access_token: Option<Arc<NonEmptyString>>,
}

impl ResolveContext {
    pub fn connection(&self) -> &NegotiatedConnection {
        &self.connection
    }

    pub fn request(&self) -> &ResolveParams {
        &self.request
    }

    pub fn signal(&self) -> &Signal {
        &self.signal
    }

    pub fn remaining(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }

    pub fn access_token(&self) -> Option<&str> {
        self.access_token.as_deref().map(NonEmptyString::as_str)
    }
}

impl fmt::Debug for ResolveContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolveContext")
            .field("connection", &self.connection)
            .field("request", &self.request)
            .field("signal", &self.signal)
            .field("deadline", &self.deadline)
            .field(
                "access_token",
                &self.access_token.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

#[derive(Debug, Clone)]
pub struct EventContext {
    pub(crate) connection: Arc<NegotiatedConnection>,
    pub(crate) signal: Signal,
}

impl EventContext {
    pub fn connection(&self) -> &NegotiatedConnection {
        &self.connection
    }

    pub fn signal(&self) -> &Signal {
        &self.signal
    }
}

pub trait Handler: Send + Sync + 'static {
    fn resolve(
        &self,
        ctx: ResolveContext,
    ) -> impl Future<Output = Result<Vec<Item>, HandlerError>> + Send;

    fn on_event(
        &self,
        _event: Event,
        _ctx: EventContext,
    ) -> impl Future<Output = Result<(), HandlerError>> + Send {
        async { Ok(()) }
    }

    fn on_receipt(
        &self,
        _receipt: ReceiptParams,
    ) -> impl Future<Output = Result<(), HandlerError>> + Send {
        async { Ok(()) }
    }

    fn authenticate(&self, _token: &str) -> impl Future<Output = bool> + Send {
        async { false }
    }
}

#[derive(Clone)]
pub struct ServerOptions {
    pub identity: ServerIdentity,
    pub versions: Vec<String>,
    pub profiles: Vec<Profile>,
    pub limits: Limits,
    pub auth: Option<AuthMetadata>,
    pub max_records: usize,
    pub max_event_queue: usize,
    pub max_event_workers: usize,
    pub max_receipt_queue: usize,
    pub max_resolve_workers: Option<usize>,
    pub drain_grace: Duration,
    pub diagnostics: Option<Diagnostics>,
}

impl ServerOptions {
    pub fn new(identity: ServerIdentity, limits: Limits) -> Self {
        Self {
            identity,
            versions: vec![PROTOCOL_VERSION.to_owned()],
            profiles: Vec::new(),
            limits,
            auth: None,
            max_records: DEFAULT_MAX_RECORDS,
            max_event_queue: DEFAULT_MAX_EVENT_QUEUE,
            max_event_workers: DEFAULT_MAX_EVENT_WORKERS,
            max_receipt_queue: DEFAULT_MAX_RECEIPT_QUEUE,
            max_resolve_workers: None,
            drain_grace: DEFAULT_DRAIN_GRACE,
            diagnostics: None,
        }
    }

    pub(crate) fn validate(&self) -> Result<usize, ServerError> {
        if self.versions.is_empty() || self.versions.iter().any(String::is_empty) {
            return Err(ServerError::InvalidConfiguration);
        }
        if self.auth.is_some() && !self.profiles.contains(&Profile::AuthV1) {
            return Err(ServerError::InvalidConfiguration);
        }
        for val in [
            self.max_records,
            self.max_event_queue,
            self.max_event_workers,
            self.max_receipt_queue,
        ] {
            positive(val)?;
        }
        let workers = match self.max_resolve_workers {
            Some(val) => val,
            None => usize::try_from(self.limits.max_inflight_resolves.get())
                .map_err(|_| ServerError::InvalidLimit)?,
        };
        positive(workers)
    }
}

impl fmt::Debug for ServerOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerOptions")
            .field("identity", &self.identity)
            .field("versions", &self.versions)
            .field("profiles", &self.profiles)
            .field("limits", &self.limits)
            .field("auth", &self.auth)
            .field("max_records", &self.max_records)
            .field("max_event_queue", &self.max_event_queue)
            .field("max_event_workers", &self.max_event_workers)
            .field("max_receipt_queue", &self.max_receipt_queue)
            .field("max_resolve_workers", &self.max_resolve_workers)
            .field("drain_grace", &self.drain_grace)
            .field("diagnostics", &self.diagnostics.is_some())
            .finish()
    }
}

fn positive(val: usize) -> Result<usize, ServerError> {
    if !(1..=MAX_LIMIT).contains(&val) {
        return Err(ServerError::InvalidLimit);
    }
    Ok(val)
}
