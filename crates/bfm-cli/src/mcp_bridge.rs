use std::collections::HashSet;
use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bfm_core::compat::Env;
use serde_json::{Map, Value};
use tokio::io::{AsyncBufRead, AsyncBufReadExt};

use crate::harness::http_client;
use crate::harness::settings::{HarnessSettings, read_settings};

const PARSE_ERROR: i64 = -32700;
const INTERNAL: i64 = -32603;
const TIMEOUT_MS: u64 = 120_000;

const LEGACY_TOOL_ALIASES: [(&str, &str); 16] = [
    ("count", "memory_list"),
    ("get", "memory_get"),
    ("get_many", "memory_get"),
    ("list", "memory_list"),
    ("search", "memory_search"),
    ("write", "memory_write"),
    ("forget", "memory_forget"),
    ("whats_changed", "memory_list"),
    ("observe", "turn_observe"),
    ("import", "document_import"),
    ("import_status", "document_import"),
    ("recall", "recall_run"),
    ("diagnose_recall", "recall_diagnose"),
    ("probe_status", "recall_diagnose"),
    ("list_namespaces", "namespace_list"),
    ("diagnostics", "system_diagnostics"),
];

pub fn namespace_capable_tools(result: &Value) -> HashSet<String> {
    let Some(Value::Array(tools)) = result.get("tools") else {
        return HashSet::new();
    };
    tools
        .iter()
        .filter(|t| {
            t.get("inputSchema")
                .and_then(|s| s.get("properties"))
                .and_then(|p| p.get("namespace"))
                .is_some()
        })
        .filter_map(|t| t.get("name").and_then(Value::as_str).map(str::to_owned))
        .collect()
}

fn obj_of(v: Option<&Value>) -> Map<String, Value> {
    match v {
        Some(Value::Object(o)) => o.clone(),
        _ => Map::new(),
    }
}

fn strip_prefix(name: &str) -> &str {
    name.strip_prefix("memory.").unwrap_or(name)
}

pub fn with_namespace(rpc: &Value, namespace: &str, capable: &HashSet<String>) -> Value {
    if rpc.get("method").and_then(Value::as_str) != Some("tools/call") || namespace.is_empty() {
        return rpc.clone();
    }
    let params = obj_of(rpc.get("params"));
    let args = obj_of(params.get("arguments"));
    let name = params.get("name");
    let cap_name = match name {
        Some(Value::String(n)) => {
            let bare = strip_prefix(n);
            LEGACY_TOOL_ALIASES
                .iter()
                .find(|(k, _)| *k == bare)
                .map_or(bare, |(_, v)| v)
                .to_owned()
        }
        _ => String::new(),
    };
    let has_ns = matches!(args.get("namespace"), Some(Value::String(_)));
    if has_ns || !capable.contains(&cap_name) {
        return rpc.clone();
    }
    let mut args = args;
    args.insert("namespace".to_owned(), Value::from(namespace));
    let mut params = params;
    params.insert("arguments".to_owned(), Value::Object(args));
    let mut out = obj_of(Some(rpc));
    out.insert("params".to_owned(), Value::Object(params));
    Value::Object(out)
}

struct Bridge<W: Write + Send> {
    settings: HarnessSettings,
    client: reqwest::Client,
    capable: Mutex<Option<HashSet<String>>>,
    out: Mutex<W>,
}

enum Posted {
    Body(Value),
    Failure(String),
}

impl<W: Write + Send> Bridge<W> {
    fn write(&self, msg: &Value) {
        if let Ok(mut o) = self.out.lock() {
            let _ = writeln!(o, "{}", msg);
            let _ = o.flush();
        }
    }

