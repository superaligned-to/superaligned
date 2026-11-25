use std::sync::Arc;

use bfm_core::entity_alias::{AliasBook, AliasEntry};

use super::draft::{Draft, NoteCorrection};
use super::lookup::Lookup;
use super::tools::tool_set;
use super::vocab::Vocab;
use crate::agent::{Failure, Limits, Outcome, SessionSpec, Step, run};
use crate::buffer::Turn;
use crate::extraction::{ExtractionOutput, extraction_guidance, transcript};
use crate::llm::{CompletionUsage, Job, LlmClient, LlmError};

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
    pub corrections: Vec<NoteCorrection>,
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
            corrections: Vec::new(),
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
        .open_session(Job::Extraction, spec, opts.timeout_ms)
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
                corrections: Vec::new(),
            },
            corrections: draft.corrections,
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

    use serde_json::Value;

    use super::*;
    use crate::agent::extract::lookup::NoLookup;
    use crate::agent::{Event, Session, ToolReply};
    use crate::buffer::Role;
    use crate::llm::{
        CompletionResult, LlmOptions, SessionRequest, Transport, TransportFuture, TransportRequest,
        create_llm_client,
    };
    use bfm_core::vocab::EdgeRole;
    use bfm_service::profile::{
        Category, EdgeType, EntityType, Instructions, Vocabulary, compile, default_profile,
    };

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
            args: serde_json::from_str::<Value>(args).unwrap_or(Value::Null),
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
                dashed: false,
                extract: true,
            }],
            categories: vec![Category {
                name: "fix_pattern".to_owned(),
                desc: "A fix".to_owned(),
                base_importance: 0.7,
                extract: true,
            }],
            edge_types: vec![EdgeType {
                name: "relation".to_owned(),
                desc: "Needs".to_owned(),
                from: vec!["module".to_owned()],
                to: vec!["module".to_owned()],
                weight: 0.6,
                timeless: false,
                role: Some(EdgeRole::Label),
            }],
        }
    }

    fn opts(vocab: &Vocabulary, limits: Option<Limits>) -> ToolOptions {
        ToolOptions {
            guidance: None,
            vocab: Arc::new(Vocab::new(vocab)),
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
                r#"{"text":"Billing depends on auth","kind":"fix_pattern","about":"module:billing"}"#,
            ),
            call(
                "link",
                r#"{"from":"module:billing","to":"module:auth","type":"relation","note":"n1"}"#,
            ),
            Event::Done,
        ]);

        let got = extract_via_tools(&c, &turns(), opts(&profile(), None)).await;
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
            vec![("relation".to_owned(), "module:auth".to_owned())]
        );
        assert_eq!(got.steps.len(), 2);
    }

    #[tokio::test]
    async fn explicit_none_advertises_an_open_category_and_no_link_tool() {
        let cfg = bfm_service::config::parse_config(
            &serde_json::json!({"default_ontology": "none"}),
            &bfm_core::compat::Env::new(),
            "/fixture-home",
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let (profile, _) =
            bfm_service::profile::load_configured(&cfg, None).unwrap_or_else(|e| panic!("{e}"));
        let options = opts(&profile, None);
        let tools = tool_set(Arc::clone(&options.vocab));
        let Some(note) = tools.find("add_note") else {
            panic!("schemaless extraction needs add_note");
        };
        assert_eq!(
            note.spec.schema["properties"]["kind"],
            serde_json::json!({"type": "string"})
        );
        assert!(tools.find("link").is_none());

        let (c, replies) = client(vec![
            call(
                "add_note",
                r#"{"text":"Billing needs a retry","kind":"bad-name"}"#,
            ),
            call(
                "add_note",
                r#"{"text":"Billing needs a retry","kind":"retry_case"}"#,
            ),
            Event::Done,
        ]);
        let got = extract_via_tools(&c, &turns(), options).await;
        let held = replies.lock().map(|g| g.clone()).unwrap_or_default();

        assert!(!held[0].ok);
        assert!(held[1].ok);
        assert!(got.is_ok_and(|g| g.output.facts[0].category == "retry_case"));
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

        let got = extract_via_tools(&c, &turns(), opts(default_profile(), None)).await;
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

        let got = extract_via_tools(&c, &turns(), opts(default_profile(), None)).await;
        let held = replies.lock().map(|g| g.clone()).unwrap_or_default();

        assert!(got.is_ok_and(|g| g.output.facts.is_empty()));
        assert!(!held[0].ok);
    }

    #[tokio::test]
    async fn an_alias_is_staged_and_later_notes_resolve_through_it() {
        let (c, _) = client(vec![
            call(
                "add_note",
                r#"{"text":"Auth is slow","kind":"fix_pattern","about":"module:auth"}"#,
            ),
            call("alias", r#"{"name":"auth service","entity":"module:auth"}"#),
            call(
                "add_note",
                r#"{"text":"Auth service needs a retry","kind":"fix_pattern","about":"auth service"}"#,
            ),
            Event::Done,
        ]);

        let got = extract_via_tools(&c, &turns(), opts(&profile(), None)).await;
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

        let got = extract_via_tools(&c, &turns(), opts(&profile(), None)).await;
        let held = replies.lock().map(|g| g.clone()).unwrap_or_default();

        assert!(got.is_ok_and(|g| g.corrections.is_empty()));
        assert!(held[0].text.contains("not a stored note id"));
    }

    fn stored(id: &str, ns: &str, content: &str, replaced: bool) -> bfm_core::types::MemoryFile {
        let mut fm = bfm_core::types::MemoryFrontmatter::new(
            id,
            "fix_pattern",
            "2026-10-02T10:00:00.000Z",
            "2026-10-02T10:00:00.000Z",
            "observe",
            ns,
        );
        fm.set("entityRef", "module:auth");

        if replaced {
            fm.set("status", "superseded");
            fm.set("supersededBy", "mem-zzzzzzzz");
            fm.set("invalid_at", "2026-10-03T00:00:00.000Z");
        }

        bfm_core::types::MemoryFile {
            locator: format!("{id}.md"),
            frontmatter: fm,
            content: content.to_owned(),
        }
    }

    fn stored_opts(profile: &Vocabulary) -> ToolOptions {
        let files = vec![
            stored("mem-aaaaaaaa", "work", "Auth tokens last 15 minutes", false),
            stored("mem-bbbbbbbb", "other", "Auth keys rotate monthly", false),
            stored("mem-cccccccc", "work", "Auth tokens last 5 minutes", true),
        ];
        let table = bfm_core::entity_alias::build_alias_table(&[]);
        let compiled = compile(profile).unwrap_or_else(|e| panic!("{e}"));
        let mut o = opts(profile, None);

        o.lookup = Arc::new(crate::agent::extract::lookup::Snapshot::build(
            &files, table, 1.8e12, "work", &compiled,
        ));

        o
    }

    async fn run_calls(calls: Vec<Event>) -> (Extracted, Vec<ToolReply>) {
        let (c, replies) = client(calls);
        let Ok(got) = extract_via_tools(&c, &turns(), stored_opts(&profile())).await else {
            panic!("extraction failed");
        };
        let held = replies.lock().map(|g| g.clone()).unwrap_or_default();

        (got, held)
    }

    #[tokio::test]
    async fn a_custom_raw_link_targets_a_stored_note() {
        let mut profile = profile();
        profile.edge_types.push(EdgeType {
            name: "backs".to_owned(),
            desc: "Backs a stored note".to_owned(),
            from: Vec::new(),
            to: Vec::new(),
            weight: 0.8,
            timeless: true,
            role: Some(EdgeRole::Link),
        });
        let options = stored_opts(&profile);
        let (c, _) = client(vec![
            call(
                "add_note",
                r#"{"text":"Billing depends on auth","kind":"fix_pattern"}"#,
            ),
            call(
                "link",
                r#"{"from":"n1","to":"mem-aaaaaaaa","type":"backs"}"#,
            ),
            Event::Done,
        ]);

        let Ok(got) = extract_via_tools(&c, &turns(), options).await else {
            panic!("extraction failed");
        };
        assert_eq!(
            got.output.facts[0].links,
            [("backs".to_owned(), "mem-aaaaaaaa".to_owned())]
        );
    }

    #[tokio::test]
    async fn a_correction_accepts_the_id_recall_returned() {
        let (got, held) = run_calls(vec![
            call("recall", r#"{"query":"auth"}"#),
            call(
                "correct",
                r#"{"target":"mem-aaaaaaaa","text":"Auth tokens last 20 minutes"}"#,
            ),
            Event::Done,
        ])
        .await;

        assert!(held[0].text.contains("mem-aaaaaaaa"));
        assert_eq!(
            got.corrections,
            vec![NoteCorrection {
                id: "mem-aaaaaaaa".to_owned(),
                text: Some("Auth tokens last 20 minutes".to_owned()),
            }]
        );
        assert!(got.output.corrections.is_empty());
    }

    #[tokio::test]
    async fn a_retraction_carries_no_text() {
        let (got, _) = run_calls(vec![
            call("recall", r#"{"query":"auth"}"#),
            call("correct", r#"{"target":"mem-aaaaaaaa"}"#),
            Event::Done,
        ])
        .await;

        assert_eq!(
            got.corrections,
            vec![NoteCorrection {
                id: "mem-aaaaaaaa".to_owned(),
                text: None,
            }]
        );
    }

    #[tokio::test]
    async fn a_correction_of_a_note_in_a_read_only_namespace_is_refused() {
        let (got, held) = run_calls(vec![
            call(
                "correct",
                r#"{"target":"mem-bbbbbbbb","text":"Auth keys rotate weekly"}"#,
            ),
            Event::Done,
        ])
        .await;

        assert!(got.corrections.is_empty());
        assert!(held[0].text.contains("belongs to namespace other"));
    }

    #[tokio::test]
    async fn a_correction_of_a_note_of_this_batch_is_refused() {
        let (got, held) = run_calls(vec![
            call(
                "add_note",
                r#"{"text":"Billing depends on auth","kind":"fix_pattern","about":"module:billing"}"#,
            ),
            call("correct", r#"{"target":"n1","text":"Billing needs auth"}"#),
            Event::Done,
        ])
        .await;

        assert!(got.corrections.is_empty());
        assert!(held[1].text.contains("is a note of this batch"));
    }

    #[tokio::test]
    async fn a_second_correction_of_the_same_id_is_refused() {
        let (got, held) = run_calls(vec![
            call("recall", r#"{"query":"auth"}"#),
            call(
                "correct",
                r#"{"target":"mem-aaaaaaaa","text":"Auth tokens last 20 minutes"}"#,
            ),
            call(
                "correct",
                r#"{"target":"mem-aaaaaaaa","text":"Auth tokens last 30 minutes"}"#,
            ),
            Event::Done,
        ])
        .await;

        assert_eq!(got.corrections.len(), 1);
        assert!(held[2].text.contains("already corrected in this batch"));
    }

    #[tokio::test]
    async fn a_correction_of_a_replaced_note_is_refused() {
        let (got, held) = run_calls(vec![
            call(
                "correct",
                r#"{"target":"mem-cccccccc","text":"Auth tokens last 20 minutes"}"#,
            ),
            Event::Done,
        ])
        .await;

        assert!(got.corrections.is_empty());
        assert!(held[0].text.contains("no longer current"));
    }

    #[tokio::test]
    async fn a_correction_of_a_note_recall_never_returned_is_refused() {
        let (got, held) = run_calls(vec![
            call(
                "correct",
                r#"{"target":"mem-aaaaaaaa","text":"Auth tokens last 20 minutes"}"#,
            ),
            Event::Done,
        ])
        .await;

        assert!(got.corrections.is_empty());
        assert!(held[0].text.contains("not returned by recall"));
    }

    #[tokio::test]
    async fn an_alias_over_a_stored_entity_name_is_refused() {
        let (got, held) = run_calls(vec![
            call(
                "alias",
                r#"{"name":"module:auth","entity":"module:billing"}"#,
            ),
            Event::Done,
        ])
        .await;

        assert!(got.book.staged().is_empty());
        assert!(held[0].text.contains("already an entity"));
    }

    #[tokio::test]
    async fn aliases_per_batch_are_capped() {
        let mut calls: Vec<Event> = (0..9)
            .map(|i| {
                call(
                    "alias",
                    &format!(r#"{{"name":"nick {i}","entity":"module:auth"}}"#),
                )
            })
            .collect();
        calls.push(Event::Done);
        let (got, held) = run_calls(calls).await;

        assert_eq!(got.book.staged().len(), 8);
        assert!(held[8].text.contains("at most 8 aliases"));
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

        let got = extract_via_tools(&c, &turns(), opts(&profile(), Some(lim))).await;

        assert!(got.is_err_and(|e| e.message.contains("every tool step")));
    }

    #[tokio::test]
    async fn an_empty_batch_opens_no_session() {
        let (c, _) = client(Vec::new());

        let got = extract_via_tools(&c, &[], opts(&profile(), None)).await;

        assert!(got.is_ok_and(|g| g.output.facts.is_empty() && g.steps.is_empty()));
    }
}
