use bfm_core::log;
use serde_json::Value;
use std::collections::HashMap;

use bfm_core::access::{GraphName, LOCAL, Origin};
use bfm_core::temporal::iso_instant;
use bfm_store::ingest_queue::{
    Claim, EnqueueError, Enqueued, IngestQueueStore, Item, NewItem, Status,
};
use bfm_store::locator::sha256_hex;
use bfm_store::queue_any::queue_store;
use bfm_store::registry::{list_state_files, read_state, remove_state_file};
use serde::{Deserialize, Deserializer, Serialize};

use crate::buffer::{BufferEntry, Role, Turn};
use bfm_service::agent_identity::AgentIdentity;
use bfm_service::fault::{Fault, ServiceCode};
use bfm_service::ingest_log::read_log_since;

use super::Worker;
use super::buffer::PendingEntry;
use super::observe::ObserveRequest;

const SOURCE_OBSERVE: &str = "observe";
pub(super) const KIND_TURN: &str = "turn";
const PENDING_MAX_AGE_MS: f64 = 7.0 * 86_400_000.0;
const RETRY_BASE_MS: i64 = 60_000;
pub(super) const MAX_ATTEMPTS: u32 = 8;
pub(super) const LEASE_SECS: u32 = 300;
pub const DONE_RETENTION_DAYS: u32 = 7;
const GROUPS_PER_TICK: usize = 64;
const CLAIM_PER_SESSION: usize = 1_000;

