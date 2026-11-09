pub mod backend;
pub mod extract;
mod schema;
mod session;
mod tool;

use std::collections::HashSet;
use std::time::Duration;

use memory_core::js_json::JsonValue;
use tokio::sync::watch;

use crate::llm::{CompletionUsage, LlmError};

pub use session::{Event, Session, SessionSpec, ToolReply};
pub use tool::{Handler, Tool, ToolSet, ToolSpec};

const NOTE_CHARS: usize = 200;
const MAX_ARGS_BYTES: usize = 16 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub max_steps: u32,
    pub deadline_ms: u64,
    pub max_consecutive_errors: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    Deadline,
    Cancelled,
    StepLimit,
    ErrorBudget,
    Backend(String),
}

impl Failure {
    fn interrupts(&self) -> bool {
        !matches!(self, Failure::Backend(_))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    pub tool: String,
    pub ok: bool,
    pub note: String,
}

#[derive(Debug)]
pub enum Outcome<D> {
    Finished {
        draft: D,
        usage: CompletionUsage,
        steps: Vec<Step>,
    },
    Failed {
        reason: Failure,
        usage: CompletionUsage,
        steps: Vec<Step>,
    },
}

#[derive(Default)]
struct Trace {
    usage: CompletionUsage,
    steps: Vec<Step>,
}

pub async fn run<D: Send>(
    session: &mut dyn Session,
    tools: &ToolSet<D>,
    draft: D,
    prompt: String,
    cfg: &Limits,
    signal: Option<watch::Receiver<bool>>,
) -> Outcome<D> {
    let mut tr = Trace::default();

    let res = tokio::select! {
        r = drive(&mut *session, tools, draft, prompt, cfg, &mut tr) => r,
        () = tokio::time::sleep(Duration::from_millis(cfg.deadline_ms)) => Err(Failure::Deadline),
        () = cancelled(signal) => Err(Failure::Cancelled),
    };

    match res {
        Ok(draft) => Outcome::Finished {
            draft,
            usage: tr.usage,
            steps: tr.steps,
        },
        Err(reason) => {
            if reason.interrupts() {
                session.interrupt().await;
            }

            Outcome::Failed {
                reason,
                usage: tr.usage,
                steps: tr.steps,
            }
        }
    }
}

async fn drive<D>(
    session: &mut dyn Session,
    tools: &ToolSet<D>,
    mut draft: D,
    prompt: String,
    cfg: &Limits,
    tr: &mut Trace,
) -> Result<D, Failure> {
    session.send(prompt).await.map_err(backend)?;

    let mut seen: HashSet<(String, String)> = HashSet::new();
    let mut errs: u32 = 0;

    loop {
        match session.next().await.map_err(backend)? {
            Event::Usage(u) => tr.usage = sum(&tr.usage, &u),
            Event::Text(_) => {}
            Event::Done => return Ok(draft),
            Event::ToolCall { id, name, args } => {
                if tr.steps.len() >= cfg.max_steps as usize {
                    return Err(Failure::StepLimit);
                }

                let reply = match call(tools, &mut draft, &mut seen, &name, &args) {
                    Ok(text) => ToolReply { ok: true, text },
                    Err(text) => ToolReply { ok: false, text },
                };

                tr.steps.push(Step {
                    tool: name,
                    ok: reply.ok,
                    note: reply.text.chars().take(NOTE_CHARS).collect(),
                });

                errs = if reply.ok { 0 } else { errs + 1 };

                session.reply(&id, reply).await.map_err(backend)?;

                if errs > 0 && errs >= cfg.max_consecutive_errors {
                    return Err(Failure::ErrorBudget);
                }
            }
        }
    }
}

fn call<D>(
    tools: &ToolSet<D>,
    draft: &mut D,
    seen: &mut HashSet<(String, String)>,
    name: &str,
    args: &JsonValue,
) -> Result<String, String> {
    let tool = tools
        .find(name)
        .ok_or_else(|| format!("unknown tool {name}"))?;

    let raw = args.to_json_string();

    if raw.len() > MAX_ARGS_BYTES {
        return Err(format!(
            "arguments are too large: {} bytes, at most {MAX_ARGS_BYTES}",
            raw.len()
        ));
    }

    schema::check(&tool.spec.schema, args).map_err(|err| format!("invalid arguments: {err}"))?;

    let key = (name.to_owned(), raw);

    if tool.once && seen.contains(&key) {
        return Err(format!("{name} was already called with these arguments"));
    }

    let res = (tool.handler)(draft, args)?;

    if tool.once {
        seen.insert(key);
    }

    Ok(res)
}

async fn cancelled(signal: Option<watch::Receiver<bool>>) {
    let Some(mut rx) = signal else {
        std::future::pending::<()>().await;
        return;
    };

    loop {
        if *rx.borrow_and_update() {
            return;
        }

        if rx.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

fn backend(err: LlmError) -> Failure {
    Failure::Backend(err.message)
}

fn sum(a: &CompletionUsage, b: &CompletionUsage) -> CompletionUsage {
    CompletionUsage {
        input_tokens: plus(a.input_tokens, b.input_tokens),
        output_tokens: plus(a.output_tokens, b.output_tokens),
    }
}

fn plus(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    match (a, b) {
        (None, None) => None,
        (x, y) => Some(x.unwrap_or(0.0) + y.unwrap_or(0.0)),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use crate::llm::TransportFuture;

    use super::*;

    enum Item {
        Ev(Event),
        Hang,
        Fail(String),
    }

    struct Script {
        items: VecDeque<Item>,
        sent: Vec<String>,
        replies: Vec<(String, ToolReply)>,
        interrupts: u32,
    }

    impl Script {
        fn new(items: Vec<Item>) -> Self {
            Self {
                items: items.into(),
                sent: Vec::new(),
                replies: Vec::new(),
                interrupts: 0,
            }
        }
    }

    impl Session for Script {
        fn send<'a>(&'a mut self, prompt: String) -> TransportFuture<'a, Result<(), LlmError>> {
            Box::pin(async move {
                self.sent.push(prompt);
                Ok(())
            })
        }

        fn next<'a>(&'a mut self) -> TransportFuture<'a, Result<Event, LlmError>> {
            Box::pin(async move {
                match self.items.pop_front() {
                    Some(Item::Ev(e)) => Ok(e),
                    Some(Item::Fail(m)) => Err(LlmError::message(m)),
                    Some(Item::Hang) | None => {
                        std::future::pending::<()>().await;
                        Ok(Event::Done)
                    }
                }
            })
        }

        fn reply<'a>(
            &'a mut self,
            id: &'a str,
            res: ToolReply,
        ) -> TransportFuture<'a, Result<(), LlmError>> {
            Box::pin(async move {
                self.replies.push((id.to_owned(), res));
                Ok(())
            })
        }

        fn interrupt<'a>(&'a mut self) -> TransportFuture<'a, ()> {
            Box::pin(async move {
                self.interrupts += 1;
            })
        }
    }

    fn json(s: &str) -> JsonValue {
        JsonValue::from_json_str(s).unwrap_or(JsonValue::Null)
    }

    fn lim() -> Limits {
        Limits {
            max_steps: 20,
            deadline_ms: 5_000,
            max_consecutive_errors: 3,
        }
    }

    fn call_item(id: &str, name: &str, args: &str) -> Item {
        Item::Ev(Event::ToolCall {
            id: id.to_owned(),
            name: name.to_owned(),
            args: json(args),
        })
    }

    fn done() -> Item {
        Item::Ev(Event::Done)
    }

    fn usage(i: f64, o: f64) -> Item {
        Item::Ev(Event::Usage(CompletionUsage {
            input_tokens: Some(i),
            output_tokens: Some(o),
        }))
    }

    fn tools() -> ToolSet<Vec<String>> {
        let schema = json(
            r#"{"type":"object","required":["text"],"properties":{"text":{"type":"string","minLength":1},"kind":{"enum":["fact","decision"]}},"additionalProperties":false}"#,
        );

        let add = Tool::new(
            ToolSpec {
                name: "add".to_owned(),
                desc: "adds a note".to_owned(),
                schema: schema.clone(),
            },
            true,
            |d: &mut Vec<String>, a: &JsonValue| {
                let t = a
                    .get("text")
                    .and_then(JsonValue::as_str)
                    .unwrap_or_default();

                if t == "boom" {
                    return Err("boom is refused".to_owned());
                }

                d.push(t.to_owned());
                Ok(format!("added {t}"))
            },
        );

        let note = Tool::new(
            ToolSpec {
                name: "note".to_owned(),
                desc: "adds a repeatable note".to_owned(),
                schema,
            },
            false,
            |d: &mut Vec<String>, a: &JsonValue| {
                let t = a
                    .get("text")
                    .and_then(JsonValue::as_str)
                    .unwrap_or_default();

                d.push(format!("n:{t}"));
                Ok("noted".to_owned())
            },
        );

        ToolSet::new(vec![add, note])
    }

    async fn go(
        items: Vec<Item>,
        cfg: Limits,
        signal: Option<watch::Receiver<bool>>,
    ) -> (Outcome<Vec<String>>, Script) {
        let mut s = Script::new(items);
        let out = run(&mut s, &tools(), Vec::new(), "p".to_owned(), &cfg, signal).await;
        (out, s)
    }

    fn failed(out: &Outcome<Vec<String>>) -> Option<&Failure> {
        match out {
            Outcome::Failed { reason, .. } => Some(reason),
            Outcome::Finished { .. } => None,
        }
    }

    fn steps(out: &Outcome<Vec<String>>) -> &[Step] {
        match out {
            Outcome::Finished { steps, .. } | Outcome::Failed { steps, .. } => steps,
        }
    }

    #[tokio::test]
    async fn the_draft_is_returned_when_the_session_is_done() {
        let items = vec![call_item("1", "add", r#"{"text":"a"}"#), done()];
        let (out, s) = go(items, lim(), None).await;

        assert!(matches!(&out, Outcome::Finished { draft, .. } if draft == &["a".to_owned()]));
        assert_eq!(s.sent, vec!["p".to_owned()]);
        assert_eq!(s.replies.len(), 1);
        assert_eq!(s.replies[0].0, "1");
        assert!(s.replies[0].1.ok);
        assert_eq!(s.interrupts, 0);
    }

    #[tokio::test]
    async fn text_events_do_not_end_the_loop() {
        let items = vec![
            Item::Ev(Event::Text("thinking".to_owned())),
            call_item("1", "add", r#"{"text":"a"}"#),
            done(),
        ];
        let (out, _) = go(items, lim(), None).await;

        assert!(matches!(&out, Outcome::Finished { draft, .. } if draft.len() == 1));
    }

    #[tokio::test]
    async fn usage_from_every_event_is_summed() {
        let items = vec![
            usage(10.0, 2.0),
            call_item("1", "add", r#"{"text":"a"}"#),
            usage(5.0, 1.0),
            done(),
        ];
        let (out, _) = go(items, lim(), None).await;

        let total = match out {
            Outcome::Finished { usage, .. } | Outcome::Failed { usage, .. } => usage,
        };
        assert_eq!(total.input_tokens, Some(15.0));
        assert_eq!(total.output_tokens, Some(3.0));
    }

    #[tokio::test]
    async fn usage_stays_unreported_when_no_event_carries_it() {
        let (out, _) = go(vec![done()], lim(), None).await;

        let total = match out {
            Outcome::Finished { usage, .. } | Outcome::Failed { usage, .. } => usage,
        };
        assert_eq!(total, CompletionUsage::default());
    }

    #[tokio::test]
    async fn a_schema_failure_is_a_tool_error_and_the_draft_is_untouched() {
        let items = vec![
            call_item("1", "add", r#"{"text":""}"#),
            call_item("2", "add", r#"{"text":"a","extra":1}"#),
            done(),
        ];
        let (out, s) = go(items, lim(), None).await;

        assert!(matches!(&out, Outcome::Finished { draft, .. } if draft.is_empty()));
        assert!(!s.replies[0].1.ok);
        assert!(s.replies[0].1.text.contains("$.text"));
        assert!(!s.replies[1].1.ok);
        assert!(s.replies[1].1.text.contains("unexpected property"));
        assert!(steps(&out).iter().all(|st| !st.ok));
    }

    #[tokio::test]
    async fn an_unknown_tool_is_a_tool_error() {
        let items = vec![call_item("1", "nope", "{}"), done()];
        let (_, s) = go(items, lim(), None).await;

        assert!(!s.replies[0].1.ok);
        assert_eq!(s.replies[0].1.text, "unknown tool nope");
    }

    #[tokio::test]
    async fn a_handler_error_goes_back_to_the_model_and_the_loop_goes_on() {
        let items = vec![
            call_item("1", "add", r#"{"text":"boom"}"#),
            call_item("2", "add", r#"{"text":"a"}"#),
            done(),
        ];
        let (out, s) = go(items, lim(), None).await;

        assert_eq!(s.replies[0].1.text, "boom is refused");
        assert!(!s.replies[0].1.ok);
        assert!(matches!(&out, Outcome::Finished { draft, .. } if draft == &["a".to_owned()]));
    }

    #[tokio::test]
    async fn consecutive_tool_errors_stop_the_loop_and_interrupt_the_session() {
        let cfg = Limits {
            max_consecutive_errors: 2,
            ..lim()
        };
        let items = vec![
            call_item("1", "nope", "{}"),
            call_item("2", "nope", "{}"),
            call_item("3", "add", r#"{"text":"a"}"#),
            done(),
        ];
        let (out, s) = go(items, cfg, None).await;

        assert_eq!(failed(&out), Some(&Failure::ErrorBudget));
        assert_eq!(steps(&out).len(), 2);
        assert_eq!(s.interrupts, 1);
        assert_eq!(s.replies.len(), 2);
    }

    #[tokio::test]
    async fn a_success_resets_the_consecutive_error_count() {
        let cfg = Limits {
            max_consecutive_errors: 2,
            ..lim()
        };
        let items = vec![
            call_item("1", "nope", "{}"),
            call_item("2", "add", r#"{"text":"a"}"#),
            call_item("3", "nope", "{}"),
            call_item("4", "add", r#"{"text":"b"}"#),
            done(),
        ];
        let (out, _) = go(items, cfg, None).await;

        assert!(matches!(&out, Outcome::Finished { draft, .. } if draft.len() == 2));
    }

    #[tokio::test]
    async fn the_step_limit_stops_the_loop_and_interrupts_the_session() {
        let cfg = Limits {
            max_steps: 2,
            ..lim()
        };
        let items = vec![
            call_item("1", "note", r#"{"text":"a"}"#),
            call_item("2", "note", r#"{"text":"b"}"#),
            call_item("3", "note", r#"{"text":"c"}"#),
            done(),
        ];
        let (out, s) = go(items, cfg, None).await;

        assert_eq!(failed(&out), Some(&Failure::StepLimit));
        assert_eq!(steps(&out).len(), 2);
        assert_eq!(s.replies.len(), 2);
        assert_eq!(s.interrupts, 1);
    }

    #[tokio::test]
    async fn a_stalled_backend_hits_the_deadline_and_is_interrupted() {
        let cfg = Limits {
            deadline_ms: 30,
            ..lim()
        };
        let (out, s) = go(vec![Item::Hang], cfg, None).await;

        assert_eq!(failed(&out), Some(&Failure::Deadline));
        assert_eq!(s.interrupts, 1);
    }

    #[tokio::test]
    async fn cancellation_interrupts_the_session_and_fails_the_run() {
        let (tx, rx) = watch::channel(false);
        assert!(tx.send(true).is_ok());

        let (out, s) = go(vec![Item::Hang], lim(), Some(rx)).await;

        assert_eq!(failed(&out), Some(&Failure::Cancelled));
        assert_eq!(s.interrupts, 1);
    }

    #[tokio::test]
    async fn an_unset_signal_does_not_cancel() {
        let (tx, rx) = watch::channel(false);
        let items = vec![call_item("1", "add", r#"{"text":"a"}"#), done()];
        let (out, _) = go(items, lim(), Some(rx)).await;

        assert!(matches!(out, Outcome::Finished { .. }));
        drop(tx);
    }

    #[tokio::test]
    async fn an_exact_duplicate_call_to_a_once_tool_is_rejected_and_not_run_twice() {
        let items = vec![
            call_item("1", "add", r#"{"text":"a"}"#),
            call_item("2", "add", r#"{"text":"a"}"#),
            done(),
        ];
        let (out, s) = go(items, lim(), None).await;

        assert!(matches!(&out, Outcome::Finished { draft, .. } if draft == &["a".to_owned()]));
        assert!(!s.replies[1].1.ok);
        assert!(s.replies[1].1.text.contains("already called"));
        assert_eq!(steps(&out).len(), 2);
    }

    #[tokio::test]
    async fn a_different_argument_is_not_a_duplicate() {
        let items = vec![
            call_item("1", "add", r#"{"text":"a"}"#),
            call_item("2", "add", r#"{"text":"b"}"#),
            done(),
        ];
        let (out, _) = go(items, lim(), None).await;

        assert!(matches!(&out, Outcome::Finished { draft, .. } if draft.len() == 2));
    }

    #[tokio::test]
    async fn a_call_that_failed_is_not_counted_as_made() {
        let items = vec![
            call_item("1", "add", r#"{"text":"boom"}"#),
            call_item("2", "add", r#"{"text":"boom"}"#),
            done(),
        ];
        let (_, s) = go(items, lim(), None).await;

        assert_eq!(s.replies[1].1.text, "boom is refused");
    }

    #[tokio::test]
    async fn a_tool_that_is_not_once_may_repeat() {
        let items = vec![
            call_item("1", "note", r#"{"text":"a"}"#),
            call_item("2", "note", r#"{"text":"a"}"#),
            done(),
        ];
        let (out, _) = go(items, lim(), None).await;

        assert!(matches!(&out, Outcome::Finished { draft, .. } if draft.len() == 2));
    }

    #[tokio::test]
    async fn a_backend_error_fails_the_run_without_an_interrupt() {
        let (out, s) = go(vec![Item::Fail("down".to_owned())], lim(), None).await;

        assert_eq!(failed(&out), Some(&Failure::Backend("down".to_owned())));
        assert_eq!(s.interrupts, 0);
    }

    #[tokio::test]
    async fn oversized_arguments_are_refused_before_the_handler() {
        let big = format!(r#"{{"text":"{}"}}"#, "x".repeat(MAX_ARGS_BYTES));
        let items = vec![call_item("1", "add", &big), done()];
        let (out, s) = go(items, lim(), None).await;

        assert!(matches!(&out, Outcome::Finished { draft, .. } if draft.is_empty()));
        assert!(s.replies[0].1.text.contains("too large"));
    }

    #[tokio::test]
    async fn calls_in_one_turn_run_in_order() {
        let items = vec![
            call_item("1", "add", r#"{"text":"a"}"#),
            call_item("2", "note", r#"{"text":"b"}"#),
            call_item("3", "add", r#"{"text":"c"}"#),
            done(),
        ];
        let (out, s) = go(items, lim(), None).await;

        let ids: Vec<&str> = s.replies.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, vec!["1", "2", "3"]);
        assert!(matches!(
            &out,
            Outcome::Finished { draft, .. }
                if draft == &["a".to_owned(), "n:b".to_owned(), "c".to_owned()]
        ));
    }

    #[tokio::test]
    async fn the_step_trace_names_the_tool_and_a_short_result() {
        let items = vec![
            call_item("1", "add", r#"{"text":"a"}"#),
            call_item("2", "nope", "{}"),
            done(),
        ];
        let (out, _) = go(items, lim(), None).await;

        assert_eq!(
            steps(&out),
            &[
                Step {
                    tool: "add".to_owned(),
                    ok: true,
                    note: "added a".to_owned(),
                },
                Step {
                    tool: "nope".to_owned(),
                    ok: false,
                    note: "unknown tool nope".to_owned(),
                },
            ]
        );
    }

    #[tokio::test]
    async fn a_long_result_is_cut_in_the_trace_and_not_in_the_reply() {
        let long = "x".repeat(500);
        let args = format!(r#"{{"text":"{long}"}}"#);
        let items = vec![call_item("1", "add", &args), done()];
        let (out, s) = go(items, lim(), None).await;

        assert_eq!(steps(&out)[0].note.chars().count(), NOTE_CHARS);
        assert!(s.replies[0].1.text.chars().count() > NOTE_CHARS);
    }

    #[tokio::test]
    async fn a_failed_run_still_reports_the_steps_it_took() {
        let cfg = Limits {
            max_consecutive_errors: 1,
            ..lim()
        };
        let items = vec![
            call_item("1", "add", r#"{"text":"a"}"#),
            call_item("2", "nope", "{}"),
        ];
        let (out, _) = go(items, cfg, None).await;

        assert_eq!(failed(&out), Some(&Failure::ErrorBudget));
        assert_eq!(steps(&out).len(), 2);
    }

    fn assert_send<T: Send>(_: &T) {}

    #[test]
    fn the_run_future_and_its_outcome_are_send() {
        let mut s = Script::new(Vec::new());
        let t = tools();
        let cfg = lim();
        let fut = run(&mut s, &t, Vec::<String>::new(), String::new(), &cfg, None);
        assert_send(&fut);

        let out: Outcome<Vec<String>> = Outcome::Failed {
            reason: Failure::Deadline,
            usage: CompletionUsage::default(),
            steps: Vec::new(),
        };
        assert_send(&out);
    }
}
