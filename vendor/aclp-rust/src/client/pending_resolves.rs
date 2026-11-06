use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::Value;
use tokio::sync::{oneshot, watch};

use super::auth_requirement::AuthRequirement;
use super::contract::{
    ClosureCause, ContextFailure, DenialReason, ExhaustionReason, FailureOrigin, ProtocolFailure,
    ResolveOutcome,
};
use super::fresh_id;
use super::rejected_items::rejected_items;
use crate::protocol::{
    DecodedFrame, ErrorCode, Id, ItemReceipt, JsonRpcVersion, Method, ResolveParams, ResolveResult,
    RpcEnvelope, RpcError, RpcRequest, item_scope_authorized,
};
use crate::stdio::{DropReason, MessageTransport, SendResult};

const INVALID_PARAMS: i64 = ErrorCode::InvalidParams.code();

pub(crate) struct Waiter {
    pub(crate) id: Id,
    pub(crate) result: oneshot::Receiver<ResolveOutcome>,
    pub(crate) deadline: watch::Receiver<Instant>,
}

struct Entry {
    id: Id,
    params: ResolveParams,
    timeout: Duration,
    issued: bool,
    deadline: watch::Sender<Instant>,
    tx: oneshot::Sender<ResolveOutcome>,
}

pub(crate) struct PendingResolves {
    connection_id: Id,
    max_inflight: usize,
    max_pending: usize,
    waiting: VecDeque<Entry>,
    live: HashMap<Id, Entry>,
    held: HashMap<Id, Instant>,
    models: HashSet<Id>,
    stopped: bool,
}

impl PendingResolves {
    pub(crate) fn new(connection_id: Id, max_inflight: usize, max_pending: usize) -> Self {
        Self {
            connection_id,
            max_inflight,
            max_pending,
            waiting: VecDeque::new(),
            live: HashMap::new(),
            held: HashMap::new(),
            models: HashSet::new(),
            stopped: false,
        }
    }

    pub(crate) fn admit(
        &mut self,
        params: ResolveParams,
        timeout: Duration,
        queue_timeout: Duration,
        aborted: bool,
    ) -> Result<Waiter, ContextFailure> {
        if self.stopped {
            return Err(ContextFailure::Transport(ClosureCause::Closed));
        }

        let free = self.max_inflight.saturating_sub(self.busy());
        let backlog = self.waiting.len().saturating_sub(free);

        if self.models.contains(&params.model_request_id) || backlog >= self.max_pending {
            return Err(ContextFailure::ResourceExhausted(
                ExhaustionReason::PendingLimit,
            ));
        }

        if aborted {
            return Err(ContextFailure::Cancelled);
        }

        let id = fresh_id();
        let (tx, result) = oneshot::channel();
        let (deadline, deadline_rx) = watch::channel(Instant::now() + queue_timeout);
        self.models.insert(params.model_request_id.clone());
        self.waiting.push_back(Entry {
            id: id.clone(),
            params,
            timeout,
            issued: false,
            deadline,
            tx,
        });

        Ok(Waiter {
            id,
            result,
            deadline: deadline_rx,
        })
    }

    fn busy(&self) -> usize {
        self.live.len() + self.held.len()
    }

    fn take(&mut self, id: &Id) -> Option<Entry> {
        if let Some(entry) = self.live.remove(id) {
            return Some(entry);
        }
        let idx = self.waiting.iter().position(|e| &e.id == id)?;
        self.waiting.remove(idx)
    }

    fn settle(&mut self, entry: Entry, outcome: ResolveOutcome) {
        self.models.remove(&entry.params.model_request_id);
        let _ = entry.tx.send(outcome);
    }

    fn failed(
        &self,
        entry: &Entry,
        failure: ContextFailure,
        origin: FailureOrigin,
        rejected_items: Vec<ItemReceipt>,
    ) -> ResolveOutcome {
        if !entry.issued {
            return ResolveOutcome::NotIssued { failure };
        }
        ResolveOutcome::Failed {
            request_id: entry.id.clone(),
            connection_id: self.connection_id.clone(),
            failure,
            origin,
            rejected_items,
        }
    }

