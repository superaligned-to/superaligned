use std::collections::HashMap;
use std::hash::RandomState;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinSet;

use super::handle_resolve::{Start, Workers, auth_failure, auth_required_data, failure};
use super::server_contract::{ChangeResult, Handler, ServerError, ServerOptions, SessionChange};
use super::session_events::{FenceCode, Sessions, digest};
use crate::protocol::{
    AuthRequiredData, ChangeParams, CloseReason, DecodedFrame, ErrorCode, EventParams, EventType,
    Id, InitializeParams, InitializeResult, JsonRpcVersion, KnownMessage, Limits,
    MessageValidation, Method, NegotiatedConnection, NonEmptyString, Profile, ReceiptParams,
    ResolveParams, RpcEnvelope, RpcNotification, RpcSuccessResponse, event_authorized,
    resolve_authorized, validate_message,
};
use crate::stdio::{
    self, ClosureReason, DropReason, MessageTransport, SendResult, StdioError, StreamOptions,
    TransportClosure, TransportLimits,
};

const FENCE_LINGER: Duration = Duration::from_millis(100);
const MAX_DIAGNOSTICS: usize = 100;
const MAX_TIMEOUT_MS: u64 = 2_147_483_647;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Idle,
    Serving,
    Done,
}

#[derive(Debug)]
enum Command {
    Changed(
        SessionChange,
        oneshot::Sender<Result<ChangeResult, ServerError>>,
    ),
    Close,
}

#[derive(Debug)]
pub(crate) enum Msg {
    Authenticated { accepted: bool },
    Expired(Id),
    Finished { id: Id, response: RpcEnvelope },
    EventDone { session: Id, ok: bool },
    ReceiptDone { ok: bool },
}

#[derive(Debug)]
pub(crate) struct Report {
    tx: mpsc::UnboundedSender<Msg>,
    msg: Option<Msg>,
}

impl Report {
    pub(crate) fn set(&mut self, msg: Msg) {
        self.msg = Some(msg);
    }

    pub(crate) fn notify(&self, msg: Msg) {
        let _ = self.tx.send(msg);
    }
}

impl Drop for Report {
    fn drop(&mut self) {
        if let Some(msg) = self.msg.take() {
            let _ = self.tx.send(msg);
        }
    }
}

pub(crate) struct Tasks<H> {
    pub(crate) handler: Arc<H>,
    pub(crate) set: JoinSet<()>,
    tx: mpsc::UnboundedSender<Msg>,
}

impl<H> Tasks<H> {
    pub(crate) fn report(&self, msg: Msg) -> Report {
        Report {
            tx: self.tx.clone(),
            msg: Some(msg),
        }
    }
}

pub struct Server<H> {
    opts: ServerOptions,
    max_workers: usize,
    handler: Arc<H>,
    cmd_tx: mpsc::UnboundedSender<Command>,
    cmd_rx: mpsc::UnboundedReceiver<Command>,
    phase: watch::Sender<Phase>,
}

#[derive(Debug, Clone)]
pub struct ServerHandle {
    cmds: mpsc::UnboundedSender<Command>,
    phase: watch::Receiver<Phase>,
}

impl ServerHandle {
    pub async fn changed(&self, change: SessionChange) -> Result<ChangeResult, ServerError> {
        let closed = Ok(ChangeResult::Fenced(DropReason::Closed));
        if *self.phase.borrow() != Phase::Serving {
            return closed;
        }
        let (reply, rx) = oneshot::channel();
        if self.cmds.send(Command::Changed(change, reply)).is_err() {
            return closed;
        }
        rx.await.unwrap_or(closed)
    }

    pub async fn close(&self) {
        let mut phase = self.phase.clone();
        if *phase.borrow() != Phase::Serving {
            return;
        }
        let _ = self.cmds.send(Command::Close);
        let _ = phase.wait_for(|p| *p == Phase::Done).await;
    }
}

impl<H: Handler> Server<H> {
    pub fn new(opts: ServerOptions, handler: H) -> Result<Self, ServerError> {
        let max_workers = opts.validate()?;
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        Ok(Self {
            opts,
            max_workers,
            handler: Arc::new(handler),
            cmd_tx,
            cmd_rx,
            phase: watch::channel(Phase::Idle).0,
        })
    }

