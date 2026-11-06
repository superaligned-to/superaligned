use std::path::PathBuf;
use std::sync::Arc;

use crate::transport::{
    BrowserGuardInput, GuardPolicy, ParsedUrl, RouteClass, absolute_form_host,
    browser_guard_refusal, classify_request, host_refusal, hostname_of, is_json_content_type,
};
use http_body_util::{BodyExt as _, Limited};
use hyper::body::Incoming;
use memory_core::js_json::JsonValue;

use crate::log;
use crate::reply::{Reply, err_body, err_reply};
use crate::routes::{HEALTHZ_PRODUCT, MAX_BODY};
use crate::seam::{AccessRequest, Backend, Call, Fail, Gate, McpCall, Out};
use crate::static_ui::{Served, StaticUi, not_found};

pub struct ServerCfg {
    pub policy: GuardPolicy,
    pub ui_origins: Vec<String>,
    pub ui_dir: Option<PathBuf>,
}

/// The HTTP/MCP request pipeline; the gate supplies identity and access, the
/// backend serves admitted calls.
pub struct Server<G: Gate> {
    gate: G,
    backend: Arc<dyn Backend<G::Principal>>,
    policy: GuardPolicy,
    allowed: Vec<String>,
    ui: Option<StaticUi>,
}

pub struct Head {
    pub method: String,
    pub target: String,
    pub headers: Vec<(String, String)>,
    pub peer_ip: String,
}

pub enum Handled {
    Reply(Reply),
    Abort,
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

fn refuse(rpc: bool, body: &JsonValue, status: u16, msg: &str) -> Reply {
    if !rpc {
        return err_reply(status, msg);
    }
    let id = body.get("id").cloned().unwrap_or(JsonValue::Null);
    let err = JsonValue::Object(vec![
        ("code".to_owned(), JsonValue::Number(-32602.0)),
        ("message".to_owned(), JsonValue::String(msg.to_owned())),
    ]);
    Reply::json(
        200,
        &JsonValue::Object(vec![
            ("jsonrpc".to_owned(), JsonValue::String("2.0".to_owned())),
            ("id".to_owned(), id),
            ("error".to_owned(), err),
        ]),
    )
}

async fn read_body(body: Incoming, head: &Head, require_json: bool) -> Result<JsonValue, Fail> {
    if require_json && !is_json_content_type(head.header("content-type")) {
        return Err(Fail::range(
            "mutations require Content-Type: application/json",
        ));
    }
    let bytes = match Limited::new(body, MAX_BODY).collect().await {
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
        return Ok(JsonValue::Object(Vec::new()));
    }
    let text = String::from_utf8_lossy(&bytes);
    JsonValue::from_json_str(&text).map_err(|_| Fail::range("request body is not valid JSON"))
}

/// An over-limit body becomes `MAX_BODY + 1` bytes so a gate's endpoint can
/// still answer 413 itself.
async fn capped_bytes(body: Incoming) -> Vec<u8> {
    match Limited::new(body, MAX_BODY).collect().await {
        Ok(c) => c.to_bytes().to_vec(),
        Err(_) => vec![0; MAX_BODY + 1],
    }
}

fn paged_reply(body: &JsonValue, next: Option<&str>, total: u64, limit: u64) -> Reply {
    Reply::json(200, body)
        .with_header("x-next-cursor", next.unwrap_or(""))
        .with_header("x-total-count", &total.to_string())
        .with_header("x-page-limit", &limit.to_string())
        .with_header(
            "access-control-expose-headers",
            "x-next-cursor, x-total-count, x-page-limit",
        )
}

impl<G: Gate> Server<G> {
    /// # Errors
    ///
    /// Fails when the configured UI directory cannot be opened.
    pub fn new(
        gate: G,
        backend: Arc<dyn Backend<G::Principal>>,
        cfg: ServerCfg,
    ) -> std::io::Result<Self> {
        let ui = match &cfg.ui_dir {
            Some(dir) => Some(StaticUi::new(dir)?),
            None => None,
        };
        Ok(Self {
            gate,
            backend,
            policy: cfg.policy,
            allowed: cfg.ui_origins,
            ui,
        })
    }

    pub async fn handle(&self, head: Head, body: Incoming) -> Handled {
        let method = head.method.clone();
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
            return Handled::Reply(err_reply(400, &msg));
        }
        let host = host.unwrap_or_default();
        let Some(url) = parse_target(&target, &host) else {
            return Handled::Reply(err_reply(400, "request target is not a valid URL"));
        };

