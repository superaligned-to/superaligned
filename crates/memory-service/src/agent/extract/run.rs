use std::sync::Arc;

use memory_core::entity_alias::{AliasBook, AliasEntry};

use super::draft::Draft;
use super::lookup::Lookup;
use super::tools::tool_set;
use super::vocab::Vocab;
use crate::agent::{Failure, Limits, Outcome, SessionSpec, Step, run};
use crate::buffer::Turn;
use crate::extraction::{ExtractionOutput, extraction_guidance, transcript};
use crate::llm::{CompletionUsage, LlmClient, LlmError, Tier};

pub const MAX_STEPS: u32 = 60;
pub const MAX_CONSECUTIVE_ERRORS: u32 = 4;
pub const DEADLINE_FACTOR: u64 = 3;

pub struct ToolOptions {
    pub guidance: Option<String>,
    pub vocab: Arc<Vocab>,
    pub lookup: Arc<dyn Lookup>,
    pub aliases: Vec<AliasEntry>,
    pub batch: String,
    pub at: String,
    pub timeout_ms: u64,
    pub limits: Option<Limits>,
}

pub struct Extracted {
    pub output: ExtractionOutput,
    pub book: AliasBook,
    pub usage: CompletionUsage,
    pub steps: Vec<Step>,
}

#[must_use]
pub fn system_prompt(guidance: &str, vocab: &Vocab) -> String {
    let mut out = guidance.trim_end().to_owned();

    out.push('\n');
    out.push_str(&vocab.extras_block());

    if let Some(f) = vocab
        .fragment
        .as_deref()
        .map(str::trim)
        .filter(|f| !f.is_empty())
    {
        out.push('\n');
        out.push_str(f);
        out.push('\n');
    }

    out
}

fn describe(f: &Failure) -> String {
    match f {
        Failure::Deadline => "the run passed its deadline".to_owned(),
        Failure::Cancelled => "the run was cancelled".to_owned(),
        Failure::StepLimit => "the model used every tool step without finishing".to_owned(),
        Failure::ErrorBudget => "the model kept sending tool calls that were refused".to_owned(),
        Failure::Backend(m) => m.clone(),
    }
}