    pub fn handle(&self) -> ServerHandle {
        ServerHandle {
            cmds: self.cmd_tx.clone(),
            phase: self.phase.subscribe(),
        }
    }

    pub async fn serve_stdio(self) -> Result<TransportClosure, StdioError> {
        let transport = stdio::serve_stdio(StreamOptions::default())?;
        Ok(self.serve(transport).await)
    }

    pub async fn serve(self, mut transport: MessageTransport) -> TransportClosure {
        let Self {
            opts,
            max_workers,
            handler,
            cmd_tx,
            mut cmd_rx,
            phase,
        } = self;
        drop(cmd_tx);
        phase.send_replace(Phase::Serving);

        let (tx, mut rx) = mpsc::unbounded_channel();
        let grace = opts.drain_grace;
        let mut conn = Conn::new(opts, max_workers, handler, tx);
        let mut cmds_open = true;

        while conn.state == State::Open {
            tokio::select! {
                frame = transport.recv() => match frame {
                    // Clean EOF can be recorded after decoded frames have been queued.
                    Some(f) if transport.closure().is_none_or(|c| c.reason == ClosureReason::Eof) => {
                        conn.frame(&transport, f);
                    }
                    _ => conn.finish(
                        if transport.closure().is_none_or(|c| c.reason == ClosureReason::Eof) {
                            State::Ended
                        } else {
                            State::Closed
                        },
                    ),
                },
                Some(msg) = rx.recv() => conn.on_msg(&transport, msg),
                cmd = cmd_rx.recv(), if cmds_open => match cmd {
                    Some(Command::Changed(change, reply)) => {
                        let _ = reply.send(conn.changed(&transport, change));
                    }
                    Some(Command::Close) => conn.finish(State::Closed),
                    None => cmds_open = false,
                },
                Some(_) = conn.rt.set.join_next(), if !conn.rt.set.is_empty() => {}
            }
        }

        if let State::Fenced(reason) = conn.state {
            let _ = tokio::time::timeout(FENCE_LINGER, transport.closed()).await;
            transport.close_with(reason).await;
        } else {
            transport.close().await;
        }

        let tasks = &mut conn.rt.set;
        let _ = tokio::time::timeout(grace, async {
            loop {
                tokio::select! {
                    t = tasks.join_next() => if t.is_none() { break },
                    cmd = cmd_rx.recv(), if cmds_open => match cmd {
                        Some(Command::Changed(_, reply)) => {
                            let _ = reply.send(Ok(ChangeResult::Fenced(DropReason::Closed)));
                        }
                        Some(Command::Close) => break,
                        None => cmds_open = false,
                    },
                }
            }
        })
        .await;
        conn.sessions.close();
        conn.rt.set.shutdown().await;
        phase.send_replace(Phase::Done);

        transport
            .closure()
            .unwrap_or(TransportClosure::new(ClosureReason::Closed))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Open,
    Ended,
    Closed,
    Fenced(ClosureReason),
}

struct Pending {
    id: Id,
    offer: InitializeParams,
    version: NonEmptyString,
    profiles: Vec<Profile>,
}

struct Conn<H> {
    opts: ServerOptions,
    rt: Tasks<H>,
    state: State,
    initialized: bool,
    pending: Option<Pending>,
    connection: Option<Arc<NegotiatedConnection>>,
    access_token: Option<Arc<NonEmptyString>>,
    auth: Option<Arc<AuthRequiredData>>,
    workers: Workers,
    sessions: Sessions,
    requests: HashMap<Id, Option<(Id, Id)>>,
    changes: HashMap<Id, u64>,
    hasher: RandomState,
    diagnostics: usize,
}

fn close_code(reason: CloseReason) -> FenceCode {
    match reason {
        CloseReason::InvalidEnvelope => "invalid_envelope",
        CloseReason::InvalidChange => "invalid_change",
    }
}

fn drop_code(reason: DropReason) -> FenceCode {
    match reason {
        DropReason::Closed => "closed",
        DropReason::QueueFull => "queue_full",
    }
}

impl<H: Handler> Conn<H> {
    fn new(
        opts: ServerOptions,
        max_workers: usize,
        handler: Arc<H>,
        tx: mpsc::UnboundedSender<Msg>,
    ) -> Self {
        let sessions = Sessions::new(
            opts.max_records,
            opts.max_event_queue,
            opts.max_event_workers,
            opts.max_receipt_queue,
        );
        Self {
            auth: opts.auth.as_ref().map(|a| Arc::new(auth_required_data(a))),
            opts,
            rt: Tasks {
                handler,
                set: JoinSet::new(),
                tx,
            },
            state: State::Open,
            initialized: false,
            pending: None,
            connection: None,
            access_token: None,
            workers: Workers::new(max_workers),
            sessions,
            requests: HashMap::new(),
            changes: HashMap::new(),
            hasher: RandomState::new(),
            diagnostics: 0,
        }
    }

