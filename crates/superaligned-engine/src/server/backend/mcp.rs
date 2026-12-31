use crate::core::access::GraphName;
use serde_json::Value;

use super::agent_conv::form_escape;
use super::{ServiceBackend, graphs};
use crate::server::mcp::{
    Ctx, ErrKind, McpBackend, McpError, McpResult, RouteCall, ServiceCode,
    dispatch_mcp_with_read_only, is_memory_read_only_env,
};
use crate::server::routes::match_route;
use crate::server::seam::{Backend, CURSOR_INVALID, Call, Fail, McpCall, Out, WARMING};
use crate::server::transport::ParsedUrl;

struct Adapter<'a, P: Send + Sync + 'static> {
    b: &'a ServiceBackend,
    principal: &'a P,
}

fn fail_err(f: Fail) -> McpError {
    if f.code == CURSOR_INVALID {
        return McpError::new(ErrKind::Service(ServiceCode::CursorInvalid), f.message);
    }
    if f.code == WARMING {
        return McpError::new(ErrKind::Service(ServiceCode::Warming), f.message);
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

fn effective_graph(ctx: &Ctx<'_>, graph: Option<&str>) -> Result<GraphName, McpError> {
    match graph {
        Some(raw) => GraphName::parse(raw)
            .ok_or_else(|| McpError::range(format!("invalid graph name: {raw}"))),
        None => Ok(ctx.graph.clone()),
    }
}

impl<P: Send + Sync + 'static> Adapter<'_, P> {
    async fn call(&self, ctx: &Ctx<'_>, rc: &RouteCall<'_>, asked: &Value) -> McpResult {
        let Some((method, pattern_path)) = rc.key.split_once(' ') else {
            return Err(McpError::internal("bad route"));
        };
        let effective_graph = effective_graph(ctx, rc.graph)?;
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
            <ServiceBackend as Backend<P>>::routes(self.b),
            &concrete_key,
        )
        .or_else(|| {
            match_route(
                <ServiceBackend as Backend<P>>::internal_routes(self.b),
                &concrete_key,
            )
        })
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
            body: &rc.body,
            asked,
            url: &url,
        };
        if route.key == "POST /v1/graphs/{graph}/apply" {
            graphs::require_playbook_steps(self.b, &call)
                .await
                .map_err(fail_err)?;
        }
        match <ServiceBackend as Backend<P>>::call(self.b, &call)
            .await
            .map_err(fail_err)?
        {
            Out::Json(v) | Out::Coded(_, v) => Ok(v),
        }
    }
}

impl<P: Send + Sync + 'static> McpBackend for Adapter<'_, P> {
    async fn route(&self, ctx: &Ctx<'_>, call: &RouteCall<'_>) -> McpResult {
        self.call(ctx, call, &call.body).await
    }

    async fn route_asked(&self, ctx: &Ctx<'_>, call: &RouteCall<'_>, asked: &Value) -> McpResult {
        self.call(ctx, call, asked).await
    }

    async fn answered(
        &self,
        ctx: &Ctx<'_>,
        graph: Option<&str>,
        asked: &Value,
    ) -> Result<Option<Value>, McpError> {
        let graph = effective_graph(ctx, graph)?;
        graphs::answered(self.b, ctx.access, &graph, asked)
            .await
            .map_err(fail_err)
    }
}

pub(super) async fn dispatch<P: Send + Sync + 'static>(
    b: &ServiceBackend,
    call: &McpCall<'_, P>,
) -> Result<Value, Fail> {
    let adapter = Adapter {
        b,
        principal: call.principal,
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
        core: call.core,
    };
    Ok(dispatch_mcp_with_read_only(
        &adapter,
        &ctx,
        &id,
        method,
        params,
        is_memory_read_only_env(),
    )
    .await)
}
