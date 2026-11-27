use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use bfm_core::access::Scope;
use bfm_core::base64url::{base64_url_decode, base64_url_encode};
use bfm_core::json::{num, obj};
use bfm_core::pagination::{PageRequest, paginate};
use bfm_core::temporal::{lifecycle_of, parse_instant};
use bfm_core::types::{MemoryFile, MemoryFrontmatter};
use bfm_service::memory_fields::memory_fields;
use bfm_service::random::{os_randomness, random_id};
use serde_json::{Map, Value, json};

use super::dispatch::{Args, consume_list_budget, now_ms};
use super::tools::{GET_MANY_MAX, LIST_PAGE_MAX};
use super::{Ctx, ErrKind, McpBackend, McpError, McpResult, RouteCall, ServiceCode};

const SEARCH_TTL_MS: u128 = 600_000;
const SEARCH_CAP: usize = 100;

struct SearchSnap {
    scope: String,
    ids: Vec<String>,
    expires: u128,
}

static SEARCH_SNAPS: LazyLock<Mutex<HashMap<String, SearchSnap>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn clock_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis())
}

fn text(s: &str) -> Value {
    Value::String(s.to_owned())
}

fn fm_str<'a>(fm: &'a MemoryFrontmatter, key: &str) -> &'a str {
    fm.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn require_memory_id(a: &Args<'_>) -> Result<String, McpError> {
    a.s("id")
        .filter(|id| !id.is_empty())
        .ok_or_else(|| McpError::bad_request("memory id must match mem-<hex>"))
}

fn parse_corpus(snapshot: &Value) -> Result<Vec<MemoryFile>, McpError> {
    let corpus = snapshot
        .get("corpus")
        .and_then(Value::as_array)
        .ok_or_else(|| McpError::internal("extraction snapshot missing corpus"))?;
    Ok(corpus
        .iter()
        .filter_map(|item| {
            let locator = item.get("locator").and_then(Value::as_str)?.to_owned();
            let content = item.get("content").and_then(Value::as_str)?.to_owned();
            let fm_obj = item.get("frontmatter")?.as_object()?;
            let frontmatter =
                MemoryFrontmatter::from_entries(fm_obj.iter().map(|(k, v)| (k.clone(), v.clone())));
            Some(MemoryFile {
                locator,
                frontmatter,
                content,
            })
        })
        .collect())
}

fn memory_file_value(file: &MemoryFile) -> Value {
    obj(vec![
        ("locator", text(&file.locator)),
        (
            "frontmatter",
            Value::Object(
                file.frontmatter
                    .entries()
                    .map(|(k, v)| (k.to_owned(), v.clone()))
                    .collect(),
            ),
        ),
        ("content", text(&file.content)),
    ])
}

fn projected_item(file: &MemoryFile, verbose: bool) -> Value {
    let fm = &file.frontmatter;
    let mut f = vec![
        (
            "id".to_owned(),
            fm.get("id").cloned().unwrap_or(Value::Null),
        ),
        ("content".to_owned(), text(&file.content)),
    ];
    if lifecycle_of(fm).is_some() {
        for key in [
            "status",
            "supersededBy",
            "supersededAt",
            "supersessionCause",
        ] {
            if let Some(val) = fm.get(key) {
                f.push((key.to_owned(), val.clone()));
            }
        }
    }
    if let Value::Object(extra) = memory_fields(fm, verbose) {
        f.extend(extra);
    }
    Value::Object(f.into_iter().collect())
}

async fn fetch_snapshot<B: McpBackend>(
    backend: &B,
    principal: &Ctx<'_>,
    include_superseded: bool,
) -> Result<Value, McpError> {
    backend
        .route(
            principal,
            &RouteCall {
                key: "GET /v1/graphs/{graph}/extraction/snapshot",
                graph: Some(principal.graph.as_str()),
                id: None,
                query: vec![(
                    "include_superseded",
                    if include_superseded { "true" } else { "false" }.to_owned(),
                )],
                body: obj(vec![]),
            },
        )
        .await
}

