//! Minimal LLM client and provider probe for `bfm doctor`.
//!
//! Call sites ask for `fast` or `deep` and never name a model.
//! The transport is [`openai`] (Chat Completions over HTTP) or [`harness`] (a
//! coding harness CLI run headless); [`select`] turns configuration into a
//! transport.

pub mod harness;
pub mod openai;
pub mod select;

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde_json::Value;

/// A boxed transport future: the transports are async (HTTP, subprocess
/// supervision) and the trait stays object-safe without a helper crate.
pub type TransportFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Which model tier a call asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tier {
    Fast,
    Deep,
}

impl Tier {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fast => "fast",
            Self::Deep => "deep",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Job {
    Extraction,
    Judge,
}

impl Job {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Extraction => "extraction",
            Self::Judge => "judge",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChatRole {
    System,
    User,
    Assistant,
}

impl ChatRole {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::User => "user",
            Self::Assistant => "assistant",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatMessage {
    pub role: ChatRole,
    pub content: String,
}

#[must_use]
pub fn system_message(content: impl Into<String>) -> ChatMessage {
    ChatMessage {
        role: ChatRole::System,
        content: content.into(),
    }
}

#[must_use]
pub fn user_message(content: impl Into<String>) -> ChatMessage {
    ChatMessage {
        role: ChatRole::User,
        content: content.into(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletionResult {
    pub content: String,
}

/// What a transport is handed: the model this tier resolved to, the messages,
/// the deadline, and (when the caller has one) its cancellation signal.
#[derive(Clone, Debug)]
pub struct TransportRequest {
    pub model: String,
    pub job: Option<Job>,
    pub messages: Vec<ChatMessage>,
    pub timeout_ms: u64,
    pub signal: Option<tokio::sync::watch::Receiver<bool>>,
}

/// The failure shape shared by the client and its transports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LlmError {
    pub message: String,
}

impl LlmError {
    #[must_use]
    pub fn message(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl std::fmt::Display for LlmError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for LlmError {}

/// `extractJson`: the model's answer with its optional code fence removed,
/// falling back to the outermost braces.
#[must_use]
pub fn extract_json(raw: &str) -> Option<Value> {
    let text = raw.trim();
    let candidate = match fenced_json(text) {
        Some(inner) => inner.trim(),
        None => text,
    };
    if let Some(value) = parse_json_value(candidate) {
        return Some(value);
    }
    if let (Some(start), Some(end)) = (candidate.find('{'), candidate.rfind('}'))
        && start < end
        && let Some(value) = parse_json_value(&candidate[start..=end])
    {
        return Some(value);
    }
    None
}

/// The first fenced block, its leading whitespace dropped, bounded to 200000
/// chars.
fn fenced_json(text: &str) -> Option<&str> {
    let fence = text.find("```")?;
    let rest = &text[fence + 3..];
    let rest = rest.strip_prefix("json").unwrap_or(rest);
    let body = rest.trim_start_matches(char::is_whitespace);
    let end = body.find("```")?;
    Some(char_window(&body[..end], 200_000))
}

fn char_window(text: &str, n: usize) -> &str {
    match text.char_indices().nth(n) {
        Some((i, _)) => &text[..i],
        None => text,
    }
}

fn parse_json_value(text: &str) -> Option<Value> {
    serde_json::from_str::<Value>(text).ok()
}

/// The transport contract: a request in, a completion or an [`LlmError`] out.
pub trait Transport: Send + Sync {
    fn complete<'a>(
        &'a self,
        request: TransportRequest,
    ) -> TransportFuture<'a, Result<CompletionResult, LlmError>>;
}

/// A request in the client's vocabulary.
#[derive(Clone, Debug)]
pub struct CompleteRequest {
    pub tier: Tier,
    pub job: Option<Job>,
    pub messages: Vec<ChatMessage>,
    pub timeout_ms: Option<u64>,
    pub signal: Option<tokio::sync::watch::Receiver<bool>>,
}

impl CompleteRequest {
    #[must_use]
    pub fn new(tier: Tier, messages: Vec<ChatMessage>) -> Self {
        Self {
            tier,
            job: None,
            messages,
            timeout_ms: None,
            signal: None,
        }
    }
}

/// What the client needs: the transport and the models —
/// read per call, so a model renamed at runtime reaches the next request.
pub struct LlmOptions {
    pub transport: Arc<dyn Transport>,
    pub models: Box<dyn Fn() -> (String, String) + Send + Sync>,
}

/// The configured default deadline when a call site carries none.
pub const DEFAULT_TIMEOUT_MS: u64 = 60_000;

/// `createLlmClient`.
pub struct LlmClient {
    options: LlmOptions,
}

impl LlmClient {
    /// `complete`: resolve the model and drive the transport.
    pub async fn complete(&self, request: &CompleteRequest) -> Result<CompletionResult, LlmError> {
        let (fast, deep) = (self.options.models)();
        let model = match request.tier {
            Tier::Fast => fast,
            Tier::Deep => deep,
        };
        let transport_request = TransportRequest {
            model,
            job: request.job,
            messages: request.messages.clone(),
            timeout_ms: request.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS),
            signal: request.signal.clone(),
        };
        self.options.transport.complete(transport_request).await
    }
}

/// `createLlmClient`.
#[must_use]
pub fn create_llm_client(options: LlmOptions) -> LlmClient {
    LlmClient { options }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::json::num;

    #[test]
    fn extract_json_prefers_a_fenced_block_and_falls_back_to_braces() {
        assert_eq!(
            extract_json("```json\n{\"a\":1}\n```"),
            Some(Value::Object(
                vec![("a".to_owned(), num(1.0))].into_iter().collect()
            ))
        );
        assert_eq!(
            extract_json("preamble {\"a\": 1} trailing"),
            Some(Value::Object(
                vec![("a".to_owned(), num(1.0))].into_iter().collect()
            ))
        );
        assert_eq!(extract_json("no json at all"), None);
        assert_eq!(
            extract_json("```\n{\"b\":2}\n```"),
            Some(Value::Object(
                vec![("b".to_owned(), num(2.0))].into_iter().collect()
            ))
        );
    }
}
