use std::collections::BTreeMap;

use bfm_core::json::{num, obj};
use bfm_core::temporal::{iso_instant, parse_instant};
use bfm_core::types::{MemoryFile, MemoryFrontmatter};
use bfm_core::vocab::{EdgeDef, EdgeRole, Vocabulary, valid_name};
use bfm_service::admin::changes::{ChangesInput, ChangesRequest, build_changes};
use bfm_service::admin::error::AdminError;
use bfm_service::service::OBSERVE_EVENTS;
use serde_json::{Map, Value};

use super::dispatch::{Args, consume_list_budget, now_ms};
use super::tools::{COUNT_GROUPINGS, GET_MANY_MAX, LIST_PAGE_MAX};
use super::{Ctx, ErrKind, McpBackend, McpError, McpResult, RouteCall, ServiceCode};

const COUNT_GROUPS_MAX: usize = 100;

fn text(s: &str) -> Value {
    Value::String(s.to_owned())
}

fn body_from(a: &Args<'_>, keys: &[&str]) -> Value {
    let mut map = Map::new();
    for &k in keys {
        if let Some(v) = a.raw(k) {
            map.insert(k.to_owned(), v.clone());
        }
    }
    Value::Object(map)
}

fn query_from(a: &Args<'_>, keys: &[&'static str]) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    for &k in keys {
        if let Some(v) = a.raw(k)
            && !v.is_null()
        {
            let formatted = match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            out.push((k, formatted));
        }
    }
    out
}

pub(super) fn validate_semantic_budget(value: Option<&Value>) -> Result<(), McpError> {
    if let Some(value) = value {
        let valid = value
            .as_f64()
            .is_some_and(|n| n.is_finite() && n.fract() == 0.0 && (1.0..=30000.0).contains(&n));
        if !valid {
            return Err(McpError::bad_request(
                "semanticBudgetMs must be an integer from 1 to 30000",
            ));
        }
    }
    Ok(())
}

fn harness_event(a: &Args<'_>) -> Result<Option<String>, McpError> {
    match a.raw("harnessEvent") {
        None => Ok(None),
        Some(Value::String(ev)) if OBSERVE_EVENTS.contains(&ev.as_str()) => Ok(Some(ev.clone())),
        Some(_) => Err(McpError::bad_request(format!(
            "harnessEvent must be one of {}",
            OBSERVE_EVENTS.join(", ")
        ))),
    }
}

fn require_memory_id(a: &Args<'_>) -> Result<String, McpError> {
    a.s("id")
        .filter(|id| !id.is_empty())
        .ok_or_else(|| McpError::bad_request("memory id must match mem-<hex>"))
}

fn opt_non_empty_text(a: &Args<'_>, field: &str) -> Result<Option<String>, McpError> {
    match a.raw(field) {
        None => Ok(None),
        Some(Value::String(s)) if !s.is_empty() => Ok(Some(s.clone())),
        Some(_) => Err(McpError::range(format!(
            "{field} must be a non-empty string"
        ))),
    }
}

fn opt_instant(a: &Args<'_>, field: &str) -> Result<Option<String>, McpError> {
    match a.raw(field) {
        None => Ok(None),
        Some(Value::String(s)) if parse_instant(s).is_some_and(f64::is_finite) => {
            Ok(Some(s.clone()))
        }
        Some(_) => Err(McpError::range(format!("{field} must be an ISO instant"))),
    }
}

fn admin_err(err: AdminError) -> McpError {
    match err {
        AdminError::Range(m) => McpError::range(m),
        AdminError::Forbidden(m) => McpError::new(ErrKind::Service(ServiceCode::Forbidden), m),
        AdminError::Service(e) => McpError::bad_request(e.message),
        AdminError::Token(e) => McpError::bad_request(e.message),
        AdminError::Recall(e) => McpError::bad_request(e.message),
        AdminError::Store(m) | AdminError::Other(m) => McpError::internal(m),
    }
}

fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m as u32, d as u32)
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = u64::from(month);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + u64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

fn week_key(ms: f64) -> String {
    if !ms.is_finite() {
        return String::new();
    }
    let days = (ms / 86_400_000.0).floor() as i64;
    let dow = (days + 3).rem_euclid(7) + 1; // Monday = 1 .. Sunday = 7
    let thursday_days = days + (4 - dow);
    let (year, _, _) = civil_from_days(thursday_days);
    let jan1_days = days_from_civil(year, 1, 1);
    let diff = thursday_days - jan1_days;
    let week = (diff + 1 + 6) / 7;
    format!("{year}-W{week:02}")
}

fn fm_text(fm: &Map<String, Value>, key: &str) -> Option<String> {
    fm.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn effective_instant(fm: &Map<String, Value>) -> Option<f64> {
    let raw = fm_text(fm, "observedAt").or_else(|| fm_text(fm, "created"))?;
    parse_instant(&raw).filter(|ms| ms.is_finite())
}

fn grouping_keys(group: &str, fm: &Map<String, Value>) -> Vec<String> {
    match group {
        "category" => fm_text(fm, "category").into_iter().collect(),
        "entityRef" => fm_text(fm, "entityRef").into_iter().collect(),
        "source" => fm_text(fm, "source").into_iter().collect(),
        "tag" => fm
            .get("tags")
            .and_then(Value::as_array)
            .map(|t| {
                t.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default(),
        "subject" => fm_text(fm, "subject").into_iter().collect(),
        "threadId" => fm_text(fm, "threadId").into_iter().collect(),
        _ => match effective_instant(fm) {
            None => Vec::new(),
            Some(ms) if group == "day" => iso_instant(ms)
                .and_then(|iso| iso.get(..10).map(str::to_owned))
                .into_iter()
                .collect(),
            Some(ms) => vec![week_key(ms)],
        },
    }
}

async fn count<B: McpBackend>(backend: &B, principal: &Ctx<'_>, a: &Args<'_>) -> McpResult {
    let group_by = a.s("groupBy").unwrap_or_default();
    if !COUNT_GROUPINGS.contains(&group_by.as_str()) {
        return Err(McpError::bad_request(format!(
            "groupBy must be one of {}",
            COUNT_GROUPINGS.join(", ")
        )));
    }
    let category = opt_non_empty_text(a, "category")?;
    let entity_ref = opt_non_empty_text(a, "entityRef")?;
    let since = opt_instant(a, "since")?;
    let until = opt_instant(a, "until")?;
    let since_ms = since.as_deref().and_then(parse_instant);
    let until_ms = until.as_deref().and_then(parse_instant);

    let snapshot = backend
        .route(
            principal,
            &RouteCall {
                key: "GET /v1/graphs/{graph}/extraction/snapshot",
                graph: Some(principal.graph.as_str()),
                id: None,
                query: vec![("include_superseded", "false".to_owned())],
                body: obj(vec![]),
            },
        )
        .await?;

    let corpus = snapshot
        .get("corpus")
        .and_then(Value::as_array)
        .ok_or_else(|| McpError::internal("extraction snapshot missing corpus"))?;

    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut total = 0usize;
    for item in corpus {
        let Some(fm) = item.get("frontmatter").and_then(Value::as_object) else {
            continue;
        };
        if category
            .as_deref()
            .is_some_and(|c| fm_text(fm, "category").as_deref() != Some(c))
        {
            continue;
        }
        if entity_ref
            .as_deref()
            .is_some_and(|e| fm_text(fm, "entityRef").as_deref() != Some(e))
        {
            continue;
        }
        if since_ms.is_some() || until_ms.is_some() {
            let Some(at) = effective_instant(fm) else {
                continue;
            };
            if since_ms.is_some_and(|s| at < s) || until_ms.is_some_and(|u| at > u) {
                continue;
            }
        }
        total += 1;
        for key in grouping_keys(&group_by, fm) {
            if key.is_empty() {
                continue;
            }
            *counts.entry(key).or_insert(0) += 1;
        }
    }

    let mut groups: Vec<(String, usize)> = counts.into_iter().collect();
    groups.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    groups.truncate(COUNT_GROUPS_MAX);
    Ok(obj(vec![
        ("groupBy", text(&group_by)),
        ("total", num(total as f64)),
        (
            "groups",
            Value::Array(
                groups
                    .into_iter()
                    .map(|(key, count)| {
                        obj(vec![("key", text(&key)), ("count", num(count as f64))])
                    })
                    .collect(),
            ),
        ),
    ]))
}

fn vocab_from_ontology(doc: &Value) -> Vocabulary {
    let edges = doc
        .get("edge_types")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find_map(|et| {
            let role = et.get("role").and_then(Value::as_str)?;
            if role != "contradiction" {
                return None;
            }
            let name = et.get("name").and_then(Value::as_str)?;
            if !valid_name(name, 64) {
                return None;
            }
            let weight = et
                .get("weight")
                .and_then(Value::as_f64)
                .filter(|w| (0.0..=1.0).contains(w))
                .unwrap_or(0.85);
            Some(EdgeDef {
                name: name.to_owned(),
                weight,
                timeless: et.get("timeless").and_then(Value::as_bool).unwrap_or(true),
                role: EdgeRole::Contradiction,
            })
        });
    match edges {
        Some(edge) => Vocabulary::new(Vec::new(), "", Vec::new(), vec![edge])
            .unwrap_or_else(|_| Vocabulary::default()),
        None => Vocabulary::default(),
    }
}

async fn changes<B: McpBackend>(backend: &B, principal: &Ctx<'_>, a: &Args<'_>) -> McpResult {
    let snapshot = backend
        .route(
            principal,
            &RouteCall {
                key: "GET /v1/graphs/{graph}/extraction/snapshot",
                graph: Some(principal.graph.as_str()),
                id: None,
                query: vec![("include_superseded", "true".to_owned())],
                body: obj(vec![]),
            },
        )
        .await?;

    let vocab = match backend
        .route(
            principal,
            &RouteCall {
                key: "GET /v1/graphs/{graph}/ontology",
                graph: Some(principal.graph.as_str()),
                id: None,
                query: Vec::new(),
                body: obj(vec![]),
            },
        )
        .await
    {
        Ok(doc) => vocab_from_ontology(&doc),
        Err(err) if err.kind == ErrKind::Service(ServiceCode::Forbidden) => Vocabulary::default(),
        Err(err) => return Err(err),
    };

    let corpus = snapshot
        .get("corpus")
        .and_then(Value::as_array)
        .ok_or_else(|| McpError::internal("extraction snapshot missing corpus"))?;
    let now = snapshot
        .get("asOf")
        .and_then(Value::as_str)
        .unwrap_or_default();

    let memories: Vec<MemoryFile> = corpus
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
        .collect();

    let ns = principal.graph.as_str().to_owned();
    let namespaces = [ns];
    let req = ChangesRequest {
        since: a.s("since"),
        until: a.s("until"),
        limit: a.n("limit").map(num),
        cursor: a.raw("cursor").cloned(),
    };
    let input = ChangesInput {
        memories: &memories,
        corrections: &[],
        namespaces: &namespaces,
        namespace: None,
        token_id: &principal.access.actor.token,
        now,
        vocab: &vocab,
    };
    build_changes(&input, &req).map_err(admin_err)
}

async fn get_many<B: McpBackend>(
    backend: &B,
    principal: &Ctx<'_>,
    raw: Option<&Value>,
) -> McpResult {
    let ids = match raw.and_then(Value::as_array) {
        Some(ids) if !ids.is_empty() && ids.len() <= GET_MANY_MAX => ids,
        _ => {
            return Err(McpError::bad_request(format!(
                "ids must hold 1 to {GET_MANY_MAX} memory ids"
            )));
        }
    };
    let mut joined = Vec::with_capacity(ids.len());
    for id in ids {
        let Some(id) = id.as_str() else {
            return Err(McpError::bad_request("ids must be strings"));
        };
        if id.is_empty() || id.contains(',') {
            return Err(McpError::bad_request("memory id must match mem-<hex>"));
        }
        joined.push(id);
    }
    backend
        .route(
            principal,
            &RouteCall {
                key: "GET /v1/memories",
                graph: None,
                id: None,
                query: vec![("ids", joined.join(","))],
                body: obj(vec![]),
            },
        )
        .await
}

pub(super) async fn run_legacy<B: McpBackend>(
    backend: &B,
    principal: &Ctx<'_>,
    name: &str,
    a: &Args<'_>,
) -> Option<McpResult> {
    let res = match name {
        "recall_diagnose" => {
            backend
                .route(
                    principal,
                    &RouteCall {
                        key: "POST /v1/recalls/diagnoses",
                        graph: None,
                        id: None,
                        query: Vec::new(),
                        body: body_from(a, &["prompt"]),
                    },
                )
                .await
        }
        "document_import" => {
            if let Some(raw_job) = a.raw("jobId").filter(|v| !v.is_null()) {
                match raw_job.as_str().filter(|s| !s.is_empty()) {
                    Some(job) => {
                        backend
                            .route(
                                principal,
                                &RouteCall {
                                    key: "GET /v1/imports/{id}",
                                    graph: None,
                                    id: Some(job),
                                    query: Vec::new(),
                                    body: obj(vec![]),
                                },
                            )
                            .await
                    }
                    None => Err(McpError::bad_request("jobId must be a non-empty string")),
                }
            } else {
                backend
                    .route(
                        principal,
                        &RouteCall {
                            key: "POST /v1/imports",
                            graph: None,
                            id: None,
                            query: Vec::new(),
                            body: body_from(a, &["slug", "text", "title", "maxChunks"]),
                        },
                    )
                    .await
            }
        }
        "turn_observe" => match a.s("role").as_deref() {
            Some("user" | "assistant") => {
                if let Err(err) = harness_event(a) {
                    return Some(Err(err));
                }
                backend
                    .route(
                        principal,
                        &RouteCall {
                            key: "POST /v1/turns",
                            graph: None,
                            id: None,
                            query: Vec::new(),
                            body: body_from(
                                a,
                                &[
                                    "sessionKey",
                                    "role",
                                    "content",
                                    "flush",
                                    "observedAt",
                                    "turnId",
                                    "workspace",
                                ],
                            ),
                        },
                    )
                    .await
            }
            _ => Err(McpError::bad_request(
                "role must be \"user\" or \"assistant\"",
            )),
        },
        "memory_write" => {
            backend
                .route(
                    principal,
                    &RouteCall {
                        key: "POST /v1/memories",
                        graph: None,
                        id: None,
                        query: Vec::new(),
                        body: body_from(
                            a,
                            &[
                                "content",
                                "category",
                                "subject",
                                "sessionKey",
                                "entityRef",
                                "structuredAttributes",
                                "sources",
                                "links",
                                "idempotencyKey",
                            ],
                        ),
                    },
                )
                .await
        }
        "recall_run" => {
            if let Err(err) = validate_semantic_budget(a.raw("semanticBudgetMs")) {
                return Some(Err(err));
            }
            let event = match harness_event(a) {
                Ok(event) => event,
                Err(err) => return Some(Err(err)),
            };
            let mut body = body_from(
                a,
                &[
                    "prompt",
                    "sessionKey",
                    "semanticBudgetMs",
                    "asOf",
                    "limit",
                    "withMemories",
                    "workspace",
                    "includeSource",
                ],
            );
            if event.as_deref() == Some("context.resolve")
                && let Some(map) = body.as_object_mut()
            {
                map.insert("surface".to_owned(), text("hook"));
            }
            backend
                .route(
                    principal,
                    &RouteCall {
                        key: "POST /v1/recalls",
                        graph: None,
                        id: None,
                        query: Vec::new(),
                        body,
                    },
                )
                .await
        }
        "recall_feedback" => {
            backend
                .route(
                    principal,
                    &RouteCall {
                        key: "POST /v1/recalls/feedback",
                        graph: None,
                        id: None,
                        query: Vec::new(),
                        body: body_from(a, &["memoryIds", "verdict", "sessionKey"]),
                    },
                )
                .await
        }
        "memory_search" => {
            let mut query = vec![("q", a.s("text").unwrap_or_default())];
            query.extend(query_from(
                a,
                &[
                    "cursor",
                    "limit",
                    "verbose",
                    "entityRef",
                    "category",
                    "subject",
                    "threadId",
                    "since",
                    "until",
                    "sort",
                ],
            ));
            backend
                .route(
                    principal,
                    &RouteCall {
                        key: "GET /v1/memories",
                        graph: None,
                        id: None,
                        query,
                        body: obj(vec![]),
                    },
                )
                .await
        }
        "memory_list" if a.raw("groupBy").is_some() => count(backend, principal, a).await,
        "memory_list" if a.raw("since").is_some() || a.raw("until").is_some() => {
            changes(backend, principal, a).await
        }
        "memory_list" => {
            let limit = a
                .n("limit")
                .map_or(LIST_PAGE_MAX as f64, |raw| raw.min(LIST_PAGE_MAX as f64));
            let mut query = vec![("limit", limit.to_string())];
            query.extend(query_from(a, &["search", "cursor"]));
            let listing = backend
                .route(
                    principal,
                    &RouteCall {
                        key: "GET /v1/memories",
                        graph: None,
                        id: None,
                        query,
                        body: obj(vec![]),
                    },
                )
                .await;
            match listing {
                Ok(listing) => {
                    let rows = listing.get("items").and_then(Value::as_array).map_or_else(
                        || {
                            Err(McpError::internal(
                                "Cannot read properties of undefined (reading 'length')",
                            ))
                        },
                        |items| Ok(items.len()),
                    );
                    match rows.and_then(|n| {
                        consume_list_budget(&principal.access.actor.origin().token, n, now_ms())?;
                        Ok(listing)
                    }) {
                        Ok(out) => Ok(out),
                        Err(e) => Err(e),
                    }
                }
                Err(e) => Err(e),
            }
        }
        "memory_get" => match (a.raw("id"), a.raw("ids")) {
            (Some(_), Some(_)) => Err(McpError::bad_request("pass id or ids, not both")),
            (_, Some(ids)) => get_many(backend, principal, Some(ids)).await,
            (Some(_), None) => match require_memory_id(a) {
                Ok(id) => {
                    backend
                        .route(
                            principal,
                            &RouteCall {
                                key: "GET /v1/memories/{id}",
                                graph: None,
                                id: Some(&id),
                                query: Vec::new(),
                                body: obj(vec![]),
                            },
                        )
                        .await
                }
                Err(e) => Err(e),
            },
            (None, None) => Err(McpError::bad_request("memory id must match mem-<hex>")),
        },
        "memory_forget" => match require_memory_id(a) {
            Ok(id) => {
                backend
                    .route(
                        principal,
                        &RouteCall {
                            key: "DELETE /v1/memories/{id}",
                            graph: None,
                            id: Some(&id),
                            query: Vec::new(),
                            body: obj(vec![]),
                        },
                    )
                    .await
            }
            Err(e) => Err(e),
        },
        _ => return None,
    };
    Some(res)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_weeks_match_thursday_rule() {
        let ms = |iso: &str| parse_instant(iso).unwrap_or(0.0);
        assert_eq!(week_key(ms("2025-12-31T23:30:00.000Z")), "2026-W01");
        assert_eq!(week_key(ms("2021-01-03T00:00:00.000Z")), "2020-W53");
        assert_eq!(week_key(ms("2026-02-16T00:00:00.000Z")), "2026-W08");
    }
}
