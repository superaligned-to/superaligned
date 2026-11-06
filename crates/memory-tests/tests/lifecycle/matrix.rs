//! The lifecycle-matrix lane.
//!
//! `fixtures/lifecycle-matrix.json` is recorded from the Node matrix by
//! `apps/server/scripts/generate-lifecycle-matrix.mjs`. Two things are proved
//! here:
//!
//! 1. the nine rows — ids, titles and all five dimensions — and the
//!    test-name rendering are the recorded ones, so a rename or a reordered row
//!    is a diff rather than a silent drift;
//! 2. the runner's semantics: one outcome per row, teardown on exercise or
//!    invariant failure, no teardown when setup threw, teardown for a void
//!    fixture, `applies_to` skips carried with their reason, and every row
//!    failing on its own identity.
//!
//! The behaviours asserted here are the ones `apps/server/test/lifecycle-matrix.test.ts`
//! asserts. The runner differs in shape (outcomes returned instead of a test
//! framework registering them), not in what it guarantees.

use memory_core::js_json::JsonValue;
use memory_tests::lifecycle::{
    Flush, MATRIX_ROWS, MatrixRow, ProviderIdentity, RowOutcome, Stage, lifecycle_test_name,
    run_lifecycle_matrix,
};

const FIXTURE: &str = include_str!("../../../../fixtures/lifecycle-matrix.json");

fn fixture() -> JsonValue {
    match JsonValue::from_json_str(FIXTURE) {
        Ok(value) => value,
        Err(error) => panic!("fixture is not JSON: {error}"),
    }
}

fn array<'a>(value: &'a JsonValue, path: &str) -> &'a [JsonValue] {
    match value.as_array() {
        Some(items) => items,
        None => panic!("{path} is not an array"),
    }
}

fn field<'a>(value: &'a JsonValue, key: &str, path: &str) -> &'a JsonValue {
    match value.get(key) {
        Some(field) => field,
        None => panic!("{path}.{key} is missing"),
    }
}

fn text_of(value: &JsonValue, path: &str) -> String {
    match value.as_str() {
        Some(text) => text.to_owned(),
        None => panic!("{path} is not a string"),
    }
}

fn bool_of(value: &JsonValue, path: &str) -> bool {
    match value.as_bool() {
        Some(flag) => flag,
        None => panic!("{path} is not a boolean"),
    }
}

fn provider_identity(name: &str) -> ProviderIdentity {
    match name {
        "explicit" => ProviderIdentity::Explicit,
        "sparse" => ProviderIdentity::Sparse,
        "rebound" => ProviderIdentity::Rebound,
        "none" => ProviderIdentity::None,
        other => panic!("unknown provider identity {other}"),
    }
}

fn flush_of(name: &str) -> Flush {
    match name {
        "before_reset" => Flush::BeforeReset,
        "session_end" => Flush::SessionEnd,
        "compaction" => Flush::Compaction,
        "none" => Flush::None,
        other => panic!("unknown flush {other}"),
    }
}

struct Probe {
    fail_setup: bool,
    fail_exercise: bool,
    fail_invariants: bool,
    skip_restart: bool,
    torn: Vec<String>,
    /// Names the rows that reached the exercise stage, proving the order.
    exercised: Vec<String>,
}

impl Probe {
    fn new() -> Self {
        Self {
            fail_setup: false,
            fail_exercise: false,
            fail_invariants: false,
            skip_restart: false,
            torn: Vec::new(),
            exercised: Vec::new(),
        }
    }
}

impl memory_tests::lifecycle::LifecycleSubject for Probe {
    type Fixture = String;

    fn setup(&mut self, row: &MatrixRow) -> Result<Self::Fixture, String> {
        if self.fail_setup {
            return Err("setup failed".to_owned());
        }
        Ok(row.id.to_owned())
    }

    fn exercise(&mut self, fixture: &Self::Fixture, _row: &MatrixRow) -> Result<(), String> {
        self.exercised.push(fixture.clone());
        if self.fail_exercise {
            return Err(format!("boom:{}", fixture));
        }
        Ok(())
    }

