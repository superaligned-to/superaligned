//! The LLM seam: one client, five transports, two tiers.
//!
//! Call sites ask for `fast` or `deep` and never name a model, so switching
//! between the Codex CLI and any Chat Completions endpoint is a config edit
//! rather than a sweep through the tree. The in-flight cap lives here rather
//! than in the transport because the observe operation is caller-driven: an
//! agent looping on observe would otherwise spawn one subprocess per flush
//! until the host runs out.
//!
//! The transports are [`openai`] (Chat Completions over HTTP) and the CLI
//! backends [`codex`], [`claude`] and [`opencode`], each spawned per call
//! (the last two through the shared [`cli`] plumbing); [`select`] is the one
//! place that turns configuration into a transport, so `serve` and `doctor`
//! cannot end up disagreeing about which provider is in use.

pub mod chatgpt;
pub mod chatgpt_auth;
pub mod claude;
pub mod cli;
pub mod codex;
pub mod openai;
pub mod opencode;
pub mod select;

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};

use bfm_core::js_json::JsonValue;
use bfm_core::js_text::{is_js_whitespace, js_trim};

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

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CompletionUsage {
    pub input_tokens: Option<f64>,
    pub output_tokens: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CompletionResult {
    pub content: String,
    pub usage: Option<CompletionUsage>,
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

/// The failure shape shared by the client and its transports. Callers either
/// act on the message (observe queues it) or retry by policy
/// (embeddings); the message is what they surface, so the variants stay coarse.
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

/// The schema-validation failure: the message and the raw text it came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SchemaValidationError {
    pub message: String,
    pub raw: String,
}

impl SchemaValidationError {
    #[must_use]
    pub fn new(message: impl Into<String>, raw: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            raw: raw.into(),
        }
    }
}

impl std::fmt::Display for SchemaValidationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for SchemaValidationError {}

/// `extractJson`: the model's answer with its optional code fence removed,
/// falling back to the outermost braces. `Err` carries the raw text.
pub fn extract_json(raw: &str) -> Result<JsonValue, SchemaValidationError> {
    let text = js_trim(raw);
    let candidate = match fenced_json(text) {
        Some(inner) => js_trim(inner),
        None => text,
    };
    if let Some(value) = parse_json_value(candidate) {
        return Ok(value);
    }
    if let (Some(start), Some(end)) = (candidate.find('{'), candidate.rfind('}'))
        && start < end
        && let Some(value) = parse_json_value(&candidate[start..=end])
    {
        return Ok(value);
    }
    Err(SchemaValidationError::new(
        "model response contained no parseable JSON",
        raw,
    ))
}

/// ```` ```(?:json)?\s*([\s\S]{0,200000}?)``` ````: the first fenced block, its
/// leading whitespace dropped, bounded to 200000 code units like the regex's
/// window.
fn fenced_json(text: &str) -> Option<&str> {
    let fence = text.find("```")?;
    let rest = &text[fence + 3..];
    let rest = rest.strip_prefix("json").unwrap_or(rest);
    let body = rest.trim_start_matches(is_js_whitespace);
    let end = body.find("```")?;
    Some(code_unit_window(&body[..end], 200_000))
}

/// The first `units` UTF-16 code units of `text` (a cut inside a surrogate
/// pair stops one unit short; the regex window would split it, and neither
/// case is representable as a Rust string).
fn code_unit_window(text: &str, units: usize) -> &str {
    let mut seen = 0usize;
    for (index, character) in text.char_indices() {
        if seen + character.len_utf16() > units {
            return &text[..index];
        }
        seen += character.len_utf16();
    }
    text
}

fn parse_json_value(text: &str) -> Option<JsonValue> {
    JsonValue::from_json_str(text).ok()
}

