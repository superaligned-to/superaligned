use std::path::PathBuf;
use std::sync::Arc;

use crate::transport::{
    BrowserGuardInput, GuardPolicy, ParsedUrl, absolute_form_host, browser_guard_refusal,
    host_refusal, hostname_of, is_api_path, is_json_content_type,
};
use bfm_core::json::num;
use http_body_util::{BodyExt as _, Limited};
use hyper::body::Incoming;
use serde_json::Map;
use serde_json::Value;

use crate::reply::{Reply, err_body, err_reply, fail_reply, not_found};
use crate::routes::{HEALTHZ_PRODUCT, MAX_BODY, match_route};
use crate::seam::{AccessRequest, Auth, Backend, Call, Fail, McpCall, Out};
use crate::swr::{Swr, ttl_of};
use bfm_core::log;

pub struct ServerCfg {
    pub policy: GuardPolicy,
    pub ui_origins: Vec<String>,
    pub ingest: IngestLimits,
    pub ui_dir: Option<PathBuf>,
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
    pub fn of(cfg: &bfm_service::config::Config) -> Self {
        Self {
            max_body: cfg.ingest_max_body_bytes as usize,
            max_batch: cfg.ingest_max_batch as usize,
            stream_idle: std::time::Duration::from_secs(u64::from(cfg.ingest_stream_idle_secs)),
            stream_max_items: cfg.ingest_stream_max_items as usize,
        }
    }
}

/// The HTTP/MCP request pipeline; the auth supplies identity and access, the
/// backend serves admitted calls.
pub struct Server<G: Auth> {
    pub(crate) auth: G,
    pub(crate) backend: Arc<dyn Backend<G::Principal>>,
    pub(crate) policy: GuardPolicy,
    allowed: Vec<String>,
    pub(crate) swr: Swr,
    pub(crate) ingest: IngestLimits,
    ui_dir: Option<PathBuf>,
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

fn refuse(rpc: bool, body: &Value, fail: &Fail) -> Reply {
    if !rpc {
        return fail_reply(fail);
    }
    let id = body.get("id").cloned().unwrap_or(Value::Null);
    let err = Value::Object(
        vec![
            ("code".to_owned(), num(-32602.0)),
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
            allowed: cfg.ui_origins,
            swr: Swr::default(),
            ingest: cfg.ingest,
            ui_dir: cfg.ui_dir,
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
            return Reply::json(
                503,
                &Value::Object(
                    vec![
                        ("ok".to_owned(), Value::Bool(false)),
                        ("reasons".to_owned(), Value::Array(why)),
                    ]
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
            return match &self.ui_dir {
                Some(dir) if url.pathname != "/metrics" => {
                    crate::ui::serve(dir, &url.pathname).await
                }
                _ => not_found(),
            };
        }

        let mut extra: Vec<(String, String)> = Vec::new();
        let origin = head.header("origin");
        if let Some(o) = origin
            && self.allowed.iter().any(|a| a == o)
        {
            extra.push(("access-control-allow-origin".to_owned(), o.to_owned()));
            extra.push(("vary".to_owned(), "origin".to_owned()));
            extra.push((
                "access-control-allow-headers".to_owned(),
                self.auth.cors_allow_headers().to_owned(),
            ));
            extra.push((
                "access-control-allow-methods".to_owned(),
                "GET, POST, PATCH, DELETE, OPTIONS".to_owned(),
            ));
            extra.push(("access-control-max-age".to_owned(), "600".to_owned()));
        }
        let mut reply = if method == "OPTIONS" {
            Reply::empty(204)
        } else {
            self.protected(&head, &url, body).await
        };
        reply.headers.extend(extra);
        reply
    }

    async fn protected(&self, head: &Head, url: &ParsedUrl, body: Incoming) -> Reply {
        let key = format!("{} {}", head.method, url.pathname);
        match self.protected_inner(head, url, body, &key).await {
            Ok(r) => r,
            Err(fail) => {
                if fail.status >= 500 {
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
        self.backend.refresh().await?;
        let admitted = match self.auth.authenticate(head, url).await {
            Ok(admitted) => admitted,
            Err(reply) => return Ok(reply),
        };

        if !admitted.bearer {
            let input = BrowserGuardInput {
                method: method.to_owned(),
                origin: head.header("origin").map(str::to_owned),
                sec_fetch_site: head.header("sec-fetch-site").map(str::to_owned),
            };
            if let Some(msg) = browser_guard_refusal(&input, &self.policy) {
                return Ok(err_reply(403, &msg));
            }
        }

        let require_json = method != "GET" && method != "HEAD" && !admitted.bearer;
        let limit = if key == "POST /v1/ingest" {
            self.ingest.max_body
        } else {
            MAX_BODY
        };
        let body = read_body(body, head, require_json, limit).await?;
        let rpc = key == "POST /mcp";
        let (key, id) = if rpc {
            (key, None)
        } else {
            match match_route(self.backend.routes(), key) {
                Some(hit) => hit,
                None => return Err(Fail::new(404, format!("no such route: {key}"))),
            }
        };
        let request = AccessRequest {
            key,
            head,
            url,
            body: &body,
            rpc,
        };
        let grant = match self.auth.access(&admitted.principal, &request).await {
            Ok(grant) => grant,
            Err(fail) => return Ok(refuse(rpc, &body, &fail)),
        };
        log::set_namespace(&grant.write_namespace);
        let access = grant.context();
        let principal = &admitted.principal;
        let agent = grant.agent.as_ref();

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
            let call = McpCall {
                principal,
                access: &access,
                agent,
                rpc: &body,
            };
            let out = self.backend.mcp(&call).await?;
            return Ok(Reply::json(200, &out));
        }

        let call = Call {
            key,
            id,
            principal,
            access: &access,
            agent,
            body: &body,
            url,
        };
        let run = || async {
            Ok::<Reply, Fail>(match self.backend.call(&call).await? {
                Out::Json(v) => Reply::json(200, &v),
                Out::Accepted(v) => Reply::json(202, &v),
                Out::Coded(status, v) => Reply::json(status, &v),
            })
        };
        if method != "GET" {
            let reply = run().await;
            self.swr.clear();
            return reply;
        }
        let Some(ttl) = ttl_of(
            key,
            bfm_core::compat::header_value(&head.headers, "stale-ok"),
        ) else {
            return run().await;
        };
        let id = format!(
            "{key}?{}|{}|{}",
            url.search, access.token_id, access.write_namespace
        );
        let reply = self
            .swr
            .get_or(&id, ttl, || async {
                run().await.unwrap_or_else(|f| fail_reply(&f))
            })
            .await;
        Ok(reply)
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
    Reply::json(500, &err_body("internal", msg))
}
