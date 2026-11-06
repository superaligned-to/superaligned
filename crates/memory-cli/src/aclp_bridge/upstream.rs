use std::time::Duration;

use agent_context_lifecycle_protocol::server::HandlerError;
use memory_core::js_json::JsonValue;
use tokio::sync::mpsc;

use crate::harness::settings::HarnessSettings;

pub struct Fail {
    pub err: HandlerError,
    pub message: String,
}

pub fn fail(message: impl Into<String>) -> Fail {
    Fail {
        err: HandlerError::Failed,
        message: message.into(),
    }
}

pub fn object(pairs: Vec<(&str, JsonValue)>) -> JsonValue {
    JsonValue::Object(pairs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
}

pub fn text(s: &str) -> JsonValue {
    JsonValue::String(s.to_owned())
}

pub struct Link {
    pub settings: HarnessSettings,
    pub native_semantic_budget: bool,
    pub client: reqwest::Client,
}

pub struct Upstream {
    pub settings: HarnessSettings,
    pub native_semantic_budget: bool,
    client: reqwest::Client,
    log: mpsc::UnboundedSender<String>,
}

impl Upstream {
    pub fn new(link: Link, log: mpsc::UnboundedSender<String>) -> Self {
        Self {
            settings: link.settings,
            native_semantic_budget: link.native_semantic_budget,
            client: link.client,
            log,
        }
    }

    pub fn log(&self, line: String) {
        let _ = self.log.send(line);
    }

    pub fn timeout(&self) -> Duration {
        Duration::from_millis(self.settings.timeout_ms)
    }

    async fn send(
        &self,
        path: &str,
        body: &str,
        timeout: Duration,
    ) -> Result<reqwest::Response, Fail> {
        let target = self
            .settings
            .url
            .as_deref()
            .and_then(|u| url::Url::parse(u).ok())
            .and_then(|u| u.join(path).ok())
            .ok_or_else(|| fail("invalid memory URL"))?;
        self.client
            .post(target)
            .timeout(timeout)
            .header("content-type", "application/json")
            .body(body.to_owned())
            .send()
            .await
            .map_err(|_| fail("memory is unreachable"))
    }

    pub async fn post(&self, path: &str, body: &str, timeout: Duration) -> Result<JsonValue, Fail> {
        let res = self.send(path, body, timeout).await?;
        if !res.status().is_success() {
            return Err(fail(format!("memory returned {}", res.status().as_u16())));
        }
        let bytes = res.bytes().await.map_err(|_| fail("response terminated"))?;
        JsonValue::from_json_str(&String::from_utf8_lossy(&bytes))
            .map_err(|_| fail("malformed memory response"))
    }

    pub async fn call_tool(
        &self,
        name: &str,
        args: JsonValue,
        timeout: Duration,
    ) -> Result<String, Fail> {
        let rpc = object(vec![
            ("jsonrpc", text("2.0")),
            ("id", text("aclp")),
            ("method", text("tools/call")),
            (
                "params",
                object(vec![("name", text(name)), ("arguments", args)]),
            ),
        ]);
        let body = self.post("/mcp", &rpc.to_json_string(), timeout).await?;
        if body.get("error").is_some() {
            return Err(fail("memory rejected the tool call"));
        }
        body.get("result")
            .and_then(|r| r.get("content"))
            .and_then(JsonValue::as_array)
            .and_then(|c| c.first())
            .and_then(|c| c.get("text"))
            .and_then(JsonValue::as_str)
            .map(str::to_owned)
            .ok_or_else(|| fail("memory returned no content"))
    }
}
