use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bfm_core::compat::Env;
use serde_json::Value;
use tokio::io::{AsyncBufRead, AsyncBufReadExt};

use crate::harness::http_client;
use crate::harness::settings::{HarnessSettings, read_settings};

const PARSE_ERROR: i64 = -32700;
const INTERNAL: i64 = -32603;
const TIMEOUT_MS: u64 = 120_000;

struct Bridge<W: Write + Send> {
    settings: HarnessSettings,
    client: reqwest::Client,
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
        let posted = self.post(&rpc).await;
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
