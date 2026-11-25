//! The shared HTTP client and the failure sentence for a bad upstream response.

use std::future::Future;
use std::pin::Pin;

use serde_json::Value;

/// A boxed async result: the object-safe seam transports and sinks share.
pub type TransportFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A client builder with the workspace's pinned TLS provider installed; the
/// caller decides timeouts per request, so the builder sets none.
pub fn http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .build()
        .map_err(|err| format!("could not build an HTTP client: {err}"))
}

/// `describeFailure`: a failing status carries the provider's own message
/// where there is one; a bare "HTTP 400" sends an operator to the wrong place.
pub fn describe_failure(status: u16, body: &str) -> String {
    let text = body.trim();
    let detail = if text.is_empty() {
        String::new()
    } else {
        match serde_json::from_str::<Value>(text) {
            Ok(Value::Object(_)) => {
                let parsed = serde_json::from_str::<Value>(text).unwrap_or(Value::Null);
                match parsed.get("error") {
                    Some(Value::String(message)) => message.clone(),
                    Some(error) => match error.get("message") {
                        Some(Value::String(message)) => message.clone(),
                        _ => text.to_owned(),
                    },
                    None => text.to_owned(),
                }
            }
            _ => text.to_owned(),
        }
    };
    let trimmed = if detail.chars().count() > 400 {
        let head: String = detail.chars().take(400).collect();
        format!("{head}...")
    } else {
        detail
    };
    if trimmed.is_empty() {
        format!("HTTP {status}")
    } else {
        format!("HTTP {status}: {trimmed}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failure_descriptions_are_the_recorded_strings() {
        assert_eq!(
            describe_failure(400, r#"{"error":{"message":"unknown model"}}"#),
            "HTTP 400: unknown model"
        );
        assert_eq!(
            describe_failure(401, r#"{"error":"bad key"}"#),
            "HTTP 401: bad key"
        );
        assert_eq!(describe_failure(500, "boom"), "HTTP 500: boom");
        assert_eq!(describe_failure(503, ""), "HTTP 503");
        let long = "x".repeat(500);
        let described = describe_failure(400, &long);
        assert_eq!(described.chars().count(), "HTTP 400: ".len() + 400 + 3);
        assert!(described.ends_with("..."));
    }
}
