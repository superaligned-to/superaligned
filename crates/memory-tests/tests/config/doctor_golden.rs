//! Doctor contract tests for response readers, transport classifications and
//! rate formatting. Historical fixtures remain input data, not prose oracles.

use std::time::Duration;

use memory_core::js_json::JsonValue;
use memory_service::doctor::{
    self, ProbeError, ProbeFetch, ProbeOutcome, ProbeRequest, ProbeResponse, RateSample,
    SERVICE_DOWN,
};

const FIXTURE: &str = include_str!("../../../../fixtures/config/doctor-cases.json");

fn fixture() -> JsonValue {
    match JsonValue::from_json_str(FIXTURE) {
        Ok(value) => value,
        Err(error) => panic!("fixture is not JSON: {error}"),
    }
}

fn field<'a>(value: &'a JsonValue, key: &str) -> &'a JsonValue {
    value
        .get(key)
        .unwrap_or_else(|| panic!("fixture has no {key}"))
}

fn text<'a>(value: &'a JsonValue, key: &str) -> &'a str {
    field(value, key)
        .as_str()
        .unwrap_or_else(|| panic!("{key} is not a string"))
}

fn array<'a>(value: &'a JsonValue, key: &str) -> &'a [JsonValue] {
    field(value, key)
        .as_array()
        .unwrap_or_else(|| panic!("{key} is not an array"))
}

fn body_of(body: &str) -> Result<JsonValue, String> {
    JsonValue::from_json_str(body).map_err(|error| error.to_string())
}

#[test]
fn the_recorded_error_and_namespace_readers_agree() {
    let fixture = fixture();
    for case in array(&fixture, "errorCases") {
        let name = text(case, "name");
        let response = ProbeResponse {
            ok: true,
            status: 200,
            json: Some(body_of(text(case, "body"))),
        };
        assert_eq!(
            doctor::error_of(&response),
            case.get("message")
                .and_then(JsonValue::as_str)
                .map(str::to_owned),
            "{name}"
        );
    }
    let namespace_bodies = array(&fixture, "namespaceCases");
    assert_eq!(namespace_bodies.len(), 6, "the namespace bodies");
    for case in namespace_bodies {
        let name = text(case, "name");
        let response = ProbeResponse {
            ok: true,
            status: 200,
            json: Some(body_of(text(case, "body"))),
        };
        let expected: Vec<String> = array(case, "namespaces")
            .iter()
            .map(|value| value.as_str().unwrap_or_default().to_owned())
            .collect();
        assert_eq!(doctor::namespaces_of(&response), expected, "{name}");
    }
    // A response with no body, and one whose body cannot be decoded.
    let absent = ProbeResponse {
        ok: true,
        status: 200,
        json: None,
    };
    assert_eq!(doctor::error_of(&absent), None);
    assert!(doctor::namespaces_of(&absent).is_empty());
    let throwing = ProbeResponse {
        ok: true,
        status: 200,
        json: Some(Err("unexpected end of JSON input".to_owned())),
    };
    assert_eq!(doctor::error_of(&throwing), None);
    assert!(doctor::namespaces_of(&throwing).is_empty());
    let recorded = field(&fixture, "absentBody");
    assert_eq!(
        doctor::error_of(&absent),
        recorded
            .get("error")
            .and_then(JsonValue::as_str)
            .map(str::to_owned)
    );
}

/// A fetch that fails with one recorded code.
struct FailingFetch {
    code: Option<String>,
    message: String,
    abort: bool,
}

impl ProbeFetch for FailingFetch {
    async fn fetch(
        &self,
        _url: &str,
        _request: &ProbeRequest,
        _timeout: Duration,
    ) -> Result<ProbeResponse, ProbeError> {
        if self.abort {
            return Err(ProbeError::timed_out(self.message.clone()));
        }
        Err(ProbeError::new(self.code.as_deref(), self.message.clone()))
    }
}

#[tokio::test]
async fn connection_refusal_keeps_its_classification() {
    let fetch = FailingFetch {
        code: Some("ECONNREFUSED".to_owned()),
        message: "transport detail".to_owned(),
        abort: false,
    };
    match doctor::probe_once(
        &fetch,
        "http://box:8787/v1/namespaces",
        &ProbeRequest::default(),
        5000,
    )
    .await
    {
        ProbeOutcome::Answered(_) => panic!("the failing fetch unexpectedly answered"),
        ProbeOutcome::Unreachable(message) => {
            assert!(message.contains(SERVICE_DOWN));
            assert!(message.ends_with(')'));
        }
    }
    assert_eq!(doctor::reason_for_code("ECONNREFUSED"), Some(SERVICE_DOWN));
}

#[test]
fn the_recorded_rate_samples_print_the_same_line() {
    let fixture = fixture();
    for case in array(&fixture, "rateCases") {
        let name = text(case, "name");
        let sample = field(case, "sample");
        let sample = RateSample {
            attempted: field(sample, "attempted").as_f64().unwrap_or(0.0) as u32,
            succeeded: field(sample, "succeeded").as_f64().unwrap_or(0.0) as u32,
            throttled: field(sample, "throttled").as_f64().unwrap_or(0.0) as u32,
            elapsed_ms: field(sample, "elapsedMs").as_f64().unwrap_or(0.0),
        };
        assert_eq!(
            doctor::sustained_rate_line(sample),
            text(case, "line"),
            "{name}"
        );
        let per_minute = field(case, "perMinute").as_f64().unwrap_or(0.0);
        assert_eq!(
            doctor::js_fixed_zero(per_minute),
            text(case, "perMinuteText"),
            "{name}"
        );
    }
    for case in array(&fixture, "throttleMessages") {
        let message = text(case, "message");
        assert_eq!(
            doctor::is_throttle_message(message),
            field(case, "throttle").as_bool().unwrap_or(false),
            "{message}"
        );
    }
    // The hard failure rethrows rather than counting as throttled.
    let hard = field(&fixture, "hardFailure");
    assert_eq!(text(hard, "message"), "boom");
}

#[test]
fn the_recorded_deferrals_name_the_owning_units() {
    let fixture = fixture();
    let deferred = field(&fixture, "deferred");
    for key in ["runDoctor", "harnessCheck", "migrationCheck"] {
        assert!(
            deferred.get(key).is_some(),
            "{key} must be recorded as deferred"
        );
    }
}
