use std::collections::HashSet;

use bfm_core::access::{Admin, CatalogPermit, Permit, Read};
use bfm_core::pagination::PageRequest;
use bfm_core::temporal::lifecycle_of;
use bfm_memory::recall::Surface;
use bfm_memory::service::{RecallIn, RecallOverrides, recall};
use bfm_service::config::Entries;
use bfm_service::fault::{Fault, ServiceCode};
use bfm_service::memory_fields::memory_fields;
use bfm_service::service::{ListRequest, MemoryService, WriteRequest, Written};
use bfm_store::port::StorageLike;
use bfm_worker::buffer::Role;
use bfm_worker::service::ObserveRequest;
use serde_json::Value;

use super::admin_views::alerts;
use super::agent_conv::{bflag, bnum, braw, bstr, n, obj, qs, qstr, s};
use super::agent_search::{SearchPage, SearchPageReq, search_page};
use super::{ServiceBackend, fail_of};
use crate::mcp::tools::GET_MANY_MAX;
use crate::seam::{Call, Fail, Out};
use crate::transport::ParsedUrl;

pub fn memory_file_json(file: &bfm_core::types::MemoryFile) -> Value {
    obj(vec![
        ("locator", s(&file.locator)),
        (
            "frontmatter",
            Value::Object(
                file.frontmatter
                    .entries()
                    .map(|(k, v)| (k.to_owned(), v.clone()))
                    .collect(),
            ),
        ),
        ("content", s(&file.content)),
    ])
}

fn pairs_of(v: Option<&Value>) -> Option<Vec<(String, String)>> {
    v.and_then(Value::as_object).map(|o| {
        o.iter()
            .map(|(k, i)| (k.clone(), i.as_str().unwrap_or_default().to_owned()))
            .collect()
    })
}

fn need_text(body: &Value, k: &str) -> Result<String, Fail> {
    bstr(body, k).ok_or_else(|| Fail::new(400, format!("{k} must be a string")))
}

pub(super) fn recall_in(body: &Value) -> RecallIn {
    RecallIn {
        workspace: bstr(body, "workspace"),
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
            include_source: body.get("includeSource").and_then(Value::as_bool),
        },
        as_of: bstr(body, "asOf"),
        surface: surface_of(body),
        with_memories: bflag(body, "withMemories"),
    }
}

fn surface_of(body: &Value) -> Option<Surface> {
    (bstr(body, "surface").as_deref() == Some("hook")).then_some(Surface::Hook)
}

