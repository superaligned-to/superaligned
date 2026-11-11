use std::io::Read as _;
use std::time::Duration;

use memory_core::js_json::JsonValue;
use memory_service::config::Config;
use serde_json::{Value, json};

use crate::args::{last_of, parse_long};
use crate::http::{client, failure_text};
use crate::result::CommandResult;

const FLAGS: [&str; 8] = [
    "--namespace",
    "--source",
    "--kind",
    "--file",
    "--url",
    "--token",
    "--batch",
    "--config",
];

const BARE: [&str; 1] = ["--stream"];
const RETRIES: usize = 5;
const TIMEOUT: Duration = Duration::from_secs(600);

pub const INGEST_USAGE: &str = "usage: memory ingest [--file <path>]... [--source <label>] [--kind turn|document|fact|event] [--namespace <ns>] [--batch <n>] [--stream] [--url <base>] [--token <t>]  (reads JSON or NDJSON from stdin when no file is given)";

fn bad(msg: impl Into<String>) -> CommandResult {
    CommandResult::fail(vec![msg.into(), INGEST_USAGE.to_owned()])
}

fn items_of(text: &str) -> Result<Vec<Value>, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    if let Ok(whole) = serde_json::from_str::<Value>(trimmed) {
        return Ok(match whole {
            Value::Array(list) => list,
            Value::Object(map) if matches!(map.get("items"), Some(Value::Array(_))) => {
                match map.get("items").cloned() {
                    Some(Value::Array(list)) => list,
                    _ => Vec::new(),
                }
            }
            other => vec![other],
        });
    }
    trimmed
        .lines()
        .filter(|l| !l.trim().is_empty())
        .enumerate()
        .map(|(i, l)| serde_json::from_str::<Value>(l).map_err(|e| format!("line {}: {e}", i + 1)))
        .collect()
}

fn with_defaults(mut item: Value, source: Option<&str>, kind: Option<&str>) -> Value {
    if let Value::Object(map) = &mut item {
        if let Some(s) = source {
            map.entry("source").or_insert_with(|| json!(s));
        }
        if let Some(k) = kind {
            map.entry("kind").or_insert_with(|| json!(k));
        }
    }
    item
}

fn base_of(cfg: &Config, given: Option<&str>) -> String {
    given.map_or_else(
        || {
            let host = match cfg.listen_address.as_str() {
                "0.0.0.0" | "::" | "" => "127.0.0.1",
                other => other,
            };
            format!("http://{host}:{}", cfg.listen_port)
        },
        |u| u.trim_end_matches('/').to_owned(),
    )
}

fn read_input(files: &[&str]) -> Result<String, String> {
    if files.is_empty() {
        let mut text = String::new();
        std::io::stdin()
            .read_to_string(&mut text)
            .map_err(|e| format!("stdin: {e}"))?;
        return Ok(text);
    }
    let mut out = String::new();
    for f in files {
        let text = std::fs::read_to_string(f).map_err(|e| format!("{f}: {e}"))?;
        out.push_str(&text);
        if !text.ends_with('\n') {
            out.push('\n');
        }
    }
    Ok(out)
}

fn query_of(ns: Option<&str>) -> String {
    ns.map_or_else(String::new, |n| {
        format!(
            "?namespace={}",
            form_urlencoded::byte_serialize(n.as_bytes()).collect::<String>()
        )
    })
}

