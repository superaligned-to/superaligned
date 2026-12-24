use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt::Write as _;
use std::sync::{Arc, Mutex, PoisonError};

use serde::Deserialize;
use serde_json::json;

use crate::core::access::{Access, GraphName, Lifecycle, Read, Write};
use crate::core::compat::Env;
use crate::core::search::bm25::tokenize;
use crate::core::temporal::parse_instant;
use crate::core::types::MemoryStatus;
use crate::memory::service::{RecallIn, recall};
use crate::service::config::parse_config;
use crate::store::port::StorageLike;
use crate::store::postgres::PostgresStorage;
use crate::store::testing::{TempDir, temp_dir};

use super::projection::Budget;
use super::{
    ApplyRequest, BatchOp, BatchOpResult, BatchWriteOp, Clock, ConsolidateOptions, MemoryService,
    ServiceDeps, WriteCondition,
};

const RECORDED_KNOWN_BAD_BASELINE: [ModeCounts; 6] = [
    ModeCounts {
        mode: Mode::ExplicitSupersede,
        unrelated_facts: 0,
        old_still_recalled: 0,
        new_recalled: 52,
        controls_wrongly_hidden: 3,
    },
    ModeCounts {
        mode: Mode::PlainThenConsolidate,
        unrelated_facts: 0,
        old_still_recalled: 38,
        new_recalled: 32,
        controls_wrongly_hidden: 1,
    },
    ModeCounts {
        mode: Mode::ExplicitSupersede,
        unrelated_facts: UNRELATED_FACTS,
        old_still_recalled: 0,
        new_recalled: 50,
        controls_wrongly_hidden: 3,
    },
    ModeCounts {
        mode: Mode::PlainThenConsolidate,
        unrelated_facts: UNRELATED_FACTS,
        old_still_recalled: 49,
        new_recalled: 46,
        controls_wrongly_hidden: 1,
    },
    ModeCounts {
        mode: Mode::DeclaredThenPlain,
        unrelated_facts: 0,
        old_still_recalled: 0,
        new_recalled: 40,
        controls_wrongly_hidden: 4,
    },
    ModeCounts {
        mode: Mode::DeclaredThenPlain,
        unrelated_facts: UNRELATED_FACTS,
        old_still_recalled: 0,
        new_recalled: 51,
        controls_wrongly_hidden: 4,
    },
];

const UNRELATED_FACTS: usize = 30;

const FIXTURE: &str = include_str!("../../../../../fixtures/changed-facts/cases.json");

const FIRST_WRITE_AT: &str = "2026-05-01T00:00:00.000Z";
const SECOND_WRITE_AT: &str = "2026-05-20T00:00:00.000Z";
const RECALL_AT: &str = "2026-06-01T00:00:00.000Z";

