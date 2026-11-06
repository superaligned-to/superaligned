//! The lifecycle matrix runner (ported from `apps/server/test/lifecycle-matrix.ts`).
//!
//! Executable scenario matrix for stateful subsystems. A subsystem implements
//! `LifecycleSubject`; `run_lifecycle_matrix` registers one named outcome per
//! row. Adding a row here extends every adopter.
//!
//! Test support only — runtime code must never import this, which is why it
//! lives in the unpublished `memory-tests` crate rather than in `core`. The
//! nine rows are asserted against the Node-recorded fixture by
//! `tests/lifecycle/matrix.rs`.
//!
//! The Node runner is async because its subjects read the filesystem; the
//! runner here is synchronous and returns the outcomes instead of registering
//! them with a test framework, which is the same semantics (setup, exercise,
//! invariants, then teardown unless setup threw) with the framework taken out.

pub const MATRIX_ROWS: [MatrixRow; 9] = [
    MatrixRow {
        id: "explicit-provider-identity",
        title: "explicit provider identity",
        dimensions: MatrixRowDimensions {
            provider_identity: ProviderIdentity::Explicit,
            remembered_binding: false,
            restart: false,
            flush: Flush::None,
            dedupe_or_replay: false,
        },
    },
    MatrixRow {
        id: "sparse-metadata-with-binding",
        title: "sparse metadata with remembered binding",
        dimensions: MatrixRowDimensions {
            provider_identity: ProviderIdentity::Sparse,
            remembered_binding: true,
            restart: false,
            flush: Flush::None,
            dedupe_or_replay: false,
        },
    },
    MatrixRow {
        id: "sparse-metadata-without-binding",
        title: "sparse metadata without remembered binding",
        dimensions: MatrixRowDimensions {
            provider_identity: ProviderIdentity::Sparse,
            remembered_binding: false,
            restart: false,
            flush: Flush::None,
            dedupe_or_replay: false,
        },
    },
    MatrixRow {
        id: "provider-rebinding",
        title: "provider rebinding",
        dimensions: MatrixRowDimensions {
            provider_identity: ProviderIdentity::Rebound,
            remembered_binding: true,
            restart: false,
            flush: Flush::None,
            dedupe_or_replay: false,
        },
    },
    MatrixRow {
        id: "restart-reload-recovery",
        title: "restart/reload recovery",
        dimensions: MatrixRowDimensions {
            provider_identity: ProviderIdentity::Explicit,
            remembered_binding: true,
            restart: true,
            flush: Flush::None,
            dedupe_or_replay: false,
        },
    },
    MatrixRow {
        id: "compaction-flush",
        title: "compaction flush",
        dimensions: MatrixRowDimensions {
            provider_identity: ProviderIdentity::Explicit,
            remembered_binding: false,
            restart: false,
            flush: Flush::Compaction,
            dedupe_or_replay: false,
        },
    },
    MatrixRow {
        id: "before-reset",
        title: "before_reset",
        dimensions: MatrixRowDimensions {
            provider_identity: ProviderIdentity::Explicit,
            remembered_binding: false,
            restart: false,
            flush: Flush::BeforeReset,
            dedupe_or_replay: false,
        },
    },
    MatrixRow {
        id: "session-end",
        title: "session_end",
        dimensions: MatrixRowDimensions {
            provider_identity: ProviderIdentity::Explicit,
            remembered_binding: false,
            restart: false,
            flush: Flush::SessionEnd,
            dedupe_or_replay: false,
        },
    },
    MatrixRow {
        id: "dedupe-replay",
        title: "dedupe/replay behavior",
        dimensions: MatrixRowDimensions {
            provider_identity: ProviderIdentity::Explicit,
            remembered_binding: false,
            restart: false,
            flush: Flush::None,
            dedupe_or_replay: true,
        },
    },
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProviderIdentity {
    Explicit,
    Sparse,
    Rebound,
    None,
}

impl ProviderIdentity {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            ProviderIdentity::Explicit => "explicit",
            ProviderIdentity::Sparse => "sparse",
            ProviderIdentity::Rebound => "rebound",
            ProviderIdentity::None => "none",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flush {
    BeforeReset,
    SessionEnd,
    Compaction,
    None,
}

impl Flush {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Flush::BeforeReset => "before_reset",
            Flush::SessionEnd => "session_end",
            Flush::Compaction => "compaction",
            Flush::None => "none",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MatrixRowDimensions {
    pub provider_identity: ProviderIdentity,
    pub remembered_binding: bool,
    pub restart: bool,
    pub flush: Flush,
    pub dedupe_or_replay: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MatrixRow {
    pub id: &'static str,
    pub title: &'static str,
    pub dimensions: MatrixRowDimensions,
}

/// `lifecycle-matrix[subject] :: <row id> — <row title>`.
#[must_use]
pub fn lifecycle_test_name(subject_name: &str, row: &MatrixRow) -> String {
    format!(
        "lifecycle-matrix[{subject_name}] :: {} \u{2014} {}",
        row.id, row.title
    )
}

/// A row a subject cannot honestly realize must NOT be faked: return a skip
/// reason from `applies_to`. A mock-only pass is a finding about the code.
pub trait LifecycleSubject {
    type Fixture;

    fn setup(&mut self, row: &MatrixRow) -> Result<Self::Fixture, String>;
    fn exercise(&mut self, fixture: &Self::Fixture, row: &MatrixRow) -> Result<(), String>;
    fn invariants(&mut self, fixture: &Self::Fixture, row: &MatrixRow) -> Result<(), String>;
    fn teardown(&mut self, fixture: Self::Fixture, row: &MatrixRow);
    /// `None` means the row applies; `Some(reason)` skips it with that reason.
    fn applies_to(&self, _row: &MatrixRow) -> Option<String> {
        None
    }
}

/// What one row produced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowOutcome {
    Passed,
    Skipped { reason: String },
    Failed { stage: Stage, message: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Setup,
    Exercise,
    Invariants,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MatrixOutcome {
    pub name: String,
    pub row_id: &'static str,
    pub outcome: RowOutcome,
}

/// Runs every row and returns one outcome per row, in row order.
///
/// Teardown runs whenever setup completed — including when exercise or the
/// invariants failed — and never when setup failed, whose partial state the
/// subject cleans up itself. The sentinel is a completion flag, not the fixture
/// value, so a subject whose fixture is void is still torn down.
pub fn run_lifecycle_matrix<S: LifecycleSubject>(
    subject_name: &str,
    subject: &mut S,
    rows: &[MatrixRow],
) -> Vec<MatrixOutcome> {
    let mut outcomes: Vec<MatrixOutcome> = Vec::new();
    for row in rows {
        let name = lifecycle_test_name(subject_name, row);
        if let Some(reason) = subject.applies_to(row) {
            outcomes.push(MatrixOutcome {
                name,
                row_id: row.id,
                outcome: RowOutcome::Skipped { reason },
            });
            continue;
        }

        let fixture = match subject.setup(row) {
            Ok(fixture) => fixture,
            Err(message) => {
                outcomes.push(MatrixOutcome {
                    name,
                    row_id: row.id,
                    outcome: RowOutcome::Failed {
                        stage: Stage::Setup,
                        message,
                    },
                });
                continue;
            }
        };
        let failure = match subject.exercise(&fixture, row) {
            Ok(()) => match subject.invariants(&fixture, row) {
                Ok(()) => None,
                Err(message) => Some(RowOutcome::Failed {
                    stage: Stage::Invariants,
                    message,
                }),
            },
            Err(message) => Some(RowOutcome::Failed {
                stage: Stage::Exercise,
                message,
            }),
        };
        subject.teardown(fixture, row);
        outcomes.push(MatrixOutcome {
            name,
            row_id: row.id,
            outcome: failure.unwrap_or(RowOutcome::Passed),
        });
    }
    outcomes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_row_table_is_nine_long_and_unique() {
        assert_eq!(MATRIX_ROWS.len(), 9);
        let ids: Vec<&str> = MATRIX_ROWS.iter().map(|row| row.id).collect();
        let unique: std::collections::BTreeSet<&str> = ids.iter().copied().collect();
        assert_eq!(unique.len(), 9);
    }

    #[test]
    fn a_test_name_carries_the_subject_and_the_row_identity() {
        assert_eq!(
            lifecycle_test_name("write-chain", &MATRIX_ROWS[0]),
            "lifecycle-matrix[write-chain] :: explicit-provider-identity \u{2014} explicit provider identity"
        );
    }
}
