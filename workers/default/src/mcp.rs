use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use aclp_hooks::cloud::Bearer;
use serde_json::{Value, json};

use crate::space;

pub const SERVER: &str = "superaligned";

pub const SCHEMA_TOOLS: [&str; 2] = ["schema_get", "ontology_get"];

pub const REQUIRED_TOOLS: [&[&str]; 6] = [
    &SCHEMA_TOOLS,
    &["search"],
    &["list"],
    &["get"],
    &["neighbors"],
    &["batch"],
];

pub const TOOLS: [&str; 9] = [
    "schema_get",
    "ontology_get",
    "search",
    "list",
    "get",
    "neighbors",
    "batch",
    "playbook_report",
    "emit_event",
];

#[derive(Clone, Debug, Default)]
pub(crate) struct Calls {
    pub(crate) done: usize,
    pub(crate) saved: bool,
    pub(crate) lost: Option<String>,
    pub(crate) mute: bool,
}

#[derive(Clone, Debug)]
pub struct Mcp {
    pub(crate) http: reqwest::Client,
    pub url: String,
    pub token: Bearer,
    pub(crate) space: Option<String>,
    pub(crate) calls: Arc<Mutex<Calls>>,
}

pub(crate) struct RpcError {
    pub(crate) code: Option<i64>,
    pub(crate) data_code: Option<String>,
    pub(crate) message: String,
}

fn is_fatal_rpc_error(err: &RpcError) -> bool {
    if err.code == Some(-32000) {
        return true;
    }
    if matches!(
        err.data_code.as_deref(),
        Some("unauthenticated" | "forbidden" | "rate_limited" | "unavailable" | "internal")
    ) {
        return true;
    }
    err.code == Some(-32603) && err.data_code.is_none()
}

impl Mcp {
    pub fn new(server_url: &str, token: Bearer) -> Result<Self, String> {
        let http = reqwest::Client::builder()
            .tls_backend_preconfigured(crate::tls_config())
            .timeout(Duration::from_secs(60))
            .build()
            .map_err(|e| format!("build mcp http client: {e}"))?;
        Ok(Self {
            http,
            url: format!("{}/mcp", server_url.trim_end_matches('/')),
            token,
            space: None,
            calls: Arc::default(),
        })
    }

    pub(crate) fn fresh(&self) -> Self {
        Self {
            calls: Arc::default(),
            ..self.clone()
        }
    }