    async fn post(&self, rpc: &Value) -> Posted {
        let target = match self.settings.url.as_deref().map(url::Url::parse) {
            Some(Ok(base)) => base.join("/mcp"),
            _ => return Posted::Failure("Invalid URL".to_owned()),
        };
        let Ok(target) = target else {
            return Posted::Failure("Invalid URL".to_owned());
        };
        let req = self
            .client
            .post(target)
            .timeout(Duration::from_millis(TIMEOUT_MS))
            .header("content-type", "application/json")
            .body(rpc.to_string());
        let res = match req.send().await {
            Ok(r) => r,
            Err(e) if e.is_timeout() => {
                return Posted::Failure("This operation was aborted".to_owned());
            }
            Err(_) => return Posted::Failure("fetch failed".to_owned()),
        };
        if !res.status().is_success() {
            return Posted::Failure(format!("BFM returned {}", res.status().as_u16()));
        }
        let Ok(bytes) = res.bytes().await else {
            return Posted::Failure("terminated".to_owned());
        };
        match serde_json::from_str::<Value>(&String::from_utf8_lossy(&bytes)) {
            Ok(b) => Posted::Body(b),
            Err(e) => Posted::Failure(e.to_string()),
        }
    }

    async fn handle(&self, line: &str) {
        if line.trim().is_empty() {
            return;
        }
        let rpc = match serde_json::from_str::<Value>(line) {
            Ok(v) => v,
            Err(_) => {
                self.write(&rpc_error(Value::Null, PARSE_ERROR, "parse error"));
                return;
            }
        };
        if !matches!(rpc, Value::Object(_)) {
            return;
        }
        let is_notification = rpc.get("id").is_none();
        let needs_probe = rpc.get("method").and_then(Value::as_str) == Some("tools/call")
            && self.capable.lock().is_ok_and(|c| c.is_none());
        if needs_probe {
            let probe = Value::Object(
                vec![
                    ("jsonrpc".to_owned(), Value::from("2.0")),
                    ("id".to_owned(), Value::from("ns")),
                    ("method".to_owned(), Value::from("tools/list")),
                ]
                .into_iter()
                .collect(),
            );
            if let Posted::Body(b) = self.post(&probe).await
                && let Some(r) = b.get("result")
                && let Ok(mut c) = self.capable.lock()
            {
                *c = Some(namespace_capable_tools(r));
            }
        }
        let capable = self.capable.lock().ok().and_then(|c| c.clone());
        let outgoing = match capable {
            None => rpc.clone(),
            Some(c) => with_namespace(&rpc, &self.settings.namespace, &c),
        };
        let posted = self.post(&outgoing).await;
        if is_notification {
            return;
        }
        match posted {
            Posted::Failure(msg) => {
                let id = match rpc.get("id") {
                    Some(Value::Null) | None => Value::Null,
                    Some(v) => v.clone(),
                };
                self.write(&rpc_error(id, INTERNAL, &msg));
            }
            Posted::Body(b) => self.write(&b),
        }
    }
}

fn rpc_error(id: Value, code: i64, msg: &str) -> Value {
    Value::Object(
        vec![
            ("jsonrpc".to_owned(), Value::from("2.0")),
            ("id".to_owned(), id),
            (
                "error".to_owned(),
                Value::Object(
                    vec![
                        ("code".to_owned(), Value::from(code)),
                        ("message".to_owned(), Value::from(msg)),
                    ]
                    .into_iter()
                    .collect(),
                ),
            ),
        ]
        .into_iter()
        .collect(),
    )
}

pub async fn run<R, W>(stdin: R, stdout: W, stderr: &mut dyn Write, env: &Env, home: &str) -> i32
where
    R: AsyncBufRead + Unpin,
    W: Write + Send + 'static,
{
    let settings = read_settings(env, home);
    if settings.url.as_deref().is_none_or(str::is_empty) {
        let _ = writeln!(stderr, "bfm: no harness settings; run `bfm install`");
        return 1;
    }
    let Some(client) = http_client() else {
        let _ = writeln!(stderr, "bfm: the bridge could not start");
        return 1;
    };
    let bridge = Arc::new(Bridge {
        settings,
        client,
        capable: Mutex::new(None),
        out: Mutex::new(stdout),
    });
    let mut lines = stdin.lines();
    let mut pending = Vec::new();
    while let Ok(Some(line)) = lines.next_line().await {
        let b = Arc::clone(&bridge);
        pending.push(tokio::spawn(async move { b.handle(&line).await }));
    }
    for p in pending {
        let _ = p.await;
    }
    0
}