    fn diagnose(&mut self, code: &str) {
        if self.diagnostics >= MAX_DIAGNOSTICS {
            return;
        }
        self.diagnostics += 1;
        if let Some(f) = &self.opts.diagnostics {
            f(code);
        }
    }

    fn finish(&mut self, state: State) {
        if self.state != State::Open {
            return;
        }
        self.state = state;
        self.workers.close();
        if state != State::Ended {
            self.sessions.close();
        }
        self.requests.clear();
        self.changes.clear();
        self.pending = None;
    }

    fn fence(&mut self, code: FenceCode) {
        self.diagnose(code);
        let reason = match code {
            "queue_full" => ClosureReason::QueueFull,
            _ => ClosureReason::ProtocolError,
        };
        self.finish(State::Fenced(reason));
    }

    fn send(&mut self, t: &MessageTransport, msg: RpcEnvelope) {
        if self.state != State::Open {
            return;
        }
        match t.send(&msg) {
            Ok(SendResult::Queued) => {}
            Ok(SendResult::Dropped(reason)) => self.fence(drop_code(reason)),
            Err(_) => self.fence("outbound_frame"),
        }
    }

    fn error(&mut self, t: &MessageTransport, id: &Id, code: ErrorCode) {
        self.send(t, failure(id, code, "Request failed"));
    }

    fn auth_required(&mut self, t: &MessageTransport, id: &Id) {
        let msg = match &self.auth {
            Some(data) => auth_failure(id, data),
            None => failure(id, ErrorCode::Unsupported, "Request failed"),
        };
        self.send(t, msg);
    }

    fn frame(&mut self, t: &MessageTransport, frame: DecodedFrame) {
        if let RpcEnvelope::Request(req) = &frame.message {
            if self.requests.contains_key(&req.id) || self.requests.len() >= self.opts.max_records {
                return self.fence("request_id_limit");
            }
            self.requests.insert(req.id.clone(), None);
        }

        let Ok(raw) = serde_json::to_value(&frame.message) else {
            return self.fence("invalid_envelope");
        };
        match validate_message(&raw) {
            MessageValidation::Close { reason } => self.fence(close_code(reason)),
            MessageValidation::Reject { id, code } => self.error(t, &id, code),
            MessageValidation::Ignore {
                diagnostic: Some(_),
            } => self.diagnose("invalid_notification"),
            MessageValidation::Ignore { diagnostic: None } | MessageValidation::Response(_) => {}
            MessageValidation::Valid { message, id } => self.dispatch(t, *message, id),
        }
    }

    fn dispatch(&mut self, t: &MessageTransport, msg: KnownMessage, id: Option<Id>) {
        if let KnownMessage::Initialize(offer) = msg {
            if let Some(id) = id {
                self.initialize(t, id, offer);
            }
            return;
        }

        let Some(conn) = self.connection.clone() else {
            match id {
                Some(id) => self.error(t, &id, ErrorCode::NotInitialized),
                None => self.diagnose("not_initialized"),
            }
            return;
        };

        match (msg, id) {
            (KnownMessage::Resolve(params), Some(id)) => self.resolve(t, &conn, id, params),
            (KnownMessage::EventsNotify(params), _) => self.event(t, &conn, params),
            (KnownMessage::Receipt(params), _) => self.receipt(&conn, params),
            (KnownMessage::ContextChanged(_), _) => self.fence("wrong_direction"),
            _ => {}
        }
    }