    pub(crate) fn calls(&self) -> Calls {
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn add_done(&self, n: usize) {
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .done += n;
    }

    pub(crate) fn ended(&self, mute: bool) {
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .mute = mute;
    }

    fn count(&self, name: &str, out: &Result<(String, bool), String>) {
        let mut calls = self.calls.lock().unwrap_or_else(PoisonError::into_inner);
        let save = name == "batch";
        match out {
            Ok((_, true)) => {
                calls.done += 1;
                if save {
                    calls.saved = true;
                    calls.lost = None;
                }
            }
            Err(e) if save => calls.lost = Some(e.clone()),
            _ => {}
        }
    }

    #[must_use]
    pub fn in_space(&self, id: &str) -> Self {
        Self {
            space: Some(id.to_owned()),
            ..self.clone()
        }
    }

    pub(crate) fn offers(&self, tool: &Value) -> bool {
        tool["name"]
            .as_str()
            .is_some_and(|n| TOOLS.contains(&n) && (self.space.is_none() || space::offers(n)))
    }

    pub(crate) async fn rpc(
        &self,
        method: &str,
        params: Value,
    ) -> Result<Result<Value, RpcError>, String> {
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        let req = self.http.post(&self.url).json(&body);
        let sent = self.token.send(req).await;
        let token = self.token.stored();
        let res = sent.map_err(|e| {
            let safe = crate::agent::redact_secrets(&e, token.as_deref());
            format!("mcp {method}: {safe}")
        })?;
        let status = res.status();
        let text = res.text().await.unwrap_or_default();
        let safe_text = crate::agent::redact_secrets(&text, token.as_deref());
        let doc = serde_json::from_str::<Value>(&text).ok();
        if !status.is_success() {
            let detail = doc
                .as_ref()
                .and_then(|d| d.pointer("/error/message").and_then(Value::as_str))
                .map(|m| crate::agent::redact_secrets(m, token.as_deref()))
                .unwrap_or_else(|| crate::hook::truncate_chars(&safe_text, 400));
            return Err(format!("mcp {method}: HTTP {status}: {detail}"));
        }
        let doc = doc.ok_or_else(|| {
            format!(
                "mcp {method}: HTTP {status}: {}",
                crate::hook::truncate_chars(&safe_text, 400)
            )
        })?;
        if let Some(r) = doc.get("result") {
            return Ok(Ok(r.clone()));
        }
        if let Some(err_obj) = doc.get("error")
            && let Some(Value::String(m)) = err_obj.get("message")
        {
            let code = err_obj.get("code").and_then(Value::as_i64);
            let data_code = err_obj
                .pointer("/data/code")
                .and_then(Value::as_str)
                .or_else(|| err_obj.get("code").and_then(Value::as_str))
                .map(str::to_owned);
            let message = crate::agent::redact_secrets(m, token.as_deref());
            return Ok(Err(RpcError {
                code,
                data_code,
                message,
            }));
        }
        Err(format!(
            "mcp {method}: HTTP {status}: {}",
            crate::hook::truncate_chars(&safe_text, 400)
        ))
    }

    pub async fn tools_for(&self, graph: &str) -> Result<Vec<Value>, String> {
        let res = match self.rpc("tools/list", json!({"graph": graph})).await? {
            Ok(r) => r,
            Err(e) => return Err(format!("mcp tools/list: {}", e.message)),
        };
        Ok(res
            .get("tools")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|t| self.offers(t))
            .cloned()
            .collect())
    }

    pub(crate) async fn call_checked(
        &self,
        name: &str,
        args: Value,
    ) -> Result<(String, bool), String> {
        let out = match &self.space {
            Some(id) => space::call(self, id, name, args).await,
            None => self.call_tool(name, args).await,
        };
        self.count(name, &out);
        out
    }

    pub(crate) async fn call_tool(
        &self,
        name: &str,
        args: Value,
    ) -> Result<(String, bool), String> {
        if !TOOLS.contains(&name) {
            return Ok((format!("error: {name} is not available"), false));
        }
        let params = json!({"name": name, "arguments": args});
        let res = match self.rpc("tools/call", params).await? {
            Ok(r) => r,
            Err(e) if is_fatal_rpc_error(&e) => {
                return Err(format!("mcp {name}: {}", e.message));
            }
            Err(e) => return Ok((format!("error: {}", e.message), false)),
        };
        let text = res
            .pointer("/content/0/text")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if res["isError"] == true {
            Ok((format!("error: {text}"), false))
        } else {
            Ok((text.to_owned(), true))
        }
    }

    pub async fn call(&self, name: &str, args: Value) -> Result<String, String> {
        self.call_checked(name, args).await.map(|(out, _)| out)
    }

