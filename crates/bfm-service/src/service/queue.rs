use bfm_core::js_json::JsonValue;
use bfm_core::log;
use std::collections::HashMap;

use bfm_core::access::{AccessContext, Capabilities};
use bfm_core::temporal::iso_instant;
use bfm_store::ingest_queue::{
    Claim, EnqueueError, Enqueued, IngestQueueStore, Item, NewItem, Status,
};
use bfm_store::locator::sha256_hex;
use bfm_store::queue_any::queue_store;
use bfm_store::registry::{list_state_files, read_state, remove_state_file};
use serde::{Deserialize, Serialize};

use crate::agent_identity::AgentIdentity;
use crate::buffer::{BufferEntry, Role, Turn};
use crate::fault::{Fault, ServiceCode};
use crate::ingest_log::read_log_since;

use super::MemoryService;
use super::buffer::PendingEntry;
use super::idle_flush::SavedAccess;
use super::observe::ObserveRequest;

const SOURCE_OBSERVE: &str = "observe";
pub const KIND_TURN: &str = "turn";
const PENDING_MAX_AGE_MS: f64 = 7.0 * 86_400_000.0;
const RETRY_BASE_MS: i64 = 60_000;
const GROUPS_PER_TICK: usize = 64;
const CLAIM_PER_SESSION: usize = 1_000;
const UNKNOWN_NAMESPACE: &str = "unknown";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Access {
    pub token_id: String,
    pub read_namespaces: Vec<String>,
    pub write_namespace: String,
    pub admin: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnPayload {
    pub session_key: String,
    pub observation_id: String,
    pub role: String,
    pub content: String,
    pub at: String,
    pub access: Access,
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

pub(crate) fn key_of(namespace: &str, session: &str) -> String {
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
        token_id: Some(payload.access.token_id.clone()),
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

impl<S: bfm_store::port::StorageLike + 'static> MemoryService<S> {
    pub(crate) fn queue_limits(&self) -> (u32, i64, i64) {
        (
            self.cfg.ingest_queue_max_attempts,
            i64::from(self.cfg.ingest_queue_lease_secs) * 1_000,
            RETRY_BASE_MS,
        )
    }

    pub(crate) fn now_ms(&self) -> i64 {
        millis((self.clock.wall_ms)())
    }

    pub async fn enqueue_items(&self, items: &[NewItem]) -> Result<Vec<Enqueued>, Fault> {
        let store = queue_store(&self.data_dir)?;
        store
            .enqueue(
                items,
                Some(u64::from(self.cfg.ingest_queue_max_depth)),
                self.now_ms(),
            )
            .await
            .map_err(full_error)
    }

    pub(crate) async fn hold_turn(
        &self,
        key: &str,
        context: &AccessContext<'_>,
        req: &ObserveRequest,
        observation_id: &str,
        at: &str,
    ) -> Result<Option<i64>, Fault> {
        let namespace = context.write_namespace;
        let payload = TurnPayload {
            session_key: req.session_key.clone(),
            observation_id: observation_id.to_owned(),
            role: req.role.as_str().to_owned(),
            content: req.content.clone(),
            at: at.to_owned(),
            access: Access {
                token_id: context.token_id.to_owned(),
                read_namespaces: context.read_namespaces.to_vec(),
                write_namespace: namespace.to_owned(),
                admin: context.capabilities.admin,
            },
            workspace: req.workspace.clone(),
            agent: req.agent.clone(),
        };
        let now = self.now_ms();
        let (_, lease, _) = self.queue_limits();
        let item = NewItem {
            external_id: Some(observation_id.to_owned()),
            session: Some(req.session_key.clone()),
            actor: Some(context.token_id.to_owned()),
            status: Status::Claimed,
            claimed_by: Some(self.worker.clone()),
            lease_until_ms: Some(now + lease),
            ..NewItem::queued(
                namespace,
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
                let store = queue_store(&self.data_dir)?;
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
        let Ok(store) = queue_store(&self.data_dir) else {
            return;
        };
        if let Err(e) = store.release(&ids, self.now_ms()).await {
            log::warn(
                "service",
                "ingest queue release failed",
                &[("error", JsonValue::String(e.to_string()))],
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
        let Ok(store) = queue_store(&self.data_dir) else {
            return;
        };
        if let Err(e) = store.complete(&ids, self.now_ms()).await {
            log::warn(
                "service",
                "ingest queue complete failed",
                &[("error", JsonValue::String(e.to_string()))],
            );
        }
    }

    pub(crate) async fn fail_turns(&self, key: &str, observation_ids: &[String], error: &str) {
        let ids = self.held_ids(key, observation_ids);
        self.drop_held(key, &ids);
        let Ok(store) = queue_store(&self.data_dir) else {
            return;
        };
        let (max, _, base) = self.queue_limits();
        match store.fail(&ids, error, self.now_ms(), max, base).await {
            Ok(f) => {
                bfm_core::metrics::add("bfm_ingest_retries_total", &[], f.retried as f64);
                bfm_core::metrics::add("bfm_ingest_failures_total", &[], f.failed as f64);
                if f.failed > 0 {
                    log::warn(
                        "service",
                        "ingest queue failed turns for good",
                        &[
                            ("turns", JsonValue::String(f.failed.to_string())),
                            ("attempts", JsonValue::String(max.to_string())),
                            ("error", JsonValue::String(error.to_string())),
                        ],
                    );
                }
            }
            Err(e) => log::warn(
                "service",
                "ingest queue fail update failed",
                &[("error", JsonValue::String(e.to_string()))],
            ),
        }
    }

    pub async fn queue_tick(&self, now_ms: f64) -> usize {
        let Ok(store) = queue_store(&self.data_dir) else {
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
                &[("error", JsonValue::String(e.to_string()))],
            );
        }
        if let Err(e) = store.release_expired(now, max).await {
            log::warn(
                "service",
                "ingest queue lease sweep failed",
                &[("error", JsonValue::String(e.to_string()))],
            );
        }
        let mut loaded = 0;
        match store.groups(KIND_TURN, now, GROUPS_PER_TICK).await {
            Ok(groups) => {
                for g in groups {
                    let Some(session) = g.session else { continue };
                    let key = key_of(&g.namespace, &session);
                    if self.buffer.lock().snapshot(&key).is_some() {
                        continue;
                    }
                    if self
                        .rehydrate(&store, &key, &g.namespace, &session, now)
                        .await
                    {
                        loaded += 1;
                    }
                }
            }
            Err(e) => log::warn(
                "service",
                "ingest queue scan failed",
                &[("error", JsonValue::String(e.to_string()))],
            ),
        }
        let keep = i64::from(self.cfg.ingest_queue_done_retention_days) * 86_400_000;
        if let Err(e) = store.purge_done(now - keep).await {
            log::warn(
                "service",
                "ingest queue purge failed",
                &[("error", JsonValue::String(e.to_string()))],
            );
        }
        loaded
    }

    async fn rehydrate(
        &self,
        store: &bfm_store::registry::AnyStateStore,
        key: &str,
        namespace: &str,
        session: &str,
        now: i64,
    ) -> bool {
        let (_, lease, _) = self.queue_limits();
        let claim = Claim {
            kind: Some(KIND_TURN),
            namespace: Some(namespace),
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
                    &[("error", JsonValue::String(e.to_string()))],
                );
                return false;
            }
        };
        let mut turns = Vec::new();
        let mut obs = Vec::new();
        let mut held = Vec::new();
        let mut last: Option<TurnPayload> = None;
        let mut bad = Vec::new();
        for item in &items {
            match item_turn(item) {
                Some((payload, turn)) => {
                    obs.push(payload.observation_id.clone());
                    held.push((payload.observation_id.clone(), item.id));
                    turns.push(turn);
                    last = Some(payload);
                }
                None => bad.push(item.id),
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
                &[("error", JsonValue::String(e.to_string()))],
            );
        }
        let Some(last) = last else { return false };
        let opened = items.iter().map(|i| i.created_ms).min().unwrap_or(now) as f64;
        self.buffer.lock().restore(
            key,
            Some(BufferEntry {
                turns,
                observation_ids: obs,
                opened_at_ms: opened,
            }),
        );
        self.held
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.to_owned(), held);
        self.remember_session(key, last);
        true
    }

    fn remember_session(&self, key: &str, last: TurnPayload) {
        let access = SavedAccess {
            token_id: last.access.token_id.clone(),
            read_namespaces: last.access.read_namespaces.clone(),
            write_namespace: last.access.write_namespace.clone(),
            capabilities: Capabilities {
                admin: last.access.admin,
            },
        };
        let ctx = access.context();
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
        self.remember_writer(key, &ctx, &req);
    }

    pub async fn import_pending(&self, now_ms: f64) -> PendingImport {
        let mut out = PendingImport::default();
        let dir = self.data_dir.join("state").join("pending");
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
                        let key = key_of(ns, sk);
                        (sha256_hex(&key) == hash).then(|| (ns.clone(), sk.clone(), tok.clone()))
                    })
                })
            };
            let items = match found {
                Some((ns, sk, tok)) => {
                    out.queued += 1;
                    self.pending_items(&hash, &entry, &ns, &sk, tok.as_deref())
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
                            UNKNOWN_NAMESPACE,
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
                        ("hash", JsonValue::String(hash.to_string())),
                        ("error", JsonValue::String(e.to_string())),
                    ],
                );
            }
        }
        log::info(
            "service",
            "pending buffers imported",
            &[
                ("queued", JsonValue::String(out.queued.to_string())),
                ("expired", JsonValue::String(out.expired.to_string())),
                ("unmatched", JsonValue::String(out.unmatched.to_string())),
            ],
        );
        out
    }

    async fn observed_since(&self, since_ms: f64) -> Seen {
        let mut seen = HashMap::new();
        for ns in &self.cfg.namespaces {
            let Ok(rows) = read_log_since(&self.data_dir, &ns.name, since_ms).await else {
                continue;
            };
            for row in rows.into_iter().filter(|r| r.stage == "observed") {
                seen.insert(
                    row.observation_id,
                    (row.namespace, row.session_key, row.token_id),
                );
            }
        }
        seen
    }

    fn pending_items(
        &self,
        hash: &str,
        entry: &PendingEntry,
        namespace: &str,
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
                    access: Access {
                        token_id: tok.clone().unwrap_or_else(|| "local".to_owned()),
                        read_namespaces: vec![namespace.to_owned()],
                        write_namespace: namespace.to_owned(),
                        admin: false,
                    },
                    workspace: None,
                    agent: None,
                };
                Some(NewItem {
                    external_id: Some(obs),
                    session: Some(session.to_owned()),
                    actor: tok,
                    ..NewItem::queued(
                        namespace,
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
