use memory_core::access::{AccessContext, Capabilities};
use memory_core::js_json::JsonValue;
use memory_core::js_text::js_trim;
use memory_core::source_turn::SourceTurn;
use memory_core::temporal::{iso_instant, parse_instant};
use memory_store::ingest_queue::{
    Claim, Enqueued, IngestQueueStore, Item, NewItem, Status as ItemStatus,
};
use memory_store::locator::sha256_hex;
use memory_store::port::StorageLike;
use memory_store::queue_any::queue_store;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::admin::eff::{n, obj, s};
use crate::agent_identity::AgentIdentity;
use crate::fault::{Fault, ServiceCode};
use crate::ingest_log::{ObservedInput, observed_entry};
use crate::sanitize::screen_content;
use crate::sources;

use super::MemoryService;
use super::imports::StartImport;
use super::queue::{Access, KIND_TURN, TurnPayload};
use super::write::WriteRequest;

pub const KIND_DOCUMENT: &str = "document";
pub const KIND_FACT: &str = "fact";
pub const KIND_EVENT: &str = "event";

const SOURCE_MAX: usize = 128;
const EXTERNAL_ID_MAX: usize = 256;
const PAYLOAD_MAX: usize = 262_144;
const FUTURE_SKEW_MS: f64 = 86_400_000.0;
const WORK_BATCH: usize = 50;
const WORK_ROUNDS: usize = 20;
const EVENT_TEXT_MAX: usize = 2_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IngestResult {
    pub index: usize,
    pub id: Option<i64>,
    pub status: &'static str,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IngestOut {
    pub results: Vec<IngestResult>,
    pub depth: u64,
    pub credit: u64,
}

impl IngestOut {
    #[must_use]
    pub fn to_json(&self) -> JsonValue {
        let count = |status: &str| self.results.iter().filter(|r| r.status == status).count();
        let rows = self
            .results
            .iter()
            .map(|r| {
                let mut row = vec![("index", n(r.index as f64)), ("status", s(r.status))];
                if let Some(id) = r.id {
                    row.push(("id", n(id as f64)));
                }
                if let Some(reason) = &r.reason {
                    row.push(("reason", s(reason)));
                }
                obj(row)
            })
            .collect();
        obj(vec![
            ("results", JsonValue::Array(rows)),
            ("accepted", n(count("accepted") as f64)),
            ("duplicate", n(count("duplicate") as f64)),
            ("rejected", n(count("rejected") as f64)),
            ("depth", n(self.depth as f64)),
            ("credit", n(self.credit as f64)),
        ])
    }
}

#[derive(Serialize, Deserialize)]
struct Work {
    access: Access,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    agent: Option<AgentIdentity>,
    body: Value,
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
        .filter(|t| !js_trim(t).is_empty())
}

fn access_of(ctx: &AccessContext<'_>) -> Access {
    Access {
        token_id: ctx.token_id.to_owned(),
        read_namespaces: ctx.read_namespaces.to_vec(),
        write_namespace: ctx.write_namespace.to_owned(),
        admin: ctx.capabilities.admin,
    }
}

fn pairs_of(body: &Value) -> Result<Option<Vec<(String, String)>>, &'static str> {
    match body.get("structuredAttributes") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(map)) => map
            .iter()
            .map(|(k, v)| {
                v.as_str()
                    .map(|v| (k.clone(), v.to_owned()))
                    .ok_or("structured_attributes_invalid")
            })
            .collect::<Result<Vec<_>, _>>()
            .map(Some),
        Some(_) => Err("structured_attributes_invalid"),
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

fn rejected(index: usize, reason: &str) -> IngestResult {
    IngestResult {
        index,
        id: None,
        status: "rejected",
        reason: Some(reason.to_owned()),
    }
}

