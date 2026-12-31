use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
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

pub(crate) const ANSWER_WITHIN: Duration = Duration::from_secs(60);
pub(crate) const REPEAT_AFTER: Duration = Duration::from_secs(1);
const UNFINISHED: &str = "mcp batch: the program ended before the save was answered";

#[derive(Clone, Debug, Default)]
pub(crate) struct Calls {
    pub(crate) done: usize,
    pub(crate) saved: bool,
    pub(crate) mute: bool,
    begun: usize,
    open: usize,
    lost: Option<(usize, String)>,
    refused: Option<String>,
    tools: Option<Result<(), String>>,
}

impl Calls {
    pub(crate) fn lost(&self) -> Option<&str> {
        if let Some((_, err)) = &self.lost {
            return Some(err);
        }
        if self.open > 0 {
            return Some(UNFINISHED);
        }
        self.refused.as_deref().filter(|_| !self.saved)
    }

    pub(crate) fn no_tools(&self) -> Option<&str> {
        let err = self.tools.as_ref()?.as_ref().err()?;
        (!self.saved).then_some(err)
    }

    pub(crate) fn never_asked(&self) -> bool {
        self.tools.is_none() && self.done == 0
    }
}

struct Save<'a> {
    mcp: &'a Mcp,
    at: usize,
    out: Result<Option<String>, String>,
}

impl<'a> Save<'a> {
    fn begin(mcp: &'a Mcp) -> Self {
        let mut calls = mcp.lock();
        calls.begun += 1;
        calls.open += 1;
        Self {
            mcp,
            at: calls.begun,
            out: Err(UNFINISHED.to_owned()),
        }
    }
}