    pub(crate) fn fail(&mut self, id: &Id, failure: ContextFailure) {
        let Some(entry) = self.take(id) else {
            return;
        };
        if entry.issued && !self.stopped {
            self.held
                .insert(entry.id.clone(), Instant::now() + entry.timeout);
        }
        let outcome = self.failed(&entry, failure, FailureOrigin::Local, Vec::new());
        self.settle(entry, outcome);
    }

    #[cfg(any(feature = "host", test))]
    pub(crate) fn stop(&mut self) {
        self.stopped = true;
    }

    pub(crate) fn release(&mut self) -> Option<Instant> {
        let now = Instant::now();
        self.held.retain(|_, until| *until > now);
        self.held.values().min().copied()
    }

    pub(crate) fn expire(&mut self, id: &Id) {
        let expired = self
            .live
            .get(id)
            .or_else(|| self.waiting.iter().find(|e| &e.id == id))
            .is_some_and(|e| Instant::now() >= *e.deadline.borrow());
        if expired {
            self.fail(id, ContextFailure::Timeout);
        }
    }

    pub(crate) fn pump(&mut self, transport: &MessageTransport) {
        while !self.stopped && self.busy() < self.max_inflight {
            let Some(mut entry) = self.waiting.pop_front() else {
                break;
            };
            let sent = serde_json::to_value(&entry.params).ok().and_then(|params| {
                let msg = RpcEnvelope::Request(RpcRequest {
                    jsonrpc: JsonRpcVersion::V2,
                    id: entry.id.clone(),
                    method: Method::Resolve.as_str().to_owned(),
                    params: Some(params),
                });
                transport.send(&msg).ok()
            });

            let failure = match sent {
                Some(SendResult::Queued) => {
                    entry.issued = true;
                    entry.deadline.send_replace(Instant::now() + entry.timeout);
                    self.live.insert(entry.id.clone(), entry);
                    continue;
                }
                Some(SendResult::Dropped(DropReason::Closed)) => {
                    ContextFailure::Transport(ClosureCause::Closed)
                }
                Some(SendResult::Dropped(DropReason::QueueFull)) => {
                    ContextFailure::ResourceExhausted(ExhaustionReason::QueueFull)
                }
                None => ContextFailure::Protocol {
                    code: INVALID_PARAMS,
                    reason: ProtocolFailure::OutboundFrame,
                },
            };
            self.settle(entry, ResolveOutcome::NotIssued { failure });
        }
    }

    pub(crate) fn response(&mut self, frame: &DecodedFrame) {
        let (id, body) = match &frame.message {
            RpcEnvelope::Success(r) => (&r.id, Ok(&r.result)),
            RpcEnvelope::Error(r) => match &r.id {
                Some(id) => (id, Err(&r.error)),
                None => return,
            },
            RpcEnvelope::Request(_) | RpcEnvelope::Notification(_) => return,
        };
        if self.held.remove(id).is_some() {
            return;
        }
        let Some(entry) = self.live.remove(id) else {
            return;
        };

        let outcome = match body {
            _ if Instant::now() >= *entry.deadline.borrow() => self.failed(
                &entry,
                ContextFailure::Timeout,
                FailureOrigin::Local,
                Vec::new(),
            ),
            Err(err) => {
                let failure = remote_failure(err);
                self.failed(&entry, failure, FailureOrigin::Response, Vec::new())
            }
            Ok(result) => self.accept(&entry, result, frame.items_array_bytes),
        };
        self.settle(entry, outcome);
    }

    fn accept(&self, entry: &Entry, result: &Value, items_bytes: Option<usize>) -> ResolveOutcome {
        let params = &entry.params;
        let invalid = |failure: ContextFailure| {
            self.failed(
                entry,
                failure,
                FailureOrigin::Response,
                rejected_items(result, params),
            )
        };
        let parsed = ResolveResult::deserialize(result).ok().filter(|r| {
            r.items.len() as u64 <= params.budget.max_items.get()
                && items_bytes.is_some_and(|n| n as u64 <= params.budget.max_bytes.get())
        });
        let Some(parsed) = parsed else {
            return invalid(ContextFailure::Protocol {
                code: INVALID_PARAMS,
                reason: ProtocolFailure::InvalidResult,
            });
        };

        if parsed
            .items
            .iter()
            .any(|item| !item_scope_authorized(&item.scope, params))
        {
            return invalid(ContextFailure::Denied(DenialReason::ItemScope));
        }

        let mut seen = HashSet::new();
        if !parsed.items.iter().all(|item| seen.insert(&item.id)) {
            return invalid(ContextFailure::Protocol {
                code: INVALID_PARAMS,
                reason: ProtocolFailure::DuplicateItems,
            });
        }

        ResolveOutcome::Resolved {
            request_id: entry.id.clone(),
            connection_id: self.connection_id.clone(),
            items: parsed.items,
        }
    }

