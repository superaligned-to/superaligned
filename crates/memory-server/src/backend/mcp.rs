use crate::transport::ParsedUrl;
use memory_core::access::AccessContext;
use memory_core::js_json::JsonValue;
use memory_core::pagination::PageRequest;
use memory_core::recall::{RecallResult, Surface};
use memory_service::admin::changes::{ChangesInput, ChangesRequest, build_changes};
use memory_service::fault::{Fault, ServiceCode as FaultCode};
use memory_service::service::{
    CountRequest, ListRequest, ObserveRequest, RecallIn, RecallOut, RecallOverrides, WriteRequest,
    require_text, resolve_agent_settings,
};
use memory_store::port::StorageLike;

use super::agent::{memory_file_json, projected, written_json};
use super::agent_conv::{fault_of_admin, form_escape, n, obj, s};
use super::agent_search::{SearchPageReq, search_page};
use super::{ServiceBackend, admin, agent, ops};
use crate::mcp::{
    ChangesReq, CountReq, DiagnoseRecallReq, ErrKind, ImportReq, ListReq, McpBackend, McpError,
    McpResult, ObserveReq, RecallFeedbackReq, RecallReq, Role, RouteCall, SearchReq, ServiceCode,
    WriteReq, dispatch_mcp,
};
use crate::seam::{CURSOR_INVALID, Call, Fail, McpCall, Out};

struct Adapter<'a, S: StorageLike + 'static> {
    b: &'a ServiceBackend<S>,
    agent: Option<&'a memory_service::agent_identity::AgentIdentity>,
}

fn fault_err(f: Fault) -> McpError {
    match f {
        Fault::Service(e) => McpError::new(
            ErrKind::Service(match e.code {
                FaultCode::Forbidden => ServiceCode::Forbidden,
                FaultCode::NotFound => ServiceCode::NotFound,
                FaultCode::BadRequest => ServiceCode::BadRequest,
                FaultCode::Conflict => ServiceCode::Conflict,
                FaultCode::RateLimited => ServiceCode::RateLimited,
                FaultCode::TooLarge => ServiceCode::TooLarge,
                FaultCode::CursorInvalid => ServiceCode::CursorInvalid,
                FaultCode::Unavailable => ServiceCode::Unavailable,
            }),
            e.msg,
        ),
        Fault::Range(m) => McpError::range(m),
        Fault::NotAllowed(m) | Fault::Internal(m) => McpError::internal(m),
    }
}

fn fail_err(f: Fail) -> McpError {
    if f.code == CURSOR_INVALID {
        return McpError::new(ErrKind::Service(ServiceCode::CursorInvalid), f.message);
    }
    let kind = match f.status {
        400 => ErrKind::Service(ServiceCode::BadRequest),
        403 => ErrKind::Service(ServiceCode::Forbidden),
        404 => ErrKind::Service(ServiceCode::NotFound),
        409 => ErrKind::Service(ServiceCode::Conflict),
        413 => ErrKind::Service(ServiceCode::TooLarge),
        429 => ErrKind::Service(ServiceCode::RateLimited),
        _ => ErrKind::Internal,
    };
    McpError::new(kind, f.message)
}

fn opt_s(v: &Option<String>) -> Option<JsonValue> {
    v.as_deref().map(s)
}

fn opt_n(v: Option<f64>) -> Option<JsonValue> {
    v.map(n)
}