pub(super) async fn memory_write<B: McpBackend>(
    backend: &B,
    principal: &Ctx<'_>,
    a: &Args<'_>,
) -> McpResult {
    let content = a
        .s("content")
        .ok_or_else(|| McpError::bad_request("content must be a string"))?;
    let category = a
        .s("category")
        .ok_or_else(|| McpError::bad_request("category must be a string"))?;
    let mut op = Map::new();
    op.insert("op".to_owned(), text("write"));
    op.insert("content".to_owned(), text(&content));
    op.insert("category".to_owned(), text(&category));
    for (src, dst) in [
        ("subject", "subject"),
        ("sessionKey", "session_key"),
        ("entityRef", "entity_ref"),
        ("structuredAttributes", "structured_attributes"),
        ("sources", "sources"),
        ("links", "links"),
    ] {
        if let Some(v) = a.raw(src) {
            op.insert(dst.to_owned(), v.clone());
        }
    }
    let mut body = Map::new();
    if let Some(v) = a.raw("idempotencyKey") {
        body.insert("idempotency_key".to_owned(), v.clone());
    }
    if let Some(v) = a.raw("sessionKey") {
        body.insert("session_key".to_owned(), v.clone());
    }
    body.insert(
        "operations".to_owned(),
        Value::Array(vec![Value::Object(op)]),
    );

    let out = backend
        .route(
            principal,
            &RouteCall {
                key: "POST /v1/graphs/{graph}/mutate",
                graph: Some(principal.graph.as_str()),
                id: None,
                query: Vec::new(),
                body: Value::Object(body),
            },
        )
        .await?;

    let replay = out
        .get("idempotent_replay")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let first = out
        .get("results")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .ok_or_else(|| McpError::internal("mutate returned no operation results"))?;
    match first.get("kind").and_then(Value::as_str) {
        Some("written") => {
            let id = first.get("id").and_then(Value::as_str).unwrap_or_default();
            Ok(obj(vec![
                ("id", if id.is_empty() { Value::Null } else { text(id) }),
                ("duplicate", Value::Bool(replay)),
            ]))
        }
        Some("deduplicated") => {
            let id = first
                .get("kept_id")
                .and_then(Value::as_str)
                .unwrap_or_default();
            Ok(obj(vec![
                ("id", if id.is_empty() { Value::Null } else { text(id) }),
                ("duplicate", Value::Bool(true)),
            ]))
        }
        _ => Err(McpError::internal(
            "unexpected mutate result for memory_write",
        )),
    }
}

pub(super) async fn memory_update<B: McpBackend>(
    backend: &B,
    principal: &Ctx<'_>,
    a: &Args<'_>,
) -> McpResult {
    let id = require_memory_id(a)?;
    let patch = a
        .raw("structuredAttributes")
        .cloned()
        .unwrap_or(Value::Null);
    if !patch.is_object() {
        return Err(McpError::bad_request(
            "structuredAttributes must be an object",
        ));
    }
    let body = json!({
        "operations": [{
            "op": "update_attributes",
            "target_id": id,
            "patch": patch,
        }]
    });
    backend
        .route(
            principal,
            &RouteCall {
                key: "POST /v1/graphs/{graph}/mutate",
                graph: Some(principal.graph.as_str()),
                id: None,
                query: Vec::new(),
                body,
            },
        )
        .await?;

    if principal
        .access
        .require(Scope::Read, principal.graph)
        .is_ok()
    {
        let snap = fetch_snapshot(backend, principal, true).await?;
        let files = parse_corpus(&snap)?;
        if let Some(file) = files.iter().find(|f| fm_str(&f.frontmatter, "id") == id) {
            return Ok(memory_file_value(file));
        }
    }
    Ok(obj(vec![
        ("locator", text("")),
        ("frontmatter", obj(vec![("id", text(&id))])),
        ("content", text("")),
    ]))
}