    pub(crate) fn stale(&mut self, session_id: &Id) {
        let ids: Vec<Id> = self
            .live
            .values()
            .chain(self.waiting.iter())
            .filter(|e| &e.params.session_id == session_id)
            .map(|e| e.id.clone())
            .collect();

        for id in ids {
            self.fail(&id, ContextFailure::Stale);
        }
    }

    pub(crate) fn close(&mut self, cause: ClosureCause) {
        self.stopped = true;
        self.held.clear();
        let ids: Vec<Id> = self
            .live
            .keys()
            .cloned()
            .chain(self.waiting.iter().map(|e| e.id.clone()))
            .collect();

        for id in ids {
            self.fail(&id, ContextFailure::Transport(cause));
        }
    }
}

fn remote_failure(err: &RpcError) -> ContextFailure {
    match ErrorCode::from_code(err.code) {
        Some(ErrorCode::AuthRequired) => {
            ContextFailure::AuthRequired(AuthRequirement::from_error(err))
        }
        Some(ErrorCode::DeadlineExceeded) => ContextFailure::Timeout,
        Some(ErrorCode::ScopeDenied) => ContextFailure::Denied(DenialReason::ScopeDenied),
        Some(ErrorCode::ResourceExhausted) => {
            ContextFailure::ResourceExhausted(ExhaustionReason::RemoteLimit)
        }
        _ => ContextFailure::Protocol {
            code: err.code,
            reason: ProtocolFailure::RemoteError,
        },
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use tokio::io::{AsyncBufReadExt, BufReader, duplex};

    use super::*;
    use crate::stdio::{StreamOptions, serve_streams};

    fn params(model_request_id: &str) -> ResolveParams {
        serde_json::from_value(json!({
            "connection_id": "c",
            "session_id": "s",
            "model_request_id": model_request_id,
            "boundary": "model.before_request",
            "generation": 0,
            "scope": { "kind": "project", "id": "p" },
            "cause_event_ids": [],
            "input": {},
            "truncations": [],
            "budget": {
                "max_tokens": 10,
                "max_items": 1,
                "max_bytes": 100,
                "tokenizer": { "id": "t", "revision": "1" },
            },
            "timeout_ms": 1000,
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn a_stopped_queue_never_writes_queued_work_after_its_running_work_is_aborted() {
        let (local, remote) = duplex(1 << 16);
        let (_, writer) = tokio::io::split(local);
        let (reader, _) = tokio::io::split(remote);
        let (_, idle) = duplex(1);
        let transport = serve_streams(idle, writer, StreamOptions::default()).unwrap();
        let mut lines = BufReader::new(reader).lines();
        let mut pending = PendingResolves::new(Id::new("c").unwrap(), 1, 4);
        let wait = Duration::from_secs(1);

        let a = pending.admit(params("a"), wait, wait, false).unwrap();
        let b = pending.admit(params("b"), wait, wait, false).unwrap();
        pending.pump(&transport);
        let sent: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(sent["params"]["model_request_id"], "a");

        pending.stop();
        pending.fail(&a.id, ContextFailure::Cancelled);
        pending.pump(&transport);
        assert!(matches!(
            pending.admit(params("c"), wait, wait, false),
            Err(ContextFailure::Transport(ClosureCause::Closed))
        ));
        pending.fail(&b.id, ContextFailure::Cancelled);
        assert_eq!(
            b.result.await.unwrap(),
            ResolveOutcome::NotIssued {
                failure: ContextFailure::Cancelled,
            }
        );
        drop(transport);
        assert!(matches!(lines.next_line().await, Ok(None)));
    }
}