const MIN_REVERSALS: usize = 50;
const MIN_CONTROLS: usize = 10;
const MIN_LOW_OVERLAP_REVERSALS: usize = 12;
const LOW_OVERLAP_JACCARD_BELOW: f64 = 0.25;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    ExplicitSupersede,
    PlainThenConsolidate,
    DeclaredThenPlain,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ModeCounts {
    mode: Mode,
    unrelated_facts: usize,
    old_still_recalled: usize,
    new_recalled: usize,
    controls_wrongly_hidden: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    reversals: Vec<Reversal>,
    controls: Vec<Control>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reversal {
    id: String,
    question: String,
    old: Fact,
    new: Fact,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Control {
    id: String,
    kind: ControlKind,
    first: AskedFact,
    second: AskedFact,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
enum ControlKind {
    MultiValued,
    SameKeyOtherEntity,
    OtherWorkspace,
    UnrelatedFact,
    LateOlderFact,
}

const CONTROL_KINDS: [ControlKind; 5] = [
    ControlKind::MultiValued,
    ControlKind::SameKeyOtherEntity,
    ControlKind::OtherWorkspace,
    ControlKind::UnrelatedFact,
    ControlKind::LateOlderFact,
];

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Fact {
    entity: String,
    attribute: String,
    value: String,
    text: String,
    valid_at: String,
    category: String,
    workspace: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AskedFact {
    question: String,
    entity: String,
    attribute: String,
    value: String,
    text: String,
    valid_at: String,
    category: String,
    workspace: Option<String>,
}

impl AskedFact {
    fn fact(&self) -> Fact {
        Fact {
            entity: self.entity.clone(),
            attribute: self.attribute.clone(),
            value: self.value.clone(),
            text: self.text.clone(),
            valid_at: self.valid_at.clone(),
            category: self.category.clone(),
            workspace: self.workspace.clone(),
        }
    }
}

fn fixture() -> Fixture {
    serde_json::from_str(FIXTURE).unwrap_or_else(|e| panic!("changed-facts fixture: {e}"))
}

fn instant_ms(iso: &str) -> f64 {
    parse_instant(iso).unwrap_or_else(|| panic!("{iso} is not an instant"))
}

#[derive(Clone)]
struct SettableClock(Arc<Mutex<&'static str>>);

impl SettableClock {
    fn at(iso: &'static str) -> Self {
        Self(Arc::new(Mutex::new(iso)))
    }

    fn set(&self, iso: &'static str) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = iso;
    }

    fn current(&self) -> &'static str {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn service_clock(&self) -> Clock {
        let iso = self.clone();
        let wall = self.clone();
        Clock {
            now: Arc::new(move || iso.current().to_owned()),
            wall_ms: Arc::new(move || instant_ms(wall.current())),
            mono_ms: Arc::new(|| 0.0),
        }
    }
}

struct IsolatedGraph {
    svc: MemoryService<PostgresStorage>,
    clock: SettableClock,
    graph: GraphName,
    access: Access,
}

impl IsolatedGraph {
    fn open(dir: &TempDir, name: &str) -> Self {
        let cfg = parse_config(&json!({}), &Env::new()).unwrap_or_else(|e| panic!("{e}"));
        let clock = SettableClock::at(FIRST_WRITE_AT);
        let mut deps = ServiceDeps::new(cfg, Arc::new(dir.storage()));
        deps.clock = clock.service_clock();
        let budget = Arc::new(Budget::megabytes(deps.cfg.projection_memory_mb));
        let svc = MemoryService::open_in(deps, name, budget).unwrap_or_else(|e| panic!("{e}"));
        assert!(!svc.embeddings().is_enabled());
        let graph = svc.graph().clone();
        Self {
            svc,
            clock,
            graph,
            access: Access::full("local"),
        }
    }

    async fn write(&self, at: &'static str, fact: &Fact, condition: WriteCondition) {
        self.clock.set(at);
        let mut op = BatchWriteOp::new(&fact.text, &fact.category);
        op.entity_ref = Some(fact.entity.clone());
        op.structured_attributes = (!fact.attribute.is_empty())
            .then(|| vec![(fact.attribute.clone(), fact.value.clone())]);
        op.valid_at = Some(fact.valid_at.clone());
        op.workspace.clone_from(&fact.workspace);
        op.condition = condition;
        let write = self
            .access
            .permit::<Write>(&self.graph)
            .unwrap_or_else(|e| panic!("{e}"));
        let outcome = self
            .svc
            .apply_batch(
                Some(write),
                None,
                &ApplyRequest {
                    idempotency_key: None,
                    session_key: None,
                    agent: None,
                    operations: vec![BatchOp::Write(op)],
                },
            )
            .await
            .unwrap_or_else(|e| panic!("{}: {e}", fact.text));
        assert!(
            matches!(outcome.results[..], [BatchOpResult::Written { .. }]),
            "{}: {:?}",
            fact.text,
            outcome.results
        );
    }

    async fn consolidate(&self) {
        self.clock.set(RECALL_AT);
        let write = self
            .access
            .permit::<Write>(&self.graph)
            .unwrap_or_else(|e| panic!("{e}"));
        let lifecycle = self
            .access
            .permit::<Lifecycle>(&self.graph)
            .unwrap_or_else(|e| panic!("{e}"));
        self.svc
            .consolidate(write, Some(lifecycle), ConsolidateOptions::default())
            .await
            .unwrap_or_else(|e| panic!("{e}"));
    }

    async fn recalled_texts(&self, question: &str, workspace: Option<&str>) -> HashSet<String> {
        self.clock.set(RECALL_AT);
        let mut request = RecallIn::new(question);
        request.with_memories = true;
        request.workspace = workspace.map(str::to_owned);
        let read = self
            .access
            .permit::<Read>(&self.graph)
            .unwrap_or_else(|e| panic!("{e}"));
        recall(&self.svc, read, &request)
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .memories
            .unwrap_or_else(|| panic!("recall returned no memories list"))
            .into_iter()
            .map(|memory| memory.content)
            .collect()
    }

    async fn is_stored_active(&self, text: &str) -> bool {
        self.svc
            .storage()
            .read_all_memories(Some(self.graph.as_str()))
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .iter()
            .any(|memory| {
                memory.content == text
                    && memory.frontmatter.status().unwrap_or(MemoryStatus::Active)
                        == MemoryStatus::Active
            })
    }

    async fn stored_state(&self, text: &str) -> &'static str {
        if self.is_stored_active(text).await {
            "stored active, not returned"
        } else {
            "no longer active"
        }
    }

    async fn write_in_arrival_order(&self, mode: Mode, first: &Fact, second: &Fact) {
        let explicit = WriteCondition::SupersedeByKey { cause: None };
        let (first_condition, second_condition) = match mode {
            Mode::ExplicitSupersede => (explicit.clone(), explicit),
            Mode::PlainThenConsolidate => (WriteCondition::Always, WriteCondition::Always),
            Mode::DeclaredThenPlain => (explicit, WriteCondition::Always),
        };
        self.write(FIRST_WRITE_AT, first, first_condition).await;
        self.write(SECOND_WRITE_AT, second, second_condition).await;
        if mode != Mode::ExplicitSupersede {
            self.consolidate().await;
        }
    }
}

struct Measured {
    counts: ModeCounts,
    reversals_not_replaced: Vec<String>,
    new_facts_retired: Vec<String>,
    kinds_with_retired_controls: BTreeMap<ControlKind, usize>,
    report: String,
}

async fn measure(mode: Mode, unrelated_facts: usize) -> Measured {
    let dir = temp_dir("superaligned-changed-facts-");
    let Fixture {
        reversals,
        controls,
    } = fixture();

    let mut old_still_recalled = Vec::new();
    let mut new_missing = Vec::new();
    let mut reversals_not_replaced = Vec::new();
    let mut new_facts_retired = Vec::new();
    for (index, case) in reversals.iter().enumerate() {
        let graph = IsolatedGraph::open(&dir, &format!("reversal_{index}"));
        let unrelated = reversals.iter().filter(|other| other.id != case.id);
        for other in unrelated.take(unrelated_facts) {
            graph
                .write(FIRST_WRITE_AT, &other.new, WriteCondition::Always)
                .await;
        }
        graph
            .write_in_arrival_order(mode, &case.old, &case.new)
            .await;
        if graph.is_stored_active(&case.old.text).await
            || !graph.is_stored_active(&case.new.text).await
        {
            reversals_not_replaced.push(case.id.clone());
        }
        if !graph.is_stored_active(&case.new.text).await {
            new_facts_retired.push(case.id.clone());
        }
        let recalled = graph
            .recalled_texts(&case.question, case.new.workspace.as_deref())
            .await;
        if recalled.contains(&case.old.text) {
            old_still_recalled.push(case.id.as_str());
        }
        if !recalled.contains(&case.new.text) {
            new_missing.push(format!(
                "{} ({})",
                case.id,
                graph.stored_state(&case.new.text).await
            ));
        }
    }

    let mut controls_hidden = Vec::new();
    let mut hidden_by_kind: BTreeMap<ControlKind, (usize, usize)> = BTreeMap::new();
    let mut kinds_with_retired_controls = BTreeMap::new();
    for (index, case) in controls.iter().enumerate() {
        let graph = IsolatedGraph::open(&dir, &format!("control_{index}"));
        for other in reversals.iter().take(unrelated_facts) {
            graph
                .write(FIRST_WRITE_AT, &other.new, WriteCondition::Always)
                .await;
        }
        graph
            .write_in_arrival_order(mode, &case.first.fact(), &case.second.fact())
            .await;
        if !graph.is_stored_active(&case.first.text).await
            || !graph.is_stored_active(&case.second.text).await
        {
            *kinds_with_retired_controls.entry(case.kind).or_default() += 1;
        }
        let mut missing = Vec::new();
        for (position, asked) in [("first", &case.first), ("second", &case.second)] {
            let recalled = graph
                .recalled_texts(&asked.question, asked.workspace.as_deref())
                .await;
            if !recalled.contains(&asked.text) {
                let state = graph.stored_state(&asked.text).await;
                missing.push(format!("{position}: {state}"));
            }
        }
        let (hidden, total) = hidden_by_kind.entry(case.kind).or_default();
        *total += 1;
        if !missing.is_empty() {
            *hidden += 1;
            controls_hidden.push(format!("{} ({})", case.id, missing.join(", ")));
        }
    }

    let counts = ModeCounts {
        mode,
        unrelated_facts,
        old_still_recalled: old_still_recalled.len(),
        new_recalled: reversals.len() - new_missing.len(),
        controls_wrongly_hidden: controls_hidden.len(),
    };
    let mut report = format!(
        "changed facts, {mode:?} among {unrelated_facts} unrelated: old still recalled {}/{}, new recalled {}/{}, controls wrongly hidden {}/{}",
        counts.old_still_recalled,
        reversals.len(),
        counts.new_recalled,
        reversals.len(),
        counts.controls_wrongly_hidden,
        controls.len(),
    );
    for (kind, (hidden, total)) in &hidden_by_kind {
        let _ = write!(report, "\n  {kind:?} hidden {hidden}/{total}");
    }
    let _ = write!(
        report,
        "\n  old still recalled: {}\n  new missing: {}\n  controls hidden: {}",
        old_still_recalled.join(", "),
        new_missing.join(", "),
        controls_hidden.join(", "),
    );
    Measured {
        counts,
        reversals_not_replaced,
        new_facts_retired,
        kinds_with_retired_controls,
        report,
    }
}

async fn assert_matches_recorded_baseline(mode: Mode, unrelated_facts: usize) -> Measured {
    let recorded = RECORDED_KNOWN_BAD_BASELINE
        .into_iter()
        .find(|counts| counts.mode == mode && counts.unrelated_facts == unrelated_facts)
        .unwrap_or_else(|| panic!("no recorded baseline for {mode:?}"));
    let measured = measure(mode, unrelated_facts).await;
    println!("{}", measured.report);
    assert_eq!(measured.counts, recorded, "{}", measured.report);
    measured
}

#[tokio::test]
async fn explicit_supersede_replaces_every_reversal_and_retires_only_multi_valued_controls() {
    let measured = assert_matches_recorded_baseline(Mode::ExplicitSupersede, 0).await;
    assert_eq!(
        measured.reversals_not_replaced,
        Vec::<String>::new(),
        "{}",
        measured.report
    );
    assert_eq!(
        measured.kinds_with_retired_controls,
        BTreeMap::from([(ControlKind::MultiValued, 3)]),
        "{}",
        measured.report
    );
}

#[tokio::test]
async fn plain_then_consolidate_recall_matches_recorded_known_bad_baseline() {
    let measured = assert_matches_recorded_baseline(Mode::PlainThenConsolidate, 0).await;
    assert_eq!(
        measured.new_facts_retired,
        Vec::<String>::new(),
        "{}",
        measured.report
    );
}

#[tokio::test]
async fn explicit_supersede_among_unrelated_facts_matches_the_recorded_baseline() {
    assert_matches_recorded_baseline(Mode::ExplicitSupersede, UNRELATED_FACTS).await;
}

#[tokio::test]
async fn plain_then_consolidate_among_unrelated_facts_matches_the_recorded_baseline() {
    assert_matches_recorded_baseline(Mode::PlainThenConsolidate, UNRELATED_FACTS).await;
}

#[tokio::test]
async fn a_plain_change_of_a_declared_attribute_matches_the_recorded_baseline() {
    assert_matches_recorded_baseline(Mode::DeclaredThenPlain, 0).await;
}

#[tokio::test]
async fn a_plain_change_of_a_declared_attribute_among_unrelated_facts_matches_the_baseline() {
    assert_matches_recorded_baseline(Mode::DeclaredThenPlain, UNRELATED_FACTS).await;
}

#[tokio::test]
async fn a_fact_merged_from_duplicates_keeps_its_date_and_can_still_be_replaced() {
    let dir = temp_dir("superaligned-changed-facts-merged-");
    let graph = IsolatedGraph::open(&dir, "merged");
    let stated = |value: &str, text: &str, valid_at: &str| Fact {
        entity: "service:checkout".to_owned(),
        attribute: "session_store".to_owned(),
        value: value.to_owned(),
        text: text.to_owned(),
        valid_at: valid_at.to_owned(),
        category: "decision".to_owned(),
        workspace: None,
    };
    let restated = Fact {
        attribute: String::new(),
        ..stated(
            "",
            "Checkout keeps all user sessions in a shared Redis cluster.",
            "2026-02-12T00:00:00.000Z",
        )
    };
    let detailed = stated(
        "redis",
        "Checkout keeps user sessions in a shared Redis cluster.",
        "2026-01-12T00:00:00.000Z",
    );
    let elsewhere = Fact {
        workspace: Some("atlas".to_owned()),
        ..stated(
            "redis",
            "Atlas checkout sessions sit in Redis.",
            "2025-12-01T00:00:00.000Z",
        )
    };
    for (fact, condition) in [
        (&elsewhere, WriteCondition::Always),
        (&detailed, WriteCondition::SupersedeByKey { cause: None }),
        (&restated, WriteCondition::Always),
    ] {
        graph.write(FIRST_WRITE_AT, fact, condition).await;
    }
    graph.consolidate().await;
    assert!(graph.is_stored_active(&elsewhere.text).await);
    let open: Vec<_> = graph
        .svc
        .storage()
        .read_all_memories(Some(graph.graph.as_str()))
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .into_iter()
        .filter(|memory| memory.frontmatter.invalid_at().is_none())
        .filter(|memory| memory.content != elsewhere.text)
        .collect();
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].content, restated.text);
    assert_eq!(
        open[0].frontmatter.valid_at(),
        Some("2026-02-12T00:00:00.000Z")
    );

    let current = stated(
        "signed_cookies",
        "Checkout user sessions travel in signed cookies.",
        "2026-05-14T00:00:00.000Z",
    );
    graph
        .write(
            RECALL_AT,
            &current,
            WriteCondition::SupersedeByKey { cause: None },
        )
        .await;
    let recalled = graph
        .recalled_texts("Where does checkout keep user sessions?", None)
        .await;
    assert!(recalled.contains(&current.text), "{recalled:?}");
    assert!(!recalled.contains(&restated.text), "{recalled:?}");
}

fn word_overlap(a: &str, b: &str) -> f64 {
    let a: HashSet<String> = tokenize(a).into_iter().collect();
    let b: HashSet<String> = tokenize(b).into_iter().collect();
    a.intersection(&b).count() as f64 / a.union(&b).count() as f64
}

#[test]
fn fixture_covers_reversals_low_overlap_wording_and_every_control_kind() {
    let Fixture {
        reversals,
        controls,
    } = fixture();
    assert!(reversals.len() >= MIN_REVERSALS);
    assert!(controls.len() >= MIN_CONTROLS);

    let ids: BTreeSet<&str> = reversals
        .iter()
        .map(|case| case.id.as_str())
        .chain(controls.iter().map(|case| case.id.as_str()))
        .collect();
    assert_eq!(ids.len(), reversals.len() + controls.len());

    for case in &reversals {
        let (old, new) = (&case.old, &case.new);
        assert_eq!(old.entity, new.entity, "{}", case.id);
        assert_eq!(old.attribute, new.attribute, "{}", case.id);
        assert_eq!(old.workspace, new.workspace, "{}", case.id);
        assert_ne!(old.value, new.value, "{}", case.id);
        assert_ne!(old.text, new.text, "{}", case.id);
        assert!(
            instant_ms(&old.valid_at) < instant_ms(&new.valid_at),
            "{}",
            case.id
        );
        assert!(
            instant_ms(&old.valid_at) <= instant_ms(FIRST_WRITE_AT),
            "{}",
            case.id
        );
        assert!(
            instant_ms(&new.valid_at) <= instant_ms(SECOND_WRITE_AT),
            "{}",
            case.id
        );
    }
    let low_overlap = reversals
        .iter()
        .filter(|case| word_overlap(&case.old.text, &case.new.text) < LOW_OVERLAP_JACCARD_BELOW)
        .count();
    assert!(low_overlap >= MIN_LOW_OVERLAP_REVERSALS, "{low_overlap}");

    for kind in CONTROL_KINDS {
        let count = controls.iter().filter(|case| case.kind == kind).count();
        assert!(count >= 2, "{kind:?}: {count}");
    }
    for case in &controls {
        let (first, second) = (&case.first, &case.second);
        let same_entity = first.entity == second.entity;
        let same_attribute = first.attribute == second.attribute;
        let same_workspace = first.workspace == second.workspace;
        let arrives_late = instant_ms(&second.valid_at) < instant_ms(&first.valid_at);
        let expected_shape = match case.kind {
            ControlKind::MultiValued | ControlKind::LateOlderFact => (true, true, true),
            ControlKind::SameKeyOtherEntity => (false, true, true),
            ControlKind::OtherWorkspace => (true, true, false),
            ControlKind::UnrelatedFact => (true, false, true),
        };
        assert_eq!(
            (same_entity, same_attribute, same_workspace),
            expected_shape,
            "{}",
            case.id
        );
        assert_eq!(
            arrives_late,
            case.kind == ControlKind::LateOlderFact,
            "{}",
            case.id
        );
        assert_ne!(first.text, second.text, "{}", case.id);
        assert!(
            instant_ms(&first.valid_at) <= instant_ms(FIRST_WRITE_AT),
            "{}",
            case.id
        );
        assert!(
            instant_ms(&second.valid_at) <= instant_ms(SECOND_WRITE_AT),
            "{}",
            case.id
        );
    }
    assert!(controls.iter().any(|case| {
        case.kind == ControlKind::OtherWorkspace && case.first.value == case.second.value
    }));
}

#[tokio::test]
async fn every_fixture_fact_written_alone_is_recalled_by_its_question() {
    let dir = temp_dir("superaligned-changed-facts-alone-");
    let Fixture {
        reversals,
        controls,
    } = fixture();
    let asked: Vec<(String, String, Fact)> = reversals
        .into_iter()
        .flat_map(|case| {
            [
                (format!("{} old", case.id), case.question.clone(), case.old),
                (format!("{} new", case.id), case.question, case.new),
            ]
        })
        .chain(controls.into_iter().flat_map(|case| {
            [("first", case.first), ("second", case.second)].map(|(position, asked)| {
                (
                    format!("{} {position}", case.id),
                    asked.question.clone(),
                    asked.fact(),
                )
            })
        }))
        .collect();

    let mut unanswered = Vec::new();
    for (index, (label, question, fact)) in asked.iter().enumerate() {
        let graph = IsolatedGraph::open(&dir, &format!("alone_{index}"));
        graph
            .write(SECOND_WRITE_AT, fact, WriteCondition::Always)
            .await;
        let recalled = graph
            .recalled_texts(question, fact.workspace.as_deref())
            .await;
        if recalled != HashSet::from([fact.text.clone()]) {
            unanswered.push(label.as_str());
        }
    }
    assert!(
        unanswered.is_empty(),
        "questions that miss their own fact: {}",
        unanswered.join(", ")
    );
}
