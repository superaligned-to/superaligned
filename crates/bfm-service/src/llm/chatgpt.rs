use std::sync::Arc;
use std::time::Duration;

use bfm_core::js_json::JsonValue;
use bfm_core::js_text::js_trim;
use tokio::sync::watch::Receiver;

use super::chatgpt_auth::AccessToken;
use super::openai::{RawCall, describe_failure, redact_url};
use super::{
    ChatRole, CompletionResult, CompletionUsage, LlmError, Transport, TransportFuture,
    TransportRequest,
};
use crate::agent::ToolSpec;

const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;
const MAX_LINE_BYTES: usize = 1024 * 1024;
const BACKOFF_MS: [u64; 2] = [250, 750];

const KNOWN_CODES: [&str; 9] = [
    "subscription_sharing_user_not_eligible",
    "subscription_sharing_usage_limit_exceeded",
    "subscription_sharing_usage_unavailable",
    "subscription_sharing_unsupported_capability",
    "subscription_sharing_route_not_supported",
    "subscription_sharing_invalid_user",
    "chatpass_v2_scope_not_authorized",
    "chatpass_v2_invalid_authorization_context",
    "subscription_sharing_user_unavailable",
];

#[derive(Clone)]
pub struct ChatGptTransport {
    tokens: Arc<dyn AccessToken>,
    url: String,
    client: reqwest::Client,
}

#[derive(Debug, Default, PartialEq)]
pub struct Reply {
    pub text: String,
    pub calls: Vec<RawCall>,
    pub usage: Option<CompletionUsage>,
}

