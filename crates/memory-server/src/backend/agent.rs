use memory_core::js_json::JsonValue;
use memory_core::pagination::PageRequest;
use memory_core::recall::Surface;
use memory_service::admin::changes::{ChangesInput, ChangesRequest, build_changes};
use memory_service::buffer::Role;
use memory_service::rule_proposals::RuleProposalsRequest;
use memory_service::service::{
    CountRequest, ListRequest, ObserveRequest, RecallIn, RecallOverrides, WriteRequest,
};
use memory_store::port::StorageLike;

use super::agent_conv::{
    bflag, bnum, braw, bstr, fault_of_admin, json_of, list_response, n, obj, qs, qstr, s, strs,
};
use super::agent_search::{SearchPageReq, search_page};
use super::{ServiceBackend, fail_of};
use crate::seam::{Call, Fail, Out};

pub(super) fn memory_file_json(file: &memory_core::types::MemoryFile) -> JsonValue {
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
        },
        as_of: bstr(body, "asOf"),
        surface: Some(Surface::Hook),
    }
}

pub(super) fn search_req(body: &JsonValue) -> SearchPageReq {
    SearchPageReq {
        cursor: braw(body, "cursor"),
        text: braw(body, "text").unwrap_or(JsonValue::Null),
        limit: braw(body, "limit"),
        verbose: braw(body, "verbose"),
        entity_ref: braw(body, "entityRef"),
        category: braw(body, "category"),
        subject: braw(body, "subject"),
        thread_id: braw(body, "threadId"),
        since: braw(body, "since"),
        until: braw(body, "until"),
        sort: braw(body, "sort"),
    }
}

pub(super) async fn handle<S: StorageLike + 'static>(
    b: &ServiceBackend<S>,
    c: &Call<'_>,
) -> Option<Result<Out, Fail>> {
    let svc = &*b.svc;
    let access = c.access;
    let url = c.url;
    let body = c.body;
    let out: Result<Out, Fail> = match c.key {
        "POST /v1/observe" => {
            async {
                let role = bstr(body, "role")
                    .and_then(|r| Role::parse(r.as_str()))
                    .ok_or_else(|| Fail::new(400, "role must be user or assistant"))?;
                let req = ObserveRequest {
                    session_key: need_text(body, "sessionKey")?,
                    role,
                    content: need_text(body, "content")?,
                    flush: bflag(body, "flush"),
                    agent: c.agent.cloned(),
                };
                let extracted = svc.observe(access, &req).await.map_err(|f| fail_of(&f))?;
                Ok(Out::Json(obj(vec![("extracted", n(extracted as f64))])))
            }
            .await
        }
        "POST /v1/write" => {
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
                Ok(Out::Json(obj(vec![
                    ("id", s(&w.id)),
                    ("duplicate", JsonValue::Bool(w.duplicate)),
                ])))
            }
            .await
        }
        "POST /v1/recall" => svc
            .recall(access, &recall_in(body))
            .await
            .map(|o| Out::Json(o.to_json()))
            .map_err(|f| fail_of(&f)),
        "POST /v1/recall-feedback" => svc
            .recall_feedback(
                access,
                body.get("memoryIds").unwrap_or(&JsonValue::Null),
                body.get("verdict").unwrap_or(&JsonValue::Null),
                body.get("sessionKey"),
            )
            .await
            .map(Out::Json)
            .map_err(|f| fail_of(&f)),
        "POST /v1/search" => match search_page(svc, access, &search_req(body)).await {
            Ok(page) => Ok(Out::Paged {
                body: JsonValue::Array(page.items),
                next_cursor: page.next_cursor,
                total: page.total as u64,
                limit: page.limit as u64,
            }),
            Err(f) => Err(fail_of(&f)),
        },
        "POST /v1/forget" => svc
            .forget(access, body.get("id").unwrap_or(&JsonValue::Null))
            .await
            .map(|()| Out::Json(obj(vec![("forgotten", JsonValue::Bool(true))])))
            .map_err(|f| fail_of(&f)),
        "GET /v1/get" => svc
            .get(access, &qs(url, "id").unwrap_or(JsonValue::Null))
            .await
            .map(|file| Out::Json(memory_file_json(&file)))
            .map_err(|f| fail_of(&f)),
        "GET /v1/health" => Ok(Out::Json(svc.health().await)),
        "GET /v1/namespaces" => match svc.list_namespaces(access).await {
            Ok(names) => list_response(c, &names, Clone::clone, false, strs, None),
            Err(f) => Err(fail_of(&f)),
        },
        "GET /v1/memories" => svc
            .list_memories(
                access,
                &ListRequest {
                    page: PageRequest {
                        limit: qs(url, "limit"),
                        cursor: qs(url, "cursor"),
                    },
                    search: qs(url, "search"),
                    entity_ref: None,
                },
            )
            .await
            .map(Out::Json)
            .map_err(|f| fail_of(&f)),
        "GET /v1/count" => svc
            .count_memories(
                access,
                &CountRequest {
                    group_by: qs(url, "groupBy").unwrap_or(JsonValue::Null),
                    namespace: qs(url, "namespace"),
                    category: qs(url, "category"),
                    entity_ref: qs(url, "entityRef"),
                    since: qs(url, "since"),
                    until: qs(url, "until"),
                },
            )
            .await
            .map(Out::Json)
            .map_err(|f| fail_of(&f)),
        "GET /v1/changes" => {
            async {
                let ns = qs(url, "namespace");
                let cs = svc
                    .changes_scope(access, ns.as_ref())
                    .await
                    .map_err(|f| fail_of(&f))?;
                let input = ChangesInput {
                    memories: &cs.memories,
                    corrections: &cs.corrections,
                    namespaces: &cs.read,
                    namespace: ns.as_ref().and_then(JsonValue::as_str),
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
        "GET /v1/rule-proposals" => {
            async {
                let req = RuleProposalsRequest {
                    namespace: qstr(url, "namespace"),
                    since: qs(url, "since"),
                    until: qs(url, "until"),
                    limit: qs(url, "limit"),
                    cursor: qs(url, "cursor"),
                };
                let page = svc
                    .rule_proposals(access, &req)
                    .await
                    .map_err(|f| fail_of(&f))?;
                Ok(Out::Json(obj(vec![
                    ("proposals", json_of(&page.proposals)),
                    ("total", n(page.total as f64)),
                    ("limit", n(page.limit as f64)),
                    (
                        "nextCursor",
                        page.next_cursor.as_deref().map_or(JsonValue::Null, s),
                    ),
                ])))
            }
            .await
        }
        "GET /v1/graph" => svc
            .graph_view(access, qstr(url, "asOf").as_deref())
            .await
            .map(Out::Json)
            .map_err(|f| fail_of(&f)),
        "GET /v1/digest" => svc
            .digest(
                access,
                qs(url, "namespace").as_ref(),
                qstr(url, "since").as_deref(),
                qstr(url, "until").as_deref(),
            )
            .await
            .map(Out::Json)
            .map_err(|f| fail_of(&f)),
        _ => return None,
    };
    Some(out)
}
