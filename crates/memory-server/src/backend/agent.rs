use std::collections::HashSet;

use memory_core::access::AccessContext;
use memory_core::js_json::JsonValue;
use memory_core::pagination::PageRequest;
use memory_core::recall::Surface;
use memory_service::admin::changes::{ChangesInput, ChangesRequest, build_changes};
use memory_service::buffer::Role;
use memory_service::fault::{Fault, ServiceCode};
use memory_service::memory_fields::memory_fields;
use memory_service::service::{
    CountRequest, ListRequest, MemoryService, ObserveRequest, RecallIn, RecallOverrides,
    WriteRequest, Written,
};
use memory_service::settings::StoreEntries;
use memory_store::port::StorageLike;

use super::admin_views::alerts;
use super::agent_conv::{
    bflag, bnum, braw, bstr, fault_of_admin, list_response, n, obj, qs, qstr, s, strs,
};
use super::agent_search::{SearchPage, SearchPageReq, search_page};
use super::{ServiceBackend, fail_of};
use crate::mcp::tools::GET_MANY_MAX;
use crate::seam::{Call, Fail, Out};
use crate::transport::ParsedUrl;

pub fn memory_file_json(file: &memory_core::types::MemoryFile) -> JsonValue {
    obj(vec![
        ("locator", s(&file.locator)),
        (
            "frontmatter",
            JsonValue::Object(
                file.frontmatter
                    .entries()
                    .map(|(k, v)| (k.to_owned(), v.clone()))
                    .collect(),
            ),
        ),
        ("content", s(&file.content)),
    ])
}

fn pairs_of(v: Option<&JsonValue>) -> Option<Vec<(String, String)>> {
    v.and_then(JsonValue::as_object).map(|o| {
        o.iter()
            .map(|(k, i)| (k.clone(), i.as_str().unwrap_or_default().to_owned()))
            .collect()
    })
}

fn need_text(body: &JsonValue, k: &str) -> Result<String, Fail> {
    bstr(body, k).ok_or_else(|| Fail::new(400, format!("{k} must be a string")))
}

pub(super) fn recall_in(body: &JsonValue) -> RecallIn {
    RecallIn {
        workspace: None,
        prompt: braw(body, "prompt"),
        session_key: braw(body, "sessionKey"),
        semantic_budget_ms: braw(body, "semanticBudgetMs"),
        overrides: RecallOverrides {
            limit: bnum(body, "limit"),
            budget_tokens: bnum(body, "budgetTokens"),
            max_hops: bnum(body, "maxHops"),
            beam_width: bnum(body, "beamWidth"),
            max_nodes: bnum(body, "maxNodes"),
            min_score: bnum(body, "minScore"),
            hop_decay: bnum(body, "hopDecay"),
            mmr_lambda: bnum(body, "mmrLambda"),
            trace: bflag(body, "trace"),
            bind: bflag(body, "bind"),
            include_derived: bflag(body, "includeDerived"),
            include_source: body.get("includeSource").and_then(JsonValue::as_bool),
        },
        as_of: bstr(body, "asOf"),
        surface: surface_of(body),
        with_memories: bflag(body, "withMemories"),
    }
}

fn surface_of(body: &JsonValue) -> Option<Surface> {
    (bstr(body, "surface").as_deref() == Some("hook")).then_some(Surface::Hook)
}

fn qbool(url: &ParsedUrl, k: &str) -> Option<JsonValue> {
    url.get(k).map(|v| match v {
        "true" => JsonValue::Bool(true),
        "false" => JsonValue::Bool(false),
        other => s(other),
    })
}

fn search_req(url: &ParsedUrl, q: &str) -> SearchPageReq {
    SearchPageReq {
        cursor: qs(url, "cursor"),
        text: s(q),
        limit: qs(url, "limit"),
        verbose: qbool(url, "verbose"),
        entity_ref: qs(url, "entityRef"),
        category: qs(url, "category"),
        subject: qs(url, "subject"),
        thread_id: qs(url, "threadId"),
        since: qs(url, "since"),
        until: qs(url, "until"),
        sort: qs(url, "sort"),
    }
}

