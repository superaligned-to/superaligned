use std::collections::HashMap;
use std::future::Future;
use std::hash::{BuildHasher, RandomState};
use std::sync::Arc;

use serde::Serialize;
use tokio::sync::watch;

use super::create_server::{Msg, Tasks};
use super::server_contract::{EventContext, Handler, Signal};
use crate::protocol::{
    Event, EventType, Id, NegotiatedConnection, ReceiptParams, Scope, canonical_value, same_scope,
};

pub(crate) type FenceCode = &'static str;

pub(crate) fn digest(hasher: &RandomState, val: &impl Serialize) -> u64 {
    let canonical = serde_json::to_value(val)
        .map(|v| canonical_value(&v))
        .unwrap_or_default();
    hasher.hash_one(canonical)
}

#[derive(Debug)]
struct Lane {
    next: u64,
    done: Arc<watch::Sender<u64>>,
}

impl Lane {
    fn new() -> Self {
        Self {
            next: 0,
            done: Arc::new(watch::channel(0).0),
        }
    }

    fn push(&mut self) -> Turn {
        self.next += 1;
        Turn {
            n: self.next,
            done: Arc::clone(&self.done),
        }
    }

    fn barrier(&self) -> impl Future<Output = ()> + Send + 'static {
        let mut rx = self.done.subscribe();
        let target = self.next;
        async move {
            let _ = rx.wait_for(|d| *d >= target).await;
        }
    }
}

struct Turn {
    n: u64,
    done: Arc<watch::Sender<u64>>,
}

impl Turn {
    async fn wait(&self) {
        let mut rx = self.done.subscribe();
        let _ = rx.wait_for(|d| *d + 1 >= self.n).await;
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        self.done.send_modify(|d| *d = (*d).max(self.n));
    }
}

#[derive(Debug)]
struct Session {
    scope: Option<Scope>,
    sequence: u64,
    ended: bool,
    lane: Lane,
    queued: usize,
}

#[derive(Debug)]
pub(crate) struct Sessions {
    map: HashMap<Id, Session>,
    events: HashMap<Id, u64>,
    receipts: HashMap<Id, u64>,
    event_count: usize,
    receipt_count: usize,
    receipt_lane: Lane,
    abort: watch::Sender<bool>,
    hasher: RandomState,
    max_records: usize,
    max_events: usize,
    max_workers: usize,
    max_receipts: usize,
}

impl Sessions {
    pub(crate) fn new(
        max_records: usize,
        max_events: usize,
        max_workers: usize,
        max_receipts: usize,
    ) -> Self {
        Self {
            map: HashMap::new(),
            events: HashMap::new(),
            receipts: HashMap::new(),
            event_count: 0,
            receipt_count: 0,
            receipt_lane: Lane::new(),
            abort: watch::channel(false).0,
            hasher: RandomState::new(),
            max_records,
            max_events,
            max_workers,
            max_receipts,
        }
    }

    fn observe(
        &mut self,
        id: &Id,
        scope: Option<&Scope>,
    ) -> Result<Option<&mut Session>, FenceCode> {
        if !self.map.contains_key(id) && self.map.len() >= self.max_records {
            return Err("session_limit");
        }
        let session = self.map.entry(id.clone()).or_insert_with(|| Session {
            scope: None,
            sequence: 0,
            ended: false,
            lane: Lane::new(),
            queued: 0,
        });
        let rebound = matches!((scope, &session.scope), (Some(a), Some(b)) if !same_scope(a, b));
        if session.ended || rebound {
            return Ok(None);
        }
        if let Some(scope) = scope {
            session.scope = Some(scope.clone());
        }
        Ok(Some(session))
    }

