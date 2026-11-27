use bfm_core::access::{Origin, Permit, Write};
use bfm_core::json::num;
use bfm_core::log;
use bfm_core::source_turn::SourceTurn;
use bfm_core::temporal::{iso_instant, parse_instant};
use bfm_store::ingest_queue::{
    Claim, Enqueued, IngestQueueStore, Item, NewItem, Status as ItemStatus,
};
use bfm_store::locator::sha256_hex;
use bfm_store::port::StorageLike;
use bfm_store::queue_any::queue_store;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use bfm_service::admin::eff::{n, obj, s};
use bfm_service::agent_identity::AgentIdentity;
use bfm_service::fault::{Fault, ServiceCode};
use bfm_service::ingest_log::{ObservedInput, observed_entry};
use bfm_service::sanitize::screen_content;
use bfm_service::sources;

use super::imports::StartImport;
use super::queue::{KIND_TURN, MAX_ATTEMPTS, TurnPayload, origin_of};
use super::{Worker, refused};
use bfm_service::service::WriteRequest;

pub(super) const KIND_DOCUMENT: &str = "document";
pub(super) const KIND_FACT: &str = "fact";
pub(super) const KIND_EVENT: &str = "event";

const SOURCE_MAX: usize = 128;
const EXTERNAL_ID_MAX: usize = 256;
const PAYLOAD_MAX: usize = 262_144;
const FUTURE_SKEW_MS: f64 = 86_400_000.0;
const WORK_BATCH: usize = 50;
const WORK_ROUNDS: usize = 20;
const EVENT_TEXT_MAX: usize = 2_000;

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
    wake: bool,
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

fn fact_request(
    body: &Value,
    key: Option<String>,
    agent: Option<AgentIdentity>,
) -> Option<WriteRequest> {
    Some(WriteRequest {
        content: text_of(body, "content")?.to_owned(),
        category: text_of(body, "category")?.to_owned(),
        subject: body
            .get("subject")
            .and_then(Value::as_str)
            .map(str::to_owned),
        session_key: None,
        entity_ref: body
            .get("entityRef")
            .and_then(Value::as_str)
            .map(str::to_owned),
        structured_attributes: pairs_of(body).ok()?,
        sources: None,
        links: None,
        idempotency_key: key,
        agent,
    })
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
    never_store: &[bfm_service::sanitize::NeverStoreRule],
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
            if !bfm_service::sanitize::screen_value(c.body, never_store).store {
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
            if !bfm_service::sanitize::screen_value(c.body, never_store).store {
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
        wake: true,
    }
}

fn prepare_turn(
    ctx: &Stamp<'_>,
    agent: Option<&AgentIdentity>,
    c: Common<'_>,
    base: NewItem,
    never_store: &[bfm_service::sanitize::NeverStoreRule],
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
        wake: false,
    })
}

fn prepare_event(
    ctx: &Stamp<'_>,
    agent: Option<&AgentIdentity>,
    c: Common<'_>,
    base: NewItem,
    never_store: &[bfm_service::sanitize::NeverStoreRule],
) -> Result<Prepared, Reject> {
    if !bfm_service::sanitize::screen_value(c.body, never_store).store {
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
        wake: false,
    })
}

