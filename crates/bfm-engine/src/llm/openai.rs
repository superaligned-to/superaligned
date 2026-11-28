//! Chat Completions over HTTP, which is the endpoint every OpenAI-compatible
//! runtime implements.

use serde_json::{Map, Value};

use crate::core::json::{obj, s};
use crate::service::http::{describe_failure, http_client};

use super::{
    CompletionResult, CompletionUsage, LlmError, Transport, TransportFuture, TransportRequest,
};

/// `chatCompletionsUrl`: trim, strip trailing slashes, join the path.
pub fn chat_completions_url(base_url: &str) -> Result<String, LlmError> {
    let trimmed = base_url.trim().trim_end_matches('/').to_owned();
    if trimmed.is_empty() {
        return Err(LlmError::message("llm_base_url must not be empty"));
    }
    Ok(format!("{trimmed}/chat/completions"))
}

/// `buildHeaders`: content-type always, authorization when the trimmed key is
/// non-empty.
#[must_use]
pub fn build_headers(api_key: Option<&str>) -> Vec<(String, String)> {
    let mut headers = vec![("content-type".to_owned(), "application/json".to_owned())];
    let key = api_key.map(str::trim).unwrap_or("");
    if !key.is_empty() {
        headers.push(("authorization".to_owned(), format!("Bearer {key}")));
    }
    headers
}

/// `readContent`: the assistant text, tolerating plain string and content-parts array.
pub fn read_content(payload: &Value) -> Result<String, LlmError> {
    let Some(choices) = payload.get("choices").and_then(Value::as_array) else {
        return Err(LlmError::message("response carried no choices"));
    };
    let Some(first) = choices.first() else {
        return Err(LlmError::message("response carried no choices"));
    };
    let content = first
        .get("message")
        .and_then(|message| message.get("content"));
    if let Some(Value::String(text)) = content {
        return Ok(text.clone());
    }
    if let Some(Value::Array(parts)) = content {
        let text: String = parts
            .iter()
            .map(|part| match part.get("text") {
                Some(Value::String(text)) => text.clone(),
                _ => String::new(),
            })
            .collect();
        if !text.is_empty() {
            return Ok(text);
        }
    }
    Err(LlmError::message("response carried no assistant content"))
}

/// `readUsage`: `prompt_tokens`/`completion_tokens` when finite; absent or
/// non-numeric values are not fabricated.
#[must_use]
pub fn read_usage(payload: &Value) -> Option<CompletionUsage> {
    let usage = payload.get("usage")?;
    if matches!(usage, Value::Null) {
        return None;
    }
    let number = |key: &str| -> Option<f64> { usage.get(key).and_then(Value::as_f64) };
    let input = number("prompt_tokens");
    let output = number("completion_tokens");
    if input.is_none() && output.is_none() {
        return None;
    }
    Some(CompletionUsage {
        input_tokens: input,
        output_tokens: output,
    })
}

#[derive(Clone, Debug, PartialEq)]
pub struct RawCall {
    pub id: String,
    pub name: String,
    pub args: Value,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Turn {
    pub text: String,
    pub calls: Vec<RawCall>,
}

pub fn read_turn(payload: &Value) -> Result<Turn, LlmError> {
    let msg = payload
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .and_then(|first| first.get("message"))
        .ok_or_else(|| LlmError::message("response carried no choices"))?;
    let text: String = match msg.get("content") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .collect(),
        _ => String::new(),
    };
    let calls = match msg.get("tool_calls") {
        Some(Value::Array(items)) => items
            .iter()
            .enumerate()
            .map(|(i, item)| read_call(i, item))
            .collect::<Result<Vec<RawCall>, LlmError>>()?,
        _ => Vec::new(),
    };
    Ok(Turn { text, calls })
}

