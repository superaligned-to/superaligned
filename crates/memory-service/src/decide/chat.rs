use std::sync::Arc;

use memory_core::js_json::JsonValue;

use super::{
    Answer, DecideError, DecideFuture, Decision, DecisionCaps, DecisionModel, DecisionRequest,
    Question, guarded, obj, text,
};
use crate::llm::{CompleteRequest, LlmClient, Schema, Tier, system_message, user_message};

pub const CAPS: DecisionCaps = DecisionCaps {
    max_options: 64,
    max_questions: 32,
    distributions: false,
    batch: true,
};

const YES: &str = "yes";
const NO: &str = "no";

pub struct ChatDecisions {
    client: Arc<LlmClient>,
    model: String,
    timeout_ms: u64,
}

impl ChatDecisions {
    #[must_use]
    pub fn new(client: Arc<LlmClient>, model: String, timeout_ms: u64) -> Self {
        Self {
            client,
            model,
            timeout_ms,
        }
    }

    async fn call(&self, req: &DecisionRequest, ms: u64) -> Result<Decision, DecideError> {
        let sets = labels(req)?;
        let mut call = CompleteRequest::new(
            Tier::Fast,
            vec![
                system_message(format!(
                    "You answer questions about a state. Reply with one JSON object and nothing else, matching this JSON schema: {}",
                    schema(&sets).to_json_string()
                )),
                user_message(prompt(req)),
            ],
        );
        call.timeout_ms = Some(ms);
        let v = self
            .client
            .parse_with_schema(&call, &Labels(sets))
            .await
            .map_err(|e| {
                if e.message
                    .starts_with("model response failed schema validation")
                {
                    DecideError::InvalidResponse(e.message)
                } else if e.message.contains("timed out") {
                    DecideError::Timeout(ms)
                } else {
                    DecideError::Transport(e.message)
                }
            })?;
        let answers = req
            .questions
            .iter()
            .map(|q| {
                let l = v
                    .get(q.name())
                    .and_then(JsonValue::as_str)
                    .unwrap_or_default()
                    .to_owned();
                match q {
                    Question::Probability { .. } => Answer::Probability {
                        p: if l == YES { 1.0 } else { 0.0 },
                    },
                    _ => Answer::Choice {
                        label: l,
                        confidence: None,
                        probs: None,
                    },
                }
            })
            .collect();
        Ok(Decision {
            model: self.model.clone(),
            answers,
            usage: None,
        })
    }
}

impl DecisionModel for ChatDecisions {
    fn caps(&self) -> DecisionCaps {
        CAPS
    }

    fn decide<'a>(&'a self, req: &'a DecisionRequest) -> DecideFuture<'a> {
        let ms = req.timeout_ms.unwrap_or(self.timeout_ms);
        Box::pin(guarded(CAPS, req, ms, self.call(req, ms)))
    }
}

type Sets = Vec<(String, Vec<String>)>;

fn labels(req: &DecisionRequest) -> Result<Sets, DecideError> {
    req.questions
        .iter()
        .map(|q| {
            let set = match q {
                Question::Probability { .. } => vec![YES.to_owned(), NO.to_owned()],
                Question::Choice { options, .. } => {
                    options.iter().map(|o| o.label.clone()).collect()
                }
                Question::Score { .. } => {
                    return Err(DecideError::InvalidRequest(format!(
                        "'{}' is a score question, which a chat model cannot answer here",
                        q.name()
                    )));
                }
            };
            Ok((q.name().to_owned(), set))
        })
        .collect()
}

fn schema(sets: &Sets) -> JsonValue {
    obj(vec![
        ("type", text("object")),
        (
            "properties",
            JsonValue::Object(
                sets.iter()
                    .map(|(n, ls)| {
                        let e = JsonValue::Array(ls.iter().map(|l| text(l)).collect());
                        (n.clone(), obj(vec![("enum", e)]))
                    })
                    .collect(),
            ),
        ),
        (
            "required",
            JsonValue::Array(sets.iter().map(|(n, _)| text(n)).collect()),
        ),
        ("additionalProperties", JsonValue::Bool(false)),
    ])
}

fn prompt(req: &DecisionRequest) -> String {
    let mut out = format!("State:\n{}\n\nQuestions:", req.state);
    for q in &req.questions {
        out.push_str(&format!("\n- {}: {}", q.name(), q.instructions()));
        match q {
            Question::Probability { .. } => out.push_str(" Answer yes or no."),
            Question::Choice { options, .. } => {
                for o in options {
                    match &o.description {
                        Some(d) => out.push_str(&format!("\n  - {}: {d}", o.label)),
                        None => out.push_str(&format!("\n  - {}", o.label)),
                    }
                }
            }
            Question::Score { .. } => {}
        }
    }
    out
}

struct Labels(Sets);

