use std::collections::HashSet;
use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use memory_core::js_json::JsonValue;
use memory_service::env_compat::Env;
use tokio::io::{AsyncBufRead, AsyncBufReadExt};

use crate::harness::credential::{AccessRequest, AccessResolution, resolve_access};
use crate::harness::http_client;
use crate::harness::settings::{HarnessSettings, read_settings, settings_path};

const PARSE_ERROR: i64 = -32700;
const INTERNAL: i64 = -32603;
const TIMEOUT_MS: u64 = 120_000;

const LEGACY_TOOL_ALIASES: [(&str, &str); 18] = [
    ("count", "memory_count"),
    ("get", "memory_get"),
    ("get_many", "memory_get_many"),
    ("list", "memory_list"),
    ("search", "memory_search"),
    ("write", "memory_write"),
    ("forget", "memory_forget"),
    ("whats_changed", "memory_changes"),
    ("observe", "turn_observe"),
    ("import", "document_import"),
    ("import_status", "document_import_status"),
    ("recall", "recall_run"),
    ("diagnose_recall", "recall_diagnose"),
    ("probe_status", "recall_probe_status"),
    ("list_namespaces", "namespace_list"),
    ("health", "system_health"),
    ("maintain", "system_maintain"),
    ("diagnostics", "system_diagnostics"),
];

pub fn namespace_capable_tools(result: &JsonValue) -> HashSet<String> {
    let Some(JsonValue::Array(tools)) = result.get("tools") else {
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
        .filter_map(|t| t.get("name").and_then(JsonValue::as_str).map(str::to_owned))
        .collect()
}

fn set(o: &mut Vec<(String, JsonValue)>, k: &str, v: JsonValue) {
    match o.iter_mut().find(|(key, _)| key == k) {
        Some(slot) => slot.1 = v,
        None => o.push((k.to_owned(), v)),
    }
}

fn obj_of(v: Option<&JsonValue>) -> Vec<(String, JsonValue)> {
    match v {
        Some(JsonValue::Object(o)) => o.clone(),
        _ => Vec::new(),
    }
}

fn strip_prefix(name: &str) -> &str {
    name.strip_prefix("memory.").unwrap_or(name)
}

pub fn with_namespace(rpc: &JsonValue, namespace: &str, capable: &HashSet<String>) -> JsonValue {
    if rpc.get("method").and_then(JsonValue::as_str) != Some("tools/call") || namespace.is_empty() {
        return rpc.clone();
    }
    let params = obj_of(rpc.get("params"));
    let args = obj_of(
        params
            .iter()
            .find(|(k, _)| k == "arguments")
            .map(|(_, v)| v),
    );
    let name = params.iter().find(|(k, _)| k == "name").map(|(_, v)| v);
    let cap_name = match name {
        Some(JsonValue::String(n)) => {
            let bare = strip_prefix(n);
            LEGACY_TOOL_ALIASES
                .iter()
                .find(|(k, _)| *k == bare)
                .map_or(bare, |(_, v)| v)
                .to_owned()
        }
        _ => String::new(),
    };
    let has_ns = matches!(
        args.iter().find(|(k, _)| k == "namespace"),
        Some((_, JsonValue::String(_)))
    );
    if has_ns || !capable.contains(&cap_name) {
        return rpc.clone();
    }
    let mut args = args;
    set(&mut args, "namespace", JsonValue::from(namespace));
    let mut params = params;
    set(&mut params, "arguments", JsonValue::Object(args));
    let mut out = obj_of(Some(rpc));
    set(&mut out, "params", JsonValue::Object(params));
    JsonValue::Object(out)
}

struct Bridge<W: Write + Send> {
    settings: HarnessSettings,
    auth: Option<String>,
    client: reqwest::Client,
    capable: Mutex<Option<HashSet<String>>>,
    out: Mutex<W>,
}

enum Posted {
    Body(JsonValue),
    Failure(String),
}

impl<W: Write + Send> Bridge<W> {
    fn write(&self, msg: &JsonValue) {
        if let Ok(mut o) = self.out.lock() {
            let _ = writeln!(o, "{}", msg.to_json_string());
            let _ = o.flush();
        }
    }

    async fn post(&self, rpc: &JsonValue) -> Posted {
        let target = match self.settings.url.as_deref().map(url::Url::parse) {
            Some(Ok(base)) => base.join("/mcp"),
            _ => return Posted::Failure("Invalid URL".to_owned()),
        };
        let Ok(target) = target else {
            return Posted::Failure("Invalid URL".to_owned());
        };
        let mut req = self
            .client
            .post(target)
            .timeout(Duration::from_millis(TIMEOUT_MS))
            .header("content-type", "application/json")
            .body(rpc.to_json_string());
        if let Some(a) = &self.auth {
            req = req.header("authorization", a);
        }
        let res = match req.send().await {
            Ok(r) => r,
            Err(e) if e.is_timeout() => {
                return Posted::Failure("This operation was aborted".to_owned());
            }
            Err(_) => return Posted::Failure("fetch failed".to_owned()),
        };
        if !res.status().is_success() {
            return Posted::Failure(format!("memory returned {}", res.status().as_u16()));
        }
        let Ok(bytes) = res.bytes().await else {
            return Posted::Failure("terminated".to_owned());
        };
        match JsonValue::from_json_str(&String::from_utf8_lossy(&bytes)) {
            Ok(b) => Posted::Body(b),
            Err(e) => Posted::Failure(e.to_string()),
        }
    }

    async fn handle(&self, line: &str) {
        if line.trim().is_empty() {
            return;
        }
        let rpc = match JsonValue::from_json_str(line) {
            Ok(v) => v,
            Err(_) => {
                self.write(&rpc_error(JsonValue::Null, PARSE_ERROR, "parse error"));
                return;
            }
        };
        if !matches!(rpc, JsonValue::Object(_)) {
            return;
        }
        let is_notification = rpc.get("id").is_none();
        let needs_probe = rpc.get("method").and_then(JsonValue::as_str) == Some("tools/call")
            && self.capable.lock().is_ok_and(|c| c.is_none());
        if needs_probe {
            let probe = JsonValue::Object(vec![
                ("jsonrpc".to_owned(), JsonValue::from("2.0")),
                ("id".to_owned(), JsonValue::from("ns")),
                ("method".to_owned(), JsonValue::from("tools/list")),
            ]);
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
                    Some(JsonValue::Null) | None => JsonValue::Null,
                    Some(v) => v.clone(),
                };
                self.write(&rpc_error(id, INTERNAL, &msg));
            }
            Posted::Body(b) => self.write(&b),
        }
    }
}