pub async fn projected<S: StorageLike + 'static>(
    svc: &MemoryService<S>,
    access: &AccessContext<'_>,
    id: &str,
) -> Result<JsonValue, Fault> {
    let file = svc.get(access, &s(id)).await?;
    let mut f = vec![
        (
            "id".to_owned(),
            file.frontmatter
                .get("id")
                .cloned()
                .unwrap_or(JsonValue::Null),
        ),
        ("content".to_owned(), s(&file.content)),
    ];
    if let JsonValue::Object(extra) = memory_fields(&file.frontmatter, access.capabilities.admin) {
        f.extend(extra);
    }
    Ok(JsonValue::Object(f))
}

pub async fn get_many<S: StorageLike + 'static>(
    svc: &MemoryService<S>,
    access: &AccessContext<'_>,
    ids: &[&str],
) -> Result<JsonValue, Fault> {
    if ids.is_empty() || ids.len() > GET_MANY_MAX {
        return Err(Fault::bad_request(format!(
            "ids must hold 1 to {GET_MANY_MAX} memory ids"
        )));
    }
    let mut items = Vec::new();
    let mut missing = Vec::new();
    let mut seen = HashSet::new();
    for id in ids {
        if !seen.insert(*id) {
            continue;
        }
        match projected(svc, access, id).await {
            Ok(entry) => items.push(entry),
            Err(Fault::Service(e)) if e.code == ServiceCode::NotFound => missing.push(s(id)),
            Err(f) => return Err(f),
        }
    }
    Ok(obj(vec![
        ("items", JsonValue::Array(items)),
        ("nextCursor", JsonValue::Null),
        ("missing", JsonValue::Array(missing)),
    ]))
}

pub fn health_json(
    svc_health: JsonValue,
    eff: &StoreEntries,
    access: &AccessContext<'_>,
) -> JsonValue {
    let mut out = svc_health;
    if let Ok(alerts) = alerts(eff, access) {
        out.object_insert("alerts", alerts);
    }
    out
}