        if url.pathname == "/healthz" && (method == "GET" || method == "HEAD") {
            let ok = JsonValue::Object(vec![
                ("ok".to_owned(), JsonValue::Bool(true)),
                (
                    "product".to_owned(),
                    JsonValue::String(HEALTHZ_PRODUCT.to_owned()),
                ),
            ]);
            return Handled::Reply(Reply::json(200, &ok));
        }

        if self.gate.claims(&method, &url.pathname) {
            let bytes = capped_bytes(body).await;
            let reply = self.gate.exempt(&head, &bytes).await;
            return Handled::Reply(reply.unwrap_or_else(|| {
                err_reply(404, &format!("no such route: {method} {}", url.pathname))
            }));
        }

        match classify_request(&method, &url.pathname) {
            RouteClass::Static => {
                return match &self.ui {
                    None => Handled::Reply(not_found()),
                    Some(ui) => match ui.serve(&target, method == "HEAD").await {
                        Served::Reply(r) => Handled::Reply(r),
                        Served::Abort => Handled::Abort,
                    },
                };
            }
            RouteClass::Protected => {}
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
                self.gate.cors_allow_headers().to_owned(),
            ));
            extra.push((
                "access-control-allow-methods".to_owned(),
                "GET, POST, PUT, DELETE, OPTIONS".to_owned(),
            ));
            extra.push(("access-control-max-age".to_owned(), "600".to_owned()));
        }
        let mut reply = if method == "OPTIONS" {
            Reply::empty(204)
        } else {
            self.protected(&head, &url, body).await
        };
        reply.headers.extend(extra);
        Handled::Reply(reply)
    }

    async fn protected(&self, head: &Head, url: &ParsedUrl, body: Incoming) -> Reply {
        let key = format!("{} {}", head.method, url.pathname);
        match self.protected_inner(head, url, body, &key).await {
            Ok(r) => r,
            Err(fail) => {
                if fail.status >= 500 {
                    log::warn(
                        "request failed",
                        &[
                            ("route", JsonValue::String(key)),
                            ("error", JsonValue::String(fail.message.clone())),
                        ],
                    );
                }
                err_reply(fail.status, &fail.message)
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
        let admitted = match self.gate.authenticate(head, url).await {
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
        let body = read_body(body, head, require_json).await?;
        let rpc = key == "POST /mcp";
        let request = AccessRequest {
            key,
            head,
            url,
            body: &body,
            rpc,
        };
        let grant = match self.gate.access(&admitted.principal, &request).await {
            Ok(grant) => grant,
            Err(fail) => return Ok(refuse(rpc, &body, fail.status, &fail.message)),
        };
        let access = grant.context();
        let principal = &admitted.principal;
        let agent = grant.agent.as_ref();

        if rpc {
            let valid = body.get("jsonrpc").and_then(JsonValue::as_str) == Some("2.0")
                && body.get("method").and_then(JsonValue::as_str).is_some();
            if !valid {
                let err = JsonValue::Object(vec![
                    ("code".to_owned(), JsonValue::Number(-32600.0)),
                    (
                        "message".to_owned(),
                        JsonValue::String("invalid request".to_owned()),
                    ),
                ]);
                return Ok(Reply::json(
                    400,
                    &JsonValue::Object(vec![
                        ("jsonrpc".to_owned(), JsonValue::String("2.0".to_owned())),
                        ("id".to_owned(), JsonValue::Null),
                        ("error".to_owned(), err),
                    ]),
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

        if !self.backend.routes().contains(&key) {
            return Ok(err_reply(404, &format!("no such route: {key}")));
        }
        let call = Call {
            key,
            principal,
            access: &access,
            agent,
            body: &body,
            url,
        };
        Ok(match self.backend.call(&call).await? {
            Out::Json(v) => Reply::json(200, &v),
            Out::Paged {
                body,
                next_cursor,
                total,
                limit,
            } => paged_reply(&body, next_cursor.as_deref(), total, limit),
        })
    }
}

pub fn panic_reply(msg: &str, key: &str) -> Reply {
    log::error(
        "request panicked",
        &[
            ("route", JsonValue::String(key.to_owned())),
            ("error", JsonValue::String(msg.to_owned())),
        ],
    );
    Reply::json(500, &err_body(msg))
}