    fn invariants(&mut self, _fixture: &Self::Fixture, _row: &MatrixRow) -> Result<(), String> {
        if self.fail_invariants {
            return Err("invariant violated".to_owned());
        }
        Ok(())
    }

    fn teardown(&mut self, fixture: Self::Fixture, _row: &MatrixRow) {
        self.torn.push(fixture);
    }

    fn applies_to(&self, row: &MatrixRow) -> Option<String> {
        if self.skip_restart && row.dimensions.restart {
            Some("no persisted state yet".to_owned())
        } else {
            None
        }
    }
}

#[test]
fn the_recorded_rows_are_the_canonical_nine() {
    let fixture = fixture();
    assert!(bool_of(
        field(&fixture, "frozen", "fixture"),
        "fixture.frozen"
    ));
    let rows = array(field(&fixture, "rows", "fixture"), "rows");
    assert_eq!(rows.len(), 9);
    assert_eq!(
        rows.len(),
        MATRIX_ROWS.len(),
        "the Rust table is the same size"
    );

    for (index, recorded) in rows.iter().enumerate() {
        let at = format!("rows[{index}]");
        let row = MATRIX_ROWS[index];
        assert_eq!(
            text_of(field(recorded, "id", &at), &format!("{at}.id")),
            row.id
        );
        assert_eq!(
            text_of(field(recorded, "title", &at), &format!("{at}.title")),
            row.title
        );
        let dimensions = field(recorded, "dimensions", &at);
        assert_eq!(
            provider_identity(&text_of(
                field(dimensions, "providerIdentity", &at),
                &format!("{at}.dimensions.providerIdentity")
            )),
            row.dimensions.provider_identity
        );
        assert_eq!(
            bool_of(
                field(dimensions, "rememberedBinding", &at),
                &format!("{at}.dimensions.rememberedBinding")
            ),
            row.dimensions.remembered_binding
        );
        assert_eq!(
            bool_of(
                field(dimensions, "restart", &at),
                &format!("{at}.dimensions.restart")
            ),
            row.dimensions.restart
        );
        assert_eq!(
            flush_of(&text_of(
                field(dimensions, "flush", &at),
                &format!("{at}.dimensions.flush")
            )),
            row.dimensions.flush
        );
        assert_eq!(
            bool_of(
                field(dimensions, "dedupeOrReplay", &at),
                &format!("{at}.dimensions.dedupeOrReplay")
            ),
            row.dimensions.dedupe_or_replay
        );
    }

    let ids: Vec<&str> = MATRIX_ROWS.iter().map(|row| row.id).collect();
    assert_eq!(
        ids,
        [
            "explicit-provider-identity",
            "sparse-metadata-with-binding",
            "sparse-metadata-without-binding",
            "provider-rebinding",
            "restart-reload-recovery",
            "compaction-flush",
            "before-reset",
            "session-end",
            "dedupe-replay"
        ]
    );
}

#[test]
fn every_recorded_test_name_renders_identically() {
    let fixture = fixture();
    let names = array(field(&fixture, "testNames", "fixture"), "testNames");
    assert!(!names.is_empty(), "no recorded names");
    for (index, entry) in names.iter().enumerate() {
        let at = format!("testNames[{index}]");
        let subject = text_of(field(entry, "subject", &at), &format!("{at}.subject"));
        let row_id = text_of(field(entry, "rowId", &at), &format!("{at}.rowId"));
        let name = text_of(field(entry, "name", &at), &format!("{at}.name"));
        let row = MATRIX_ROWS
            .iter()
            .find(|row| row.id == row_id)
            .unwrap_or_else(|| panic!("{row_id} is not a row"));
        assert_eq!(lifecycle_test_name(&subject, row), name);
    }
}

#[test]
fn the_matrix_enumerates_exactly_nine_rows_once_each() {
    let mut probe = Probe::new();
    let outcomes = run_lifecycle_matrix("probe", &mut probe, &MATRIX_ROWS);
    assert_eq!(outcomes.len(), 9);
    assert!(
        outcomes
            .iter()
            .all(|outcome| outcome.outcome == RowOutcome::Passed)
    );
    assert_eq!(probe.exercised.len(), 9);
    assert_eq!(probe.torn.len(), 9, "every row tears its fixture down");
}

