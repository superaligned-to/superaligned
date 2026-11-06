use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Waker};
use std::time::Duration;

use tokio::task::{JoinHandle, JoinSet};
use tokio::time::Instant;

use super::abort::Abort;
use super::accounting_workers::AccountingWorkers;
use super::host_contract::{
    AttemptOptions, AttemptResult, HostError, HostOptions, ModelAttemptInput, duration,
};
use super::model_adapter::{DispatchDisposition, ModelAdapter};
use super::project_input::project_input;
use super::provider_lifecycle::{
    HostState, Provider, SessionEntry, SharedState, is_abandoned, lock, subscribe,
};
use super::receipt_ledger::{Contribution, make_receipt};
use super::select_items::{
    Control, Prepared, SelectionProvider, SelectionRequest, SelectionResult, select_items,
};
use crate::client::{
    ContextClient, EnqueueResult, ResolveInput, ResolveOptions, ResolveOutcome, Signal, fresh_id,
};
use crate::protocol::{
    Boundary, Budget, Counter, Event, EventData, Id, Item, ItemStatus, NegotiatedConnection,
    OmitReason, PositiveCounter, ReceiptParams, RejectReason, Scope, ScopeKind, same_scope,
};
use crate::stdio::Diagnostics;

const MAX_DIAGNOSTICS: usize = 100;

struct Inner<A> {
    adapter: Arc<A>,
    state: SharedState,
    accounting: AccountingWorkers,
    max_sessions: usize,
    disposition_timeout: Duration,
    diagnostics: Option<Diagnostics>,
    diagnosed: AtomicUsize,
}

impl<A> Inner<A> {
    fn diagnose(&self, code: &str) {
        if self.diagnosed.fetch_add(1, Ordering::Relaxed) >= MAX_DIAGNOSTICS {
            return;
        }
        if let Some(f) = &self.diagnostics {
            f(code);
        }
    }
}

pub struct ContextHost<A> {
    inner: Arc<Inner<A>>,
}

impl<A> Clone for ContextHost<A> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

pub struct HostSession<A> {
    inner: Arc<Inner<A>>,
    session_id: Id,
    scope: Scope,
}

impl<A> Clone for HostSession<A> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            session_id: self.session_id.clone(),
            scope: self.scope.clone(),
        }
    }
}

impl<A: ModelAdapter> ContextHost<A> {
    pub fn new(opts: HostOptions<A>) -> Result<Self, HostError> {
        opts.limits.validate()?;
        let HostOptions {
            mut providers,
            adapter,
            limits,
            diagnostics,
        } = opts;
        providers.sort_by_key(|b| b.order);
        let state = SharedState::default();

        {
            let mut st = lock(&state);
            for binding in providers {
                duration(binding.timeout)?;
                let duplicate = st
                    .providers
                    .iter()
                    .any(|p| p.binding.installation_id == binding.installation_id);
                if duplicate
                    || binding.client.negotiated().installation_id != binding.installation_id
                {
                    return Err(HostError::InvalidProvider);
                }
                let idx = st.providers.len();
                st.providers.push(Provider::new(binding));
                subscribe(&state, idx, &mut st.providers[idx])
                    .map_err(|_| HostError::InvalidProvider)?;
            }
        }

        Ok(Self {
            inner: Arc::new(Inner {
                adapter: Arc::new(adapter),
                state,
                accounting: AccountingWorkers::new(limits.max_accounting_workers),
                max_sessions: limits.max_sessions,
                disposition_timeout: limits.disposition_timeout,
                diagnostics,
                diagnosed: AtomicUsize::new(0),
            }),
        })
    }

    pub fn open_session(&self, session_id: Id, scope: Scope) -> Result<HostSession<A>, HostError> {
        let mut st = lock(&self.inner.state);

        if st.closed
            || st.session_ids.contains(&session_id)
            || st.session_ids.len() >= self.inner.max_sessions
            || (scope.kind == ScopeKind::Session && scope.id != session_id)
        {
            return Err(HostError::SessionUnavailable);
        }

        for p in &mut st.providers {
            p.generations.insert(session_id.clone(), Counter::ZERO);
        }
        st.session_ids.insert(session_id.clone());
        st.sessions.insert(
            session_id.clone(),
            SessionEntry {
                alive: true,
                busy: false,
                sequence: Counter::ZERO,
                lifetime: Abort::default(),
            },
        );

        Ok(HostSession {
            inner: Arc::clone(&self.inner),
            session_id,
            scope,
        })
    }