/// The transport contract: a request in, a completion or an [`LlmError`] out.
pub trait Transport: Send + Sync {
    fn complete<'a>(
        &'a self,
        request: TransportRequest,
    ) -> TransportFuture<'a, Result<CompletionResult, LlmError>>;

    fn session<'a>(
        &'a self,
        _request: SessionRequest,
    ) -> TransportFuture<'a, Result<Box<dyn crate::agent::Session>, LlmError>> {
        Box::pin(async {
            Err(LlmError::message(
                "extraction needs an OpenAI-compatible endpoint or the Codex CLI: set extraction_provider (openai, codex or chatgpt): this provider cannot run tool calls",
            ))
        })
    }
}

pub struct SessionRequest {
    pub spec: crate::agent::SessionSpec,
    pub model: String,
    pub job: Option<Job>,
    pub timeout_ms: u64,
}

/// A validator the client runs over a parsed answer. `parse` returns the
/// output as JSON (typed structs are the callers' business) or the joined
/// zod-shaped issue text.
pub trait Schema: Send + Sync {
    fn parse(&self, value: &JsonValue) -> Result<JsonValue, String>;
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

    #[must_use]
    pub fn for_job(job: Job, messages: Vec<ChatMessage>) -> Self {
        Self {
            job: Some(job),
            ..Self::new(Tier::Fast, messages)
        }
    }
}

/// The semaphore guarding in-flight calls: `limit` active, `max_queue`
/// waiting, anything beyond refused with the recorded message.
struct Semaphore {
    state: Mutex<SemaphoreState>,
    notify: tokio::sync::Notify,
}

struct SemaphoreState {
    active: usize,
    waiting: usize,
}

struct SemaphoreGuard<'a> {
    semaphore: &'a Semaphore,
}

impl Drop for SemaphoreGuard<'_> {
    fn drop(&mut self) {
        let mut state = lock(&self.semaphore.state);
        state.active -= 1;
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// What the client needs: the transport, the in-flight cap, and the models —
/// read per call, so a model renamed at runtime reaches the next request.
pub struct LlmOptions {
    pub transport: Arc<dyn Transport>,
    pub max_in_flight: usize,
    pub max_queue: usize,
    pub models: Box<dyn Fn() -> (String, String) + Send + Sync>,
}

/// The configured default deadline when a call site carries none.
pub const DEFAULT_TIMEOUT_MS: u64 = 60_000;

/// `createLlmClient`.
pub struct LlmClient {
    options: LlmOptions,
    semaphore: Semaphore,
}

impl LlmClient {
    /// `complete`: resolve the model, acquire the gate, drive the transport.
    pub async fn complete(&self, request: &CompleteRequest) -> Result<CompletionResult, LlmError> {
        let (fast, deep) = (self.options.models)();
        let model = match request.tier {
            Tier::Fast => fast,
            Tier::Deep => deep,
        };
        let guard = self.acquire().await?;
        let transport_request = TransportRequest {
            model,
            job: request.job,
            messages: request.messages.clone(),
            timeout_ms: request.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS),
            signal: request.signal.clone(),
        };
        let started = std::time::Instant::now();
        let result = self.options.transport.complete(transport_request).await;
        drop(guard);
        self.semaphore.notify.notify_waiters();
        let tier = [("tier", request.tier.as_str())];
        bfm_core::metrics::observe(
            "bfm_llm_request_duration_seconds",
            &tier,
            started.elapsed().as_secs_f64(),
        );
        match &result {
            Err(_) => bfm_core::metrics::add("bfm_llm_errors_total", &tier, 1.0),
            Ok(res) => {
                let usage = res.usage.as_ref();
                for (dir, n) in [
                    ("input", usage.and_then(|u| u.input_tokens)),
                    ("output", usage.and_then(|u| u.output_tokens)),
                ] {
                    if let Some(n) = n {
                        bfm_core::metrics::add(
                            "bfm_llm_tokens_total",
                            &[("tier", tier[0].1), ("direction", dir)],
                            n,
                        );
                    }
                }
            }
        }
        result
    }

    pub async fn open_session(
        &self,
        job: Job,
        spec: crate::agent::SessionSpec,
        timeout_ms: u64,
    ) -> Result<Box<dyn crate::agent::Session>, LlmError> {
        let model = (self.options.models)().0;

        self.options
            .transport
            .session(SessionRequest {
                spec,
                model,
                job: Some(job),
                timeout_ms,
            })
            .await
    }

    async fn acquire(&self) -> Result<SemaphoreGuard<'_>, LlmError> {
        loop {
            let notified = self.semaphore.notify.notified();
            {
                let mut state = lock(&self.semaphore.state);
                if state.active < self.options.max_in_flight {
                    state.active += 1;
                    return Ok(SemaphoreGuard {
                        semaphore: &self.semaphore,
                    });
                }
                if state.waiting >= self.options.max_queue {
                    return Err(LlmError::message(format!(
                        "inference queue is full ({} in flight, {} queued)",
                        state.active, state.waiting
                    )));
                }
                state.waiting += 1;
            }
            notified.await;
            let mut state = lock(&self.semaphore.state);
            state.waiting -= 1;
        }
    }

    /// `parseWithSchema`: one retry, then raise. A model that fails a schema
    /// twice is not going to succeed on the third attempt, and silently
    /// returning a default would let malformed extraction reach the write path.
    ///
    /// The failure is a plain [`LlmError`] whose message is Node's
    /// `SchemaValidationError` text: callers surface `err.message`, so the
    /// message is the contract.
    pub async fn parse_with_schema(
        &self,
        request: &CompleteRequest,
        schema: &dyn Schema,
    ) -> Result<JsonValue, LlmError> {
        let mut last = String::new();
        for _attempt in 0..2 {
            let result = self.complete(request).await?;
            last = result.content.clone();
            let Ok(parsed) = extract_json(&result.content) else {
                continue;
            };
            match schema.parse(&parsed) {
                Ok(value) => return Ok(value),
                Err(issues) => last = issues,
            }
        }
        Err(LlmError::message(format!(
            "model response failed schema validation twice: {last}"
        )))
    }

    /// `inFlight`.
    #[must_use]
    pub fn in_flight(&self) -> usize {
        lock(&self.semaphore.state).active
    }

    /// `queued`.
    #[must_use]
    pub fn queued(&self) -> usize {
        lock(&self.semaphore.state).waiting
    }

    /// `unknown tier: {json}` — the port keeps the shape even though the tier
    /// enum makes it unreachable from Rust call sites.
    #[must_use]
    pub fn unknown_tier_error(tier: &str) -> LlmError {
        LlmError::message(format!(
            "unknown tier: {}",
            JsonValue::String(tier.to_owned()).to_json_string()
        ))
    }
}

