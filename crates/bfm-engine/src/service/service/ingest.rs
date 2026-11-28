use crate::core::access::{Origin, Permit, Write};
use crate::core::source_turn::SourceTurn;
use crate::core::temporal::{iso_instant, parse_instant};
use crate::store::ingest_queue::{
    EnqueueError, Enqueued, IngestQueueStore as _, NewItem, Status as ItemStatus,
};
use crate::store::locator::sha256_hex;
use crate::store::port::StorageLike;
use crate::store::queue_any::queue_store;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::service::admin::eff::{n, obj, s};
use crate::service::agent_identity::AgentIdentity;
use crate::service::fault::{Fault, ServiceCode};
use crate::service::ingest_log::{ObservedInput, observed_entry};
use crate::service::sanitize::screen_content;
use crate::service::sources;

use super::MemoryService;

const SOURCE_OBSERVE: &str = "observe";
const KIND_TURN: &str = "turn";
const KIND_DOCUMENT: &str = "document";
const KIND_FACT: &str = "fact";
const KIND_EVENT: &str = "event";

const SOURCE_MAX: usize = 128;
const EXTERNAL_ID_MAX: usize = 256;
const PAYLOAD_MAX: usize = 262_144;
const FUTURE_SKEW_MS: f64 = 86_400_000.0;
const EVENT_TEXT_MAX: usize = 2_000;

/// Who said a turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    User,
    Assistant,
    System,
    Tool,
}

impl Role {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::System => "system",
            Self::Tool => "tool",
        }
    }

    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "user" => Some(Self::User),
            "assistant" => Some(Self::Assistant),
            "system" => Some(Self::System),
            "tool" => Some(Self::Tool),
            _ => None,
        }
    }
}

/// Request to record a conversation turn and enqueue it for asynchronous extraction.
#[derive(Clone, Debug)]
pub struct ObserveRequest {
    pub session_key: String,
    pub role: Role,
    pub content: String,
    pub flush: bool,
    pub agent: Option<AgentIdentity>,
    pub observed_at: Option<String>,
    pub turn_id: Option<String>,
    /// The repository or directory the session works in; memories drawn
    /// from the turn carry it.
    pub workspace: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Accepted,
    Duplicate,
    Rejected,
}

