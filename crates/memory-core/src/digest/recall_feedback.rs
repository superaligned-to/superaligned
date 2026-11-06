//! The recall-feedback reduction the digest's feedback section reads (ported
//! from `aggregateRecallFeedback` in `apps/server/src/recall-feedback.ts`).
//!
//! Counts each in-scope id once per line, so a line naming two memories
//! contributes one verdict to each. Entries naming no in-scope id are left out
//! of `records` entirely: an out-of-scope id is not evidence about anything the
//! reader can see.
//!
//! The write path, the rate-limit window and the dropped-append accounting are
//! I/O and stay with the service; this is the reduction.

use std::collections::BTreeMap;

/// A verdict as the ledger writes it. A line carrying anything else never
/// reaches this reduction: the writer validates the member, and the reader
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum RecallVerdict {
    Used,
    Irrelevant,
    Wrong,
}

impl RecallVerdict {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            RecallVerdict::Used => "used",
            RecallVerdict::Irrelevant => "irrelevant",
            RecallVerdict::Wrong => "wrong",
        }
    }

    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "used" => RecallVerdict::Used,
            "irrelevant" => RecallVerdict::Irrelevant,
            "wrong" => RecallVerdict::Wrong,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecallFeedbackEntry {
    pub at: String,
    pub namespace: String,
    pub memory_ids: Vec<String>,
    pub verdict: RecallVerdict,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub used: u64,
    pub irrelevant: u64,
    pub wrong: u64,
    pub total: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecallFeedbackAggregate {
    pub used: u64,
    pub irrelevant: u64,
    pub wrong: u64,
    pub total: u64,
    /// Entries that named at least one in-scope memory.
    pub records: u64,
    pub memories: usize,
    /// Per-memory counts, keyed by id.
    pub per_memory: BTreeMap<String, Counts>,
}

#[must_use]
pub fn aggregate_recall_feedback(
    entries: &[RecallFeedbackEntry],
    in_scope: &std::collections::BTreeSet<String>,
) -> RecallFeedbackAggregate {
    let mut per_memory: BTreeMap<String, Counts> = BTreeMap::new();
    let mut records = 0u64;
    for entry in entries {
        let mut counted = false;
        let mut seen: Vec<&String> = Vec::new();
        for id in &entry.memory_ids {
            if seen.contains(&id) {
                continue;
            }
            seen.push(id);
            if !in_scope.contains(id) {
                continue;
            }
            counted = true;
            let counts = per_memory.entry(id.clone()).or_default();
            match entry.verdict {
                RecallVerdict::Used => counts.used += 1,
                RecallVerdict::Irrelevant => counts.irrelevant += 1,
                RecallVerdict::Wrong => counts.wrong += 1,
            }
            counts.total += 1;
        }
        if counted {
            records += 1;
        }
    }
    let used: u64 = per_memory.values().map(|counts| counts.used).sum();
    let irrelevant: u64 = per_memory.values().map(|counts| counts.irrelevant).sum();
    let wrong: u64 = per_memory.values().map(|counts| counts.wrong).sum();
    RecallFeedbackAggregate {
        used,
        irrelevant,
        wrong,
        total: used + irrelevant + wrong,
        records,
        memories: per_memory.len(),
        per_memory,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn entry(at: &str, verdict: RecallVerdict, ids: &[&str]) -> RecallFeedbackEntry {
        RecallFeedbackEntry {
            at: at.to_owned(),
            namespace: "alpha".to_owned(),
            memory_ids: ids.iter().map(|id| (*id).to_owned()).collect(),
            verdict,
        }
    }

    fn scope(ids: &[&str]) -> BTreeSet<String> {
        ids.iter().map(|id| (*id).to_owned()).collect()
    }

    #[test]
    fn a_line_naming_two_in_scope_memories_counts_for_both() {
        let aggregate = aggregate_recall_feedback(
            &[entry("t", RecallVerdict::Used, &["a", "b"])],
            &scope(&["a", "b"]),
        );
        assert_eq!(aggregate.used, 2);
        assert_eq!(aggregate.total, 2);
        assert_eq!(aggregate.records, 1);
        assert_eq!(aggregate.memories, 2);
    }

    #[test]
    fn a_repeated_id_in_one_line_counts_once() {
        let aggregate = aggregate_recall_feedback(
            &[entry("t", RecallVerdict::Wrong, &["a", "a"])],
            &scope(&["a"]),
        );
        assert_eq!(aggregate.wrong, 1);
        assert_eq!(aggregate.records, 1);
    }

    #[test]
    fn an_entry_naming_no_in_scope_id_is_not_a_record() {
        let aggregate = aggregate_recall_feedback(
            &[entry("t", RecallVerdict::Used, &["elsewhere"])],
            &scope(&["a"]),
        );
        assert_eq!(aggregate.total, 0);
        assert_eq!(aggregate.records, 0);
        assert_eq!(aggregate.memories, 0);
    }

    #[test]
    fn an_entry_with_one_in_scope_and_one_out_of_scope_id_is_a_record_for_the_one() {
        let aggregate = aggregate_recall_feedback(
            &[entry("t", RecallVerdict::Irrelevant, &["a", "elsewhere"])],
            &scope(&["a"]),
        );
        assert_eq!(aggregate.irrelevant, 1);
        assert_eq!(aggregate.records, 1);
        assert_eq!(aggregate.memories, 1);
    }

    #[test]
    fn the_three_verdicts_sum_to_the_total() {
        let aggregate = aggregate_recall_feedback(
            &[
                entry("t1", RecallVerdict::Used, &["a"]),
                entry("t2", RecallVerdict::Irrelevant, &["a"]),
                entry("t3", RecallVerdict::Wrong, &["b"]),
            ],
            &scope(&["a", "b"]),
        );
        assert_eq!(
            (aggregate.used, aggregate.irrelevant, aggregate.wrong),
            (1, 1, 1)
        );
        assert_eq!(aggregate.total, 3);
        assert_eq!(aggregate.per_memory["a"].total, 2);
    }
}