async fn post_batches(
    base: &str,
    ns: Option<&str>,
    token: Option<&str>,
    batch: usize,
    items: Vec<Value>,
) -> CommandResult {
    let http = match client() {
        Ok(c) => c,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let url = format!("{base}/v1/ingest{}", query_of(ns));
    let mut out = Vec::new();
    let mut rejected = 0usize;
    let mut offset = 0usize;
    for chunk in items.chunks(batch) {
        let mut attempt = 0;
        let body = json!({ "items": chunk }).to_string();
        let answer = loop {
            let mut req = http
                .post(&url)
                .header("content-type", "application/json")
                .timeout(TIMEOUT)
                .body(body.clone());
            if let Some(t) = token {
                req = req.bearer_auth(t);
            }
            let res = match req.send().await {
                Ok(r) => r,
                Err(e) => return CommandResult::fail(vec![failure_text(&e)]),
            };
            let status = res.status().as_u16();
            let wait = res
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse::<u64>().ok());
            let text = res.text().await.unwrap_or_default();
            if status == 429 && attempt < RETRIES {
                attempt += 1;
                tokio::time::sleep(Duration::from_secs(wait.unwrap_or(30))).await;
                continue;
            }
            break (status, text);
        };
        let (status, text) = answer;
        let Ok(doc) = JsonValue::from_json_str(&text) else {
            return CommandResult::fail(vec![format!("HTTP {status}: {text}")]);
        };
        let Some(JsonValue::Array(results)) = doc.get("results") else {
            return CommandResult::fail(vec![format!("HTTP {status}: {text}")]);
        };
        for r in results {
            let idx = r.get("index").and_then(JsonValue::as_f64).unwrap_or(0.0) as usize;
            let mut line = r.to_json_string();
            if let Some(rest) = line.strip_prefix('{') {
                line = format!("{{\"item\":{},{rest}", offset + idx);
            }
            if r.get("status").and_then(JsonValue::as_str) == Some("rejected") {
                rejected += 1;
            }
            out.push(line);
        }
        offset += chunk.len();
    }
    if rejected > 0 {
        let mut err = out;
        err.push(format!("{rejected} item(s) rejected"));
        return CommandResult::fail(err);
    }
    CommandResult::ok(out)
}

async fn post_stream(
    base: &str,
    ns: Option<&str>,
    token: Option<&str>,
    items: Vec<Value>,
) -> CommandResult {
    let http = match client() {
        Ok(c) => c,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let url = format!("{base}/v1/ingest/stream{}", query_of(ns));
    let mut body = String::new();
    for item in &items {
        body.push_str(&item.to_string());
        body.push('\n');
    }
    let mut req = http
        .post(&url)
        .header("content-type", "application/x-ndjson")
        .timeout(TIMEOUT)
        .body(body);
    if let Some(t) = token {
        req = req.bearer_auth(t);
    }
    let mut res = match req.send().await {
        Ok(r) => r,
        Err(e) => return CommandResult::fail(vec![failure_text(&e)]),
    };
    let status = res.status().as_u16();
    let mut text = String::new();
    while let Ok(Some(chunk)) = res.chunk().await {
        text.push_str(&String::from_utf8_lossy(&chunk));
    }
    let lines: Vec<String> = text.lines().map(str::to_owned).collect();
    if status != 200 {
        return CommandResult::fail(vec![format!("HTTP {status}: {text}")]);
    }
    let bad_line = lines.iter().any(|l| {
        JsonValue::from_json_str(l).is_ok_and(|v| {
            matches!(
                v.get("status").and_then(JsonValue::as_str),
                Some("rejected" | "retry")
            ) || v.get("error").is_some()
        })
    });
    if bad_line {
        return CommandResult::fail(lines);
    }
    CommandResult::ok(lines)
}

pub async fn run_ingest(cfg: &Config, argv: &[String]) -> CommandResult {
    let parsed = match parse_long(argv, &FLAGS, &BARE) {
        Ok(p) => p,
        Err(e) => return bad(e),
    };
    let files: Vec<&str> = parsed
        .iter()
        .filter(|(k, _)| k == "--file")
        .map(|(_, v)| v.as_str())
        .collect();
    let batch = match last_of(&parsed, "--batch") {
        None => cfg.ingest_max_batch as usize,
        Some(raw) => match raw.parse::<usize>() {
            Ok(n) if n >= 1 => n,
            _ => return bad("--batch takes a whole number, at least 1"),
        },
    };
    let text = match read_input(&files) {
        Ok(t) => t,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let source = last_of(&parsed, "--source");
    let kind = last_of(&parsed, "--kind");
    let items = match items_of(&text) {
        Ok(list) => list
            .into_iter()
            .map(|i| with_defaults(i, source, kind))
            .collect::<Vec<_>>(),
        Err(e) => return bad(e),
    };
    if items.is_empty() {
        return bad("no items to send");
    }
    let base = base_of(cfg, last_of(&parsed, "--url"));
    let ns = last_of(&parsed, "--namespace");
    let token = last_of(&parsed, "--token");
    if parsed.iter().any(|(k, _)| k == "--stream") {
        return post_stream(&base, ns, token, items).await;
    }
    post_batches(&base, ns, token, batch, items).await
}
