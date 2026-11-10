use std::collections::VecDeque;
use std::sync::Arc;

use memory_core::js_json::JsonValue;

use crate::agent::{Event, Session, SessionSpec, ToolReply, ToolSpec};
use crate::llm::chatgpt::{ChatGptTransport, Reply, item, obj, request_body, s};
use crate::llm::{LlmError, TransportFuture};

pub struct ResponsesSession {
    transport: Arc<ChatGptTransport>,
    model: String,
    timeout_ms: u64,
    system: String,
    tools: Vec<ToolSpec>,
    input: Vec<JsonValue>,
    queue: VecDeque<Event>,
    waiting: Vec<String>,
    due: bool,
    done: bool,
    closed: bool,
}

impl ResponsesSession {
    #[must_use]
    pub fn new(
        spec: SessionSpec,
        transport: Arc<ChatGptTransport>,
        model: String,
        timeout_ms: u64,
    ) -> Self {
        Self {
            transport,
            model,
            timeout_ms,
            system: spec.system,
            tools: spec.tools,
            input: Vec::new(),
            queue: VecDeque::new(),
            waiting: Vec::new(),
            due: false,
            done: false,
            closed: false,
        }
    }

    fn open(&self) -> Result<(), LlmError> {
        if self.closed {
            return Err(LlmError::message("responses session is closed"));
        }

        Ok(())
    }

    fn take(&mut self, reply: Reply) {
        self.due = false;

        if let Some(u) = reply.usage {
            self.queue.push_back(Event::Usage(u));
        }

        if !reply.text.is_empty() {
            self.queue.push_back(Event::Text(reply.text.clone()));
        }

        if reply.calls.is_empty() {
            self.done = true;
            self.queue.push_back(Event::Done);

            return;
        }

        if !reply.text.is_empty() {
            self.input.push(item("assistant", &reply.text));
        }

        for call in reply.calls {
            let args = match &call.args {
                JsonValue::String(_) => "{}".to_owned(),
                other => other.to_json_string(),
            };

            self.input.push(obj(vec![
                ("type", s("function_call")),
                ("call_id", s(&call.id)),
                ("name", s(&call.name)),
                ("arguments", s(&args)),
            ]));
            self.waiting.push(call.id.clone());
            self.queue.push_back(Event::ToolCall {
                id: call.id,
                name: call.name,
                args: call.args,
            });
        }
    }
}

impl Session for ResponsesSession {
    fn send<'a>(&'a mut self, prompt: String) -> TransportFuture<'a, Result<(), LlmError>> {
        Box::pin(async move {
            self.open()?;
            self.input.push(item("user", &prompt));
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

            let body = request_body(&self.model, &self.system, &self.input, &self.tools);
            let reply = self.transport.call(&body, self.timeout_ms, None).await?;

            self.take(reply);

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

            self.input.push(obj(vec![
                ("type", s("function_call_output")),
                ("call_id", s(id)),
                ("output", s(&text)),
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

#[cfg(test)]
mod tests {
    use crate::agent::{Limits, Outcome, Tool, ToolSet, run};
    use crate::llm::CompletionUsage;
    use crate::llm::chatgpt::testing::{Counting, body_of, calls, done, ok, serve, transport};

    use super::*;

    fn spec(name: &str) -> ToolSpec {
        ToolSpec {
            name: name.to_owned(),
            desc: format!("{name} tool"),
            schema: JsonValue::from_json_str(
                r#"{"type":"object","properties":{"text":{"type":"string"}},"required":["text"],"additionalProperties":false}"#,
            )
            .unwrap_or(JsonValue::Null),
        }
    }

    fn session(url: &str, tools: Vec<ToolSpec>) -> ResponsesSession {
        ResponsesSession::new(
            SessionSpec {
                system: "be brief".to_owned(),
                tools,
            },
            Arc::new(transport(url, Counting::new())),
            "gpt-x".to_owned(),
            5000,
        )
    }

    fn kinds(v: &JsonValue) -> Vec<String> {
        v.get("input")
            .and_then(JsonValue::as_array)
            .map(|a| {
                a.iter()
                    .map(|m| {
                        m.get("type")
                            .or_else(|| m.get("role"))
                            .and_then(JsonValue::as_str)
                            .unwrap_or("")
                            .to_owned()
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    #[tokio::test]
    async fn a_tool_turn_then_a_text_turn_maps_to_events_and_replayed_items() {
        let (url, seen) = serve(vec![
            ok(calls(&[
                ("c1", "add", r#"{"text":"a"}"#),
                ("c2", "add", r#"{"text":"b"}"#),
            ])),
            ok(done("all done", 6, 2)),
        ])
        .await;
        let mut ses = session(&url, vec![spec("add")]);

        ses.send("hello".to_owned())
            .await
            .unwrap_or_else(|e| panic!("{e}"));

        assert_eq!(
            ses.next().await.unwrap_or(Event::Done),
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

        assert_eq!(kinds(&one), ["user"]);
        assert_eq!(
            kinds(&two),
            [
                "user",
                "function_call",
                "function_call",
                "function_call_output",
                "function_call_output"
            ]
        );
        assert_eq!(
            one.get("instructions").and_then(JsonValue::as_str),
            Some("be brief")
        );

        let items = two
            .get("input")
            .and_then(JsonValue::as_array)
            .map(<[JsonValue]>::to_vec)
            .unwrap_or_default();

        assert_eq!(
            items[3].get("output").and_then(JsonValue::as_str),
            Some("r-c1")
        );
        assert_eq!(
            items[4].get("output").and_then(JsonValue::as_str),
            Some("error: r-c2")
        );
        assert_eq!(
            items[1].get("call_id").and_then(JsonValue::as_str),
            Some("c1")
        );
    }

    #[tokio::test]
    async fn the_loop_finishes_over_a_responses_session() {
        let (url, _) = serve(vec![
            ok(calls(&[("c1", "add", r#"{"text":"x"}"#)])),
            ok(done("done", 6, 2)),
        ])
        .await;
        let sp = spec("add");
        let tools: ToolSet<Vec<String>> = ToolSet::new(vec![Tool::new(
            sp.clone(),
            false,
            |draft: &mut Vec<String>, args: &JsonValue| {
                let text = args
                    .get("text")
                    .and_then(JsonValue::as_str)
                    .unwrap_or_default();

                draft.push(text.to_owned());

                Ok("added".to_owned())
            },
        )]);
        let mut ses = session(&url, vec![sp]);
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
    async fn protocol_misuse_and_interrupt_are_errors() {
        let (url, _) = serve(vec![ok(calls(&[("c1", "add", r#"{"text":"a"}"#)]))]).await;
        let mut ses = session(&url, vec![spec("add")]);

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

        ses.interrupt().await;

        assert!(ses.send("go".to_owned()).await.is_err());
        assert!(ses.next().await.is_err());
    }
}
