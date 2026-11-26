use std::collections::VecDeque;
use std::sync::Arc;

use serde_json::Value;

use crate::agent::{Event, Session, SessionSpec, ToolReply, ToolSpec};
use crate::llm::openai::{OpenAiTransport, Turn, read_turn, read_usage};
use crate::llm::{CompletionUsage, LlmError, TransportFuture};
use bfm_core::json::{obj, s};

pub struct TurnRequest<'a> {
    pub model: &'a str,
    pub msgs: &'a [Value],
    pub tools: &'a [ToolSpec],
    pub timeout_ms: u64,
}

/// Where a session's next assistant turn comes from: the history and tools in
/// Chat Completions shape in, one turn out.
pub trait TurnSource: Send + Sync {
    fn turn<'a>(
        &'a self,
        req: TurnRequest<'a>,
    ) -> TransportFuture<'a, Result<(Turn, Option<CompletionUsage>), LlmError>>;
}

impl TurnSource for OpenAiTransport {
    fn turn<'a>(
        &'a self,
        req: TurnRequest<'a>,
    ) -> TransportFuture<'a, Result<(Turn, Option<CompletionUsage>), LlmError>> {
        Box::pin(async move {
            let body = chat_body(req.model, req.msgs, req.tools);
            let payload = self.post_json(body, req.timeout_ms, None).await?;

            Ok((read_turn(&payload)?, read_usage(&payload)))
        })
    }
}

pub struct ChatSession {
    transport: Arc<dyn TurnSource>,
    model: String,
    timeout_ms: u64,
    tools: Vec<ToolSpec>,
    msgs: Vec<Value>,
    queue: VecDeque<Event>,
    waiting: Vec<String>,
    due: bool,
    done: bool,
    closed: bool,
}

impl ChatSession {
    #[must_use]
    pub fn new(
        spec: SessionSpec,
        transport: Arc<dyn TurnSource>,
        model: String,
        timeout_ms: u64,
    ) -> Self {
        Self {
            transport,
            model,
            timeout_ms,
            tools: spec.tools,
            msgs: vec![text_msg("system", &spec.system)],
            queue: VecDeque::new(),
            waiting: Vec::new(),
            due: false,
            done: false,
            closed: false,
        }
    }

    fn open(&self) -> Result<(), LlmError> {
        if self.closed {
            return Err(LlmError::message("chat session is closed"));
        }

        Ok(())
    }

    fn take(&mut self, turn: Turn, usage: Option<CompletionUsage>) {
        self.due = false;

        if let Some(u) = usage {
            self.queue.push_back(Event::Usage(u));
        }

        if !turn.text.is_empty() {
            self.queue.push_back(Event::Text(turn.text.clone()));
        }

        if turn.calls.is_empty() {
            self.done = true;
            self.queue.push_back(Event::Done);

            return;
        }

        self.msgs.push(assistant_msg(&turn));

        for call in turn.calls {
            self.waiting.push(call.id.clone());
            self.queue.push_back(Event::ToolCall {
                id: call.id,
                name: call.name,
                args: call.args,
            });
        }
    }
}