fn rpc_error(id: JsonValue, code: i64, msg: &str) -> JsonValue {
    JsonValue::Object(vec![
        ("jsonrpc".to_owned(), JsonValue::from("2.0")),
        ("id".to_owned(), id),
        (
            "error".to_owned(),
            JsonValue::Object(vec![
                ("code".to_owned(), JsonValue::from(code)),
                ("message".to_owned(), JsonValue::from(msg)),
            ]),
        ),
    ])
}

pub async fn run<R, W>(stdin: R, stdout: W, stderr: &mut dyn Write, env: &Env, home: &str) -> i32
where
    R: AsyncBufRead + Unpin,
    W: Write + Send + 'static,
{
    let settings = read_settings(env, home);
    if settings.url.as_deref().is_none_or(str::is_empty) {
        let _ = writeln!(stderr, "memory: no harness settings; run `memory install`");
        return 1;
    }
    let access = resolve_access(&AccessRequest {
        url: settings.url.clone().unwrap_or_default(),
        client_id: settings.client_id.clone(),
        legacy_token: settings.token.clone(),
        settings_file: settings_path(env, home),
        timeout_ms: Some(settings.timeout_ms),
        now_ms: None,
    })
    .await;
    let auth = match access {
        AccessResolution::Refused { message, .. } => {
            let _ = writeln!(stderr, "memory: {message}");
            return 1;
        }
        AccessResolution::Token(t) => Some(format!("Bearer {t}")),
        AccessResolution::None => None,
    };
    let Some(client) = http_client() else {
        let _ = writeln!(stderr, "memory: the bridge could not start");
        return 1;
    };
    let bridge = Arc::new(Bridge {
        settings,
        auth,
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
