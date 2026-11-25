//! The durability judge: a second, cheap check after the heuristic.
//!
//! The heuristic scores what a fact looks like; the judge asks whether it will
//! still be true and useful later. Runs on the fast tier — this fires per
//! candidate, not per flush.
//!
//! An unreachable judge must not silently drop a candidate: keeping is the
//! recoverable outcome (a bad memory can be superseded, a lost one cannot),
//! so a failed call answers `keep: true` with the error in the reason, and a
//! disabled judge answers `keep: true, reason: "judge disabled"` without a
//! call.

use serde_json::Value;

use bfm_service::http::TransportFuture;
use bfm_service::persist::{Durability, Judge};

use crate::extraction::{ExtractedFact, Issue, Issues};
use crate::llm::{
    ChatMessage, CompleteRequest, Job, LlmClient, Schema, system_message, user_message,
};

/// The judge's system text, one line per element joined with `\n`.
pub const JUDGE_SYSTEM: &str = "You judge whether an extracted memory is worth storing.\nReturn JSON only: {\"keep\": boolean, \"reason\": string}.\n\nKeep concrete facts about people, projects and the world, including one-time\nevents: what happened and when is worth remembering later.\nReject restatements of the agent's own output, the status of the task in\nprogress, speculation the user has not committed to, and fragments that only\nmade sense inside the turn they came from.";

/// The judge's answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verdict {
    pub keep: bool,
    pub reason: String,
}

impl Verdict {
    /// The output shape in zod's declaration order.
    #[must_use]
    pub fn to_json(&self) -> Value {
        Value::Object(
            vec![
                ("keep".to_owned(), Value::Bool(self.keep)),
                ("reason".to_owned(), Value::String(self.reason.clone())),
            ]
            .into_iter()
            .collect(),
        )
    }
}

/// `Verdict.safeParse`.
pub fn parse_verdict(value: &Value) -> Result<Verdict, Issues> {
    let Value::Object(_) = value else {
        return Err(Issues {
            issues: vec![Issue {
                path: String::new(),
                message: format!("Expected object, received {}", received_name(value)),
            }],
        });
    };
    let keep = match value.get("keep") {
        Some(Value::Bool(keep)) => *keep,
        Some(other) => {
            return Err(Issues {
                issues: vec![Issue {
                    path: "keep".to_owned(),
                    message: format!("Expected boolean, received {}", received_name(other)),
                }],
            });
        }
        None => {
            return Err(Issues {
                issues: vec![Issue {
                    path: "keep".to_owned(),
                    message: "Required".to_owned(),
                }],
            });
        }
    };
    let reason = match value.get("reason") {
        Some(Value::String(reason)) => reason.clone(),
        Some(other) => {
            return Err(Issues {
                issues: vec![Issue {
                    path: "reason".to_owned(),
                    message: format!("Expected string, received {}", received_name(other)),
                }],
            });
        }
        None => {
            return Err(Issues {
                issues: vec![Issue {
                    path: "reason".to_owned(),
                    message: "Required".to_owned(),
                }],
            });
        }
    };
    if reason.is_empty() {
        return Err(Issues {
            issues: vec![Issue {
                path: "reason".to_owned(),
                message: "String must contain at least 1 character(s)".to_owned(),
            }],
        });
    }
    Ok(Verdict { keep, reason })
}

fn received_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// The [`Schema`] view the client runs.
pub struct VerdictSchema;

impl Schema for VerdictSchema {
    fn parse(&self, value: &Value) -> Result<Value, String> {
        parse_verdict(value)
            .map(|verdict| verdict.to_json())
            .map_err(|issues| issues.message())
    }
}

/// `buildJudgeMessages`.
#[must_use]
pub fn build_judge_messages(fact: &ExtractedFact) -> Vec<ChatMessage> {
    build_judge_messages_with(fact, None)
}