pub(super) async fn handle<S: StorageLike + 'static>(
    b: &ServiceBackend<S>,
    c: &Call<'_>,
) -> Option<Result<Out, Fail>> {
    let svc = &*b.svc;
    let access = c.access;
    let url = c.url;
    let body = c.body;
    let id = || s(c.id.unwrap_or_default());
    let out: Result<Out, Fail> = match c.key {
        "POST /v1/turns" => {
            async {
                let role = bstr(body, "role")
                    .and_then(|r| Role::parse(r.as_str()))
                    .ok_or_else(|| Fail::new(400, "role must be user or assistant"))?;
                let req = ObserveRequest {
                    workspace: None,
                    session_key: need_text(body, "sessionKey")?,
                    role,
                    content: need_text(body, "content")?,
                    flush: bflag(body, "flush"),
                    agent: c.agent.cloned(),
                    observed_at: bstr(body, "observedAt"),
                    turn_id: bstr(body, "turnId"),
                };
                let extracted = svc.observe(access, &req).await.map_err(|f| fail_of(&f))?;
                Ok(Out::Json(obj(vec![("extracted", n(extracted as f64))])))
            }
            .await
        }
        "POST /v1/memories" => {
            async {
                let req = WriteRequest {
                    content: need_text(body, "content")?,
                    category: need_text(body, "category")?,
                    subject: bstr(body, "subject"),
                    session_key: bstr(body, "sessionKey"),
                    entity_ref: bstr(body, "entityRef"),
                    structured_attributes: pairs_of(body.get("structuredAttributes")),
                    idempotency_key: bstr(body, "idempotencyKey"),
                    agent: c.agent.cloned(),
                };
                let w = svc.write(access, &req).await.map_err(|f| fail_of(&f))?;
                Ok(Out::Json(written_json(&w)))
            }
            .await
        }
        "POST /v1/recalls" => svc
            .recall(access, &recall_in(body))
            .await
            .map(|o| Out::Json(o.to_json()))
            .map_err(|f| fail_of(&f)),
        "POST /v1/recalls/feedback" => svc
            .recall_feedback(
                access,
                body.get("memoryIds").unwrap_or(&JsonValue::Null),
                body.get("verdict").unwrap_or(&JsonValue::Null),
                body.get("sessionKey"),
            )
            .await
            .map(Out::Json)
            .map_err(|f| fail_of(&f)),
        "GET /v1/memories" => {
            let res = if let Some(ids) = url.get("ids") {
                let ids: Vec<&str> = ids.split(',').filter(|i| !i.is_empty()).collect();
                get_many(svc, access, &ids).await
            } else if let Some(q) = url.get("q") {
                search_page(svc, access, &search_req(url, q))
                    .await
                    .map(SearchPage::into_json)
            } else {
                svc.list_memories(
                    access,
                    &ListRequest {
                        page: PageRequest {
                            limit: qs(url, "limit"),
                            cursor: qs(url, "cursor"),
                        },
                        search: qs(url, "search"),
                        entity_ref: qs(url, "entityRef"),
                    },
                )
                .await
            };
            res.map(Out::Json).map_err(|f| fail_of(&f))
        }
        "DELETE /v1/memories/{id}" => svc
            .forget(access, &id())
            .await
            .map(|()| Out::Json(obj(vec![("forgotten", JsonValue::Bool(true))])))
            .map_err(|f| fail_of(&f)),
        "GET /v1/memories/{id}" => svc
            .get(access, &id())
            .await
            .map(|file| Out::Json(memory_file_json(&file)))
            .map_err(|f| fail_of(&f)),
        "GET /v1/health" => {
            let eff = svc.settings().read().await;
            Ok(Out::Json(health_json(svc.health().await, &eff.0, access)))
        }
        "GET /v1/namespaces" => match svc.list_namespaces(access).await {
            Ok(names) => list_response(c, &names, Clone::clone, false, strs),
            Err(f) => Err(fail_of(&f)),
        },
        "GET /v1/memories/counts" => svc
            .count_memories(
                access,
                &CountRequest {
                    group_by: qs(url, "groupBy").unwrap_or(JsonValue::Null),
                    namespace: None,
                    category: qs(url, "category"),
                    entity_ref: qs(url, "entityRef"),
                    since: qs(url, "since"),
                    until: qs(url, "until"),
                },
            )
            .await
            .map(Out::Json)
            .map_err(|f| fail_of(&f)),
        "GET /v1/memories/changes" => {
            async {
                let cs = svc
                    .changes_scope(access, None)
                    .await
                    .map_err(|f| fail_of(&f))?;
                let input = ChangesInput {
                    memories: &cs.memories,
                    corrections: &cs.corrections,
                    namespaces: &cs.read,
                    namespace: None,
                    token_id: access.token_id,
                    admin: access.capabilities.admin,
                    now: &cs.now,
                };
                let req = ChangesRequest {
                    since: qstr(url, "since"),
                    until: qstr(url, "until"),
                    limit: qs(url, "limit"),
                    cursor: qs(url, "cursor"),
                };
                build_changes(&input, &req)
                    .map(Out::Json)
                    .map_err(|e| fail_of(&fault_of_admin(e)))
            }
            .await
        }
        "GET /v1/graph" => svc
            .graph_view(access, qstr(url, "asOf").as_deref())
            .await
            .map(Out::Json)
            .map_err(|f| fail_of(&f)),
        _ => return None,
    };
    Some(out)
}

pub fn written_json(w: &Written) -> JsonValue {
    obj(vec![
        (
            "id",
            if w.id.is_empty() {
                JsonValue::Null
            } else {
                s(&w.id)
            },
        ),
        ("duplicate", JsonValue::Bool(w.duplicate)),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(json: &str) -> JsonValue {
        JsonValue::from_json_str(json).unwrap_or(JsonValue::Null)
    }

    #[test]
    fn a_plain_recall_request_is_not_a_prompt_time_surface() {
        assert_eq!(recall_in(&body(r#"{"prompt":"a question"}"#)).surface, None);
    }

    #[test]
    fn a_recall_request_opts_into_the_hook_surface_by_name() {
        let r = recall_in(&body(r#"{"prompt":"a question","surface":"hook"}"#));
        assert_eq!(r.surface, Some(Surface::Hook));
    }

    #[test]
    fn an_unknown_surface_name_is_ignored() {
        let r = recall_in(&body(r#"{"prompt":"a question","surface":"aclp"}"#));
        assert_eq!(r.surface, None);
    }
}