/// `createLlmClient`.
#[must_use]
pub fn create_llm_client(options: LlmOptions) -> LlmClient {
    LlmClient {
        options,
        semaphore: Semaphore {
            state: Mutex::new(SemaphoreState {
                active: 0,
                waiting: 0,
            }),
            notify: tokio::sync::Notify::new(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn extract_json_prefers_a_fenced_block_and_falls_back_to_braces() {
        assert_eq!(
            extract_json("```json\n{\"a\":1}\n```").ok(),
            Some(JsonValue::Object(vec![(
                "a".to_owned(),
                JsonValue::Number(1.0)
            )]))
        );
        assert_eq!(
            extract_json("preamble {\"a\": 1} trailing").ok(),
            Some(JsonValue::Object(vec![(
                "a".to_owned(),
                JsonValue::Number(1.0)
            )]))
        );
        assert!(extract_json("no json at all").is_err());
        assert_eq!(
            extract_json("```\n{\"b\":2}\n```").ok(),
            Some(JsonValue::Object(vec![(
                "b".to_owned(),
                JsonValue::Number(2.0)
            )]))
        );
    }

    struct ScriptedTransport {
        answers: Mutex<Vec<Result<CompletionResult, LlmError>>>,
        calls: AtomicUsize,
    }

    impl ScriptedTransport {
        fn new(answers: Vec<Result<CompletionResult, LlmError>>) -> Arc<Self> {
            Arc::new(Self {
                answers: Mutex::new(answers),
                calls: AtomicUsize::new(0),
            })
        }
    }

    impl Transport for ScriptedTransport {
        fn complete<'a>(
            &'a self,
            _request: TransportRequest,
        ) -> TransportFuture<'a, Result<CompletionResult, LlmError>> {
            Box::pin(async move {
                self.calls.fetch_add(1, Ordering::SeqCst);
                let mut answers = lock(&self.answers);
                if answers.is_empty() {
                    return Err(LlmError::message("no scripted answer left"));
                }
                answers.remove(0)
            })
        }
    }

    struct AnyObject;

    impl Schema for AnyObject {
        fn parse(&self, value: &JsonValue) -> Result<JsonValue, String> {
            match value {
                JsonValue::Object(_) => Ok(value.clone()),
                _ => Err("root: Expected object".to_owned()),
            }
        }
    }

    fn client_with(
        transport: Arc<dyn Transport>,
        max_in_flight: usize,
        max_queue: usize,
    ) -> LlmClient {
        create_llm_client(LlmOptions {
            transport,
            max_in_flight,
            max_queue,
            models: Box::new(|| ("fast-model".to_owned(), "deep-model".to_owned())),
        })
    }

    fn answer(content: &str) -> Result<CompletionResult, LlmError> {
        Ok(CompletionResult {
            content: content.to_owned(),
            usage: None,
        })
    }

    #[tokio::test]
    async fn the_tier_resolves_the_model_and_the_retry_is_exactly_one() {
        let transport =
            ScriptedTransport::new(vec![answer("not json at all"), answer("{\"ok\":true}")]);
        let client = client_with(transport.clone(), 2, 8);
        let request = CompleteRequest::new(Tier::Fast, vec![user_message("hi")]);
        let value = client
            .parse_with_schema(&request, &AnyObject)
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(value.to_json_string(), "{\"ok\":true}");
        assert_eq!(transport.calls.load(Ordering::SeqCst), 2, "one retry");

        // Twice bad raises with the recorded sentence and the last issue text.
        let transport = ScriptedTransport::new(vec![answer("{\"a\":1}"), answer("{\"a\":2}")]);
        let client = client_with(transport.clone(), 2, 8);
        struct NeverOk;
        impl Schema for NeverOk {
            fn parse(&self, _value: &JsonValue) -> Result<JsonValue, String> {
                Err("facts.0.content: Expected string, received number".to_owned())
            }
        }
        let error = client
            .parse_with_schema(&request, &NeverOk)
            .await
            .err()
            .unwrap_or_else(|| panic!("refused"));
        assert_eq!(
            error.message,
            "model response failed schema validation twice: facts.0.content: Expected string, received number"
        );
        assert_eq!(transport.calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn the_gate_counts_in_flight_and_refuses_a_full_queue() {
        struct Pending;
        impl Transport for Pending {
            fn complete<'a>(
                &'a self,
                _request: TransportRequest,
            ) -> TransportFuture<'a, Result<CompletionResult, LlmError>> {
                Box::pin(async {
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                    answer("{\"ok\":true}")
                })
            }
        }
        let client = Arc::new(client_with(Arc::new(Pending), 1, 0));
        let request = CompleteRequest::new(Tier::Fast, vec![user_message("hi")]);
        let first = {
            let client = Arc::clone(&client);
            let request = request.clone();
            tokio::spawn(async move { client.complete(&request).await })
        };
        // Wait until the first call is in flight.
        while client.in_flight() == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        let error = client
            .complete(&request)
            .await
            .err()
            .unwrap_or_else(|| panic!("refused"));
        assert_eq!(
            error.message,
            "inference queue is full (1 in flight, 0 queued)"
        );
        let _ = first.await;
        assert_eq!(client.in_flight(), 0);
        assert_eq!(client.queued(), 0);
    }

    #[test]
    fn the_unknown_tier_message_keeps_the_json_shape() {
        assert_eq!(
            LlmClient::unknown_tier_error("warp").message,
            "unknown tier: \"warp\""
        );
    }
}
