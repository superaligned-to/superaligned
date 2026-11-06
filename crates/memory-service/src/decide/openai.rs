use memory_core::js_json::JsonValue;

use super::{
    Answer, DecideError, DecideFuture, Decision, DecisionCaps, DecisionModel, DecisionRequest,
    Http, Question, endpoint, expected_of, guarded, kind_of, num, obj, opt_num, read_model,
    read_usage, text, wrong_kind,
};

pub const DEFAULT_BASE: &str = "https://api.openai.com";
pub const DEFAULT_MODEL: &str = "gpt-6-luna";
pub const PATH: &str = "/v1/decisions";
pub const CAPS: DecisionCaps = DecisionCaps {
    max_options: 255,
    max_questions: 128,
    distributions: true,
    batch: true,
};

pub struct OpenAiDecisions {
    http: Http,
    model: String,
    timeout_ms: u64,
}

impl OpenAiDecisions {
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

impl DecisionModel for OpenAiDecisions {
    fn caps(&self) -> DecisionCaps {
        CAPS
    }

    fn decide<'a>(&'a self, req: &'a DecisionRequest) -> DecideFuture<'a> {
        Box::pin(guarded(CAPS, req, self.timeout_ms, self.call(req)))
    }
}

fn question(q: &Question) -> JsonValue {
    let head = |t: &str| {
        vec![
            ("type", text(t)),
            ("name", text(q.name())),
            ("instructions", text(q.instructions())),
        ]
    };
    match q {
        Question::Probability { .. } => obj(head("predicate")),
        Question::Choice { options, .. } => {
            let mut v = head("choice");
            v.push((
                "choices",
                JsonValue::Array(
                    options
                        .iter()
                        .map(|o| {
                            let mut c = vec![("value", text(&o.label))];
                            if let Some(d) = &o.description {
                                c.push(("description", text(d)));
                            }
                            obj(c)
                        })
                        .collect(),
                ),
            ));
            obj(v)
        }
        Question::Score { levels, .. } => {
            let mut v = head("score");
            v.push((
                "levels",
                JsonValue::Array(
                    levels
                        .iter()
                        .map(|l| obj(vec![("label", text(l))]))
                        .collect(),
                ),
            ));
            obj(v)
        }
    }
}

#[must_use]
pub(crate) fn request_body(model: &str, req: &DecisionRequest) -> JsonValue {
    obj(vec![
        ("model", text(model)),
        ("input", text(&req.state)),
        (
            "questions",
            JsonValue::Array(req.questions.iter().map(question).collect()),
        ),
    ])
}

fn value_text(v: Option<&JsonValue>) -> Option<String> {
    match v? {
        JsonValue::String(s) => Some(s.clone()),
        JsonValue::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn items<'a>(v: &'a JsonValue, name: &str) -> Result<Option<&'a [JsonValue]>, DecideError> {
    match v.get("probabilities") {
        None | Some(JsonValue::Null) => Ok(None),
        Some(JsonValue::Array(xs)) => Ok(Some(xs)),
        Some(_) => Err(DecideError::InvalidResponse(format!(
            "'{name}' probabilities is not a list"
        ))),
    }
}

fn answer(q: &Question, v: &JsonValue) -> Result<Answer, DecideError> {
    let name = q.name();
    let t = kind_of(v, name)?;
    match (q, t) {
        (_, "refusal") => Ok(Answer::Refusal),
        (Question::Probability { .. }, "predicate") => Ok(Answer::Probability {
            p: num(v, "probability", name)?,
        }),
        (Question::Choice { .. }, "choice") => {
            let label = value_text(v.get("choice"))
                .ok_or_else(|| DecideError::InvalidResponse(format!("'{name}' has no choice")))?;
            let probs = items(v, name)?
                .map(|xs| {
                    xs.iter()
                        .map(|x| match value_text(x.get("value")) {
                            Some(l) => Ok((l, num(x, "probability", name)?)),
                            None => Err(DecideError::InvalidResponse(format!(
                                "'{name}' has a probability without a value"
                            ))),
                        })
                        .collect::<Result<Vec<_>, _>>()
                })
                .transpose()?;
            Ok(Answer::Choice {
                label,
                confidence: opt_num(v, "confidence", name)?,
                probs,
            })
        }
        (Question::Score { levels, .. }, "score") => {
            let probs = items(v, name)?
                .map(|xs| {
                    let mut ps = vec![None; levels.len()];
                    for x in xs {
                        let i = num(x, "value", name)?;
                        let slot = (i.fract() == 0.0 && i >= 0.0)
                            .then(|| ps.get_mut(i as usize))
                            .flatten()
                            .ok_or_else(|| {
                                DecideError::InvalidResponse(format!(
                                    "'{name}' has a probability for unknown level {i}"
                                ))
                            })?;
                        *slot = Some(num(x, "probability", name)?);
                    }
                    ps.into_iter()
                        .enumerate()
                        .map(|(i, p)| {
                            p.ok_or_else(|| {
                                DecideError::InvalidResponse(format!(
                                    "'{name}' has no probability for level {i}"
                                ))
                            })
                        })
                        .collect::<Result<Vec<_>, _>>()
                })
                .transpose()?;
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
        .and_then(JsonValue::as_array)
        .ok_or_else(|| DecideError::InvalidResponse("the response has no answers list".into()))?;
    let answers = req
        .questions
        .iter()
        .map(|q| {
            let found = answers
                .iter()
                .find(|a| a.get("name").and_then(JsonValue::as_str) == Some(q.name()));
            match found {
                Some(v) => answer(q, v),
                None => Err(DecideError::InvalidResponse(format!(
                    "no answer for '{}'",
                    q.name()
                ))),
            }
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

    const FIX: &str = include_str!("fixtures/openai.json");

    async fn run(reply: Reply, req: &DecisionRequest) -> Result<Decision, DecideError> {
        let (base, _) = serve(reply).await;
        let m = OpenAiDecisions::new(
            &base,
            "sk-oa".to_owned(),
            DEFAULT_MODEL.to_owned(),
            2_000,
            reqwest::Client::new(),
        )
        .unwrap_or_else(|e| panic!("{e}"));
        m.decide(req).await
    }

    #[tokio::test]
    async fn a_batch_sends_the_documented_body_and_reads_every_kind() {
        let (base, seen) = serve(Reply::ok(fixture(FIX, "batchResponse"))).await;
        let m = OpenAiDecisions::new(
            &format!("{base}/v1"),
            "sk-oa".to_owned(),
            DEFAULT_MODEL.to_owned(),
            2_000,
            reqwest::Client::new(),
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let d = m.decide(&sample()).await.unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            body_of(&seen).to_json_string(),
            fixture(FIX, "batchRequest")
        );
        let head = head_of(&seen);
        assert!(head.starts_with("post /v1/decisions "), "{head}");
        assert!(head.contains("authorization: bearer sk-oa"), "{head}");
        assert_eq!(d.model, "gpt-6-luna-2026-09");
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
        assert_eq!(d.usage.and_then(|u| u.input_tokens), Some(118.0));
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
    async fn a_refusal_keeps_its_slot() {
        let req = only(&sample(), "kind");
        let d = run(Reply::ok(fixture(FIX, "refusal")), &req)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(d.answers, vec![Answer::Refusal]);
    }

    #[tokio::test]
    async fn failures_are_typed() {
        let req = only(&sample(), "kind");
        let auth = run(Reply::status(401, fixture(FIX, "unauthorized")), &req).await;
        assert_eq!(
            auth.err(),
            Some(DecideError::Auth(
                "HTTP 401: Incorrect API key provided".to_owned()
            ))
        );
        let v = run(Reply::status(422, fixture(FIX, "validation")), &req).await;
        assert!(matches!(v, Err(DecideError::InvalidRequest(_))), "{v:?}");
        let mut slow = Reply::status(429, fixture(FIX, "rateLimited"));
        slow.headers.push(("retry-after", "7".to_owned()));
        assert_eq!(
            run(slow, &req).await.err(),
            Some(DecideError::RateLimited {
                retry_after_ms: Some(7000),
                message: "HTTP 429: Rate limit reached".to_owned()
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
}