#[must_use]
pub fn judge_system(fragment: Option<&str>) -> String {
    match fragment.map(str::trim).filter(|f| !f.is_empty()) {
        Some(f) => {
            let capped: String = f.chars().take(bfm_service::profile::JUDGE_MAX).collect();
            format!("{JUDGE_SYSTEM}\n\n{capped}")
        }
        None => JUDGE_SYSTEM.to_owned(),
    }
}

#[must_use]
pub fn build_judge_messages_with(fact: &ExtractedFact, fragment: Option<&str>) -> Vec<ChatMessage> {
    vec![
        system_message(judge_system(fragment)),
        user_message(format!("category: {}\n\n{}", fact.category, fact.content)),
    ]
}

#[derive(Clone, Debug, Default)]
pub struct JudgeOptions {
    /// Skips the model call entirely; the caller records the reason.
    pub enabled: Option<bool>,
    pub signal: Option<tokio::sync::watch::Receiver<bool>>,
    pub fragment: Option<String>,
}

/// `judgeFactDurability`.
pub async fn judge_fact_durability(
    client: &LlmClient,
    fact: &ExtractedFact,
    options: &JudgeOptions,
) -> Verdict {
    if options.enabled == Some(false) {
        return Verdict {
            keep: true,
            reason: "judge disabled".to_owned(),
        };
    }
    let mut request = CompleteRequest::for_job(
        Job::Judge,
        build_judge_messages_with(fact, options.fragment.as_deref()),
    );
    request.signal.clone_from(&options.signal);
    match client.parse_with_schema(&request, &VerdictSchema).await {
        Ok(value) => match parse_verdict(&value) {
            Ok(verdict) => verdict,
            Err(issues) => Verdict {
                keep: true,
                reason: format!("judge unavailable: {}", issues.message()),
            },
        },
        Err(error) => Verdict {
            keep: true,
            reason: format!("judge unavailable: {}", error.message),
        },
    }
}

pub struct LlmJudge<'a>(pub &'a LlmClient);