impl Session for ChatSession {
    fn send<'a>(&'a mut self, prompt: String) -> TransportFuture<'a, Result<(), LlmError>> {
        Box::pin(async move {
            self.open()?;
            self.msgs.push(text_msg("user", &prompt));
            self.due = true;

            Ok(())
        })
    }

    fn next<'a>(&'a mut self) -> TransportFuture<'a, Result<Event, LlmError>> {
        Box::pin(async move {
            self.open()?;

            if let Some(ev) = self.queue.pop_front() {
                return Ok(ev);
            }

            if self.done {
                return Ok(Event::Done);
            }

            if !self.waiting.is_empty() {
                return Err(LlmError::message("tool calls are still awaiting replies"));
            }

            if !self.due {
                return Err(LlmError::message("nothing was sent to the model"));
            }

            let (turn, usage) = self
                .transport
                .turn(TurnRequest {
                    model: &self.model,
                    msgs: &self.msgs,
                    tools: &self.tools,
                    timeout_ms: self.timeout_ms,
                })
                .await?;

            self.take(turn, usage);

            self.queue
                .pop_front()
                .ok_or_else(|| LlmError::message("the model returned an empty turn"))
        })
    }

    fn reply<'a>(
        &'a mut self,
        id: &'a str,
        res: ToolReply,
    ) -> TransportFuture<'a, Result<(), LlmError>> {
        Box::pin(async move {
            self.open()?;

            let Some(pos) = self.waiting.iter().position(|w| w == id) else {
                return Err(LlmError::message(format!(
                    "no tool call {id} is awaiting a reply"
                )));
            };

            self.waiting.remove(pos);

            let text = if res.ok {
                res.text
            } else {
                format!("error: {}", res.text)
            };

            self.msgs.push(obj(vec![
                ("role", s("tool")),
                ("tool_call_id", s(id)),
                ("content", s(&text)),
            ]));

            if self.waiting.is_empty() {
                self.due = true;
            }

            Ok(())
        })
    }

    fn interrupt<'a>(&'a mut self) -> TransportFuture<'a, ()> {
        Box::pin(async move {
            self.closed = true;
            self.queue.clear();
        })
    }
}

pub struct Probe {
    pub called: bool,
}

pub async fn probe(
    transport: &OpenAiTransport,
    model: &str,
    timeout_ms: u64,
) -> Result<Probe, LlmError> {
    let tool = ToolSpec {
        name: "ping".to_owned(),
        desc: "Reply to a connectivity check.".to_owned(),
        schema: obj(vec![
            ("type", s("object")),
            ("properties", obj(Vec::new())),
            ("additionalProperties", Value::Bool(false)),
        ]),
    };
    let msgs = vec![text_msg("user", "Call the ping tool.")];
    let payload = transport
        .post_json(chat_body(model, &msgs, &[tool]), timeout_ms, None)
        .await?;
    let turn = read_turn(&payload)?;

    Ok(Probe {
        called: !turn.calls.is_empty(),
    })
}

fn chat_body(model: &str, msgs: &[Value], tools: &[ToolSpec]) -> Value {
    let mut entries = vec![
        ("model".to_owned(), s(model)),
        ("messages".to_owned(), Value::Array(msgs.to_vec())),
    ];

    if !tools.is_empty() {
        entries.push((
            "tools".to_owned(),
            Value::Array(tools.iter().map(tool_json).collect()),
        ));
        entries.push(("tool_choice".to_owned(), s("auto")));
    }

    Value::Object(entries.into_iter().collect())
}

pub(crate) fn tool_json(t: &ToolSpec) -> Value {
    obj(vec![
        ("type", s("function")),
        (
            "function",
            obj(vec![
                ("name", s(&t.name)),
                ("description", s(&t.desc)),
                ("parameters", t.schema.clone()),
            ]),
        ),
    ])
}

fn assistant_msg(turn: &Turn) -> Value {
    let content = if turn.text.is_empty() {
        Value::Null
    } else {
        s(&turn.text)
    };
    let calls = turn
        .calls
        .iter()
        .map(|c| {
            let args = match &c.args {
                Value::String(_) => "{}".to_owned(),
                other => other.to_string(),
            };

            obj(vec![
                ("id", s(&c.id)),
                ("type", s("function")),
                (
                    "function",
                    obj(vec![("name", s(&c.name)), ("arguments", s(&args))]),
                ),
            ])
        })
        .collect();

    obj(vec![
        ("role", s("assistant")),
        ("content", content),
        ("tool_calls", Value::Array(calls)),
    ])
}