pub(super) async fn memory_get<B: McpBackend>(
    backend: &B,
    principal: &Ctx<'_>,
    a: &Args<'_>,
) -> McpResult {
    match (a.raw("id"), a.raw("ids")) {
        (Some(_), Some(_)) => Err(McpError::bad_request("pass id or ids, not both")),
        (_, Some(raw)) => {
            let ids = match raw.as_array() {
                Some(ids) if !ids.is_empty() && ids.len() <= GET_MANY_MAX => ids,
                _ => {
                    return Err(McpError::bad_request(format!(
                        "ids must hold 1 to {GET_MANY_MAX} memory ids"
                    )));
                }
            };
            let mut wanted = Vec::with_capacity(ids.len());
            for id in ids {
                let Some(id) = id.as_str() else {
                    return Err(McpError::bad_request("ids must be strings"));
                };
                if id.is_empty() || id.contains(',') {
                    return Err(McpError::bad_request("memory id must match mem-<hex>"));
                }
                wanted.push(id);
            }
            let snap = fetch_snapshot(backend, principal, true).await?;
            let files = parse_corpus(&snap)?;
            let by_id: HashMap<&str, &MemoryFile> = files
                .iter()
                .map(|f| (fm_str(&f.frontmatter, "id"), f))
                .collect();
            let mut items = Vec::new();
            let mut missing = Vec::new();
            let mut seen = HashSet::new();
            for id in wanted {
                if !seen.insert(id) {
                    continue;
                }
                match by_id.get(id) {
                    Some(file) => items.push(projected_item(file, true)),
                    None => missing.push(text(id)),
                }
            }
            Ok(obj(vec![
                ("items", Value::Array(items)),
                ("nextCursor", Value::Null),
                ("missing", Value::Array(missing)),
            ]))
        }
        (Some(_), None) => {
            let id = require_memory_id(a)?;
            let snap = fetch_snapshot(backend, principal, true).await?;
            let files = parse_corpus(&snap)?;
            let found = files
                .iter()
                .find(|f| fm_str(&f.frontmatter, "id") == id)
                .ok_or_else(|| {
                    McpError::new(
                        ErrKind::Service(ServiceCode::NotFound),
                        format!("memory {id} not found"),
                    )
                })?;
            Ok(memory_file_value(found))
        }
        (None, None) => Err(McpError::bad_request("memory id must match mem-<hex>")),
    }
}

pub(super) async fn memory_list<B: McpBackend>(
    backend: &B,
    principal: &Ctx<'_>,
    a: &Args<'_>,
) -> McpResult {
    let limit = a
        .n("limit")
        .map_or(LIST_PAGE_MAX as f64, |raw| raw.min(LIST_PAGE_MAX as f64));
    let search = a.s("search").map(|s| s.to_lowercase());
    let snap = fetch_snapshot(backend, principal, false).await?;
    let mut files = parse_corpus(&snap)?;
    if let Some(needle) = &search {
        files.retain(|f| {
            f.content.to_lowercase().contains(needle)
                || fm_str(&f.frontmatter, "id").to_lowercase().contains(needle)
                || fm_str(&f.frontmatter, "category")
                    .to_lowercase()
                    .contains(needle)
                || fm_str(&f.frontmatter, "entityRef")
                    .to_lowercase()
                    .contains(needle)
        });
    }
    files.sort_by(|x, y| {
        fm_str(&y.frontmatter, "updated")
            .cmp(fm_str(&x.frontmatter, "updated"))
            .then_with(|| fm_str(&y.frontmatter, "id").cmp(fm_str(&x.frontmatter, "id")))
    });
    let page = paginate(
        &files,
        &PageRequest {
            limit: Some(num(limit)),
            cursor: a.raw("cursor").cloned(),
        },
        principal.graph.as_str(),
        |m| {
            format!(
                "{}:{}",
                fm_str(&m.frontmatter, "updated"),
                fm_str(&m.frontmatter, "id")
            )
        },
        true,
        LIST_PAGE_MAX,
    )
    .map_err(|e| McpError::new(ErrKind::Service(ServiceCode::CursorInvalid), e.message))?;

    consume_list_budget(
        &principal.access.actor.origin().token,
        page.items.len(),
        now_ms(),
    )?;

    let items: Vec<Value> = page
        .items
        .into_iter()
        .map(|f| {
            let mut m = Map::new();
            m.insert("id".to_owned(), text(fm_str(&f.frontmatter, "id")));
            m.insert(
                "category".to_owned(),
                text(fm_str(&f.frontmatter, "category")),
            );
            m.insert("content".to_owned(), text(&f.content));
            m.insert(
                "created".to_owned(),
                text(fm_str(&f.frontmatter, "created")),
            );
            m.insert(
                "updated".to_owned(),
                text(fm_str(&f.frontmatter, "updated")),
            );
            if let Some(e) = f.frontmatter.get("entityRef").and_then(Value::as_str) {
                m.insert("entityRef".to_owned(), text(e));
            }
            if let Some(sub) = f.frontmatter.get("subject").and_then(Value::as_str) {
                m.insert("subject".to_owned(), text(sub));
            }
            Value::Object(m)
        })
        .collect();
    Ok(obj(vec![
        ("items", Value::Array(items)),
        (
            "nextCursor",
            page.next_cursor.as_deref().map_or(Value::Null, text),
        ),
    ]))
}