impl ChatGptTransport {
    #[must_use]
    pub fn new(tokens: Arc<dyn AccessToken>, base_url: String, client: reqwest::Client) -> Self {
        let base = js_trim(&base_url).trim_end_matches('/').to_owned();

        Self {
            tokens,
            url: format!("{base}/responses"),
            client,
        }
    }

    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }

    pub async fn call(
        &self,
        body: &JsonValue,
        timeout_ms: u64,
        signal: Option<&Receiver<bool>>,
    ) -> Result<Reply, LlmError> {
        let text = body.to_json_string();
        let mut refreshed = false;
        let mut tries = 0_usize;

        loop {
            let token = self.tokens.token().await?;
            let builder = self
                .client
                .post(&self.url)
                .timeout(Duration::from_millis(timeout_ms))
                .header("content-type", "application/json")
                .header("accept", "text/event-stream")
                .header("authorization", format!("Bearer {token}"))
                .body(text.clone());
            let res = self.send(builder, signal).await?;
            let status = res.status().as_u16();

            if (200..300).contains(&status) {
                return self.drain(res, signal).await;
            }

            let raw = read_capped(res).await.unwrap_or_default();
            let code = error_code(&raw);

            if status == 401
                && !refreshed
                && code.as_deref() != Some("subscription_sharing_invalid_user")
            {
                refreshed = true;

                continue;
            }

            if status == 503 && tries < BACKOFF_MS.len() {
                tokio::time::sleep(Duration::from_millis(BACKOFF_MS[tries])).await;
                tries += 1;

                continue;
            }

            return Err(LlmError::message(self.refusal(
                status,
                code.as_deref(),
                &raw,
            )));
        }
    }

    async fn send(
        &self,
        builder: reqwest::RequestBuilder,
        signal: Option<&Receiver<bool>>,
    ) -> Result<reqwest::Response, LlmError> {
        let sent = match signal {
            Some(s) => {
                let mut s = s.clone();

                tokio::select! {
                    r = builder.send() => r,
                    () = changed(&mut s) => return Err(self.aborted()),
                }
            }
            None => builder.send().await,
        };

        sent.map_err(|e| {
            let why = if e.is_timeout() {
                "timed out".to_owned()
            } else if e.is_connect() {
                format!("connection failed: {}", e.without_url())
            } else {
                e.without_url().to_string()
            };

            LlmError::message(format!("{} is unreachable ({why})", redact_url(&self.url)))
        })
    }

    async fn drain(
        &self,
        mut res: reqwest::Response,
        signal: Option<&Receiver<bool>>,
    ) -> Result<Reply, LlmError> {
        let mut acc = Acc::default();
        let mut buf: Vec<u8> = Vec::new();
        let mut total = 0_usize;

        loop {
            let chunk = match signal {
                Some(s) => {
                    let mut s = s.clone();

                    tokio::select! {
                        c = res.chunk() => c,
                        () = changed(&mut s) => return Err(self.aborted()),
                    }
                }
                None => res.chunk().await,
            };
            let Some(chunk) = chunk.map_err(|e| {
                LlmError::message(format!(
                    "{} returned unreadable output: {}",
                    redact_url(&self.url),
                    e.without_url()
                ))
            })?
            else {
                break;
            };

            total += chunk.len();

            if total > MAX_BODY_BYTES {
                return Err(LlmError::message(format!(
                    "{} streamed over {MAX_BODY_BYTES} bytes",
                    redact_url(&self.url)
                )));
            }

            buf.extend_from_slice(&chunk);

            while let Some(i) = buf.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = buf.drain(..=i).collect();

                acc.line(&String::from_utf8_lossy(&line));
            }

            if buf.len() > MAX_LINE_BYTES {
                return Err(LlmError::message(format!(
                    "{} sent an event line over {MAX_LINE_BYTES} bytes",
                    redact_url(&self.url)
                )));
            }

            if acc.failure.is_some() {
                break;
            }
        }

        if !buf.is_empty() {
            acc.line(&String::from_utf8_lossy(&buf));
        }

        acc.finish()
            .map_err(|m| LlmError::message(format!("{}: {m}", redact_url(&self.url))))
    }

    fn aborted(&self) -> LlmError {
        LlmError::message(format!(
            "{} is unreachable (aborted)",
            redact_url(&self.url)
        ))
    }

    fn refusal(&self, status: u16, code: Option<&str>, raw: &str) -> String {
        let url = redact_url(&self.url);

        match code {
            Some("subscription_sharing_usage_limit_exceeded") => format!(
                "{url} refused the call: the ChatGPT plan usage limit is reached; wait for it to reset or raise it in ChatGPT Usage settings"
            ),
            Some("subscription_sharing_user_not_eligible") => format!(
                "{url} refused the call: this ChatGPT account is not eligible for plan usage"
            ),
            Some("subscription_sharing_unsupported_capability") => format!(
                "{url} refused the call: the request uses something ChatGPT plan usage does not support ({})",
                describe_failure(status, raw)
            ),
            Some("subscription_sharing_invalid_user") => {
                format!("{url} refused the call: the ChatGPT sign-in was revoked; sign in again")
            }
            _ => format!("{url} refused the call: {}", describe_failure(status, raw)),
        }
    }
}

impl Transport for ChatGptTransport {
    fn complete<'a>(
        &'a self,
        request: TransportRequest,
    ) -> TransportFuture<'a, Result<CompletionResult, LlmError>> {
        Box::pin(async move {
            let mut system: Vec<&str> = Vec::new();
            let mut input: Vec<JsonValue> = Vec::new();

            for m in &request.messages {
                if m.role == ChatRole::System {
                    system.push(&m.content);
                } else {
                    input.push(item(m.role.as_str(), &m.content));
                }
            }

            let body = request_body(&request.model, &system.join("\n\n"), &input, &[]);
            let reply = self
                .call(&body, request.timeout_ms, request.signal.as_ref())
                .await?;

            if reply.text.is_empty() {
                return Err(LlmError::message("response carried no assistant content"));
            }

            Ok(CompletionResult {
                content: reply.text,
                usage: reply.usage,
            })
        })
    }

    fn session<'a>(
        &'a self,
        request: super::SessionRequest,
    ) -> TransportFuture<'a, Result<Box<dyn crate::agent::Session>, LlmError>> {
        Box::pin(async move {
            let session = crate::agent::backend::responses::ResponsesSession::new(
                request.spec,
                Arc::new(self.clone()),
                request.model,
                request.timeout_ms,
            );

            Ok(Box::new(session) as Box<dyn crate::agent::Session>)
        })
    }
}