fn read_call(idx: usize, item: &Value) -> Result<RawCall, LlmError> {
    let func = item
        .get("function")
        .ok_or_else(|| LlmError::message("tool call carried no function"))?;
    let name = func
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| LlmError::message("tool call carried no function name"))?
        .to_owned();
    let id = match item.get("id").and_then(Value::as_str) {
        Some(id) if !id.is_empty() => id.to_owned(),
        _ => format!("call_{idx}"),
    };
    let raw = match func.get("arguments") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    };
    let args = if raw.trim().is_empty() {
        Value::Object(Map::new())
    } else {
        serde_json::from_str::<Value>(&raw).unwrap_or_else(|_| Value::String(raw.clone()))
    };
    Ok(RawCall { id, name, args })
}

pub struct Probe {
    pub called: bool,
}

/// Sends a minimal tool-calling probe (`ping`) to verify the endpoint accepts `tools`.
pub async fn probe_chat_tools(
    transport: &OpenAiTransport,
    model: &str,
    timeout_ms: u64,
) -> Result<Probe, LlmError> {
    let tool = obj(vec![
        ("type", s("function")),
        (
            "function",
            obj(vec![
                ("name", s("ping")),
                ("description", s("Reply to a connectivity check.")),
                (
                    "parameters",
                    obj(vec![
                        ("type", s("object")),
                        ("properties", obj(Vec::new())),
                        ("additionalProperties", Value::Bool(false)),
                    ]),
                ),
            ]),
        ),
    ]);
    let body = obj(vec![
        ("model", s(model)),
        (
            "messages",
            Value::Array(vec![obj(vec![
                ("role", s("user")),
                ("content", s("Call the ping tool.")),
            ])]),
        ),
        ("tools", Value::Array(vec![tool])),
        ("tool_choice", s("auto")),
    ]);
    let payload = transport.post_json(body, timeout_ms, None).await?;
    let turn = read_turn(&payload)?;

    Ok(Probe {
        called: !turn.calls.is_empty(),
    })
}

pub struct OpenAiTransportOptions {
    pub base_url: String,
    pub api_key: Option<String>,
    pub client: reqwest::Client,
}

/// `createOpenAiTransport`.
#[derive(Clone)]
pub struct OpenAiTransport {
    url: String,
    headers: Vec<(String, String)>,
    client: reqwest::Client,
}

impl OpenAiTransport {
    pub fn new(options: OpenAiTransportOptions) -> Result<Self, LlmError> {
        Ok(Self {
            url: chat_completions_url(&options.base_url)?,
            headers: build_headers(options.api_key.as_deref()),
            client: options.client,
        })
    }

    pub fn connect(base_url: &str, api_key: Option<String>) -> Result<Self, LlmError> {
        Self::new(OpenAiTransportOptions {
            base_url: base_url.to_owned(),
            api_key,
            client: http_client().map_err(LlmError::message)?,
        })
    }

    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }

    #[must_use]
    pub fn request_body(request: &TransportRequest) -> Value {
        Value::Object(
            vec![
                ("model".to_owned(), Value::String(request.model.clone())),
                (
                    "messages".to_owned(),
                    Value::Array(
                        request
                            .messages
                            .iter()
                            .map(|message| {
                                Value::Object(
                                    vec![
                                        (
                                            "role".to_owned(),
                                            Value::String(message.role.as_str().to_owned()),
                                        ),
                                        (
                                            "content".to_owned(),
                                            Value::String(message.content.clone()),
                                        ),
                                    ]
                                    .into_iter()
                                    .collect(),
                                )
                            })
                            .collect(),
                    ),
                ),
            ]
            .into_iter()
            .collect(),
        )
    }
}

impl Transport for OpenAiTransport {
    fn complete<'a>(
        &'a self,
        request: TransportRequest,
    ) -> TransportFuture<'a, Result<CompletionResult, LlmError>> {
        Box::pin(async move { self.complete_inner(request).await })
    }
}

impl OpenAiTransport {
    async fn complete_inner(
        &self,
        request: TransportRequest,
    ) -> Result<CompletionResult, LlmError> {
        let payload = self
            .post_json(
                Self::request_body(&request),
                request.timeout_ms,
                request.signal.as_ref(),
            )
            .await?;
        let usage = read_usage(&payload);
        Ok(CompletionResult {
            content: read_content(&payload)?,
            usage,
        })
    }