    pub(crate) fn admit(
        &mut self,
        id: &Id,
        scope: &Scope,
    ) -> Result<Option<impl Future<Output = ()> + Send + 'static>, FenceCode> {
        Ok(self.observe(id, Some(scope))?.map(|s| s.lane.barrier()))
    }

    pub(crate) fn seen(&self, id: &Id) -> bool {
        self.map.get(id).is_some_and(|s| !s.ended)
    }

    fn dedup(
        hasher: &RandomState,
        ledger: &mut HashMap<Id, u64>,
        max_records: usize,
        id: &Id,
        val: &impl Serialize,
    ) -> Result<bool, FenceCode> {
        let hash = digest(hasher, val);
        if let Some(old) = ledger.get(id) {
            if *old == hash {
                return Ok(false);
            }
            return Err("changed_duplicate");
        }
        if ledger.len() >= max_records {
            return Err("dedup_limit");
        }
        ledger.insert(id.clone(), hash);
        Ok(true)
    }

    fn signal(&self) -> Signal {
        Signal::new(self.abort.subscribe())
    }

    pub(crate) fn event<H: Handler>(
        &mut self,
        rt: &mut Tasks<H>,
        event: Event,
        conn: &Arc<NegotiatedConnection>,
    ) -> Result<bool, FenceCode> {
        let fresh = Self::dedup(
            &self.hasher,
            &mut self.events,
            self.max_records,
            &event.event_id,
            &event,
        )?;
        if !fresh {
            return Ok(false);
        }

        let sequence = event.sequence.get();
        let (max_events, saturated) = (self.max_events, self.event_count >= self.max_workers);
        let signal = self.signal();
        let session = match self.observe(&event.session_id, None)? {
            Some(s) if sequence > s.sequence => s,
            _ => return Err("event_sequence"),
        };
        if session.queued >= max_events || saturated {
            return Err("event_queue_limit");
        }

        session.sequence = sequence;
        session.queued += 1;
        if event.event_type == EventType::SessionEnded {
            session.ended = true;
        }
        let turn = session.lane.push();
        self.event_count += 1;

        let ctx = EventContext {
            connection: Arc::clone(conn),
            signal: signal.clone(),
        };
        let handler = Arc::clone(&rt.handler);
        let mut report = rt.report(Msg::EventDone {
            session: event.session_id.clone(),
            ok: false,
        });
        let session = event.session_id.clone();
        rt.set.spawn(async move {
            turn.wait().await;
            let ok = signal.is_cancelled() || handler.on_event(event, ctx).await.is_ok();
            drop(turn);
            report.set(Msg::EventDone { session, ok });
        });
        Ok(true)
    }

    pub(crate) fn event_done(&mut self, id: &Id) {
        self.event_count = self.event_count.saturating_sub(1);
        if let Some(s) = self.map.get_mut(id) {
            s.queued = s.queued.saturating_sub(1);
        }
    }

    pub(crate) fn receipt<H: Handler>(
        &mut self,
        rt: &mut Tasks<H>,
        receipt: ReceiptParams,
    ) -> Result<bool, FenceCode> {
        let fresh = Self::dedup(
            &self.hasher,
            &mut self.receipts,
            self.max_records,
            &receipt.receipt_id,
            &receipt,
        )?;
        if !fresh {
            return Ok(true);
        }
        if self.receipt_count >= self.max_receipts {
            return Ok(false);
        }

        self.receipt_count += 1;
        let turn = self.receipt_lane.push();
        let signal = self.signal();
        let handler = Arc::clone(&rt.handler);
        let mut report = rt.report(Msg::ReceiptDone { ok: false });
        rt.set.spawn(async move {
            turn.wait().await;
            let ok = signal.is_cancelled() || handler.on_receipt(receipt).await.is_ok();
            drop(turn);
            report.set(Msg::ReceiptDone { ok });
        });
        Ok(true)
    }

    pub(crate) fn receipt_done(&mut self) {
        self.receipt_count = self.receipt_count.saturating_sub(1);
    }

    pub(crate) fn close(&mut self) {
        self.abort.send_replace(true);
        self.map.clear();
        self.events.clear();
        self.receipts.clear();
    }
}
