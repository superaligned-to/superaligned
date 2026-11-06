use memory_core::js_json::JsonValue;

use super::eff::{n, obj, s};
use crate::extraction::{Issue, Issues};
use crate::llm::{
    CompleteRequest, LlmClient, LlmError, Schema, Tier, system_message, user_message,
};

pub const SYSTEM: &str = "You score how well a block of retrieved context serves a prompt.\n\nScore relevance, not correctness. The context is material an agent was given\nbefore answering; it is not itself an answer. Material that is on-subject and\nuseful scores high even when it does not resolve the prompt.\n\nrelevance is 0 to 1.\nreason is one sentence naming what drove the score.\nabsent names what a reader would still be missing, or null when nothing is.\ncorpusLooksEmpty is true when the context reads as though the store holds\n  nothing on this subject, rather than as though retrieval picked badly.";

#[derive(Clone, Debug, PartialEq)]
pub struct ContextVerdict {
    pub relevance: f64,
    pub reason: String,
    pub absent: Option<String>,
    pub corpus_looks_empty: Option<bool>,
}

impl ContextVerdict {
    #[must_use]
    pub fn to_json(&self) -> JsonValue {
        let mut f = vec![
            ("relevance", n(self.relevance)),
            ("reason", s(self.reason.clone())),
        ];
        if let Some(a) = &self.absent {
            f.push(("absent", s(a.clone())));
        }
        if let Some(c) = self.corpus_looks_empty {
            f.push(("corpusLooksEmpty", JsonValue::Bool(c)));
        }
        obj(f)
    }
}

fn kind(v: &JsonValue) -> &'static str {
    match v {
        JsonValue::Null => "null",
        JsonValue::Bool(_) => "boolean",
        JsonValue::Number(x) if x.is_nan() => "nan",
        JsonValue::Number(_) => "number",
        JsonValue::String(_) => "string",
        JsonValue::Array(_) => "array",
        JsonValue::Object(_) => "object",
    }
}

fn push(issues: &mut Vec<Issue>, path: &str, message: impl Into<String>) {
    issues.push(Issue {
        path: path.to_owned(),
        message: message.into(),
    });
}

pub fn parse_context_verdict(v: &JsonValue) -> Result<ContextVerdict, Issues> {
    let mut issues = Vec::new();
    if !matches!(v, JsonValue::Object(_)) {
        push(
            &mut issues,
            "",
            format!("Expected object, received {}", kind(v)),
        );
        return Err(Issues { issues });
    }
    let relevance = match v.get("relevance") {
        Some(JsonValue::Number(x)) if !x.is_nan() => {
            if *x < 0.0 {
                push(
                    &mut issues,
                    "relevance",
                    "Number must be greater than or equal to 0",
                );
            } else if *x > 1.0 {
                push(
                    &mut issues,
                    "relevance",
                    "Number must be less than or equal to 1",
                );
            }
            *x
        }
        Some(other) => {
            push(
                &mut issues,
                "relevance",
                format!("Expected number, received {}", kind(other)),
            );
            0.0
        }
        None => {
            push(&mut issues, "relevance", "Required");
            0.0
        }
    };
    let reason = match v.get("reason") {
        Some(JsonValue::String(t)) => {
            if t.is_empty() {
                push(
                    &mut issues,
                    "reason",
                    "String must contain at least 1 character(s)",
                );
            }
            t.clone()
        }
        Some(other) => {
            push(
                &mut issues,
                "reason",
                format!("Expected string, received {}", kind(other)),
            );
            String::new()
        }
        None => {
            push(&mut issues, "reason", "Required");
            String::new()
        }
    };
    let absent = match v.get("absent") {
        None | Some(JsonValue::Null) => None,
        Some(JsonValue::String(t)) => Some(t.clone()),
        Some(other) => {
            push(
                &mut issues,
                "absent",
                format!("Expected string, received {}", kind(other)),
            );
            None
        }
    };
    let corpus_looks_empty = match v.get("corpusLooksEmpty") {
        None | Some(JsonValue::Null) => None,
        Some(JsonValue::Bool(b)) => Some(*b),
        Some(other) => {
            push(
                &mut issues,
                "corpusLooksEmpty",
                format!("Expected boolean, received {}", kind(other)),
            );
            None
        }
    };
    if !issues.is_empty() {
        return Err(Issues { issues });
    }
    Ok(ContextVerdict {
        relevance,
        reason,
        absent,
        corpus_looks_empty,
    })
}

pub struct ContextVerdictSchema;

impl Schema for ContextVerdictSchema {
    fn parse(&self, value: &JsonValue) -> Result<JsonValue, String> {
        parse_context_verdict(value)
            .map(|v| v.to_json())
            .map_err(|i| i.message())
    }
}

pub async fn judge_context(
    client: &LlmClient,
    prompt: &str,
    context: &str,
) -> Result<ContextVerdict, LlmError> {
    let shown = if context.is_empty() {
        "(empty)"
    } else {
        context
    };
    let req = CompleteRequest::new(
        Tier::Fast,
        vec![
            system_message(SYSTEM),
            user_message(format!("PROMPT:\n{prompt}\n\nRETRIEVED CONTEXT:\n{shown}")),
        ],
    );
    let out = client
        .parse_with_schema(&req, &ContextVerdictSchema)
        .await?;
    parse_context_verdict(&out).map_err(|i| LlmError::message(i.message()))
}

#[derive(Clone, Debug, PartialEq)]
pub struct SpreadReport {
    pub samples: usize,
    pub min: f64,
    pub max: f64,
    pub spread: f64,
}

pub async fn measure_spread(
    client: &LlmClient,
    prompt: &str,
    context: &str,
    samples: usize,
) -> Result<SpreadReport, LlmError> {
    let mut scores = Vec::new();
    for _ in 0..samples {
        scores.push(judge_context(client, prompt, context).await?.relevance);
    }
    let min = scores.iter().copied().fold(f64::INFINITY, f64::min);
    let max = scores.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    Ok(SpreadReport {
        samples: scores.len(),
        min,
        max,
        spread: max - min,
    })
}

#[derive(Clone, Debug, PartialEq)]
pub struct RankedCandidate {
    pub id: String,
    pub relevance: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Ranking {
    Winner {
        winner: RankedCandidate,
        margin: f64,
    },
    Indistinguishable {
        tied: Vec<RankedCandidate>,
    },
}

#[must_use]
pub fn rank(candidates: &[RankedCandidate], spread: f64) -> Ranking {
    let mut sorted = candidates.to_vec();
    sorted.sort_by(|a, b| {
        b.relevance
            .partial_cmp(&a.relevance)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.id.cmp(&b.id))
    });
    let Some(first) = sorted.first().cloned() else {
        return Ranking::Indistinguishable { tied: Vec::new() };
    };
    let Some(second) = sorted.get(1) else {
        return Ranking::Winner {
            winner: first,
            margin: f64::INFINITY,
        };
    };
    let margin = first.relevance - second.relevance;
    if margin < spread {
        let tied = sorted
            .iter()
            .filter(|c| first.relevance - c.relevance < spread)
            .cloned()
            .collect();
        return Ranking::Indistinguishable { tied };
    }
    Ranking::Winner {
        winner: first,
        margin,
    }
}
