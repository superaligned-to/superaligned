use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use memory_service::agent::{Event, Session, ToolReply};
use memory_service::llm::{
    CompletionResult, LlmClient, LlmError, LlmOptions, SessionRequest, Transport, TransportFuture,
    TransportRequest, create_llm_client,
};
use memory_service::profile::Vocabulary;

use super::arm::{Arm, Backend, Kind, Status, supports};
use super::fixture::Conversation;
use super::json_baseline::extract_json;
use super::rule::RunStats;
use super::score::{Totals, score, scored_texts};
use super::tool_loop::{extract_tools, vocabulary_for};

const QUEUE: usize = 256;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CallStats {
    pub calls: usize,
    pub latency_ms: f64,
    pub input_tokens: f64,
    pub output_tokens: f64,
}

struct CountingTransport {
    inner: Arc<dyn Transport>,
    stats: Arc<Mutex<CallStats>>,
}

struct CountingSession {
    inner: Box<dyn Session>,
    stats: Arc<Mutex<CallStats>>,
}

impl Session for CountingSession {
    fn send<'a>(&'a mut self, prompt: String) -> TransportFuture<'a, Result<(), LlmError>> {
        self.inner.send(prompt)
    }

    fn next<'a>(&'a mut self) -> TransportFuture<'a, Result<Event, LlmError>> {
        Box::pin(async move {
            let ev = self.inner.next().await?;

            if let Event::Usage(u) = &ev {
                let mut s = lock(&self.stats);
                s.calls += 1;
                s.input_tokens += u.input_tokens.unwrap_or(0.0);
                s.output_tokens += u.output_tokens.unwrap_or(0.0);
            }

            Ok(ev)
        })
    }

    fn reply<'a>(
        &'a mut self,
        id: &'a str,
        res: ToolReply,
    ) -> TransportFuture<'a, Result<(), LlmError>> {
        self.inner.reply(id, res)
    }

    fn interrupt<'a>(&'a mut self) -> TransportFuture<'a, ()> {
        self.inner.interrupt()
    }
}

impl Transport for CountingTransport {
    fn complete<'a>(
        &'a self,
        request: TransportRequest,
    ) -> TransportFuture<'a, Result<CompletionResult, LlmError>> {
        Box::pin(async move {
            let started = Instant::now();
            let res = self.inner.complete(request).await;
            let ms = started.elapsed().as_secs_f64() * 1000.0;

            let mut s = lock(&self.stats);
            s.calls += 1;
            s.latency_ms += ms;

            if let Ok(r) = &res
                && let Some(u) = &r.usage
            {
                s.input_tokens += u.input_tokens.unwrap_or(0.0);
                s.output_tokens += u.output_tokens.unwrap_or(0.0);
            }

            res
        })
    }

    fn session<'a>(
        &'a self,
        request: SessionRequest,
    ) -> TransportFuture<'a, Result<Box<dyn Session>, LlmError>> {
        Box::pin(async move {
            let inner = self.inner.session(request).await?;

            Ok(Box::new(CountingSession {
                inner,
                stats: Arc::clone(&self.stats),
            }) as Box<dyn Session>)
        })
    }
}

pub struct Model {
    pub label: String,
    pub backend: Backend,
    client: LlmClient,
    stats: Arc<Mutex<CallStats>>,
    timeout_ms: u64,
}

impl Model {
    pub fn new(
        label: &str,
        backend: Backend,
        transport: Arc<dyn Transport>,
        fast: String,
        deep: String,
        max_in_flight: usize,
        timeout_ms: u64,
    ) -> Model {
        let stats = Arc::new(Mutex::new(CallStats::default()));
        let counting = CountingTransport {
            inner: transport,
            stats: Arc::clone(&stats),
        };

        let client = create_llm_client(LlmOptions {
            transport: Arc::new(counting),
            max_in_flight: max_in_flight.max(1),
            max_queue: QUEUE,
            models: Box::new(move || (fast.clone(), deep.clone())),
        });

        Model {
            label: label.to_owned(),
            backend,
            client,
            stats,
            timeout_ms,
        }
    }