impl Drop for Save<'_> {
    fn drop(&mut self) {
        let mut calls = self.mcp.lock();
        calls.open -= 1;
        match &self.out {
            Ok(None) => {
                calls.saved = true;
                calls.lost.take_if(|(at, _)| *at < self.at);
            }
            Ok(Some(why)) => calls.refused = Some(format!("no save went through: {why}")),
            Err(err) => calls.lost = Some((calls.begun, err.clone())),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Mcp {
    pub(crate) http: reqwest::Client,
    pub url: String,
    pub token: Bearer,
    pub(crate) space: Option<String>,
    pub(crate) calls: Arc<Mutex<Calls>>,
    pub(crate) run: String,
}

pub(crate) fn new_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

pub(crate) struct RpcError {
    pub(crate) code: Option<i64>,
    pub(crate) data_code: Option<String>,
    pub(crate) message: String,
}

fn failure(what: &str, err: &RpcError) -> String {
    let status = match err.data_code.as_deref() {
        Some("unavailable" | "warming") => "HTTP 503: ",
        _ => "",
    };
    format!("mcp {what}: {status}{}", err.message)
}

fn is_fatal_rpc_error(err: &RpcError, saved: bool) -> bool {
    if saved && err.data_code.as_deref() == Some("forbidden") {
        return false;
    }
    if err.code == Some(-32000) {
        return true;
    }
    if matches!(
        err.data_code.as_deref(),
        Some(
            "unauthenticated"
                | "forbidden"
                | "rate_limited"
                | "unavailable"
                | "warming"
                | "internal"
        )
    ) {
        return true;
    }
    err.code == Some(-32603) && err.data_code.is_none()
}

impl Mcp {
    pub fn new(server_url: &str, token: Bearer) -> Result<Self, String> {
        let http = reqwest::Client::builder()
            .tls_backend_preconfigured(crate::tls_config())
            .timeout(ANSWER_WITHIN)
            .build()
            .map_err(|e| format!("build mcp http client: {e}"))?;
        Ok(Self {
            http,
            url: format!("{}/mcp", server_url.trim_end_matches('/')),
            token,
            space: None,
            calls: Arc::default(),
            run: new_id(),
        })
    }

    pub(crate) fn fresh(&self) -> Self {
        Self {
            calls: Arc::default(),
            run: new_id(),
            ..self.clone()
        }
    }

    fn lock(&self) -> MutexGuard<'_, Calls> {
        self.calls.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn calls(&self) -> Calls {
        self.lock().clone()
    }

    pub(crate) fn ended(&self, mute: bool) {
        self.lock().mute = mute;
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
        let res = self.send(method, params).await;
        let failed = match &res {
            Ok(Ok(_)) => None,
            Ok(Err(err)) => Some(failure(method, err)),
            Err(err) => Some(err.clone()),
        };
        let mut calls = self.lock();
        match (method, failed) {
            ("tools/list", None) => calls.tools = Some(Ok(())),
            ("tools/list" | "initialize", Some(err)) if calls.tools != Some(Ok(())) => {
                calls.tools = Some(Err(err));
            }
            _ => {}
        }
        drop(calls);
        res
    }

    pub(crate) async fn is_up(&self) -> Result<(), String> {
        self.token.token(None).await?;
        let hello = json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": {"name": "superaligned-worker", "version": env!("CARGO_PKG_VERSION")},
        });
        for (method, params) in [("initialize", hello), ("tools/list", json!({}))] {
            if let Err(err) = self.send(method, params).await? {
                return Err(failure(method, &err));
            }
        }
        Ok(())
    }

    async fn send(&self, method: &str, params: Value) -> Result<Result<Value, RpcError>, String> {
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
            Err(e) => return Err(failure("tools/list", &e)),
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
        let mut save = (name == "batch").then(|| Save::begin(self));
        let out = match &self.space {
            Some(id) => space::call(self, id, name, args).await,
            None => self.call_tool(name, args).await,
        };
        if let Ok((_, true)) = out {
            self.lock().done += 1;
        }
        if let Some(save) = &mut save {
            save.out = match &out {
                Ok((_, true)) => Ok(None),
                Ok((why, false)) => Ok(Some(why.clone())),
                Err(err) => Err(err.clone()),
            };
        }
        out
    }

    pub(crate) async fn call_tool(
        &self,
        name: &str,
        mut args: Value,
    ) -> Result<(String, bool), String> {
        if !TOOLS.contains(&name) {
            return Ok((format!("error: {name} is not available"), false));
        }
        let is_save = name == "batch";
        let key = &args["idempotency_key"];
        if is_save && args.is_object() && (key.is_null() || key.is_string()) {
            args["idempotency_key"] = match key.as_str().map(str::trim) {
                Some(own) if !own.is_empty() => format!("{}-{own}", self.run),
                _ => new_id(),
            }
            .into();
        }
        let params = json!({"name": name, "arguments": args});
        let mut res = self.rpc("tools/call", params.clone()).await;
        if is_save
            && let Err(err) = &res
            && !err.starts_with("mcp tools/call: HTTP 4")
        {
            tokio::time::sleep(REPEAT_AFTER).await;
            res = self.rpc("tools/call", params).await;
        }
        let res = match res? {
            Ok(r) => r,
            Err(e) if is_fatal_rpc_error(&e, self.calls().saved) => {
                return Err(failure(name, &e));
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
pub(crate) mod tests {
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

    pub(crate) async fn answering() -> String {
        let answer = async |Json(req): Json<Value>| {
            let error = |code: i64, kind: &str, text: &str| {
                let err = json!({"code": code, "message": text, "data": {"code": kind}});
                (
                    StatusCode::OK,
                    Json(json!({"jsonrpc": "2.0", "id": req["id"], "error": err})),
                )
            };
            match req["params"]["arguments"]["answer"]
                .as_str()
                .unwrap_or_default()
            {
                "down" => (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({"error": "down"})),
                ),
                "odd" => (StatusCode::OK, Json(json!("hello"))),
                "restarting" => error(-32603, "unavailable", "the store is restarting"),
                "warming" => error(-32603, "warming", "the store starts"),
                "wrong" => error(-32602, "invalid_request", "operations[0]: unknown type"),
                "closed" => error(-32001, "forbidden", "lifecycle scope required"),
                late => {
                    if late == "late" {
                        tokio::time::sleep(Duration::from_millis(300)).await;
                    }
                    let is_error = late == "refused";
                    let res =
                        json!({"content": [{"type": "text", "text": "x"}], "isError": is_error});
                    (
                        StatusCode::OK,
                        Json(json!({"jsonrpc": "2.0", "id": req["id"], "result": res})),
                    )
                }
            }
        };
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("bind: {e}"));
        let addr = listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
        tokio::spawn(async move {
            let _ = axum::serve(listener, Router::new().route("/mcp", post(answer))).await;
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn a_save_is_lost_only_when_the_server_did_not_take_it_and_no_later_one_went_through() {
        let url = answering().await;
        for (answers, lost) in [
            (vec![], None),
            (vec!["ok"], None),
            (vec!["wrong"], Some("unknown type")),
            (vec!["refused"], Some("no save")),
            (vec!["refused", "wrong"], Some("unknown type")),
            (vec!["ok", "wrong"], None),
            (vec!["wrong", "ok"], None),
            (vec!["ok", "closed"], None),
            (vec!["down", "ok"], None),
            (vec!["restarting", "wrong", "ok"], None),
            (vec!["down"], Some("HTTP 503")),
            (
                vec!["ok", "restarting"],
                Some("HTTP 503: the store is restarting"),
            ),
            (vec!["ok", "warming"], Some("starts")),
            (vec!["restarting", "wrong"], Some("restarting")),
            (vec!["closed"], Some("lifecycle scope")),
        ] {
            let mcp = Mcp::new(&url, Bearer::None).unwrap_or_else(|e| panic!("{e}"));
            for answer in &answers {
                let _ = mcp.call_checked("batch", json!({"answer": answer})).await;
            }
            let _ = mcp.call_checked("search", json!({"answer": "down"})).await;
            let calls = mcp.calls();
            assert_eq!(calls.saved, answers.contains(&"ok"), "{answers:?}");
            assert_eq!(calls.lost().is_some(), lost.is_some(), "{answers:?}");
            let err = calls.lost().unwrap_or_default();
            assert!(err.contains(lost.unwrap_or_default()), "{answers:?}: {err}");
        }
    }

    async fn cutting(answers: Vec<Option<&'static str>>) -> (String, Arc<Mutex<Vec<Value>>>) {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("bind: {e}"));
        let addr = listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let asked = Arc::clone(&seen);
        tokio::spawn(async move {
            for answer in answers {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                let mut buf = Vec::new();
                while let Ok(n) = stream.read_buf(&mut buf).await {
                    let text = String::from_utf8_lossy(&buf).into_owned();
                    let body = text.split_once("\r\n\r\n").map_or("", |(_, body)| body);
                    if let Ok(req) = serde_json::from_str::<Value>(body) {
                        let mut seen = asked.lock().unwrap_or_else(PoisonError::into_inner);
                        seen.push(req["params"]["arguments"].clone());
                        break;
                    }
                    if n == 0 {
                        break;
                    }
                }
                if let Some(answer) = answer {
                    let _ = stream.write_all(answer.as_bytes()).await;
                }
            }
        });
        (format!("http://{addr}"), seen)
    }

    #[tokio::test]
    async fn a_save_without_an_answer_is_sent_once_more_with_the_same_key() {
        const SAVED: &str = "HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-length: 48\r\n\r\n{\"id\":1,\"result\":{\"content\":[{\"text\":\"saved\"}]}}";
        const HALF: &str = "HTTP/1.1 200 OK\r\ncontent-length: 49\r\n\r\n{\"id\":1,\"res";
        const LATE: &str =
            "HTTP/1.1 504 Gateway Timeout\r\nconnection: close\r\ncontent-length: 0\r\n\r\n";
        const NO: &str = "HTTP/1.1 403 Forbidden\r\nconnection: close\r\ncontent-length: 0\r\n\r\n";
        for (answers, asks, saved) in [
            (vec![None, Some(SAVED)], 2, true),
            (vec![Some(HALF), Some(SAVED)], 2, true),
            (vec![Some(LATE), Some(SAVED)], 2, true),
            (vec![None, None, Some(SAVED)], 2, false),
            (vec![Some(NO), Some(SAVED)], 1, false),
        ] {
            for own in [None, Some(""), Some(" "), Some("mine")] {
                let (url, seen) = cutting(answers.clone()).await;
                let mcp = Mcp::new(&url, Bearer::None).unwrap_or_else(|e| panic!("{e}"));
                let mut args = json!({"operations": [1]});
                if let Some(own) = own {
                    args["idempotency_key"] = own.into();
                }
                let res = mcp.call_checked("batch", args).await;
                assert_eq!(res.is_ok(), saved, "{answers:?}: {res:?}");
                assert_eq!(mcp.calls().lost().is_none(), saved, "{answers:?}");
                let seen = seen.lock().unwrap_or_else(PoisonError::into_inner);
                assert_eq!(seen.len(), asks, "{answers:?}");
                assert!(seen.iter().all(|args| *args == seen[0]), "{seen:?}");
                let key = seen[0]["idempotency_key"].as_str().unwrap_or_default();
                let want = if own == Some("mine") { 37 } else { 32 };
                assert_eq!(key.len(), want, "{key}");
                assert_eq!(key.ends_with("-mine"), want == 37, "{key}");
            }
        }
    }

    #[tokio::test]
    async fn every_save_has_a_key_of_its_own_and_a_read_has_none_and_is_not_repeated() {
        let (url, seen) = cutting(vec![None; 5]).await;
        let mcp = Mcp::new(&url, Bearer::None).unwrap_or_else(|e| panic!("{e}"));
        for name in ["search", "batch", "batch"] {
            let args = json!({"operations": []});
            assert!(mcp.call_checked(name, args).await.is_err());
        }
        let seen = seen.lock().unwrap_or_else(PoisonError::into_inner);
        let keys: Vec<_> = seen.iter().map(|args| &args["idempotency_key"]).collect();
        assert_eq!(keys.len(), 5);
        assert!(keys[0].is_null() && !keys[1].is_null());
        assert_ne!(keys[1], keys[3]);
    }

    #[tokio::test]
    async fn a_key_that_the_model_gave_counts_only_in_its_own_run() {
        let (url, seen) = cutting(vec![None; 6]).await;
        let mcp = Mcp::new(&url, Bearer::None).unwrap_or_else(|e| panic!("{e}"));
        let one = mcp.fresh();
        for run in [&one, &one.clone(), &mcp.fresh()] {
            let args = json!({"operations": [], "idempotency_key": "save-1"});
            assert!(run.call_checked("batch", args).await.is_err());
        }
        let seen = seen.lock().unwrap_or_else(PoisonError::into_inner);
        let keys: Vec<_> = seen.iter().map(|args| &args["idempotency_key"]).collect();
        assert_eq!(keys.len(), 6);
        assert!(keys[..4].iter().all(|key| *key == keys[0]));
        assert!(keys[4] == keys[5] && keys[4] != keys[0]);
    }

    #[tokio::test]
    async fn a_save_that_ran_beside_a_lost_one_or_was_given_up_does_not_hide_the_loss() {
        let url = answering().await;
        let mcp = Mcp::new(&url, Bearer::None).unwrap_or_else(|e| panic!("{e}"));
        let batch = |answer: &str| mcp.call_checked("batch", json!({"answer": answer}));
        let (slow, down) = tokio::join!(batch("late"), batch("down"));
        assert!(slow.is_ok() && down.is_err());
        assert!(mcp.calls().saved && mcp.calls().lost().is_some());
        let _ = batch("ok").await;
        assert!(mcp.calls().lost().is_none());

        for (one, two) in [("late", "wrong"), ("ok", "refused")] {
            let mcp = Mcp::new(&url, Bearer::None).unwrap_or_else(|e| panic!("{e}"));
            let batch = |answer: &str| mcp.call_checked("batch", json!({"answer": answer}));
            let _ = tokio::join!(batch(one), batch(two));
            assert!(mcp.calls().lost().is_none(), "{one} {two}");
        }

        let mut late = Box::pin(batch("late"));
        assert!(
            tokio::time::timeout(Duration::from_millis(50), &mut late)
                .await
                .is_err()
        );
        assert_eq!(mcp.calls().lost(), Some(UNFINISHED));
        drop(late);
        assert_eq!(mcp.calls().lost(), Some(UNFINISHED));
        let _ = batch("ok").await;
        assert!(mcp.calls().lost().is_none());
    }
}
