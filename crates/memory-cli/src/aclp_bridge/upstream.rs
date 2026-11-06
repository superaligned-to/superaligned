use std::time::{Duration, Instant};

use agent_context_lifecycle_protocol::server::HandlerError;
use memory_core::js_json::JsonValue;
use tokio::sync::{Mutex, mpsc};

use crate::harness::credential::{AccessRequest, AccessResolution, resolve_access};
use crate::harness::settings::HarnessSettings;

const RENEW_EVERY: Duration = Duration::from_secs(30);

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
    pub auth: Option<String>,
    pub access: Option<AccessRequest>,
    pub client: reqwest::Client,
}

struct Auth {
    header: Option<String>,
    at: Instant,
    host: Option<String>,
}

pub struct Upstream {
    pub settings: HarnessSettings,
    pub native_semantic_budget: bool,
    client: reqwest::Client,
    access: Option<AccessRequest>,
    auth: Mutex<Auth>,
    log: mpsc::UnboundedSender<String>,
}

impl Upstream {
    pub fn new(link: Link, log: mpsc::UnboundedSender<String>) -> Self {
        Self {
            settings: link.settings,
            native_semantic_budget: link.native_semantic_budget,
            client: link.client,
            access: link.access,
            auth: Mutex::new(Auth {
                header: link.auth,
                at: Instant::now(),
                host: None,
            }),
            log,
        }
    }

    pub fn log(&self, line: String) {
        let _ = self.log.send(line);
    }

    pub fn timeout(&self) -> Duration {
        Duration::from_millis(self.settings.timeout_ms)
    }

    pub async fn remember_host(&self, token: Option<&str>) {
        if let Some(t) = token {
            self.auth.lock().await.host = Some(format!("Bearer {t}"));
        }
    }

    async fn bearer(&self, force: bool) -> Option<String> {
        let due = {
            let mut a = self.auth.lock().await;
            let due = force || a.at.elapsed() >= RENEW_EVERY;
            if due {
                a.at = Instant::now();
            }
            due
        };
        if let Some(req) = self.access.as_ref().filter(|_| due)
            && let AccessResolution::Token(t) = resolve_access(req).await
        {
            self.auth.lock().await.header = Some(format!("Bearer {t}"));
        }
        let a = self.auth.lock().await;
        a.header.clone().or_else(|| a.host.clone())
    }

    async fn send(
        &self,
        path: &str,
        body: &str,
        auth: Option<String>,
        timeout: Duration,
    ) -> Result<reqwest::Response, Fail> {
        let target = self
            .settings
            .url
            .as_deref()
            .and_then(|u| url::Url::parse(u).ok())
            .and_then(|u| u.join(path).ok())
            .ok_or_else(|| fail("invalid memory URL"))?;
        let mut req = self
            .client
            .post(target)
            .timeout(timeout)
            .header("content-type", "application/json")
            .body(body.to_owned());
        if let Some(a) = auth {
            req = req.header("authorization", a);
        }
        req.send().await.map_err(|_| fail("memory is unreachable"))
    }

    pub async fn post(
        &self,
        path: &str,
        body: &str,
        token: Option<&str>,
        timeout: Duration,
    ) -> Result<JsonValue, Fail> {
        let host = token.map(|t| format!("Bearer {t}"));
        let auth = match &host {
            Some(h) => Some(h.clone()),
            None => self.bearer(false).await,
        };
        let mut res = self.send(path, body, auth, timeout).await?;
        if res.status().as_u16() == 401 && host.is_none() && self.access.is_some() {
            let renewed = self.bearer(true).await;
            res = self.send(path, body, renewed, timeout).await?;
        }
        if res.status().as_u16() == 401 {
            return Err(Fail {
                err: HandlerError::AuthRequired,
                message: "memory requires authentication".to_owned(),
            });
        }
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
        token: Option<&str>,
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
        let body = self
            .post("/mcp", &rpc.to_json_string(), token, timeout)
            .await?;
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
