use memory_core::js_json::JsonValue;

use super::{
    Answer, DecideError, DecideFuture, Decision, DecisionCaps, DecisionModel, DecisionRequest,
    Http, Question, endpoint, expected_of, guarded, kind_of, num, obj, opt_num, read_model,
    read_usage, text, wrong_kind,
};

pub const DEFAULT_BASE: &str = "https://api.typesafe.ai";
pub const DEFAULT_MODEL: &str = "jev-latest";
pub const PATH: &str = "/v1/systemone";
pub const CAPS: DecisionCaps = DecisionCaps {
    max_options: 255,
    max_questions: 128,
    distributions: true,
    batch: true,
};

pub struct Jev {
    http: Http,
    model: String,
    timeout_ms: u64,
}

impl Jev {
    pub fn new(
        base: &str,
        key: String,
        model: String,
        timeout_ms: u64,
        client: reqwest::Client,
    ) -> Result<Self, DecideError> {
        Ok(Self {
            http: Http::new(endpoint(base, PATH)?, key, client),
            model,
            timeout_ms,
        })
    }

    async fn call(&self, req: &DecisionRequest) -> Result<Decision, DecideError> {
        let payload = self.http.post(&request_body(&self.model, req)).await?;
        read(req, &payload, &self.model)
    }
}

impl DecisionModel for Jev {
    fn caps(&self) -> DecisionCaps {
        CAPS
    }

    fn decide<'a>(&'a self, req: &'a DecisionRequest) -> DecideFuture<'a> {
        Box::pin(guarded(CAPS, req, self.timeout_ms, self.call(req)))
    }
}

fn question(q: &Question) -> JsonValue {
    let ins = ("instructions", text(q.instructions()));
    match q {
        Question::Probability { .. } => obj(vec![("type", text("noul")), ins]),
        Question::Choice { options, .. } => obj(vec![
            ("type", text("choice")),
            ins,
            (
                "criteria",
                JsonValue::Object(
                    options
                        .iter()
                        .map(|o| {
                            let d = o.description.as_deref().map_or(JsonValue::Null, text);
                            (o.label.clone(), d)
                        })
                        .collect(),
                ),
            ),
        ]),
        Question::Score { levels, .. } => obj(vec![
            ("type", text("score")),
            ins,
            (
                "criteria",
                JsonValue::Array(levels.iter().map(|l| text(l)).collect()),
            ),
        ]),
    }
}

#[must_use]
pub(crate) fn request_body(model: &str, req: &DecisionRequest) -> JsonValue {
    obj(vec![
        ("model", text(model)),
        ("state", text(&req.state)),
        (
            "questions",
            JsonValue::Object(
                req.questions
                    .iter()
                    .map(|q| (q.name().to_owned(), question(q)))
                    .collect(),
            ),
        ),
    ])
}

fn answer(q: &Question, v: &JsonValue) -> Result<Answer, DecideError> {
    let name = q.name();
    let t = kind_of(v, name)?;
    match (q, t) {
        (Question::Probability { .. }, "noul") => Ok(Answer::Probability {
            p: num(v, "noul", name)?,
        }),
        (Question::Choice { .. }, "choice") => {
            let label = v
                .get("choice")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| DecideError::InvalidResponse(format!("'{name}' has no choice")))?
                .to_owned();
            let probs = match v.get("probabilities") {
                None | Some(JsonValue::Null) => None,
                Some(JsonValue::Object(pairs)) => Some(
                    pairs
                        .iter()
                        .map(|(l, p)| {
                            p.as_f64().map(|p| (l.clone(), p)).ok_or_else(|| {
                                DecideError::InvalidResponse(format!(
                                    "'{name}' probability for '{l}' is not a number"
                                ))
                            })
                        })
                        .collect::<Result<Vec<_>, _>>()?,
                ),
                Some(_) => {
                    return Err(DecideError::InvalidResponse(format!(
                        "'{name}' probabilities is not an object"
                    )));
                }
            };
            Ok(Answer::Choice {
                label,
                confidence: opt_num(v, "confidence", name)?,
                probs,
            })
        }
        (Question::Score { levels, .. }, "score") => {
            let probs = match v.get("probabilities") {
                None | Some(JsonValue::Null) => None,
                Some(ps) => Some(
                    (0..levels.len())
                        .map(|i| {
                            ps.get(&i.to_string())
                                .and_then(JsonValue::as_f64)
                                .ok_or_else(|| {
                                    DecideError::InvalidResponse(format!(
                                        "'{name}' has no probability for level {i}"
                                    ))
                                })
                        })
                        .collect::<Result<Vec<_>, _>>()?,
                ),
            };
            let expected = match &probs {
                Some(ps) => expected_of(ps),
                None => num(v, "score", name)?,
            };
            Ok(Answer::Score { expected, probs })
        }
        _ => Err(wrong_kind(name, t)),
    }
}