impl Verdict {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::Duplicate => "duplicate",
            Self::Rejected => "rejected",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reject {
    ItemInvalid,
    SourceMissing,
    SourceTooLong,
    KindMissing,
    ExternalIdInvalid,
    ExternalIdTooLong,
    AtInvalid,
    AtInFuture,
    SessionInvalid,
    PayloadMissing,
    PayloadInvalid,
    PayloadTooLarge,
    SessionMissing,
    RoleInvalid,
    ContentMissing,
    NeverStore,
    CategoryMissing,
    StructuredAttributesInvalid,
    DocumentSourceUnsupported,
    TextMissing,
    KindInvalid,
}

impl Reject {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ItemInvalid => "item_invalid",
            Self::SourceMissing => "source_missing",
            Self::SourceTooLong => "source_too_long",
            Self::KindMissing => "kind_missing",
            Self::ExternalIdInvalid => "external_id_invalid",
            Self::ExternalIdTooLong => "external_id_too_long",
            Self::AtInvalid => "at_invalid",
            Self::AtInFuture => "at_in_future",
            Self::SessionInvalid => "session_invalid",
            Self::PayloadMissing => "payload_missing",
            Self::PayloadInvalid => "payload_invalid",
            Self::PayloadTooLarge => "payload_too_large",
            Self::SessionMissing => "session_missing",
            Self::RoleInvalid => "role_invalid",
            Self::ContentMissing => "content_missing",
            Self::NeverStore => "never_store",
            Self::CategoryMissing => "category_missing",
            Self::StructuredAttributesInvalid => "structured_attributes_invalid",
            Self::DocumentSourceUnsupported => "document_source_unsupported",
            Self::TextMissing => "text_missing",
            Self::KindInvalid => "kind_invalid",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IngestResult {
    pub index: usize,
    pub id: Option<i64>,
    pub status: Verdict,
    pub reason: Option<Reject>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IngestOut {
    pub results: Vec<IngestResult>,
    pub depth: u64,
    pub credit: u64,
}

impl IngestOut {
    #[must_use]
    pub fn to_json(&self) -> Value {
        let count = |status: Verdict| self.results.iter().filter(|r| r.status == status).count();
        let rows = self
            .results
            .iter()
            .map(|r| {
                let mut row = vec![
                    ("index", n(r.index as f64)),
                    ("status", s(r.status.as_str())),
                ];
                if let Some(id) = r.id {
                    row.push(("id", n(id as f64)));
                }
                if let Some(reason) = r.reason {
                    row.push(("reason", s(reason.as_str())));
                }
                obj(row)
            })
            .collect();
        obj(vec![
            ("results", Value::Array(rows)),
            ("accepted", n(count(Verdict::Accepted) as f64)),
            ("duplicate", n(count(Verdict::Duplicate) as f64)),
            ("rejected", n(count(Verdict::Rejected) as f64)),
            ("depth", n(self.depth as f64)),
            ("credit", n(self.credit as f64)),
        ])
    }
}

fn origin_of<'de, D: Deserializer<'de>>(de: D) -> Result<Origin, D::Error> {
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
struct TurnPayload {
    session_key: String,
    observation_id: String,
    role: String,
    content: String,
    at: String,
    #[serde(alias = "access", deserialize_with = "origin_of")]
    origin: Origin,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    workspace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    agent: Option<AgentIdentity>,
}

#[derive(Serialize, Deserialize)]
struct Work {
    #[serde(alias = "access", deserialize_with = "origin_of")]
    origin: Origin,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    agent: Option<AgentIdentity>,
    body: Value,
}

struct Stamp<'a> {
    origin: &'a Origin,
    namespace: &'a str,
}

struct Prepared {
    item: NewItem,
    observed: Option<ObservedInput>,
    turn: Option<SourceTurn>,
}

fn text_of<'a>(body: &'a Value, key: &str) -> Option<&'a str> {
    body.get(key)
        .and_then(Value::as_str)
        .filter(|t| !t.trim().is_empty())
}

fn pairs_of(body: &Value) -> Result<Option<Vec<(String, String)>>, Reject> {
    match body.get("structuredAttributes") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(map)) => map
            .iter()
            .map(|(k, v)| {
                v.as_str()
                    .map(|v| (k.clone(), v.to_owned()))
                    .ok_or(Reject::StructuredAttributesInvalid)
            })
            .collect::<Result<Vec<_>, _>>()
            .map(Some),
        Some(_) => Err(Reject::StructuredAttributesInvalid),
    }
}

fn event_text(body: &Value) -> String {
    let raw = body
        .get("text")
        .and_then(Value::as_str)
        .map_or_else(|| body.to_string(), str::to_owned);
    raw.chars().take(EVENT_TEXT_MAX).collect()
}

fn rejected(index: usize, reason: Reject) -> IngestResult {
    IngestResult {
        index,
        id: None,
        status: Verdict::Rejected,
        reason: Some(reason),
    }
}

struct Common<'a> {
    source: &'a str,
    kind: &'a str,
    external: Option<String>,
    at: String,
    session: Option<String>,
    label: Option<String>,
    body: &'a Value,
}

fn opt_text(raw: &Value, key: &str, invalid: Reject) -> Result<Option<String>, Reject> {
    match raw.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(t)) if !t.trim().is_empty() => Ok(Some(t.clone())),
        Some(_) => Err(invalid),
    }
}

