//! The shared doctor's transport half: the probe, its refusal sentences and
//! the sustained-rate sample.
//!
//! Ported from `apps/server/src/cli/doctor.ts`. What lives here
//! is everything that needs only an HTTP client and the config: the one probe
//! with its timeout, the reason table that turns a socket failure into a
//! sentence, the `{error}` reader, the namespace reader, the refusal builder
//! and the sustained-rate line.
//!
//! **What is deliberately not here**:
//!
//! - `runDoctor`'s assembly — the provider line, the Codex login probe, the
//!   two tier round-trips, the embedding round-trip and the harness scan need
//!   the LLM/embedding clients, the harness settings and the migration report.
//!   This module hands that caller the pieces.
//! - the `codex` login probe (`llm-codex.ts`) and `probeSustainedRate`'s client
//!   loop: both drive a transport that the LLM/embedding clients own; the
//!   *rate line* and the throttle predicate it depends on are here.
//!
//! **One intentional difference** (same class as the store port's raw-OS text):
//! the sentence after a socket failure keeps the reason, but the engine text in
//! parentheses is `reqwest`'s, not undici's (`error sending request for url …`
//! where Node says `fetch failed` with the cause). The fixture records Node's
//! text, marks those cases as engine detail, and the lane asserts the reason.

use std::future::Future;
use std::time::Duration;

use memory_core::js_json::JsonValue;

/// What every CLI command answers with, mirroring `cli/result.ts`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandResult {
    pub exit_code: u32,
    pub out: Vec<String>,
    pub err: Vec<String>,
    /// Set by commands that own the event loop; the entrypoint must not exit.
    pub linger: bool,
}

impl CommandResult {
    #[must_use]
    pub fn ok(out: Vec<String>) -> Self {
        Self {
            exit_code: 0,
            out,
            err: Vec::new(),
            linger: false,
        }
    }

    #[must_use]
    pub fn fail(err: Vec<String>) -> Self {
        Self {
            exit_code: 1,
            out: Vec::new(),
            err,
            linger: false,
        }
    }
}

pub const NO_HOST: &str = "the server hostname does not resolve";
pub const BOX_DOWN: &str = "the server is off, asleep or unreachable";
pub const SERVICE_DOWN: &str = "the server answered but the memory service is not running";
pub const GATEWAY_DOWN: [u16; 3] = [502, 503, 504];

/// The socket codes that map onto a reason. Node reads them off the error's
/// `cause`; the Rust probe reads its error source chain, so the same table
/// serves both.
#[must_use]
pub fn reason_for_code(code: &str) -> Option<&'static str> {
    match code {
        "ENOTFOUND" => Some(NO_HOST),
        "ETIMEDOUT" | "EHOSTUNREACH" | "ENETUNREACH" => Some(BOX_DOWN),
        "ECONNREFUSED" => Some(SERVICE_DOWN),
        _ => None,
    }
}

/// A response the probe can look at. Node keeps the body as a deferred reader
/// (`json?: () => Promise<unknown>`) so a refusal never parses one; here the
/// fetch decodes it once and a decode failure is the `Err` arm — the same two
/// answers (`absent` and `throwing` both read as unusable), without threading
/// an async closure through every call site.
#[derive(Debug, Clone)]
pub struct ProbeResponse {
    pub ok: bool,
    pub status: u16,
    pub json: Option<Result<JsonValue, String>>,
}

/// A probe request: method, headers and an optional body.
#[derive(Debug, Clone, Default)]
pub struct ProbeRequest {
    pub method: Option<String>,
    pub headers: Vec<(String, String)>,
    pub body: Option<String>,
}

/// The fetch seam, so a diagnostic never needs a real server (Node's
/// `ProbeFetch`).
pub trait ProbeFetch: Send + Sync {
    fn fetch(
        &self,
        url: &str,
        request: &ProbeRequest,
        timeout: Duration,
    ) -> impl Future<Output = Result<ProbeResponse, ProbeError>> + Send;
}

/// A transport failure as the doctor needs it: a code when there is one, and
/// the engine's message.
#[derive(Debug, Clone)]
pub struct ProbeError {
    pub code: Option<String>,
    pub message: String,
    /// True when the probe's own timeout fired.
    pub timed_out: bool,
}

impl ProbeError {
    #[must_use]
    pub fn new(code: Option<&str>, message: impl Into<String>) -> Self {
        Self {
            code: code.map(str::to_owned),
            message: message.into(),
            timed_out: false,
        }
    }

    #[must_use]
    pub fn timed_out(message: impl Into<String>) -> Self {
        Self {
            code: None,
            message: message.into(),
            timed_out: true,
        }
    }
}

/// The two halves of every probe: a response, or the sentence explaining why
/// there is none.
pub enum ProbeOutcome {
    Answered(ProbeResponse),
    Unreachable(String),
}