    pub async fn revoke(&self, installation_id: &Id) {
        let client = {
            let mut st = lock(&self.inner.state);
            let Some(p) = st
                .providers
                .iter_mut()
                .find(|p| p.binding.installation_id == *installation_id)
            else {
                return;
            };
            p.revoked = true;
            p.client().stop();
            p.fence();
            Arc::clone(p.client())
        };
        client.close().await;
    }

    pub async fn replace_client(
        &self,
        installation_id: &Id,
        client: Arc<ContextClient>,
    ) -> Result<(), HostError> {
        let (old, res) = {
            let mut st = lock(&self.inner.state);
            let Some(idx) = st
                .providers
                .iter()
                .position(|p| p.binding.installation_id == *installation_id)
            else {
                return Err(HostError::InvalidReconnect);
            };
            let p = &mut st.providers[idx];
            if p.revoked || client.negotiated().installation_id != *installation_id {
                return Err(HostError::InvalidReconnect);
            }
            p.subscription = None;
            p.client().stop();
            p.fence();
            let old = std::mem::replace(&mut p.binding.client, client);
            p.client_gen += 1;
            let res = subscribe(&self.inner.state, idx, p).map_err(|_| HostError::InvalidReconnect);
            (old, res)
        };
        old.close().await;
        res
    }

    pub async fn close(&self) {
        let clients: Vec<Arc<ContextClient>> = {
            let mut st = lock(&self.inner.state);
            if st.closed {
                return;
            }
            st.closed = true;
            let ids: Vec<Id> = st.sessions.keys().cloned().collect();
            for id in &ids {
                end_session(&mut st, id);
            }
            let clients = st
                .providers
                .iter_mut()
                .map(|p| {
                    p.fence();
                    p.subscription = None;
                    p.generations.clear();
                    Arc::clone(p.client())
                })
                .collect();
            st.sessions.clear();
            st.session_ids.clear();
            clients
        };
        for client in clients {
            client.close().await;
        }
    }
}

fn end_session(st: &mut HostState, session_id: &Id) {
    let Some(entry) = st.sessions.get_mut(session_id) else {
        return;
    };
    if !entry.alive {
        return;
    }
    entry.alive = false;
    entry.lifetime.abort();
    if !entry.busy {
        st.cleanup(session_id);
    }
}

fn project_event(event: &Event, conn: &NegotiatedConnection) -> Event {
    Event {
        data: EventData {
            input: project_input(&event.data.input, conn),
            outcome: event.data.outcome,
        },
        truncations: event
            .truncations
            .iter()
            .filter(|t| conn.grants.input_fields.contains(&t.field))
            .cloned()
            .collect(),
        ..event.clone()
    }
}

impl<A: ModelAdapter> HostSession<A> {
    pub fn session_id(&self) -> &Id {
        &self.session_id
    }

    pub fn scope(&self) -> &Scope {
        &self.scope
    }

    pub fn end(&self) {
        end_session(&mut lock(&self.inner.state), &self.session_id);
    }

    pub async fn notify(&self, event: Event) -> Result<(), HostError> {
        let targets: Vec<(Arc<ContextClient>, Event)> = {
            let mut st = lock(&self.inner.state);
            let entry = st
                .sessions
                .get_mut(&self.session_id)
                .filter(|e| e.alive)
                .ok_or(HostError::InvalidEvent)?;
            if event.session_id != self.session_id || event.sequence.get() <= entry.sequence.get() {
                return Err(HostError::InvalidEvent);
            }
            entry.sequence =
                Counter::new(event.sequence.get()).map_err(|_| HostError::InvalidEvent)?;

            st.providers
                .iter()
                .filter(|p| {
                    !p.revoked
                        && p.ready()
                        && p.client()
                            .negotiated()
                            .grants
                            .scopes
                            .iter()
                            .any(|s| same_scope(s, &self.scope))
                })
                .map(|p| {
                    let projected = project_event(&event, p.client().negotiated());
                    (Arc::clone(p.client()), projected)
                })
                .collect()
        };

        for (client, event) in targets {
            let sent = match client.bind_session(self.session_id.clone(), self.scope.clone()) {
                Ok(()) => client.notify_event(event).await.map(|_| ()),
                Err(err) => Err(err),
            };
            if sent.is_err() {
                self.inner.diagnose("event_denied");
            }
        }
        Ok(())
    }

