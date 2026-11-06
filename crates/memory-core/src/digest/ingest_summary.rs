//! The ingest funnel, derived from the journal rather than kept alongside it
//! (ported from `apps/server/src/ingest-summary.ts`).
//!
//! The journal entries are the only source of truth, so this reads them and
//! nothing else: no clock, no disk, no model. The window boundaries, the
//! dropped-append count, and the alarm counters all arrive from the caller,
//! which is what lets an alarm decision be tested from a fixture rather than a
//! live corpus.
//!
//! The baseline count is deliberately independent of the alarm window: an empty
//! window with a busy baseline is a hook that stopped, and an empty window with
//! an empty baseline is a hook that was never installed. A single count cannot
//! tell those apart.
//!
//! This lives under `digest` because the digest is its only consumer.

use crate::js_json::JsonValue;

/// The one enumeration, composed rather than retyped anywhere.
pub const BUFFER_VERDICTS: [&str; 5] = ["queued", "held", "below_min_chars", "deduped", "empty"];

/// The one enumeration of refusal reasons.
pub const REJECT_REASONS: [&str; 6] = [
    "credential",
    "never_store",
    "judge",
    "importance",
    "duplicate",
    "semantic_duplicate",
];

pub const JOURNAL_STAGES: [&str; 5] = ["observed", "buffer", "extraction", "persist", "promoted"];

/// A journal entry as the summary reads it: the instant, the stage, the verdict
/// where the stage has one, the fact count for an extraction, and the `error`
/// member that marks a stage error.
#[derive(Clone, Debug, PartialEq)]
pub struct JournalEntry {
    pub at: String,
    pub stage: String,
    pub verdict: Option<String>,
    pub facts: Option<f64>,
    /// `isStageError`: the presence of this member, not its content.
    pub error: Option<JsonValue>,
}

impl JournalEntry {
    #[must_use]
    pub fn new(at: impl Into<String>, stage: impl Into<String>) -> Self {
        Self {
            at: at.into(),
            stage: stage.into(),
            verdict: None,
            facts: None,
            error: None,
        }
    }

    #[must_use]
    pub fn with_verdict(mut self, verdict: impl Into<String>) -> Self {
        self.verdict = Some(verdict.into());
        self
    }

    #[must_use]
    pub fn with_facts(mut self, facts: f64) -> Self {
        self.facts = Some(facts);
        self
    }