fn qbool(url: &ParsedUrl, k: &str) -> Option<Value> {
    url.get(k).map(|v| match v {
        "true" => Value::Bool(true),
        "false" => Value::Bool(false),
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

fn stored_json(c: &Call<'_>, file: &bfm_core::types::MemoryFile) -> Value {
    if c.permit::<Read>().is_ok() {
        return memory_file_json(file);
    }
    let id = file.frontmatter.get("id").cloned().unwrap_or(Value::Null);
    obj(vec![
        ("locator", s(&file.locator)),
        ("frontmatter", obj(vec![("id", id)])),
        ("content", s("")),
    ])
}

pub async fn projected<S: StorageLike + 'static>(
    svc: &MemoryService<S>,
    p: Permit<'_, Read>,
    id: &str,
) -> Result<Value, Fault> {
    let file = svc.read(p, &s(id)).await?;
    let fm = &file.frontmatter;
    let mut f = vec![
        (
            "id".to_owned(),
            fm.get("id").cloned().unwrap_or(Value::Null),
        ),
        ("content".to_owned(), s(&file.content)),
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
    if let Value::Object(extra) = memory_fields(&file.frontmatter, true) {
        f.extend(extra);
    }
    Ok(Value::Object(f.into_iter().collect()))
}

pub async fn get_many<S: StorageLike + 'static>(
    svc: &MemoryService<S>,
    p: Permit<'_, Read>,
    ids: &[&str],
) -> Result<Value, Fault> {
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
        match projected(svc, p, id).await {
            Ok(entry) => items.push(entry),
            Err(Fault::Service(e)) if e.code == ServiceCode::NotFound => missing.push(s(id)),
            Err(f) => return Err(f),
        }
    }
    Ok(obj(vec![
        ("items", Value::Array(items)),
        ("nextCursor", Value::Null),
        ("missing", Value::Array(missing)),
    ]))
}

pub fn health_json(
    svc_health: Value,
    eff: &Entries,
    admin: Option<CatalogPermit<'_, Admin>>,
) -> Value {
    let mut out = svc_health;
    if let Some(p) = admin {
        out["alerts"] = alerts(eff, p);
    }
    out
}

pub(super) async fn handle<S: StorageLike + 'static>(
    b: &ServiceBackend<S>,
    c: &Call<'_>,
) -> Option<Result<Out, Fail>> {
    let svc = &*b.svc;
    let url = c.url;
    let body = c.body;
    let id = || s(c.id.unwrap_or_default());
    let out: Result<Out, Fail> = match c.key {
        "POST /v1/turns" => {
            async {
                let p = c.permit()?;
                let role = bstr(body, "role")
                    .and_then(|r| Role::parse(r.as_str()))
                    .ok_or_else(|| Fail::new(400, "role must be user or assistant"))?;
                let req = ObserveRequest {
                    workspace: bstr(body, "workspace"),
                    session_key: need_text(body, "sessionKey")?,
                    role,
                    content: need_text(body, "content")?,
                    flush: bflag(body, "flush"),
                    agent: c.agent.cloned(),
                    observed_at: bstr(body, "observedAt"),
                    turn_id: bstr(body, "turnId"),
                };
                let extracted = svc.observe(p, &req).await.map_err(|f| fail_of(&f))?;
                Ok(Out::Json(obj(vec![("extracted", n(extracted as f64))])))
            }
            .await
        }
        "POST /v1/memories" => {
            async {
                let p = c.permit()?;
                let req = WriteRequest {
                    content: need_text(body, "content")?,
                    category: need_text(body, "category")?,
                    subject: bstr(body, "subject"),
                    session_key: bstr(body, "sessionKey"),
                    entity_ref: bstr(body, "entityRef"),
                    structured_attributes: pairs_of(body.get("structuredAttributes")),
                    sources: body.get("sources").cloned(),
                    links: body.get("links").cloned(),
                    idempotency_key: bstr(body, "idempotencyKey"),
                    agent: c.agent.cloned(),
                };
                let w = svc.write(p, &req).await.map_err(|f| fail_of(&f))?;
                Ok(Out::Json(written_json(&w)))
            }
            .await
        }
        "POST /v1/recalls" => {
            async {
                recall(svc, c.permit()?, &recall_in(body))
                    .await
                    .map(|o| Out::Json(o.to_json()))
                    .map_err(|f| fail_of(&f))
            }
            .await
        }
        "POST /v1/recalls/feedback" => {
            async {
                svc.recall_feedback(
                    c.permit()?,
                    body.get("memoryIds").unwrap_or(&Value::Null),
                    body.get("verdict").unwrap_or(&Value::Null),
                    body.get("sessionKey"),
                )
                .await
                .map(Out::Json)
                .map_err(|f| fail_of(&f))
            }
            .await
        }
        "GET /v1/memories" => {
            async {
                let p = c.permit()?;
                let res = if let Some(ids) = url.get("ids") {
                    let ids: Vec<&str> = ids.split(',').filter(|i| !i.is_empty()).collect();
                    get_many(svc, p, &ids).await
                } else if let Some(q) = url.get("q") {
                    search_page(svc, p, &search_req(url, q))
                        .await
                        .map(SearchPage::into_json)
                } else {
                    svc.list_memories(
                        p,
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
            .await
        }
        "DELETE /v1/memories/{id}" => {
            async {
                svc.forget(c.permit()?, &id())
                    .await
                    .map(|()| Out::Json(obj(vec![("forgotten", Value::Bool(true))])))
                    .map_err(|f| fail_of(&f))
            }
            .await
        }
        "GET /v1/memories/{id}" => {
            async {
                svc.read(c.permit()?, &id())
                    .await
                    .map(|file| Out::Json(memory_file_json(&file)))
                    .map_err(|f| fail_of(&f))
            }
            .await
        }
        "PATCH /v1/memories/{id}" => {
            async {
                svc.update_attributes(
                    c.permit()?,
                    &id(),
                    body.get("structuredAttributes").unwrap_or(&Value::Null),
                    c.agent,
                )
                .await
                .map(|file| Out::Json(stored_json(c, &file)))
                .map_err(|f| fail_of(&f))
            }
            .await
        }
        "POST /v1/memories/{id}/links" => {
            async {
                svc.add_links(
                    c.permit()?,
                    &id(),
                    body.get("links").unwrap_or(&Value::Null),
                )
                .await
                .map(|file| Out::Json(stored_json(c, &file)))
                .map_err(|f| fail_of(&f))
            }
            .await
        }
        "GET /v1/health" => Ok(Out::Json(health_json(
            svc.health().await,
            &svc.settings().0,
            c.admin(),
        ))),
        "GET /v1/graph" => {
            async {
                svc.graph_view(
                    c.permit()?,
                    qstr(url, "asOf").as_deref(),
                    url.get("attributes") == Some("true"),
                )
                .await
                .map(Out::Json)
                .map_err(|f| fail_of(&f))
            }
            .await
        }
        _ => return None,
    };
    Some(out)
}

pub fn written_json(w: &Written) -> Value {
    obj(vec![
        (
            "id",
            if w.id.is_empty() {
                Value::Null
            } else {
                s(&w.id)
            },
        ),
        ("duplicate", Value::Bool(w.duplicate)),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(json: &str) -> Value {
        serde_json::from_str::<Value>(json).unwrap_or(Value::Null)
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

    #[test]
    fn recall_in_forwards_workspace_when_present() {
        let r = recall_in(&body(r#"{"prompt":"a question","workspace":"/repo"}"#));
        assert_eq!(r.workspace.as_deref(), Some("/repo"));
        assert_eq!(
            recall_in(&body(r#"{"prompt":"a question"}"#)).workspace,
            None
        );
    }
}