    pub async fn dispatch(
        &self,
        input: ModelAttemptInput,
        opts: AttemptOptions,
    ) -> Result<AttemptResult, HostError> {
        let model_request_id = fresh_id();
        let deadline = Instant::now() + duration(opts.deadline)?;

        let Some(lifetime) = self.begin() else {
            return Ok(AttemptResult {
                model_request_id,
                disposition: DispatchDisposition::not_submitted("session_unavailable"),
                receipts: Vec::new(),
            });
        };

        let signal = Abort::default();
        let mut caller = opts.signal;
        let caller_aborted = caller.as_mut().is_some_and(|s| {
            s.as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_ready()
        });
        if caller_aborted || lifetime.aborted() {
            signal.abort();
            caller = None;
        }
        let linker = tokio::spawn(link(signal.clone(), lifetime.wait(), deadline, caller));

        let mut attempt = Attempt {
            session: self,
            model_request_id: model_request_id.clone(),
            signal,
            deadline,
            linker,
            released: false,
            controllers: Vec::new(),
            snapshots: HashMap::new(),
            contributions: Vec::new(),
            prepared: None,
            handed_off: false,
        };

        let disposition = match attempt.prepare(&input).await {
            Ok(disposition) => disposition,
            Err(PreparationFailed) => {
                self.inner.diagnose("preparation_failed");
                if attempt.handed_off {
                    DispatchDisposition::unknown("disposition_failed")
                } else {
                    DispatchDisposition::not_submitted("preparation_failed")
                }
            }
        };
        attempt.release();

        let receipts = attempt.receipts(&disposition).await;
        Ok(AttemptResult {
            model_request_id,
            disposition,
            receipts,
        })
    }

    fn begin(&self) -> Option<Abort> {
        let mut st = lock(&self.inner.state);
        if st.closed {
            return None;
        }
        let entry = st.sessions.get_mut(&self.session_id)?;
        if !entry.alive || entry.busy {
            return None;
        }
        entry.busy = true;
        Some(entry.lifetime.clone())
    }
}

async fn link(
    signal: Abort,
    lifetime: impl Future<Output = ()>,
    deadline: Instant,
    caller: Option<Signal>,
) {
    let caller = async move {
        match caller {
            Some(s) => s.await,
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        () = lifetime => {}
        () = tokio::time::sleep_until(deadline) => {}
        () = caller => {}
    }
    signal.abort();
}

#[derive(Debug)]
struct PreparationFailed;

struct Snapshot {
    epoch: u64,
    generation: Counter,
    client: Arc<ContextClient>,
    client_gen: u64,
}

enum Gate {
    RequiredFailed(Id),
    Select(Vec<SelectionProvider>),
}

struct Attempt<'a, A> {
    session: &'a HostSession<A>,
    model_request_id: Id,
    signal: Abort,
    deadline: Instant,
    linker: JoinHandle<()>,
    released: bool,
    controllers: Vec<(usize, u64)>,
    snapshots: HashMap<usize, Snapshot>,
    contributions: Vec<Contribution>,
    prepared: Option<Prepared>,
    handed_off: bool,
}

fn ceil_millis(val: Duration) -> u64 {
    u64::try_from(val.as_nanos().div_ceil(1_000_000)).unwrap_or(u64::MAX)
}

fn in_scope(item: &Item, scope: &Scope, session_id: &Id) -> bool {
    same_scope(&item.scope, scope)
        || (item.scope.kind == ScopeKind::Session && item.scope.id == *session_id)
}