    #[must_use]
    pub fn stage_error(mut self, error: impl Into<String>) -> Self {
        self.error = Some(JsonValue::String(error.into()));
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimeWindow {
    /// Inclusive.
    pub from: String,
    /// Exclusive.
    pub to: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WindowBounds {
    pub window: TimeWindow,
    pub baseline: TimeWindow,
}

const HOUR_MS: f64 = 3_600_000.0;
const DAY_MS: f64 = 86_400_000.0;

#[must_use]
pub fn window_bounds(now_ms: f64, hours: f64, baseline_days: f64) -> WindowBounds {
    let window = TimeWindow {
        from: iso_or_empty(now_ms - hours * HOUR_MS),
        to: iso_or_empty(now_ms),
    };
    WindowBounds {
        baseline: TimeWindow {
            from: iso_or_empty(now_ms - hours * HOUR_MS - baseline_days * DAY_MS),
            to: window.from.clone(),
        },
        window,
    }
}

/// `new Date(ms).toISOString()`; an unrepresentable instant is the empty
/// string here rather than a throw, because this helper only ever names window
/// bounds the caller already validated.
fn iso_or_empty(ms: f64) -> String {
    crate::iso_instant(ms).unwrap_or_default()
}

/// A zeroed counter list: a JS object's insertion order, and open to a verdict
/// the vocabulary does not know (a foreign journal line), exactly as
/// `record[verdict] += 1` is.
fn zeroed(keys: &[&str]) -> Vec<(String, f64)> {
    keys.iter().map(|key| ((*key).to_owned(), 0.0)).collect()
}

fn bump(counters: &mut Vec<(String, f64)>, key: &str) {
    match counters.iter_mut().find(|(name, _)| name == key) {
        Some((_, count)) => *count += 1.0,
        None => counters.push((key.to_owned(), 1.0)),
    }
}

fn count_of(counters: &[(String, f64)], key: &str) -> f64 {
    counters
        .iter()
        .find(|(name, _)| name == key)
        .map_or(0.0, |(_, count)| *count)
}

fn day_key(ms: f64) -> String {
    let iso = crate::iso_instant(ms).unwrap_or_default();
    iso.chars().take(10).collect()
}

fn days_of(from: f64, to: f64) -> Vec<String> {
    let mut days: Vec<String> = Vec::new();
    let mut current = (from / DAY_MS).floor() * DAY_MS;
    while current < to {
        days.push(day_key(current));
        current += DAY_MS;
    }
    days
}

fn bump_day(days: &mut [(String, f64)], at_ms: f64) {
    let key = day_key(at_ms);
    if let Some((_, count)) = days.iter_mut().find(|(day, _)| *day == key) {
        *count += 1.0;
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct IngestSummary {
    pub observations: f64,
    pub buffer_verdicts: Vec<(String, f64)>,
    pub extractions: f64,
    pub facts_produced: f64,
    /// Stages that threw. Counted apart from extractions, never as one.
    pub stage_errors: f64,
    pub written: f64,
    pub rejected: Vec<(String, f64)>,
    pub last_write_at: Option<String>,
    /// Written over facts produced, 0-100. Zero when nothing was extracted.
    pub yield_pct: f64,
    /// `duplicate` plus `semantic_duplicate` over all rejections, 0-1.
    pub duplicate_share: f64,
    pub dropped_appends: f64,
    pub baseline_observations: f64,
    pub written_per_day: Vec<(String, f64)>,
    pub observed_per_day: Vec<(String, f64)>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SummaryInput {
    pub entries: Vec<JournalEntry>,
    pub window: TimeWindow,
    pub baseline: TimeWindow,
    pub dropped_appends: f64,
}

#[must_use]
pub fn summarize_ingest(input: &SummaryInput) -> IngestSummary {
    let from = crate::temporal::parse_instant(&input.window.from).unwrap_or(f64::NAN);
    let to = crate::temporal::parse_instant(&input.window.to).unwrap_or(f64::NAN);
    let base_from = crate::temporal::parse_instant(&input.baseline.from).unwrap_or(f64::NAN);
    let base_to = crate::temporal::parse_instant(&input.baseline.to).unwrap_or(f64::NAN);

    let mut buffer_verdicts = zeroed(&BUFFER_VERDICTS);
    let mut rejected = zeroed(&REJECT_REASONS);
    let days = days_of(from, to);
    let mut per_day: Vec<(String, f64)> = days.iter().map(|day| (day.clone(), 0.0)).collect();
    let mut observed_per_day: Vec<(String, f64)> =
        days.iter().map(|day| (day.clone(), 0.0)).collect();

    let mut observations = 0.0f64;
    let mut extractions = 0.0f64;
    let mut facts_produced = 0.0f64;
    let mut stage_errors = 0.0f64;
    let mut written = 0.0f64;
    let mut baseline_observations = 0.0f64;
    let mut last_write_at: Option<String> = None;
    let mut last_write_ms = f64::NEG_INFINITY;

    for entry in &input.entries {
        let at = crate::temporal::parse_instant(&entry.at).unwrap_or(f64::NAN);
        if entry.stage == "observed" && at >= base_from && at < base_to {
            baseline_observations += 1.0;
        }
        if !(at >= from && at < to) {
            continue;
        }
        // Whichever stage threw, it produced nothing and rejected nothing.
        // Counted here so no stage's arm has to remember it is not a normal
        // entry.
        if entry.error.is_some() {
            stage_errors += 1.0;
            continue;
        }

        match entry.stage.as_str() {
            "observed" => {
                observations += 1.0;
                bump_day(&mut observed_per_day, at);
            }
            "buffer" => {
                if let Some(verdict) = &entry.verdict {
                    bump(&mut buffer_verdicts, verdict);
                }
            }
            "extraction" => {
                extractions += 1.0;
                facts_produced += entry.facts.unwrap_or(f64::NAN);
            }
            "persist" => {
                let verdict = entry.verdict.as_deref().unwrap_or("");
                if verdict != "written" && verdict != "kept_by_operator" {
                    bump(&mut rejected, verdict);
                    continue;
                }
                written += 1.0;
                if at > last_write_ms {
                    last_write_ms = at;
                    last_write_at = Some(entry.at.clone());
                }
                bump_day(&mut per_day, at);
            }
            _ => {}
        }
    }

    let rejected_total: f64 = REJECT_REASONS
        .iter()
        .map(|reason| count_of(&rejected, reason))
        .sum();
    let duplicate_class =
        count_of(&rejected, "duplicate") + count_of(&rejected, "semantic_duplicate");

    IngestSummary {
        observations,
        buffer_verdicts,
        extractions,
        facts_produced,
        stage_errors,
        written,
        rejected,
        last_write_at,
        yield_pct: if facts_produced == 0.0 {
            0.0
        } else {
            (written / facts_produced) * 100.0
        },
        duplicate_share: if rejected_total == 0.0 {
            0.0
        } else {
            duplicate_class / rejected_total
        },
        dropped_appends: input.dropped_appends,
        baseline_observations,
        written_per_day: per_day,
        observed_per_day,
    }
}

/// The wire shape: a JS-object-ordered pair list becomes an ordered object.
fn counters_to_json(counters: &[(String, f64)]) -> JsonValue {
    let mut out = JsonValue::Object(Vec::new());
    for (key, count) in counters {
        out.object_insert(key.clone(), JsonValue::Number(*count));
    }
    out
}

impl IngestSummary {
    #[must_use]
    pub fn to_json(&self) -> JsonValue {
        let mut out = JsonValue::Object(Vec::new());
        out.object_insert("observations", JsonValue::Number(self.observations));
        out.object_insert("bufferVerdicts", counters_to_json(&self.buffer_verdicts));
        out.object_insert("extractions", JsonValue::Number(self.extractions));
        out.object_insert("factsProduced", JsonValue::Number(self.facts_produced));
        out.object_insert("stageErrors", JsonValue::Number(self.stage_errors));
        out.object_insert("written", JsonValue::Number(self.written));
        out.object_insert("rejected", counters_to_json(&self.rejected));
        out.object_insert(
            "lastWriteAt",
            match &self.last_write_at {
                Some(at) => JsonValue::String(at.clone()),
                None => JsonValue::Null,
            },
        );
        out.object_insert("yieldPct", JsonValue::Number(self.yield_pct));
        out.object_insert("duplicateShare", JsonValue::Number(self.duplicate_share));
        out.object_insert("droppedAppends", JsonValue::Number(self.dropped_appends));
        out.object_insert(
            "baselineObservations",
            JsonValue::Number(self.baseline_observations),
        );
        out.object_insert(
            "writtenPerDay",
            JsonValue::Array(
                self.written_per_day
                    .iter()
                    .map(|(day, written)| {
                        let mut entry = JsonValue::Object(Vec::new());
                        entry.object_insert("day", JsonValue::String(day.clone()));
                        entry.object_insert("written", JsonValue::Number(*written));
                        entry
                    })
                    .collect(),
            ),
        );
        out.object_insert(
            "observedPerDay",
            JsonValue::Array(
                self.observed_per_day
                    .iter()
                    .map(|(day, observed)| {
                        let mut entry = JsonValue::Object(Vec::new());
                        entry.object_insert("day", JsonValue::String(day.clone()));
                        entry.object_insert("observed", JsonValue::Number(*observed));
                        entry
                    })
                    .collect(),
            ),
        );
        out
    }
}

#[cfg(test)]
impl IngestSummary {
    /// Test helper: no refusal counted.
    fn refusals_are_empty(&self) -> bool {
        self.rejected.iter().all(|(_, count)| *count == 0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FROM: &str = "2026-06-03T00:00:00.000Z";
    const TO: &str = "2026-06-05T00:00:00.000Z";
    const BASE_FROM: &str = "2026-06-01T00:00:00.000Z";
    const BASE_TO: &str = "2026-06-03T00:00:00.000Z";

    fn input(entries: Vec<JournalEntry>) -> SummaryInput {
        SummaryInput {
            entries,
            window: TimeWindow {
                from: FROM.to_owned(),
                to: TO.to_owned(),
            },
            baseline: TimeWindow {
                from: BASE_FROM.to_owned(),
                to: BASE_TO.to_owned(),
            },
            dropped_appends: 2.0,
        }
    }

    #[test]
    fn the_funnel_counts_each_stage_from_the_journal_alone() {
        let summary = summarize_ingest(&input(vec![
            JournalEntry::new("2026-06-03T10:00:00.000Z", "observed"),
            JournalEntry::new("2026-06-03T10:00:01.000Z", "buffer").with_verdict("queued"),
            JournalEntry::new("2026-06-03T10:00:02.000Z", "buffer").with_verdict("deduped"),
            JournalEntry::new("2026-06-03T10:00:03.000Z", "extraction").with_facts(4.0),
            JournalEntry::new("2026-06-03T10:00:04.000Z", "persist").with_verdict("written"),
            JournalEntry::new("2026-06-03T10:00:05.000Z", "persist").with_verdict("duplicate"),
            JournalEntry::new("2026-06-03T10:00:06.000Z", "persist")
                .with_verdict("semantic_duplicate"),
            JournalEntry::new("2026-06-03T10:00:07.000Z", "persist").with_verdict("credential"),
            JournalEntry::new("2026-06-03T10:00:08.000Z", "persist").with_verdict("judge"),
        ]));
        assert_eq!(summary.observations, 1.0);
        assert_eq!(count_of(&summary.buffer_verdicts, "queued"), 1.0);
        assert_eq!(count_of(&summary.buffer_verdicts, "deduped"), 1.0);
        assert_eq!(count_of(&summary.buffer_verdicts, "empty"), 0.0);
        assert_eq!(summary.extractions, 1.0);
        assert_eq!(summary.facts_produced, 4.0);
        assert_eq!(summary.written, 1.0);
        assert_eq!(count_of(&summary.rejected, "duplicate"), 1.0);
        assert_eq!(count_of(&summary.rejected, "semantic_duplicate"), 1.0);
        assert_eq!(count_of(&summary.rejected, "credential"), 1.0);
        assert_eq!(summary.yield_pct, 25.0);
        assert!((summary.duplicate_share - 0.5).abs() < 1e-12);
        assert_eq!(
            summary.last_write_at.as_deref(),
            Some("2026-06-03T10:00:04.000Z")
        );
        assert_eq!(summary.dropped_appends, 2.0);
    }

    #[test]
    fn a_stage_error_produces_nothing_and_is_counted_apart() {
        let summary = summarize_ingest(&input(vec![
            JournalEntry::new("2026-06-03T10:00:00.000Z", "extraction").stage_error("boom"),
            JournalEntry::new("2026-06-03T10:00:01.000Z", "persist")
                .with_verdict("written")
                .stage_error("boom"),
        ]));
        assert_eq!(summary.stage_errors, 2.0);
        assert_eq!(summary.extractions, 0.0);
        assert_eq!(summary.written, 0.0);
        assert!(summary.refusals_are_empty());
    }

    #[test]
    fn the_baseline_is_counted_independently_of_the_window() {
        let summary = summarize_ingest(&input(vec![
            JournalEntry::new("2026-06-01T09:00:00.000Z", "observed"),
            JournalEntry::new("2026-06-02T09:00:00.000Z", "observed"),
            JournalEntry::new("2026-06-03T09:00:00.000Z", "observed"),
            JournalEntry::new("2026-06-06T09:00:00.000Z", "observed"),
        ]));
        assert_eq!(summary.baseline_observations, 2.0);
        assert_eq!(summary.observations, 1.0);
    }

    #[test]
    fn the_day_series_covers_the_window_and_buckets_by_utc_day() {
        let summary = summarize_ingest(&input(vec![
            JournalEntry::new("2026-06-03T23:00:00.000Z", "observed"),
            JournalEntry::new("2026-06-04T01:00:00.000Z", "observed"),
            JournalEntry::new("2026-06-04T12:00:00.000Z", "persist").with_verdict("written"),
        ]));
        assert_eq!(
            summary.observed_per_day,
            [
                ("2026-06-03".to_owned(), 1.0),
                ("2026-06-04".to_owned(), 1.0),
            ]
        );
        assert_eq!(
            summary.written_per_day,
            [
                ("2026-06-03".to_owned(), 0.0),
                ("2026-06-04".to_owned(), 1.0),
            ]
        );
    }

    #[test]
    fn an_empty_window_with_an_empty_baseline_reports_zero_of_each() {
        let summary = summarize_ingest(&input(Vec::new()));
        assert_eq!(summary.observations, 0.0);
        assert_eq!(summary.baseline_observations, 0.0);
        assert_eq!(summary.yield_pct, 0.0, "no division by zero");
        assert_eq!(summary.duplicate_share, 0.0);
        assert_eq!(summary.last_write_at, None);
        assert_eq!(
            summary.written_per_day.len(),
            2,
            "one bucket per window day"
        );
    }

    #[test]
    fn an_unknown_verdict_opens_a_counter_the_way_a_js_object_would() {
        let summary = summarize_ingest(&input(vec![
            JournalEntry::new("2026-06-03T10:00:00.000Z", "buffer").with_verdict("unknown_future"),
        ]));
        assert_eq!(count_of(&summary.buffer_verdicts, "unknown_future"), 1.0);
        let json = summary.to_json();
        let counters = json.get("bufferVerdicts").unwrap_or(&JsonValue::Null);
        assert_eq!(
            counters.get("unknown_future").and_then(JsonValue::as_f64),
            Some(1.0)
        );
        assert_eq!(
            counters.as_object().map(<[(String, JsonValue)]>::len),
            Some(BUFFER_VERDICTS.len() + 1)
        );
    }

    #[test]
    fn the_summary_serialises_with_the_documented_key_order() {
        let summary = summarize_ingest(&input(vec![]));
        let rendered = summary.to_json();
        let keys: Vec<&str> = match &rendered {
            JsonValue::Object(entries) => entries.iter().map(|(key, _)| key.as_str()).collect(),
            other => panic!("not an object: {other}"),
        };
        assert_eq!(
            keys,
            [
                "observations",
                "bufferVerdicts",
                "extractions",
                "factsProduced",
                "stageErrors",
                "written",
                "rejected",
                "lastWriteAt",
                "yieldPct",
                "duplicateShare",
                "droppedAppends",
                "baselineObservations",
                "writtenPerDay",
                "observedPerDay"
            ]
        );
    }

    #[test]
    fn the_alarm_window_pair_abuts_its_baseline() {
        let now = crate::temporal::parse_instant("2026-06-10T00:00:00.000Z").unwrap_or(0.0);
        let bounds = window_bounds(now, 6.0, 7.0);
        assert_eq!(bounds.window.to, "2026-06-10T00:00:00.000Z");
        assert_eq!(bounds.window.from, "2026-06-09T18:00:00.000Z");
        assert_eq!(bounds.baseline.to, bounds.window.from, "the baseline abuts");
        assert_eq!(bounds.baseline.from, "2026-06-02T18:00:00.000Z");
    }
}