fn common(raw: &Value, now: f64) -> Result<Common<'_>, Reject> {
    let Value::Object(_) = raw else {
        return Err(Reject::ItemInvalid);
    };
    let source = text_of(raw, "source").ok_or(Reject::SourceMissing)?;
    if source.chars().count() > SOURCE_MAX {
        return Err(Reject::SourceTooLong);
    }
    let kind = text_of(raw, "kind").ok_or(Reject::KindMissing)?;
    let external = opt_text(raw, "externalId", Reject::ExternalIdInvalid)?;
    if external
        .as_ref()
        .is_some_and(|e| e.chars().count() > EXTERNAL_ID_MAX)
    {
        return Err(Reject::ExternalIdTooLong);
    }
    let at_ms = match raw.get("at") {
        None | Some(Value::Null) => now,
        Some(Value::String(t)) => parse_instant(t).ok_or(Reject::AtInvalid)?,
        Some(_) => return Err(Reject::AtInvalid),
    };
    if at_ms > now + FUTURE_SKEW_MS {
        return Err(Reject::AtInFuture);
    }
    let at = iso_instant(at_ms).ok_or(Reject::AtInvalid)?;
    let session = opt_text(raw, "session", Reject::SessionInvalid)?;
    let label = raw.get("actor").and_then(Value::as_str).map(str::to_owned);
    let body = raw.get("payload").ok_or(Reject::PayloadMissing)?;
    if !body.is_object() {
        return Err(Reject::PayloadInvalid);
    }
    if body.to_string().len() > PAYLOAD_MAX {
        return Err(Reject::PayloadTooLarge);
    }
    Ok(Common {
        source,
        kind,
        external,
        at,
        session,
        label,
        body,
    })
}

fn work_payload(
    origin: &Origin,
    agent: Option<&AgentIdentity>,
    c: &Common<'_>,
) -> Result<String, Reject> {
    let body = c.body;
    serde_json::to_string(&Work {
        origin: origin.clone(),
        label: c.label.clone(),
        agent: agent.cloned(),
        body: body.clone(),
    })
    .map_err(|_| Reject::PayloadInvalid)
}

fn prepare(
    ctx: &Stamp<'_>,
    agent: Option<&AgentIdentity>,
    raw: &Value,
    now: f64,
    never_store: &[crate::service::sanitize::NeverStoreRule],
) -> Result<Prepared, Reject> {
    let c = common(raw, now)?;
    let base = NewItem {
        external_id: c.external.clone(),
        session: c.session.clone(),
        actor: Some(ctx.origin.principal.clone()),
        ..NewItem::queued(c.source, c.kind, &c.at, String::new())
    };
    match c.kind {
        KIND_TURN => prepare_turn(ctx, agent, c, base, never_store),
        KIND_FACT => {
            pairs_of(c.body)?;
            text_of(c.body, "content").ok_or(Reject::ContentMissing)?;
            text_of(c.body, "category").ok_or(Reject::CategoryMissing)?;
            if !crate::service::sanitize::screen_value(c.body, never_store).store {
                return Err(Reject::NeverStore);
            }
            Ok(deferred(base, work_payload(ctx.origin, agent, &c)?))
        }
        KIND_DOCUMENT => {
            if c.body.get("source").is_some()
                || c.body.get("path").is_some()
                || c.body.get("url").is_some()
            {
                return Err(Reject::DocumentSourceUnsupported);
            }
            text_of(c.body, "text").ok_or(Reject::TextMissing)?;
            if !crate::service::sanitize::screen_value(c.body, never_store).store {
                return Err(Reject::NeverStore);
            }
            Ok(deferred(base, work_payload(ctx.origin, agent, &c)?))
        }
        KIND_EVENT => prepare_event(ctx, agent, c, base, never_store),
        _ => Err(Reject::KindInvalid),
    }
}

fn deferred(base: NewItem, payload: String) -> Prepared {
    Prepared {
        item: NewItem { payload, ..base },
        observed: None,
        turn: None,
    }
}