impl<A: ModelAdapter> Attempt<'_, A> {
    async fn prepare(
        &mut self,
        input: &ModelAttemptInput,
    ) -> Result<DispatchDisposition, PreparationFailed> {
        let pending = self.issue(input)?;
        self.collect(pending).await?;

        let providers = match self.gate() {
            Gate::RequiredFailed(id) => {
                return Ok(DispatchDisposition::not_submitted(format!(
                    "required_provider:{id}"
                )));
            }
            Gate::Select(providers) => providers,
        };

        if self.signal.aborted() {
            return Ok(DispatchDisposition::not_submitted("aborted"));
        }

        let inner = &self.session.inner;
        let req = SelectionRequest {
            request_id: self.model_request_id.clone(),
            target: input.target.clone(),
            baseline: input.baseline.clone(),
            providers,
            input_limit: input.input_limit,
            context_limit: input.context_limit,
            reserved_output: input.reserved_output_tokens,
        };
        let adapter = Arc::clone(&inner.adapter);
        let control = Control {
            signal: self.signal.clone(),
            deadline: self.deadline,
        };
        let work = async move { select_items(&*adapter, &req, Some(&control)).await };
        let prepared = match inner
            .accounting
            .run(work, &self.signal)
            .await
            .ok_or(PreparationFailed)?
        {
            SelectionResult::Blocked(reason) => {
                return Ok(DispatchDisposition::not_submitted(reason));
            }
            SelectionResult::Prepared(prepared) => prepared,
        };

        for omission in &prepared.omissions {
            let Some(c) = self
                .contributions
                .iter_mut()
                .find(|c| c.installation_id == omission.installation_id)
            else {
                continue;
            };
            if let Some(idx) = c.items().iter().position(|i| i.id == omission.id) {
                c.statuses.insert(idx, omission.status);
            }
        }

        self.hand_off(prepared).await
    }

    fn issue(
        &mut self,
        input: &ModelAttemptInput,
    ) -> Result<JoinSet<(usize, ResolveOutcome)>, PreparationFailed> {
        let session = self.session;
        let mut pending = JoinSet::new();
        let mut guard = lock(&session.inner.state);
        let st = &mut *guard;

        for (idx, p) in st.providers.iter_mut().enumerate() {
            let Some(&generation) = p.generations.get(&session.session_id) else {
                continue;
            };
            self.snapshots.insert(
                idx,
                Snapshot {
                    epoch: p.epoch,
                    generation,
                    client: Arc::clone(p.client()),
                    client_gen: p.client_gen,
                },
            );

            if p.down() {
                continue;
            }

            let controller = Abort::default();
            let key = st.next_controller;
            st.next_controller += 1;
            p.controllers.insert(key, controller.clone());
            self.controllers.push((idx, key));

            let conn = p.client().negotiated();
            let remaining =
                ceil_millis(self.deadline.saturating_duration_since(Instant::now())).max(1);
            let timeout_ms = PositiveCounter::new(remaining.min(ceil_millis(p.binding.timeout)))
                .map_err(|_| PreparationFailed)?;
            let req = ResolveInput {
                session_id: session.session_id.clone(),
                model_request_id: self.model_request_id.clone(),
                boundary: Boundary::ModelBeforeRequest,
                generation,
                scope: session.scope.clone(),
                cause_event_ids: input.cause_event_ids.clone(),
                input: project_input(&input.current_input, conn),
                truncations: input
                    .current_input_truncations
                    .iter()
                    .filter(|t| conn.grants.input_fields.contains(&t.field))
                    .cloned()
                    .collect(),
                budget: Budget {
                    max_tokens: p.binding.max_tokens,
                    max_items: p.binding.max_items,
                    max_bytes: p.binding.max_bytes,
                    tokenizer: input.target.tokenizer.clone(),
                },
                timeout_ms,
            };
            let attempt = self.signal.wait();
            let provider = controller.wait();
            let opts = ResolveOptions {
                signal: Some(Box::pin(async move {
                    tokio::select! {
                        () = attempt => {}
                        () = provider => {}
                    }
                })),
                queue_timeout: Duration::from_millis(remaining),
            };
            let resolving = p
                .client()
                .resolve(req, opts)
                .map_err(|_| PreparationFailed)?;
            pending.spawn(async move { (idx, resolving.await) });
        }

        Ok(pending)
    }

    async fn collect(
        &mut self,
        mut pending: JoinSet<(usize, ResolveOutcome)>,
    ) -> Result<(), PreparationFailed> {
        while let Some(joined) = pending.join_next().await {
            let (idx, outcome) = joined.map_err(|_| PreparationFailed)?;
            let mut st = lock(&self.session.inner.state);
            let Some(p) = st.providers.get_mut(idx) else {
                continue;
            };
            p.note_auth_failure(&outcome);
            self.contributions.push(Contribution {
                provider: idx,
                installation_id: p.binding.installation_id.clone(),
                abandoned: is_abandoned(&outcome),
                result: outcome,
                statuses: HashMap::new(),
            });
        }
        self.contributions.sort_by_key(|c| c.provider);
        Ok(())
    }

    fn gate(&mut self) -> Gate {
        let session = self.session;
        let st = lock(&session.inner.state);
        let mut providers = Vec::with_capacity(st.providers.len());

        for (idx, p) in st.providers.iter().enumerate() {
            let mut items = Vec::new();
            let contribution = self.contributions.iter_mut().find(|c| c.provider == idx);
            let snapshot = self.snapshots.get(&idx);
            let generation = p.generations.get(&session.session_id).copied();

            if let (Some(c), Some(snap), Some(generation)) = (contribution, snapshot, generation) {
                if p.epoch != snap.epoch
                    || generation != snap.generation
                    || p.client_gen != snap.client_gen
                    || !p.ready()
                {
                    c.abandoned = true;
                }

                let resolved: &[Item] = match &c.result {
                    ResolveOutcome::Resolved { items, .. } => items,
                    _ => &[],
                };

                for (i, item) in resolved.iter().enumerate() {
                    if c.abandoned {
                        c.statuses
                            .insert(i, ItemStatus::Omitted(OmitReason::Aborted));
                    } else if !in_scope(item, &session.scope, &session.session_id) {
                        c.statuses
                            .insert(i, ItemStatus::Rejected(RejectReason::Scope));
                    } else {
                        items.push(item.clone());
                    }
                }
            }

            providers.push(SelectionProvider {
                installation_id: p.binding.installation_id.clone(),
                max_tokens: p.binding.max_tokens,
                items,
            });
        }

        let failed = st.providers.iter().enumerate().find(|(idx, p)| {
            p.binding.required
                && !self.contributions.iter().any(|c| {
                    c.provider == *idx
                        && matches!(c.result, ResolveOutcome::Resolved { .. })
                        && !c.abandoned
                })
        });

        match failed {
            Some((_, p)) => Gate::RequiredFailed(p.binding.installation_id.clone()),
            None => Gate::Select(providers),
        }
    }

    async fn hand_off(
        &mut self,
        prepared: Prepared,
    ) -> Result<DispatchDisposition, PreparationFailed> {
        let session = self.session;
        let inner = &session.inner;
        let ticket = {
            let st = lock(&inner.state);
            let mut stale = false;

            for (idx, p) in st.providers.iter().enumerate() {
                let generation = p.generations.get(&session.session_id);
                let block = prepared
                    .input
                    .blocks
                    .iter()
                    .find(|b| b.installation_id == p.binding.installation_id);
                let invalid = match (self.snapshots.get(&idx), generation) {
                    (Some(snap), Some(g)) => {
                        p.revoked
                            || p.epoch != snap.epoch
                            || p.client_gen != snap.client_gen
                            || !p.ready()
                            || *g != snap.generation
                    }
                    _ => true,
                };

                if invalid {
                    if let Some(c) = self.contributions.iter_mut().find(|c| c.provider == idx) {
                        c.abandoned = true;
                    }
                    stale |= p.binding.required || block.is_some_and(|b| !b.items.is_empty());
                }
            }

            if stale
                || self.signal.aborted()
                || !st.alive(&session.session_id)
                || st.closed
                || Instant::now() >= self.deadline
            {
                for c in &mut self.contributions {
                    c.abandoned = true;
                }
                self.prepared = Some(prepared);
                return Ok(DispatchDisposition::not_submitted("dispatch_fenced"));
            }

            let ticket = inner.adapter.handoff(Arc::clone(&prepared.input));
            self.handed_off = true;
            self.prepared = Some(prepared);
            ticket
        };

        match tokio::time::timeout(inner.disposition_timeout, ticket).await {
            Ok(Ok(disposition)) => Ok(disposition),
            Ok(Err(_)) => Err(PreparationFailed),
            Err(_) => Ok(DispatchDisposition::unknown("disposition_timeout")),
        }
    }

    async fn receipts(&mut self, disposition: &DispatchDisposition) -> Vec<ReceiptParams> {
        let session = self.session;
        let mut receipts = Vec::new();

        for c in &mut self.contributions {
            if !self.handed_off
                && self.prepared.is_none()
                && matches!(c.result, ResolveOutcome::Resolved { .. })
            {
                for idx in 0..c.items().len() {
                    c.statuses
                        .entry(idx)
                        .or_insert(ItemStatus::Omitted(OmitReason::Aborted));
                }
            }

            let Some(receipt) = make_receipt(
                c,
                &session.session_id,
                &self.model_request_id,
                disposition,
                self.prepared.as_ref(),
            ) else {
                continue;
            };

            if let Some(snap) = self.snapshots.get(&c.provider)
                && snap.client.negotiated().connection_id == receipt.connection_id
            {
                let sent = snap.client.notify_receipt(receipt.clone()).await;
                if sent != Ok(EnqueueResult::Queued) {
                    session.inner.diagnose("receipt_lost");
                }
            }
            receipts.push(receipt);
        }

        receipts
    }
}

impl<A> Attempt<'_, A> {
    fn release(&mut self) {
        if std::mem::replace(&mut self.released, true) {
            return;
        }
        self.linker.abort();
        let mut guard = lock(&self.session.inner.state);
        let st = &mut *guard;
        for (idx, key) in &self.controllers {
            if let Some(p) = st.providers.get_mut(*idx) {
                p.controllers.remove(key);
            }
        }
        let id = &self.session.session_id;
        if let Some(entry) = st.sessions.get_mut(id) {
            entry.busy = false;
            if !entry.alive {
                st.cleanup(id);
            }
        }
    }
}

impl<A> Drop for Attempt<'_, A> {
    fn drop(&mut self) {
        self.release();
    }
}