    pub async fn post_json(
        &self,
        body: Value,
        timeout_ms: u64,
        signal: Option<&tokio::sync::watch::Receiver<bool>>,
    ) -> Result<Value, LlmError> {
        let body_text = body.to_string();
        let mut builder = self
            .client
            .post(&self.url)
            .timeout(std::time::Duration::from_millis(timeout_ms))
            .body(body_text);
        for (name, value) in &self.headers {
            builder = builder.header(name, value);
        }
        let response = match signal {
            Some(signal) => {
                let mut signal = signal.clone();
                tokio::select! {
                    result = builder.send() => result,
                    _ = signal.changed() => {
                        return Err(LlmError::message(format!("{} is unreachable (aborted)", redact_url(&self.url))));
                    }
                }
            }
            None => builder.send().await,
        };
        let response = match response {
            Ok(response) => response,
            Err(error) => {
                let reason = if error.is_timeout() {
                    "timed out".to_owned()
                } else if error.is_connect() {
                    format!("connection failed: {}", error.without_url())
                } else {
                    error.without_url().to_string()
                };
                return Err(LlmError::message(format!(
                    "{} is unreachable ({reason})",
                    redact_url(&self.url)
                )));
            }
        };
        let status = response.status().as_u16();
        let text = read_capped(response).await;
        if !(200..300).contains(&status) {
            let body = text.unwrap_or_default();
            return Err(LlmError::message(format!(
                "{} refused the call: {}",
                redact_url(&self.url),
                describe_failure(status, &body)
            )));
        }
        let text = text.map_err(|error| {
            LlmError::message(format!(
                "{} returned unreadable output: {error}",
                redact_url(&self.url)
            ))
        })?;
        let payload = serde_json::from_str::<Value>(&text).map_err(|error| {
            LlmError::message(format!(
                "{} returned unparseable JSON: {error}",
                redact_url(&self.url)
            ))
        })?;
        Ok(payload)
    }
}

const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;

async fn read_capped(mut response: reqwest::Response) -> Result<String, String> {
    let mut buf: Vec<u8> = Vec::new();

    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| e.without_url().to_string())?
    {
        if buf.len() + chunk.len() > MAX_BODY_BYTES {
            return Err(format!("response is over {MAX_BODY_BYTES} bytes"));
        }

        buf.extend_from_slice(&chunk);
    }

    Ok(String::from_utf8_lossy(&buf).into_owned())
}

