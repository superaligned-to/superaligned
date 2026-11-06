use std::collections::HashSet;
use std::sync::Arc;

use serde_json::json;
use tokio::time::Instant;

use super::abort::Abort;
use super::model_adapter::{
    FrozenModelInput, Measurement, ModelAdapter, ModelTarget, RenderBlock, valid_measurement,
};
use crate::protocol::{Counter, Id, Item, ItemStatus, OmitReason, canonical_value};

const YIELD_EVERY: u64 = 8;

#[derive(Debug, Clone)]
pub(crate) struct SelectionProvider {
    pub(crate) installation_id: Id,
    pub(crate) max_tokens: Counter,
    pub(crate) items: Vec<Item>,
}

#[derive(Debug, Clone)]
pub(crate) struct SelectionRequest {
    pub(crate) request_id: Id,
    pub(crate) target: ModelTarget,
    pub(crate) baseline: Vec<String>,
    pub(crate) providers: Vec<SelectionProvider>,
    pub(crate) input_limit: Counter,
    pub(crate) context_limit: Counter,
    pub(crate) reserved_output: Counter,
}

#[derive(Debug, Clone)]
pub(crate) struct Control {
    pub(crate) signal: Abort,
    pub(crate) deadline: Instant,
}

impl Control {
    fn stopped(&self) -> bool {
        self.signal.aborted() || Instant::now() >= self.deadline
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Omission {
    pub(crate) installation_id: Id,
    pub(crate) id: Id,
    pub(crate) status: ItemStatus,
}

#[derive(Debug, Clone)]
pub(crate) struct Prepared {
    pub(crate) input: Arc<FrozenModelInput>,
    pub(crate) measurement: Measurement,
    pub(crate) exact: bool,
    pub(crate) omissions: Vec<Omission>,
}

#[derive(Debug, Clone)]
pub(crate) enum SelectionResult {
    Prepared(Prepared),
    Blocked(&'static str),
}

fn tuple(item: &Item) -> String {
    canonical_value(&json!({
        "content": item.content,
        "scope": item.scope,
        "sourceRefs": item.source_refs.as_deref().unwrap_or_default(),
    }))
}

pub(crate) async fn select_items<A: ModelAdapter>(
    adapter: &A,
    req: &SelectionRequest,
    control: Option<&Control>,
) -> SelectionResult {
    let stopped = || control.is_some_and(Control::stopped);
    let tuples: Vec<Vec<String>> = req
        .providers
        .iter()
        .map(|p| p.items.iter().map(tuple).collect())
        .collect();
    let mut omitted: HashSet<(usize, usize)> = HashSet::new();
    let mut iterations: u64 = 0;

    loop {
        if iterations.is_multiple_of(YIELD_EVERY) {
            tokio::task::yield_now().await;
        }
        iterations += 1;

        if stopped() {
            return SelectionResult::Blocked("count_aborted");
        }

        let mut seen: HashSet<&str> = HashSet::new();
        let mut redundant: HashSet<(usize, usize)> = HashSet::new();
        let mut blocks: Vec<Vec<usize>> = Vec::with_capacity(req.providers.len());

        for (pi, keys) in tuples.iter().enumerate() {
            let mut block = Vec::new();
            for (ii, key) in keys.iter().enumerate() {
                if omitted.contains(&(pi, ii)) {
                    continue;
                }
                if !seen.insert(key) {
                    redundant.insert((pi, ii));
                    continue;
                }
                block.push(ii);
            }
            blocks.push(block);
        }

        let render: Vec<RenderBlock> = req
            .providers
            .iter()
            .zip(&blocks)
            .map(|(p, block)| RenderBlock {
                installation_id: p.installation_id.clone(),
                items: block.iter().map(|&ii| p.items[ii].clone()).collect(),
            })
            .collect();
        let input = Arc::new(adapter.render(&req.request_id, &req.target, &req.baseline, &render));
        let Ok(measurement) = adapter.count(Arc::clone(&input)).await else {
            return SelectionResult::Blocked("count_failed");
        };

        if stopped() {
            return SelectionResult::Blocked("count_aborted");
        }

        let same_blocks = input.blocks.len() == render.len()
            && input
                .blocks
                .iter()
                .zip(&render)
                .all(|(a, b)| a.installation_id == b.installation_id && a.items == b.items);

        if !valid_measurement(&input, &measurement)
            || input.request_id != req.request_id
            || input.target != req.target
            || input.baseline != req.baseline
            || !same_blocks
            || input.renderer_revision != *adapter.renderer_revision()
        {
            return SelectionResult::Blocked("counter_identity_mismatch");
        }

        let over = req.providers.iter().enumerate().find(|(pi, p)| {
            measurement
                .provider_block_tokens
                .get(&p.installation_id)
                .is_none_or(|t| *t > p.max_tokens)
                || (p.max_tokens == Counter::ZERO && !blocks[*pi].is_empty())
        });

        if let Some((pi, _)) = over {
            let Some(&ii) = blocks[pi].last() else {
                return SelectionResult::Blocked("provider_wrapper_overflow");
            };
            omitted.insert((pi, ii));
            continue;
        }

        if measurement.context_container_tokens <= req.context_limit
            && measurement.full_input_tokens.get() + req.reserved_output.get()
                <= req.input_limit.get()
        {
            let (omitted, redundant) = (&omitted, &redundant);
            let omissions = req
                .providers
                .iter()
                .enumerate()
                .flat_map(|(pi, p)| {
                    p.items.iter().enumerate().filter_map(move |(ii, item)| {
                        let status = if omitted.contains(&(pi, ii)) {
                            ItemStatus::Omitted(OmitReason::Budget)
                        } else if redundant.contains(&(pi, ii)) {
                            ItemStatus::Omitted(OmitReason::Redundancy)
                        } else {
                            return None;
                        };
                        Some(Omission {
                            installation_id: p.installation_id.clone(),
                            id: item.id.clone(),
                            status,
                        })
                    })
                })
                .collect();

            return SelectionResult::Prepared(Prepared {
                input,
                measurement,
                exact: adapter.exact_accounting(),
                omissions,
            });
        }

        let Some((pi, &ii)) = blocks
            .iter()
            .enumerate()
            .rev()
            .find_map(|(pi, block)| block.last().map(|ii| (pi, ii)))
        else {
            return SelectionResult::Blocked("mandatory_baseline_overflow");
        };
        omitted.insert((pi, ii));
    }
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use super::*;
    use crate::host::controlled_adapter::ControlledAdapter;
    use crate::host::model_adapter::{AdapterError, SubmissionTicket};
    use crate::protocol::{NonEmptyString, Residency, Scope, ScopeKind, TokenizerIdentity};

    type CountFuture = Pin<Box<dyn Future<Output = Result<Measurement, AdapterError>> + Send>>;
    type CountFn =
        Box<dyn Fn(Arc<ControlledAdapter>, Arc<FrozenModelInput>) -> CountFuture + Send + Sync>;
    type RenderFn =
        Box<dyn Fn(&Id, &ModelTarget, &[String]) -> (ModelTarget, Vec<String>) + Send + Sync>;

    struct Wrapped {
        base: Arc<ControlledAdapter>,
        count: Option<CountFn>,
        render: Option<RenderFn>,
    }

    impl Wrapped {
        fn counting(
            f: impl Fn(Arc<ControlledAdapter>, Arc<FrozenModelInput>) -> CountFuture
            + Send
            + Sync
            + 'static,
        ) -> Self {
            Self {
                base: Arc::new(ControlledAdapter::default()),
                count: Some(Box::new(f)),
                render: None,
            }
        }
    }

    impl ModelAdapter for Wrapped {
        fn exact_accounting(&self) -> bool {
            self.base.exact_accounting()
        }

        fn residency(&self) -> Residency {
            self.base.residency()
        }

        fn renderer_revision(&self) -> &NonEmptyString {
            self.base.renderer_revision()
        }

        fn render(
            &self,
            request_id: &Id,
            target: &ModelTarget,
            baseline: &[String],
            blocks: &[RenderBlock],
        ) -> FrozenModelInput {
            match &self.render {
                Some(f) => {
                    let (target, baseline) = f(request_id, target, baseline);
                    self.base.render(request_id, &target, &baseline, blocks)
                }
                None => self.base.render(request_id, target, baseline, blocks),
            }
        }

        async fn count(&self, input: Arc<FrozenModelInput>) -> Result<Measurement, AdapterError> {
            match &self.count {
                Some(f) => f(Arc::clone(&self.base), input).await,
                None => self.base.count(input).await,
            }
        }

        fn handoff(&self, input: Arc<FrozenModelInput>) -> SubmissionTicket {
            self.base.handoff(input)
        }
    }

    fn id(val: &str) -> Id {
        Id::new(val).unwrap()
    }

    fn n(val: u64) -> Counter {
        Counter::new(val).unwrap()
    }

    fn target() -> ModelTarget {
        ModelTarget {
            id: id("local"),
            tokenizer: TokenizerIdentity {
                id: NonEmptyString::new("controlled-pairs").unwrap(),
                revision: NonEmptyString::new("1").unwrap(),
            },
        }
    }

    fn item(name: &str, content: &str) -> Item {
        Item {
            id: id(name),
            content: content.to_owned(),
            scope: Scope {
                kind: ScopeKind::Project,
                id: id("p"),
            },
            relevance: None,
            source_refs: None,
        }
    }

    fn provider(name: &str, max_tokens: u64, items: Vec<Item>) -> SelectionProvider {
        SelectionProvider {
            installation_id: id(name),
            max_tokens: n(max_tokens),
            items,
        }
    }

    fn request(
        baseline: &[&str],
        providers: Vec<SelectionProvider>,
        input_limit: u64,
        context_limit: u64,
        reserved: u64,
    ) -> SelectionRequest {
        SelectionRequest {
            request_id: id("m"),
            target: target(),
            baseline: baseline.iter().map(|s| (*s).to_owned()).collect(),
            providers,
            input_limit: n(input_limit),
            context_limit: n(context_limit),
            reserved_output: n(reserved),
        }
    }

    fn prepared(res: SelectionResult) -> Prepared {
        match res {
            SelectionResult::Prepared(p) => p,
            SelectionResult::Blocked(reason) => panic!("selection blocked: {reason}"),
        }
    }

    fn blocked(res: &SelectionResult) -> bool {
        matches!(res, SelectionResult::Blocked(_))
    }

    fn ids(input: &FrozenModelInput) -> Vec<Vec<&str>> {
        input
            .blocks
            .iter()
            .map(|b| b.items.iter().map(|i| i.id.as_str()).collect())
            .collect()
    }

    fn omission(installation_id: &str, item_id: &str, status: ItemStatus) -> Omission {
        Omission {
            installation_id: id(installation_id),
            id: id(item_id),
            status,
        }
    }

    #[tokio::test]
    async fn provider_quota_trims_only_that_provider_and_exact_full_container_includes_wrapper() {
        let adapter = ControlledAdapter::default();
        let req = request(
            &[],
            vec![
                provider("a", 0, vec![item("a", "abcdef")]),
                provider("b", 10_000, vec![item("b", "other")]),
            ],
            10_000,
            10_000,
            0,
        );
        let res = prepared(select_items(&adapter, &req, None).await);
        assert_eq!(res.input.blocks[0].items.len(), 0);
        assert_eq!(res.input.blocks[1].items.len(), 1);
        assert!(
            res.measurement.context_container_tokens
                > res.measurement.provider_block_tokens[&id("b")]
        );
        assert!(Arc::ptr_eq(&res.measurement.snapshot, &res.input));
    }

    #[tokio::test]
    async fn non_additive_tokenizer_counts_full_representation_not_item_sums() {
        let adapter = ControlledAdapter::default();
        let res = prepared(
            select_items(&adapter, &request(&["a"], vec![], 10_000, 10_000, 0), None).await,
        );
        assert_eq!(
            res.measurement.full_input_tokens.get(),
            adapter.tokenize(&res.input.payload)
        );
        assert_ne!(
            adapter.tokenize("a") + adapter.tokenize("b"),
            adapter.tokenize("ab")
        );
    }

    #[tokio::test]
    async fn mandatory_baseline_overflow_refuses() {
        let adapter = ControlledAdapter::default();
        let res = select_items(&adapter, &request(&["long"], vec![], 0, 0, 0), None).await;
        assert!(blocked(&res));
    }

    #[tokio::test]
    async fn exact_input_limit_fits_and_one_below_removes_complete_unicode_items() {
        let adapter = ControlledAdapter::default();
        let providers = vec![provider(
            "a",
            10_000,
            vec![item("a", "😀 multilingual 日本語")],
        )];
        let first = prepared(
            select_items(
                &adapter,
                &request(&[], providers.clone(), 10_000, 10_000, 0),
                None,
            )
            .await,
        );
        let full = first.measurement.full_input_tokens.get();

        let exact = prepared(
            select_items(
                &adapter,
                &request(&[], providers.clone(), full, 10_000, 0),
                None,
            )
            .await,
        );
        assert_eq!(exact.input.blocks[0].items.len(), 1);

        let under = prepared(
            select_items(
                &adapter,
                &request(&[], providers, full - 1, 10_000, 0),
                None,
            )
            .await,
        );
        assert_eq!(under.input.blocks[0].items.len(), 0);
    }

    #[tokio::test]
    async fn renderer_mutation_of_target_or_baseline_fails_identity_admission() {
        let mutations: [RenderFn; 2] = [
            Box::new(|_, t, b| {
                let mut t = t.clone();
                t.tokenizer.revision = NonEmptyString::new("wrong").unwrap();
                (t, b.to_vec())
            }),
            Box::new(|_, t, _| (t.clone(), vec!["changed".to_owned()])),
        ];

        for render in mutations {
            let adapter = Wrapped {
                base: Arc::new(ControlledAdapter::default()),
                count: None,
                render: Some(render),
            };
            let res = select_items(&adapter, &request(&[], vec![], 10_000, 10_000, 0), None).await;
            assert!(blocked(&res));
        }
    }

    #[tokio::test]
    async fn controlled_counter_refuses_an_unimplemented_tokenizer_identity() {
        let adapter = ControlledAdapter::default();
        let mut t = target();
        t.tokenizer.id = NonEmptyString::new("external-tokenizer").unwrap();
        let rendered = adapter.render(&id("m"), &t, &[], &[]);
        let err = adapter.count(Arc::new(rendered)).await.unwrap_err();
        assert_eq!(err.0, "unsupported_tokenizer");
        let req = SelectionRequest {
            target: t,
            ..request(&[], vec![], 10_000, 10_000, 0)
        };
        let res = select_items(&adapter, &req, None).await;
        assert!(matches!(res, SelectionResult::Blocked("count_failed")));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn trimming_yields_to_timers_and_stops_recounting_on_cancellation() {
        let signal = Abort::default();
        let counts = Arc::new(AtomicUsize::new(0));
        let adapter = {
            let signal = signal.clone();
            let counts = Arc::clone(&counts);
            Wrapped::counting(move |base, input| {
                if counts.fetch_add(1, Ordering::SeqCst) == 0 {
                    let signal = signal.clone();
                    tokio::spawn(async move { signal.abort() });
                }
                Box::pin(async move { base.count(input).await })
            })
        };
        let items = (0..100).map(|i| item(&format!("i{i}"), "abcdef")).collect();
        let control = Control {
            signal,
            deadline: Instant::now() + Duration::from_secs(1),
        };
        let res = select_items(
            &adapter,
            &request(&[], vec![provider("a", 0, items)], 10_000, 10_000, 0),
            Some(&control),
        )
        .await;
        assert!(blocked(&res));
        let counts = counts.load(Ordering::SeqCst);
        assert!(counts > 0 && counts <= 8, "counted {counts} times");
    }

    #[tokio::test]
    async fn dedup_retains_first_quota_eligible_occurrence_rather_than_zero_quota_winner() {
        let adapter = ControlledAdapter::default();
        let req = request(
            &[],
            vec![
                provider("a", 0, vec![item("a", "abcdef")]),
                provider("b", 10_000, vec![item("b", "abcdef")]),
                provider("c", 10_000, vec![item("c", "abcdef")]),
            ],
            10_000,
            10_000,
            0,
        );
        let res = prepared(select_items(&adapter, &req, None).await);
        assert_eq!(ids(&res.input), vec![vec![], vec!["b"], vec![]]);
        assert_eq!(
            res.omissions,
            vec![
                omission("a", "a", ItemStatus::Omitted(OmitReason::Budget)),
                omission("c", "c", ItemStatus::Omitted(OmitReason::Redundancy)),
            ]
        );
    }

    async fn isolated_ceiling(context: bool) {
        let base = Arc::new(ControlledAdapter::default());
        let providers = vec![provider("a", 10_000, vec![item("a", "abcdef")])];
        let original = prepared(
            select_items(
                &*base,
                &request(&["mandatory"], providers.clone(), 10_000, 10_000, 0),
                None,
            )
            .await,
        );
        let reserved = 37;

        for delta in [0u64, 1] {
            let counts = Arc::new(AtomicUsize::new(0));
            let adapter = {
                let counts = Arc::clone(&counts);
                Wrapped::counting(move |base, input| {
                    counts.fetch_add(1, Ordering::SeqCst);
                    Box::pin(async move { base.count(input).await })
                })
            };
            let req = if context {
                request(
                    &["mandatory"],
                    providers.clone(),
                    10_000,
                    original.measurement.context_container_tokens.get() - delta,
                    0,
                )
            } else {
                request(
                    &["mandatory"],
                    providers.clone(),
                    original.measurement.full_input_tokens.get() + reserved - delta,
                    10_000,
                    reserved,
                )
            };
            let res = prepared(select_items(&adapter, &req, None).await);
            assert_eq!(res.input.blocks[0].items.len(), usize::from(delta == 0));
            assert_eq!(
                res.measurement.full_input_tokens.get(),
                base.tokenize(&res.input.payload)
            );
            if delta > 0 {
                assert!(counts.load(Ordering::SeqCst) >= 2);
            }
        }

        let baseline = prepared(
            select_items(
                &*base,
                &request(&["mandatory"], vec![], 10_000, 10_000, 0),
                None,
            )
            .await,
        );
        let res = select_items(
            &*base,
            &request(
                &["mandatory"],
                vec![],
                baseline.measurement.full_input_tokens.get() + reserved - 1,
                10_000,
                reserved,
            ),
            None,
        )
        .await;
        assert!(blocked(&res));
    }

    #[tokio::test]
    async fn isolated_exact_and_one_over_context_ceiling_recounts_whole_items() {
        isolated_ceiling(true).await;
    }

    #[tokio::test]
    async fn isolated_exact_and_one_over_reserved_ceiling_recounts_whole_items() {
        isolated_ceiling(false).await;
    }

    #[tokio::test]
    async fn measurement_identity_and_count_rejections() {
        type Tamper = fn(&mut Measurement);
        let tampers: [(&str, Tamper); 4] = [
            ("snapshot", |m| m.snapshot = Arc::new((*m.snapshot).clone())),
            ("tokenizer_id", |m| {
                m.tokenizer.id = NonEmptyString::new("wrong").unwrap()
            }),
            ("tokenizer_revision", |m| {
                m.tokenizer.revision = NonEmptyString::new("wrong").unwrap();
            }),
            ("provider_missing", |m| m.provider_block_tokens.clear()),
        ];
        let providers = vec![provider("a", 10_000, vec![item("a", "abcdef")])];

        for (name, tamper) in tampers {
            let adapter = Wrapped::counting(move |base, input| {
                Box::pin(async move {
                    let mut m = base.count(input).await?;
                    tamper(&mut m);
                    Ok(m)
                })
            });
            let res = select_items(
                &adapter,
                &request(&[], providers.clone(), 10_000, 10_000, 0),
                None,
            )
            .await;
            assert!(blocked(&res), "{name} was admitted");
            let res = select_items(
                &*adapter.base,
                &request(&[], providers.clone(), 10_000, 10_000, 0),
                None,
            )
            .await;
            assert!(!blocked(&res), "{name} control was blocked");
        }
    }

    #[tokio::test]
    async fn late_count_settlement_cannot_restart_trimming_after_cancellation() {
        let (entered_tx, entered) = tokio::sync::oneshot::channel::<()>();
        let entered_tx = std::sync::Mutex::new(Some(entered_tx));
        let gate = Abort::default();
        let counts = Arc::new(AtomicUsize::new(0));
        let adapter = {
            let gate = gate.clone();
            let counts = Arc::clone(&counts);
            Wrapped::counting(move |base, input| {
                counts.fetch_add(1, Ordering::SeqCst);
                if let Some(tx) = entered_tx.lock().unwrap().take() {
                    let _ = tx.send(());
                }
                let gate = gate.wait();
                Box::pin(async move {
                    gate.await;
                    base.count(input).await
                })
            })
        };
        let control = Control {
            signal: Abort::default(),
            deadline: Instant::now() + Duration::from_secs(1),
        };
        let req = request(
            &[],
            vec![provider("p", 0, vec![item("i", "x")])],
            10_000,
            10_000,
            0,
        );
        let selecting = select_items(&adapter, &req, Some(&control));
        let (res, ()) = tokio::join!(selecting, async {
            entered.await.unwrap();
            control.signal.abort();
            gate.abort();
        });
        assert!(blocked(&res));
        assert_eq!(counts.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn r2_dedup_before_quota_trimming_retains_a_fitting_distinct_sibling() {
        let base = Arc::new(ControlledAdapter::default());
        let x = item("ax", &"X".repeat(80));
        let bx = item("bx", &"X".repeat(80));
        let y = item("by", &"Y".repeat(80));
        let rendered = base.render(
            &id("m"),
            &target(),
            &[],
            &[RenderBlock {
                installation_id: id("b"),
                items: vec![y.clone()],
            }],
        );
        let quota = base
            .count(Arc::new(rendered))
            .await
            .unwrap()
            .provider_block_tokens[&id("b")];
        let counts = Arc::new(AtomicUsize::new(0));
        let adapter = {
            let counts = Arc::clone(&counts);
            Wrapped::counting(move |base, input| {
                counts.fetch_add(1, Ordering::SeqCst);
                Box::pin(async move { base.count(input).await })
            })
        };
        let req = request(
            &[],
            vec![
                provider("a", 10_000, vec![x]),
                provider("b", quota.get(), vec![bx, y]),
            ],
            10_000,
            10_000,
            0,
        );
        let res = prepared(select_items(&adapter, &req, None).await);
        assert_eq!(ids(&res.input), vec![vec!["ax"], vec!["by"]]);
        assert_eq!(
            res.omissions,
            vec![omission(
                "b",
                "bx",
                ItemStatus::Omitted(OmitReason::Redundancy)
            )]
        );
        assert_eq!(res.measurement.provider_block_tokens[&id("b")], quota);
        assert!(Arc::ptr_eq(&res.measurement.snapshot, &res.input));
        assert!(counts.load(Ordering::SeqCst) <= 4);
    }
}
