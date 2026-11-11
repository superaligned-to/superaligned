use std::time::Duration;

use serde::Serialize;
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Healthy,
    Degraded,
    Down,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Status {
    pub state: State,
    pub detail: String,
}

impl Status {
    pub fn down(detail: impl Into<String>) -> Self {
        Self {
            state: State::Down,
            detail: detail.into(),
        }
    }
}

pub fn agent(secs: u64) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(secs)))
        .http_status_as_error(false)
        .build()
        .into()
}

fn problems(body: &Value) -> Vec<String> {
    body.pointer("/alerts/problems")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .map(|p| {
                    p.get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("problem")
                        .to_owned()
                })
                .collect()
        })
        .unwrap_or_default()
}

pub fn classify(res: Result<Value, String>) -> Status {
    let body = match res {
        Ok(body) => body,
        Err(reason) => return Status::down(reason),
    };

    let listed = problems(&body);

    if body.get("ok").and_then(Value::as_bool) != Some(true) {
        return Status {
            state: State::Degraded,
            detail: "the daemon reports it is not ok".to_owned(),
        };
    }

    match listed.first() {
        None => Status {
            state: State::Healthy,
            detail: "healthy".to_owned(),
        },
        Some(first) => Status {
            state: State::Degraded,
            detail: format!("{} problem(s): {first}", listed.len()),
        },
    }
}

pub fn fetch_json(agent: &ureq::Agent, url: &str) -> Result<Value, String> {
    let mut res = agent.get(url).call().map_err(|e| e.to_string())?;
    let code = res.status().as_u16();

    if code != 200 {
        return Err(format!("{url} answered {code}"));
    }

    let text = res.body_mut().read_to_string().map_err(|e| e.to_string())?;

    serde_json::from_str(&text).map_err(|e| format!("{url} did not answer JSON: {e}"))
}

pub fn fetch(agent: &ureq::Agent, api: &str) -> Status {
    classify(fetch_json(agent, &format!("{api}/v1/health")).map_err(|e| {
        if e.contains("Connection refused") || e.contains("connect") {
            format!("memory is not running at {api}")
        } else {
            e
        }
    }))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_clean_health_answer_is_healthy() {
        let s = classify(Ok(json!({"ok": true, "alerts": {"problems": []}})));

        assert_eq!(s.state, State::Healthy);
    }

    #[test]
    fn problems_make_it_degraded_and_the_first_is_named() {
        let s = classify(Ok(json!({"ok": true, "alerts": {"problems": [
            {"message": "request failed"}, {"message": "other"}
        ]}})));

        assert_eq!(s.state, State::Degraded);
        assert!(
            s.detail.contains("2 problem(s): request failed"),
            "{}",
            s.detail
        );
    }

    #[test]
    fn ok_false_is_degraded() {
        assert_eq!(classify(Ok(json!({"ok": false}))).state, State::Degraded);
    }

    #[test]
    fn a_transport_failure_is_down_with_its_reason() {
        let s = classify(Err(
            "memory is not running at http://127.0.0.1:8787".to_owned()
        ));

        assert_eq!(s.state, State::Down);
        assert!(s.detail.contains("not running"));
    }

    #[test]
    fn a_missing_alerts_block_is_healthy_when_ok() {
        assert_eq!(classify(Ok(json!({"ok": true}))).state, State::Healthy);
    }
}