impl Schema for Labels {
    fn parse(&self, v: &JsonValue) -> Result<JsonValue, String> {
        if v.as_object().is_none() {
            return Err("root: Expected object".to_owned());
        }
        for (n, ls) in &self.0 {
            match v.get(n).and_then(JsonValue::as_str) {
                Some(l) if ls.iter().any(|x| x == l) => {}
                Some(l) => return Err(format!("{n}: '{l}' is not one of {}", ls.join(", "))),
                None => return Err(format!("{n}: Required")),
            }
        }
        Ok(v.clone())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::decide::stub::{only, sample};
    use crate::llm::{
        CompletionResult, LlmError, LlmOptions, Transport, TransportFuture, TransportRequest,
        create_llm_client,
    };

    struct Fake {
        answers: Mutex<Vec<Result<String, LlmError>>>,
        seen: Mutex<Vec<TransportRequest>>,
    }

    impl Transport for Fake {
        fn complete<'a>(
            &'a self,
            req: TransportRequest,
        ) -> TransportFuture<'a, Result<CompletionResult, LlmError>> {
            Box::pin(async move {
                if let Ok(mut s) = self.seen.lock() {
                    s.push(req);
                }
                let next = self.answers.lock().ok().and_then(|mut a| {
                    if a.is_empty() {
                        None
                    } else {
                        Some(a.remove(0))
                    }
                });
                next.unwrap_or_else(|| Err(LlmError::message("no scripted answer")))
                    .map(|content| CompletionResult {
                        content,
                        usage: None,
                    })
            })
        }
    }

    fn decider(answers: Vec<Result<&str, &str>>) -> (ChatDecisions, Arc<Fake>) {
        let fake = Arc::new(Fake {
            answers: Mutex::new(
                answers
                    .into_iter()
                    .map(|a| a.map(str::to_owned).map_err(LlmError::message))
                    .collect(),
            ),
            seen: Mutex::new(Vec::new()),
        });
        let client = create_llm_client(LlmOptions {
            transport: fake.clone(),
            max_in_flight: 1,
            max_queue: 4,
            models: Box::new(|| ("fast-m".to_owned(), "deep-m".to_owned())),
        });
        (
            ChatDecisions::new(Arc::new(client), "fast-m".to_owned(), 1_000),
            fake,
        )
    }

    fn two() -> DecisionRequest {
        let mut r = sample();
        r.questions.truncate(2);
        r
    }

    #[tokio::test]
    async fn labels_map_to_answers_without_probabilities() {
        let (d, fake) = decider(vec![Ok(r#"{"keep":"yes","kind":"fact"}"#)]);
        let out = d.decide(&two()).await.unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(out.model, "fast-m");
        assert_eq!(
            out.answers,
            vec![
                Answer::Probability { p: 1.0 },
                Answer::Choice {
                    label: "fact".to_owned(),
                    confidence: None,
                    probs: None
                }
            ]
        );
        let seen = fake.seen.lock().map(|s| s.clone()).unwrap_or_default();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].model, "fast-m");
        assert!(
            seen[0].messages[0]
                .content
                .contains(r#""kind":{"enum":["preference","fact"]}"#),
            "{}",
            seen[0].messages[0].content
        );
        assert!(
            seen[0].messages[1]
                .content
                .contains("- preference: a stated like or dislike")
        );
    }

    #[tokio::test]
    async fn an_unknown_label_retries_once_then_fails() {
        let (d, fake) = decider(vec![
            Ok(r#"{"kind":"opinion"}"#),
            Ok(r#"{"kind":"opinion"}"#),
        ]);
        let r = d.decide(&only(&sample(), "kind")).await;
        assert!(
            matches!(&r, Err(DecideError::InvalidResponse(m)) if m.contains("'opinion' is not one of preference, fact")),
            "{r:?}"
        );
        assert_eq!(fake.seen.lock().map(|s| s.len()).unwrap_or_default(), 2);
        let (d, _) = decider(vec![Ok("nope"), Ok(r#"{"kind":"fact"}"#)]);
        assert!(d.decide(&only(&sample(), "kind")).await.is_ok());
    }

    #[tokio::test]
    async fn scores_are_refused_before_the_model_is_called() {
        let (d, fake) = decider(vec![]);
        let r = d.decide(&only(&sample(), "salience")).await;
        assert!(matches!(r, Err(DecideError::InvalidRequest(_))), "{r:?}");
        assert_eq!(fake.seen.lock().map(|s| s.len()).unwrap_or_default(), 0);
    }

    #[tokio::test]
    async fn transport_failures_are_classified() {
        let (d, _) = decider(vec![Err(
            "https://x/v1/chat/completions is unreachable (timed out)",
        )]);
        assert_eq!(
            d.decide(&only(&sample(), "kind")).await.err(),
            Some(DecideError::Timeout(1_000))
        );
        let (d, _) = decider(vec![Err("refused the call: HTTP 500")]);
        assert!(matches!(
            d.decide(&only(&sample(), "kind")).await,
            Err(DecideError::Transport(_))
        ));
    }
}