/// `probeOnce`: one request with the deps' timeout, and the failure sentence.
pub async fn probe_once(
    fetch: &impl ProbeFetch,
    url: &str,
    request: &ProbeRequest,
    timeout_ms: u64,
) -> ProbeOutcome {
    let timeout = Duration::from_millis(timeout_ms);
    match fetch.fetch(url, request, timeout).await {
        Ok(response) => ProbeOutcome::Answered(response),
        Err(error) => {
            let reason = if error.timed_out {
                Some(BOX_DOWN)
            } else {
                error.code.as_deref().and_then(reason_for_code)
            };
            let why = reason.map_or_else(String::new, |reason| format!(" - {reason}"));
            ProbeOutcome::Unreachable(format!("{url} is unreachable{why} ({})", error.message))
        }
    }
}

/// The message of the `{error: {code, message}}` the server sends with every refusal.
#[must_use]
pub fn error_of(response: &ProbeResponse) -> Option<String> {
    let body = response.json.as_ref()?.as_ref().ok()?;
    body.get("error")
        .and_then(|e| e.get("message"))
        .and_then(JsonValue::as_str)
        .map(str::to_owned)
}

/// `GET /v1/namespaces` answers with one page `{items, nextCursor, total}`.
#[must_use]
pub fn namespaces_of(response: &ProbeResponse) -> Vec<String> {
    response
        .json
        .as_ref()
        .and_then(|body| body.as_ref().ok())
        .and_then(|body| body.get("items"))
        .and_then(JsonValue::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// How a refusal reads: a credential problem, a gateway in front of a down
/// service, or a bare status.
#[must_use]
pub fn refusal(url: &str, status: u16, detail: Option<&str>) -> String {
    if status == 401 || status == 403 {
        let why = detail.unwrap_or("it is wrong or revoked");
        return format!("{url} refused the hook's credential (HTTP {status}) - {why}");
    }
    if GATEWAY_DOWN.contains(&status) {
        return format!("{url} answered HTTP {status} - {SERVICE_DOWN}");
    }
    format!("{url} answered HTTP {status}")
}

/// The sustained-rate sample: sequential fast-tier calls issued to observe
/// throughput.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RateSample {
    pub attempted: u32,
    pub succeeded: u32,
    pub throttled: u32,
    pub elapsed_ms: f64,
}

/// `/rate.?limit|429|too many requests|quota/iu`, hand-rolled because the
/// workspace carries no regex engine: the same four signals, case-insensitive.
#[must_use]
pub fn is_throttle_message(message: &str) -> bool {
    let lowered = message.to_lowercase();
    if lowered.contains("429") || lowered.contains("too many requests") || lowered.contains("quota")
    {
        return true;
    }
    // `rate` + any characters + `limit`, as `rate.?limit` allows.
    if let Some(position) = lowered.find("rate") {
        let after = &lowered[position + 4..];
        if let Some(limit) = after.find("limit") {
            return limit <= 1;
        }
    }
    false
}

/// The sentence `runDoctor` prints for the sample, computed the same way
/// (`toFixed(0)`, and a zero elapsed time prints 0).
#[must_use]
pub fn sustained_rate_line(sample: RateSample) -> String {
    let per_minute = if sample.elapsed_ms > 0.0 {
        f64::from(sample.succeeded) / sample.elapsed_ms * 60000.0
    } else {
        0.0
    };
    format!(
        "sustained rate: {}/{} in {}ms (~{}/min), {} throttled",
        sample.succeeded,
        sample.attempted,
        js_number_text(sample.elapsed_ms),
        js_fixed_zero(per_minute),
        sample.throttled
    )
}

/// `Number.prototype.toFixed(0)` for the non-negative values a rate sample
/// produces: half away from zero, where Rust's formatter rounds half to even
/// (`format!("{:.0}", 0.5)` is `0`, `(0.5).toFixed(0)` is `"1"`).
#[must_use]
pub fn js_fixed_zero(value: f64) -> String {
    if value.is_finite() && value >= 0.0 {
        format!("{}", (value + 0.5).floor() as i64)
    } else {
        // NaN and the infinities print themselves, as JS does.
        format!("{value}")
    }
}

/// JSON.stringify of the elapsed milliseconds, so `1200.0` prints `1200`.
#[must_use]
pub fn js_number_text(value: f64) -> String {
    JsonValue::Number(value).to_json_string()
}

/// The production fetch, over `reqwest`. A TLS connection needs a process
/// crypto provider installed once at boot (the workspace pins `ring` for
/// rustls); callers that only need the doctor's sentences inject their own
/// [`ProbeFetch`] instead.
pub struct ReqwestProbeFetch {
    client: reqwest::Client,
}

impl ReqwestProbeFetch {
    /// Builds the client. `WebPki` roots come from the platform store, the
    /// same set Node's fetch uses.
    pub fn new() -> Result<Self, ProbeError> {
        let client = reqwest::Client::builder()
            .build()
            .map_err(|error| ProbeError::new(None, error.to_string()))?;
        Ok(Self { client })
    }
}

impl ProbeFetch for ReqwestProbeFetch {
    async fn fetch(
        &self,
        url: &str,
        request: &ProbeRequest,
        timeout: Duration,
    ) -> Result<ProbeResponse, ProbeError> {
        let method = request.method.as_deref().unwrap_or("GET");
        let method = match reqwest::Method::from_bytes(method.as_bytes()) {
            Ok(method) => method,
            Err(error) => return Err(ProbeError::new(None, error.to_string())),
        };
        let mut builder = self.client.request(method, url).timeout(timeout);
        for (name, value) in &request.headers {
            builder = builder.header(name, value);
        }
        if let Some(body) = &request.body {
            builder = builder.body(body.clone());
        }
        match builder.send().await {
            Ok(response) => {
                let status = response.status().as_u16();
                let ok = response.status().is_success();
                // The body is read here, once: a refusal's body is what the
                // doctor's detail comes from, and a decode failure travels as
                // the `Err` arm the readers treat as "unusable answer".
                let json = match response.text().await {
                    Ok(body) => {
                        Some(JsonValue::from_json_str(&body).map_err(|error| error.to_string()))
                    }
                    Err(error) => Some(Err(error.to_string())),
                };
                Ok(ProbeResponse { ok, status, json })
            }
            Err(error) => {
                let timed_out = error.is_timeout();
                let code = classify_transport_error(&error);
                if timed_out {
                    return Err(ProbeError::timed_out(error.to_string()));
                }
                Err(ProbeError::new(code.as_deref(), error.to_string()))
            }
        }
    }
}

/// undici classifies a failure with a `code` string; `reqwest` hands back a
/// chain of sources. The chain is walked for an `io::Error` whose `ErrorKind`
/// names the same condition, and — because DNS failures arrive as hyper's own
/// error rather than an `io::Error` — the chain's text is the fallback signal.
/// An unrecognized failure produces no code, which prints the sentence without
/// a reason, exactly as Node does for a cause it cannot name.
#[must_use]
pub fn classify_transport_error(error: &(dyn std::error::Error + 'static)) -> Option<String> {
    let mut source: Option<&(dyn std::error::Error + 'static)> = Some(error);
    let mut text = String::new();
    while let Some(cause) = source {
        text.push_str(&cause.to_string());
        text.push(' ');
        if let Some(io) = cause.downcast_ref::<std::io::Error>() {
            match io.kind() {
                std::io::ErrorKind::ConnectionRefused => return Some("ECONNREFUSED".to_owned()),
                std::io::ErrorKind::TimedOut => return Some("ETIMEDOUT".to_owned()),
                std::io::ErrorKind::HostUnreachable => return Some("EHOSTUNREACH".to_owned()),
                std::io::ErrorKind::NetworkUnreachable => return Some("ENETUNREACH".to_owned()),
                _ => {}
            }
        }
        source = std::error::Error::source(cause);
    }
    let lowered = text.to_lowercase();
    if lowered.contains("dns")
        || lowered.contains("failed to lookup")
        || lowered.contains("name or service not known")
    {
        return Some("ENOTFOUND".to_owned());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FailingFetch;

    impl ProbeFetch for FailingFetch {
        async fn fetch(
            &self,
            _url: &str,
            _request: &ProbeRequest,
            _timeout: Duration,
        ) -> Result<ProbeResponse, ProbeError> {
            Err(ProbeError::new(Some("ECONNREFUSED"), "connection refused"))
        }
    }

    #[tokio::test]
    async fn a_socket_failure_keeps_its_reason() {
        let outcome = probe_once(
            &FailingFetch,
            "http://127.0.0.1:8787/v1/namespaces",
            &ProbeRequest::default(),
            5000,
        )
        .await;
        match outcome {
            ProbeOutcome::Unreachable(message) => {
                assert!(message.starts_with("http://127.0.0.1:8787/v1/namespaces is unreachable"));
                assert!(message.contains(SERVICE_DOWN), "{message}");
            }
            ProbeOutcome::Answered(_) => panic!("the fetch failed"),
        }
    }

    #[test]
    fn the_refusal_sentences_match_the_status_class() {
        assert_eq!(
            refusal("http://x/v1/health", 401, None),
            "http://x/v1/health refused the hook's credential (HTTP 401) - it is wrong or revoked"
        );
        assert_eq!(
            refusal("http://x/v1/health", 403, Some("no owner")),
            "http://x/v1/health refused the hook's credential (HTTP 403) - no owner"
        );
        assert_eq!(
            refusal("http://x/v1/health", 503, None),
            format!("http://x/v1/health answered HTTP 503 - {SERVICE_DOWN}")
        );
        assert_eq!(
            refusal("http://x/v1/health", 500, None),
            "http://x/v1/health answered HTTP 500"
        );
    }

    #[test]
    fn the_throttle_predicate_sees_the_four_signals() {
        for message in [
            "rate limit exceeded",
            "rate-limit hit",
            "RateLimit: slow down",
            "HTTP 429",
            "too many requests",
            "quota exhausted",
        ] {
            assert!(is_throttle_message(message), "{message}");
        }
        for message in ["connection reset", "model not found", "rates"] {
            assert!(!is_throttle_message(message), "{message}");
        }
    }
}
