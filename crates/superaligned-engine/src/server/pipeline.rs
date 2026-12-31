use std::sync::Arc;
use std::time::Instant;

use crate::core::access::GraphName;
use crate::core::json::num;
use crate::core::telemetry::metrics::PROMETHEUS_CONTENT_TYPE;
use crate::core::telemetry::otlp::{AttrValue, SpanKind};
use crate::core::telemetry::{self, Telemetry};
use crate::server::transport::{
    BrowserGuardInput, GuardPolicy, ParsedUrl, absolute_form_host, browser_guard_refusal,
    host_refusal, hostname_of, is_api_path, is_json_content_type,
};
use http_body_util::{BodyExt as _, Limited};
use hyper::body::Incoming;
use serde_json::Map;
use serde_json::Value;

use crate::core::log;
use crate::server::mcp::tools::{find_tool, has_graph_arg, need_of};
use crate::server::reply::{Reply, err_reply, fail_reply, internal_reply, not_found};
use crate::server::routes::{HEALTHZ_PRODUCT, MAX_BODY, Need, match_route};
use crate::server::seam::{Admitted, Auth, Backend, Call, Fail, McpCall, Out};

pub struct ServerCfg {
    pub policy: GuardPolicy,
}

pub struct Server<G: Auth> {
    pub(crate) auth: G,
    pub(crate) backend: Arc<dyn Backend<G::Principal>>,
    pub(crate) policy: GuardPolicy,
    pub(crate) telemetry: Arc<Telemetry>,
}

pub struct Head {
    pub method: String,
    pub target: String,
    pub headers: Vec<(String, String)>,
}

impl Head {
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

fn parse_target(target: &str, host: &str) -> Option<ParsedUrl> {
    let base = url::Url::parse(&format!("http://{host}")).ok()?;
    let full = base.join(target).ok()?;
    ParsedUrl::parse(full.path(), full.query().unwrap_or(""))
}

fn refuse_namespace(url: &ParsedUrl, body: &Value, rpc: bool) -> Result<(), Fail> {
    let args = if rpc {
        body.get("params")
            .and_then(|params| params.get("arguments"))
    } else {
        Some(body)
    };
    let named = url.get("namespace").is_some()
        || args
            .and_then(|args| args.get("namespace"))
            .is_some_and(|ns| !ns.is_null());
    if named {
        return Err(Fail::range("namespaces were removed"));
    }
    Ok(())
}

fn tool_of(rpc: &Value) -> Option<&'static Value> {
    if rpc.get("method").and_then(Value::as_str) != Some("tools/call") {
        return None;
    }
    let name = rpc.get("params")?.get("name")?.as_str()?;
    find_tool(name)
}

fn requested_tool_graph(tool: &Value, rpc: &Value) -> Option<Option<GraphName>> {
    if !has_graph_arg(tool) {
        return None;
    }
    let raw = rpc
        .get("params")
        .and_then(|p| p.get("arguments"))
        .and_then(|a| a.get("graph"))
        .filter(|v| !v.is_null())?;
    Some(raw.as_str().and_then(GraphName::parse))
}

fn refuse(rpc: bool, body: &Value, fail: &Fail) -> Reply {
    if !rpc {
        return fail_reply(fail);
    }
    let id = body.get("id").cloned().unwrap_or(Value::Null);
    let code = if fail.status == 403 {
        -32000.0
    } else {
        -32602.0
    };
    let err = Value::Object(
        vec![
            ("code".to_owned(), num(code)),
            ("message".to_owned(), Value::String(fail.message.clone())),
            (
                "data".to_owned(),
                Value::Object(
                    vec![("code".to_owned(), Value::String(fail.code.to_owned()))]
                        .into_iter()
                        .collect(),
                ),
            ),
        ]
        .into_iter()
        .collect(),
    );
    Reply::json(
        200,
        &Value::Object(
            vec![
                ("jsonrpc".to_owned(), Value::String("2.0".to_owned())),
                ("id".to_owned(), id),
                ("error".to_owned(), err),
            ]
            .into_iter()
            .collect(),
        ),
    )
}

async fn read_body(
    body: Incoming,
    head: &Head,
    require_json: bool,
    limit: usize,
) -> Result<Value, Fail> {
    let bytes = match Limited::new(body, limit).collect().await {
        Ok(c) => c.to_bytes(),
        Err(err)
            if err
                .downcast_ref::<http_body_util::LengthLimitError>()
                .is_some() =>
        {
            return Err(Fail::new(413, "request body too large"));
        }
        Err(_) => return Err(Fail::range("request body is not valid JSON")),
    };
    if bytes.is_empty() {
        return Ok(Value::Object(Map::new()));
    }
    if require_json && !is_json_content_type(head.header("content-type")) {
        return Err(Fail::range(
            "a request body requires Content-Type: application/json",
        ));
    }
    let text = String::from_utf8_lossy(&bytes);
    serde_json::from_str::<Value>(&text).map_err(|_| Fail::range("request body is not valid JSON"))
}

