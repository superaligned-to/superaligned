use std::path::PathBuf;
use std::sync::Arc;

use crate::transport::{
    BrowserGuardInput, GuardPolicy, ParsedUrl, RouteClass, absolute_form_host,
    browser_guard_refusal, classify_request, host_refusal, hostname_of, is_json_content_type,
};
use http_body_util::{BodyExt as _, Limited};
use hyper::body::Incoming;
use memory_core::access::{AccessContext, Capabilities};
use memory_core::js_json::JsonValue;

use crate::log;
use crate::reply::{Reply, err_body, err_reply};
use crate::routes::{HEALTHZ_PRODUCT, MAX_BODY, is_route};
use crate::seam::{Backend, Call, Fail, McpCall, Out};
use crate::static_ui::{Served, StaticUi, not_found};

pub struct ServerCfg {
    pub policy: GuardPolicy,
    pub ui_origins: Vec<String>,
    pub ui_dir: Option<PathBuf>,
    pub read_namespaces: Vec<String>,
    pub write_namespace: String,
    pub exposed: bool,
}

pub struct Server {
    backend: Arc<dyn Backend>,
    policy: GuardPolicy,
    allowed: Vec<String>,
    read_namespaces: Vec<String>,
    write_namespace: String,
    exposed: bool,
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
    fn header(&self, name: &str) -> Option<&str> {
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

fn removed_policy_field(url: &ParsedUrl, body: &JsonValue, rpc: bool) -> Option<&'static str> {
    const REMOVED: [&str; 5] = ["scope", "forceOwner", "force_owner", "owner", "tier"];
    for name in REMOVED {
        if url.get(name).is_some() || body.get(name).is_some() {
            return Some(name);
        }
    }
    if rpc {
        let arguments = body.get("params").and_then(|p| p.get("arguments"));
        for name in REMOVED {
            if arguments.and_then(|a| a.get(name)).is_some() {
                return Some(name);
            }
        }
    }
    None
}
fn local_auth_status(exposed: bool) -> JsonValue {
    JsonValue::Object(vec![
        ("mode".to_owned(), JsonValue::String("none".to_owned())),
        ("exposed".to_owned(), JsonValue::Bool(exposed)),
        ("publicUrl".to_owned(), JsonValue::Null),
    ])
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

pub fn has_removed_scope_header(head: &Head) -> bool {
    head.header("x-memory-scope").is_some()
}

fn requested_namespace<'a>(
    url: &'a ParsedUrl,
    body: &'a JsonValue,
    rpc: bool,
) -> Result<Option<&'a str>, Fail> {
    let input = if rpc {
        body.get("params")
            .and_then(|params| params.get("arguments"))
    } else {
        Some(body)
    };
    match input.and_then(|args| args.get("namespace")) {
        None | Some(JsonValue::Null) => Ok(url.get("namespace")),
        Some(JsonValue::String(namespace)) => Ok(Some(namespace)),
        Some(_) => Err(Fail::range("namespace must be a string")),
    }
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

impl Server {
    pub fn new(backend: Arc<dyn Backend>, cfg: ServerCfg) -> std::io::Result<Self> {
        let ui = match &cfg.ui_dir {
            Some(dir) => Some(StaticUi::new(dir)?),
            None => None,
        };
        Ok(Self {
            backend,
            policy: cfg.policy,
            allowed: cfg.ui_origins,
            read_namespaces: cfg.read_namespaces,
            write_namespace: cfg.write_namespace,
            exposed: cfg.exposed,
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
        if has_removed_scope_header(&head) {
            return Handled::Reply(err_reply(400, "scope is not a supported request field"));
        }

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
                "content-type".to_owned(),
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
        let input = BrowserGuardInput {
            method: method.to_owned(),
            origin: head.header("origin").map(str::to_owned),
            sec_fetch_site: head.header("sec-fetch-site").map(str::to_owned),
        };
        if let Some(msg) = browser_guard_refusal(&input, &self.policy) {
            return Ok(err_reply(403, &msg));
        }

        let require_json = method != "GET" && method != "HEAD";
        let body = read_body(body, head, require_json).await?;
        let rpc = key == "POST /mcp";
        let token_id = "local";
        if let Some(name) = removed_policy_field(url, &body, rpc) {
            return Ok(refuse(
                rpc,
                &body,
                400,
                &format!("{name} is not a supported request field"),
            ));
        }
        if key == "GET /auth/status" {
            return Ok(Reply::json(200, &local_auth_status(self.exposed)));
        }
        let requested = match requested_namespace(url, &body, rpc) {
            Ok(namespace) => namespace,
            Err(error) => return Ok(refuse(rpc, &body, error.status, &error.message)),
        };
        let selected = match requested {
            None => None,
            Some(requested) => match self
                .read_namespaces
                .iter()
                .find(|namespace| namespace.as_str() == requested)
            {
                Some(namespace) => Some(namespace),
                None => {
                    return Ok(refuse(
                        rpc,
                        &body,
                        404,
                        &format!("namespace {requested:?} is not configured"),
                    ));
                }
            },
        };
        let access = AccessContext {
            token_id,
            read_namespaces: selected.map_or(self.read_namespaces.as_slice(), std::slice::from_ref),
            write_namespace: selected.map_or(self.write_namespace.as_str(), String::as_str),
            capabilities: Capabilities {
                admin: true,
                maintain: true,
            },
        };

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
                access: &access,
                rpc: &body,
            };
            let out = self.backend.mcp(&call).await?;
            return Ok(Reply::json(200, &out));
        }

        if !is_route(key) {
            return Ok(err_reply(404, &format!("no such route: {key}")));
        }
        let call = Call {
            key,
            access: &access,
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
#[cfg(test)]
mod tests {
    use super::{
        Head, has_removed_scope_header, local_auth_status, parse_target, removed_policy_field,
    };
    use memory_core::js_json::JsonValue;

    #[test]
    fn local_auth_status_reports_actual_exposure_without_hosted_identity() {
        assert_eq!(
            local_auth_status(false).to_json_string(),
            r#"{"mode":"none","exposed":false,"publicUrl":null}"#
        );
        assert_eq!(
            local_auth_status(true).to_json_string(),
            r#"{"mode":"none","exposed":true,"publicUrl":null}"#
        );
    }
    #[test]
    fn rejects_removed_policy_fields_in_query_body_and_mcp_arguments() {
        let empty = JsonValue::Object(Vec::new());
        for name in ["scope", "forceOwner", "force_owner", "owner", "tier"] {
            let url = parse_target(&format!("/v1/write?{name}=x"), "localhost")
                .unwrap_or_else(|| panic!("valid request URL"));
            assert_eq!(removed_policy_field(&url, &empty, false), Some(name));

            let body = JsonValue::Object(vec![(name.to_owned(), JsonValue::Null)]);
            let url = parse_target("/v1/write", "localhost")
                .unwrap_or_else(|| panic!("valid request URL"));
            assert_eq!(removed_policy_field(&url, &body, false), Some(name));
        }

        let args = JsonValue::Object(vec![("owner".to_owned(), JsonValue::Null)]);
        let body = JsonValue::Object(vec![(
            "params".to_owned(),
            JsonValue::Object(vec![("arguments".to_owned(), args)]),
        )]);
        let url = parse_target("/mcp", "localhost").unwrap_or_else(|| panic!("valid request URL"));
        assert_eq!(removed_policy_field(&url, &body, true), Some("owner"));
    }

    #[test]
    fn rejects_removed_scope_header() {
        let head = Head {
            method: "GET".to_owned(),
            target: "/v1/health".to_owned(),
            headers: vec![("x-memory-scope".to_owned(), "personal".to_owned())],
            peer_ip: "127.0.0.1".to_owned(),
        };
        assert!(has_removed_scope_header(&head));
    }
}
