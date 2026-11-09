pub mod chat;
pub mod jev;
pub mod openai;
pub mod rerank;
pub mod select;

use std::collections::HashSet;
use std::time::Duration;

use memory_core::js_json::JsonValue;
use memory_core::js_text::js_trim;

use crate::llm::openai::describe_failure;
use crate::llm::{CompletionUsage, LlmError, TransportFuture};

pub const MAX_LEVELS: usize = 10;
pub const DEFAULT_TIMEOUT_MS: u64 = 10_000;
pub const MAX_IN_FLIGHT: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Opt {
    pub label: String,
    pub description: Option<String>,
}

impl Opt {
    #[must_use]
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            description: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Question {
    Probability {
        name: String,
        instructions: String,
    },
    Choice {
        name: String,
        instructions: String,
        options: Vec<Opt>,
    },
    Score {
        name: String,
        instructions: String,
        levels: Vec<String>,
    },
}

impl Question {
    #[must_use]
    pub fn name(&self) -> &str {
        match self {
            Self::Probability { name, .. }
            | Self::Choice { name, .. }
            | Self::Score { name, .. } => name,
        }
    }

    #[must_use]
    pub fn instructions(&self) -> &str {
        match self {
            Self::Probability { instructions, .. }
            | Self::Choice { instructions, .. }
            | Self::Score { instructions, .. } => instructions,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Answer {
    Probability {
        p: f64,
    },
    Choice {
        label: String,
        confidence: Option<f64>,
        probs: Option<Vec<(String, f64)>>,
    },
    Score {
        expected: f64,
        probs: Option<Vec<f64>>,
    },
    Refusal,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DecisionRequest {
    pub state: String,
    pub questions: Vec<Question>,
    pub timeout_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Decision {
    pub model: String,
    pub answers: Vec<Answer>,
    pub usage: Option<CompletionUsage>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecisionCaps {
    pub max_options: usize,
    pub max_questions: usize,
    pub distributions: bool,
    pub batch: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DecideError {
    Auth(String),
    RateLimited {
        retry_after_ms: Option<u64>,
        message: String,
    },
    InvalidRequest(String),
    ContextTooLong(String),
    Timeout(u64),
    Transport(String),
    InvalidResponse(String),
}

impl std::fmt::Display for DecideError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Auth(m) => write!(f, "auth: {m}"),
            Self::RateLimited {
                retry_after_ms: Some(ms),
                message,
            } => write!(f, "rate limited (retry after {ms} ms): {message}"),
            Self::RateLimited { message, .. } => write!(f, "rate limited: {message}"),
            Self::InvalidRequest(m) => write!(f, "invalid request: {m}"),
            Self::ContextTooLong(m) => write!(f, "context too long: {m}"),
            Self::Timeout(ms) => write!(f, "timed out after {ms} ms"),
            Self::Transport(m) => write!(f, "transport: {m}"),
            Self::InvalidResponse(m) => write!(f, "invalid response: {m}"),
        }
    }
}

impl std::error::Error for DecideError {}

impl From<DecideError> for LlmError {
    fn from(err: DecideError) -> Self {
        LlmError::message(err.to_string())
    }
}

pub type DecideFuture<'a> = TransportFuture<'a, Result<Decision, DecideError>>;

pub trait DecisionModel: Send + Sync {
    fn caps(&self) -> DecisionCaps;
    fn decide<'a>(&'a self, req: &'a DecisionRequest) -> DecideFuture<'a>;
}

fn invalid(msg: impl Into<String>) -> DecideError {
    DecideError::InvalidRequest(msg.into())
}

fn bad(msg: impl Into<String>) -> DecideError {
    DecideError::InvalidResponse(msg.into())
}

fn distinct<'a>(items: impl Iterator<Item = &'a str>) -> bool {
    let mut seen = HashSet::new();
    items.into_iter().all(|x| seen.insert(x))
}

pub fn validate(req: &DecisionRequest, caps: DecisionCaps) -> Result<(), DecideError> {
    let n = req.questions.len();
    if n == 0 {
        return Err(invalid("a decision needs at least one question"));
    }
    if n > caps.max_questions {
        return Err(invalid(format!(
            "{n} questions exceed the provider's limit of {}",
            caps.max_questions
        )));
    }
    if n > 1 && !caps.batch {
        return Err(invalid("this provider answers one question per call"));
    }
    if !distinct(req.questions.iter().map(Question::name)) {
        return Err(invalid("question names must be distinct"));
    }
    for q in &req.questions {
        let name = q.name();
        if js_trim(name).is_empty() {
            return Err(invalid("a question name must not be empty"));
        }
        if js_trim(q.instructions()).is_empty() {
            return Err(invalid(format!("question '{name}' has no instructions")));
        }
        match q {
            Question::Probability { .. } => {}
            Question::Choice { options, .. } => {
                if options.len() < 2 || options.len() > caps.max_options {
                    return Err(invalid(format!(
                        "question '{name}' needs 2 to {} options, got {}",
                        caps.max_options,
                        options.len()
                    )));
                }
                if options.iter().any(|o| js_trim(&o.label).is_empty()) {
                    return Err(invalid(format!("question '{name}' has an empty label")));
                }
                if !distinct(options.iter().map(|o| o.label.as_str())) {
                    return Err(invalid(format!(
                        "question '{name}' repeats an option label"
                    )));
                }
            }
            Question::Score { levels, .. } => {
                if levels.len() < 2 || levels.len() > MAX_LEVELS {
                    return Err(invalid(format!(
                        "question '{name}' needs 2 to {MAX_LEVELS} levels, got {}",
                        levels.len()
                    )));
                }
                if levels.iter().any(|l| js_trim(l).is_empty()) {
                    return Err(invalid(format!("question '{name}' has an empty level")));
                }
            }
        }
    }
    Ok(())
}

fn unit(x: f64) -> bool {
    x.is_finite() && (0.0..=1.0).contains(&x)
}

pub fn check(req: &DecisionRequest, d: &Decision) -> Result<(), DecideError> {
    if d.answers.len() != req.questions.len() {
        return Err(bad(format!(
            "{} answers for {} questions",
            d.answers.len(),
            req.questions.len()
        )));
    }
    for (q, a) in req.questions.iter().zip(&d.answers) {
        let name = q.name();
        match (q, a) {
            (_, Answer::Refusal) => {}
            (Question::Probability { .. }, Answer::Probability { p }) => {
                if !unit(*p) {
                    return Err(bad(format!("'{name}' probability {p} is outside [0, 1]")));
                }
            }
            (
                Question::Choice { options, .. },
                Answer::Choice {
                    label,
                    confidence,
                    probs,
                },
            ) => {
                let known = |l: &str| options.iter().any(|o| o.label == l);
                if !known(label) {
                    return Err(bad(format!(
                        "'{name}' answered '{label}', which is not one of its options"
                    )));
                }
                if confidence.is_some_and(|c| !unit(c)) {
                    return Err(bad(format!("'{name}' confidence is outside [0, 1]")));
                }
                for (l, p) in probs.iter().flatten() {
                    if !known(l) {
                        return Err(bad(format!(
                            "'{name}' has a probability for unknown option '{l}'"
                        )));
                    }
                    if !unit(*p) {
                        return Err(bad(format!(
                            "'{name}' probability for '{l}' is outside [0, 1]"
                        )));
                    }
                }
            }
            (Question::Score { levels, .. }, Answer::Score { expected, probs }) => {
                let top = (levels.len() - 1) as f64;
                if !expected.is_finite() || *expected < 0.0 || *expected > top {
                    return Err(bad(format!(
                        "'{name}' score {expected} is outside [0, {top}]"
                    )));
                }
                if let Some(ps) = probs {
                    if ps.len() != levels.len() {
                        return Err(bad(format!(
                            "'{name}' has {} probabilities for {} levels",
                            ps.len(),
                            levels.len()
                        )));
                    }
                    if ps.iter().any(|p| !unit(*p)) {
                        return Err(bad(format!("'{name}' has a probability outside [0, 1]")));
                    }
                }
            }
            _ => return Err(bad(format!("'{name}' was answered with the wrong kind"))),
        }
    }
    Ok(())
}

pub(crate) async fn guarded<F>(
    caps: DecisionCaps,
    req: &DecisionRequest,
    default_ms: u64,
    call: F,
) -> Result<Decision, DecideError>
where
    F: std::future::Future<Output = Result<Decision, DecideError>>,
{
    validate(req, caps)?;
    let ms = req.timeout_ms.unwrap_or(default_ms);
    let d = tokio::time::timeout(Duration::from_millis(ms), call)
        .await
        .map_err(|_| DecideError::Timeout(ms))??;
    check(req, &d)?;
    Ok(d)
}

pub(crate) fn endpoint(base: &str, path: &str) -> Result<String, DecideError> {
    let t = js_trim(base).trim_end_matches('/');
    let t = t.strip_suffix("/v1").unwrap_or(t);
    if t.is_empty() {
        return Err(invalid("decision_base_url must not be empty"));
    }
    url::Url::parse(t).map_err(|e| invalid(format!("decision_base_url {t} is not a URL: {e}")))?;
    Ok(format!("{t}{path}"))
}

pub(crate) fn retry_after_ms(header: Option<&str>) -> Option<u64> {
    let secs: f64 = js_trim(header?).parse().ok()?;
    (secs.is_finite() && secs >= 0.0).then(|| (secs * 1000.0).round() as u64)
}

pub(crate) fn classify(status: u16, retry_after: Option<&str>, body: &str) -> DecideError {
    let msg = describe_failure(status, body);
    let long = body.contains("max_tokens_exceeded") || body.contains("context_length_exceeded");
    match status {
        401 | 403 => DecideError::Auth(msg),
        413 => DecideError::ContextTooLong(msg),
        400 if long => DecideError::ContextTooLong(msg),
        400 | 404 | 415 | 422 => DecideError::InvalidRequest(msg),
        429 | 529 => DecideError::RateLimited {
            retry_after_ms: retry_after_ms(retry_after),
            message: msg,
        },
        _ => DecideError::Transport(msg),
    }
}

pub(crate) struct Http {
    url: String,
    key: String,
    client: reqwest::Client,
    slots: tokio::sync::Semaphore,
}

impl Http {
    pub(crate) fn new(url: String, key: String, client: reqwest::Client) -> Self {
        Self {
            url,
            key,
            client,
            slots: tokio::sync::Semaphore::new(MAX_IN_FLIGHT),
        }
    }

    pub(crate) async fn post(&self, body: &JsonValue) -> Result<JsonValue, DecideError> {
        let _slot = self
            .slots
            .acquire()
            .await
            .map_err(|e| DecideError::Transport(e.to_string()))?;
        let res = self
            .client
            .post(&self.url)
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {}", self.key))
            .body(body.to_json_string())
            .send()
            .await
            .map_err(|e| DecideError::Transport(format!("{} is unreachable ({e})", self.url)))?;
        let status = res.status().as_u16();
        let retry = res
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let text = res
            .text()
            .await
            .map_err(|e| DecideError::Transport(format!("{}: {e}", self.url)))?;
        if !(200..300).contains(&status) {
            return Err(classify(status, retry.as_deref(), &text));
        }
        JsonValue::from_json_str(&text)
            .map_err(|e| bad(format!("{} returned unparseable JSON: {e}", self.url)))
    }
}

pub(crate) fn read_usage(payload: &JsonValue) -> Option<CompletionUsage> {
    let u = payload.get("usage")?;
    let n = |k: &str| {
        u.get(k)
            .and_then(JsonValue::as_f64)
            .filter(|x| x.is_finite())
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

pub(crate) fn read_model(payload: &JsonValue, fallback: &str) -> String {
    payload
        .get("model")
        .and_then(JsonValue::as_str)
        .unwrap_or(fallback)
        .to_owned()
}

pub(crate) fn num(v: &JsonValue, key: &str, name: &str) -> Result<f64, DecideError> {
    v.get(key)
        .and_then(JsonValue::as_f64)
        .ok_or_else(|| bad(format!("'{name}' carries no numeric {key}")))
}

pub(crate) fn opt_num(v: &JsonValue, key: &str, name: &str) -> Result<Option<f64>, DecideError> {
    match v.get(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(x) => x
            .as_f64()
            .map(Some)
            .ok_or_else(|| bad(format!("'{name}' {key} is not a number"))),
    }
}

pub(crate) fn expected_of(probs: &[f64]) -> f64 {
    probs.iter().enumerate().map(|(i, p)| p * i as f64).sum()
}

pub(crate) fn obj(pairs: Vec<(&str, JsonValue)>) -> JsonValue {
    JsonValue::Object(pairs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
}

pub(crate) fn text(s: &str) -> JsonValue {
    JsonValue::String(s.to_owned())
}

pub(crate) fn kind_of<'a>(v: &'a JsonValue, name: &str) -> Result<&'a str, DecideError> {
    v.get("type")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| bad(format!("the answer to '{name}' carries no type")))
}

pub(crate) fn wrong_kind(name: &str, got: &str) -> DecideError {
    bad(format!("'{name}' was answered with type '{got}'"))
}

#[cfg(test)]
pub(crate) mod stub {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    pub struct Reply {
        pub status: u16,
        pub headers: Vec<(&'static str, String)>,
        pub body: String,
        pub delay_ms: u64,
    }

    impl Reply {
        pub fn ok(body: impl Into<String>) -> Self {
            Self::status(200, body)
        }

        pub fn status(status: u16, body: impl Into<String>) -> Self {
            Self {
                status,
                headers: Vec::new(),
                body: body.into(),
                delay_ms: 0,
            }
        }
    }

    pub type Seen = Arc<Mutex<Option<String>>>;

    pub async fn serve(reply: Reply) -> (String, Seen) {
        crate::tls::install_crypto_provider();
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let addr = listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
        let seen: Seen = Arc::new(Mutex::new(None));
        let slot = Arc::clone(&seen);
        tokio::spawn(async move {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let mut buf = vec![0u8; 8192];
            let mut req = String::new();
            while let Ok(n) = sock.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                req.push_str(&String::from_utf8_lossy(&buf[..n]));
                let Some(end) = req.find("\r\n\r\n") else {
                    continue;
                };
                let len = req[..end]
                    .lines()
                    .find_map(|l| {
                        l.to_lowercase()
                            .strip_prefix("content-length:")
                            .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                    })
                    .unwrap_or(0);
                if req.len() >= end + 4 + len {
                    break;
                }
            }
            if let Ok(mut s) = slot.lock() {
                *s = Some(req);
            }
            tokio::time::sleep(Duration::from_millis(reply.delay_ms)).await;
            let mut head = format!(
                "HTTP/1.1 {} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\n",
                reply.status,
                reply.body.len()
            );
            for (k, v) in &reply.headers {
                head.push_str(&format!("{k}: {v}\r\n"));
            }
            head.push_str("\r\n");
            let _ = sock.write_all(head.as_bytes()).await;
            let _ = sock.write_all(reply.body.as_bytes()).await;
            let _ = sock.shutdown().await;
        });
        (format!("http://{addr}"), seen)
    }

    pub fn body_of(seen: &Seen) -> memory_core::js_json::JsonValue {
        let raw = seen.lock().ok().and_then(|s| s.clone()).unwrap_or_default();
        let body = raw.split("\r\n\r\n").nth(1).unwrap_or_default();
        memory_core::js_json::JsonValue::from_json_str(body).unwrap_or_else(|e| panic!("{e}"))
    }

    pub fn fixture(raw: &str, key: &str) -> String {
        let v =
            memory_core::js_json::JsonValue::from_json_str(raw).unwrap_or_else(|e| panic!("{e}"));
        v.get(key)
            .unwrap_or_else(|| panic!("fixture has no {key}"))
            .to_json_string()
    }

    pub fn sample() -> super::DecisionRequest {
        use super::{Opt, Question};
        super::DecisionRequest {
            state: "the user prefers tabs over spaces".to_owned(),
            questions: vec![
                Question::Probability {
                    name: "keep".to_owned(),
                    instructions: "Is this worth keeping as long-term memory?".to_owned(),
                },
                Question::Choice {
                    name: "kind".to_owned(),
                    instructions: "Which kind of memory is this?".to_owned(),
                    options: vec![
                        Opt {
                            label: "preference".to_owned(),
                            description: Some("a stated like or dislike".to_owned()),
                        },
                        Opt::new("fact"),
                    ],
                },
                Question::Score {
                    name: "salience".to_owned(),
                    instructions: "How important is this?".to_owned(),
                    levels: vec!["low".to_owned(), "medium".to_owned(), "high".to_owned()],
                },
            ],
            timeout_ms: None,
        }
    }

    pub fn only(req: &super::DecisionRequest, name: &str) -> super::DecisionRequest {
        super::DecisionRequest {
            questions: req
                .questions
                .iter()
                .filter(|q| q.name() == name)
                .cloned()
                .collect(),
            ..req.clone()
        }
    }

    pub fn head_of(seen: &Seen) -> String {
        let raw = seen.lock().ok().and_then(|s| s.clone()).unwrap_or_default();
        raw.split("\r\n\r\n")
            .next()
            .unwrap_or_default()
            .to_lowercase()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caps() -> DecisionCaps {
        DecisionCaps {
            max_options: 3,
            max_questions: 2,
            distributions: true,
            batch: true,
        }
    }

    fn choice(name: &str, labels: &[&str]) -> Question {
        Question::Choice {
            name: name.to_owned(),
            instructions: "pick".to_owned(),
            options: labels.iter().map(|l| Opt::new(*l)).collect(),
        }
    }

    fn req(qs: Vec<Question>) -> DecisionRequest {
        DecisionRequest {
            state: "s".to_owned(),
            questions: qs,
            timeout_ms: None,
        }
    }

    fn refused(r: Result<(), DecideError>) -> String {
        match r {
            Err(DecideError::InvalidRequest(m) | DecideError::InvalidResponse(m)) => m,
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    #[test]
    fn requests_are_checked_against_caps() {
        assert!(validate(&req(vec![choice("a", &["x", "y"])]), caps()).is_ok());
        assert!(refused(validate(&req(vec![]), caps())).contains("at least one"));
        assert!(refused(validate(&req(vec![choice("a", &["x"])]), caps())).contains("2 to 3"));
        assert!(
            refused(validate(
                &req(vec![choice("a", &["w", "x", "y", "z"])]),
                caps()
            ))
            .contains("2 to 3")
        );
        assert!(
            refused(validate(&req(vec![choice("a", &["x", "x"])]), caps())).contains("repeats")
        );
        assert!(
            refused(validate(
                &req(vec![choice("a", &["x", "y"]), choice("a", &["x", "y"])]),
                caps()
            ))
            .contains("distinct")
        );
        let three = vec![
            choice("a", &["x", "y"]),
            choice("b", &["x", "y"]),
            choice("c", &["x", "y"]),
        ];
        assert!(refused(validate(&req(three), caps())).contains("limit of 2"));
        let single = DecisionCaps {
            batch: false,
            ..caps()
        };
        assert!(
            refused(validate(
                &req(vec![choice("a", &["x", "y"]), choice("b", &["x", "y"])]),
                single
            ))
            .contains("one question")
        );
        let score = Question::Score {
            name: "s".to_owned(),
            instructions: "rate".to_owned(),
            levels: vec!["low".to_owned()],
        };
        assert!(refused(validate(&req(vec![score]), caps())).contains("levels"));
        let blank = Question::Probability {
            name: "p".to_owned(),
            instructions: " ".to_owned(),
        };
        assert!(refused(validate(&req(vec![blank]), caps())).contains("no instructions"));
    }

    #[test]
    fn responses_are_checked_against_the_request() {
        let r = req(vec![choice("a", &["x", "y"])]);
        let d = |a: Answer| Decision {
            model: "m".to_owned(),
            answers: vec![a],
            usage: None,
        };
        let ok = Answer::Choice {
            label: "x".to_owned(),
            confidence: Some(0.9),
            probs: Some(vec![("x".to_owned(), 0.9), ("y".to_owned(), 0.1)]),
        };
        assert!(check(&r, &d(ok)).is_ok());
        assert!(check(&r, &d(Answer::Refusal)).is_ok());
        let stray = Answer::Choice {
            label: "z".to_owned(),
            confidence: None,
            probs: None,
        };
        assert!(refused(check(&r, &d(stray))).contains("not one of its options"));
        let over = Answer::Choice {
            label: "x".to_owned(),
            confidence: None,
            probs: Some(vec![("x".to_owned(), 1.5)]),
        };
        assert!(refused(check(&r, &d(over))).contains("outside [0, 1]"));
        assert!(refused(check(&r, &d(Answer::Probability { p: 0.5 }))).contains("wrong kind"));
        let none = Decision {
            model: "m".to_owned(),
            answers: vec![],
            usage: None,
        };
        assert!(refused(check(&r, &none)).contains("0 answers for 1"));
    }

    #[test]
    fn statuses_classify_into_typed_errors() {
        assert!(matches!(classify(401, None, "{}"), DecideError::Auth(_)));
        assert!(matches!(
            classify(400, None, r#"{"error":{"type":"max_tokens_exceeded"}}"#),
            DecideError::ContextTooLong(_)
        ));
        assert!(matches!(
            classify(413, None, ""),
            DecideError::ContextTooLong(_)
        ));
        assert!(matches!(
            classify(422, None, "{}"),
            DecideError::InvalidRequest(_)
        ));
        assert_eq!(
            classify(529, Some("2"), ""),
            DecideError::RateLimited {
                retry_after_ms: Some(2000),
                message: "HTTP 529".to_owned()
            }
        );
        assert!(matches!(
            classify(500, None, "boom"),
            DecideError::Transport(_)
        ));
        assert_eq!(retry_after_ms(Some("Wed, 21 Oct 2015 07:28:00 GMT")), None);
        assert_eq!(retry_after_ms(Some(" 1.5 ")), Some(1500));
    }

    #[test]
    fn endpoints_drop_a_trailing_v1() {
        assert_eq!(
            endpoint("https://api.typesafe.ai/v1/", "/v1/systemone").ok(),
            Some("https://api.typesafe.ai/v1/systemone".to_owned())
        );
        assert_eq!(
            endpoint("https://api.openai.com", "/v1/decisions").ok(),
            Some("https://api.openai.com/v1/decisions".to_owned())
        );
        assert!(endpoint(" ", "/v1/x").is_err());
        assert!(endpoint("not a url", "/v1/x").is_err());
    }
}