impl Judge for LlmJudge<'_> {
    fn judge<'a>(
        &'a self,
        fact: &'a ExtractedFact,
        fragment: Option<&'a str>,
    ) -> TransportFuture<'a, Durability> {
        Box::pin(async move {
            let v = judge_fact_durability(
                self.0,
                fact,
                &JudgeOptions {
                    enabled: None,
                    signal: None,
                    fragment: fragment.map(str::to_owned),
                },
            )
            .await;
            Durability {
                keep: v.keep,
                reason: v.reason,
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fact(content: &str, category: &str) -> ExtractedFact {
        ExtractedFact {
            content: content.to_owned(),
            category: category.to_owned(),
            subject: None,
            confidence: None,
            entity_ref: None,
            structured_attributes: None,
            tags: None,
            when: None,
            valid_at: None,
            quote: None,
            relations: Vec::new(),
            links: Vec::new(),
        }
    }

    #[test]
    fn the_system_text_is_the_recorded_string() {
        assert!(JUDGE_SYSTEM.starts_with("You judge whether an extracted memory"));
        assert!(JUDGE_SYSTEM.contains("{\"keep\": boolean, \"reason\": string}"));
        assert_eq!(JUDGE_SYSTEM.lines().count(), 8);
        assert!(JUDGE_SYSTEM.contains("including one-time\nevents"));
        assert!(!JUDGE_SYSTEM.contains("in a month"));
    }

    #[test]
    fn the_user_message_names_the_category_then_the_content() {
        let messages = build_judge_messages(&fact("Rob prefers Postgres", "preference"));
        assert_eq!(messages[0].role, crate::llm::ChatRole::System);
        assert_eq!(
            messages[1].content,
            "category: preference\n\nRob prefers Postgres"
        );
    }

    #[test]
    fn no_fragment_leaves_the_judge_text_byte_identical() {
        assert_eq!(judge_system(None), JUDGE_SYSTEM);
        assert_eq!(judge_system(Some("")), JUDGE_SYSTEM);
        assert_eq!(judge_system(Some("  \n ")), JUDGE_SYSTEM);

        let f = fact("Rob prefers Postgres", "preference");
        assert_eq!(
            build_judge_messages_with(&f, None)[0].content,
            build_judge_messages(&f)[0].content
        );
    }

    #[test]
    fn a_fragment_is_appended_after_the_built_in_text() {
        let text = judge_system(Some("Keep decisions with their reason."));
        assert_eq!(
            text,
            format!("{JUDGE_SYSTEM}\n\nKeep decisions with their reason.")
        );

        let messages = build_judge_messages_with(
            &fact("Rob prefers Postgres", "preference"),
            Some("Keep decisions with their reason."),
        );
        assert_eq!(messages[0].content, text);
        assert_eq!(
            messages[1].content,
            "category: preference\n\nRob prefers Postgres"
        );
    }

    #[test]
    fn a_fragment_longer_than_the_cap_is_cut_to_it() {
        let long = "x".repeat(bfm_service::profile::JUDGE_MAX + 50);
        let text = judge_system(Some(&long));
        assert_eq!(
            text.chars().count(),
            JUDGE_SYSTEM.chars().count() + 2 + bfm_service::profile::JUDGE_MAX
        );
    }

    #[test]
    fn verdicts_validate_like_the_recorded_cases() {
        let keep = serde_json::from_str::<Value>(r#"{"keep":true,"reason":"durable"}"#)
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            parse_verdict(&keep).unwrap_or_else(|error| panic!("{error}")),
            Verdict {
                keep: true,
                reason: "durable".to_owned()
            }
        );
        let missing = serde_json::from_str::<Value>(r#"{"reason":"no keep"}"#)
            .unwrap_or_else(|error| panic!("{error}"));
        let issues = parse_verdict(&missing)
            .err()
            .unwrap_or_else(|| panic!("refused"));
        assert_eq!(issues.issues[0].path, "keep");
        assert_eq!(issues.issues[0].message, "Required");
        let empty = serde_json::from_str::<Value>(r#"{"keep":true,"reason":""}"#)
            .unwrap_or_else(|error| panic!("{error}"));
        let issues = parse_verdict(&empty)
            .err()
            .unwrap_or_else(|| panic!("refused"));
        assert_eq!(
            issues.message(),
            "reason: String must contain at least 1 character(s)"
        );
    }

    struct Capture {
        systems: std::sync::Mutex<Vec<String>>,
    }

    impl crate::llm::Transport for Capture {
        fn complete<'a>(
            &'a self,
            request: crate::llm::TransportRequest,
        ) -> crate::llm::TransportFuture<
            'a,
            Result<crate::llm::CompletionResult, crate::llm::LlmError>,
        > {
            Box::pin(async move {
                if let Ok(mut systems) = self.systems.lock() {
                    systems.push(request.messages[0].content.clone());
                }

                Ok(crate::llm::CompletionResult {
                    content: r#"{"keep":true,"reason":"durable"}"#.to_owned(),
                    usage: None,
                })
            })
        }
    }

    async fn system_sent(fragment: Option<&str>) -> String {
        let transport = std::sync::Arc::new(Capture {
            systems: std::sync::Mutex::new(Vec::new()),
        });
        let client = crate::llm::create_llm_client(crate::llm::LlmOptions {
            transport: transport.clone(),
            max_in_flight: 1,
            max_queue: 1,
            models: Box::new(|| ("fast".to_owned(), "deep".to_owned())),
        });

        let _ = judge_fact_durability(
            &client,
            &fact("Rob prefers Postgres", "preference"),
            &JudgeOptions {
                enabled: None,
                signal: None,
                fragment: fragment.map(str::to_owned),
            },
        )
        .await;

        let Ok(systems) = transport.systems.lock() else {
            panic!("capture poisoned");
        };

        systems[0].clone()
    }

    #[tokio::test]
    async fn the_profile_fragment_reaches_the_judge_call_and_nothing_else_changes() {
        let plain = system_sent(None).await;
        let with = system_sent(Some("Keep decisions with their reason.")).await;

        assert_eq!(plain, JUDGE_SYSTEM);
        assert!(with.starts_with(JUDGE_SYSTEM));
        assert!(with.contains("Keep decisions with their reason."));
    }
}