pub(crate) fn read(
    req: &DecisionRequest,
    payload: &JsonValue,
    model: &str,
) -> Result<Decision, DecideError> {
    let answers = payload
        .get("answers")
        .filter(|a| a.as_object().is_some())
        .ok_or_else(|| DecideError::InvalidResponse("the response has no answers object".into()))?;
    let answers = req
        .questions
        .iter()
        .map(|q| match answers.get(q.name()) {
            Some(v) => answer(q, v),
            None => Err(DecideError::InvalidResponse(format!(
                "no answer for '{}'",
                q.name()
            ))),
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Decision {
        model: read_model(payload, model),
        answers,
        usage: read_usage(payload),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decide::stub::{Reply, body_of, fixture, head_of, only, sample, serve};

    const FIX: &str = include_str!("fixtures/jev.json");

    async fn run(reply: Reply, req: &DecisionRequest) -> Result<Decision, DecideError> {
        let (base, _) = serve(reply).await;
        let jev = Jev::new(
            &base,
            "sk-jev".to_owned(),
            DEFAULT_MODEL.to_owned(),
            2_000,
            reqwest::Client::new(),
        )
        .unwrap_or_else(|e| panic!("{e}"));
        jev.decide(req).await
    }

    #[tokio::test]
    async fn a_batch_sends_the_documented_body_and_reads_every_kind() {
        let (base, seen) = serve(Reply::ok(fixture(FIX, "batchResponse"))).await;
        let jev = Jev::new(
            &format!("{base}/v1/"),
            "sk-jev".to_owned(),
            DEFAULT_MODEL.to_owned(),
            2_000,
            reqwest::Client::new(),
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let d = jev
            .decide(&sample())
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            body_of(&seen).to_json_string(),
            fixture(FIX, "batchRequest")
        );
        let head = head_of(&seen);
        assert!(head.starts_with("post /v1/systemone "), "{head}");
        assert!(head.contains("authorization: bearer sk-jev"), "{head}");
        assert_eq!(d.model, "jev-2026-10");
        assert_eq!(d.answers[0], Answer::Probability { p: 0.83 });
        assert_eq!(
            d.answers[1],
            Answer::Choice {
                label: "preference".to_owned(),
                confidence: Some(0.91),
                probs: Some(vec![
                    ("preference".to_owned(), 0.91),
                    ("fact".to_owned(), 0.09)
                ]),
            }
        );
        let Answer::Score { expected, probs } = &d.answers[2] else {
            panic!("{:?}", d.answers[2]);
        };
        assert!((expected - 1.0).abs() < 1e-9);
        assert_eq!(probs.as_deref(), Some(&[0.2, 0.6, 0.2][..]));
        let usage = d.usage.unwrap_or_else(|| panic!("no usage"));
        assert_eq!(usage.input_tokens, Some(120.0));
    }

    #[tokio::test]
    async fn each_kind_answers_alone() {
        for name in ["keep", "kind", "salience"] {
            let req = only(&sample(), name);
            let d = run(Reply::ok(fixture(FIX, "batchResponse")), &req)
                .await
                .unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(d.answers.len(), 1, "{name}");
        }
    }

    #[tokio::test]
    async fn failures_are_typed() {
        let req = only(&sample(), "kind");
        let auth = run(Reply::status(401, fixture(FIX, "unauthorized")), &req).await;
        assert_eq!(
            auth.err(),
            Some(DecideError::Auth("HTTP 401: invalid api key".to_owned()))
        );
        let v = run(Reply::status(422, fixture(FIX, "validation")), &req).await;
        assert!(matches!(v, Err(DecideError::InvalidRequest(_))), "{v:?}");
        let long = run(Reply::status(400, fixture(FIX, "tooLong")), &req).await;
        assert!(
            matches!(long, Err(DecideError::ContextTooLong(_))),
            "{long:?}"
        );
        let mut slow = Reply::status(429, fixture(FIX, "rateLimited"));
        slow.headers.push(("retry-after", "3".to_owned()));
        assert_eq!(
            run(slow, &req).await.err(),
            Some(DecideError::RateLimited {
                retry_after_ms: Some(3000),
                message: "HTTP 429: slow down".to_owned()
            })
        );
    }

    #[tokio::test]
    async fn a_stalled_endpoint_times_out() {
        let mut reply = Reply::ok(fixture(FIX, "batchResponse"));
        reply.delay_ms = 2_000;
        let mut req = only(&sample(), "kind");
        req.timeout_ms = Some(50);
        assert_eq!(run(reply, &req).await.err(), Some(DecideError::Timeout(50)));
    }

    #[tokio::test]
    async fn bad_answers_are_refused() {
        let req = only(&sample(), "kind");
        let stray = run(Reply::ok(fixture(FIX, "invalidLabel")), &req).await;
        assert!(
            matches!(&stray, Err(DecideError::InvalidResponse(m)) if m.contains("'opinion'")),
            "{stray:?}"
        );
        let missing = run(Reply::ok(fixture(FIX, "missingAnswer")), &req).await;
        assert_eq!(
            missing.err(),
            Some(DecideError::InvalidResponse(
                "no answer for 'kind'".to_owned()
            ))
        );
    }

    #[tokio::test]
    async fn an_invalid_request_never_reaches_the_wire() {
        let mut req = only(&sample(), "kind");
        if let Question::Choice { options, .. } = &mut req.questions[0] {
            options.truncate(1);
        }
        let r = run(Reply::ok("{}"), &req).await;
        assert!(matches!(r, Err(DecideError::InvalidRequest(_))), "{r:?}");
    }
}