async fn capped_bytes(body: Incoming) -> Vec<u8> {
    match Limited::new(body, MAX_BODY).collect().await {
        Ok(c) => c.to_bytes().to_vec(),
        Err(_) => vec![0; MAX_BODY + 1],
    }
}

impl<G: Auth> Server<G> {
    #[must_use]
    pub fn new(auth: G, backend: Arc<dyn Backend<G::Principal>>, cfg: ServerCfg) -> Self {
        Self {
            auth,
            backend,
            policy: cfg.policy,
            telemetry: Telemetry::disabled(),
        }
    }

    #[must_use]
    pub fn with_telemetry(mut self, telemetry: Arc<Telemetry>) -> Self {
        self.telemetry = telemetry;
        self
    }

    pub(crate) fn check_head(&self, head: &Head) -> Result<ParsedUrl, Reply> {
        let target = head.target.clone();
        let host = head.header("host").map(str::to_owned);
        let target_host = absolute_form_host(&target);
        let problem = match &target_host {
            Some(th) if Some(th.as_str()) != hostname_of(host.as_deref()).as_deref() => {
                Some(format!(
                    "request target host {th} disagrees with Host {}",
                    host.as_deref().unwrap_or("(missing)")
                ))
            }
            _ => host_refusal(host.as_deref(), &self.policy),
        };
        if let Some(msg) = problem {
            return Err(err_reply(400, &msg));
        }
        let host = host.unwrap_or_default();
        parse_target(&target, &host)
            .ok_or_else(|| err_reply(400, "request target is not a valid URL"))
    }

    pub async fn handle(&self, head: Head, body: Incoming) -> Reply {
        let method = head.method.clone();
        let url = match self.check_head(&head) {
            Ok(url) => url,
            Err(reply) => return reply,
        };

        if url.pathname == "/healthz" && (method == "GET" || method == "HEAD") {
            let mut body = Map::new();
            body.insert("ok".to_owned(), Value::Bool(true));
            body.insert(
                "product".to_owned(),
                Value::String(HEALTHZ_PRODUCT.to_owned()),
            );
            if let Some(startup) = self.backend.startup() {
                body.insert("startup".to_owned(), startup);
            }
            return Reply::json(200, &Value::Object(body));
        }

        if url.pathname == "/readyz" && (method == "GET" || method == "HEAD") {
            let why = self.backend.ready().await;
            if why.is_empty() {
                return Reply::json(
                    200,
                    &Value::Object(
                        vec![("ok".to_owned(), Value::Bool(true))]
                            .into_iter()
                            .collect(),
                    ),
                );
            }
            let warming = why.contains(&"warming");
            let why = why
                .into_iter()
                .map(|r| Value::String(r.to_owned()))
                .collect();
            log::warn("server", "not ready", &[("reasons", Value::Array(why))]);
            let mut body = Map::new();
            body.insert("ok".to_owned(), Value::Bool(false));
            if warming {
                body.insert("reason".to_owned(), Value::String("warming".to_owned()));
            }
            return Reply::json(503, &Value::Object(body));
        }

        if self.auth.claims(&method, &url.pathname) {
            let bytes = capped_bytes(body).await;
            let reply = self.auth.exempt(&head, &bytes).await;
            return reply.unwrap_or_else(|| {
                err_reply(404, &format!("no such route: {method} {}", url.pathname))
            });
        }

        if !is_api_path(&url.pathname) && (method == "GET" || method == "HEAD") {
            return not_found();
        }

        self.protected(&head, &url, body).await
    }

