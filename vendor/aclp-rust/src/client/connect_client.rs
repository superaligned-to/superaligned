use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::hash::{BuildHasher, RandomState};
use std::ops::ControlFlow;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Waker};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::Value;
use tokio::sync::{Notify, mpsc, oneshot, watch};
use tokio::task::JoinHandle;

use super::contract::{
    ClientOptions, ClientState, ClosureCause, ConfigurationError, ConnectError, ConnectionClosure,
    ContextFailure, DenialReason, EnqueueResult, InitializeOffer, MAX_CHANGE_LISTENERS,
    ResolveInput, ResolveOptions, ResolveOutcome, Signal, capacity, duration,
};
use super::negotiate::{negotiate, prepare_offer};
use super::pending_resolves::{PendingResolves, Waiter};
use crate::protocol::{
    ChangeParams, CloseReason, DecodedFrame, Event, EventParams, EventType, Id, IgnoreDiagnostic,
    JsonRpcVersion, KnownMessage, Manifest, MessageValidation, Method, NegotiatedConnection,
    PositiveCounter, Profile, ReceiptParams, RpcEnvelope, RpcNotification, Scope, ScopeKind,
    canonical_value, error_response, event_authorized, resolve_authorized, same_scope,
    validate_message,
};
use crate::stdio::{ClosureReason, Diagnostics, DropReason, MessageTransport};

const COMMAND_QUEUE_LEN: usize = 32;
const MAX_DIAGNOSTICS: usize = 100;
const CHANGE_WINDOW: Duration = Duration::from_secs(1);

pub type ChangeListener = Arc<dyn Fn(&ChangeParams) -> ControlFlow<()> + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ListenerKey(u64);

enum Command {
    Event(
        Event,
        oneshot::Sender<Result<EnqueueResult, ConfigurationError>>,
    ),
    Receipt(
        ReceiptParams,
        oneshot::Sender<Result<EnqueueResult, ConfigurationError>>,
    ),
    Close(oneshot::Sender<()>),
}

struct State {
    phase: ClientState,
    closure: Option<ConnectionClosure>,
    pending: PendingResolves,
    sessions: HashMap<Id, Option<Scope>>,
    ended: HashSet<Id>,
    changes: HashMap<Id, u64>,
    events: HashMap<Id, u64>,
    receipts: HashMap<Id, u64>,
    sequences: HashMap<Id, PositiveCounter>,
    listeners: Vec<(ListenerKey, ChangeListener)>,
    next_listener: u64,
    shutdown: bool,
    window_start: Instant,
    window_changes: usize,
}

struct Shared {
    conn: NegotiatedConnection,
    state: Mutex<State>,
    wake: Notify,
    closed: watch::Sender<Option<ConnectionClosure>>,
    hasher: RandomState,
    max_records: usize,
    max_changes: usize,
    diagnostics: Option<Diagnostics>,
    diagnosed: AtomicUsize,
}

pub struct ContextClient {
    shared: Arc<Shared>,
    cmds: mpsc::Sender<Command>,
    driver: JoinHandle<()>,
}

pub async fn connect_client(
    manifest: &Manifest,
    mut transport: MessageTransport,
    offer: InitializeOffer,
    opts: ClientOptions,
) -> Result<ContextClient, ConnectError> {
    let max_pending = capacity(opts.max_pending)?;
    let max_records = capacity(opts.max_records)?;
    let max_changes = capacity(opts.max_changes_per_second)?;
    let params = prepare_offer(manifest, offer)?;
    let conn = negotiate(manifest, &mut transport, &params, opts.initialize_timeout).await?;
    let max_inflight =
        usize::try_from(conn.limits.max_inflight_resolves.get()).unwrap_or(usize::MAX);
    let pending = PendingResolves::new(conn.connection_id.clone(), max_inflight, max_pending);
    let (closed, _) = watch::channel(None);
    let shared = Arc::new(Shared {
        conn,
        state: Mutex::new(State {
            phase: ClientState::Ready,
            closure: None,
            pending,
            sessions: HashMap::new(),
            ended: HashSet::new(),
            changes: HashMap::new(),
            events: HashMap::new(),
            receipts: HashMap::new(),
            sequences: HashMap::new(),
            listeners: Vec::new(),
            next_listener: 0,
            shutdown: false,
            window_start: Instant::now(),
            window_changes: 0,
        }),
        wake: Notify::new(),
        closed,
        hasher: RandomState::new(),
        max_records,
        max_changes,
        diagnostics: opts.diagnostics,
        diagnosed: AtomicUsize::new(0),
    });
    let (cmds, rx) = mpsc::channel(COMMAND_QUEUE_LEN);
    let driver = tokio::spawn(drive(Arc::clone(&shared), transport, rx));

    Ok(ContextClient {
        shared,
        cmds,
        driver,
    })
}