#[must_use]
pub fn redact_url(url: &str) -> String {
    let (scheme, rest) = url.split_once("://").unwrap_or(("", url));
    let rest = rest.split(['?', '#']).next().unwrap_or_default();
    let (auth, path) = rest
        .split_once('/')
        .map_or((rest, None), |(a, p)| (a, Some(p)));
    let host = auth.rsplit_once('@').map_or(auth, |(_, h)| h);
    let head = if scheme.is_empty() {
        String::new()
    } else {
        format!("{scheme}://")
    };

    match path {
        Some(p) => format!("{head}{host}/{p}"),
        None => format!("{head}{host}"),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    use crate::core::json::num;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    fn object(entries: Vec<(&str, Value)>) -> Value {
        Value::Object(
            entries
                .into_iter()
                .map(|(key, value)| (key.to_owned(), value))
                .collect(),
        )
    }

    #[test]
    fn a_url_shown_in_an_error_carries_no_credentials_or_query() {
        assert_eq!(
            redact_url("https://user:pw@host.test:8080/v1/chat/completions?key=abc#x"),
            "https://host.test:8080/v1/chat/completions"
        );
        assert_eq!(
            redact_url("http://127.0.0.1:11434/v1"),
            "http://127.0.0.1:11434/v1"
        );
    }

    #[test]
    fn urls_trim_and_join_like_the_recorded_cases() {
        assert_eq!(
            chat_completions_url("https://api.openai.com/v1///").ok(),
            Some("https://api.openai.com/v1/chat/completions".to_owned())
        );
        assert_eq!(
            chat_completions_url("  http://127.0.0.1:11434/v1  ").ok(),
            Some("http://127.0.0.1:11434/v1/chat/completions".to_owned())
        );
        assert_eq!(
            chat_completions_url("   ").err().map(|error| error.message),
            Some("llm_base_url must not be empty".to_owned())
        );
    }

    #[test]
    fn headers_omit_blank_keys() {
        assert_eq!(build_headers(None).len(), 1);
        assert_eq!(build_headers(Some("")).len(), 1);
        assert_eq!(build_headers(Some("  ")).len(), 1);
        assert_eq!(
            build_headers(Some(" sk-test ")),
            vec![
                ("content-type".to_owned(), "application/json".to_owned()),
                ("authorization".to_owned(), "Bearer sk-test".to_owned()),
            ]
        );
    }

    #[test]
    fn content_reads_both_shapes() {
        let string = object(vec![(
            "choices",
            Value::Array(vec![object(vec![(
                "message",
                object(vec![("content", Value::String("hello".to_owned()))]),
            )])]),
        )]);
        assert_eq!(read_content(&string).ok(), Some("hello".to_owned()));
        let parts = object(vec![(
            "choices",
            Value::Array(vec![object(vec![(
                "message",
                object(vec![(
                    "content",
                    Value::Array(vec![
                        object(vec![("text", Value::String("he".to_owned()))]),
                        object(vec![("text", Value::String("llo".to_owned()))]),
                        object(vec![("type", Value::String("image".to_owned()))]),
                    ]),
                )]),
            )])]),
        )]);
        assert_eq!(read_content(&parts).ok(), Some("hello".to_owned()));
        let empty = object(vec![(
            "choices",
            Value::Array(vec![object(vec![("message", object(vec![]))])]),
        )]);
        assert_eq!(
            read_content(&empty).err().map(|error| error.message),
            Some("response carried no assistant content".to_owned())
        );
        assert_eq!(
            read_content(&object(vec![]))
                .err()
                .map(|error| error.message),
            Some("response carried no choices".to_owned())
        );
    }

    #[test]
    fn usage_reads_only_finite_numbers() {
        let payload = object(vec![(
            "usage",
            object(vec![
                ("prompt_tokens", num(10.0)),
                ("completion_tokens", num(4.0)),
            ]),
        )]);
        assert_eq!(
            read_usage(&payload),
            Some(CompletionUsage {
                input_tokens: Some(10.0),
                output_tokens: Some(4.0)
            })
        );
        assert_eq!(read_usage(&object(vec![])), None);
        let partial = object(vec![(
            "usage",
            object(vec![("prompt_tokens", Value::String("10".to_owned()))]),
        )]);
        assert_eq!(read_usage(&partial), None);
    }

    fn turn_of(message: &str) -> Result<Turn, LlmError> {
        let payload =
            serde_json::from_str::<Value>(&format!(r#"{{"choices":[{{"message":{message}}}]}}"#))
                .unwrap_or(Value::Null);

        read_turn(&payload)
    }

    #[test]
    fn a_turn_reads_text_and_calls_in_order() {
        let turn = turn_of(
            r#"{"content":"thinking","tool_calls":[
                {"id":"a","function":{"name":"one","arguments":"{\"k\":1}"}},
                {"id":"b","function":{"name":"two","arguments":"{}"}}]}"#,
        )
        .unwrap_or_else(|e| panic!("{e}"));

        assert_eq!(turn.text, "thinking");
        assert_eq!(
            turn.calls
                .iter()
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>(),
            ["one", "two"]
        );
        assert_eq!(turn.calls[0].args, object(vec![("k", num(1.0))]));
    }

    #[test]
    fn a_call_without_an_id_gets_a_positional_one() {
        let turn = turn_of(r#"{"tool_calls":[{"function":{"name":"one","arguments":"{}"}}]}"#)
            .unwrap_or_else(|e| panic!("{e}"));

        assert_eq!(turn.calls[0].id, "call_0");
    }

    #[test]
    fn arguments_may_arrive_as_an_object_or_not_at_all() {
        let turn = turn_of(
            r#"{"tool_calls":[
                {"id":"a","function":{"name":"one","arguments":{"k":"v"}}},
                {"id":"b","function":{"name":"two"}}]}"#,
        )
        .unwrap_or_else(|e| panic!("{e}"));

        assert_eq!(
            turn.calls[0].args,
            object(vec![("k", Value::String("v".to_owned()))])
        );
        assert_eq!(turn.calls[1].args, Value::Object(Map::new()));
    }

    #[test]
    fn unparseable_arguments_are_kept_as_text() {
        let turn =
            turn_of(r#"{"tool_calls":[{"id":"a","function":{"name":"one","arguments":"{oops"}}]}"#)
                .unwrap_or_else(|e| panic!("{e}"));

        assert_eq!(turn.calls[0].args, Value::String("{oops".to_owned()));
    }

    #[test]
    fn a_turn_without_choices_or_a_function_name_is_an_error() {
        assert_eq!(
            read_turn(&object(vec![])).err().map(|e| e.message),
            Some("response carried no choices".to_owned())
        );
        assert_eq!(
            turn_of(r#"{"tool_calls":[{"id":"a","function":{}}]}"#)
                .err()
                .map(|e| e.message),
            Some("tool call carried no function name".to_owned())
        );
    }

    struct Scripted {
        status: u16,
        body: String,
    }

    fn ok(body: &str) -> Scripted {
        Scripted {
            status: 200,
            body: body.to_owned(),
        }
    }

    fn call_turn(calls: &[(&str, &str, &str)]) -> String {
        let items: Vec<String> = calls
            .iter()
            .map(|(id, name, args)| {
                let args = args.replace('\\', "\\\\").replace('"', "\\\"");

                format!(
                    r#"{{"id":"{id}","type":"function","function":{{"name":"{name}","arguments":"{args}"}}}}"#
                )
            })
            .collect();

        format!(
            r#"{{"choices":[{{"message":{{"role":"assistant","content":null,"tool_calls":[{}]}}}}],"usage":{{"prompt_tokens":10,"completion_tokens":4}}}}"#,
            items.join(",")
        )
    }

    fn text_turn(text: &str) -> String {
        format!(
            r#"{{"choices":[{{"message":{{"role":"assistant","content":"{text}"}}}}],"usage":{{"prompt_tokens":6,"completion_tokens":2}}}}"#
        )
    }

    async fn serve(script: Vec<Scripted>) -> String {
        crate::service::tls::install_crypto_provider();

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
        let script = Arc::new(Mutex::new(VecDeque::from(script)));

        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    return;
                };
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

                    let next = script.lock().ok().and_then(|mut g| g.pop_front());
                    let Some(next) = next else {
                        return;
                    };

                    let res = format!(
                        "HTTP/1.1 {} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                        next.status,
                        next.body.len(),
                        next.body
                    );

                    let _ = sock.write_all(res.as_bytes()).await;
                    let _ = sock.shutdown().await;
                });
            }
        });

        format!("http://127.0.0.1:{port}")
    }

    #[tokio::test]
    async fn the_probe_reports_whether_the_model_called_the_tool() {
        let url = serve(vec![
            ok(&call_turn(&[("c1", "ping", "{}")])),
            ok(&text_turn("pong")),
            Scripted {
                status: 400,
                body: r#"{"error":"no tools here"}"#.to_owned(),
            },
        ])
        .await;
        let transport = OpenAiTransport::connect(&url, None).unwrap_or_else(|e| panic!("{e}"));

        assert!(matches!(
            probe_chat_tools(&transport, "m1", 5000).await,
            Ok(Probe { called: true })
        ));
        assert!(matches!(
            probe_chat_tools(&transport, "m1", 5000).await,
            Ok(Probe { called: false })
        ));

        let msg = probe_chat_tools(&transport, "m1", 5000)
            .await
            .err()
            .map(|e| e.message)
            .unwrap_or_default();

        assert!(msg.contains("HTTP 400: no tools here"), "{msg}");
    }
}