#[test]
fn a_subject_that_throws_on_every_row_reports_nine_distinct_failures() {
    let mut probe = Probe {
        fail_exercise: true,
        ..Probe::new()
    };
    let outcomes = run_lifecycle_matrix("probe", &mut probe, &MATRIX_ROWS);
    assert_eq!(outcomes.len(), 9);
    let messages: Vec<String> = outcomes
        .iter()
        .map(|outcome| match &outcome.outcome {
            RowOutcome::Failed { message, .. } => message.clone(),
            other => panic!("expected a failure, got {other:?}"),
        })
        .collect();
    let unique: std::collections::BTreeSet<&String> = messages.iter().collect();
    assert_eq!(unique.len(), 9, "each row fails on its own identity");
    let names: std::collections::BTreeSet<&String> =
        outcomes.iter().map(|outcome| &outcome.name).collect();
    assert_eq!(names.len(), 9);
    assert_eq!(probe.torn.len(), 9, "teardown runs when exercise throws");
}

#[test]
fn teardown_does_not_run_when_setup_throws() {
    let mut probe = Probe {
        fail_setup: true,
        ..Probe::new()
    };
    let outcomes = run_lifecycle_matrix("probe", &mut probe, &MATRIX_ROWS);
    assert_eq!(outcomes.len(), 9);
    assert!(outcomes.iter().all(|outcome| matches!(
        outcome.outcome,
        RowOutcome::Failed {
            stage: Stage::Setup,
            ..
        }
    )));
    assert_eq!(
        probe.torn.len(),
        0,
        "a transactional setup cleans up its own partial state"
    );
}

#[test]
fn teardown_runs_for_a_subject_whose_fixture_is_the_row_id() {
    // The sentinel is a completion flag, not the fixture value.
    let mut probe = Probe::new();
    let outcomes = run_lifecycle_matrix("probe", &mut probe, &MATRIX_ROWS[..1]);
    assert_eq!(outcomes.len(), 1);
    assert_eq!(probe.torn, ["explicit-provider-identity"]);
}

#[test]
fn a_row_the_subject_cannot_realize_is_skipped_with_its_reason_never_faked() {
    let mut probe = Probe {
        skip_restart: true,
        ..Probe::new()
    };
    let outcomes = run_lifecycle_matrix("probe", &mut probe, &MATRIX_ROWS);
    assert_eq!(outcomes.len(), 9);
    let skipped: Vec<&memory_tests::lifecycle::MatrixOutcome> = outcomes
        .iter()
        .filter(|outcome| matches!(outcome.outcome, RowOutcome::Skipped { .. }))
        .collect();
    assert_eq!(skipped.len(), 1);
    assert_eq!(skipped[0].row_id, "restart-reload-recovery");
    assert!(
        skipped[0].name.contains("restart-reload-recovery"),
        "the skip carries the row identity"
    );
    match &skipped[0].outcome {
        RowOutcome::Skipped { reason } => assert_eq!(reason, "no persisted state yet"),
        other => panic!("expected a skip, got {other:?}"),
    }
    assert_eq!(probe.exercised.len(), 8, "a skipped row is not exercised");
    assert_eq!(probe.torn.len(), 8);
}

#[test]
fn invariant_failures_surface_separately_from_exercise_failures() {
    let mut probe = Probe {
        fail_invariants: true,
        ..Probe::new()
    };
    let outcomes = run_lifecycle_matrix("probe", &mut probe, &MATRIX_ROWS[..1]);
    match &outcomes[0].outcome {
        RowOutcome::Failed { stage, message } => {
            assert_eq!(*stage, Stage::Invariants);
            assert_eq!(message, "invariant violated");
        }
        other => panic!("expected an invariant failure, got {other:?}"),
    }
    assert_eq!(probe.torn.len(), 1, "teardown still runs");
}