    fn initialize(&mut self, t: &MessageTransport, id: Id, offer: InitializeParams) {
        if self.initialized {
            return self.error(t, &id, ErrorCode::InvalidParams);
        }
        self.initialized = true;

        let version = offer
            .versions
            .iter()
            .find(|v| self.opts.versions.iter().any(|s| s == v.as_str()))
            .cloned();
        let Some(version) = version else {
            self.error(t, &id, ErrorCode::Unsupported);
            return self.fence("unsupported_version");
        };

        let profiles: Vec<Profile> = offer
            .capabilities
            .profiles
            .iter()
            .copied()
            .filter(|p| self.opts.profiles.contains(p))
            .collect();
        let pending = Pending {
            id,
            offer,
            version,
            profiles,
        };

        if self.opts.auth.is_none() || !pending.profiles.contains(&Profile::AuthV1) {
            return self.accept(t, pending, None);
        }
        let Some(token) = pending.offer.auth.as_ref().map(|a| a.access_token.clone()) else {
            self.auth_required(t, &pending.id);
            return self.fence("auth_required");
        };

        let handler = Arc::clone(&self.rt.handler);
        let mut report = self.rt.report(Msg::Authenticated { accepted: false });
        self.pending = Some(pending);
        self.rt.set.spawn(async move {
            let accepted = handler.authenticate(token.as_str()).await;
            report.set(Msg::Authenticated { accepted });
        });
    }

    fn authenticated(&mut self, t: &MessageTransport, accepted: bool) {
        let Some(pending) = self.pending.take() else {
            return;
        };
        if !accepted {
            self.auth_required(t, &pending.id);
            return self.fence("auth_required");
        }
        let token = pending
            .offer
            .auth
            .as_ref()
            .map(|a| Arc::new(a.access_token.clone()));
        self.accept(t, pending, token);
    }

    fn accept(&mut self, t: &MessageTransport, p: Pending, token: Option<Arc<NonEmptyString>>) {
        let offer = p.offer;
        let limits = Limits {
            max_frame_bytes: offer
                .limits
                .max_frame_bytes
                .min(self.opts.limits.max_frame_bytes),
            max_inflight_resolves: offer
                .limits
                .max_inflight_resolves
                .min(self.opts.limits.max_inflight_resolves),
        };
        let result = InitializeResult {
            version: p.version.clone(),
            server: self.opts.identity.clone(),
            profiles: p.profiles.clone(),
            limits,
        };
        self.connection = Some(Arc::new(NegotiatedConnection {
            connection_id: offer.connection_id,
            installation_id: offer.installation_id,
            version: p.version.into(),
            server: self.opts.identity.clone(),
            grants: offer.grants,
            boundaries: offer.capabilities.boundaries,
            profiles: p.profiles,
            limits,
            residency: offer.capabilities.residency,
        }));
        self.access_token = token;

        let Ok(result) = serde_json::to_value(&result) else {
            return self.fence("outbound_frame");
        };
        self.send(
            t,
            RpcEnvelope::Success(RpcSuccessResponse {
                jsonrpc: JsonRpcVersion::V2,
                id: p.id,
                result,
            }),
        );

        if self.state != State::Open {
            return;
        }
        let max_frame_bytes = usize::try_from(limits.max_frame_bytes.get()).unwrap_or(usize::MAX);
        if t.set_limits(TransportLimits { max_frame_bytes }).is_err() {
            self.fence("invalid_limits");
        }
    }

    fn resolve(
        &mut self,
        t: &MessageTransport,
        conn: &Arc<NegotiatedConnection>,
        id: Id,
        params: ResolveParams,
    ) {
        self.requests.insert(
            id.clone(),
            Some((params.session_id.clone(), params.model_request_id.clone())),
        );
        if !resolve_authorized(&params, conn) {
            return self.error(t, &id, ErrorCode::ScopeDenied);
        }
        if params.timeout_ms.get() > MAX_TIMEOUT_MS {
            return self.error(t, &id, ErrorCode::ResourceExhausted);
        }

        let events = match self.sessions.admit(&params.session_id, &params.scope) {
            Err(code) => return self.fence(code),
            Ok(None) => return self.error(t, &id, ErrorCode::ScopeDenied),
            Ok(Some(events)) => events,
        };
        let auth = self
            .auth
            .clone()
            .filter(|_| conn.profiles.contains(&Profile::AuthV1));
        let job = Start {
            id: id.clone(),
            request: params,
            connection: Arc::clone(conn),
            access_token: self.access_token.clone(),
            auth,
        };
        if !self.workers.start(&mut self.rt, job, events) {
            self.send(
                t,
                failure(&id, ErrorCode::ResourceExhausted, "Resolve failed"),
            );
        }
    }

