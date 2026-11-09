use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use memory_service::extraction::{ExtractOptions, extract};
use memory_service::llm::{
    CompletionResult, LlmClient, LlmError, LlmOptions, Transport, TransportFuture,
    TransportRequest, create_llm_client,
};

use super::arm::{Arm, options_for};
use super::fixture::Conversation;
use super::rule::RunStats;
use super::score::{Totals, score, scored_texts};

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
}

pub struct Model {
    pub label: String,
    client: LlmClient,
    stats: Arc<Mutex<CallStats>>,
}

impl Model {
    pub fn new(
        label: &str,
        transport: Arc<dyn Transport>,
        fast: String,
        deep: String,
        max_in_flight: usize,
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
            client,
            stats,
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

pub async fn run_arm(model: &Model, arm: &Arm, convs: &[Conversation]) -> Option<ArmRun> {
    let opts = options_for(arm)?;
    let mut rows = Vec::with_capacity(convs.len());

    for conv in convs {
        rows.push(run_conversation(model, &opts, conv).await);
    }

    Some(ArmRun {
        arm: arm.name,
        model: model.label.clone(),
        rows,
    })
}

async fn run_conversation(
    model: &Model,
    opts: &ExtractOptions,
    conv: &Conversation,
) -> ConversationRun {
    model.take_stats();

    let res = extract(&model.client, &conv.turns, opts).await;
    let stats = model.take_stats();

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
        fn reply(&self, user: &str) -> String {
            let Some(conv) = self
                .convs
                .iter()
                .find(|c| user.contains(c.turns[0].content.as_str()))
            else {
                return "{\"facts\":[],\"corrections\":[]}".to_owned();
            };

            let mut facts: Vec<String> = match self.mode {
                Mode::Silent => Vec::new(),
                _ => conv.gold.iter().map(fact_for).collect(),
            };

            if matches!(self.mode, Mode::Noisy) {
                facts.push(fact_text("the weather was pleasant today"));
            }

            format!("{{\"facts\":[{}],\"corrections\":[]}}", facts.join(","))
        }
    }

    fn fact_for(g: &Gold) -> String {
        let words: Vec<&str> = g.terms.iter().map(|t| t[0].as_str()).collect();

        fact_text(&words.join(" "))
    }

    fn fact_text(text: &str) -> String {
        format!("{{\"content\":\"{text}\",\"category\":\"fact\",\"confidence\":0.9}}")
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
    }

    fn model(mode: Mode) -> (Model, Vec<Conversation>) {
        let convs = built_in().unwrap_or_default();
        let fake = Fake {
            mode,
            convs: convs.clone(),
        };

        (
            Model::new(
                "fake",
                Arc::new(fake),
                "fast".to_owned(),
                "deep".to_owned(),
                2,
            ),
            convs,
        )
    }

    async fn baseline(mode: Mode) -> ArmRun {
        let (m, convs) = model(mode);

        let Some(arm) = find(DEFAULT_ARM) else {
            panic!("no baseline arm");
        };

        let Some(run) = run_arm(&m, &arm, &convs).await else {
            panic!("the baseline did not run");
        };

        run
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
    async fn an_arm_that_is_not_built_does_not_run() {
        let (m, convs) = model(Mode::Perfect);

        for arm in ARMS.iter().filter(|a| a.name != DEFAULT_ARM) {
            assert!(run_arm(&m, arm, &convs).await.is_none(), "{}", arm.name);
        }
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