pub async fn extract_via_tools(
    client: &LlmClient,
    turns: &[Turn],
    opts: ToolOptions,
) -> Result<Extracted, LlmError> {
    if turns.is_empty() {
        return Ok(Extracted {
            output: ExtractionOutput {
                facts: Vec::new(),
                corrections: Vec::new(),
            },
            book: AliasBook::new(opts.aliases),
            usage: CompletionUsage::default(),
            steps: Vec::new(),
        });
    }

    let guidance = opts.guidance.clone().unwrap_or_else(extraction_guidance);
    let tools = tool_set(Arc::clone(&opts.vocab));
    let spec = SessionSpec {
        system: system_prompt(&guidance, &opts.vocab),
        tools: tools.specs(),
    };
    let mut session = client
        .open_session(Tier::Fast, spec, opts.timeout_ms)
        .await?;
    let draft = Draft::new(opts.lookup, opts.aliases, opts.batch, opts.at);
    let limits = opts.limits.unwrap_or(Limits {
        max_steps: MAX_STEPS,
        deadline_ms: opts.timeout_ms.saturating_mul(DEADLINE_FACTOR),
        max_consecutive_errors: MAX_CONSECUTIVE_ERRORS,
    });

    match run(
        &mut *session,
        &tools,
        draft,
        transcript(turns),
        &limits,
        None,
    )
    .await
    {
        Outcome::Finished {
            draft,
            usage,
            steps,
        } => Ok(Extracted {
            output: ExtractionOutput {
                facts: draft.notes,
                corrections: draft.corrections,
            },
            book: draft.book,
            usage,
            steps,
        }),
        Outcome::Failed { reason, .. } => Err(LlmError::message(format!(
            "extraction failed: {}",
            describe(&reason)
        ))),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use memory_core::js_json::JsonValue;

    use super::*;
    use crate::agent::extract::lookup::NoLookup;
    use crate::agent::{Event, Session, ToolReply};
    use crate::buffer::Role;
    use crate::llm::{
        CompletionResult, LlmOptions, SessionRequest, Transport, TransportFuture, TransportRequest,
        create_llm_client,
    };
    use crate::profile::{Category, EdgeType, EntityType, Instructions, Vocabulary};

    type Replies = Arc<Mutex<Vec<ToolReply>>>;

    struct Script {
        events: VecDeque<Event>,
        replies: Replies,
    }

    impl Session for Script {
        fn send<'a>(&'a mut self, _p: String) -> TransportFuture<'a, Result<(), LlmError>> {
            Box::pin(async { Ok(()) })
        }

        fn next<'a>(&'a mut self) -> TransportFuture<'a, Result<Event, LlmError>> {
            Box::pin(async move { Ok(self.events.pop_front().unwrap_or(Event::Done)) })
        }

        fn reply<'a>(
            &'a mut self,
            _id: &'a str,
            res: ToolReply,
        ) -> TransportFuture<'a, Result<(), LlmError>> {
            Box::pin(async move {
                if let Ok(mut held) = self.replies.lock() {
                    held.push(res);
                }

                Ok(())
            })
        }

        fn interrupt<'a>(&'a mut self) -> TransportFuture<'a, ()> {
            Box::pin(async {})
        }
    }

    struct Fake {
        script: Mutex<Option<Script>>,
    }

    impl Transport for Fake {
        fn complete<'a>(
            &'a self,
            _r: TransportRequest,
        ) -> TransportFuture<'a, Result<CompletionResult, LlmError>> {
            Box::pin(async { Err(LlmError::message("no completions")) })
        }

        fn session<'a>(
            &'a self,
            _r: SessionRequest,
        ) -> TransportFuture<'a, Result<Box<dyn Session>, LlmError>> {
            Box::pin(async move {
                let held = self.script.lock().ok().and_then(|mut g| g.take());

                held.map(|s| Box::new(s) as Box<dyn Session>)
                    .ok_or_else(|| LlmError::message("script already used"))
            })
        }
    }

    fn call(name: &str, args: &str) -> Event {
        Event::ToolCall {
            id: format!("c-{name}"),
            name: name.to_owned(),
            args: JsonValue::from_json_str(args).unwrap_or(JsonValue::Null),
        }
    }

    fn client(events: Vec<Event>) -> (LlmClient, Replies) {
        let replies: Replies = Arc::new(Mutex::new(Vec::new()));
        let fake = Fake {
            script: Mutex::new(Some(Script {
                events: events.into(),
                replies: Arc::clone(&replies),
            })),
        };
        let c = create_llm_client(LlmOptions {
            transport: Arc::new(fake),
            max_in_flight: 1,
            max_queue: 1,
            models: Box::new(|| ("m".to_owned(), "m".to_owned())),
        });

        (c, replies)
    }

    fn turns() -> Vec<Turn> {
        vec![Turn {
            role: Role::User,
            content: "billing refunds failed, auth tokens expired mid-request".to_owned(),
            at: "2026-11-09T10:00:00.000Z".to_owned(),
            token_id: None,
        }]
    }

    fn profile() -> Vocabulary {
        Vocabulary {
            instructions: Instructions::default(),
            entity_types: vec![EntityType {
                prefix: "module".to_owned(),
                desc: "A component".to_owned(),
                actor: false,
                color: None,
            }],
            categories: vec![Category {
                name: "fix_pattern".to_owned(),
                desc: "A fix".to_owned(),
                base_importance: 0.7,
            }],
            edge_types: vec![EdgeType {
                name: "depends_on".to_owned(),
                desc: "Needs".to_owned(),
                from: vec!["module".to_owned()],
                to: vec!["module".to_owned()],
                weight: 0.6,
                timeless: false,
            }],
        }
    }

    fn opts(vocab: Vocabulary, limits: Option<Limits>) -> ToolOptions {
        ToolOptions {
            guidance: None,
            vocab: Arc::new(Vocab::new(&vocab)),
            lookup: Arc::new(NoLookup),
            aliases: Vec::new(),
            batch: "b1".to_owned(),
            at: "2026-11-09T10:00:00.000Z".to_owned(),
            timeout_ms: 1000,
            limits,
        }
    }

    #[tokio::test]
    async fn a_note_with_an_entity_and_a_relation_reaches_the_output() {
        let (c, _) = client(vec![
            call(
                "add_note",
                r#"{"text":"Billing depends on auth","kind":"fact","about":"module:billing"}"#,
            ),
            call(
                "link",
                r#"{"from":"module:billing","to":"module:auth","type":"depends_on","note":"n1"}"#,
            ),
            Event::Done,
        ]);

        let got = extract_via_tools(&c, &turns(), opts(profile(), None)).await;
        let Ok(got) = got else {
            panic!("extraction failed");
        };

        assert_eq!(got.output.facts.len(), 1);
        assert_eq!(
            got.output.facts[0].entity_ref.as_deref(),
            Some("module:billing")
        );
        assert_eq!(
            got.output.facts[0].relations,
            vec![("depends_on".to_owned(), "module:auth".to_owned())]
        );
        assert_eq!(got.steps.len(), 2);
    }

    #[tokio::test]
    async fn a_tool_error_is_answered_and_the_corrected_call_lands() {
        let (c, replies) = client(vec![
            call(
                "add_note",
                r#"{"text":"x","kind":"fact","about":"ticket:1"}"#,
            ),
            call(
                "add_note",
                r#"{"text":"x","kind":"fact","about":"project:billing"}"#,
            ),
            Event::Done,
        ]);

        let got = extract_via_tools(&c, &turns(), opts(Vocabulary::default(), None)).await;
        let Ok(got) = got else {
            panic!("extraction failed");
        };
        let held = replies.lock().map(|g| g.clone()).unwrap_or_default();

        assert!(!held[0].ok);
        assert!(
            held[0].text.contains("unknown entity prefix 'ticket'"),
            "{}",
            held[0].text
        );
        assert!(
            held[0].text.contains("person, project, company"),
            "{}",
            held[0].text
        );
        assert!(held[1].ok);
        assert_eq!(got.output.facts.len(), 1);
    }

    #[tokio::test]
    async fn the_default_vocabulary_refuses_a_profile_category() {
        let (c, replies) = client(vec![
            call("add_note", r#"{"text":"x","kind":"fix_pattern"}"#),
            Event::Done,
        ]);

        let got = extract_via_tools(&c, &turns(), opts(Vocabulary::default(), None)).await;
        let held = replies.lock().map(|g| g.clone()).unwrap_or_default();

        assert!(got.is_ok_and(|g| g.output.facts.is_empty()));
        assert!(!held[0].ok);
    }

    #[tokio::test]
    async fn an_alias_is_staged_and_later_notes_resolve_through_it() {
        let (c, _) = client(vec![
            call(
                "add_note",
                r#"{"text":"Auth is slow","kind":"fact","about":"module:auth"}"#,
            ),
            call("alias", r#"{"name":"auth service","entity":"module:auth"}"#),
            call(
                "add_note",
                r#"{"text":"Auth service needs a retry","kind":"fact","about":"auth service"}"#,
            ),
            Event::Done,
        ]);

        let got = extract_via_tools(&c, &turns(), opts(profile(), None)).await;
        let Ok(got) = got else {
            panic!("extraction failed");
        };

        assert_eq!(got.book.staged().len(), 1);
        assert_eq!(
            got.output.facts[1].entity_ref.as_deref(),
            Some("module:auth")
        );
    }

    #[tokio::test]
    async fn a_correction_needs_a_stored_note_id() {
        let (c, replies) = client(vec![
            call(
                "correct",
                r#"{"target":"mem-12345678","text":"It is 20 minutes"}"#,
            ),
            Event::Done,
        ]);

        let got = extract_via_tools(&c, &turns(), opts(profile(), None)).await;
        let held = replies.lock().map(|g| g.clone()).unwrap_or_default();

        assert!(got.is_ok_and(|g| g.output.corrections.is_empty()));
        assert!(held[0].text.contains("not a stored note id"));
    }

    #[tokio::test]
    async fn a_step_limit_failure_returns_no_output() {
        let calls = (0..5)
            .map(|_| call("recall", r#"{"query":"auth"}"#))
            .collect();
        let (c, _) = client(calls);
        let lim = Limits {
            max_steps: 2,
            deadline_ms: 1000,
            max_consecutive_errors: 4,
        };

        let got = extract_via_tools(&c, &turns(), opts(profile(), Some(lim))).await;

        assert!(got.is_err_and(|e| e.message.contains("every tool step")));
    }

    #[tokio::test]
    async fn an_empty_batch_opens_no_session() {
        let (c, _) = client(Vec::new());

        let got = extract_via_tools(&c, &[], opts(profile(), None)).await;

        assert!(got.is_ok_and(|g| g.output.facts.is_empty() && g.steps.is_empty()));
    }
}