fn matches_filters(file: &MemoryFile, a: &Args<'_>) -> bool {
    let fm = &file.frontmatter;
    for (arg, key) in [
        ("entityRef", "entityRef"),
        ("category", "category"),
        ("subject", "subject"),
        ("threadId", "threadId"),
    ] {
        if let Some(want) = a.s(arg)
            && fm.get(key).and_then(Value::as_str) != Some(want.as_str())
        {
            return false;
        }
    }
    let observed = fm.get("observedAt").and_then(Value::as_str);
    let at = observed.and_then(parse_instant);
    if let Some(since) = a.s("since") {
        let lim = parse_instant(&since).unwrap_or(f64::NAN);
        if at.is_none_or(|v| v < lim) {
            return false;
        }
    }
    if let Some(until) = a.s("until") {
        let lim = parse_instant(&until).unwrap_or(f64::NAN);
        if at.is_none_or(|v| v > lim) {
            return false;
        }
    }
    true
}

fn encode_cursor(snap_id: &str, offset: usize) -> String {
    let raw = format!("{snap_id}:{offset}");
    base64_url_encode(raw.as_bytes())
}

fn decode_cursor(cursor: &str) -> Option<(String, usize)> {
    let raw = base64_url_decode(cursor).ok()?;
    let (snap_id, off) = raw.rsplit_once(':')?;
    let offset = off.parse::<usize>().ok()?;
    Some((snap_id.to_owned(), offset))
}