    pub async fn fetch_ontology(&self, graph: &str) -> Result<Value, String> {
        let base = self.url.strip_suffix("/mcp").unwrap_or(&self.url);
        let url = format!("{base}/v1/graphs/{graph}/ontology");
        let req = self.http.get(&url).timeout(Duration::from_secs(5));
        let sent = self.token.send(req).await;
        let token = self.token.stored();
        let res = sent.map_err(|e| {
            let safe = crate::agent::redact_secrets(&e, token.as_deref());
            format!("fetch schema {graph}: {safe}")
        })?;
        let status = res.status();
        if !status.is_success() {
            return Err(format!("fetch schema {graph}: HTTP {status}"));
        }
        res.json::<Value>().await.map_err(|e| {
            let safe = crate::agent::redact_secrets(&e.to_string(), token.as_deref());
            format!("decode schema {graph}: {safe}")
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    use axum::extract::State;
    use axum::http::StatusCode;
    use axum::routing::post;
    use axum::{Json, Router};
    use tokio::net::TcpListener;

    use super::*;

    type ReplyQueue = Arc<Mutex<VecDeque<(StatusCode, Value)>>>;

    async fn mock_mcp(replies: Vec<(StatusCode, Value)>) -> String {
        let queue: ReplyQueue = Arc::new(Mutex::new(VecDeque::from(replies)));
        let router = Router::new()
            .route(
                "/mcp",
                post(
                    |State(q): State<ReplyQueue>, Json(_req): Json<Value>| async move {
                        let next = q.lock().ok().and_then(|mut g| g.pop_front());
                        let (status, body) = next.unwrap_or_else(|| {
                            (
                                StatusCode::INTERNAL_SERVER_ERROR,
                                json!({"error": {"message": "exhausted"}}),
                            )
                        });
                        (status, Json(body))
                    },
                ),
            )
            .with_state(queue);
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("bind: {e}"));
        let addr = listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn mcp_call_propagates_http_and_fatal_rpc_errors_and_redacts_token() {
        let secret = "sa_tok_secret_98765";
        let url = mock_mcp(vec![
            (
                StatusCode::UNAUTHORIZED,
                json!({"error": {"code": "unauthenticated", "message": format!("bad token {secret}")}}),
            ),
            (
                StatusCode::FORBIDDEN,
                json!({"error": {"code": "forbidden", "message": "scope denied"}}),
            ),
            (
                StatusCode::SERVICE_UNAVAILABLE,
                json!({"error": {"code": "unavailable", "message": "db restarting"}}),
            ),
            (
                StatusCode::OK,
                json!({"jsonrpc": "2.0", "id": 1, "error": {"code": -32000, "message": "write denied", "data": {"code": "forbidden"}}}),
            ),
            (
                StatusCode::OK,
                json!({"jsonrpc": "2.0", "id": 1, "error": {"code": -32603, "message": "rate limited", "data": {"code": "rate_limited"}}}),
            ),
            (
                StatusCode::OK,
                json!({"jsonrpc": "2.0", "id": 1, "error": {"code": -32603, "message": "internal panic", "data": {"code": "internal"}}}),
            ),
            (
                StatusCode::OK,
                json!({"jsonrpc": "2.0", "id": 1, "error": {"code": -32603, "message": "backend down", "data": {"code": "unavailable"}}}),
            ),
            (
                StatusCode::OK,
                json!({"jsonrpc": "2.0", "id": 1, "error": {"code": -32602, "message": "missing query", "data": {"code": "invalid_request"}}}),
            ),
            (
                StatusCode::OK,
                json!({"jsonrpc": "2.0", "id": 1, "error": {"code": -32603, "message": "node missing", "data": {"code": "not_found"}}}),
            ),
        ])
        .await;

        let mcp = Mcp::new(&url, Bearer::Key(secret.to_owned())).unwrap_or_else(|e| panic!("{e}"));

        let err_401 = mcp
            .call("schema_get", json!({"graph": "default"}))
            .await
            .err()
            .unwrap_or_else(|| panic!("expected 401 Err"));
        assert!(err_401.contains("401"), "{err_401}");
        assert!(!err_401.contains(secret), "{err_401}");
        assert!(err_401.contains("***"), "{err_401}");

        for expected in [
            "403",
            "503",
            "write denied",
            "rate limited",
            "internal panic",
            "backend down",
        ] {
            let err = mcp
                .call("batch", json!({"graph": "default", "operations": []}))
                .await
                .err()
                .unwrap_or_else(|| panic!("expected Err containing {expected}"));
            assert!(err.contains(expected), "expected {expected} in {err}");
        }

        let invalid = mcp
            .call_checked("search", json!({"graph": "default"}))
            .await
            .unwrap_or_else(|e| panic!("expected Ok tool error text: {e}"));
        assert_eq!(invalid, ("error: missing query".to_owned(), false));

        let not_found = mcp
            .call_checked("get", json!({"graph": "default", "id": "missing"}))
            .await
            .unwrap_or_else(|e| panic!("expected Ok tool error text: {e}"));
        assert_eq!(not_found, ("error: node missing".to_owned(), false));
    }
}
