//! Correcting stored memories: burst guard, provenance matching, snapshot, and ledger.

pub mod ledger;

use crate::core::temporal::parse_instant;
use crate::core::types::{MemoryFile, MemoryFrontmatter};
use serde_json::Value;

use ledger::{CorrectionRecord, CorrectionSnapshot};

pub const CORRECTION_BURST_LIMIT: usize = 10;
const CORRECTION_BURST_WINDOW_MS: f64 = 3_600_000.0;

pub(crate) fn count_applied_in(records: &[CorrectionRecord], namespace: &str, at: &str) -> usize {
    let now_ms = parse_instant(at).unwrap_or(f64::NAN);
    let since = now_ms - CORRECTION_BURST_WINDOW_MS;
    records
        .iter()
        .filter(|rec| rec.namespace == namespace && rec.kind == "applied")
        .filter(|rec| parse_instant(&rec.at).is_some_and(|seen| seen >= since && seen <= now_ms))
        .count()
}

pub fn provenance_matches(file: &MemoryFile, sessions: &[String]) -> bool {
    file.frontmatter
        .get("sources")
        .and_then(Value::as_array)
        .is_some_and(|sources| {
            sources.iter().any(|src| {
                src.get("sessionKey")
                    .and_then(Value::as_str)
                    .is_some_and(|key| sessions.iter().any(|held| held == key))
            })
        })
}

#[must_use]
pub fn correction_snapshot(fm: &MemoryFrontmatter) -> Option<CorrectionSnapshot> {
    let text = |key: &str| fm.get(key).and_then(Value::as_str).map(str::to_owned);
    let snap = CorrectionSnapshot {
        status: text("status"),
        superseded_by: text("supersededBy"),
        superseded_at: text("supersededAt"),
        invalid_at: text("invalid_at"),
        supersession_cause: text("supersessionCause"),
    };
    if snap.is_empty() { None } else { Some(snap) }
}