fn prepare_turn(
    ctx: &Stamp<'_>,
    agent: Option<&AgentIdentity>,
    c: Common<'_>,
    base: NewItem,
    never_store: &[crate::service::sanitize::NeverStoreRule],
) -> Result<Prepared, Reject> {
    let namespace = ctx.namespace;
    let session = c.session.ok_or(Reject::SessionMissing)?;
    let role = match text_of(c.body, "role") {
        Some("user") => "user",
        Some("assistant") => "assistant",
        _ => return Err(Reject::RoleInvalid),
    };
    let content = text_of(c.body, "content").ok_or(Reject::ContentMissing)?;
    if !screen_content(content, never_store).store {
        return Err(Reject::NeverStore);
    }
    let observation_id = c.external.unwrap_or_else(|| {
        let hex = sha256_hex(&format!(
            "{namespace}\0{}\0{session}\0{role}\0{}\0{content}",
            c.source, c.at
        ));
        uuid::Uuid::parse_str(&hex[..32]).map_or(hex, |u| u.to_string())
    });
    let payload = TurnPayload {
        session_key: session.clone(),
        observation_id: observation_id.clone(),
        role: role.to_owned(),
        content: content.to_owned(),
        at: c.at.clone(),
        origin: ctx.origin.clone(),
        label: c.label.clone(),
        workspace: None,
        agent: agent.cloned(),
    };
    Ok(Prepared {
        item: NewItem {
            external_id: Some(observation_id.clone()),
            session: Some(session.clone()),
            payload: serde_json::to_string(&payload).map_err(|_| Reject::PayloadInvalid)?,
            ..base
        },
        observed: Some(ObservedInput {
            at: Some(c.at.clone()),
            namespace: namespace.to_owned(),
            session_key: session.clone(),
            observation_id: observation_id.clone(),
            role: Some(role.to_owned()),
            content: Some(content.to_owned()),
            never_store: never_store.to_vec(),
            token_id: Some(ctx.origin.token.clone()),
        }),
        turn: Some(SourceTurn {
            id: sources::turn_id(&observation_id),
            namespace: namespace.to_owned(),
            session_key: session,
            pos: 0,
            role: role.to_owned(),
            at: c.at,
            text: content.to_owned(),
        }),
    })
}

fn prepare_event(
    ctx: &Stamp<'_>,
    agent: Option<&AgentIdentity>,
    c: Common<'_>,
    base: NewItem,
    never_store: &[crate::service::sanitize::NeverStoreRule],
) -> Result<Prepared, Reject> {
    if !crate::service::sanitize::screen_value(c.body, never_store).store {
        return Err(Reject::NeverStore);
    }
    let id = c
        .external
        .clone()
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    Ok(Prepared {
        item: NewItem {
            status: ItemStatus::Done,
            external_id: c.external.clone(),
            payload: work_payload(ctx.origin, agent, &c)?,
            ..base
        },
        observed: Some(ObservedInput {
            at: Some(c.at),
            namespace: ctx.namespace.to_owned(),
            session_key: c.session.unwrap_or_else(|| c.source.to_owned()),
            observation_id: id,
            role: Some("event".to_owned()),
            content: Some(event_text(c.body)),
            never_store: never_store.to_vec(),
            token_id: Some(ctx.origin.token.clone()),
        }),
        turn: None,
    })
}

fn full_error(err: EnqueueError) -> Fault {
    match err {
        EnqueueError::Full { depth, max } => Fault::service(
            ServiceCode::RateLimited,
            format!("the ingest queue holds {depth} items and its limit is {max}; retry later"),
        ),
        EnqueueError::Store(e) => Fault::from(e),
    }
}