    fn take_stats(&self) -> CallStats {
        std::mem::take(&mut *lock(&self.stats))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ConversationRun {
    pub id: String,
    pub totals: Totals,
    pub stats: CallStats,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ArmRun {
    pub arm: &'static str,
    pub model: String,
    pub rows: Vec<ConversationRun>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Skip {
    NotBuilt,
    Unsupported(String),
}

impl ArmRun {
    pub fn totals(&self) -> Totals {
        let mut sum = Totals::default();
        for r in &self.rows {
            sum.add(&r.totals);
        }

        sum
    }

    pub fn stats(&self) -> CallStats {
        let mut sum = CallStats::default();
        for r in &self.rows {
            sum.calls += r.stats.calls;
            sum.latency_ms += r.stats.latency_ms;
            sum.input_tokens += r.stats.input_tokens;
            sum.output_tokens += r.stats.output_tokens;
        }

        sum
    }

    pub fn calls_per_batch(&self) -> f64 {
        self.stats().calls as f64 / self.rows.len().max(1) as f64
    }

    pub fn failures(&self) -> usize {
        self.rows.iter().filter(|r| r.error.is_some()).count()
    }

    pub fn run_stats(&self) -> RunStats {
        let t = self.totals();

        RunStats {
            precision: t.precision(),
            recall: t.recall(),
            calls_per_batch: self.calls_per_batch(),
        }
    }
}

pub async fn run_arm(model: &Model, arm: &Arm, convs: &[Conversation]) -> Result<ArmRun, Skip> {
    if arm.status == Status::NotBuilt {
        return Err(Skip::NotBuilt);
    }

    if !supports(arm, model.backend) {
        return Err(Skip::Unsupported(format!(
            "model backend {:?} cannot run this arm",
            model.backend
        )));
    }

    let vocab = match arm.kind {
        Kind::Json => None,
        Kind::Tools(scope) => Some(vocabulary_for(scope).map_err(Skip::Unsupported)?),
    };
    let mut rows = Vec::with_capacity(convs.len());

    for conv in convs {
        rows.push(run_conversation(model, vocab.as_ref(), conv).await);
    }

    Ok(ArmRun {
        arm: arm.name,
        model: model.label.clone(),
        rows,
    })
}

async fn run_conversation(
    model: &Model,
    vocab: Option<&Vocabulary>,
    conv: &Conversation,
) -> ConversationRun {
    model.take_stats();

    let started = Instant::now();
    let res = match vocab {
        None => extract_json(&model.client, &conv.turns).await,
        Some(v) => extract_tools(&model.client, &conv.turns, v, model.timeout_ms).await,
    };
    let mut stats = model.take_stats();

    if vocab.is_some() {
        stats.latency_ms = started.elapsed().as_secs_f64() * 1000.0;
    }

    match res {
        Ok(out) => ConversationRun {
            id: conv.id.clone(),
            totals: score(conv, &scored_texts(&out)),
            stats,
            error: None,
        },
        Err(err) => ConversationRun {
            id: conv.id.clone(),
            totals: score(conv, &[]),
            stats,
            error: Some(err.message),
        },
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use memory_core::js_json::JsonValue;
    use memory_service::llm::CompletionUsage;

    use super::*;
    use crate::extraction_bench::arm::{ARMS, DEFAULT_ARM, find};
    use crate::extraction_bench::fixture::{Gold, built_in};

    enum Mode {
        Perfect,
        Silent,
        Noisy,
        Garbage,
    }

    struct Fake {
        mode: Mode,
        convs: Vec<Conversation>,
    }

    impl Fake {
        fn texts(&self, user: &str) -> Vec<String> {
            let Some(conv) = self
                .convs
                .iter()
                .find(|c| user.contains(c.turns[0].content.as_str()))
            else {
                return Vec::new();
            };

            let mut texts: Vec<String> = match self.mode {
                Mode::Silent => Vec::new(),
                _ => conv.gold.iter().map(words_for).collect(),
            };

            if matches!(self.mode, Mode::Noisy) {
                texts.push("the weather was pleasant today".to_owned());
            }

            texts
        }

        fn reply(&self, user: &str) -> String {
            let facts: Vec<String> = self.texts(user).iter().map(|t| fact_text(t)).collect();

            format!("{{\"facts\":[{}],\"corrections\":[]}}", facts.join(","))
        }
    }

    fn words_for(g: &Gold) -> String {
        let words: Vec<&str> = g.terms.iter().map(|t| t[0].as_str()).collect();

        words.join(" ")
    }

    fn fact_text(text: &str) -> String {
        format!("{{\"content\":\"{text}\",\"category\":\"fact\",\"confidence\":0.9}}")
    }

    struct Script {
        events: VecDeque<Event>,
        texts: Vec<String>,
        garbage: bool,
    }

    impl Session for Script {
        fn send<'a>(&'a mut self, _prompt: String) -> TransportFuture<'a, Result<(), LlmError>> {
            Box::pin(async { Ok(()) })
        }

        fn next<'a>(&'a mut self) -> TransportFuture<'a, Result<Event, LlmError>> {
            Box::pin(async move {
                if self.events.is_empty() && !self.texts.is_empty() {
                    for t in std::mem::take(&mut self.texts) {
                        let args = JsonValue::from_json_str(&format!(
                            "{{\"text\":\"{t}\",\"kind\":\"fact\",\"confidence\":0.9}}"
                        ))
                        .unwrap_or(JsonValue::Null);

                        self.events.push_back(Event::ToolCall {
                            id: "c".to_owned(),
                            name: if self.garbage { "nope" } else { "add_note" }.to_owned(),
                            args,
                        });
                    }

                    self.events.push_back(Event::Usage(CompletionUsage {
                        input_tokens: Some(100.0),
                        output_tokens: Some(10.0),
                    }));
                }

                Ok(self.events.pop_front().unwrap_or(Event::Done))
            })
        }

        fn reply<'a>(
            &'a mut self,
            _id: &'a str,
            _res: ToolReply,
        ) -> TransportFuture<'a, Result<(), LlmError>> {
            Box::pin(async { Ok(()) })
        }