impl ContextClient {
    pub fn negotiated(&self) -> &NegotiatedConnection {
        &self.shared.conn
    }

    pub fn state(&self) -> ClientState {
        self.shared.lock().phase
    }

    pub fn closure(&self) -> Option<ConnectionClosure> {
        self.shared.lock().closure.clone()
    }

    pub async fn closed(&self) -> ConnectionClosure {
        let mut rx = self.shared.closed.subscribe();
        let closure = rx
            .wait_for(Option::is_some)
            .await
            .ok()
            .and_then(|c| c.clone());
        closure.unwrap_or_else(|| ConnectionClosure {
            connection_id: self.shared.conn.connection_id.clone(),
            cause: ClosureCause::Closed,
        })
    }

    pub fn on_changed(
        &self,
        listener: impl Fn(&ChangeParams) -> ControlFlow<()> + Send + Sync + 'static,
    ) -> Result<ListenerKey, ConfigurationError> {
        let mut st = self.shared.lock();
        let key = ListenerKey(st.next_listener);
        st.next_listener += 1;

        if st.phase != ClientState::Ready {
            return Ok(key);
        }

        if st.listeners.len() >= MAX_CHANGE_LISTENERS {
            return Err(ConfigurationError::ListenerLimit);
        }

        st.listeners.push((key, Arc::new(listener)));
        Ok(key)
    }

    pub fn off_changed(&self, key: ListenerKey) {
        self.shared.lock().listeners.retain(|(k, _)| *k != key);
    }

    pub fn resolve(
        &self,
        input: ResolveInput,
        opts: ResolveOptions,
    ) -> Result<impl Future<Output = ResolveOutcome> + Send + 'static, ConfigurationError> {
        let params = input.into_params(self.shared.conn.connection_id.clone());
        let timeout = duration(Duration::from_millis(params.timeout_ms.get()))?;
        let queue_timeout = duration(opts.queue_timeout)?;
        let mut signal = opts.signal;
        let aborted = signal.as_mut().is_some_and(|s| {
            s.as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_ready()
        });
        let admission = self.shared.admit(params, timeout, queue_timeout, aborted);
        let shared = Arc::clone(&self.shared);

        Ok(async move {
            match admission {
                Err(failure) => ResolveOutcome::NotIssued { failure },
                Ok(waiter) => wait(shared, waiter, signal).await,
            }
        })
    }

    pub fn bind_session(&self, session_id: Id, scope: Scope) -> Result<(), ConfigurationError> {
        let shared = &self.shared;
        let mut st = shared.lock();
        let bound = st.phase == ClientState::Ready
            && !st.ended.contains(&session_id)
            && (scope.kind != ScopeKind::Session || scope.id == session_id)
            && shared
                .conn
                .grants
                .scopes
                .iter()
                .any(|s| same_scope(s, &scope))
            && shared.observe(&mut st, &session_id, Some(&scope));

        if !bound {
            return Err(ConfigurationError::SessionBinding);
        }
        Ok(())
    }

    pub async fn notify_event(&self, event: Event) -> Result<EnqueueResult, ConfigurationError> {
        let (tx, rx) = oneshot::channel();
        if self.cmds.send(Command::Event(event, tx)).await.is_err() {
            return Ok(EnqueueResult::Dropped(DropReason::Closed));
        }
        rx.await
            .unwrap_or(Ok(EnqueueResult::Dropped(DropReason::Closed)))
    }

    pub async fn notify_receipt(
        &self,
        receipt: ReceiptParams,
    ) -> Result<EnqueueResult, ConfigurationError> {
        let (tx, rx) = oneshot::channel();
        if self.cmds.send(Command::Receipt(receipt, tx)).await.is_err() {
            return Ok(EnqueueResult::Dropped(DropReason::Closed));
        }
        rx.await
            .unwrap_or(Ok(EnqueueResult::Dropped(DropReason::Closed)))
    }

    #[cfg(feature = "host")]
    pub(crate) fn stop(&self) {
        self.shared.lock().pending.stop();
    }

    pub async fn close(&self) {
        let (tx, rx) = oneshot::channel();
        if self.cmds.send(Command::Close(tx)).await.is_ok() {
            let _ = rx.await;
        }
    }
}