fn put(out: &mut Vec<(&'static str, JsonValue)>, k: &'static str, v: Option<JsonValue>) {
    if let Some(v) = v {
        out.push((k, v));
    }
}

fn query(pairs: &[(&str, String)]) -> String {
    pairs
        .iter()
        .map(|(k, v)| format!("{}={}", form_escape(k), form_escape(v)))
        .collect::<Vec<_>>()
        .join("&")
}

impl<S: StorageLike + 'static> Adapter<'_, S> {
    async fn call(&self, access: &AccessContext<'_>, rc: &RouteCall<'_>) -> McpResult {
        let path = rc.key.split_once(' ').map_or(rc.key, |(_, p)| p);
        let path = match rc.id {
            Some(id) => path.replace("{id}", id),
            None => path.to_owned(),
        };
        let url = ParsedUrl::parse(&path, &query(&rc.query))
            .ok_or_else(|| McpError::internal("bad route"))?;
        let call = Call {
            key: rc.key,
            id: rc.id,
            principal: &(),
            access,
            agent: self.agent,
            body: &rc.body,
            url: &url,
        };
        let out = if let Some(r) = agent::handle(self.b, &call).await {
            r
        } else if let Some(r) = admin::handle(self.b, &call).await {
            r
        } else if let Some(r) = ops::handle(self.b, &call).await {
            r
        } else {
            Err(Fail::new(404, format!("no such route: {}", rc.key)))
        };
        match out.map_err(fail_err)? {
            Out::Json(v) | Out::Accepted(v) | Out::Coded(_, v) => Ok(v),
        }
    }
}

impl<S: StorageLike + 'static> McpBackend for Adapter<'_, S> {
    async fn diagnose_recall(
        &self,
        principal: &AccessContext<'_>,
        req: &DiagnoseRecallReq,
    ) -> McpResult {
        let mut f: Vec<(&'static str, JsonValue)> = Vec::new();
        put(&mut f, "prompt", opt_s(&req.prompt));
        put(&mut f, "mode", opt_s(&req.mode));
        put(&mut f, "namespace", opt_s(&req.namespace));
        put(
            &mut f,
            "combinations",
            req.combinations.clone().map(JsonValue::Array),
        );
        self.call(
            principal,
            &RouteCall {
                key: "POST /v1/recalls/diagnoses",
                id: None,
                query: Vec::new(),
                body: obj(f),
            },
        )
        .await
    }

    async fn probe_status(&self, principal: &AccessContext<'_>, job_id: Option<&str>) -> McpResult {
        let id = job_id.ok_or_else(|| McpError::bad_request("jobId must be a string"))?;
        self.call(
            principal,
            &RouteCall {
                key: "GET /v1/recalls/diagnoses/{id}",
                id: Some(id),
                query: Vec::new(),
                body: obj(vec![]),
            },
        )
        .await
    }

    async fn start_import(&self, principal: &AccessContext<'_>, req: &ImportReq) -> McpResult {
        let mut f: Vec<(&'static str, JsonValue)> = Vec::new();
        put(&mut f, "slug", opt_s(&req.slug));
        put(&mut f, "text", opt_s(&req.text));
        put(&mut f, "title", opt_s(&req.title));
        put(&mut f, "maxChunks", opt_n(req.max_chunks));
        self.call(
            principal,
            &RouteCall {
                key: "POST /v1/imports",
                id: None,
                query: Vec::new(),
                body: obj(f),
            },
        )
        .await
    }

    async fn import_status(
        &self,
        principal: &AccessContext<'_>,
        job_id: Option<&str>,
    ) -> McpResult {
        let id = job_id.ok_or_else(|| McpError::bad_request("jobId must be a string"))?;
        self.call(
            principal,
            &RouteCall {
                key: "GET /v1/imports/{id}",
                id: Some(id),
                query: Vec::new(),
                body: obj(vec![]),
            },
        )
        .await
    }

    async fn observe(&self, principal: &AccessContext<'_>, req: &ObserveReq) -> McpResult {
        let svc = &*self.b.svc;
        if !svc.observes(principal, req.harness_event.as_deref()).await {
            return Ok(obj(vec![("extracted", n(0.0))]));
        }
        let r = ObserveRequest {
            workspace: req.workspace.clone(),
            session_key: req.session_key.clone(),
            role: match req.role {
                Role::User => memory_service::buffer::Role::User,
                Role::Assistant => memory_service::buffer::Role::Assistant,
            },
            content: req.content.clone(),
            flush: req.flush == Some(true),
            agent: self.agent.cloned(),
            observed_at: req.observed_at.clone(),
            turn_id: req.turn_id.clone(),
        };
        let extracted = svc.observe(principal, &r).await.map_err(fault_err)?;
        Ok(obj(vec![("extracted", n(extracted as f64))]))
    }

    async fn write(&self, principal: &AccessContext<'_>, req: &WriteReq) -> McpResult {
        let svc = &*self.b.svc;
        let r = WriteRequest {
            content: req.content.clone(),
            category: req.category.clone(),
            subject: req.subject.clone(),
            session_key: req.session_key.clone(),
            entity_ref: req.entity_ref.clone(),
            structured_attributes: req.structured_attributes.clone(),
            idempotency_key: req.idempotency_key.clone(),
            agent: self.agent.cloned(),
        };
        let w = svc.write(principal, &r).await.map_err(fault_err)?;
        Ok(written_json(&w))
    }

    async fn recall(&self, principal: &AccessContext<'_>, req: &RecallReq) -> McpResult {
        crate::mcp::dispatch::validate_semantic_budget(req.semantic_budget_ms.as_ref())?;
        let overrides = RecallOverrides {
            limit: req.limit,
            include_source: req.include_source,
            ..RecallOverrides::default()
        };
        let svc = &*self.b.svc;
        if !svc.observes(principal, req.harness_event.as_deref()).await {
            require_text("prompt", &s(&req.prompt)).map_err(fault_err)?;
            if let Some(key) = &req.session_key {
                require_text("sessionKey", key).map_err(fault_err)?;
            }
            let eff = svc.settings().read().await;
            return Ok(RecallOut {
                result: RecallResult {
                    context: String::new(),
                    truncated: false,
                    included_memories: Vec::new(),
                    omitted: Vec::new(),
                    degraded: false,
                    degraded_reason: None,
                    seed_count: 0,
                    expanded_count: 0,
                    trace: None,
                    bind: None,
                },
                settings: resolve_agent_settings(&eff, principal.token_id, &overrides),
                trace: false,
                stages: Vec::new(),
                memories: req.with_memories.then(Vec::new),
                abstained: None,
            }
            .to_json());
        }
        let r = RecallIn {
            workspace: req.workspace.clone(),
            prompt: Some(s(&req.prompt)),
            session_key: req.session_key.clone(),
            semantic_budget_ms: req.semantic_budget_ms.clone(),
            overrides,
            as_of: req.as_of.clone(),
            surface: Some(match req.harness_event.as_deref() {
                Some("context.resolve") => Surface::Aclp,
                _ => Surface::Mcp,
            }),
            with_memories: req.with_memories,
        };
        let out = svc.recall(principal, &r).await.map_err(fault_err)?;
        Ok(out.to_json())
    }

    async fn recall_feedback(
        &self,
        principal: &AccessContext<'_>,
        req: &RecallFeedbackReq,
    ) -> McpResult {
        let session = req.session_key.as_deref().map(s);
        self.b
            .svc
            .recall_feedback(
                principal,
                req.memory_ids.as_ref().unwrap_or(&JsonValue::Null),
                req.verdict.as_ref().unwrap_or(&JsonValue::Null),
                session.as_ref(),
            )
            .await
            .map_err(fault_err)
    }

    async fn search_page(&self, principal: &AccessContext<'_>, req: &SearchReq) -> McpResult {
        let r = SearchPageReq {
            cursor: opt_s(&req.cursor),
            text: s(&req.text),
            limit: opt_n(req.limit),
            verbose: req.verbose.map(JsonValue::Bool),
            entity_ref: opt_s(&req.entity_ref),
            category: opt_s(&req.category),
            subject: opt_s(&req.subject),
            thread_id: opt_s(&req.thread_id),
            since: opt_s(&req.since),
            until: opt_s(&req.until),
            sort: opt_s(&req.sort),
        };
        search_page(&self.b.svc, principal, &r)
            .await
            .map(|p| p.into_json())
            .map_err(fault_err)
    }

    async fn list_memories(&self, principal: &AccessContext<'_>, req: &ListReq) -> McpResult {
        let r = ListRequest {
            page: PageRequest {
                limit: Some(n(req.limit)),
                cursor: opt_s(&req.cursor),
            },
            search: opt_s(&req.search),
            entity_ref: None,
        };
        self.b
            .svc
            .list_memories(principal, &r)
            .await
            .map_err(fault_err)
    }

    async fn get(&self, principal: &AccessContext<'_>, id: Option<&JsonValue>) -> McpResult {
        self.b
            .svc
            .get(principal, id.unwrap_or(&JsonValue::Null))
            .await
            .map(|f| memory_file_json(&f))
            .map_err(fault_err)
    }

    async fn get_projected(&self, principal: &AccessContext<'_>, id: &str) -> McpResult {
        projected(&self.b.svc, principal, id)
            .await
            .map_err(fault_err)
    }

    async fn forget(
        &self,
        principal: &AccessContext<'_>,
        id: Option<&JsonValue>,
    ) -> Result<(), McpError> {
        self.b
            .svc
            .forget(principal, id.unwrap_or(&JsonValue::Null))
            .await
            .map_err(fault_err)
    }

    async fn route(&self, principal: &AccessContext<'_>, call: &RouteCall<'_>) -> McpResult {
        self.call(principal, call).await
    }

    async fn list_namespaces(
        &self,
        principal: &AccessContext<'_>,
    ) -> Result<Vec<String>, McpError> {
        self.b
            .svc
            .list_namespaces(principal)
            .await
            .map_err(fault_err)
    }

    async fn count_memories(&self, principal: &AccessContext<'_>, req: &CountReq) -> McpResult {
        let r = CountRequest {
            group_by: s(&req.group_by),
            namespace: opt_s(&req.namespace),
            category: opt_s(&req.category),
            entity_ref: opt_s(&req.entity_ref),
            since: opt_s(&req.since),
            until: opt_s(&req.until),
        };
        self.b
            .svc
            .count_memories(principal, &r)
            .await
            .map_err(fault_err)
    }

    async fn changes(&self, principal: &AccessContext<'_>, req: &ChangesReq) -> McpResult {
        let svc = &*self.b.svc;
        let ns = opt_s(&req.namespace);
        let cs = svc
            .changes_scope(principal, ns.as_ref())
            .await
            .map_err(fault_err)?;
        let input = ChangesInput {
            memories: &cs.memories,
            corrections: &cs.corrections,
            namespaces: &cs.read,
            namespace: req.namespace.as_deref(),
            token_id: principal.token_id,
            admin: principal.capabilities.admin,
            now: &cs.now,
        };
        let r = ChangesRequest {
            since: req.since.clone(),
            until: req.until.clone(),
            limit: opt_n(req.limit),
            cursor: opt_s(&req.cursor),
        };
        build_changes(&input, &r).map_err(|e| fault_err(fault_of_admin(e)))
    }
}

pub(super) async fn dispatch<S: StorageLike + 'static>(
    b: &ServiceBackend<S>,
    call: &McpCall<'_>,
) -> Result<JsonValue, Fail> {
    let adapter = Adapter {
        b,
        agent: call.agent,
    };
    let rpc = call.rpc;
    let id = rpc.get("id").cloned().unwrap_or(JsonValue::Null);
    let method = rpc
        .get("method")
        .and_then(JsonValue::as_str)
        .unwrap_or_default();
    let params = rpc.get("params");
    let tok = call.access.token_id.to_owned();
    let fut = dispatch_mcp(&adapter, call.access, &id, method, params);
    Ok(memory_service::costs::with_request_context("mcp", &tok, &JsonValue::Null, fut).await)
}