    pub(crate) async fn admit(
        &self,
        head: &Head,
        url: &ParsedUrl,
    ) -> Result<Admitted<G::Principal>, Reply> {
        let mut admitted = self.auth.authenticate(head, url).await?;
        if !admitted.bearer {
            let input = BrowserGuardInput {
                method: head.method.clone(),
                origin: head.header("origin").map(str::to_owned),
                host: head.header("host").map(str::to_owned),
                sec_fetch_site: head.header("sec-fetch-site").map(str::to_owned),
            };
            if let Some(msg) = browser_guard_refusal(&input) {
                return Err(err_reply(403, &msg));
            }
        }
        let mut on_behalf = head
            .headers
            .iter()
            .filter(|(k, _)| k == "superaligned-on-behalf-of")
            .map(|(_, v)| v.as_str());
        if let Some(raw) = on_behalf.next() {
            if on_behalf.next().is_some() {
                return Err(err_reply(
                    400,
                    "Superaligned-On-Behalf-Of must not appear more than once",
                ));
            }
            let token_id = raw.trim();
            if token_id.is_empty() || token_id.bytes().any(|b| !b.is_ascii_graphic()) {
                return Err(err_reply(
                    400,
                    "Superaligned-On-Behalf-Of must name a valid token id",
                ));
            }
            let Some(origin) = self.auth.resolve(token_id).await? else {
                return Err(fail_reply(&Fail::new(
                    403,
                    format!("token {token_id} cannot be acted on behalf of"),
                )));
            };
            admitted.access = admitted
                .access
                .on_behalf(&origin)
                .map_err(|d| fail_reply(&d.into()))?;
        }
        Ok(admitted)
    }

    async fn run_rpc(
        &self,
        admitted: &Admitted<G::Principal>,
        graph: &GraphName,
        core: bool,
        body: &Value,
    ) -> Result<Value, Fail> {
        let started = Instant::now();
        let rpc_method = body
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        let known_tool = tool_of(body);
        let metric_tool = if rpc_method == "tools/call" {
            known_tool
                .and_then(|t| t.get("name").and_then(Value::as_str))
                .unwrap_or("other")
        } else {
            match rpc_method {
                "initialize" | "tools/list" | "ping" => rpc_method,
                _ => "other",
            }
        };
        log::set_tool(metric_tool);
        if let Some(tool) = known_tool {
            let need = match need_of(tool) {
                Some(need) => need,
                None => {
                    telemetry::record_mcp_call(
                        metric_tool,
                        "denied",
                        started.elapsed().as_secs_f64(),
                    );
                    return Err(Fail::new(403, "the tool declares no scope"));
                }
            };
            let check_res = match requested_tool_graph(tool, body) {
                Some(Some(target)) => need.check(&admitted.access, &target),
                Some(None) => {
                    if matches!(need, Need::Graph(_)) {
                        Ok(())
                    } else {
                        need.check(&admitted.access, graph)
                    }
                }
                None => need.check(&admitted.access, graph),
            };
            if let Err(denied) = check_res {
                telemetry::record_mcp_call(metric_tool, "denied", started.elapsed().as_secs_f64());
                return Err(denied.into());
            }
        }
        let call = McpCall {
            principal: &admitted.principal,
            access: &admitted.access,
            graph,
            core,
            rpc: body,
        };
        let mut attrs = vec![
            (
                "mcp.method".to_owned(),
                AttrValue::Str(rpc_method.to_owned()),
            ),
            (
                "mcp.tool".to_owned(),
                AttrValue::Str(metric_tool.to_owned()),
            ),
            (
                "superaligned.graph".to_owned(),
                AttrValue::Str(graph.as_str().to_owned()),
            ),
        ];
        if let Some(meta_tp) = body
            .pointer("/params/_meta/traceparent")
            .and_then(Value::as_str)
            .and_then(telemetry::trace_context::parse_traceparent)
        {
            attrs.push(("mcp.meta_trace_id".to_owned(), AttrValue::Str(meta_tp.0)));
        }
        let result = telemetry::in_span_with_outcome(
            "mcp.call",
            SpanKind::Server,
            attrs,
            |out| {
                let is_err = out.get("error").is_some()
                    || out.pointer("/result/isError").and_then(Value::as_bool) == Some(true);
                vec![("mcp.is_error".to_owned(), AttrValue::Bool(is_err))]
            },
            self.backend.mcp(&call),
        )
        .await;
        let outcome = match &result {
            Ok(out) => {
                if out.get("error").is_some()
                    || out.pointer("/result/isError").and_then(Value::as_bool) == Some(true)
                {
                    "error"
                } else {
                    "ok"
                }
            }
            Err(fail) if fail.status == 403 => "denied",
            Err(_) => "error",
        };
        telemetry::record_mcp_call(metric_tool, outcome, started.elapsed().as_secs_f64());
        result
    }

    async fn protected(&self, head: &Head, url: &ParsedUrl, body: Incoming) -> Reply {
        let key = format!("{} {}", head.method, url.pathname);
        match self.protected_inner(head, url, body, &key).await {
            Ok(r) => r,
            Err(fail) => {
                if fail.status >= 500 && fail.code != "internal" {
                    log::warn(
                        "server",
                        "request failed",
                        &[
                            ("route", Value::String(key)),
                            ("error", Value::String(fail.message.clone())),
                        ],
                    );
                }
                fail_reply(&fail)
            }
        }
    }