/// Reads the origin a queue payload names. A payload queued before origins
/// existed carries `access` with a `tokenId`; its token is the origin and
/// nothing else in it is read.
pub(super) fn origin_of<'de, D: Deserializer<'de>>(de: D) -> Result<Origin, D::Error> {
    #[derive(Deserialize)]
    struct Stored {
        #[serde(default)]
        principal: String,
        #[serde(alias = "tokenId")]
        token: String,
    }
    let stored = Stored::deserialize(de)?;
    Ok(Origin {
        principal: stored.principal,
        token: stored.token,
    })
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct TurnPayload {
    pub session_key: String,
    pub observation_id: String,
    pub role: String,
    pub content: String,
    pub at: String,
    #[serde(alias = "access", deserialize_with = "origin_of")]
    pub origin: Origin,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<AgentIdentity>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PendingImport {
    pub queued: usize,
    pub expired: usize,
    pub unmatched: usize,
}

type Seen = HashMap<String, (String, String, Option<String>)>;

pub(crate) type Held = HashMap<String, Vec<(String, i64)>>;

/// The buffer key of one origin token's turns in one session, so a batch has
/// one origin.
pub(crate) fn key_of(namespace: &str, token: &str, session: &str) -> String {
    format!("{namespace}\u{0}{token}\u{0}{session}")
}

fn session_of(key: &str) -> Option<&str> {
    key.splitn(3, '\u{0}').nth(2)
}

/// The key a pending buffer file of an earlier version was named by.
fn pending_key(namespace: &str, session: &str) -> String {
    format!("{namespace}\u{0}{session}")
}

pub(crate) fn full_error(err: EnqueueError) -> Fault {
    match err {
        EnqueueError::Full { depth, max } => Fault::service(
            ServiceCode::RateLimited,
            format!("the ingest queue holds {depth} items and its limit is {max}; retry later"),
        ),
        EnqueueError::Store(e) => Fault::from(e),
    }
}

fn item_turn(item: &Item) -> Option<(TurnPayload, Turn)> {
    let payload: TurnPayload = serde_json::from_str(&item.payload).ok()?;
    let role = Role::parse(&payload.role)?;
    let turn = Turn {
        role,
        content: payload.content.clone(),
        at: payload.at.clone(),
        token_id: Some(payload.origin.token.clone()),
    };
    Some((payload, turn))
}

fn millis(now: f64) -> i64 {
    now as i64
}

pub(crate) async fn join_all<T>(
    mut futs: Vec<std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + '_>>>,
) -> Vec<T> {
    let mut out: Vec<Option<T>> = futs.iter().map(|_| None).collect();
    std::future::poll_fn(|cx| {
        let mut pending = false;
        for (slot, fut) in out.iter_mut().zip(futs.iter_mut()) {
            if slot.is_none() {
                match fut.as_mut().poll(cx) {
                    std::task::Poll::Ready(v) => *slot = Some(v),
                    std::task::Poll::Pending => pending = true,
                }
            }
        }
        if pending {
            std::task::Poll::Pending
        } else {
            std::task::Poll::Ready(())
        }
    })
    .await;
    out.into_iter().flatten().collect()
}

impl<S: bfm_store::port::StorageLike + 'static> Worker<S> {
    pub(crate) fn queue_limits(&self) -> (u32, i64, i64) {
        (MAX_ATTEMPTS, i64::from(LEASE_SECS) * 1_000, RETRY_BASE_MS)
    }

    pub(crate) fn now_ms(&self) -> i64 {
        millis((self.clock().wall_ms)())
    }

    pub async fn enqueue_items(&self, items: &[NewItem]) -> Result<Vec<Enqueued>, Fault> {
        let store = queue_store(self.data_dir())?;
        store
            .enqueue(
                items,
                Some(u64::from(self.cfg().ingest_queue_max_depth)),
                self.now_ms(),
            )
            .await
            .map_err(full_error)
    }

    pub(crate) async fn hold_turn(
        &self,
        key: &str,
        origin: &Origin,
        req: &ObserveRequest,
        observation_id: &str,
        at: &str,
    ) -> Result<Option<i64>, Fault> {
        let payload = TurnPayload {
            session_key: req.session_key.clone(),
            observation_id: observation_id.to_owned(),
            role: req.role.as_str().to_owned(),
            content: req.content.clone(),
            at: at.to_owned(),
            origin: origin.clone(),
            label: None,
            workspace: req.workspace.clone(),
            agent: req.agent.clone(),
        };
        let now = self.now_ms();
        let (_, lease, _) = self.queue_limits();
        let item = NewItem {
            external_id: Some(observation_id.to_owned()),
            session: Some(req.session_key.clone()),
            actor: Some(origin.principal.clone()),
            status: Status::Claimed,
            claimed_by: Some(self.worker.clone()),
            lease_until_ms: Some(now + lease),
            ..NewItem::queued(
                SOURCE_OBSERVE,
                KIND_TURN,
                at,
                serde_json::to_string(&payload).map_err(|e| Fault::internal(e.to_string()))?,
            )
        };
        let out = self.enqueue_items(&[item]).await?;
        let id = match out.first() {
            Some(Enqueued::Accepted(id)) => *id,
            Some(Enqueued::Duplicate(id)) => {
                let store = queue_store(self.data_dir())?;
                if store.claim_ids(&[*id], &self.worker, lease, now).await? == 0 {
                    return Ok(None);
                }
                *id
            }
            None => return Ok(None),
        };
        self.held
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(key.to_owned())
            .or_default()
            .push((observation_id.to_owned(), id));
        Ok(Some(id))
    }

    pub(crate) async fn release_turns(&self, key: &str, observation_ids: &[String]) {
        let ids = self.held_ids(key, observation_ids);
        self.drop_held(key, &ids);
        let Ok(store) = queue_store(self.data_dir()) else {
            return;
        };
        if let Err(e) = store.release(&ids, self.now_ms()).await {
            log::warn(
                "service",
                "ingest queue release failed",
                &[("error", Value::String(e.to_string()))],
            );
        }
    }

    pub(crate) fn held_ids(&self, key: &str, observation_ids: &[String]) -> Vec<i64> {
        let held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        let Some(rows) = held.get(key) else {
            return Vec::new();
        };
        rows.iter()
            .filter(|(obs, _)| observation_ids.contains(obs))
            .map(|(_, id)| *id)
            .collect()
    }

    pub(crate) fn drop_held(&self, key: &str, ids: &[i64]) {
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(rows) = held.get_mut(key) {
            rows.retain(|(_, id)| !ids.contains(id));
            if rows.is_empty() {
                held.remove(key);
            }
        }
    }

    pub(crate) async fn finish_turns(&self, key: &str, observation_ids: &[String]) {
        let ids = self.held_ids(key, observation_ids);
        self.drop_held(key, &ids);
        let Ok(store) = queue_store(self.data_dir()) else {
            return;
        };
        if let Err(e) = store.complete(&ids, self.now_ms()).await {
            log::warn(
                "service",
                "ingest queue complete failed",
                &[("error", Value::String(e.to_string()))],
            );
        }
    }

    /// Drops the buffer of `key` and fails its items for good: the origin
    /// that queued them no longer holds `write`.
    pub(crate) async fn refuse_held(&self, key: &str, fault: &Fault) {
        let ids = {
            let mut buf = self.buffer.lock();
            let ids = buf.observation_ids(key).to_vec();
            buf.clear(key);
            ids
        };
        self.fail_turns(key, &ids, fault.message(), 1).await;
        self.writers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(key);
    }

    pub(crate) async fn fail_turns(
        &self,
        key: &str,
        observation_ids: &[String],
        error: &str,
        max: u32,
    ) {
        let ids = self.held_ids(key, observation_ids);
        self.drop_held(key, &ids);
        let Ok(store) = queue_store(self.data_dir()) else {
            return;
        };
        let (_, _, base) = self.queue_limits();
        match store.fail(&ids, error, self.now_ms(), max, base).await {
            Ok(f) => {
                bfm_core::metrics::add("bfm_ingest_retries_total", &[], f.retried as f64);
                bfm_core::metrics::add("bfm_ingest_failures_total", &[], f.failed as f64);
                if f.failed > 0 {
                    log::warn(
                        "service",
                        "ingest queue failed turns for good",
                        &[
                            ("turns", Value::String(f.failed.to_string())),
                            ("attempts", Value::String(max.to_string())),
                            ("error", Value::String(error.to_string())),
                        ],
                    );
                }
            }
            Err(e) => log::warn(
                "service",
                "ingest queue fail update failed",
                &[("error", Value::String(e.to_string()))],
            ),
        }
    }

    pub async fn queue_tick(&self, now_ms: f64) -> usize {
        let Ok(store) = queue_store(self.data_dir()) else {
            return 0;
        };
        let now = millis(now_ms);
        let (max, lease, _) = self.queue_limits();
        let held: Vec<i64> = self
            .held
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .flat_map(|rows| rows.iter().map(|(_, id)| *id))
            .collect();
        if let Err(e) = store.extend(&held, &self.worker, lease, now).await {
            log::warn(
                "service",
                "ingest queue lease extension failed",
                &[("error", Value::String(e.to_string()))],
            );
        }
        if let Err(e) = store.release_expired(now, max).await {
            log::warn(
                "service",
                "ingest queue lease sweep failed",
                &[("error", Value::String(e.to_string()))],
            );
        }
        let mut loaded = 0;
        match store.groups(KIND_TURN, now, GROUPS_PER_TICK).await {
            Ok(groups) => {
                for g in groups {
                    let Some(session) = g.session else { continue };
                    let live = self.buffer.lock().keys();
                    if live.iter().any(|key| session_of(key) == Some(&session)) {
                        continue;
                    }
                    loaded += self.rehydrate(&store, &session, now).await;
                }
            }
            Err(e) => log::warn(
                "service",
                "ingest queue scan failed",
                &[("error", Value::String(e.to_string()))],
            ),
        }
        let keep = i64::from(DONE_RETENTION_DAYS) * 86_400_000;
        if let Err(e) = store.purge_done(now - keep).await {
            log::warn(
                "service",
                "ingest queue purge failed",
                &[("error", Value::String(e.to_string()))],
            );
        }
        loaded
    }

    async fn rehydrate(
        &self,
        store: &bfm_store::registry::AnyStateStore,
        session: &str,
        now: i64,
    ) -> usize {
        let (_, lease, _) = self.queue_limits();
        let claim = Claim {
            kind: Some(KIND_TURN),
            session: Some(session),
        };
        let items = match store
            .claim(claim, CLAIM_PER_SESSION, &self.worker, lease, now)
            .await
        {
            Ok(items) => items,
            Err(e) => {
                log::warn(
                    "service",
                    "ingest queue claim failed",
                    &[("error", Value::String(e.to_string()))],
                );
                return 0;
            }
        };
        type TokenBatch<'a> = (String, Vec<(&'a Item, TurnPayload, Turn)>);
        let mut by_token: Vec<TokenBatch<'_>> = Vec::new();
        let mut bad = Vec::new();
        for item in &items {
            let Some((payload, turn)) = item_turn(item) else {
                bad.push(item.id);
                continue;
            };
            let token = payload.origin.token.clone();
            match by_token.iter_mut().find(|(held, _)| *held == token) {
                Some((_, rows)) => rows.push((item, payload, turn)),
                None => by_token.push((token, vec![(item, payload, turn)])),
            }
        }
        if !bad.is_empty()
            && let Err(e) = store
                .fail(&bad, "unreadable payload", now, 1, RETRY_BASE_MS)
                .await
        {
            log::warn(
                "service",
                "ingest queue could not fail unreadable items",
                &[("error", Value::String(e.to_string()))],
            );
        }
        let loaded = by_token.len();
        for (token, rows) in by_token {
            let key = key_of(self.graph().as_str(), &token, session);
            let opened = rows.iter().map(|(i, ..)| i.created_ms).min().unwrap_or(now) as f64;
            let held = rows
                .iter()
                .map(|(i, p, _)| (p.observation_id.clone(), i.id))
                .collect();
            let observation_ids = rows.iter().map(|(_, p, _)| p.observation_id.clone());
            let observation_ids = observation_ids.collect();
            let last = rows.last().map(|(_, p, _)| p.clone());
            self.buffer.lock().restore(
                &key,
                Some(BufferEntry {
                    turns: rows.into_iter().map(|(.., turn)| turn).collect(),
                    observation_ids,
                    opened_at_ms: opened,
                }),
            );
            self.held
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(key.clone(), held);
            if let Some(last) = last {
                self.remember_session(&key, last);
            }
        }
        loaded
    }

    fn remember_session(&self, key: &str, last: TurnPayload) {
        let req = ObserveRequest {
            session_key: last.session_key,
            role: Role::User,
            content: String::new(),
            flush: true,
            agent: last.agent,
            observed_at: None,
            turn_id: None,
            workspace: last.workspace,
        };
        let graph: GraphName = self.graph().clone();
        self.remember_writer(key, &graph, &last.origin, &req);
    }

    pub async fn import_pending(&self, now_ms: f64) -> PendingImport {
        let mut out = PendingImport::default();
        let dir = self.data_dir().join("state").join("pending");
        let Ok(names) = list_state_files(&dir).await else {
            return out;
        };
        if names.is_empty() {
            return out;
        }
        let mut buffers = Vec::new();
        for name in names {
            let Some(hash) = name.strip_suffix(".json") else {
                continue;
            };
            let path = dir.join(&name);
            let Ok(Some(raw)) = read_state(&path).await else {
                continue;
            };
            let Ok(entry) = serde_json::from_str::<PendingEntry>(&raw) else {
                continue;
            };
            buffers.push((hash.to_owned(), path, raw, entry));
        }
        let oldest_fresh = buffers
            .iter()
            .map(|(.., entry)| entry.opened_at_ms.as_f64().unwrap_or(0.0))
            .filter(|opened| now_ms - opened <= PENDING_MAX_AGE_MS)
            .min_by(f64::total_cmp);
        let mut seen: Option<Seen> = None;
        for (hash, path, raw, entry) in buffers {
            let opened = entry.opened_at_ms.as_f64().unwrap_or(0.0);
            let stale = now_ms - opened > PENDING_MAX_AGE_MS;
            let found = if stale {
                None
            } else {
                if seen.is_none() {
                    let since = oldest_fresh.unwrap_or(now_ms) - 3_600_000.0;
                    seen = Some(self.observed_since(since).await);
                }
                seen.as_ref().and_then(|m| {
                    entry.observation_ids.iter().find_map(|id| {
                        let (ns, sk, tok) = m.get(id)?;
                        let key = pending_key(ns, sk);
                        (sha256_hex(&key) == hash).then(|| (ns.clone(), sk.clone(), tok.clone()))
                    })
                })
            };
            let items = match found {
                Some((_, sk, tok)) => {
                    out.queued += 1;
                    self.pending_items(&hash, &entry, &sk, tok.as_deref())
                }
                None => {
                    let reason = if stale { "expired" } else { "unmatched" };
                    if stale {
                        out.expired += 1;
                    } else {
                        out.unmatched += 1;
                    }
                    vec![NewItem {
                        external_id: Some(format!("pending:{hash}")),
                        status: Status::Failed,
                        last_error: Some(reason.to_owned()),
                        ..NewItem::queued(
                            "pending-import",
                            KIND_TURN,
                            &iso_instant(opened).unwrap_or_default(),
                            raw,
                        )
                    }]
                }
            };
            if self.enqueue_items(&items).await.is_ok()
                && let Err(e) = remove_state_file(&path).await
            {
                log::warn(
                    "service",
                    "pending buffer was queued but not removed",
                    &[
                        ("hash", Value::String(hash.to_string())),
                        ("error", Value::String(e.to_string())),
                    ],
                );
            }
        }
        log::info(
            "service",
            "pending buffers imported",
            &[
                ("queued", Value::String(out.queued.to_string())),
                ("expired", Value::String(out.expired.to_string())),
                ("unmatched", Value::String(out.unmatched.to_string())),
            ],
        );
        out
    }

    async fn observed_since(&self, since_ms: f64) -> Seen {
        let mut seen = HashMap::new();
        let Ok(rows) = read_log_since(self.data_dir(), self.graph().as_str(), since_ms).await
        else {
            return seen;
        };
        for row in rows.into_iter().filter(|r| r.stage == "observed") {
            seen.insert(
                row.observation_id,
                (row.namespace, row.session_key, row.token_id),
            );
        }
        seen
    }

    fn pending_items(
        &self,
        hash: &str,
        entry: &PendingEntry,
        session: &str,
        token: Option<&str>,
    ) -> Vec<NewItem> {
        entry
            .turns
            .iter()
            .enumerate()
            .filter_map(|(i, t)| {
                let obs = entry
                    .observation_ids
                    .get(i)
                    .cloned()
                    .unwrap_or_else(|| format!("pending:{hash}:{i}"));
                let tok = t.token_id.clone().or_else(|| token.map(str::to_owned));
                let payload = TurnPayload {
                    session_key: session.to_owned(),
                    observation_id: obs.clone(),
                    role: t.role.clone(),
                    content: t.content.clone(),
                    at: t.at.clone(),
                    origin: Origin {
                        principal: String::new(),
                        token: tok.clone().unwrap_or_else(|| LOCAL.to_owned()),
                    },
                    label: None,
                    workspace: None,
                    agent: None,
                };
                Some(NewItem {
                    external_id: Some(obs),
                    session: Some(session.to_owned()),
                    actor: tok,
                    ..NewItem::queued(
                        "pending-import",
                        KIND_TURN,
                        &t.at,
                        serde_json::to_string(&payload).ok()?,
                    )
                })
            })
            .collect()
    }
}