fn text_msg(role: &str, content: &str) -> Value {
    obj(vec![("role", s(role)), ("content", s(content))])
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::time::Duration;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use crate::agent::{Limits, Outcome, Tool, ToolSet, run};

    use super::*;

    struct Scripted {
        status: u16,
        body: String,
        delay_ms: u64,
    }

    fn ok(body: &str) -> Scripted {
        Scripted {
            status: 200,
            body: body.to_owned(),
            delay_ms: 0,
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

    async fn serve(script: Vec<Scripted>) -> (String, Arc<Mutex<Vec<String>>>) {
        bfm_service::tls::install_crypto_provider();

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

                    let req = String::from_utf8_lossy(&buf).into_owned();
                    let body = req.split("\r\n\r\n").nth(1).unwrap_or("").to_owned();

                    if let Ok(mut g) = log.lock() {
                        g.push(body);
                    }

                    let next = script.lock().ok().and_then(|mut g| g.pop_front());
                    let Some(next) = next else {
                        return;
                    };

                    tokio::time::sleep(Duration::from_millis(next.delay_ms)).await;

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

        (format!("http://127.0.0.1:{port}"), seen)
    }

    fn tool(name: &str) -> ToolSpec {
        ToolSpec {
            name: name.to_owned(),
            desc: format!("{name} tool"),
            schema: serde_json::from_str::<Value>(
                r#"{"type":"object","properties":{"text":{"type":"string"}},"required":["text"],"additionalProperties":false}"#,
            )
            .unwrap_or(Value::Null),
        }
    }

    fn session(url: &str, tools: Vec<ToolSpec>) -> ChatSession {
        let transport = OpenAiTransport::connect(url, None).unwrap_or_else(|e| panic!("{e}"));

        ChatSession::new(
            SessionSpec {
                system: "be brief".to_owned(),
                tools,
            },
            Arc::new(transport),
            "m1".to_owned(),
            5000,
        )
    }

    fn body_of(seen: &Arc<Mutex<Vec<String>>>, i: usize) -> Value {
        let raw = seen
            .lock()
            .ok()
            .and_then(|g| g.get(i).cloned())
            .unwrap_or_default();

        serde_json::from_str::<Value>(&raw).unwrap_or(Value::Null)
    }

    fn names(v: &Value, key: &str) -> Vec<String> {
        v.get(key)
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|m| m.get("role").and_then(Value::as_str))
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    }

    #[tokio::test]
    async fn a_tool_turn_then_a_text_turn_maps_to_events_and_history() {
        let (url, seen) = serve(vec![
            ok(&call_turn(&[
                ("c1", "add", r#"{"text":"a"}"#),
                ("c2", "add", r#"{"text":"b"}"#),
            ])),
            ok(&text_turn("all done")),
        ])
        .await;
        let mut ses = session(&url, vec![tool("add")]);

        ses.send("hello".to_owned())
            .await
            .unwrap_or_else(|e| panic!("{e}"));

        let usage = ses.next().await.unwrap_or(Event::Done);

        assert_eq!(
            usage,
            Event::Usage(CompletionUsage {
                input_tokens: Some(10.0),
                output_tokens: Some(4.0)
            })
        );

        let first = ses.next().await.unwrap_or(Event::Done);
        let second = ses.next().await.unwrap_or(Event::Done);

        assert!(matches!(&first, Event::ToolCall { id, name, .. } if id == "c1" && name == "add"));
        assert!(matches!(&second, Event::ToolCall { id, .. } if id == "c2"));

        for id in ["c1", "c2"] {
            ses.reply(
                id,
                ToolReply {
                    ok: id == "c1",
                    text: format!("r-{id}"),
                },
            )
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        }

        let mut rest = Vec::new();

        for _ in 0..3 {
            rest.push(ses.next().await.unwrap_or(Event::Done));
        }

        assert!(matches!(rest[0], Event::Usage(_)));
        assert_eq!(rest[1], Event::Text("all done".to_owned()));
        assert_eq!(rest[2], Event::Done);

        let one = body_of(&seen, 0);
        let two = body_of(&seen, 1);

        assert_eq!(names(&one, "messages"), ["system", "user"]);
        assert_eq!(one.get("tool_choice").and_then(Value::as_str), Some("auto"));
        assert_eq!(
            one.get("tools")
                .and_then(Value::as_array)
                .and_then(|t| t.first())
                .and_then(|t| t.get("function"))
                .and_then(|f| f.get("name"))
                .and_then(Value::as_str),
            Some("add")
        );
        assert_eq!(
            names(&two, "messages"),
            ["system", "user", "assistant", "tool", "tool"]
        );

        let msgs = two
            .get("messages")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();

        assert_eq!(
            msgs[3].get("tool_call_id").and_then(Value::as_str),
            Some("c1")
        );
        assert_eq!(msgs[3].get("content").and_then(Value::as_str), Some("r-c1"));
        assert_eq!(
            msgs[4].get("content").and_then(Value::as_str),
            Some("error: r-c2")
        );
        assert_eq!(
            msgs[2]
                .get("tool_calls")
                .and_then(Value::as_array)
                .map(Vec::len),
            Some(2)
        );
    }

    #[test]
    fn a_session_without_tools_sends_only_model_and_messages() {
        let msgs = vec![text_msg("user", "hi")];
        let body = chat_body("m1", &msgs, &[]);
        let keys: Vec<&str> = body
            .as_object()
            .map(|o| o.iter().map(|(k, _)| k.as_str()).collect())
            .unwrap_or_default();

        assert_eq!(keys, ["model", "messages"]);
    }

    #[tokio::test]
    async fn malformed_arguments_reach_the_loop_as_a_non_object() {
        let (url, _) = serve(vec![ok(&call_turn(&[("c1", "add", "{not json")]))]).await;
        let mut ses = session(&url, vec![tool("add")]);

        ses.send("go".to_owned())
            .await
            .unwrap_or_else(|e| panic!("{e}"));

        let _ = ses.next().await;
        let ev = ses.next().await.unwrap_or(Event::Done);

        assert!(matches!(
            ev,
            Event::ToolCall { args: Value::String(ref raw), .. } if raw == "{not json"
        ));
    }

    #[tokio::test]
    async fn blank_arguments_are_an_empty_object() {
        let (url, _) = serve(vec![ok(&call_turn(&[("c1", "ping", "")]))]).await;
        let mut ses = session(&url, vec![tool("ping")]);

        ses.send("go".to_owned())
            .await
            .unwrap_or_else(|e| panic!("{e}"));

        let _ = ses.next().await;
        let ev = ses.next().await.unwrap_or(Event::Done);

        assert!(matches!(
            ev,
            Event::ToolCall { args: Value::Object(ref o), .. } if o.is_empty()
        ));
    }

    #[tokio::test]
    async fn a_server_that_rejects_tools_fails_with_its_status_and_body() {
        let (url, _) = serve(vec![Scripted {
            status: 400,
            body: r#"{"error":{"message":"tools are not supported"}}"#.to_owned(),
            delay_ms: 0,
        }])
        .await;
        let mut ses = session(&url, vec![tool("add")]);

        ses.send("go".to_owned())
            .await
            .unwrap_or_else(|e| panic!("{e}"));

        let msg = ses
            .next()
            .await
            .err()
            .map(|e| e.message)
            .unwrap_or_default();

        assert!(msg.contains("HTTP 400"), "{msg}");
        assert!(msg.contains("tools are not supported"), "{msg}");
    }

    #[tokio::test]
    async fn protocol_misuse_is_an_error() {
        let (url, _) = serve(vec![ok(&call_turn(&[("c1", "add", r#"{"text":"a"}"#)]))]).await;
        let mut ses = session(&url, vec![tool("add")]);

        assert!(ses.next().await.is_err());

        ses.send("go".to_owned())
            .await
            .unwrap_or_else(|e| panic!("{e}"));

        let _ = ses.next().await;
        let _ = ses.next().await;

        assert!(ses.next().await.is_err());
        assert!(
            ses.reply(
                "nope",
                ToolReply {
                    ok: true,
                    text: String::new()
                }
            )
            .await
            .is_err()
        );
    }

    #[tokio::test]
    async fn interrupt_closes_the_session() {
        let (url, _) = serve(Vec::new()).await;
        let mut ses = session(&url, vec![tool("add")]);

        ses.interrupt().await;

        assert!(ses.send("go".to_owned()).await.is_err());
        assert!(ses.next().await.is_err());
    }

    #[tokio::test]
    async fn a_dropped_next_leaves_the_session_usable() {
        let (url, seen) = serve(vec![
            Scripted {
                status: 200,
                body: text_turn("late"),
                delay_ms: 400,
            },
            ok(&text_turn("on time")),
        ])
        .await;
        let mut ses = session(&url, vec![tool("add")]);

        ses.send("go".to_owned())
            .await
            .unwrap_or_else(|e| panic!("{e}"));

        let dropped = tokio::time::timeout(Duration::from_millis(60), ses.next()).await;

        assert!(dropped.is_err());

        let mut events = Vec::new();

        for _ in 0..3 {
            events.push(ses.next().await.unwrap_or(Event::Done));
        }

        assert!(events.contains(&Event::Text("on time".to_owned())));
        assert_eq!(seen.lock().map(|g| g.len()).unwrap_or(0), 2);
    }

    #[tokio::test]
    async fn the_loop_finishes_over_a_chat_session() {
        let (url, _) = serve(vec![
            ok(&call_turn(&[("c1", "add", r#"{"text":"x"}"#)])),
            ok(&text_turn("done")),
        ])
        .await;
        let spec = tool("add");
        let tools: ToolSet<Vec<String>> = ToolSet::new(vec![Tool::new(
            spec.clone(),
            false,
            |draft: &mut Vec<String>, args: &Value| {
                let text = args.get("text").and_then(Value::as_str).unwrap_or_default();

                draft.push(text.to_owned());

                Ok("added".to_owned())
            },
        )]);
        let mut ses = session(&url, vec![spec]);
        let cfg = Limits {
            max_steps: 4,
            deadline_ms: 5000,
            max_consecutive_errors: 2,
        };

        let out = run(&mut ses, &tools, Vec::new(), "go".to_owned(), &cfg, None).await;

        match out {
            Outcome::Finished {
                draft,
                usage,
                steps,
            } => {
                assert_eq!(draft, ["x"]);
                assert_eq!(usage.input_tokens, Some(16.0));
                assert_eq!(steps.len(), 1);
            }
            Outcome::Failed { reason, .. } => panic!("{reason:?}"),
        }
    }

    #[tokio::test]
    async fn the_probe_reports_whether_the_model_called_the_tool() {
        let (url, _) = serve(vec![
            ok(&call_turn(&[("c1", "ping", "{}")])),
            ok(&text_turn("pong")),
            Scripted {
                status: 400,
                body: r#"{"error":"no tools here"}"#.to_owned(),
                delay_ms: 0,
            },
        ])
        .await;
        let transport = OpenAiTransport::connect(&url, None).unwrap_or_else(|e| panic!("{e}"));

        assert!(matches!(
            probe(&transport, "m1", 5000).await,
            Ok(Probe { called: true })
        ));
        assert!(matches!(
            probe(&transport, "m1", 5000).await,
            Ok(Probe { called: false })
        ));

        let msg = probe(&transport, "m1", 5000)
            .await
            .err()
            .map(|e| e.message)
            .unwrap_or_default();

        assert!(msg.contains("HTTP 400: no tools here"), "{msg}");
    }
}