#[must_use]
pub fn request_body(
    model: &str,
    instructions: &str,
    input: &[JsonValue],
    tools: &[ToolSpec],
) -> JsonValue {
    let mut entries = vec![("model".to_owned(), s(model))];

    if !instructions.is_empty() {
        entries.push(("instructions".to_owned(), s(instructions)));
    }

    entries.push(("input".to_owned(), JsonValue::Array(input.to_vec())));
    entries.push(("stream".to_owned(), JsonValue::Bool(true)));
    entries.push(("store".to_owned(), JsonValue::Bool(false)));

    if !tools.is_empty() {
        entries.push((
            "tools".to_owned(),
            JsonValue::Array(tools.iter().map(tool_json).collect()),
        ));
    }

    JsonValue::Object(entries)
}

#[must_use]
pub fn item(role: &str, text: &str) -> JsonValue {
    obj(vec![("role", s(role)), ("content", s(text))])
}

fn tool_json(t: &ToolSpec) -> JsonValue {
    obj(vec![
        ("type", s("function")),
        ("name", s(&t.name)),
        ("description", s(&t.desc)),
        ("parameters", t.schema.clone()),
        ("strict", JsonValue::Bool(false)),
    ])
}

pub(crate) fn obj(entries: Vec<(&str, JsonValue)>) -> JsonValue {
    JsonValue::Object(
        entries
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect(),
    )
}

pub(crate) fn s(text: &str) -> JsonValue {
    JsonValue::String(text.to_owned())
}

async fn changed(rx: &mut Receiver<bool>) {
    if rx.changed().await.is_err() {
        std::future::pending::<()>().await;
    }
}