    fn event(&mut self, t: &MessageTransport, conn: &Arc<NegotiatedConnection>, p: EventParams) {
        let authorized = p.connection_id == conn.connection_id
            && conn
                .grants
                .scopes
                .iter()
                .any(|s| event_authorized(&p.event, conn, Some(s)));
        if !authorized {
            return self.diagnose("event_denied");
        }

        let ended = p.event.event_type == EventType::SessionEnded;
        let session = p.event.session_id.clone();
        match self.sessions.event(&mut self.rt, p.event, conn) {
            Err(code) => self.fence(code),
            Ok(true) if ended => {
                for msg in self.workers.end_session(&session) {
                    self.send(t, msg);
                }
            }
            Ok(_) => {}
        }
    }

    fn receipt(&mut self, conn: &NegotiatedConnection, p: ReceiptParams) {
        let correlated = p.connection_id == conn.connection_id
            && matches!(
                self.requests.get(&p.resolve_request_id),
                Some(Some((s, m))) if *s == p.session_id && *m == p.model_request_id
            );
        if !correlated {
            return self.diagnose("receipt_denied");
        }
        match self.sessions.receipt(&mut self.rt, p) {
            Err(code) => self.fence(code),
            Ok(false) => self.diagnose("receipt_queue_full"),
            Ok(true) => {}
        }
    }

    fn on_msg(&mut self, t: &MessageTransport, msg: Msg) {
        match msg {
            Msg::Authenticated { accepted } => self.authenticated(t, accepted),
            Msg::Expired(id) => {
                if let Some(msg) = self.workers.stop(&id, ErrorCode::DeadlineExceeded) {
                    self.send(t, msg);
                }
            }
            Msg::Finished { id, response } => {
                if let Some(msg) = self.workers.finished(&id, response) {
                    self.send(t, msg);
                }
            }
            Msg::EventDone { session, ok } => {
                self.sessions.event_done(&session);
                if !ok {
                    self.fence("event_handler_error");
                }
            }
            Msg::ReceiptDone { ok } => {
                self.sessions.receipt_done();
                if !ok {
                    self.diagnose("receipt_handler_error");
                }
            }
        }
    }

    fn changed(
        &mut self,
        t: &MessageTransport,
        change: SessionChange,
    ) -> Result<ChangeResult, ServerError> {
        let closed = ChangeResult::Fenced(DropReason::Closed);
        let (State::Open, Some(conn)) = (self.state, self.connection.clone()) else {
            return Ok(closed);
        };
        if !conn.profiles.contains(&Profile::ChangesV1) {
            return Ok(ChangeResult::Unsupported);
        }
        if !self.sessions.seen(&change.session_id) {
            return Err(ServerError::UnobservedSession);
        }

        let wire = ChangeParams {
            connection_id: conn.connection_id.clone(),
            change_id: change.change_id,
            session_id: change.session_id,
            invalidated: change.invalidated,
        };
        let hash = digest(&self.hasher, &wire);
        if let Some(old) = self.changes.get(&wire.change_id) {
            if *old == hash {
                return Ok(ChangeResult::Coalesced);
            }
            self.fence("changed_duplicate");
            return Ok(closed);
        }
        if self.changes.len() >= self.opts.max_records {
            self.fence("change_limit");
            return Ok(closed);
        }

        let Ok(params) = serde_json::to_value(&wire) else {
            self.fence("invalid_change_frame");
            return Ok(closed);
        };
        let msg = RpcEnvelope::Notification(RpcNotification {
            jsonrpc: JsonRpcVersion::V2,
            method: Method::ContextChanged.as_str().to_owned(),
            params: Some(params),
        });
        match t.send(&msg) {
            Ok(SendResult::Queued) if t.closure().is_some() => {
                self.finish(State::Ended);
                Ok(closed)
            }
            Ok(SendResult::Queued) => {
                self.changes.insert(wire.change_id, hash);
                Ok(ChangeResult::Queued)
            }
            Ok(SendResult::Dropped(reason)) => {
                self.fence(drop_code(reason));
                Ok(ChangeResult::Fenced(reason))
            }
            Err(_) => {
                self.fence("invalid_change_frame");
                Ok(closed)
            }
        }
    }
}