    async fn protected_inner(
        &self,
        head: &Head,
        url: &ParsedUrl,
        body: Incoming,
        key: &str,
    ) -> Result<Reply, Fail> {
        let method = head.method.as_str();
        let admitted = match self.admit(head, url).await {
            Ok(admitted) => admitted,
            Err(reply) => return Ok(reply),
        };
        if url.pathname == "/mcp" && method != "POST" {
            return Ok(err_reply(405, "method not allowed").with_header("allow", "POST"));
        }
        let rpc = key == "POST /mcp";
        let routed = match_route(self.backend.routes(), key);
        let internal = routed.is_none();
        let hit = routed
            .or_else(|| match_route(self.backend.internal_routes(), key))
            .filter(|_| !rpc);
        let path_graph = hit.as_ref().and_then(|(_, params)| params.graph());
        let effective_graph = match path_graph {
            Some(raw) => GraphName::parse(raw)
                .ok_or_else(|| Fail::range(format!("invalid graph name: {raw}")))?,
            None => self.backend.default_graph().await,
        };
        let deferred = internal && path_graph.is_none();
        if let Some((route, _)) = &hit
            && !deferred
        {
            route.need.check(&admitted.access, &effective_graph)?;
        }

        let require_json = method != "GET" && method != "HEAD" && !admitted.bearer;
        let limit = MAX_BODY;
        let body = read_body(body, head, require_json, limit).await?;
        if !rpc && hit.is_none() {
            return Err(Fail::new(404, format!("no such route: {key}")));
        }
        if let Some((route, _)) = hit.as_ref().filter(|_| deferred) {
            let raw = if method == "GET" {
                url.get("graph")
            } else {
                body.get("graph").and_then(Value::as_str)
            };
            let target = match raw.map(str::trim).filter(|s| !s.is_empty()) {
                Some(raw) => GraphName::parse(raw)
                    .ok_or_else(|| Fail::range(format!("invalid graph name: {raw}")))?,
                None => effective_graph.clone(),
            };
            route.need.check(&admitted.access, &target)?;
        }
        if let Err(fail) = refuse_namespace(url, &body, rpc) {
            return Ok(refuse(rpc, &body, &fail));
        }

        if rpc {
            let valid = body.get("jsonrpc").and_then(Value::as_str) == Some("2.0")
                && body.get("method").and_then(Value::as_str).is_some();
            if !valid {
                let err = Value::Object(
                    vec![
                        ("code".to_owned(), num(-32600.0)),
                        (
                            "message".to_owned(),
                            Value::String("invalid request".to_owned()),
                        ),
                    ]
                    .into_iter()
                    .collect(),
                );
                return Ok(Reply::json(
                    400,
                    &Value::Object(
                        vec![
                            ("jsonrpc".to_owned(), Value::String("2.0".to_owned())),
                            ("id".to_owned(), Value::Null),
                            ("error".to_owned(), err),
                        ]
                        .into_iter()
                        .collect(),
                    ),
                ));
            }
            if body.get("id").is_none() {
                return Ok(Reply::empty(202));
            }
            let core = url.get("tools") == Some("core");
            return match self.run_rpc(&admitted, &effective_graph, core, &body).await {
                Ok(out) => Ok(Reply::json(200, &out)),
                Err(fail) if fail.status == 403 => Ok(refuse(true, &body, &fail)),
                Err(fail) => Err(fail),
            };
        }

        let Some((route, params)) = hit else {
            return Err(Fail::new(404, format!("no such route: {key}")));
        };
        if route.key == "GET /v1/metrics" {
            return Ok(Reply::text(
                200,
                PROMETHEUS_CONTENT_TYPE,
                self.telemetry.render_metrics(),
            ));
        }
        let call = Call {
            key: route.key,
            id: params.id(),
            principal: &admitted.principal,
            access: &admitted.access,
            graph: &effective_graph,
            body: &body,
            asked: &body,
            url,
        };
        Ok(match self.backend.call(&call).await? {
            Out::Json(v) => Reply::json(200, &v),
            Out::Coded(status, v) => Reply::json(status, &v),
        })
    }
}

pub fn panic_reply(msg: &str, route: &str) -> Reply {
    log::error(
        "server",
        "request panicked",
        &[
            ("route", Value::String(route.to_owned())),
            ("error", Value::String(msg.to_owned())),
        ],
    );
    internal_reply()
}