impl<S: StorageLike + 'static> Worker<S> {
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
            let mut wake = false;
            let mut effects = Vec::new();
            for ((index, p), outcome) in prepared.into_iter().zip(out) {
                match outcome {
                    Enqueued::Accepted(id) => {
                        wake |= p.wake;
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
            if wake {
                self.wake.notify_one();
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

    pub async fn wait_work(&self) {
        self.wake.notified().await;
    }

    pub async fn drain_work(&self, now_ms: f64) -> usize {
        let Ok(store) = queue_store(self.data_dir()) else {
            return 0;
        };
        let (_, lease, _) = self.queue_limits();
        let mut handled = 0;
        for kind in [KIND_FACT, KIND_DOCUMENT] {
            for _ in 0..WORK_ROUNDS {
                let claim = Claim {
                    kind: Some(kind),
                    ..Claim::default()
                };
                let items = match store
                    .claim(claim, WORK_BATCH, &self.worker, lease, now_ms as i64)
                    .await
                {
                    Ok(items) => items,
                    Err(e) => {
                        log::warn(
                            "service",
                            "ingest queue claim failed",
                            &[("error", Value::String(e.to_string()))],
                        );
                        break;
                    }
                };
                if items.is_empty() {
                    break;
                }
                for item in &items {
                    self.work_item(&store, item).await;
                    handled += 1;
                }
            }
        }
        handled
    }

    async fn work_item(&self, store: &bfm_store::registry::AnyStateStore, item: &Item) {
        let outcome = self.run_work(item).await;
        let now = self.now_ms();
        let ids = [item.id];
        match outcome {
            Ok(()) => {
                if let Err(e) = store.complete(&ids, now).await {
                    log::warn(
                        "service",
                        "ingest queue complete failed",
                        &[("error", Value::String(e.to_string()))],
                    );
                }
            }
            Err(fault) => {
                let (_, _, base) = self.queue_limits();
                let max = if refused(&fault) { 1 } else { MAX_ATTEMPTS };
                if let Err(e) = store.fail(&ids, fault.message(), now, max, base).await {
                    log::warn(
                        "service",
                        "ingest queue fail update failed",
                        &[("error", Value::String(e.to_string()))],
                    );
                }
            }
        }
    }

    async fn run_work(&self, item: &Item) -> Result<(), Fault> {
        let work: Work =
            serde_json::from_str(&item.payload).map_err(|e| Fault::internal(e.to_string()))?;
        let acting = self.acting(&work.origin).await?;
        let p: Permit<'_, Write> = acting.permit(self.graph())?;
        match item.kind.as_str() {
            KIND_FACT => {
                let key = item
                    .external_id
                    .as_ref()
                    .map(|e| format!("ingest:{}:{e}", item.source));
                let req = fact_request(&work.body, key, work.agent.clone())
                    .ok_or_else(|| Fault::internal("unreadable fact payload"))?;
                self.write(p, &req).await.map(|_| ())
            }
            KIND_DOCUMENT => {
                let text = text_of(&work.body, "text")
                    .ok_or_else(|| Fault::internal("unreadable document payload"))?;
                let slug = text_of(&work.body, "slug").map_or_else(
                    || {
                        let seed = item.external_id.clone().unwrap_or_else(|| text.to_owned());
                        let hex = sha256_hex(&format!(
                            "{}\0{}\0{seed}",
                            self.graph().as_str(),
                            item.source
                        ));
                        format!("ingest-{}", &hex[..12])
                    },
                    str::to_owned,
                );
                let mut body = vec![
                    ("text".to_owned(), Value::String(text.to_owned())),
                    ("slug".to_owned(), Value::String(slug)),
                ];
                if let Some(title) = text_of(&work.body, "title") {
                    body.push(("title".to_owned(), Value::String(title.to_owned())));
                }
                if let Some(max) = work.body.get("maxChunks").and_then(Value::as_f64) {
                    body.push(("maxChunks".to_owned(), num(max)));
                }
                let req = StartImport {
                    body: Value::Object(body.into_iter().collect()),
                    agent: work.agent.clone(),
                };
                self.start_import(p, None, &req).await.map(|_| ())
            }
            other => Err(Fault::internal(format!("no worker for kind {other}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use bfm_core::access::{Access, GraphName, LOCAL};
    use bfm_service::config::parse_config;
    use bfm_service::sanitize::never_store_rule;
    use bfm_service::service::{Clock, MemoryService, ServiceDeps};
    use bfm_store::ingest_queue::IngestQueueStore as _;
    use bfm_store::queue_any::queue_store;
    use bfm_store::testing::temp_dir;
    use serde_json::json;

    use super::*;
    use crate::agent::Session;
    use crate::llm::{
        CompletionResult, LlmError, LlmOptions, SessionRequest, Transport, TransportFuture,
        TransportRequest, create_llm_client,
    };

    struct NoopTransport;

    impl Transport for NoopTransport {
        fn complete<'a>(
            &'a self,
            _request: TransportRequest,
        ) -> TransportFuture<'a, Result<CompletionResult, LlmError>> {
            Box::pin(async { Err(LlmError::message("unused")) })
        }

        fn session<'a>(
            &'a self,
            _request: SessionRequest,
        ) -> TransportFuture<'a, Result<Box<dyn Session>, LlmError>> {
            Box::pin(async { Err(LlmError::message("unused")) })
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn prepare_screens_nested_bodies_for_fact_document_and_event() {
        let dir = temp_dir("bfm-ingest-ns-");
        let storage = dir.storage();
        storage
            .ensure_directories()
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let cfg = parse_config(
            &json!({"data_dir": dir.path().display().to_string()}),
            &bfm_core::compat::Env::new(),
            "/nonexistent-home",
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let mut deps = ServiceDeps::new(cfg, Arc::new(storage));
        deps.never_store =
            vec![never_store_rule("TOP_SECRET_ALPHA").unwrap_or_else(|e| panic!("{e}"))];
        deps.clock = Clock::fixed("2026-06-01T00:00:00.000Z", 1_780_272_000_000.0);
        let client = create_llm_client(LlmOptions {
            transport: Arc::new(NoopTransport),
            max_in_flight: 1,
            max_queue: 4,
            models: Box::new(|| ("stub-fast".to_owned(), "stub-deep".to_owned())),
        });
        let origins: crate::service::Origins =
            Arc::new(|_| Box::pin(async { Ok(Some(Access::full(LOCAL))) }));
        let worker = Worker::new(
            Arc::new(MemoryService::open(deps).unwrap_or_else(|e| panic!("{e}"))),
            crate::service::WorkerDeps::new(Arc::new(client), origins),
        );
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

        let out = worker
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
}
