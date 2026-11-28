use std::sync::Arc;

use crate::core::access::GraphName;
use crate::core::json::num;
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
use crate::server::seam::{Admitted, Auth, Backend, Call, Fail, Fut, McpCall, Out};

pub struct ServerCfg {
    pub policy: GuardPolicy,
    pub ingest: IngestLimits,
}

#[derive(Clone, Copy, Debug)]
pub struct IngestLimits {
    pub max_body: usize,
    pub max_batch: usize,
    pub stream_idle: std::time::Duration,
    pub stream_max_items: usize,
}

impl IngestLimits {
    #[must_use]
    pub fn of(cfg: &crate::service::config::Config) -> Self {
        Self {
            max_body: cfg.ingest_max_body_bytes as usize,
            max_batch: cfg.ingest_max_batch as usize,
            stream_idle: std::time::Duration::from_secs(u64::from(cfg.ingest_stream_idle_secs)),
            stream_max_items: cfg.ingest_stream_max_items as usize,
        }
    }
}

/// The HTTP/MCP request pipeline; the auth supplies identity and access, the
/// route and tool tables say what a call needs, the backend serves admitted
/// calls.
pub struct Server<G: Auth> {
    pub(crate) auth: G,
    pub(crate) backend: Arc<dyn Backend<G::Principal>>,
    pub(crate) policy: GuardPolicy,
    pub(crate) ingest: IngestLimits,
}

pub struct Head {
    pub method: String,
    pub target: String,
    pub headers: Vec<(String, String)>,
    pub peer_ip: String,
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

/// Inspects `arguments.graph` for tools that accept a `graph` parameter:
/// - `None` when the tool takes no `graph` argument or `arguments.graph` is omitted/`null`
///   (caller scope is checked against the request's default `graph`),
/// - `Some(Some(parsed))` when a valid graph name is provided,
/// - `Some(None)` when `arguments.graph` is an invalid non-null value (deferred to MCP
///   validation so JSON-RPC answers `-32602` rather than HTTP 403/400).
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

fn is_toml_import(route_key: &str, head: &Head, url: &ParsedUrl) -> bool {
    if route_key != "POST /v1/graphs/{graph}/ontology/import" {
        return false;
    }
    let ct = head
        .header("content-type")
        .and_then(|v| v.split(';').next())
        .map(|s| s.trim().to_ascii_lowercase());
    if matches!(
        ct.as_deref(),
        Some("application/toml" | "text/plain" | "text/x-toml")
    ) {
        return true;
    }
    if ct.as_deref() == Some("application/json") {
        return false;
    }
    url.get("format").is_some_and(|f| {
        matches!(
            f.trim().to_ascii_lowercase().as_str(),
            "toml" | "profile-toml" | "profile_toml" | "application/toml"
        )
    })
}

async fn read_raw_body(body: Incoming, limit: usize) -> Result<String, Fail> {
    let bytes = match Limited::new(body, limit).collect().await {
        Ok(c) => c.to_bytes(),
        Err(err)
            if err
                .downcast_ref::<http_body_util::LengthLimitError>()
                .is_some() =>
        {
            return Err(Fail::new(413, "request body too large"));
        }
        Err(_) => return Err(Fail::range("failed to read request body")),
    };
    String::from_utf8(bytes.to_vec()).map_err(|_| Fail::range("request body must be valid UTF-8"))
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

/// An over-limit body becomes `MAX_BODY + 1` bytes so an auth's endpoint can
/// still answer 413 itself.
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
            ingest: cfg.ingest,
        }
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
            let ok = Value::Object(
                vec![
                    ("ok".to_owned(), Value::Bool(true)),
                    (
                        "product".to_owned(),
                        Value::String(HEALTHZ_PRODUCT.to_owned()),
                    ),
                ]
                .into_iter()
                .collect(),
            );
            return Reply::json(200, &ok);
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
            let why = why
                .into_iter()
                .map(|r| Value::String(r.to_owned()))
                .collect();
            log::warn("server", "not ready", &[("reasons", Value::Array(why))]);
            return Reply::json(
                503,
                &Value::Object(
                    vec![("ok".to_owned(), Value::Bool(false))]
                        .into_iter()
                        .collect(),
                ),
            );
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