impl<S: StorageLike + 'static> MemoryService<S> {
    pub async fn ingest(
        &self,
        ctx: &AccessContext<'_>,
        agent: Option<&AgentIdentity>,
        items: &[Value],
    ) -> Result<IngestOut, Fault> {
        if items.is_empty() {
            return Err(Fault::bad_request("items must not be empty"));
        }
        let max = self.cfg.ingest_max_batch as usize;
        if items.len() > max {
            return Err(Fault::service(
                ServiceCode::TooLarge,
                format!(
                    "the batch holds {} items and the limit is {max}",
                    items.len()
                ),
            ));
        }
        self.refresh().await?;
        let policy = self.ingest_policy().await?;
        let now = self.now_ms() as f64;
        let mut results: Vec<Option<IngestResult>> = vec![None; items.len()];
        let mut prepared: Vec<(usize, Prepared)> = Vec::new();
        for (index, raw) in items.iter().enumerate() {
            match self.prepare(ctx, agent, raw, now, &policy.never_store) {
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
                            status: "accepted",
                            reason: None,
                        });
                    }
                    Enqueued::Duplicate(id) => {
                        results[index] = Some(IngestResult {
                            index,
                            id: Some(id),
                            status: "duplicate",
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
                    self.record_turn(turn, &policy.never_store).await;
                }
            }
            if wake {
                self.wake.notify_one();
            }
        }
        let store = queue_store(&self.data_dir)?;
        let stats = store.stats(None).await?;
        let depth = stats.queued + stats.claimed;
        let room = u64::from(self.cfg.ingest_queue_max_depth).saturating_sub(depth);
        Ok(IngestOut {
            results: results.into_iter().flatten().collect(),
            depth,
            credit: room.min(u64::from(self.cfg.ingest_max_batch)),
        })
    }

    fn prepare(
        &self,
        ctx: &AccessContext<'_>,
        agent: Option<&AgentIdentity>,
        raw: &Value,
        now: f64,
        never_store: &[crate::sanitize::NeverStoreRule],
    ) -> Result<Prepared, &'static str> {
        let Value::Object(_) = raw else {
            return Err("item_invalid");
        };
        let source = text_of(raw, "source").ok_or("source_missing")?;
        if source.chars().count() > SOURCE_MAX {
            return Err("source_too_long");
        }
        let kind = text_of(raw, "kind").ok_or("kind_missing")?;
        let external = match raw.get("externalId") {
            None | Some(Value::Null) => None,
            Some(Value::String(t)) if !js_trim(t).is_empty() => Some(t.clone()),
            Some(_) => return Err("external_id_invalid"),
        };
        if external
            .as_ref()
            .is_some_and(|e| e.chars().count() > EXTERNAL_ID_MAX)
        {
            return Err("external_id_too_long");
        }
        let at_ms = match raw.get("at") {
            None | Some(Value::Null) => now,
            Some(Value::String(t)) => parse_instant(t).ok_or("at_invalid")?,
            Some(_) => return Err("at_invalid"),
        };
        if at_ms > now + FUTURE_SKEW_MS {
            return Err("at_in_future");
        }
        let at = iso_instant(at_ms).ok_or("at_invalid")?;
        let session = match raw.get("session") {
            None | Some(Value::Null) => None,
            Some(Value::String(t)) if !js_trim(t).is_empty() => Some(t.clone()),
            Some(_) => return Err("session_invalid"),
        };
        let actor = raw
            .get("actor")
            .and_then(Value::as_str)
            .map_or_else(|| ctx.token_id.to_owned(), str::to_owned);
        let body = raw.get("payload").ok_or("payload_missing")?;
        if !body.is_object() {
            return Err("payload_invalid");
        }
        if body.to_string().len() > PAYLOAD_MAX {
            return Err("payload_too_large");
        }
        let namespace = ctx.write_namespace;
        let base = NewItem {
            external_id: external.clone(),
            at: at.clone(),
            session: session.clone(),
            actor: Some(actor),
            ..NewItem::queued(namespace, source, kind, String::new())
        };
        let work = |body: &Value| {
            serde_json::to_string(&Work {
                access: access_of(ctx),
                agent: agent.cloned(),
                body: body.clone(),
            })
            .map_err(|_| "payload_invalid")
        };
        match kind {
            KIND_TURN => {
                let session = session.ok_or("session_missing")?;
                let role = match text_of(body, "role") {
                    Some("user") => "user",
                    Some("assistant") => "assistant",
                    _ => return Err("role_invalid"),
                };
                let content = text_of(body, "content").ok_or("content_missing")?;
                if !screen_content(content, never_store).store {
                    return Err("never_store");
                }
                let observation_id = external.clone().unwrap_or_else(|| {
                    let hex = sha256_hex(&format!(
                        "{namespace}\0{source}\0{session}\0{role}\0{at}\0{content}"
                    ));
                    uuid::Uuid::parse_str(&hex[..32]).map_or(hex, |u| u.to_string())
                });
                let payload = TurnPayload {
                    session_key: session.clone(),
                    observation_id: observation_id.clone(),
                    role: role.to_owned(),
                    content: content.to_owned(),
                    at: at.clone(),
                    access: access_of(ctx),
                    workspace: None,
                    agent: agent.cloned(),
                };
                Ok(Prepared {
                    item: NewItem {
                        external_id: Some(observation_id.clone()),
                        session: Some(session.clone()),
                        payload: serde_json::to_string(&payload).map_err(|_| "payload_invalid")?,
                        ..base
                    },
                    observed: Some(ObservedInput {
                        at: Some(at.clone()),
                        namespace: namespace.to_owned(),
                        session_key: session.clone(),
                        observation_id: observation_id.clone(),
                        role: Some(role.to_owned()),
                        content: Some(content.to_owned()),
                        never_store: never_store.to_vec(),
                        token_id: Some(ctx.token_id.to_owned()),
                    }),
                    turn: Some(SourceTurn {
                        id: sources::turn_id(&observation_id),
                        namespace: namespace.to_owned(),
                        session_key: session,
                        pos: 0,
                        role: role.to_owned(),
                        at,
                        text: content.to_owned(),
                    }),
                    wake: false,
                })
            }
            KIND_FACT => {
                pairs_of(body)?;
                text_of(body, "content").ok_or("content_missing")?;
                text_of(body, "category").ok_or("category_missing")?;
                Ok(Prepared {
                    item: NewItem {
                        payload: work(body)?,
                        ..base
                    },
                    observed: None,
                    turn: None,
                    wake: true,
                })
            }
            KIND_DOCUMENT => {
                if body.get("source").is_some()
                    || body.get("path").is_some()
                    || body.get("url").is_some()
                {
                    return Err("document_source_unsupported");
                }
                text_of(body, "text").ok_or("text_missing")?;
                Ok(Prepared {
                    item: NewItem {
                        payload: work(body)?,
                        ..base
                    },
                    observed: None,
                    turn: None,
                    wake: true,
                })
            }
            KIND_EVENT => {
                let id = external
                    .clone()
                    .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
                Ok(Prepared {
                    item: NewItem {
                        status: ItemStatus::Done,
                        external_id: external,
                        payload: work(body)?,
                        ..base
                    },
                    observed: Some(ObservedInput {
                        at: Some(at),
                        namespace: namespace.to_owned(),
                        session_key: session.unwrap_or_else(|| source.to_owned()),
                        observation_id: id,
                        role: Some("event".to_owned()),
                        content: Some(event_text(body)),
                        never_store: never_store.to_vec(),
                        token_id: Some(ctx.token_id.to_owned()),
                    }),
                    turn: None,
                    wake: false,
                })
            }
            _ => Err("kind_invalid"),
        }
    }

    pub async fn wait_work(&self) {
        self.wake.notified().await;
    }

    pub async fn drain_work(&self, now_ms: f64) -> usize {
        let Ok(store) = queue_store(&self.data_dir) else {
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
                        eprintln!("memory: ingest queue claim failed: {e}");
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

    async fn work_item(&self, store: &memory_store::registry::AnyStateStore, item: &Item) {
        let outcome = self.run_work(item).await;
        let now = self.now_ms();
        let ids = [item.id];
        match outcome {
            Ok(()) => {
                if let Err(e) = store.complete(&ids, now).await {
                    eprintln!("memory: ingest queue complete failed: {e}");
                }
            }
            Err(reason) => {
                let (max, _, base) = self.queue_limits();
                if let Err(e) = store.fail(&ids, &reason, now, max, base).await {
                    eprintln!("memory: ingest queue fail update failed: {e}");
                }
            }
        }
    }

    async fn run_work(&self, item: &Item) -> Result<(), String> {
        let work: Work = serde_json::from_str(&item.payload).map_err(|e| e.to_string())?;
        let ctx = AccessContext {
            token_id: &work.access.token_id,
            read_namespaces: &work.access.read_namespaces,
            write_namespace: &work.access.write_namespace,
            capabilities: Capabilities {
                admin: work.access.admin,
            },
        };
        match item.kind.as_str() {
            KIND_FACT => {
                let key = item
                    .external_id
                    .as_ref()
                    .map(|e| format!("ingest:{}:{e}", item.source));
                let req = fact_request(&work.body, key, work.agent.clone())
                    .ok_or_else(|| "unreadable fact payload".to_owned())?;
                self.write(&ctx, &req)
                    .await
                    .map(|_| ())
                    .map_err(|f| f.message().to_owned())
            }
            KIND_DOCUMENT => {
                let text = text_of(&work.body, "text")
                    .ok_or_else(|| "unreadable document payload".to_owned())?;
                let slug = text_of(&work.body, "slug").map_or_else(
                    || {
                        let seed = item.external_id.clone().unwrap_or_else(|| text.to_owned());
                        let hex =
                            sha256_hex(&format!("{}\0{}\0{seed}", item.namespace, item.source));
                        format!("ingest-{}", &hex[..12])
                    },
                    str::to_owned,
                );
                let mut body = vec![
                    ("text".to_owned(), JsonValue::String(text.to_owned())),
                    ("slug".to_owned(), JsonValue::String(slug)),
                ];
                if let Some(title) = text_of(&work.body, "title") {
                    body.push(("title".to_owned(), JsonValue::String(title.to_owned())));
                }
                if let Some(max) = work.body.get("maxChunks").and_then(Value::as_f64) {
                    body.push(("maxChunks".to_owned(), JsonValue::Number(max)));
                }
                let req = StartImport {
                    body: JsonValue::Object(body),
                    agent: work.agent.clone(),
                };
                self.start_import(&ctx, &req)
                    .await
                    .map(|_| ())
                    .map_err(|f| f.message().to_owned())
            }
            other => Err(format!("no worker for kind {other}")),
        }
    }
}
