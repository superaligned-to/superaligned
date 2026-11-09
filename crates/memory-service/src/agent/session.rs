use memory_core::js_json::JsonValue;

use crate::llm::{CompletionUsage, LlmError, TransportFuture};

use super::tool::ToolSpec;

#[derive(Clone, Debug, PartialEq)]
pub struct SessionSpec {
    pub system: String,
    pub tools: Vec<ToolSpec>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    ToolCall {
        id: String,
        name: String,
        args: JsonValue,
    },
    Text(String),
    Usage(CompletionUsage),
    Done,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ToolReply {
    pub ok: bool,
    pub text: String,
}

pub trait Session: Send {
    fn send<'a>(&'a mut self, prompt: String) -> TransportFuture<'a, Result<(), LlmError>>;

    fn next<'a>(&'a mut self) -> TransportFuture<'a, Result<Event, LlmError>>;

    fn reply<'a>(
        &'a mut self,
        id: &'a str,
        res: ToolReply,
    ) -> TransportFuture<'a, Result<(), LlmError>>;

    fn interrupt<'a>(&'a mut self) -> TransportFuture<'a, ()>;
}
