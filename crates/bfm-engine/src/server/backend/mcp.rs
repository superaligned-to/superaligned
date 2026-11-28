use crate::core::access::GraphName;
use crate::store::port::StorageLike;
use serde_json::Value;

use super::ServiceBackend;
use super::agent_conv::form_escape;
use crate::server::mcp::{
    Ctx, ErrKind, McpBackend, McpError, McpResult, RouteCall, ServiceCode, dispatch_mcp,
};
use crate::server::routes::match_route;
use crate::server::seam::{Backend, CURSOR_INVALID, Call, Fail, Identity, McpCall, Out};
use crate::server::transport::ParsedUrl;

struct Adapter<'a, S: StorageLike + 'static, P: Identity + Send + Sync + 'static> {
    b: &'a ServiceBackend<S>,
    principal: &'a P,
    agent: Option<&'a crate::service::agent_identity::AgentIdentity>,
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
        503 | 504 => ErrKind::Service(ServiceCode::Unavailable),
        _ => ErrKind::Internal,
    };
    McpError::new(kind, f.message)
}

fn query(pairs: &[(&str, String)]) -> String {
    pairs
        .iter()
        .map(|(k, v)| format!("{}={}", form_escape(k), form_escape(v)))
        .collect::<Vec<_>>()
        .join("&")
}

fn invalid_id_segment(id: &str) -> bool {
    id.is_empty()
        || id == "."
        || id == ".."
        || id.contains('/')
        || id.contains('\\')
        || id.contains('?')
        || id.contains('#')
        || id.bytes().any(|b| b < 0x20 || b == 0x7f)
}

impl<S: StorageLike + 'static, P: Identity + Send + Sync + 'static> Adapter<'_, S, P> {
    /// Routes one MCP call in-process through the public HTTP route table,
    /// enforcing route matching, graph/catalog scope checks, and worker availability.
    async fn call(&self, ctx: &Ctx<'_>, rc: &RouteCall<'_>) -> McpResult {
        let Some((method, pattern_path)) = rc.key.split_once(' ') else {
            return Err(McpError::internal("bad route"));
        };
        let effective_graph = match rc.graph {
            Some(raw) => GraphName::parse(raw)
                .ok_or_else(|| McpError::range(format!("invalid graph name: {raw}")))?,
            None => ctx.graph.clone(),
        };
        if let Some(id) = rc.id
            && invalid_id_segment(id)
        {
            return Err(McpError::bad_request(format!("invalid id: {id}")));
        }
        if pattern_path.contains("{id}") && rc.id.is_none() {
            return Err(McpError::bad_request("id must be a non-empty string"));
        }
        let mut path = pattern_path.to_owned();
        if pattern_path.contains("{graph}") {
            path = path.replace("{graph}", effective_graph.as_str());
        }
        if let Some(id) = rc.id {
            path = path.replace("{id}", id);
        }
        let url = ParsedUrl::parse(&path, &query(&rc.query))
            .ok_or_else(|| McpError::bad_request("invalid route parameters"))?;
        let concrete_key = format!("{method} {}", url.pathname);
        let (route, params) = match_route(
            <ServiceBackend<S> as Backend<P>>::routes(self.b),
            &concrete_key,
        )
        .ok_or_else(|| {
            McpError::new(
                ErrKind::Service(ServiceCode::NotFound),
                format!("no such route: {concrete_key}"),
            )
        })?;
        if route.key != rc.key || params.id() != rc.id {
            return Err(McpError::bad_request("invalid route parameters"));
        }
        if let Some(bound_graph) = params.graph()
            && bound_graph != effective_graph.as_str()
        {
            return Err(McpError::bad_request("invalid graph parameter"));
        }
        route.need.check(ctx.access, &effective_graph)?;

        let call = Call {
            key: route.key,
            id: params.id(),
            principal: self.principal,
            access: ctx.access,
            graph: &effective_graph,
            agent: self.agent,
            body: &rc.body,
            url: &url,
        };
        match <ServiceBackend<S> as Backend<P>>::call(self.b, &call)
            .await
            .map_err(fail_err)?
        {
            Out::Json(v) | Out::Accepted(v) | Out::Coded(_, v) => Ok(v),
            Out::Text(_, _, text) => Ok(Value::String(text)),
        }
    }
}

impl<S: StorageLike + 'static, P: Identity + Send + Sync + 'static> McpBackend
    for Adapter<'_, S, P>
{
    async fn route(&self, ctx: &Ctx<'_>, call: &RouteCall<'_>) -> McpResult {
        self.call(ctx, call).await
    }

    fn instance_id(&self) -> u64 {
        self.b.svc.instance_id()
    }
}

pub(super) async fn dispatch<S: StorageLike + 'static, P: Identity + Send + Sync + 'static>(
    b: &ServiceBackend<S>,
    call: &McpCall<'_, P>,
) -> Result<Value, Fail> {
    let adapter = Adapter {
        b,
        principal: call.principal,
        agent: call.agent,
    };
    let rpc = call.rpc;
    let id = rpc.get("id").cloned().unwrap_or(Value::Null);
    let method = rpc
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let params = rpc.get("params");
    let ctx = Ctx {
        access: call.access,
        graph: call.graph,
    };
    Ok(dispatch_mcp(&adapter, &ctx, &id, method, params).await)
}