        self.protected(&head, &url, &GraphName::default(), body)
            .await
    }

    /// Identifies the caller of one request. HTTP routes, `/mcp`, ingest
    /// streams and ACLP events are all admitted here.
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
            .filter(|(k, _)| k == "bfm-on-behalf-of")
            .map(|(_, v)| v.as_str());
        if let Some(raw) = on_behalf.next() {
            if on_behalf.next().is_some() {
                return Err(err_reply(
                    400,
                    "BFM-On-Behalf-Of must not appear more than once",
                ));
            }
            let token_id = raw.trim();
            if token_id.is_empty() || token_id.bytes().any(|b| !b.is_ascii_graphic()) {
                return Err(err_reply(
                    400,
                    "BFM-On-Behalf-Of must name a valid token id",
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
        body: &Value,
    ) -> Result<Value, Fail> {
        if let Some(tool) = tool_of(body) {
            let need = need_of(tool).ok_or_else(|| Fail::new(403, "the tool declares no scope"))?;
            match requested_tool_graph(tool, body) {
                Some(Some(target)) => need.check(&admitted.access, &target)?,
                Some(None) => {
                    if !matches!(need, Need::Graph(_)) {
                        need.check(&admitted.access, graph)?;
                    }
                }
                None => need.check(&admitted.access, graph)?,
            }
        }
        let call = McpCall {
            principal: &admitted.principal,
            access: &admitted.access,
            graph,
            agent: admitted.agent.as_ref(),
            rpc: body,
        };
        self.backend.mcp(&call).await
    }

    async fn protected(
        &self,
        head: &Head,
        url: &ParsedUrl,
        graph: &GraphName,
        body: Incoming,
    ) -> Reply {
        let key = format!("{} {}", head.method, url.pathname);
        match self.protected_inner(head, url, graph, body, &key).await {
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
        graph: &GraphName,
        body: Incoming,
        key: &str,
    ) -> Result<Reply, Fail> {
        let method = head.method.as_str();
        let admitted = match self.admit(head, url).await {
            Ok(admitted) => admitted,
            Err(reply) => return Ok(reply),
        };
        let rpc = key == "POST /mcp";
        let hit = match_route(self.backend.routes(), key).filter(|_| !rpc);
        let effective_graph = match hit.as_ref().and_then(|(_, params)| params.graph()) {
            Some(raw) => GraphName::parse(raw)
                .ok_or_else(|| Fail::range(format!("invalid graph name: {raw}")))?,
            None => graph.clone(),
        };
        if let Some((route, _)) = &hit {
            route.need.check(&admitted.access, &effective_graph)?;
        }

        let require_json = method != "GET" && method != "HEAD" && !admitted.bearer;
        let limit = if key == "POST /v1/ingest" {
            self.ingest.max_body
        } else {
            MAX_BODY
        };
        let toml_import = hit
            .as_ref()
            .is_some_and(|(route, _)| is_toml_import(route.key, head, url));
        let body = if toml_import {
            let text = read_raw_body(body, limit).await?;
            Value::Object(
                vec![
                    ("format".to_owned(), Value::String("toml".to_owned())),
                    ("payload".to_owned(), Value::String(text)),
                ]
                .into_iter()
                .collect(),
            )
        } else {
            read_body(body, head, require_json, limit).await?
        };
        if !rpc && hit.is_none() {
            return Err(Fail::new(404, format!("no such route: {key}")));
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
            return match self.run_rpc(&admitted, &effective_graph, &body).await {
                Ok(out) => Ok(Reply::json(200, &out)),
                Err(fail) if fail.status == 403 => Ok(refuse(true, &body, &fail)),
                Err(fail) => Err(fail),
            };
        }

        let Some((route, params)) = hit else {
            return Err(Fail::new(404, format!("no such route: {key}")));
        };
        let call = Call {
            key: route.key,
            id: params.id(),
            principal: &admitted.principal,
            access: &admitted.access,
            graph: &effective_graph,
            agent: admitted.agent.as_ref(),
            body: &body,
            url,
        };
        Ok(match self.backend.call(&call).await? {
            Out::Json(v) => Reply::json(200, &v),
            Out::Accepted(v) => Reply::json(202, &v),
            Out::Coded(status, v) => Reply::json(status, &v),
            Out::Text(status, content_type, text) => Reply::text(status, content_type, text),
        })
    }
}

/// Runs JSON-RPC requests for a listener that has no HTTP request of its own
/// to admit, such as the ACLP one.
pub trait Rpc: Send + Sync + 'static {
    /// Admits the caller as a loopback request without a credential, then
    /// runs `body` under the tool table like a `POST /mcp`.
    fn rpc<'a>(&'a self, body: &'a Value) -> Fut<'a, Result<Value, Fail>>;
}

impl<G: Auth> Rpc for Server<G> {
    fn rpc<'a>(&'a self, body: &'a Value) -> Fut<'a, Result<Value, Fail>> {
        Box::pin(async move {
            let head = Head {
                method: "POST".to_owned(),
                target: "/mcp".to_owned(),
                headers: Vec::new(),
                peer_ip: "127.0.0.1".to_owned(),
            };
            let url = ParsedUrl::parse("/mcp", "")
                .ok_or_else(|| Fail::other("the tool endpoint has no URL"))?;
            let admitted = self
                .admit(&head, &url)
                .await
                .map_err(|reply| Fail::new(reply.status, "the caller is not admitted"))?;
            self.run_rpc(&admitted, &GraphName::default(), body).await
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