pub(super) async fn memory_search<B: McpBackend>(
    backend: &B,
    principal: &Ctx<'_>,
    a: &Args<'_>,
) -> McpResult {
    let limit = a
        .n("limit")
        .map_or(20usize, |n| (n as usize).clamp(1, 100));
    let verbose = a.raw("verbose").and_then(Value::as_bool).unwrap_or(false);
    let scope_key = format!("{}:{}", backend.instance_id(), principal.graph.as_str());

    let (snap_id, all_ids, offset) = if let Some(cursor) = a.s("cursor") {
        let (sid, off) = decode_cursor(&cursor).ok_or_else(|| {
            McpError::new(
                ErrKind::Service(ServiceCode::CursorInvalid),
                "Invalid search cursor",
            )
        })?;
        let now = clock_ms();
        let guard = SEARCH_SNAPS.lock().unwrap_or_else(PoisonError::into_inner);
        let snap = guard
            .get(&sid)
            .filter(|s| s.scope == scope_key && s.expires > now)
            .ok_or_else(|| {
                McpError::new(
                    ErrKind::Service(ServiceCode::CursorInvalid),
                    "Invalid search cursor",
                )
            })?;
        (sid, snap.ids.clone(), off)
    } else {
        let q = a
            .s("text")
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| McpError::bad_request("text must be a non-empty string"))?;
        let lexical = backend
            .route(
                principal,
                &RouteCall {
                    key: "POST /v1/graphs/{graph}/search/lexical",
                    graph: Some(principal.graph.as_str()),
                    id: None,
                    query: Vec::new(),
                    body: json!({ "text": q, "limit": 1000 }),
                },
            )
            .await?;
        let snap = fetch_snapshot(backend, principal, false).await?;
        let files = parse_corpus(&snap)?;
        let by_id: HashMap<&str, &MemoryFile> = files
            .iter()
            .map(|f| (fm_str(&f.frontmatter, "id"), f))
            .collect();
        let mut ranked_ids: Vec<String> = lexical
            .get("hits")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|h| h.get("node")?.get("id")?.as_str())
            .filter(|id| by_id.get(id).is_some_and(|f| matches_filters(f, a)))
            .map(str::to_owned)
            .collect();
        if a.s("sort").as_deref() == Some("recent") {
            ranked_ids.sort_by(|x, y| {
                let fx = by_id.get(x.as_str());
                let fy = by_id.get(y.as_str());
                let tx = fx.map_or("", |f| fm_str(&f.frontmatter, "updated"));
                let ty = fy.map_or("", |f| fm_str(&f.frontmatter, "updated"));
                ty.cmp(tx).then_with(|| y.cmp(x))
            });
        }
        let rand = os_randomness();
        let sid = random_id(&*rand);
        let now = clock_ms();
        {
            let mut guard = SEARCH_SNAPS.lock().unwrap_or_else(PoisonError::into_inner);
            guard.retain(|_, v| v.expires > now);
            if guard.len() >= SEARCH_CAP
                && let Some(oldest) = guard.keys().next().cloned()
            {
                guard.remove(&oldest);
            }
            guard.insert(
                sid.clone(),
                SearchSnap {
                    scope: scope_key,
                    ids: ranked_ids.clone(),
                    expires: now + SEARCH_TTL_MS,
                },
            );
        }
        (sid, ranked_ids, 0usize)
    };

    let snap = fetch_snapshot(backend, principal, false).await?;
    let files = parse_corpus(&snap)?;
    let by_id: HashMap<&str, &MemoryFile> = files
        .iter()
        .map(|f| (fm_str(&f.frontmatter, "id"), f))
        .collect();
    let total = all_ids.len();
    let end = (offset + limit).min(total);
    let items: Vec<Value> = all_ids[offset.min(total)..end]
        .iter()
        .filter_map(|id| by_id.get(id.as_str()).map(|f| projected_item(f, verbose)))
        .collect();
    let next_cursor = if end < total {
        Some(encode_cursor(&snap_id, end))
    } else {
        None
    };
    Ok(obj(vec![
        ("items", Value::Array(items)),
        ("total", num(total as f64)),
        ("limit", num(limit as f64)),
        (
            "nextCursor",
            next_cursor.as_deref().map_or(Value::Null, text),
        ),
    ]))
}

pub(super) async fn memory_forget<B: McpBackend>(
    backend: &B,
    principal: &Ctx<'_>,
    a: &Args<'_>,
) -> McpResult {
    let id = require_memory_id(a)?;
    backend
        .route(
            principal,
            &RouteCall {
                key: "POST /v1/graphs/{graph}/mutate",
                graph: Some(principal.graph.as_str()),
                id: None,
                query: Vec::new(),
                body: json!({
                    "operations": [{
                        "op": "retract",
                        "target_id": id,
                        "cause": "direct",
                    }]
                }),
            },
        )
        .await?;
    Ok(obj(vec![("forgotten", Value::Bool(true))]))
}