async fn read_capped(mut res: reqwest::Response) -> Result<String, String> {
    let mut buf: Vec<u8> = Vec::new();

    while let Some(chunk) = res.chunk().await.map_err(|e| e.without_url().to_string())? {
        if buf.len() + chunk.len() > MAX_BODY_BYTES {
            return Err(format!("response is over {MAX_BODY_BYTES} bytes"));
        }

        buf.extend_from_slice(&chunk);
    }

    Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn error_code(raw: &str) -> Option<String> {
    if let Ok(v) = JsonValue::from_json_str(raw) {
        let code = v
            .get("error")
            .and_then(|e| e.get("code"))
            .or_else(|| v.get("code"))
            .and_then(JsonValue::as_str);

        if let Some(c) = code {
            return Some(c.to_owned());
        }
    }

    KNOWN_CODES
        .iter()
        .find(|c| raw.contains(**c))
        .map(|c| (*c).to_owned())
}

struct Partial {
    item: String,
    id: String,
    name: String,
    args: String,
}

#[derive(Default)]
struct Acc {
    text: String,
    partials: Vec<Partial>,
    usage: Option<CompletionUsage>,
    output: Vec<JsonValue>,
    completed: bool,
    failure: Option<String>,
}

impl Acc {
    fn line(&mut self, line: &str) {
        let line = line.trim_end_matches(['\r', '\n']);
        let Some(data) = line.strip_prefix("data:") else {
            return;
        };
        let data = data.trim();

        if data.is_empty() || data == "[DONE]" {
            return;
        }

        let Ok(ev) = JsonValue::from_json_str(data) else {
            return;
        };

        self.event(&ev);
    }

    fn event(&mut self, ev: &JsonValue) {
        let kind = ev.get("type").and_then(JsonValue::as_str).unwrap_or("");
        let text = |key: &str| ev.get(key).and_then(JsonValue::as_str).unwrap_or("");

        match kind {
            "response.output_text.delta" => self.text.push_str(text("delta")),
            "response.output_item.added" | "response.output_item.done" => {
                if let Some(it) = ev.get("item") {
                    self.item(it, kind.ends_with("done"));
                }
            }
            "response.function_call_arguments.delta" => {
                let id = text("item_id");

                if let Some(p) = self.partials.iter_mut().find(|p| p.item == id) {
                    p.args.push_str(text("delta"));
                }
            }
            "response.function_call_arguments.done" => {
                let id = text("item_id");

                if let Some(p) = self.partials.iter_mut().find(|p| p.item == id) {
                    p.args = text("arguments").to_owned();
                }
            }
            "response.completed" => {
                self.completed = true;

                if let Some(r) = ev.get("response") {
                    self.usage = usage_of(r);
                    self.output = r
                        .get("output")
                        .and_then(JsonValue::as_array)
                        .map(<[JsonValue]>::to_vec)
                        .unwrap_or_default();
                }
            }
            "response.failed" => {
                self.failure = Some(failure_text(
                    ev.get("response").unwrap_or(ev),
                    "the response failed",
                ));
            }
            "response.incomplete" => {
                let why = ev
                    .get("response")
                    .and_then(|r| r.get("incomplete_details"))
                    .and_then(|d| d.get("reason"))
                    .and_then(JsonValue::as_str)
                    .unwrap_or("unknown");

                self.failure = Some(format!("the response was cut short ({why})"));
            }
            "error" => self.failure = Some(failure_text(ev, "the stream reported an error")),
            _ => {}
        }
    }

    fn item(&mut self, it: &JsonValue, done: bool) {
        if it.get("type").and_then(JsonValue::as_str) != Some("function_call") {
            return;
        }

        let field = |k: &str| {
            it.get(k)
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .to_owned()
        };
        let id = field("id");
        let found = self
            .partials
            .iter_mut()
            .find(|p| !id.is_empty() && p.item == id);
        let p = match found {
            Some(p) => p,
            None => {
                self.partials.push(Partial {
                    item: id,
                    id: String::new(),
                    name: String::new(),
                    args: String::new(),
                });

                let n = self.partials.len() - 1;

                &mut self.partials[n]
            }
        };

        for (slot, key) in [(&mut p.id, "call_id"), (&mut p.name, "name")] {
            let v = field(key);

            if !v.is_empty() {
                *slot = v;
            }
        }

        let args = field("arguments");

        if done || !args.is_empty() {
            p.args = args;
        }
    }

    fn finish(mut self) -> Result<Reply, String> {
        if let Some(f) = self.failure {
            return Err(f);
        }

        if !self.completed {
            return Err("the stream ended before response.completed".to_owned());
        }

        if self.partials.is_empty() {
            for it in std::mem::take(&mut self.output) {
                self.item(&it, true);
            }
        }

        let calls = self
            .partials
            .into_iter()
            .enumerate()
            .map(|(i, p)| RawCall {
                id: if p.id.is_empty() {
                    if p.item.is_empty() {
                        format!("call_{i}")
                    } else {
                        p.item
                    }
                } else {
                    p.id
                },
                name: p.name,
                args: parse_args(&p.args),
            })
            .collect();

        Ok(Reply {
            text: self.text,
            calls,
            usage: self.usage,
        })
    }
}

fn parse_args(raw: &str) -> JsonValue {
    if js_trim(raw).is_empty() {
        return JsonValue::Object(Vec::new());
    }

    JsonValue::from_json_str(raw).unwrap_or_else(|_| JsonValue::String(raw.to_owned()))
}

fn usage_of(r: &JsonValue) -> Option<CompletionUsage> {
    let u = r.get("usage")?;
    let n = |k: &str| match u.get(k) {
        Some(JsonValue::Number(v)) if v.is_finite() => Some(*v),
        _ => None,
    };
    let (input, output) = (n("input_tokens"), n("output_tokens"));

    if input.is_none() && output.is_none() {
        return None;
    }

    Some(CompletionUsage {
        input_tokens: input,
        output_tokens: output,
    })
}

fn failure_text(v: &JsonValue, fallback: &str) -> String {
    let m = v
        .get("error")
        .and_then(|e| e.get("message"))
        .or_else(|| v.get("message"))
        .and_then(JsonValue::as_str)
        .unwrap_or(fallback);
    let head: String = m.chars().take(400).collect();

    head
}

#[cfg(test)]
pub(crate) mod testing {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    pub struct Scripted {
        pub status: u16,
        pub body: String,
    }

    pub fn ok(body: String) -> Scripted {
        Scripted { status: 200, body }
    }

    pub fn fail(status: u16, body: &str) -> Scripted {
        Scripted {
            status,
            body: body.to_owned(),
        }
    }

    pub fn sse(events: &[&str]) -> String {
        events.iter().map(|e| format!("data: {e}\n\n")).collect()
    }

    pub fn done(text: &str, input: u32, output: u32) -> String {
        let delta = format!(r#"{{"type":"response.output_text.delta","delta":"{text}"}}"#);
        let end = format!(
            r#"{{"type":"response.completed","response":{{"usage":{{"input_tokens":{input},"output_tokens":{output}}},"output":[]}}}}"#
        );

        sse(&[&delta, &end])
    }

    pub fn calls(items: &[(&str, &str, &str)]) -> String {
        let mut events: Vec<String> = Vec::new();

        for (i, (id, name, args)) in items.iter().enumerate() {
            let esc = args.replace('\\', "\\\\").replace('"', "\\\"");

            events.push(format!(
                r#"{{"type":"response.output_item.added","output_index":{i},"item":{{"type":"function_call","id":"fc_{id}","call_id":"{id}","name":"{name}","arguments":""}}}}"#
            ));
            events.push(format!(
                r#"{{"type":"response.function_call_arguments.delta","item_id":"fc_{id}","delta":"{esc}"}}"#
            ));
            events.push(format!(
                r#"{{"type":"response.function_call_arguments.done","item_id":"fc_{id}","arguments":"{esc}"}}"#
            ));
            events.push(format!(
                r#"{{"type":"response.output_item.done","output_index":{i},"item":{{"type":"function_call","id":"fc_{id}","call_id":"{id}","name":"{name}","arguments":"{esc}"}}}}"#
            ));
        }

        events.push(
            r#"{"type":"response.completed","response":{"usage":{"input_tokens":10,"output_tokens":4},"output":[]}}"#
                .to_owned(),
        );

        let refs: Vec<&str> = events.iter().map(String::as_str).collect();

        sse(&refs)
    }

    pub struct Counting {
        pub n: Mutex<u32>,
    }

    impl Counting {
        pub fn new() -> Arc<Self> {
            Arc::new(Self { n: Mutex::new(0) })
        }

        pub fn count(&self) -> u32 {
            self.n.lock().map(|g| *g).unwrap_or(0)
        }
    }

    impl AccessToken for Counting {
        fn token<'a>(&'a self) -> TransportFuture<'a, Result<String, LlmError>> {
            Box::pin(async move {
                let mut g = self
                    .n
                    .lock()
                    .map_err(|e| LlmError::message(e.to_string()))?;

                *g += 1;

                Ok(format!("tok{}", *g))
            })
        }
    }

    pub async fn serve(script: Vec<Scripted>) -> (String, Arc<Mutex<Vec<String>>>) {
        crate::tls::install_crypto_provider();

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
        let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        let script = Arc::new(Mutex::new(VecDeque::from(script)));

        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    return;
                };
                let log = Arc::clone(&log);
                let script = Arc::clone(&script);

                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut chunk = [0_u8; 4096];

                    loop {
                        let Ok(n) = sock.read(&mut chunk).await else {
                            return;
                        };

                        if n == 0 {
                            break;
                        }

                        buf.extend_from_slice(&chunk[..n]);

                        let text = String::from_utf8_lossy(&buf).into_owned();

                        if let Some(i) = text.find("\r\n\r\n") {
                            let len = text[..i]
                                .lines()
                                .find_map(|l| {
                                    l.to_ascii_lowercase()
                                        .strip_prefix("content-length:")
                                        .and_then(|v| v.trim().parse::<usize>().ok())
                                })
                                .unwrap_or(0);

                            if buf.len() >= i + 4 + len {
                                break;
                            }
                        }
                    }

                    if let Ok(mut g) = log.lock() {
                        g.push(String::from_utf8_lossy(&buf).into_owned());
                    }

                    let next = script.lock().ok().and_then(|mut g| g.pop_front());
                    let Some(next) = next else {
                        return;
                    };
                    let kind = if next.status == 200 {
                        "text/event-stream"
                    } else {
                        "application/json"
                    };
                    let res = format!(
                        "HTTP/1.1 {} X\r\ncontent-type: {kind}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                        next.status,
                        next.body.len(),
                        next.body
                    );

                    let _ = sock.write_all(res.as_bytes()).await;
                    let _ = sock.shutdown().await;
                });
            }
        });

        (format!("http://127.0.0.1:{port}"), seen)
    }

    pub fn body_of(seen: &Arc<Mutex<Vec<String>>>, i: usize) -> JsonValue {
        let raw = seen
            .lock()
            .ok()
            .and_then(|g| g.get(i).cloned())
            .unwrap_or_default();
        let body = raw.split("\r\n\r\n").nth(1).unwrap_or("");

        JsonValue::from_json_str(body).unwrap_or(JsonValue::Null)
    }

    pub fn auth_of(seen: &Arc<Mutex<Vec<String>>>, i: usize) -> String {
        let raw = seen
            .lock()
            .ok()
            .and_then(|g| g.get(i).cloned())
            .unwrap_or_default();

        raw.lines()
            .find_map(|l| {
                l.to_ascii_lowercase()
                    .starts_with("authorization:")
                    .then(|| l.split_once(':').map(|(_, v)| v.trim().to_owned()))
                    .flatten()
            })
            .unwrap_or_default()
    }

    pub fn transport(url: &str, tokens: Arc<dyn AccessToken>) -> ChatGptTransport {
        ChatGptTransport::new(
            tokens,
            url.to_owned(),
            crate::llm::openai::http_client().unwrap_or_else(|e| panic!("{e}")),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;
    use crate::llm::{system_message, user_message};

    fn req(messages: Vec<crate::llm::ChatMessage>) -> TransportRequest {
        TransportRequest {
            model: "gpt-x".to_owned(),
            job: None,
            messages,
            timeout_ms: 5000,
            signal: None,
        }
    }

    fn keys(v: &JsonValue) -> Vec<String> {
        v.as_object()
            .map(|o| o.iter().map(|(k, _)| k.clone()).collect())
            .unwrap_or_default()
    }

    #[tokio::test]
    async fn a_text_call_streams_and_sends_the_documented_body() {
        let (url, seen) = serve(vec![ok(done("Hello", 7, 3))]).await;
        let t = transport(&url, Counting::new());

        let out = t
            .complete(req(vec![system_message("sys"), user_message("hi")]))
            .await
            .unwrap_or_else(|e| panic!("{e}"));

        assert_eq!(out.content, "Hello");
        assert_eq!(
            out.usage,
            Some(CompletionUsage {
                input_tokens: Some(7.0),
                output_tokens: Some(3.0)
            })
        );

        let b = body_of(&seen, 0);

        assert_eq!(b.get("store"), Some(&JsonValue::Bool(false)));
        assert_eq!(b.get("stream"), Some(&JsonValue::Bool(true)));
        assert_eq!(
            b.get("instructions").and_then(JsonValue::as_str),
            Some("sys")
        );
        assert_eq!(
            keys(&b),
            ["model", "instructions", "input", "stream", "store"]
        );

        let roles: Vec<&str> = b
            .get("input")
            .and_then(JsonValue::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|m| m.get("role").and_then(JsonValue::as_str))
                    .collect()
            })
            .unwrap_or_default();

        assert_eq!(roles, ["user"]);
        assert_eq!(auth_of(&seen, 0), "Bearer tok1");
    }

    #[tokio::test]
    async fn a_401_refreshes_the_token_once_and_retries() {
        let (url, seen) = serve(vec![
            fail(401, r#"{"detail":"expired"}"#),
            ok(done("again", 1, 1)),
        ])
        .await;
        let tokens = Counting::new();
        let t = transport(&url, tokens.clone());

        let out = t
            .complete(req(vec![user_message("hi")]))
            .await
            .unwrap_or_else(|e| panic!("{e}"));

        assert_eq!(out.content, "again");
        assert_eq!(tokens.count(), 2);
        assert_eq!(auth_of(&seen, 0), "Bearer tok1");
        assert_eq!(auth_of(&seen, 1), "Bearer tok2");
    }

    #[tokio::test]
    async fn a_second_401_is_final() {
        let (url, seen) = serve(vec![fail(401, "{}"), fail(401, "{}")]).await;
        let t = transport(&url, Counting::new());

        let err = t.complete(req(vec![user_message("hi")])).await.err();

        assert!(err.is_some());
        assert_eq!(seen.lock().map(|g| g.len()).unwrap_or(0), 2);
    }

    #[tokio::test]
    async fn the_subscription_errors_are_final_and_say_what_to_do() {
        let cases = [
            (
                403,
                "subscription_sharing_user_not_eligible",
                "not eligible",
            ),
            (
                429,
                "subscription_sharing_usage_limit_exceeded",
                "usage limit",
            ),
            (
                400,
                "subscription_sharing_unsupported_capability",
                "does not support",
            ),
            (401, "subscription_sharing_invalid_user", "sign in again"),
        ];

        for (status, code, said) in cases {
            let body = format!(r#"{{"error":{{"code":"{code}","message":"m","param":"tools"}}}}"#);
            let (url, seen) = serve(vec![fail(status, &body), ok(done("x", 1, 1))]).await;
            let tokens = Counting::new();
            let t = transport(&url, tokens.clone());

            let msg = t
                .complete(req(vec![user_message("hi")]))
                .await
                .err()
                .map(|e| e.message)
                .unwrap_or_default();

            assert!(msg.contains(said), "{code}: {msg}");
            assert_eq!(seen.lock().map(|g| g.len()).unwrap_or(0), 1, "{code}");
            assert_eq!(tokens.count(), 1, "{code}");
        }
    }

    #[tokio::test]
    async fn a_503_is_retried_with_backoff() {
        let (url, seen) = serve(vec![
            fail(
                503,
                r#"{"error":{"code":"subscription_sharing_usage_unavailable"}}"#,
            ),
            ok(done("back", 1, 1)),
        ])
        .await;
        let t = transport(&url, Counting::new());

        let out = t
            .complete(req(vec![user_message("hi")]))
            .await
            .unwrap_or_else(|e| panic!("{e}"));

        assert_eq!(out.content, "back");
        assert_eq!(seen.lock().map(|g| g.len()).unwrap_or(0), 2);
    }

    #[tokio::test]
    async fn a_stream_without_completion_is_an_error() {
        let delta = sse(&[r#"{"type":"response.output_text.delta","delta":"half"}"#]);
        let (url, _) = serve(vec![ok(delta)]).await;
        let t = transport(&url, Counting::new());

        let msg = t
            .complete(req(vec![user_message("hi")]))
            .await
            .err()
            .map(|e| e.message)
            .unwrap_or_default();

        assert!(msg.contains("before response.completed"), "{msg}");
    }

    #[tokio::test]
    async fn a_failed_response_surfaces_its_message() {
        let body = sse(&[
            r#"{"type":"response.failed","response":{"error":{"message":"model overloaded"}}}"#,
        ]);
        let (url, _) = serve(vec![ok(body)]).await;
        let t = transport(&url, Counting::new());

        let msg = t
            .complete(req(vec![user_message("hi")]))
            .await
            .err()
            .map(|e| e.message)
            .unwrap_or_default();

        assert!(msg.contains("model overloaded"), "{msg}");
    }

    #[tokio::test]
    async fn an_oversized_event_line_is_refused() {
        let body = "x".repeat(MAX_LINE_BYTES + 4096);
        let (url, _) = serve(vec![ok(body)]).await;
        let t = transport(&url, Counting::new());

        let msg = t
            .complete(req(vec![user_message("hi")]))
            .await
            .err()
            .map(|e| e.message)
            .unwrap_or_default();

        assert!(msg.contains("event line over"), "{msg}");
    }

    #[tokio::test]
    async fn an_oversized_stream_is_refused() {
        let body = ": keepalive\n".repeat(MAX_BODY_BYTES / 12 + 1024);
        let (url, _) = serve(vec![ok(body)]).await;
        let t = transport(&url, Counting::new());
        let mut r = req(vec![user_message("hi")]);

        r.timeout_ms = 120_000;

        let msg = t
            .complete(r)
            .await
            .err()
            .map(|e| e.message)
            .unwrap_or_default();

        assert!(msg.contains("streamed over"), "{msg}");
    }

    #[tokio::test]
    async fn a_cancelled_call_aborts() {
        let (tx, rx) = tokio::sync::watch::channel(false);
        let (url, _) = serve(Vec::new()).await;
        let t = transport(&url, Counting::new());
        let mut r = req(vec![user_message("hi")]);

        r.signal = Some(rx);

        let _ = tx.send(true);

        let msg = t
            .complete(r)
            .await
            .err()
            .map(|e| e.message)
            .unwrap_or_default();

        assert!(
            msg.contains("aborted") || msg.contains("unreachable"),
            "{msg}"
        );
    }

    #[test]
    fn calls_come_from_the_done_items_and_fall_back_to_the_completed_output() {
        let mut a = Acc::default();

        a.line(r#"data: {"type":"response.completed","response":{"output":[{"type":"function_call","id":"fc_1","call_id":"c1","name":"add","arguments":"{\"text\":\"a\"}"}]}}"#);

        let r = a.finish().unwrap_or_default();

        assert_eq!(r.calls.len(), 1);
        assert_eq!(r.calls[0].id, "c1");
        assert_eq!(r.calls[0].name, "add");
        assert_eq!(
            r.calls[0].args.get("text").and_then(JsonValue::as_str),
            Some("a")
        );
    }

    #[test]
    fn the_request_body_never_carries_the_unsupported_fields() {
        let tool = ToolSpec {
            name: "add".to_owned(),
            desc: "d".to_owned(),
            schema: JsonValue::Object(Vec::new()),
        };
        let b = request_body("m", "sys", &[item("user", "hi")], &[tool]);

        for banned in [
            "max_output_tokens",
            "temperature",
            "messages",
            "tool_choice",
        ] {
            assert!(b.get(banned).is_none(), "{banned}");
        }

        let t = b
            .get("tools")
            .and_then(JsonValue::as_array)
            .and_then(|a| a.first())
            .cloned()
            .unwrap_or(JsonValue::Null);

        assert_eq!(t.get("type").and_then(JsonValue::as_str), Some("function"));
        assert_eq!(t.get("name").and_then(JsonValue::as_str), Some("add"));
        assert_eq!(t.get("strict"), Some(&JsonValue::Bool(false)));
    }
}