impl Drop for ContextClient {
    fn drop(&mut self) {
        let mut st = self.shared.lock();
        self.shared.finish(&mut st, ClosureCause::Closed);
        drop(st);
        self.driver.abort();
    }
}

struct CancelOnDrop {
    shared: Arc<Shared>,
    id: Id,
    armed: bool,
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if self.armed {
            self.shared.fail(&self.id, ContextFailure::Cancelled);
        }
    }
}

async fn wait(shared: Arc<Shared>, mut waiter: Waiter, signal: Option<Signal>) -> ResolveOutcome {
    let closed = ResolveOutcome::NotIssued {
        failure: ContextFailure::Transport(ClosureCause::Closed),
    };
    let mut guard = CancelOnDrop {
        shared,
        id: waiter.id.clone(),
        armed: true,
    };
    let mut signal = signal.unwrap_or_else(|| Box::pin(std::future::pending()));

    loop {
        let deadline = *waiter.deadline.borrow_and_update();
        tokio::select! {
            biased;
            res = &mut waiter.result => {
                guard.armed = false;
                return res.unwrap_or(closed);
            }
            () = &mut signal => guard.shared.fail(&waiter.id, ContextFailure::Cancelled),
            () = tokio::time::sleep_until(deadline.into()) => guard.shared.expire(&waiter.id),
            changed = waiter.deadline.changed() => {
                if changed.is_err() {
                    guard.armed = false;
                    return (&mut waiter.result).await.unwrap_or(closed);
                }
            }
        }
    }
}