fn observation_id_of(namespace: &str, req: &ObserveRequest, now: &str) -> String {
    let id = match &req.turn_id {
        Some(t) => format!("{namespace}\0{}\0id\0{t}", req.session_key),
        None => format!(
            "{namespace}\0{}\0{}\0{}\0{}",
            req.session_key,
            req.role.as_str(),
            req.observed_at.as_deref().unwrap_or(now),
            req.content
        ),
    };
    let hex = crate::service::random::sha256_hex(&id);
    uuid::Uuid::parse_str(&hex[..32])
        .map(|u| u.to_string())
        .unwrap_or(hex)
}

impl<S: StorageLike + 'static> MemoryService<S> {
    async fn enqueue_items(&self, items: &[NewItem]) -> Result<Vec<Enqueued>, Fault> {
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

    /// Validates `req`, records its source turn and `observed` log entry, and
    /// enqueues a `kind = "turn"` item for asynchronous extraction by the
    /// standalone worker.
    pub async fn observe(
        &self,
        p: Permit<'_, Write>,
        req: &ObserveRequest,
    ) -> Result<Value, Fault> {
        if let Some(at) = &req.observed_at
            && parse_instant(at).is_none()
        {
            return Err(Fault::bad_request(
                "observedAt must be an ISO 8601 timestamp",
            ));
        }
        if req.session_key.trim().is_empty() {
            return Err(Fault::bad_request("sessionKey must not be empty"));
        }
        if req.content.trim().is_empty() {
            return Ok(obj(vec![("extracted", n(0.0))]));
        }

        let origin = p.actor().origin();
        let namespace = p.graph().as_str().to_owned();
        let policy = self.ingest_policy()?;
        let at = self.now();
        let turn_at = req.observed_at.clone().unwrap_or_else(|| at.clone());
        let observation_id = observation_id_of(&namespace, req, &at);

        let dup = self.has_turn(p, &observation_id).await;
        if dup {
            return Ok(obj(vec![("extracted", n(0.0))]));
        }

        self.log_entry(observed_entry(&ObservedInput {
            at: Some(at),
            namespace: namespace.clone(),
            session_key: req.session_key.clone(),
            observation_id: observation_id.clone(),
            role: Some(req.role.as_str().to_owned()),
            content: Some(req.content.clone()),
            never_store: policy.never_store.clone(),
            token_id: Some(origin.token.clone()),
        }))
        .await;
        self.record_turn(
            p,
            SourceTurn {
                id: sources::turn_id(&observation_id),
                namespace,
                session_key: req.session_key.clone(),
                pos: 0,
                role: req.role.as_str().to_owned(),
                at: turn_at.clone(),
                text: req.content.clone(),
            },
            &policy.never_store,
        )
        .await;

        if !screen_content(&req.content, &policy.never_store).store {
            return Ok(obj(vec![("extracted", n(0.0))]));
        }

        let payload = TurnPayload {
            session_key: req.session_key.clone(),
            observation_id: observation_id.clone(),
            role: req.role.as_str().to_owned(),
            content: req.content.clone(),
            at: turn_at.clone(),
            origin,
            label: None,
            workspace: req.workspace.clone(),
            agent: req.agent.clone(),
        };
        let item = NewItem {
            external_id: Some(observation_id),
            session: Some(req.session_key.clone()),
            actor: Some(p.actor().principal.clone()),
            ..NewItem::queued(
                SOURCE_OBSERVE,
                KIND_TURN,
                &turn_at,
                serde_json::to_string(&payload).map_err(|e| Fault::internal(e.to_string()))?,
            )
        };
        let _ = self.enqueue_items(&[item]).await?;
        Ok(obj(vec![("extracted", n(0.0))]))
    }

    /// Queues `items` for the permit's graph. Each row is stamped with the
    /// caller's account and token; an item's own `actor` is kept as a label.
    pub async fn ingest(
        &self,
        p: Permit<'_, Write>,
        agent: Option<&AgentIdentity>,
        items: &[Value],
    ) -> Result<IngestOut, Fault> {
        if items.is_empty() {
            return Err(Fault::bad_request("items must not be empty"));
        }
        let max = self.cfg().ingest_max_batch as usize;
        if items.len() > max {
            return Err(Fault::service(
                ServiceCode::TooLarge,
                format!(
                    "the batch holds {} items and the limit is {max}",
                    items.len()
                ),
            ));
        }
        let policy = self.ingest_policy()?;
        let now = self.now_ms() as f64;
        let origin = p.actor().origin();
        let ctx = &Stamp {
            origin: &origin,
            namespace: p.graph().as_str(),
        };
        let mut results: Vec<Option<IngestResult>> = vec![None; items.len()];
        let mut prepared: Vec<(usize, Prepared)> = Vec::new();
        for (index, raw) in items.iter().enumerate() {
            match prepare(ctx, agent, raw, now, &policy.never_store) {
                Ok(p) => prepared.push((index, p)),
                Err(reason) => results[index] = Some(rejected(index, reason)),
            }
        }
        if !prepared.is_empty() {
            let rows: Vec<NewItem> = prepared.iter().map(|(_, p)| p.item.clone()).collect();
            let out = self.enqueue_items(&rows).await?;
            let mut effects = Vec::new();
            for ((index, p), outcome) in prepared.into_iter().zip(out) {
                match outcome {
                    Enqueued::Accepted(id) => {
                        effects.push((p.observed, p.turn));
                        results[index] = Some(IngestResult {
                            index,
                            id: Some(id),
                            status: Verdict::Accepted,
                            reason: None,
                        });
                    }
                    Enqueued::Duplicate(id) => {
                        results[index] = Some(IngestResult {
                            index,
                            id: Some(id),
                            status: Verdict::Duplicate,
                            reason: None,
                        });
                    }
                }
            }
            for (observed, turn) in effects {
                if let Some(observed) = &observed {
                    self.log_entry(observed_entry(observed)).await;
                }
                if let Some(turn) = turn {
                    self.record_turn(p, turn, &policy.never_store).await;
                }
            }
        }
        let store = queue_store(self.data_dir())?;
        let stats = store.stats().await?;
        let depth = stats.queued + stats.claimed;
        let room = u64::from(self.cfg().ingest_queue_max_depth).saturating_sub(depth);
        Ok(IngestOut {
            results: results.into_iter().flatten().collect(),
            depth,
            credit: room.min(u64::from(self.cfg().ingest_max_batch)),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use crate::core::access::{Access, GraphName, LOCAL};
    use crate::store::queue_any::queue_store;
    use serde_json::json;

    use super::*;
    use crate::service::config::parse_config;
    use crate::service::sanitize::never_store_rule;
    use crate::service::service::{Clock, MemoryService, ServiceDeps};
    use crate::service::test_support::temp_dir;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn prepare_screens_nested_bodies_for_fact_document_and_event() {
        let dir = temp_dir("bfm-ingest-ns-");
        let storage = dir.storage();
        storage
            .ensure_directories()
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let cfg = parse_config(
            &json!({
                "data_dir": dir.path().display().to_string(),
                "storage_driver": "postgres",
                "database_url": dir.database_url(),
            }),
            &crate::core::compat::Env::new(),
            "/nonexistent-home",
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let mut deps = ServiceDeps::new(cfg, Arc::new(storage));
        deps.never_store =
            vec![never_store_rule("TOP_SECRET_ALPHA").unwrap_or_else(|e| panic!("{e}"))];
        deps.clock = Clock::fixed("2026-06-01T00:00:00.000Z", 1_780_272_000_000.0);
        let svc = MemoryService::open(deps).unwrap_or_else(|e| panic!("{e}"));
        let access = Access::full(LOCAL);
        let graph = GraphName::default();
        let p = access.permit(&graph).unwrap_or_else(|e| panic!("{e}"));

        let items = vec![
            json!({
                "source": "ci",
                "kind": "fact",
                "payload": {
                    "content": "Clean fact body.",
                    "category": "operational",
                    "structuredAttributes": {"token": "sk-proj-0123456789abcdefghij"}
                }
            }),
            json!({
                "source": "ci",
                "kind": "document",
                "payload": {
                    "text": "Clean document body.",
                    "title": "TOP_SECRET_ALPHA title"
                }
            }),
            json!({
                "source": "ci",
                "kind": "event",
                "externalId": "ev-secret-1",
                "payload": {
                    "text": "Clean event summary.",
                    "detail": {"secret": "TOP_SECRET_ALPHA"}
                }
            }),
        ];

        let out = svc
            .ingest(p, None, &items)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(out.results.len(), 3);
        for res in &out.results {
            assert_eq!(res.status, Verdict::Rejected, "{res:?}");
            assert_eq!(res.reason, Some(Reject::NeverStore), "{res:?}");
            assert!(
                res.id.is_none(),
                "rejected item must not be persisted: {res:?}"
            );
        }
        let q = queue_store(dir.path()).unwrap_or_else(|e| panic!("{e}"));
        let st = q.stats().await.unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(st.queued + st.claimed + st.done + st.failed, 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn observe_records_source_turn_log_and_enqueues_turn_for_worker() {
        let dir = temp_dir("bfm-observe-queue-");
        let storage = dir.storage();
        storage
            .ensure_directories()
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let cfg = parse_config(
            &json!({
                "data_dir": dir.path().display().to_string(),
                "storage_driver": "postgres",
                "database_url": dir.database_url(),
            }),
            &crate::core::compat::Env::new(),
            "/nonexistent-home",
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let mut deps = ServiceDeps::new(cfg, Arc::new(storage));
        deps.never_store =
            vec![never_store_rule("TOP_SECRET_ALPHA").unwrap_or_else(|e| panic!("{e}"))];
        deps.clock = Clock::fixed("2026-06-01T00:00:00.000Z", 1_780_272_000_000.0);
        let svc = MemoryService::open(deps).unwrap_or_else(|e| panic!("{e}"));
        let access = Access::full(LOCAL);
        let graph = GraphName::default();
        let p = access.permit(&graph).unwrap_or_else(|e| panic!("{e}"));

        let bad_at = ObserveRequest {
            session_key: "s1".to_owned(),
            role: Role::User,
            content: "hello".to_owned(),
            flush: false,
            agent: None,
            observed_at: Some("not a date".to_owned()),
            turn_id: None,
            workspace: None,
        };
        assert!(svc.observe(p, &bad_at).await.is_err());

        let secret = ObserveRequest {
            session_key: "s1".to_owned(),
            role: Role::System,
            content: "do not store TOP_SECRET_ALPHA".to_owned(),
            flush: false,
            agent: None,
            observed_at: None,
            turn_id: None,
            workspace: None,
        };
        let out = svc
            .observe(p, &secret)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(out, json!({"extracted": 0}));
        let q = queue_store(dir.path()).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(q.stats().await.unwrap_or_default().queued, 0);

        let req = ObserveRequest {
            session_key: "s1".to_owned(),
            role: Role::User,
            content: "The deploy window is Friday.".to_owned(),
            flush: false,
            agent: None,
            observed_at: Some("2026-06-01T00:00:00.000Z".to_owned()),
            turn_id: Some("t-1".to_owned()),
            workspace: Some("bfm".to_owned()),
        };
        let out = svc.observe(p, &req).await.unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(out, json!({"extracted": 0}));
        assert_eq!(q.stats().await.unwrap_or_default().queued, 1);

        let turns = crate::service::sources::read(dir.path(), "default")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].text, "The deploy window is Friday.");

        let log = crate::service::ingest_log::read_log(dir.path(), "default", usize::MAX)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(
            log.iter().any(|e| e.stage == "observed"
                && e.text.as_deref() == Some("The deploy window is Friday."))
        );
    }
}