        fn interrupt<'a>(&'a mut self) -> TransportFuture<'a, ()> {
            Box::pin(async {})
        }
    }

    impl Transport for Fake {
        fn complete<'a>(
            &'a self,
            request: TransportRequest,
        ) -> TransportFuture<'a, Result<CompletionResult, LlmError>> {
            Box::pin(async move {
                let user = request
                    .messages
                    .last()
                    .map(|m| m.content.clone())
                    .unwrap_or_default();

                let content = match self.mode {
                    Mode::Garbage => "I could not decide".to_owned(),
                    _ => self.reply(&user),
                };

                Ok(CompletionResult {
                    content,
                    usage: Some(CompletionUsage {
                        input_tokens: Some(100.0),
                        output_tokens: Some(10.0),
                    }),
                })
            })
        }

        fn session<'a>(
            &'a self,
            _request: SessionRequest,
        ) -> TransportFuture<'a, Result<Box<dyn Session>, LlmError>> {
            Box::pin(async move {
                Ok(Box::new(SessionFor {
                    fake: Fake {
                        mode: match self.mode {
                            Mode::Perfect => Mode::Perfect,
                            Mode::Silent => Mode::Silent,
                            Mode::Noisy => Mode::Noisy,
                            Mode::Garbage => Mode::Garbage,
                        },
                        convs: self.convs.clone(),
                    },
                    inner: None,
                }) as Box<dyn Session>)
            })
        }
    }

    struct SessionFor {
        fake: Fake,
        inner: Option<Script>,
    }

    impl Session for SessionFor {
        fn send<'a>(&'a mut self, prompt: String) -> TransportFuture<'a, Result<(), LlmError>> {
            Box::pin(async move {
                self.inner = Some(Script {
                    events: VecDeque::new(),
                    texts: self.fake.texts(&prompt),
                    garbage: matches!(self.fake.mode, Mode::Garbage),
                });

                Ok(())
            })
        }

        fn next<'a>(&'a mut self) -> TransportFuture<'a, Result<Event, LlmError>> {
            Box::pin(async move {
                match self.inner.as_mut() {
                    Some(s) => s.next().await,
                    None => Ok(Event::Done),
                }
            })
        }

        fn reply<'a>(
            &'a mut self,
            _id: &'a str,
            _res: ToolReply,
        ) -> TransportFuture<'a, Result<(), LlmError>> {
            Box::pin(async { Ok(()) })
        }

        fn interrupt<'a>(&'a mut self) -> TransportFuture<'a, ()> {
            Box::pin(async {})
        }
    }

    fn model_on(mode: Mode, backend: Backend) -> (Model, Vec<Conversation>) {
        let convs = built_in().unwrap_or_default();
        let fake = Fake {
            mode,
            convs: convs.clone(),
        };

        (
            Model::new(
                "fake",
                backend,
                Arc::new(fake),
                "fast".to_owned(),
                "deep".to_owned(),
                2,
                5_000,
            ),
            convs,
        )
    }

    async fn arm_run(name: &str, mode: Mode, backend: Backend) -> Result<ArmRun, Skip> {
        let (m, convs) = model_on(mode, backend);

        let Some(arm) = find(name) else {
            panic!("no arm {name}");
        };

        run_arm(&m, &arm, &convs).await
    }

    async fn baseline(mode: Mode) -> ArmRun {
        match arm_run(DEFAULT_ARM, mode, Backend::Other).await {
            Ok(run) => run,
            Err(skip) => panic!("the baseline did not run: {skip:?}"),
        }
    }

    #[tokio::test]
    async fn a_perfect_model_scores_one_and_one_with_one_call_per_batch() {
        let run = baseline(Mode::Perfect).await;
        let t = run.totals();

        assert_eq!(run.rows.len(), 17);
        assert!((t.recall() - 1.0).abs() < 1e-9, "{t:?}");
        assert!((t.precision() - 1.0).abs() < 1e-9, "{t:?}");
        assert!((run.calls_per_batch() - 1.0).abs() < 1e-9);
        assert_eq!(run.failures(), 0);
    }

    #[tokio::test]
    async fn tokens_and_latency_come_from_the_transport() {
        let run = baseline(Mode::Perfect).await;
        let s = run.stats();

        assert_eq!(s.calls, 17);
        assert!((s.input_tokens - 1700.0).abs() < 1e-9);
        assert!((s.output_tokens - 170.0).abs() < 1e-9);
        assert!(s.latency_ms >= 0.0);
        assert!(run.rows.iter().all(|r| r.stats.calls == 1));
    }

    #[tokio::test]
    async fn a_silent_model_has_no_recall_but_no_wrong_facts() {
        let run = baseline(Mode::Silent).await;
        let t = run.totals();

        assert!((t.recall() - 0.0).abs() < 1e-9);
        assert!((t.precision() - 1.0).abs() < 1e-9);
    }

    #[tokio::test]
    async fn a_noisy_model_loses_precision_and_keeps_recall() {
        let run = baseline(Mode::Noisy).await;
        let t = run.totals();

        assert!((t.recall() - 1.0).abs() < 1e-9);
        assert!(t.precision() < 0.8, "{}", t.precision());
        assert_eq!(t.wrong(), 17);
    }

    #[tokio::test]
    async fn a_model_that_never_answers_in_json_is_a_failed_batch_with_a_retry_counted() {
        let run = baseline(Mode::Garbage).await;

        assert_eq!(run.failures(), 17);
        assert!(run.rows.iter().all(|r| r.stats.calls == 2));
        assert!((run.calls_per_batch() - 2.0).abs() < 1e-9);
        assert!((run.totals().recall() - 0.0).abs() < 1e-9);
        assert!(
            run.rows
                .iter()
                .all(|r| r.error.as_deref().is_some_and(|e| e.contains("schema")))
        );
    }

    #[tokio::test]
    async fn the_judge_arm_is_not_built_and_does_not_run() {
        let (m, convs) = model_on(Mode::Perfect, Backend::Chat);

        for arm in ARMS.iter().filter(|a| a.status == Status::NotBuilt) {
            assert_eq!(run_arm(&m, arm, &convs).await, Err(Skip::NotBuilt));
        }
    }

    #[tokio::test]
    async fn a_tool_arm_scores_the_notes_the_model_added_through_the_loop() {
        let Ok(run) = arm_run("tool-loop-chat", Mode::Perfect, Backend::Chat).await else {
            panic!("the chat arm did not run");
        };
        let t = run.totals();

        assert_eq!(run.rows.len(), 17);
        assert!((t.recall() - 1.0).abs() < 1e-9, "{t:?}");
        assert!((t.precision() - 1.0).abs() < 1e-9, "{t:?}");
        assert_eq!(run.failures(), 0);
        assert!(run.stats().calls >= 1);
        assert!(run.stats().input_tokens > 0.0);
    }

    #[tokio::test]
    async fn a_tool_arm_counts_a_noisy_model_as_wrong_notes() {
        let Ok(run) = arm_run("coding-profile", Mode::Noisy, Backend::Codex).await else {
            panic!("the profile arm did not run");
        };

        assert!(run.totals().precision() < 0.8);
        assert_eq!(run.totals().wrong(), 17);
    }

    #[tokio::test]
    async fn a_backend_specific_arm_refuses_the_wrong_backend_and_a_tool_arm_refuses_a_json_only_one()
     {
        assert!(matches!(
            arm_run("tool-loop-codex", Mode::Perfect, Backend::Chat).await,
            Err(Skip::Unsupported(_))
        ));
        assert!(matches!(
            arm_run("tool-loop-chat", Mode::Perfect, Backend::Codex).await,
            Err(Skip::Unsupported(_))
        ));
        assert!(matches!(
            arm_run("coding-vocabulary", Mode::Perfect, Backend::Other).await,
            Err(Skip::Unsupported(_))
        ));
    }

    #[tokio::test]
    async fn run_stats_feed_the_rule() {
        let run = baseline(Mode::Perfect).await;
        let s = run.run_stats();

        assert!((s.precision - 1.0).abs() < 1e-9);
        assert!((s.recall - 1.0).abs() < 1e-9);
        assert!((s.calls_per_batch - 1.0).abs() < 1e-9);
    }
}