async fn drive(
    shared: Arc<Shared>,
    mut transport: MessageTransport,
    mut cmds: mpsc::Receiver<Command>,
) {
    let mut reading = true;

    loop {
        let (shutdown, release) = shared.flush(&transport);
        if shutdown && reading {
            transport.close_with(ClosureReason::ProtocolError).await;
            reading = false;
        }
        let release = async move {
            match release {
                Some(at) => tokio::time::sleep_until(at.into()).await,
                None => std::future::pending().await,
            }
        };

        tokio::select! {
            biased;
            cmd = cmds.recv() => match cmd {
                None => break,
                Some(Command::Event(event, reply)) => {
                    let _ = reply.send(shared.notify_event(&transport, event));
                }
                Some(Command::Receipt(receipt, reply)) => {
                    let _ = reply.send(shared.notify_receipt(&transport, receipt));
                }
                Some(Command::Close(reply)) => {
                    if shared.begin_close() && reading {
                        transport.close().await;
                        reading = false;
                    }
                    shared.finish(&mut shared.lock(), ClosureCause::Closed);
                    let _ = reply.send(());
                }
            },
            () = shared.wake.notified() => {}
            () = release => {}
            frame = transport.recv(), if reading => match frame {
                Some(frame) => shared.receive(&transport, frame),
                None => {
                    let closure = transport.closed().await;
                    shared.finish(&mut shared.lock(), ClosureCause::Transport(closure.reason));
                    reading = false;
                }
            },
        }
    }

    transport.close().await;
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn fingerprint(&self, val: &impl Serialize) -> u64 {
        let val = serde_json::to_value(val).unwrap_or(Value::Null);
        self.hasher.hash_one(canonical_value(&val))
    }

    fn diagnose(&self, code: &str) {
        if self.diagnosed.fetch_add(1, Ordering::Relaxed) >= MAX_DIAGNOSTICS {
            return;
        }
        if let Some(f) = &self.diagnostics {
            f(code);
        }
    }

    fn finish(&self, st: &mut State, cause: ClosureCause) {
        if st.closure.is_some() {
            return;
        }

        let closure = ConnectionClosure {
            connection_id: self.conn.connection_id.clone(),
            cause,
        };
        st.phase = ClientState::Closed;
        st.closure = Some(closure.clone());
        st.pending.close(cause);
        st.listeners.clear();
        st.sessions.clear();
        st.changes.clear();
        st.events.clear();
        st.receipts.clear();
        st.sequences.clear();
        st.ended.clear();
        self.closed.send_replace(Some(closure));
    }

    fn fence(&self, st: &mut State, cause: ClosureCause) {
        if st.phase != ClientState::Ready {
            return;
        }

        st.phase = ClientState::Closing;
        st.shutdown = true;
        st.pending.close(cause);
        self.finish(st, cause);
        self.wake.notify_one();
    }

    fn begin_close(&self) -> bool {
        let mut st = self.lock();
        if st.phase == ClientState::Closed {
            return false;
        }
        st.phase = ClientState::Closing;
        st.pending.close(ClosureCause::Closed);
        true
    }

    fn observe(&self, st: &mut State, id: &Id, scope: Option<&Scope>) -> bool {
        if !st.sessions.contains_key(id) && st.sessions.len() >= self.max_records {
            self.fence(st, ClosureCause::SessionLimit);
            return false;
        }

        let old = st.sessions.get(id).cloned().flatten();

        if let (Some(old), Some(scope)) = (&old, scope)
            && !same_scope(old, scope)
        {
            return false;
        }

        st.sessions.insert(id.clone(), scope.cloned().or(old));
        true
    }

    fn admit(
        &self,
        params: crate::protocol::ResolveParams,
        timeout: Duration,
        queue_timeout: Duration,
        aborted: bool,
    ) -> Result<Waiter, ContextFailure> {
        let mut st = self.lock();

        if !resolve_authorized(&params, &self.conn) || st.ended.contains(&params.session_id) {
            return Err(ContextFailure::Denied(DenialReason::UnauthorizedRequest));
        }

        if st.phase != ClientState::Ready {
            return Err(ContextFailure::Transport(ClosureCause::Closed));
        }

        if !self.observe(&mut st, &params.session_id, Some(&params.scope)) {
            return Err(ContextFailure::Denied(DenialReason::SessionBinding));
        }

        let waiter = st.pending.admit(params, timeout, queue_timeout, aborted)?;
        drop(st);
        self.wake.notify_one();
        Ok(waiter)
    }

    fn fail(&self, id: &Id, failure: ContextFailure) {
        self.lock().pending.fail(id, failure);
        self.wake.notify_one();
    }

    fn expire(&self, id: &Id) {
        self.lock().pending.expire(id);
        self.wake.notify_one();
    }

    fn flush(&self, transport: &MessageTransport) -> (bool, Option<Instant>) {
        let mut st = self.lock();
        let release = st.pending.release();
        st.pending.pump(transport);
        (std::mem::take(&mut st.shutdown), release)
    }

    fn receive(&self, transport: &MessageTransport, frame: DecodedFrame) {
        if matches!(
            frame.message,
            RpcEnvelope::Success(_) | RpcEnvelope::Error(_)
        ) {
            let mut st = self.lock();
            if st.phase == ClientState::Ready {
                st.pending.response(&frame);
            }
            return;
        }

        if self.lock().phase != ClientState::Ready {
            return;
        }

        let raw = serde_json::to_value(&frame.message).unwrap_or(Value::Null);

        match validate_message(&raw) {
            MessageValidation::Close { reason } => {
                let cause = match reason {
                    CloseReason::InvalidEnvelope => ClosureCause::InvalidEnvelope,
                    CloseReason::InvalidChange => ClosureCause::InvalidChange,
                };
                self.fence(&mut self.lock(), cause);
            }
            MessageValidation::Valid { message, .. } => {
                if let KnownMessage::ContextChanged(change) = *message {
                    self.changed(change);
                }
            }
            MessageValidation::Reject { id, code } => {
                let reply = error_response(Some(id), code, "Unsupported request");
                if transport.send(&RpcEnvelope::Error(reply)).is_err() {
                    self.fence(&mut self.lock(), ClosureCause::OutboundFrame);
                }
            }
            MessageValidation::Ignore {
                diagnostic: Some(IgnoreDiagnostic::InvalidNotification),
            } => self.diagnose("invalid_notification"),
            MessageValidation::Ignore { diagnostic: None } | MessageValidation::Response(_) => {}
        }
    }

    fn changed(&self, change: ChangeParams) {
        let listeners: Vec<ChangeListener> = {
            let mut st = self.lock();
            let valid = st.phase == ClientState::Ready
                && self.conn.profiles.contains(&Profile::ChangesV1)
                && change.connection_id == self.conn.connection_id
                && st.sessions.contains_key(&change.session_id)
                && !st.ended.contains(&change.session_id);

            if !valid {
                self.fence(&mut st, ClosureCause::InvalidChange);
                return;
            }

            let hash = self.fingerprint(&change);

            if let Some(prev) = st.changes.get(&change.change_id) {
                if *prev != hash {
                    self.fence(&mut st, ClosureCause::ChangedDuplicate);
                }
                return;
            }

            let now = Instant::now();
            if now.duration_since(st.window_start) >= CHANGE_WINDOW {
                st.window_start = now;
                st.window_changes = 0;
            }
            st.window_changes += 1;

            if st.window_changes > self.max_changes || st.changes.len() >= self.max_records {
                self.fence(&mut st, ClosureCause::ChangeLimit);
                return;
            }

            st.changes.insert(change.change_id.clone(), hash);
            st.listeners.iter().map(|(_, l)| Arc::clone(l)).collect()
        };

        for listener in listeners {
            let accepted = catch_unwind(AssertUnwindSafe(|| listener(&change)))
                .is_ok_and(|flow| flow.is_continue());

            if !accepted {
                self.diagnose("change_listener_error");
                self.fence(&mut self.lock(), ClosureCause::ChangeListener);
                return;
            }
        }

        self.lock().pending.stale(&change.session_id);
    }

    fn notify_event(
        &self,
        transport: &MessageTransport,
        event: Event,
    ) -> Result<EnqueueResult, ConfigurationError> {
        event
            .validate()
            .map_err(|_| ConfigurationError::InvalidConfiguration)?;

        if !self.conn.profiles.contains(&Profile::EventsV1) {
            return Ok(EnqueueResult::Unsupported);
        }

        let mut st = self.lock();
        let session = event.session_id.clone();
        let binding = st.sessions.get(&session).and_then(Option::as_ref);

        if !event_authorized(&event, &self.conn, binding) {
            return Err(ConfigurationError::EventDenied);
        }

        if st.phase != ClientState::Ready {
            return Ok(EnqueueResult::Dropped(DropReason::Closed));
        }

        let hash = self.fingerprint(&event);

        if let Some(prev) = st.events.get(&event.event_id) {
            if *prev != hash {
                return Err(ConfigurationError::EventDuplicate);
            }
            return Ok(EnqueueResult::Queued);
        }

        let stale_sequence = st
            .sequences
            .get(&session)
            .is_some_and(|prev| event.sequence <= *prev);

        if st.ended.contains(&session) || stale_sequence {
            return Err(ConfigurationError::EventSequence);
        }

        if st.events.len() >= self.max_records || !self.observe(&mut st, &session, None) {
            self.fence(&mut st, ClosureCause::EventLimit);
            return Ok(EnqueueResult::Dropped(DropReason::Closed));
        }

        let event_id = event.event_id.clone();
        let sequence = event.sequence;
        let ended = event.event_type == EventType::SessionEnded;
        let params = EventParams {
            connection_id: self.conn.connection_id.clone(),
            event,
        };
        let res = send(transport, Method::EventsNotify, &params)?;

        if res == EnqueueResult::Queued {
            st.events.insert(event_id, hash);
            st.sequences.insert(session.clone(), sequence);

            if ended {
                st.pending.stale(&session);
                st.ended.insert(session);
            }
        }

        Ok(res)
    }

    fn notify_receipt(
        &self,
        transport: &MessageTransport,
        receipt: ReceiptParams,
    ) -> Result<EnqueueResult, ConfigurationError> {
        receipt
            .validate()
            .map_err(|_| ConfigurationError::InvalidConfiguration)?;
        let mut st = self.lock();

        if st.phase != ClientState::Ready {
            return Ok(EnqueueResult::Dropped(DropReason::Closed));
        }

        if receipt.connection_id != self.conn.connection_id
            || !st.sessions.contains_key(&receipt.session_id)
        {
            return Err(ConfigurationError::ReceiptConnection);
        }

        let hash = self.fingerprint(&receipt);

        if let Some(prev) = st.receipts.get(&receipt.receipt_id) {
            if *prev != hash {
                return Err(ConfigurationError::ReceiptDuplicate);
            }
            return Ok(EnqueueResult::Queued);
        }

        if st.receipts.len() >= self.max_records {
            self.fence(&mut st, ClosureCause::ReceiptLimit);
            return Ok(EnqueueResult::Dropped(DropReason::Closed));
        }

        let res = send(transport, Method::Receipt, &receipt)?;

        if res == EnqueueResult::Queued {
            st.receipts.insert(receipt.receipt_id.clone(), hash);
        }

        Ok(res)
    }
}

fn send(
    transport: &MessageTransport,
    method: Method,
    params: &impl Serialize,
) -> Result<EnqueueResult, ConfigurationError> {
    let params =
        serde_json::to_value(params).map_err(|_| ConfigurationError::InvalidConfiguration)?;
    let msg = RpcEnvelope::Notification(RpcNotification {
        jsonrpc: JsonRpcVersion::V2,
        method: method.as_str().to_owned(),
        params: Some(params),
    });
    transport
        .send(&msg)
        .map(EnqueueResult::from)
        .map_err(|_| ConfigurationError::InvalidConfiguration)
}
